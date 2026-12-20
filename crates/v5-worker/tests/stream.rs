//! TX (`v5-link`) -> channel -> streaming RX worker -> file, on the linear
//! NBFM stand-in of the v5-phy tests (shared, not copied). Audio is fed in
//! 20 ms chunks as a capture would, the engine is stepped after every
//! chunk.

#[path = "../../v5-phy/tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use common::{Channel, FS};
use v5_link::{prepare_burst, BurstSize, LinkTxOptions};
use v5_phy::modulate::{modulate_symbols, TxOptions};
use v5_phy::pn::{qpsk_symbol, Xorshift64Star};
use v5_phy::profile::{CTRL_SYMS, CTRL_SYNC_SYMS};
use v5_phy::{build_burst, Profile, FM_FAMILY};
use v5_worker::{spawn_rx_worker, AudioRing, EndReason, RxConfig, RxEngine, RxEvent};
use v5_worker_base::RecordingSink;

const LEAD_S: f64 = 2.0;

struct Sent {
    audio: Vec<f32>,
    content: Vec<u8>,
    n_cw: usize,
    k: u32,
    /// Stream time (s) of each SF start, plus the EOT start.
    sf_s: Vec<f64>,
}

/// One burst of `bytes` pseudo-random bytes after `LEAD_S` of silence;
/// the CTRL payload of the SFs in `lose_ctrl` is overwritten.
fn send(p: &Profile, bytes: usize, ch: &Channel, lose_ctrl: &[usize]) -> Sent {
    let mut g = Xorshift64Star::from_state(0x5EED ^ bytes as u64);
    let content: Vec<u8> = (0..bytes)
        .map(|_| (0..4).fold(0u8, |b, _| (b << 2) | g.next_quarter()))
        .collect();
    let opts = LinkTxOptions {
        filename: "photo.bin".into(),
        callsign: "HB9TST".into(),
        size: BurstSize::Repair(20),
        ..LinkTxOptions::default()
    };
    let prep = prepare_burst(p, &content, &opts).unwrap();
    let mut burst = build_burst(p, &prep.content());
    for &s in lose_ctrl {
        let a = burst.superframes[s].start;
        for n in a + CTRL_SYNC_SYMS..a + CTRL_SYMS {
            burst.symbols[n] = qpsk_symbol(g.next_quarter(), p.r_out());
        }
    }
    let sf_s = burst
        .superframes
        .iter()
        .map(|sf| sf.start)
        .chain([burst.eot_starts[0]])
        .map(|n| LEAD_S + p.symbols_to_s(n))
        .collect();
    let tx = modulate_symbols(p, &burst.symbols, &TxOptions::default());
    let mut audio = ch.run(&vec![0.0; (LEAD_S * FS) as usize], &tx);
    audio.extend(std::iter::repeat_n(0.0, FS as usize));
    Sent {
        audio,
        content,
        n_cw: prep.packets.len(),
        k: u32::from(prep.header.k_symbols),
        sf_s,
    }
}

/// Feed `audio` in 20 ms chunks, stepping the engine after each.
fn stream(cfg: RxConfig, audio: &[f32]) -> Vec<RxEvent> {
    let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
    let mut e = RxEngine::new(cfg, Arc::clone(&ring));
    let mut out = Vec::new();
    for chunk in audio.chunks((0.02 * FS) as usize) {
        ring.push(chunk);
        while let Some(ev) = e.step() {
            out.extend(ev);
        }
    }
    out.extend(e.finish());
    out
}

fn out_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("v5-worker-{name}-{}", std::process::id()))
}

fn check_file(ev: &[RxEvent], content: &[u8]) {
    let path = ev
        .iter()
        .find_map(|e| match e {
            RxEvent::FileComplete {
                path,
                filename,
                callsign,
                ..
            } => {
                assert_eq!(
                    (filename.as_str(), callsign.as_str()),
                    ("photo.bin", "HB9TST")
                );
                Some(path.clone())
            }
            _ => None,
        })
        .expect("FileComplete");
    assert_eq!(std::fs::read(path).unwrap(), content);
}

/// HIGH, 4 kB, 20 dB, -105 ppm: one file, every ESI once, EOT seen,
/// entry latency within lead-in + L_SF(META) + the extra-window margin.
#[test]
fn file_through_the_worker() {
    let p = &FM_FAMILY.profiles[3];
    let ch = Channel {
        snr_db: 20.0,
        drift_ppm: -105.0,
        seed: 5,
        hops: 1,
    };
    let sent = send(p, 4000, &ch, &[]);
    let dir = out_dir("file");
    let cfg = RxConfig {
        out_dir: Some(dir.clone()),
        ..RxConfig::new(&FM_FAMILY)
    };
    let ev = stream(cfg, &sent.audio);
    check_file(&ev, &sent.content);

    let esis: Vec<u32> = ev
        .iter()
        .filter_map(|e| match e {
            RxEvent::CwDecoded { esi, .. } => Some(*esi),
            _ => None,
        })
        .collect();
    let unique: HashSet<u32> = esis.iter().copied().collect();
    assert_eq!(unique.len(), esis.len(), "an ESI reported twice");
    assert!(
        esis.len() as u32 >= sent.k,
        "{} ESIs for K = {}",
        esis.len(),
        sent.k
    );
    assert!(esis.len() <= sent.n_cw);

    // Display data: one scope per window at most, from a decoded SF, with
    // the Es/N0 of each codeword.
    let scopes = ev
        .iter()
        .filter(|e| matches!(e, RxEvent::Scope { symbols, phase_t, .. } if !symbols.is_empty() && !phase_t.is_empty()))
        .count();
    let windows = ev
        .iter()
        .filter(|e| matches!(e, RxEvent::Stats { .. }))
        .count();
    assert!(
        scopes > 0 && scopes <= windows,
        "{scopes} scopes, {windows} windows"
    );
    assert!(ev
        .iter()
        .all(|e| !matches!(e, RxEvent::CwDecoded { snr_db, .. } if snr_db.is_none())));

    let first = |f: &dyn Fn(&RxEvent) -> Option<f64>| ev.iter().find_map(f);
    let sig = first(&|e| match e {
        RxEvent::SignalDetected { profile, at_s } => {
            assert_eq!(profile, p.name);
            Some(*at_s)
        }
        _ => None,
    })
    .expect("SignalDetected");
    let cw = first(&|e| match e {
        RxEvent::CwDecoded { at_s, .. } => Some(*at_s),
        _ => None,
    })
    .unwrap();
    let latency = cw - LEAD_S;
    let bound = p.symbols_to_s(p.l_sf_meta()) + 0.4 + v5_worker::rx_worker::EARLY_MARGIN_S + 0.1;
    println!(
        "signal at {sig:.2} s, first CW {latency:.2} s after the burst start (bound {bound:.2})"
    );
    assert!(sig <= cw && latency <= bound, "latency {latency}");
    assert!(ev
        .iter()
        .any(|e| matches!(e, RxEvent::MetaRecovered { .. })));
    // LAST_SF ends the burst (EOT follows and is not reported again).
    let ends: Vec<&RxEvent> = ev
        .iter()
        .filter(|e| matches!(e, RxEvent::BurstEnd { .. }))
        .collect();
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert!(matches!(
        ends[0],
        RxEvent::BurstEnd {
            reason: EndReason::LastSf | EndReason::Eot,
            complete: true,
            ..
        }
    ));
    let n_sig = ev
        .iter()
        .filter(|e| matches!(e, RxEvent::SignalDetected { .. }))
        .count();
    assert_eq!(n_sig, 1);
    let ppm = ev.iter().rev().find_map(|e| match e {
        RxEvent::Stats { ppm, .. } => *ppm,
        _ => None,
    });
    assert!((ppm.unwrap() + 105.0).abs() < 2.0, "{ppm:?}");
    assert!(!ev.iter().any(|e| matches!(e, RxEvent::SignalLost { .. })));
    let _ = std::fs::remove_dir_all(dir);
}

/// The audio goes silent in the middle of SF 2: one `SignalLost`, naming
/// the end of SF 1 (the last whole SF), raised within the next SF's length
/// plus the margin.
#[test]
fn signal_cut_mid_burst_is_reported() {
    let p = &FM_FAMILY.profiles[7];
    let ch = Channel {
        snr_db: 25.0,
        drift_ppm: 30.0,
        seed: 8,
        hops: 1,
    };
    let mut sent = send(p, 20_000, &ch, &[]);
    assert!(sent.sf_s.len() > 4, "{} SFs", sent.sf_s.len() - 1);
    let cut = (sent.sf_s[2] + sent.sf_s[3]) / 2.0;
    let from = (cut * FS) as usize;
    sent.audio[from..].fill(0.0);
    sent.audio
        .extend(std::iter::repeat_n(0.0, (10.0 * FS) as usize));
    let ev = stream(RxConfig::new(&FM_FAMILY), &sent.audio);
    let lost: Vec<(f64, f64)> = ev
        .iter()
        .filter_map(|e| match e {
            RxEvent::SignalLost {
                profile,
                last_end_s,
                at_s,
                ..
            } => {
                assert_eq!(profile, p.name);
                Some((*last_end_s, *at_s))
            }
            _ => None,
        })
        .collect();
    assert_eq!(lost.len(), 1, "{lost:?}");
    let (last_end, at) = lost[0];
    println!("cut at {cut:.2} s, last SF end {last_end:.2} s, reported at {at:.2} s");
    assert!(
        (last_end - sent.sf_s[2]).abs() < 0.1,
        "{last_end} vs {}",
        sent.sf_s[2]
    );
    let next_len = sent.sf_s[3] - sent.sf_s[2];
    let bound = last_end + next_len + v5_worker::rx_worker::LOST_MARGIN_S + 1.5;
    assert!(at <= bound, "reported at {at}, bound {bound}");
}

/// CTRL of SF 1 and SF 2 lost (SF 2 has no META): the grid assist gives
/// their codewords ESIs from SF 0 / SF 3; none is reported twice.
#[test]
fn grid_assist_recovers_ctrl_less_superframes() {
    let p = &FM_FAMILY.profiles[7];
    let ch = Channel {
        snr_db: 25.0,
        drift_ppm: 50.0,
        seed: 6,
        hops: 1,
    };
    let sent = send(p, 9000, &ch, &[1, 2]);
    let ev = stream(RxConfig::new(&FM_FAMILY), &sent.audio);
    let all: Vec<u32> = ev
        .iter()
        .filter_map(|e| match e {
            RxEvent::CwDecoded { esi, .. } => Some(*esi),
            _ => None,
        })
        .collect();
    let esis: HashSet<u32> = all.iter().copied().collect();
    let n = p.n_cw() as u32;
    for esi in n..3 * n {
        assert!(esis.contains(&esi), "ESI {esi} of SF {} missing", esi / n);
    }
    assert_eq!(esis.len(), all.len(), "an ESI reported twice");
    assert!(all.len() <= sent.n_cw);
    check_file_bytes(&ev, sent.content.len());
}

fn check_file_bytes(ev: &[RxEvent], n: usize) {
    assert!(ev
        .iter()
        .any(|e| matches!(e, RxEvent::FileComplete { bytes, .. } if *bytes == n)));
}

/// The worker thread with a capture-like producer (5x realtime): same
/// file, events through the sink.
#[test]
fn worker_thread_delivers_events() {
    let p = &FM_FAMILY.profiles[5];
    let ch = Channel {
        snr_db: 20.0,
        drift_ppm: 0.0,
        seed: 7,
        hops: 1,
    };
    let sent = send(p, 3000, &ch, &[]);
    let dir = out_dir("thread");
    let cfg = RxConfig {
        out_dir: Some(dir.clone()),
        ..RxConfig::new(&FM_FAMILY)
    };
    let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
    let sink = Arc::new(RecordingSink::new());
    let h = spawn_rx_worker(
        cfg,
        Arc::clone(&ring),
        sink.clone(),
        Duration::from_millis(5),
    );
    for chunk in sent.audio.chunks((0.1 * FS) as usize) {
        ring.push(chunk);
        std::thread::sleep(Duration::from_millis(20));
    }
    // Wait for the file rather than a fixed delay: an unoptimised build
    // searching every profile runs behind the 5x realtime feed.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline
        && !sink
            .events()
            .iter()
            .any(|(_, v)| matches!(RxEvent::from_json(v), Some(RxEvent::FileComplete { .. })))
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    h.stop();
    let ev: Vec<RxEvent> = sink
        .events()
        .iter()
        .map(|(name, v)| {
            let e = RxEvent::from_json(v).expect("event payload");
            assert_eq!(e.name(), name);
            e
        })
        .collect();
    assert!(!ev.iter().any(|e| matches!(e, RxEvent::Backlog { .. })));
    check_file(&ev, &sent.content);
    let _ = std::fs::remove_dir_all(dir);
}

/// A file started in HIGH+ and completed by a "more" burst in HIGH8 (same
/// LDPC rate, same T): one session, the second burst continues the ESIs of
/// the first, and the file needs the codewords of both.
#[test]
fn more_burst_in_another_profile_of_the_same_rate() {
    let (high_plus, high8) = (&FM_FAMILY.profiles[5], &FM_FAMILY.profiles[12]);
    assert_eq!((high_plus.name, high8.name), ("HIGH+", "HIGH8"));
    let ch = Channel {
        snr_db: 25.0,
        drift_ppm: 40.0,
        seed: 11,
        hops: 1,
    };
    let mut g = Xorshift64Star::from_state(0x40BE);
    let content: Vec<u8> = (0..6000)
        .map(|_| (0..4).fold(0u8, |b, _| (b << 2) | g.next_quarter()))
        .collect();
    let part = |p: &Profile, first_esi: u32, count: u32| {
        let opts = LinkTxOptions {
            filename: "photo.bin".into(),
            callsign: "HB9TST".into(),
            size: BurstSize::Packets(count),
            first_esi,
            ..LinkTxOptions::default()
        };
        prepare_burst(p, &content, &opts).unwrap()
    };
    // First burst: one superframe, fewer than K codewords.
    let a = part(high_plus, 0, high_plus.n_cw() as u32);
    let k = usize::from(a.header.k_symbols);
    assert!(
        a.packets.len() < k,
        "{} packets for K = {k}",
        a.packets.len()
    );
    // "More": what is missing plus 2, neither burst decodes alone.
    let b = part(
        high8,
        a.packets.len() as u32,
        (k - a.packets.len() + 2) as u32,
    );
    assert!(
        b.packets.len() < k,
        "{} packets for K = {k}",
        b.packets.len()
    );
    assert_eq!(a.header.session_id, b.header.session_id);

    let mut audio = Vec::new();
    let mut second_at_s = 0.0;
    for (p, prep) in [(high_plus, &a), (high8, &b)] {
        let burst = build_burst(p, &prep.content());
        let tx = modulate_symbols(p, &burst.symbols, &TxOptions::default());
        if audio.is_empty() {
            audio = ch.run(&vec![0.0; (LEAD_S * FS) as usize], &tx);
        } else {
            second_at_s = audio.len() as f64 / FS;
            audio.extend(ch.run(&[], &tx));
        }
        audio.extend(std::iter::repeat_n(0.0, FS as usize));
    }

    let dir = out_dir("more-profile");
    let cfg = RxConfig {
        out_dir: Some(dir.clone()),
        ..RxConfig::new(&FM_FAMILY)
    };
    let ev = stream(cfg, &audio);
    check_file(&ev, &content);
    let done_at = ev
        .iter()
        .find_map(|e| match e {
            RxEvent::FileComplete { at_s, .. } => Some(*at_s),
            _ => None,
        })
        .unwrap();
    assert!(
        done_at > second_at_s,
        "complete at {done_at:.1} s, before the second burst"
    );
    let n1 = a.packets.len() as u32;
    let esis: Vec<u32> = ev
        .iter()
        .filter_map(|e| match e {
            RxEvent::CwDecoded { esi, .. } => Some(*esi),
            _ => None,
        })
        .collect();
    assert!(esis.iter().any(|&e| e < n1) && esis.iter().any(|&e| e >= n1));
    let ids: HashSet<u32> = ev
        .iter()
        .filter_map(|e| match e {
            RxEvent::MetaRecovered { session_id, .. } => Some(*session_id),
            _ => None,
        })
        .collect();
    assert_eq!(ids, HashSet::from([a.header.session_id]));
    let _ = std::fs::remove_dir_all(dir);
}

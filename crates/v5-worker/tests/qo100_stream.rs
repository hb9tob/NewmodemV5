//! QO-100 bursts through the RX engine: a burst is followed superframe by
//! superframe once its first CTRL decoded, and the search comes back at its
//! end or when it is lost, without losing what came meanwhile.

#[path = "../../v5-phy/tests/common/mod.rs"]
mod common;

use std::sync::Arc;

use common::{qo100_rx_bw_hz, Qo100Link, FS};
use v5_link::{prepare_burst, BurstSize, LinkTxOptions};
use v5_phy::modulate::{modulate_symbols, TxOptions};
use v5_phy::{build_burst, Profile, QO100_FAMILY};
use v5_worker::follow::FollowStats;
use v5_worker::{AudioRing, RxConfig, RxEngine, RxEvent};

fn profile(name: &str) -> &'static Profile {
    QO100_FAMILY.profile_by_name(name).expect("QO-100 profile")
}

/// One file of `bytes` bytes in mode `p`, 14 dB, carrier at `cfo_hz`,
/// drifting by 0.3 Hz/s.
fn burst(p: &Profile, bytes: usize, cfo_hz: f64) -> Vec<f32> {
    burst_to(p, bytes, cfo_hz, 0.0, qo100_rx_bw_hz(p))
}

/// [`burst`] from a transmitter that warms up: `rate` Hz/s.
fn burst_drifting(p: &Profile, bytes: usize, cfo_hz: f64, rate: f64) -> Vec<f32> {
    burst_at(p, bytes, cfo_hz, rate, 0.0, qo100_rx_bw_hz(p))
}

/// [`burst`] received with an RX audio shift and filter (Hz).
fn burst_to(p: &Profile, bytes: usize, cfo_hz: f64, rx_shift_hz: f64, rx_bw_hz: f64) -> Vec<f32> {
    burst_at(p, bytes, cfo_hz, 0.3, rx_shift_hz, rx_bw_hz)
}

fn burst_at(
    p: &Profile,
    bytes: usize,
    cfo_hz: f64,
    cfo_rate_hz_s: f64,
    rx_shift_hz: f64,
    rx_bw_hz: f64,
) -> Vec<f32> {
    let content: Vec<u8> = (0..bytes).map(|i| (i * 167 + i / 251) as u8).collect();
    let opts = LinkTxOptions {
        filename: format!("{}.bin", p.name),
        callsign: "HB9TST".into(),
        size: BurstSize::Repair(20),
        ..LinkTxOptions::default()
    };
    let prep = prepare_burst(p, &content, &opts).unwrap();
    let b = build_burst(p, &prep.content());
    let link = Qo100Link {
        snr_db: 14.0,
        cfo_hz,
        cfo_rate_hz_s,
        linewidth_hz: 0.0,
        drift_ppm: 40.0,
        seed: 7100 + u64::from(p.index),
        rx_bw_hz,
        rx_shift_hz,
    };
    link.run(&[], &modulate_symbols(p, &b.symbols, &TxOptions::default()))
}

struct Received {
    /// Names of the files completed.
    files: Vec<String>,
    /// Codewords decoded.
    cws: u64,
    windows: u64,
    follow: FollowStats,
    /// CFO of every superframe and scope event (Hz).
    cfo_hz: Vec<f64>,
}

fn receive(audio: &[f32]) -> Received {
    receive_shifted(audio, 0.0)
}

fn receive_shifted(audio: &[f32], audio_shift_hz: f64) -> Received {
    let dir = std::env::temp_dir().join(format!(
        "v5-worker-qo100-{}-{}",
        std::process::id(),
        audio.len()
    ));
    let cfg = RxConfig {
        out_dir: Some(dir.clone()),
        audio_shift_hz,
        ..RxConfig::new(&QO100_FAMILY)
    };
    let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
    let mut e = RxEngine::new(cfg, Arc::clone(&ring));
    let mut ev = Vec::new();
    for chunk in audio.chunks((0.02 * FS) as usize) {
        ring.push(chunk);
        while let Some(x) = e.step() {
            ev.extend(x);
        }
    }
    ev.extend(e.finish());
    std::fs::remove_dir_all(&dir).ok();
    let cws = ev
        .iter()
        .filter_map(|x| match x {
            RxEvent::Stats { cw_total, .. } => Some(*cw_total),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let cfo_hz = ev
        .iter()
        .filter_map(|x| match x {
            RxEvent::Superframe { cfo_hz, .. } | RxEvent::Scope { cfo_hz, .. } => Some(*cfo_hz),
            _ => None,
        })
        .collect();
    let files = ev
        .into_iter()
        .filter_map(|x| match x {
            RxEvent::FileComplete { filename, .. } => Some(filename),
            _ => None,
        })
        .collect();
    let r = Received {
        files,
        cws,
        windows: e.search_windows(),
        follow: *e.follow_stats(),
        cfo_hz,
    };
    println!(
        "{:?}, {} CW, {} windows, {:?}",
        r.files, r.cws, r.windows, r.follow
    );
    r
}

/// An SDR receiver tuned 1300 Hz low with a 5.5 kHz filter (spec section
/// 1): the burst at -280 Hz is followed to the end and every superframe
/// reports the CFO proper, the shift taken out.
#[test]
fn shifted_receiver_reports_the_cfo_without_the_shift() {
    let p = profile("HIGH8");
    let mut audio = vec![0.0; FS as usize];
    audio.extend(burst_to(p, 12_000, -280.0, 1300.0, 5500.0));
    audio.extend(vec![0.0; FS as usize]);
    let r = receive_shifted(&audio, 1300.0);
    assert_eq!(r.files, ["HIGH8.bin"]);
    assert!(!r.cfo_hz.is_empty());
    // -280 Hz at the start, +0.3 Hz/s, clock 40 ppm: within a few Hz.
    assert!(
        r.cfo_hz.iter().all(|c| (c + 280.0).abs() < 10.0),
        "{:?}",
        r.cfo_hz
    );
}

/// A carrier that moves by 1.7 Hz/s, 7 Hz per superframe (a transmitter
/// warming up, on air 2026-12-20): every superframe from the first one, none
/// tried twice.
#[test]
fn a_fast_drift_loses_no_superframe() {
    for (name, rate) in [("HIGH", -1.7), ("TURBO", -1.7), ("HIGH8", 1.7)] {
        let p = profile(name);
        let mut audio = vec![0.0; FS as usize];
        audio.extend(burst_drifting(p, 12_000, 60.0, rate));
        audio.extend(vec![0.0; FS as usize]);
        let r = receive(&audio);
        assert_eq!(r.files, [format!("{name}.bin")]);
        assert_eq!((r.follow.missed, r.follow.retries), (0, [0, 0]), "{name}");
        assert!((r.cfo_hz[0] - 60.0).abs() < 8.0, "{name}: {:?}", r.cfo_hz);
    }
}

/// A station 1.9 kHz off the tuning, whatever the place of the burst in the
/// cycle of the windows searched beyond the near range: the file.
#[test]
fn a_station_far_off_the_tuning() {
    let p = profile("HIGH8");
    for (lead_s, cfo) in [(1.0, 1900.0), (2.0, -1900.0), (3.0, 1000.0)] {
        let mut audio = vec![0.0; (lead_s * FS) as usize];
        audio.extend(burst_to(p, 12_000, cfo, 2200.0, 7000.0));
        audio.extend(vec![0.0; FS as usize]);
        let r = receive_shifted(&audio, 2200.0);
        assert_eq!(r.files, ["HIGH8.bin"], "{cfo} Hz after {lead_s} s");
        assert!(r.cfo_hz.iter().all(|c| (c - cfo).abs() < 10.0));
    }
}

/// Two bursts back to back, same symbol rate, another mode and another
/// carrier: both files, every SF after the first CTRL followed.
#[test]
fn mode_change_between_bursts() {
    let (a, b) = (profile("HIGH"), profile("HIGH8"));
    assert_eq!(a.sps, b.sps);
    let mut audio = vec![0.0; FS as usize];
    audio.extend(burst(a, 12_000, 120.0));
    audio.extend(burst(b, 12_000, -60.0));
    audio.extend(vec![0.0; FS as usize]);
    let r = receive(&audio);
    assert_eq!(r.files, ["HIGH.bin", "HIGH8.bin"]);
    assert_eq!((r.follow.missed, r.follow.lost), (0, 0));
    assert!(r.follow.sfs > 2, "{:?}", r.follow);
}

/// A burst cut without any end mark, another mode right behind it: nothing
/// tells the receiver but the missing superframe.
#[test]
fn mode_change_after_an_interrupted_burst() {
    let mut audio = vec![0.0; FS as usize];
    let first = burst(profile("HIGH"), 16_000, 120.0);
    audio.extend(&first[..first.len() / 2]);
    audio.extend(burst(profile("HIGH8"), 4000, -60.0));
    audio.extend(vec![0.0; FS as usize]);
    let r = receive(&audio);
    assert_eq!(r.files, ["HIGH8.bin"]);
    assert_eq!(r.follow.lost, 1);
}

/// `audio` with the samples from `at` s on, for `len` s, silenced.
fn silence(audio: &mut [f32], at: f64, len: f64) {
    audio[(at * FS) as usize..((at + len) * FS) as usize].fill(0.0);
}

/// A fade over one whole superframe: the mode and the carrier are kept, the
/// burst is picked up at the next one.
#[test]
fn one_superframe_missed_keeps_the_burst() {
    let mut audio = vec![0.0; FS as usize];
    audio.extend(burst(profile("HIGH"), 16_000, 120.0));
    audio.extend(vec![0.0; FS as usize]);
    let whole = receive(&audio);
    let sf_s = profile("HIGH").symbols_to_s(profile("HIGH").l_sf());
    // SF 0 carries META; SF 3 starts about there.
    silence(&mut audio, 1.4 + 0.6 + 3.0 * sf_s, sf_s);
    let r = receive(&audio);
    assert_eq!(r.follow.lost, 0);
    assert!(r.follow.missed <= 1, "{:?}", r.follow);
    let n = profile("HIGH").n_cw() as u64;
    assert!(r.cws + 2 * n >= whole.cws, "{} of {}", r.cws, whole.cws);
    assert!(r.follow.sfs >= whole.follow.sfs);
    // Two further attempts at most per superframe.
    assert!(r.follow.retries.iter().all(|&k| k <= r.follow.sfs));
}

/// A transmission gap: 80 ms more of silence in the middle of the burst,
/// everything after it late. The burst is not lost.
#[test]
fn a_transmission_gap_is_followed() {
    let b = burst(profile("HIGH8"), 12_000, 60.0);
    let cut = (9.0 * FS) as usize;
    let mut audio = vec![0.0; FS as usize];
    audio.extend(&b[..cut]);
    audio.extend(vec![0.0; (0.08 * FS) as usize]);
    audio.extend(&b[cut..]);
    audio.extend(vec![0.0; FS as usize]);
    let r = receive(&audio);
    assert_eq!((r.follow.lost, r.follow.missed), (0, 0));
    assert_eq!(r.files, ["HIGH8.bin"]);
}

/// Reception that starts in the middle of a burst, then a new burst.
#[test]
fn entry_in_the_middle_of_a_burst() {
    let b = burst(profile("HIGH8"), 8000, 60.0);
    let mut audio = b[(5.5 * FS) as usize..].to_vec();
    audio.extend(vec![0.0; FS as usize]);
    audio.extend(burst(profile("ROBUST"), 600, -100.0));
    audio.extend(vec![0.0; FS as usize]);
    let r = receive(&audio);
    assert!(r.files.iter().any(|f| f == "ROBUST.bin"), "{:?}", r.files);
    assert!(r.follow.sfs > 0);
}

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
        cfo_rate_hz_s: 0.3,
        linewidth_hz: 0.0,
        drift_ppm: 40.0,
        seed: 7100 + u64::from(p.index),
        rx_bw_hz: qo100_rx_bw_hz(p),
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
}

fn receive(audio: &[f32]) -> Received {
    let dir = std::env::temp_dir().join(format!(
        "v5-worker-qo100-{}-{}",
        std::process::id(),
        audio.len()
    ));
    let cfg = RxConfig {
        out_dir: Some(dir.clone()),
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
    };
    println!(
        "{:?}, {} CW, {} windows, {:?}",
        r.files, r.cws, r.windows, r.follow
    );
    r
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

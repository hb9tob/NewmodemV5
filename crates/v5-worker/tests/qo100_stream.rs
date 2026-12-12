//! QO-100 bursts through the RX engine: the mode and the CFO go from one
//! superframe to the next (reduced search), and a change of mode, at a
//! burst end or after an interrupted burst, is received as without prior.

#[path = "../../v5-phy/tests/common/mod.rs"]
mod common;

use std::sync::Arc;

use common::{Qo100Link, FS};
use v5_link::{prepare_burst, BurstSize, LinkTxOptions};
use v5_phy::modulate::{modulate_symbols, TxOptions};
use v5_phy::{build_burst, Profile, QO100_FAMILY};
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
    };
    link.run(&[], &modulate_symbols(p, &b.symbols, &TxOptions::default()))
}

/// Names of the files completed, and (windows, windows that followed the
/// burst under way).
fn receive(audio: &[f32]) -> (Vec<String>, (u64, u64)) {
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
    let files = ev
        .into_iter()
        .filter_map(|x| match x {
            RxEvent::FileComplete { filename, .. } => Some(filename),
            _ => None,
        })
        .collect();
    (files, e.followed_windows())
}

/// Two bursts back to back, same symbol rate, another mode and another
/// carrier: both files, and most windows on the reduced search.
#[test]
fn mode_change_between_bursts() {
    let (a, b) = (profile("HIGH"), profile("HIGH8"));
    assert_eq!(a.sps, b.sps);
    let mut audio = vec![0.0; FS as usize];
    audio.extend(burst(a, 12_000, 120.0));
    audio.extend(burst(b, 12_000, -60.0));
    audio.extend(vec![0.0; FS as usize]);
    let (files, (windows, followed)) = receive(&audio);
    println!("{files:?}, followed {followed}/{windows}");
    assert_eq!(files, ["HIGH.bin", "HIGH8.bin"]);
    assert!(2 * followed > windows, "followed {followed}/{windows}");
}

/// A burst cut without any end mark, another mode right behind it: nothing
/// tells the receiver but the missing superframe.
#[test]
fn mode_change_after_an_interrupted_burst() {
    let mut audio = vec![0.0; FS as usize];
    let first = burst(profile("HIGH"), 4000, 120.0);
    audio.extend(&first[..first.len() / 2]);
    audio.extend(burst(profile("HIGH8"), 4000, -60.0));
    audio.extend(vec![0.0; FS as usize]);
    let (files, (windows, followed)) = receive(&audio);
    println!("{files:?}, followed {followed}/{windows}");
    assert_eq!(files, ["HIGH8.bin"]);
    assert!(followed > 0);
}

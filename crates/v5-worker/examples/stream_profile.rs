//! CPU profile of the streaming worker over a capture: pushes 20 ms
//! chunks as fast as possible and prints the duty and the decoder stage
//! times.
//!
//! `cargo run --release -p v5-worker --example stream_profile -- capture.wav [fm|qo100]`
//!
//! The channel family (default fm) selects the searched profiles.

use std::sync::Arc;
use std::time::Instant;

use v5_phy::FamilyId;
use v5_worker::{AudioRing, RxConfig, RxEngine, RxEvent};

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: stream_profile <wav>");
    let mut r = hound::WavReader::open(&path).expect("wav");
    let x: Vec<f32> = r
        .samples::<i16>()
        .map(|s| f32::from(s.expect("sample")) / 32768.0)
        .collect();
    let family: FamilyId = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "fm".into())
        .parse()
        .expect("family: fm or qo100");
    let cfg = RxConfig::new(family.family());
    let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
    let mut engine = RxEngine::new(cfg, Arc::clone(&ring));
    let t0 = Instant::now();
    let (mut windows, mut files) = (0, 0);
    let mut count = |ev: Vec<RxEvent>| {
        for e in ev {
            match e {
                RxEvent::Stats { .. } => windows += 1,
                RxEvent::FileComplete { .. } => files += 1,
                _ => {}
            }
        }
    };
    for chunk in x.chunks(960) {
        ring.push(chunk);
        while let Some(ev) = engine.step() {
            count(ev);
        }
    }
    count(engine.finish());
    let wall = t0.elapsed().as_secs_f64();
    let audio = x.len() as f64 / v5_worker::FS;
    let t = engine.stage_times();
    println!("{path}: audio {audio:.1} s, {windows} windows, {files} files");
    let (n, followed) = engine.followed_windows();
    println!(
        "wall {wall:.2} s, duty {:.3}, burst followed in {followed}/{n} windows",
        wall / audio
    );
    for (name, d) in [
        ("acquire", t.acquire),
        ("resample", t.resample),
        ("ffe", t.ffe),
        ("phase", t.phase),
        ("demod", t.demod),
        ("ldpc", t.ldpc),
    ] {
        println!(
            "  {name:9} {:7.2} s  {:5.1} %",
            d.as_secs_f64(),
            100.0 * d.as_secs_f64() / wall
        );
    }
}

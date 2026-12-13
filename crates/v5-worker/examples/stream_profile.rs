//! CPU profile of the streaming worker over a capture: pushes 20 ms
//! chunks as fast as possible and prints the codewords, the profiles of
//! the superframes decoded, the duty, the longest and median analyses and
//! the decoder stage times.
//!
//! `cargo run --release -p v5-worker --example stream_profile -- capture.wav [fm|qo100] [PROFILE,...]`
//!
//! The channel family (default fm) selects the searched profiles; a comma
//! list of profile names restricts them, as the station's RX profiles do.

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
    let mut cfg = RxConfig::new(family.family());
    if let Some(names) = std::env::args().nth(3) {
        cfg.profiles = names
            .split(',')
            .map(|n| family.family().profile_by_name(n).expect("profile name"))
            .collect();
    }
    let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
    let mut engine = RxEngine::new(cfg, Arc::clone(&ring));
    let t0 = Instant::now();
    let (mut windows, mut files, mut cws) = (0, 0, 0);
    let mut walls: Vec<f64> = Vec::new();
    let mut decoded: std::collections::BTreeSet<String> = Default::default();
    let mut count = |ev: Vec<RxEvent>| {
        for e in ev {
            match e {
                RxEvent::Stats {
                    wall_ms, cw_total, ..
                } => {
                    windows += 1;
                    walls.push(wall_ms);
                    cws = cws.max(cw_total);
                }
                RxEvent::FileComplete { .. } => files += 1,
                RxEvent::Superframe { profile, .. } => {
                    decoded.insert(profile);
                }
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
    println!("{path}: audio {audio:.1} s, {windows} windows, {files} files, {cws} codewords");
    let decoded: Vec<String> = decoded.into_iter().collect();
    println!("profiles decoded: {}", decoded.join(","));
    walls.sort_by(|a, b| b.total_cmp(a));
    if !walls.is_empty() {
        println!("median analysis (ms): {:.1}", walls[walls.len() / 2]);
    }
    walls.truncate(4);
    println!("longest analyses (ms): {walls:.0?}");
    println!("wall {wall:.2} s, duty {:.3}", wall / audio);
    let f = engine.follow_stats();
    println!(
        "search windows {}, SFs followed {} (missed {}), bursts lost {}, \
         retries {:?} recovered {:?} codewords",
        engine.search_windows(),
        f.sfs,
        f.missed,
        f.lost,
        f.retries,
        f.recovered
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

//! TX -> channel -> acquisition (spec section 8): every superframe of a
//! burst is found in sliding stateless windows, with its profile, timing
//! (< 1/8 symbol) and SFO; nothing is found in noise or speech.
//!
//! The channel is the linear `hb9mm` stand-in of `tests/common` (the
//! calibrated simulator runs in `examples/acquire_study.rs`). Run with
//! `--nocapture` for the per-case figures.

mod common;

use std::sync::OnceLock;

use common::{random_burst, speech_like, Capture, Channel, Gauss, FS};
use v5_phy::profile::Profile;
use v5_phy::rx::acquire::{Acquirer, Detection};
use v5_phy::FM_FAMILY;

/// Analysis window and hop (s): every SF (template <= 3.83 s) lies fully
/// inside at least one window.
const WINDOW_S: f64 = 10.0;
const HOP_S: f64 = 5.0;

fn acquirer() -> &'static Acquirer {
    static A: OnceLock<Acquirer> = OnceLock::new();
    A.get_or_init(|| Acquirer::new(FM_FAMILY.profiles))
}

/// Detections of every window, positions in capture samples.
fn scan(audio: &[f32]) -> Vec<Detection> {
    let (w, h) = ((WINDOW_S * FS) as usize, (HOP_S * FS) as usize);
    let mut out = Vec::new();
    let mut a = 0usize;
    loop {
        let b = (a + w).min(audio.len());
        for mut d in acquirer().acquire(&audio[a..b]) {
            // Every SF lies fully inside at least one window; partial
            // detections are the window decoder's business.
            if !d.template_inside {
                continue;
            }
            d.start += a as f64;
            out.push(d);
        }
        if b == audio.len() {
            break;
        }
        a += h;
    }
    out
}

struct Score {
    found: usize,
    false_alarms: usize,
    max_timing_sym: f64,
    max_sfo_err: f64,
}

fn score(p: &Profile, cap: &Capture, dets: &[Detection]) -> Score {
    let sps = p.sps as f64;
    let mut s = Score {
        found: 0,
        false_alarms: 0,
        max_timing_sym: 0.0,
        max_sfo_err: 0.0,
    };
    for &t in &cap.sf_starts {
        let hits: Vec<&Detection> = dets
            .iter()
            .filter(|d| d.profile.index == p.index && (d.start - t).abs() < sps)
            .collect();
        if !hits.is_empty() {
            s.found += 1;
        }
        for d in hits {
            s.max_timing_sym = s.max_timing_sym.max((d.start - t).abs() / sps);
            s.max_sfo_err = s.max_sfo_err.max((d.sfo_ppm - cap.sfo_ppm).abs());
            if let Some(c) = d.ctrl {
                assert_eq!(c.profile_index, p.index);
            }
        }
    }
    s.false_alarms = dets
        .iter()
        .filter(|d| {
            d.profile.index != p.index || cap.sf_starts.iter().all(|&t| (d.start - t).abs() >= sps)
        })
        .count();
    s
}

fn run_case(p: &Profile, n_sf: usize, ch: Channel, prefix: &[f32]) -> (Score, usize) {
    let burst = random_burst(p, n_sf, ch.seed);
    let cap = ch.capture(p, &burst, prefix);
    let dets = scan(&cap.audio);
    let ctrl_ok = dets.iter().filter(|d| d.ctrl.is_some()).count();
    let s = score(p, &cap, &dets);
    println!(
        "{:8} snr {:4.1} dB drift {:+6.1} ppm: found {}/{} fa {} timing {:.3} sym sfo err {:.2} ppm ctrl {}/{}",
        p.name,
        ch.snr_db,
        ch.drift_ppm,
        s.found,
        cap.sf_starts.len(),
        s.false_alarms,
        s.max_timing_sym,
        s.max_sfo_err,
        ctrl_ok,
        dets.len()
    );
    (s, ctrl_ok)
}

/// Every profile, 15 dB, a clock offset: all SFs found, timing < 1/8
/// symbol, SFO within 2 ppm (1500 Bd) / 5 ppm (slower profiles, fewer
/// pilots per second), no false alarm (lead-in, META, EOT included).
#[test]
fn all_profiles_found_with_timing_and_sfo() {
    for (i, p) in FM_FAMILY.profiles.iter().enumerate() {
        let ch = Channel {
            hops: 1,
            snr_db: 15.0,
            drift_ppm: [-105.0, 50.0, 200.0, -50.0][i % 4],
            seed: 100 + i as u64,
        };
        let prefix = Gauss::new(9).vec((1.5 * FS) as usize);
        let prefix: Vec<f32> = prefix.iter().map(|x| x * 1e-3).collect();
        let (s, ctrl_ok) = run_case(p, 2, ch, &prefix);
        assert_eq!(s.found, 2, "{}", p.name);
        assert_eq!(s.false_alarms, 0, "{}", p.name);
        assert!(s.max_timing_sym < 0.125, "{}", p.name);
        let tol = if p.sps <= 32 { 2.0 } else { 5.0 };
        assert!(s.max_sfo_err < tol, "{}: sfo err {}", p.name, s.max_sfo_err);
        assert!(ctrl_ok > 0, "{}: no CTRL decoded", p.name);
    }
}

/// SFO over the whole +-200 ppm range at 15 dB (1500 Bd profile, one SF
/// with META per burst).
#[test]
fn sfo_range_1500_bd() {
    let p = &FM_FAMILY.profiles[3];
    for (k, &d) in [-200.0, -105.0, -50.0, 0.0, 50.0, 105.0, 200.0]
        .iter()
        .enumerate()
    {
        let ch = Channel {
            hops: 1,
            snr_db: 15.0,
            drift_ppm: d,
            seed: 300 + k as u64,
        };
        let (s, _) = run_case(p, 1, ch, &[]);
        assert_eq!(s.found, 1);
        assert_eq!(s.false_alarms, 0);
        assert!(s.max_timing_sym < 0.125);
        assert!(s.max_sfo_err < 2.0, "drift {d}: sfo err {}", s.max_sfo_err);
    }
}

/// Noise and speech only: no detection, and the strongest candidate stays
/// below the threshold.
#[test]
fn nothing_found_in_noise_or_speech() {
    let n = (20.0 * FS) as usize;
    let noise = Gauss::new(77).vec(n);
    let speech = speech_like(n, 78);
    for (name, x) in [("noise", noise), ("speech", speech)] {
        let ch = Channel {
            hops: 1,
            snr_db: 20.0,
            drift_ppm: 0.0,
            seed: 79,
        };
        let audio = ch.run(&x, &[]);
        let dets = scan(&audio);
        let (w, h) = ((WINDOW_S * FS) as usize, (HOP_S * FS) as usize);
        let mut worst = 0.0f64;
        let mut a = 0;
        while a + w <= audio.len() {
            for c in acquirer().candidates(&audio[a..a + w], 0.0) {
                worst = worst.max(c.ratio);
            }
            // Partial detections included.
            assert!(acquirer().acquire(&audio[a..a + w]).is_empty(), "{name}");
            a += h;
        }
        let k = FM_FAMILY.carrier.detection_k;
        println!(
            "{name}: {} detections, max ratio {worst:.2} (K = {k})",
            dets.len()
        );
        assert!(dets.is_empty(), "{name}: {dets:?}");
        assert!(worst < k);
    }
}

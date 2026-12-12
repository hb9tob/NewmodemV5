//! Audio-seam diagnostic of an on-air capture: error of every known symbol
//! (CTRL sync, pilots) against the local channel gain, folded over an audio
//! block period. Radio noise is spread evenly; defects of the audio path
//! gather in a few bins.
//!
//! `cargo run --release -p v5-phy --example pilot_error_fold -- capture.wav HIGH8 [period_ms]`
//!
//! Window decoder for the superframe positions, then per known symbol:
//! matched filter, gain = median over the 12 neighbours each side,
//! error = |y / gain - 1|^2. Default period 10 ms, 20 bins.

use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::interp_complex;
use v5_dsp::rrc::rrc_taps;
use v5_dsp::types::Complex64;
use v5_phy::pn::{ctrl_sync, pilot_sequence};
use v5_phy::profile::RRC_SPAN_SYM;
use v5_phy::rx::window::{CwKind, Prior, WindowDecoder};
use v5_phy::superframe::{superframe_map, SymbolKind};
use v5_phy::QO100_FAMILY;

const FS: f64 = 48_000.0;
const BINS: usize = 20;
/// A symbol this wrong (relative to its gain) is destroyed, not noisy.
const DESTROYED: f64 = 0.3;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut r = hound::WavReader::open(&a[1]).expect("wav");
    let x: Vec<f32> = r
        .samples::<i16>()
        .map(|s| f32::from(s.expect("sample")) / 32768.0)
        .collect();
    let p = QO100_FAMILY
        .profile_by_name(&a[2])
        .expect("QO-100 profile name");
    let period = a.get(3).map_or(10.0, |v| v.parse().expect("ms")) * FS / 1e3;
    let dec = WindowDecoder::new([p]);
    let w = ((p.symbols_to_s(p.l_sf_meta()) + 2.5) * FS) as usize;
    let mut fold: Vec<Vec<f64>> = vec![Vec::new(); BINS];
    let mut seen: Vec<f64> = Vec::new();
    let mut s0 = 0;
    while s0 + w <= x.len() {
        let res = dec.decode(&x[s0..s0 + w], s0 as u64, &Prior::default(), &[]);
        for s in res.sfs.iter().filter(|s| s.scope.is_some()) {
            if seen.iter().any(|q| (q - s.start).abs() < 5000.0) {
                continue;
            }
            seen.push(s.start);
            let map = superframe_map(p, s.has_meta);
            let (sync, pil) = (ctrl_sync(p), pilot_sequence(p, map.n_pilots()));
            let t = p.sps as f64 * (1.0 + s.sfo_ppm * 1e-6);
            let b0 = (s.start as usize).saturating_sub(2000);
            let b1 = ((s.start + (map.kinds.len() + 100) as f64 * t) as usize).min(x.len());
            let fc = p.centre_hz / (1.0 + s.sfo_ppm * 1e-6) + s.cfo_hz;
            let mf = matched_filter(
                &downmix(&x[b0..b1], fc),
                &rrc_taps(p.beta, RRC_SPAN_SYM, p.sps),
            );
            let g: Vec<(f64, Complex64)> = map
                .kinds
                .iter()
                .enumerate()
                .filter_map(|(n, k)| {
                    let d = match *k {
                        SymbolKind::CtrlSync(i) => sync[i as usize],
                        SymbolKind::Pilot(k) => pil[k as usize],
                        _ => return None,
                    };
                    let pos = s.start + n as f64 * t;
                    let y = interp_complex(&mf, pos - b0 as f64);
                    Some((pos, y * d.conj() / d.norm_sqr()))
                })
                .collect();
            let mut errs = Vec::with_capacity(g.len());
            for i in 0..g.len() {
                let near = &g[i.saturating_sub(12)..(i + 13).min(g.len())];
                let m = Complex64::new(
                    median(near.iter().map(|v| v.1.re).collect()),
                    median(near.iter().map(|v| v.1.im).collect()),
                );
                let e = (g[i].1 - m).norm_sqr() / m.norm_sqr();
                errs.push(e);
                fold[((g[i].0.rem_euclid(period) / period * BINS as f64) as usize).min(BINS - 1)]
                    .push(e);
            }
            let mean = errs.iter().sum::<f64>() / errs.len() as f64;
            let bad: Vec<String> = s
                .failed
                .iter()
                .map(|k| match k {
                    CwKind::Meta => "META".into(),
                    CwKind::Data { index, .. } => index.to_string(),
                })
                .collect();
            println!(
                "SF {:7.2} s  SNR mean {:5.1} dB, median {:5.1} dB, destroyed {:4.1} %, CFO {:+.1} Hz, failed CW [{}]",
                s.start / FS,
                -10.0 * mean.log10(),
                -10.0 * (median(errs.clone()) / std::f64::consts::LN_2).log10(),
                100.0 * errs.iter().filter(|e| **e > DESTROYED).count() as f64 / errs.len() as f64,
                s.cfo_hz,
                bad.join(" ")
            );
        }
        s0 += 2 * FS as usize;
    }
    println!(
        "position in the {:.2} ms block: mean error, destroyed",
        period / FS * 1e3
    );
    for (b, v) in fold.iter().enumerate().filter(|(_, v)| !v.is_empty()) {
        println!(
            "  {:6.2} ms  {:6.1} dB  {:5.1} %  (n {})",
            b as f64 * period / FS * 1e3 / BINS as f64,
            10.0 * (v.iter().sum::<f64>() / v.len() as f64).log10(),
            100.0 * v.iter().filter(|e| **e > DESTROYED).count() as f64 / v.len() as f64,
            v.len()
        );
    }
}

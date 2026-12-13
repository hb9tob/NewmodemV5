//! Study of a three-stage QO-100 acquisition (measurement only, the
//! receiver is unchanged):
//!
//! - A: blind symbol-rate line of the squared envelope (`v5-dsp`
//!   `acquisition::rate_line`): line ratio and clock offset per window and
//!   per distinct symbol rate of the family.
//! - C: data-aided refinement on one detected SF: every known symbol (CTRL
//!   sync + pilots), blocks coherent inside, Gauss-Newton on the
//!   non-coherent block metric for the timing line (start, SFO), then the
//!   weighted line of the block phases for the CFO.
//!
//! Stage B (template correlation restricted to the rates found by A) is the
//! current `rx::acquire`; its CPU is read from the per-profile bank cost.
//!
//! ```text
//! cargo run --release -p v5-phy --example stages_study -- [--jobs 4] [--out DIR]
//! ```
//! Writes `report.md` to `--out` (default `results/acquire/2026-12-12-stages`).

#[path = "../tests/common/mod.rs"]
mod common;

use std::f64::consts::PI;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use common::{parallel, random_burst, Gauss, Qo100Link, FS};
use v5_dsp::acquisition::rate_line::{RateBand, RateLine, WindowSpectrum};
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::interp_complex;
use v5_dsp::rrc::rrc_taps;
use v5_dsp::types::Complex64;
use v5_phy::profile::{Profile, RRC_SPAN_SYM};
use v5_phy::rx::acquire::{template_symbols, Acquirer, Detection};
use v5_phy::QO100_FAMILY;

const WINDOW_S: f64 = 10.0;
const SNRS: [f64; 10] = [-8.0, -6.0, -4.0, -2.0, 0.0, 2.0, 4.0, 6.0, 10.0, 14.0];
const CFOS: [f64; 5] = [-280.0, -120.0, 0.0, 150.0, 280.0];
const DRIFTS: [f64; 5] = [-150.0, 60.0, 0.0, 190.0, -80.0];
/// Clock range of the line search (ppm).
const LINE_PPM: f64 = 250.0;
/// Line-ratio thresholds at which stage A presence is counted.
const LINE_K: [f64; 6] = [6.0, 8.0, 10.0, 12.0, 15.0, 20.0];
/// Coherent blocks per SF tried in stage C.
const BLOCKS: [usize; 3] = [16, 32, 64];
const PFA_S: usize = 600;

struct Args {
    out: PathBuf,
    jobs: usize,
    /// `all`, or `cpu`: only the per-step CPU of the receiver.
    part: String,
}

fn parse_args() -> Args {
    let mut a = Args {
        out: "results/acquire/2026-12-12-stages".into(),
        jobs: 4,
        part: "all".into(),
    };
    let v: Vec<String> = std::env::args().skip(1).collect();
    for kv in v.chunks(2) {
        match kv[0].as_str() {
            "--out" => a.out = kv[1].clone().into(),
            "--jobs" => a.jobs = kv[1].parse().expect("--jobs"),
            "--part" => a.part = kv[1].clone(),
            k => panic!("unknown option {k}"),
        }
    }
    a
}

// ---------------------------------------------------------------- stage A

/// Distinct symbol rates of the family (nominal centres).
fn rates() -> Vec<RateBand> {
    let mut v: Vec<RateBand> = Vec::new();
    for p in QO100_FAMILY.profiles.iter() {
        let b = RateBand {
            center_hz: p.centre_hz,
            symbol_rate: p.symbol_rate(),
            beta: p.beta,
        };
        if !v.contains(&b) {
            v.push(b);
        }
    }
    v
}

/// Stage A line of `rate` in `window`, the band moved by `cfo_hz`.
fn rate_line(window: &[f32], rate: &RateBand, cfo_hz: f64) -> RateLine {
    let band = RateBand {
        center_hz: rate.center_hz + cfo_hz,
        ..*rate
    };
    WindowSpectrum::new(window).rate_line(&band, LINE_PPM * 1e-6)
}

// ---------------------------------------------------------------- stage C

#[derive(Clone, Copy, Debug)]
struct Fit {
    start: f64,
    sfo_ppm: f64,
    cfo_hz: f64,
}

fn sample(w: &[f32], n: isize) -> f32 {
    if n < 0 || n as usize >= w.len() {
        0.0
    } else {
        w[n as usize]
    }
}

/// Data-aided timing/SFO/CFO of one SF from `init`, on `n_blocks` coherent
/// blocks of the known symbols.
fn da_refine(window: &[f32], p: &Profile, init: Fit, n_blocks: usize) -> Option<Fit> {
    let tmpl = template_symbols(p);
    let known: Vec<(usize, Complex64)> = tmpl
        .iter()
        .enumerate()
        .filter(|(_, a)| a.norm_sqr() > 0.0)
        .map(|(n, &a)| (n, a))
        .collect();
    let l_sf = tmpl.len();
    let taps = rrc_taps(p.beta, RRC_SPAN_SYM, p.sps);
    let half = (taps.len() / 2) as isize;
    let sps = p.sps as f64;
    let mut fit = init;
    for _outer in 0..2 {
        let e = fit.sfo_ppm * 1e-6;
        let t_sym = sps * (1.0 + e);
        let a = fit.start.floor() as isize - half - 4 * p.sps as isize;
        let b = (fit.start + l_sf as f64 * t_sym).ceil() as isize + half + 4 * p.sps as isize;
        let seg: Vec<f32> = (a..b).map(|n| sample(window, n)).collect();
        let fc = p.centre_hz / (1.0 + e) + fit.cfo_hz;
        let bb = matched_filter(&downmix(&seg, fc), &taps);
        let blk_of = |n: usize| (n * n_blocks / l_sf).min(n_blocks - 1);
        // Timing: Gauss-Newton on sum_b |z_b(u + v (t_b - t_mid))|^2.
        let (mut s0, mut t) = (fit.start - a as f64, t_sym);
        let t_mid = 0.5 * l_sf as f64;
        let h = sps / 8.0;
        let mut zs: Vec<(f64, Complex64)> = Vec::new();
        for _it in 0..4 {
            let mut z = vec![[Complex64::new(0.0, 0.0); 3]; n_blocks];
            let mut tb = vec![(0.0, 0usize); n_blocks];
            for &(n, s) in &known {
                let pos = s0 + n as f64 * t;
                let bk = blk_of(n);
                for (j, d) in [-h, 0.0, h].iter().enumerate() {
                    z[bk][j] += s.conj() * interp_complex(&bb, pos + d);
                }
                tb[bk].0 += n as f64;
                tb[bk].1 += 1;
            }
            let (mut h00, mut h01, mut h11, mut g0, mut g1) = (0.0, 0.0, 0.0, 0.0, 0.0);
            zs.clear();
            for (bk, zz) in z.iter().enumerate() {
                if tb[bk].1 == 0 {
                    continue;
                }
                let tc = tb[bk].0 / tb[bk].1 as f64 - t_mid; // symbols
                let d = (zz[2] - zz[0]) / (2.0 * h);
                let c = (zz[2] - zz[1] * 2.0 + zz[0]) / (h * h);
                let g = 2.0 * (zz[1].conj() * d).re;
                let hh = 2.0 * (d.norm_sqr() + (zz[1].conj() * c).re);
                h00 += hh;
                h01 += hh * tc;
                h11 += hh * tc * tc;
                g0 += g;
                g1 += g * tc;
                zs.push((tc, zz[1]));
            }
            let det = h00 * h11 - h01 * h01;
            if !(h00 < 0.0 && det > 0.0) {
                return None;
            }
            // [u; v] = -H^-1 g ; tau(tc) = u + v tc (samples, tc in symbols)
            let u = -(h11 * g0 - h01 * g1) / det;
            let v = -(-h01 * g0 + h00 * g1) / det;
            let u = u.clamp(-sps / 4.0, sps / 4.0);
            s0 += u - v * t_mid;
            t += v;
        }
        // CFO: weighted line of the block phases over time.
        let mut prev = 0.0;
        let mut pts: Vec<(f64, f64, f64)> = Vec::new();
        for (k, &(tc, z)) in zs.iter().enumerate() {
            let mut ph = z.arg();
            if k > 0 {
                while ph - prev > PI {
                    ph -= 2.0 * PI;
                }
                while ph - prev < -PI {
                    ph += 2.0 * PI;
                }
            }
            prev = ph;
            pts.push((tc * t, ph, z.norm_sqr()));
        }
        let sw: f64 = pts.iter().map(|p| p.2).sum();
        let mx = pts.iter().map(|p| p.2 * p.0).sum::<f64>() / sw;
        let my = pts.iter().map(|p| p.2 * p.1).sum::<f64>() / sw;
        let sxy: f64 = pts.iter().map(|p| p.2 * (p.0 - mx) * (p.1 - my)).sum();
        let sxx: f64 = pts.iter().map(|p| p.2 * (p.0 - mx).powi(2)).sum();
        let slope = sxy / sxx; // rad per sample
        fit = Fit {
            start: s0 + a as f64,
            sfo_ppm: (t / sps - 1.0) * 1e6,
            cfo_hz: fit.cfo_hz + slope * FS / (2.0 * PI),
        };
    }
    Some(fit)
}

// ---------------------------------------------------------------- study

struct Row {
    profile: usize,
    snr: f64,
    /// Own-rate line ratio and SFO error per SF window.
    line: Vec<(f64, f64)>,
    /// Largest line ratio of another rate.
    other: f64,
    /// Detection errors (sfo ppm, cfo Hz) of the current acquisition.
    det: Vec<(f64, f64)>,
    /// Stage C errors per block count, from the detection: (sfo, cfo).
    c_det: Vec<Vec<(f64, f64)>>,
    /// Stage C errors per block count, from a perturbed truth.
    c_true: Vec<Vec<(f64, f64)>>,
    c_fail: usize,
}

fn case(
    acq: &Acquirer,
    i: usize,
    snr: f64,
    cfo: f64,
    drift: f64,
    seed: u64,
    lw: f64,
    rate_hz_s: f64,
) -> Row {
    let p = &QO100_FAMILY.profiles[i];
    let link = Qo100Link {
        snr_db: snr,
        cfo_hz: cfo,
        cfo_rate_hz_s: rate_hz_s,
        linewidth_hz: lw,
        drift_ppm: drift,
        seed,
        rx_bw_hz: common::qo100_rx_bw_hz(p),
        rx_shift_hz: 0.0,
    };
    let silence = vec![0.0f32; (0.5 * FS) as usize];
    let cap = link.capture(p, &random_burst(p, 2, seed), &silence);
    let want_cfo = link.expected_cfo_hz(&cap);
    let w = (WINDOW_S * FS) as usize;
    let sps = p.sps as f64;
    let rates = rates();
    let own = rates
        .iter()
        .position(|r| r.symbol_rate == p.symbol_rate())
        .unwrap();
    let mut row = Row {
        profile: i,
        snr,
        line: Vec::new(),
        other: 0.0,
        det: Vec::new(),
        c_det: vec![Vec::new(); BLOCKS.len()],
        c_true: vec![Vec::new(); BLOCKS.len()],
        c_fail: 0,
    };
    for &t in &cap.sf_starts {
        let a = ((t as isize) - (w as isize) / 2)
            .clamp(0, (cap.audio.len() - w.min(cap.audio.len())) as isize) as usize;
        let win = &cap.audio[a..(a + w).min(cap.audio.len())];
        let tw = t - a as f64;
        let coarse = acq.coarse_cfo(win);
        for (k, r) in rates.iter().enumerate() {
            let slot = QO100_FAMILY
                .profiles
                .iter()
                .position(|q| q.symbol_rate() == r.symbol_rate)
                .unwrap();
            let l = rate_line(win, r, coarse[slot]);
            if k == own {
                row.line.push((l.ratio, l.sfo * 1e6 - cap.sfo_ppm));
            } else {
                row.other = row.other.max(l.ratio);
            }
        }
        // CFO at the SF centre (linear drift).
        let t_mid = (t + 0.5 * p.l_sf() as f64 * sps) / FS - 0.5;
        let want_mid = want_cfo + rate_hz_s * t_mid;
        let dets: Vec<Detection> = acq.acquire_with_threshold(win, 2.0);
        if let Some(d) = dets
            .iter()
            .find(|d| d.profile == p && (d.start - tw).abs() < sps)
        {
            row.det.push((d.sfo_ppm - cap.sfo_ppm, d.cfo_hz - want_cfo));
            for (bi, &nb) in BLOCKS.iter().enumerate() {
                let init = Fit {
                    start: d.start,
                    sfo_ppm: d.sfo_ppm,
                    cfo_hz: d.cfo_hz,
                };
                match da_refine(win, p, init, nb) {
                    Some(f) => row.c_det[bi].push((f.sfo_ppm - cap.sfo_ppm, f.cfo_hz - want_mid)),
                    None => row.c_fail += 1,
                }
            }
        }
        for (bi, &nb) in BLOCKS.iter().enumerate() {
            let init = Fit {
                start: tw + 0.2 * sps,
                sfo_ppm: cap.sfo_ppm + 30.0,
                cfo_hz: want_cfo + 0.3,
            };
            match da_refine(win, p, init, nb) {
                Some(f) => row.c_true[bi].push((f.sfo_ppm - cap.sfo_ppm, f.cfo_hz - want_mid)),
                None => row.c_fail += 1,
            }
        }
    }
    row
}

fn abs_stats(v: &[f64]) -> (f64, f64) {
    if v.is_empty() {
        return (f64::NAN, f64::NAN);
    }
    let mut a: Vec<f64> = v.iter().map(|x| x.abs()).collect();
    a.sort_by(f64::total_cmp);
    (a[a.len() / 2], a[a.len() - 1])
}

fn main() {
    let args = parse_args();
    std::fs::create_dir_all(&args.out).unwrap();
    let acq = Acquirer::new(QO100_FAMILY.profiles);
    if args.part == "cpu" {
        cpu_steps(&acq);
        return;
    }
    let t0 = Instant::now();
    let mut rep = String::from("# QO-100 acquisition in three stages: study\n\n");
    writeln!(rep, "Generated by `cargo run --release -p v5-phy --example stages_study`. Channel: the QO-100 link of `tests/common`. Receiver unchanged: stage A (symbol-rate line of the squared envelope) and stage C (data-aided refinement) are measured beside the current `rx::acquire`. Windows of {WINDOW_S} s centred on each of the 2 SFs of a burst; 5 CFOs in -280..+280 Hz, clocks -150..+190 ppm.\n").unwrap();

    // ---- detection sweep
    let cases: Vec<(usize, f64, f64, f64, u64)> = (0..QO100_FAMILY.profiles.len())
        .flat_map(|i| {
            SNRS.iter().enumerate().flat_map(move |(si, &snr)| {
                CFOS.iter().enumerate().map(move |(k, &cfo)| {
                    (
                        i,
                        snr,
                        cfo,
                        DRIFTS[(i + k + si) % 5],
                        8000 + 100 * i as u64 + 10 * si as u64 + k as u64,
                    )
                })
            })
        })
        .collect();
    let rows = parallel(&cases, args.jobs, |&(i, snr, cfo, drift, seed)| {
        case(&acq, i, snr, cfo, drift, seed, 0.0, 0.0)
    });
    eprintln!("[study] sweep done in {:.0} s", t0.elapsed().as_secs_f64());

    writeln!(
        rep,
        "## Stage A: symbol-rate line per profile and SNR (10 SF windows)\n"
    )
    .unwrap();
    writeln!(rep, "`line min / med` = own-rate line ratio (peak / median of reference cells 2-10 % off the rate); `other max` = largest ratio of the other three rates (confusion); `sfo err` = |line SFO - true| median / max (ppm); `@ k` = windows whose own line is >= k. Current detection for comparison: final detections at detection_k = {}.\n", QO100_FAMILY.carrier.detection_k).unwrap();
    let kh: Vec<String> = LINE_K.iter().map(|k| format!("@ {k}")).collect();
    writeln!(rep, "| profile | SNR | Es/N0 | line min | line med | other max | sfo err med | sfo err max | {} | template dets |", kh.join(" | ")).unwrap();
    writeln!(
        rep,
        "|---|---:|---:|---:|---:|---:|---:|---:|{}---:|",
        "---:|".repeat(LINE_K.len())
    )
    .unwrap();
    for (i, p) in QO100_FAMILY.profiles.iter().enumerate() {
        for &snr in &SNRS {
            let r: Vec<&Row> = rows
                .iter()
                .filter(|r| r.profile == i && r.snr == snr)
                .collect();
            let mut lr: Vec<f64> = r.iter().flat_map(|r| r.line.iter().map(|l| l.0)).collect();
            lr.sort_by(f64::total_cmp);
            let le: Vec<f64> = r.iter().flat_map(|r| r.line.iter().map(|l| l.1)).collect();
            let (em, ex) = abs_stats(&le);
            let other = r.iter().map(|r| r.other).fold(0.0, f64::max);
            let n = lr.len();
            let ks: Vec<String> = LINE_K
                .iter()
                .map(|&k| format!("{}/{n}", lr.iter().filter(|&&x| x >= k).count()))
                .collect();
            let dets = r.iter().map(|r| r.det.len()).sum::<usize>();
            let esn0 = snr + 10.0 * (2700.0 / p.symbol_rate()).log10();
            writeln!(rep, "| {} | {snr} | {esn0:.1} | {:.1} | {:.1} | {other:.1} | {em:.1} | {ex:.1} | {} | {dets}/{n} |", p.name, lr[0], lr[n / 2], ks.join(" | ")).unwrap();
        }
    }
    writeln!(rep).unwrap();

    writeln!(
        rep,
        "## Stage C: data-aided refinement (errors |x| median / max)\n"
    )
    .unwrap();
    writeln!(rep, "`det` = current acquisition (envelope line + sub-block phase). `C<n> det` = stage C started from that detection, n coherent blocks per SF. `C<n> true` = started from the truth + 0.2 symbol, +30 ppm, +0.3 Hz. CFO reference: the true CFO at the SF centre. Only SFs detected at k = 2 for `det` and `C det`.\n").unwrap();
    let mut hdr = String::from("| profile | SNR | det sfo (ppm) | det cfo (Hz) |");
    let mut sep = String::from("|---|---:|---:|---:|");
    for nb in BLOCKS {
        write!(
            hdr,
            " C{nb} det sfo | C{nb} det cfo | C{nb} true sfo | C{nb} true cfo |"
        )
        .unwrap();
        sep.push_str("---:|---:|---:|---:|");
    }
    hdr.push_str(" fails |");
    sep.push_str("---:|");
    writeln!(rep, "{hdr}\n{sep}").unwrap();
    let fmt = |v: &[(f64, f64)], k: usize, prec: usize| {
        let x: Vec<f64> = v.iter().map(|e| if k == 0 { e.0 } else { e.1 }).collect();
        let (m, mx) = abs_stats(&x);
        format!("{m:.prec$} / {mx:.prec$}")
    };
    for (i, p) in QO100_FAMILY.profiles.iter().enumerate() {
        for &snr in &SNRS {
            let r: Vec<&Row> = rows
                .iter()
                .filter(|r| r.profile == i && r.snr == snr)
                .collect();
            let det: Vec<(f64, f64)> = r.iter().flat_map(|r| r.det.iter().copied()).collect();
            let mut line = format!(
                "| {} | {snr} | {} | {} |",
                p.name,
                fmt(&det, 0, 1),
                fmt(&det, 1, 3)
            );
            for bi in 0..BLOCKS.len() {
                let cd: Vec<(f64, f64)> =
                    r.iter().flat_map(|r| r.c_det[bi].iter().copied()).collect();
                let ct: Vec<(f64, f64)> = r
                    .iter()
                    .flat_map(|r| r.c_true[bi].iter().copied())
                    .collect();
                write!(
                    line,
                    " {} | {} | {} | {} |",
                    fmt(&cd, 0, 1),
                    fmt(&cd, 1, 3),
                    fmt(&ct, 0, 1),
                    fmt(&ct, 1, 3)
                )
                .unwrap();
            }
            write!(line, " {} |", r.iter().map(|r| r.c_fail).sum::<usize>()).unwrap();
            writeln!(rep, "{line}").unwrap();
        }
    }
    writeln!(rep).unwrap();

    // ---- phase noise / drift (Q3-like)
    let pn_cases: Vec<(usize, f64, f64, f64, u64)> = (0..QO100_FAMILY.profiles.len())
        .flat_map(|i| {
            [4.0, 14.0].into_iter().flat_map(move |snr| {
                CFOS.iter().enumerate().map(move |(k, &cfo)| {
                    (
                        i,
                        snr,
                        cfo,
                        DRIFTS[(i + k) % 5],
                        9000 + 100 * i as u64 + k as u64 + snr as u64,
                    )
                })
            })
        })
        .collect();
    let pn_rows = parallel(&pn_cases, args.jobs, |&(i, snr, cfo, drift, seed)| {
        case(&acq, i, snr, cfo, drift, seed, 1.0, 0.3)
    });
    writeln!(
        rep,
        "## Phase noise and drift (linewidth 1 Hz, 0.3 Hz/s, Q3-like)\n"
    )
    .unwrap();
    writeln!(
        rep,
        "Same columns as above (stage A line, current detection, stage C from the detection).\n"
    )
    .unwrap();
    let mut hdr = String::from(
        "| profile | SNR | line min | line med | line sfo err max | det sfo | det cfo |",
    );
    let mut sep = String::from("|---|---:|---:|---:|---:|---:|---:|");
    for nb in BLOCKS {
        write!(hdr, " C{nb} det sfo | C{nb} det cfo |").unwrap();
        sep.push_str("---:|---:|");
    }
    writeln!(rep, "{hdr}\n{sep}").unwrap();
    for (i, p) in QO100_FAMILY.profiles.iter().enumerate() {
        for snr in [4.0, 14.0] {
            let r: Vec<&Row> = pn_rows
                .iter()
                .filter(|r| r.profile == i && r.snr == snr)
                .collect();
            let mut lr: Vec<f64> = r.iter().flat_map(|r| r.line.iter().map(|l| l.0)).collect();
            lr.sort_by(f64::total_cmp);
            let le: Vec<f64> = r.iter().flat_map(|r| r.line.iter().map(|l| l.1)).collect();
            let det: Vec<(f64, f64)> = r.iter().flat_map(|r| r.det.iter().copied()).collect();
            let mut line = format!(
                "| {} | {snr} | {:.1} | {:.1} | {:.1} | {} | {} |",
                p.name,
                lr[0],
                lr[lr.len() / 2],
                abs_stats(&le).1,
                fmt(&det, 0, 1),
                fmt(&det, 1, 3)
            );
            for bi in 0..BLOCKS.len() {
                let cd: Vec<(f64, f64)> =
                    r.iter().flat_map(|r| r.c_det[bi].iter().copied()).collect();
                write!(line, " {} | {} |", fmt(&cd, 0, 1), fmt(&cd, 1, 3)).unwrap();
            }
            writeln!(rep, "{line}").unwrap();
        }
    }
    writeln!(rep).unwrap();
    eprintln!(
        "[study] phase-noise part done in {:.0} s",
        t0.elapsed().as_secs_f64()
    );

    // ---- false lines
    let n = PFA_S * FS as usize;
    let link = |seed: u64| Qo100Link {
        snr_db: 20.0,
        cfo_hz: 0.0,
        cfo_rate_hz_s: 0.0,
        linewidth_hz: 0.0,
        drift_ppm: 0.0,
        seed,
        rx_bw_hz: common::QO100_BW_HZ,
        rx_shift_hz: 0.0,
    };
    let sources: Vec<(&str, Vec<f32>)> = vec![
        ("noise", link(901).run(&Gauss::new(900).vec(n), &[])),
        (
            "speech, 20 dB",
            link(903).run(&common::speech_like(n, 3), &[]),
        ),
    ];
    writeln!(
        rep,
        "## Stage A false lines ({PFA_S} s per source, windows of {WINDOW_S} s every 2 s)\n"
    )
    .unwrap();
    writeln!(
        rep,
        "Per rate: largest line ratio, and windows at or above each k.\n"
    )
    .unwrap();
    writeln!(
        rep,
        "| source | rate (Bd) | windows | max ratio | {} |",
        kh.join(" | ")
    )
    .unwrap();
    writeln!(rep, "|---|---:|---:|---:|{}", "---:|".repeat(LINE_K.len())).unwrap();
    let rs = rates();
    for (name, audio) in &sources {
        let (w, h) = ((WINDOW_S * FS) as usize, (2.0 * FS) as usize);
        let starts: Vec<usize> = (0..)
            .map(|i| i * h)
            .take_while(|a| a + w <= audio.len())
            .collect();
        let per: Vec<Vec<f64>> = parallel(&starts, args.jobs, |&a| {
            let win = &audio[a..a + w];
            let coarse = acq.coarse_cfo(win);
            rs.iter()
                .map(|r| {
                    let slot = QO100_FAMILY
                        .profiles
                        .iter()
                        .position(|q| q.symbol_rate() == r.symbol_rate)
                        .unwrap();
                    rate_line(win, r, coarse[slot]).ratio
                })
                .collect()
        });
        for (k, r) in rs.iter().enumerate() {
            let v: Vec<f64> = per.iter().map(|x| x[k]).collect();
            let mx = v.iter().copied().fold(0.0, f64::max);
            let ks: Vec<String> = LINE_K
                .iter()
                .map(|&t| v.iter().filter(|&&x| x >= t).count().to_string())
                .collect();
            writeln!(
                rep,
                "| {name} | {:.0} | {} | {mx:.1} | {} |",
                r.symbol_rate,
                v.len(),
                ks.join(" | ")
            )
            .unwrap();
        }
    }
    writeln!(rep).unwrap();

    // ---- CPU
    let w = (WINDOW_S * FS) as usize;
    let noise = link(5).run(&Gauss::new(4).vec(w), &[]);
    let p = QO100_FAMILY.profile_by_name("HIGH+").expect("profile");
    let l = Qo100Link {
        snr_db: 14.0,
        cfo_hz: -120.0,
        cfo_rate_hz_s: 0.0,
        linewidth_hz: 0.0,
        drift_ppm: 50.0,
        seed: 1,
        rx_bw_hz: common::QO100_BW_HZ,
        rx_shift_hz: 0.0,
    };
    let cap = l.capture(p, &random_burst(p, 3, 1), &[]);
    let burst = &cap.audio[FS as usize..FS as usize + w];
    let time = |f: &dyn Fn()| {
        let mut v: Vec<f64> = (0..9)
            .map(|_| {
                let t = Instant::now();
                f();
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        v.sort_by(f64::total_cmp);
        v[4]
    };
    let a_ms = time(&|| {
        let coarse = acq.coarse_cfo(&noise);
        for r in &rs {
            let slot = QO100_FAMILY
                .profiles
                .iter()
                .position(|q| q.symbol_rate() == r.symbol_rate)
                .unwrap();
            std::hint::black_box(rate_line(&noise, r, coarse[slot]));
        }
    });
    let acq_ms = time(&|| {
        std::hint::black_box(acq.acquire(&noise));
    });
    let acq_b_ms = time(&|| {
        std::hint::black_box(acq.acquire(burst));
    });
    let d = acq.acquire(burst);
    let c_ms = d.first().map_or(f64::NAN, |d| {
        time(&|| {
            std::hint::black_box(da_refine(
                burst,
                d.profile,
                Fit {
                    start: d.start,
                    sfo_ppm: d.sfo_ppm,
                    cfo_hz: d.cfo_hz,
                },
                32,
            ));
        })
    });
    writeln!(
        rep,
        "## CPU (this machine, one {WINDOW_S} s window, median of 9)\n"
    )
    .unwrap();
    writeln!(rep, "| step | ms |\n|---|---:|").unwrap();
    writeln!(
        rep,
        "| stage A, 4 rates (single thread, unoptimised: Goertzel-like DFT) | {a_ms:.1} |"
    )
    .unwrap();
    writeln!(rep, "| current acquire, 7 profiles, noise | {acq_ms:.1} |").unwrap();
    writeln!(
        rep,
        "| current acquire, 7 profiles, HIGH+ burst | {acq_b_ms:.1} |"
    )
    .unwrap();
    writeln!(rep, "| stage C, one SF, 32 blocks | {c_ms:.1} |").unwrap();
    writeln!(rep).unwrap();

    std::fs::write(args.out.join("report.md"), &rep).unwrap();
    eprintln!(
        "[study] done in {:.0} s -> {}",
        t0.elapsed().as_secs_f64(),
        args.out.display()
    );
    print!("{rep}");
}

/// Per-step CPU of `rx::acquire` on worker-sized windows (6.94 s), noise
/// and a HIGH8 burst at 40 dB, median of 9.
fn cpu_steps(acq: &Acquirer) {
    let w = (6.94 * FS) as usize;
    let p = &QO100_FAMILY.profiles[3];
    let l = Qo100Link {
        snr_db: 40.0,
        cfo_hz: -120.0,
        cfo_rate_hz_s: 0.0,
        linewidth_hz: 0.0,
        drift_ppm: 0.0,
        seed: 1,
        rx_bw_hz: common::QO100_BW_HZ,
        rx_shift_hz: 0.0,
    };
    let cap = l.capture(p, &random_burst(p, 3, 1), &[]);
    let burst = cap.audio[2 * FS as usize..2 * FS as usize + w].to_vec();
    let noise = Qo100Link { snr_db: 20.0, ..l }.run(&Gauss::new(4).vec(w), &[]);
    let time = |f: &dyn Fn()| {
        let mut v: Vec<f64> = (0..9)
            .map(|_| {
                let t = Instant::now();
                f();
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        v.sort_by(f64::total_cmp);
        v[4]
    };
    for (name, x) in [("noise", &noise), ("HIGH8 40 dB", &burst)] {
        let coarse = acq.coarse_cfo(x);
        let t_cfo = time(&|| {
            std::hint::black_box(acq.coarse_cfo(x));
        });
        let t_line = time(&|| {
            std::hint::black_box(acq.rate_lines(x, &coarse));
        });
        let t_corr = time(&|| {
            std::hint::black_box(acq.correlate(x));
        });
        let t_acq = time(&|| {
            std::hint::black_box(acq.acquire(x));
        });
        let n_det = acq.acquire(x).len();
        let n_cand = acq.candidates(x, QO100_FAMILY.carrier.detection_k).len();
        println!("{name}: coarse cfo {t_cfo:.1} ms, rate lines {t_line:.1} ms, select+correlate {t_corr:.1} ms, acquire {t_acq:.1} ms ({n_cand} candidates, {n_det} detections)");
    }
}

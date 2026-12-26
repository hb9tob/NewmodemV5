//! Window decoder figures on the linear `hb9mm` stand-in (`tests/common`):
//!
//! - `sweep`: every profile through S1, S4, S7 (+-105, +-200 ppm) and S9 at
//!   10-30 dB: SFs found, CTRL decoded, codeword success rate, wrong
//!   payloads, EVM, Es/N0 estimate against the true Es/N0, SFs that ran the
//!   decision-aided pass;
//! - `timing`: per-stage wall-clock time of `decode` on a window holding one
//!   HIGH++ superframe (acquire / resample / FFE / phase / demod / LDPC).
//!
//! ```text
//! cargo run --release -p v5-phy --example window_study -- \
//!     [--part sweep|timing|all] [--jobs 8] [--out results/window/report.md]
//! ```
//! The CPU budget of CLAUDE.md rule 9 is defined on a Raspberry Pi 4 with
//! `--profile release-fast`; run the timing part there.

#[path = "../tests/common/mod.rs"]
mod common;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use common::{s7, transmit, true_esn0_db, Scenario, FS, S1, S4, S9};
use v5_phy::ctrl::FLAG_META;
use v5_phy::profile::Profile;
use v5_phy::rx::symbols::StageTimes;
use v5_phy::rx::window::{CwKind, Prior, WindowDecoder};
use v5_phy::FM_FAMILY;

const SNRS: [f64; 5] = [10.0, 15.0, 20.0, 25.0, 30.0];
const N_SF: usize = 3;
const TIMING_RUNS: usize = 20;

struct Args {
    part: String,
    jobs: usize,
    out: Option<PathBuf>,
}

fn parse_args() -> Args {
    let mut a = Args {
        part: "all".into(),
        jobs: 8,
        out: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or_else(|| panic!("{k}: missing value"));
        match k.as_str() {
            "--part" => a.part = v,
            "--jobs" => a.jobs = v.parse().expect("--jobs"),
            "--out" => a.out = Some(v.into()),
            _ => panic!("unknown option {k}"),
        }
    }
    a
}

fn scenarios() -> Vec<Scenario> {
    vec![S1, S4, s7(105.0), s7(-105.0), s7(200.0), s7(-200.0), S9]
}

#[derive(Default)]
struct Point {
    sf_found: usize,
    ctrl_ok: usize,
    cw_sent: usize,
    cw_ok: usize,
    wrong: usize,
    evm_sum: f64,
    snr_true_sum: f64,
    snr_err_sum: f64,
    snr_err_max: f64,
    n_est: usize,
    refined: usize,
    recovered: usize,
}

fn case(dec: &WindowDecoder, p: &Profile, sc: &Scenario, snr: f64, seed: u64) -> Point {
    let run = transmit(p, sc, snr, N_SF, seed);
    let res = dec.decode(&run.cap.audio, 0, &Prior::default(), &[]);
    let mut pt = Point {
        refined: res.diagnostics.refined,
        recovered: res.diagnostics.recovered,
        ..Point::default()
    };
    for sf in &run.burst.superframes {
        pt.cw_sent += p.n_cw() + usize::from(sf.ctrl.has_flag(FLAG_META));
    }
    for r in &res.sfs {
        let Some(i) = run
            .cap
            .sf_starts
            .iter()
            .position(|&t| (r.start - t).abs() < p.sps as f64)
        else {
            continue;
        };
        pt.sf_found += 1;
        pt.ctrl_ok += usize::from(r.ctrl == Some(run.burst.superframes[i].ctrl));
        for cw in &r.cws {
            let truth: &[u8] = match cw.kind {
                CwKind::Meta => &run.meta,
                CwKind::Data { index, .. } => &run.packets[i * p.n_cw() + index as usize],
            };
            if cw.bytes == truth {
                pt.cw_ok += 1;
            } else {
                pt.wrong += 1;
            }
        }
        if r.snr_est_db.is_finite() {
            let truth = true_esn0_db(p, &run, i);
            let err = r.snr_est_db - truth;
            pt.snr_true_sum += truth;
            pt.snr_err_sum += err;
            pt.snr_err_max = pt.snr_err_max.max(err.abs());
            pt.evm_sum += r.evm_db;
            pt.n_est += 1;
        }
    }
    pt
}

fn sweep(args: &Args, out: &mut String) {
    let dec = WindowDecoder::new(FM_FAMILY.profiles);
    let mut cases = Vec::new();
    for (pi, _) in FM_FAMILY.profiles.iter().enumerate() {
        for (si, sc) in scenarios().into_iter().enumerate() {
            for (ki, &snr) in SNRS.iter().enumerate() {
                cases.push((pi, si, sc, snr, 1000 + (pi * 100 + si * 10 + ki) as u64));
            }
        }
    }
    let points = common::parallel(&cases, args.jobs, |&(pi, _, sc, snr, seed)| {
        case(&dec, &FM_FAMILY.profiles[pi], &sc, snr, seed)
    });

    let label = |sc: &Scenario| {
        if sc.name == "S7" {
            format!("S7 {:+.0}", sc.drift_ppm)
        } else {
            sc.name.to_string()
        }
    };
    writeln!(
        out,
        "## Codeword success (CW ok / CW sent, {N_SF} SFs per point)\n"
    )
    .unwrap();
    write!(out, "| profile | scenario |").unwrap();
    for snr in SNRS {
        write!(out, " {snr:.0} dB |").unwrap();
    }
    writeln!(out, "\n|---|---|{}", "---:|".repeat(SNRS.len())).unwrap();
    let n_sc = scenarios().len();
    for (pi, p) in FM_FAMILY.profiles.iter().enumerate() {
        for (si, sc) in scenarios().iter().enumerate() {
            write!(out, "| {} | {} |", p.name, label(sc)).unwrap();
            for ki in 0..SNRS.len() {
                let pt = &points[(pi * n_sc + si) * SNRS.len() + ki];
                write!(
                    out,
                    " {:.0} %{} |",
                    100.0 * pt.cw_ok as f64 / pt.cw_sent as f64,
                    if pt.wrong > 0 { " (WRONG)" } else { "" }
                )
                .unwrap();
            }
            writeln!(out).unwrap();
        }
    }

    writeln!(
        out,
        "\n## Detail per point\n\n| profile | scenario | SNR dB | SF | CTRL | CW ok/sent | wrong | \
         EVM dB | Es/N0 true dB | est - true dB (mean / max abs) | refined SFs | CWs recovered |\n\
         |---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    )
    .unwrap();
    for (&(pi, _, sc, snr, _), pt) in cases.iter().zip(&points) {
        let n = pt.n_est.max(1) as f64;
        writeln!(
            out,
            "| {} | {} | {snr:.0} | {}/{N_SF} | {} | {}/{} | {} | {:.1} | {:.1} | {:+.2} / {:.2} | {} | {} |",
            FM_FAMILY.profiles[pi].name,
            label(&sc),
            pt.sf_found,
            pt.ctrl_ok,
            pt.cw_ok,
            pt.cw_sent,
            pt.wrong,
            pt.evm_sum / n,
            pt.snr_true_sum / n,
            pt.snr_err_sum / n,
            pt.snr_err_max,
            pt.refined,
            pt.recovered
        )
        .unwrap();
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3 / TIMING_RUNS as f64
}

fn timing(out: &mut String) {
    let p = FM_FAMILY
        .profiles
        .iter()
        .find(|p| p.name == "HIGH++")
        .unwrap();
    // Three SFs; the window holds SF 1 (no META) with 0.3 s on each side.
    let run = transmit(p, &S1, 20.0, 3, 4242);
    let l_sf = (run.burst.superframes[1].map.len() * p.sps) as f64;
    let a = (run.cap.sf_starts[1] - 0.3 * FS) as usize;
    let b = (run.cap.sf_starts[1] + l_sf + 0.3 * FS) as usize;
    let window = &run.cap.audio[a..b];
    let dec = WindowDecoder::new(FM_FAMILY.profiles);
    let mut acc = StageTimes::default();
    for _ in 0..TIMING_RUNS {
        let res = dec.decode(window, a as u64, &Prior::default(), &[]);
        assert_eq!(res.sfs.len(), 1, "one SF expected");
        assert!(res.sfs[0].failed.is_empty(), "every CW must decode");
        let t = res.diagnostics.times;
        acc.acquire += t.acquire;
        acc.resample += t.resample;
        acc.ffe += t.ffe;
        acc.phase += t.phase;
        acc.demod += t.demod;
        acc.ldpc += t.ldpc;
    }
    let audio_s = window.len() as f64 / FS;
    let total = ms(acc.total());
    writeln!(
        out,
        "\n## Timing: one HIGH++ SF, window {audio_s:.2} s, all 8 profiles searched \
         (mean of {TIMING_RUNS} runs, {} build)\n\n| stage | ms |\n|---|---:|",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "optimised"
        }
    )
    .unwrap();
    for (name, d) in [
        ("acquire", acc.acquire),
        ("resample", acc.resample),
        ("FFE", acc.ffe),
        ("phase", acc.phase),
        ("demod", acc.demod),
        ("LDPC", acc.ldpc),
    ] {
        writeln!(out, "| {name} | {:.1} |", ms(d)).unwrap();
    }
    writeln!(
        out,
        "| **total** | **{total:.1}** |\n\nRealtime factor: {:.3} (total / window duration).",
        total / 1e3 / audio_s
    )
    .unwrap();
}

fn main() {
    let args = parse_args();
    let mut out = String::from("# Window decoder study (linear hb9mm stand-in)\n\n");
    if args.part == "sweep" || args.part == "all" {
        sweep(&args, &mut out);
    }
    if args.part == "timing" || args.part == "all" {
        timing(&mut out);
    }
    print!("{out}");
    if let Some(path) = &args.out {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("create output directory");
        }
        std::fs::write(path, &out).expect("write report");
    }
}

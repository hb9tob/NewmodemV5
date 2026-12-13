//! Acquisition study through the calibrated NBFM simulator
//! (`study/nbfm_channel_sim.py`, GNU Radio): detection rate, false alarms,
//! timing and SFO errors of `rx::acquire`, and the noise/speech statistics
//! behind `DETECTION_K`.
//!
//! ```text
//! cargo run --release -p v5-phy --example acquire_study -- \
//!     --python <python with GNU Radio + scipy> [--jobs 8] [--part all]
//! ```
//! Parts: `detect` (8 profiles x S1-S4 x 10..30 dB), `sfo` (clock offsets
//! at 15 dB, S1), `pfa` (300 s open-squelch noise, 300 s speech), `cpu`.
//! `qo100` (not in `all`): the QO-100 carrier policy through the Rust QO-100
//! link of `tests/common` (the bench's "P3" channel): false alarms on
//! 600 s of noise and 600 s of speech, peak ratios and errors of every
//! QO-100 profile over SNR and CFO, coarse CFO bias, CPU per window.
//! Writes `report.md` and `detections.csv` to `--out`
//! (default `results/acquire/<UTC date>`). Stateless sliding windows of
//! 10 s every 5 s, as a streaming RX would run them.

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use common::{civil_from_days, parallel, random_burst, read_wav, run_python, write_wav};
use v5_phy::modulate::{modulate_symbols, symbol0_sample, TxOptions};
use v5_phy::rx::acquire::{Acquirer, Detection};
use v5_phy::{FM_FAMILY, QO100_FAMILY};

const FS: f64 = 48_000.0;
const WINDOW_S: f64 = 10.0;
const HOP_S: f64 = 5.0;
const N_SF: usize = 4;
const SNRS: [f64; 5] = [10.0, 15.0, 20.0, 25.0, 30.0];
const SFOS: [f64; 7] = [-200.0, -105.0, -50.0, 0.0, 50.0, 105.0, 200.0];

struct Args {
    python: PathBuf,
    out: PathBuf,
    work: PathBuf,
    jobs: usize,
    part: String,
}

fn parse_args() -> Args {
    let mut a = Args {
        python: PathBuf::from("python"),
        out: PathBuf::new(),
        work: PathBuf::from("target/acquire-study"),
        jobs: 8,
        part: "all".into(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or_else(|| panic!("{k}: missing value"));
        match k.as_str() {
            "--python" => a.python = v.into(),
            "--out" => a.out = v.into(),
            "--work" => a.work = v.into(),
            "--jobs" => a.jobs = v.parse().expect("--jobs"),
            "--part" => a.part = v,
            _ => panic!("unknown option {k}"),
        }
    }
    if a.out.as_os_str().is_empty() {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
        a.out = PathBuf::from(format!("results/acquire/{y:04}-{m:02}-{d:02}"));
    }
    a
}

/// One simulated capture.
#[derive(Clone)]
struct Case {
    id: String,
    profile: usize,
    scenario: &'static str,
    snr: f64,
    drift_ppm: f64,
    seed: u64,
}

impl Case {
    fn stem(&self) -> String {
        format!(
            "{}-{}-{}-{:+}ppm-{}dB",
            self.id, FM_FAMILY.profiles[self.profile].name, self.scenario, self.drift_ppm, self.snr
        )
        .replace('+', "p")
        .replace('-', "_")
    }

    fn hops(&self) -> u32 {
        if self.scenario == "S4" {
            2
        } else {
            1
        }
    }
}

/// Simulator flags of the bench scenarios S1-S4 (bench/scenarios.toml).
fn scenario_flags(s: &str, speech20: &Path) -> Vec<String> {
    let speech = || {
        vec![
            "--prefix-wav".into(),
            speech20.display().to_string(),
            "--prefix-gain-db".into(),
            "-6".into(),
            "--prefix-gap".into(),
            "0.3".into(),
        ]
    };
    match s {
        "S1" => vec!["--start-delay".into(), "3".into()],
        "S2" => vec![
            "--start-delay".into(),
            "20".into(),
            "--gap".into(),
            "20@-20".into(),
        ],
        "S3" => {
            let mut v = speech();
            v.extend(["--start-delay".into(), "3".into()]);
            v
        }
        "S4" => {
            let mut v = speech();
            v.extend([
                "--start-delay".into(),
                "3".into(),
                "--hops".into(),
                "2".into(),
            ]);
            v
        }
        _ => unreachable!(),
    }
}

/// Result of one capture: detections in capture samples, truth landmarks.
struct Outcome {
    case: Case,
    dets: Vec<Detection>,
    /// Output position of CTRL sync symbol 0 of each SF, channel delay
    /// excluded.
    truth: Vec<f64>,
    sfo_true: f64,
    audio_s: f64,
    acquire_ms: f64,
    windows: usize,
}

fn scan(acq: &Acquirer, audio: &[f32]) -> (Vec<Detection>, usize, f64) {
    let (w, h) = ((WINDOW_S * FS) as usize, (HOP_S * FS) as usize);
    let mut out = Vec::new();
    let (mut a, mut n, mut ms) = (0usize, 0usize, 0.0f64);
    loop {
        let b = (a + w).min(audio.len());
        let t = Instant::now();
        let dets = acq.acquire(&audio[a..b]);
        ms += t.elapsed().as_secs_f64() * 1e3;
        n += 1;
        for mut d in dets.into_iter().filter(|d| d.template_inside) {
            d.start += a as f64;
            out.push(d);
        }
        if b == audio.len() {
            break;
        }
        a += h;
    }
    (out, n, ms)
}

fn simulate_and_scan(args: &Args, acq: &Acquirer, c: &Case, speech20: &Path) -> Outcome {
    let p = &FM_FAMILY.profiles[c.profile];
    let burst = random_burst(p, N_SF, c.seed);
    let tx = modulate_symbols(p, &burst.symbols, &TxOptions::default());
    let stem = c.stem();
    let tx_wav = args.work.join(format!("{stem}-tx.wav"));
    let rx_wav = args.work.join(format!("{stem}-rx.wav"));
    let info = args.work.join(format!("{stem}.json"));
    write_wav(&tx_wav, &tx);
    let mut cmd: Vec<String> = vec![
        "study/nbfm_channel_sim.py".into(),
        tx_wav.display().to_string(),
        rx_wav.display().to_string(),
        "--snr-db".into(),
        c.snr.to_string(),
        "--seed".into(),
        c.seed.to_string(),
        "--drift-ppm".into(),
        c.drift_ppm.to_string(),
        "--info-json".into(),
        info.display().to_string(),
    ];
    cmd.extend(scenario_flags(c.scenario, speech20));
    run_python(&args.python, &cmd);
    let audio = read_wav(&rx_wav);
    let j: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&info).unwrap()).unwrap();
    let burst_in = j["burst_start_s"].as_f64().unwrap() * FS;
    let d = c.drift_ppm * 1e-6;
    let truth = burst
        .superframes
        .iter()
        .map(|sf| (burst_in + (sf.start * p.sps + symbol0_sample(p)) as f64) / (1.0 - d))
        .collect();
    let (dets, windows, acquire_ms) = scan(acq, &audio);
    let _ = std::fs::remove_file(&tx_wav);
    let _ = std::fs::remove_file(&rx_wav);
    Outcome {
        case: c.clone(),
        dets,
        truth,
        sfo_true: d / (1.0 - d) * 1e6,
        audio_s: audio.len() as f64 / FS,
        acquire_ms,
        windows,
    }
}

/// Per-SF matching after the channel delay is known.
struct Scored {
    found: usize,
    total: usize,
    false_alarms: usize,
    timing_err_sym: Vec<f64>,
    sfo_err: Vec<f64>,
    ctrl_ok: usize,
    ratios: Vec<f64>,
}

/// Offsets (detection - truth) of the detections of the right profile
/// within L_SF/4 of a truth SF.
fn raw_offsets(o: &Outcome) -> Vec<f64> {
    let p = &FM_FAMILY.profiles[o.case.profile];
    let tol = (p.l_sf() * p.sps) as f64 / 4.0;
    o.dets
        .iter()
        .filter(|d| d.profile.index == p.index)
        .filter_map(|d| o.truth.iter().map(|&t| d.start - t).find(|e| e.abs() < tol))
        .collect()
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

fn score(o: &Outcome, delay: f64) -> Scored {
    let p = &FM_FAMILY.profiles[o.case.profile];
    let sps = p.sps as f64;
    let mut s = Scored {
        found: 0,
        total: o.truth.len(),
        false_alarms: 0,
        timing_err_sym: Vec::new(),
        sfo_err: Vec::new(),
        ctrl_ok: 0,
        ratios: Vec::new(),
    };
    let matches =
        |d: &Detection, t: f64| d.profile.index == p.index && (d.start - t - delay).abs() < sps;
    for &t in &o.truth {
        let hits: Vec<&Detection> = o.dets.iter().filter(|d| matches(d, t)).collect();
        if !hits.is_empty() {
            s.found += 1;
        }
        for d in hits {
            s.timing_err_sym.push((d.start - t - delay) / sps);
            s.sfo_err.push(d.sfo_ppm - o.sfo_true);
            s.ctrl_ok += d.ctrl.is_some() as usize;
            s.ratios.push(d.ratio);
        }
    }
    s.false_alarms = o
        .dets
        .iter()
        .filter(|d| o.truth.iter().all(|&t| !matches(d, t)))
        .count();
    s
}

fn stats(v: &[f64]) -> (f64, f64, f64) {
    if v.is_empty() {
        return (f64::NAN, f64::NAN, f64::NAN);
    }
    let n = v.len() as f64;
    let mean = v.iter().sum::<f64>() / n;
    let rms = (v.iter().map(|x| x * x).sum::<f64>() / n).sqrt();
    let max = v.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    (mean, rms, max)
}

/// Channel delay per (profile, hops): median offset over the clean,
/// zero-drift captures at >= 20 dB.
fn delays(outs: &[Outcome]) -> BTreeMap<(usize, u32), f64> {
    let mut acc: BTreeMap<(usize, u32), Vec<f64>> = BTreeMap::new();
    for o in outs
        .iter()
        .filter(|o| o.case.snr >= 20.0 && o.case.drift_ppm == 0.0)
    {
        acc.entry((o.case.profile, o.case.hops()))
            .or_default()
            .extend(raw_offsets(o));
    }
    acc.into_iter()
        .filter_map(|(k, v)| median(v).map(|m| (k, m)))
        .collect()
}

fn part_detect(
    args: &Args,
    acq: &Acquirer,
    speech20: &Path,
    report: &mut String,
    csv: &mut String,
) {
    let mut cases = Vec::new();
    for (pi, _) in FM_FAMILY.profiles.iter().enumerate() {
        for (si, sc) in ["S1", "S2", "S3", "S4"].iter().enumerate() {
            for (k, &snr) in SNRS.iter().enumerate() {
                cases.push(Case {
                    id: "det".into(),
                    profile: pi,
                    scenario: sc,
                    snr,
                    drift_ppm: 0.0,
                    seed: 1000 + 100 * pi as u64 + 10 * si as u64 + k as u64,
                });
            }
        }
    }
    eprintln!("[study] detect: {} captures", cases.len());
    let outs = parallel(&cases, args.jobs, |c| {
        let o = simulate_and_scan(args, acq, c, speech20);
        eprintln!("[study] {} done", c.stem());
        o
    });
    let delay = delays(&outs);
    writeln!(report, "## Detection (S1-S4, 0 ppm)\n").unwrap();
    writeln!(
        report,
        "{N_SF} SFs per burst; cell = SFs found / sent, false alarms in brackets when > 0.\n"
    )
    .unwrap();
    writeln!(report, "| profile | scenario | delay (samples) | 10 dB | 15 dB | 20 dB | 25 dB | 30 dB | timing rms / max (sym) | CTRL ok | min ratio |").unwrap();
    writeln!(report, "|---|---|---:|---|---|---|---|---|---|---:|---:|").unwrap();
    for (pi, p) in FM_FAMILY.profiles.iter().enumerate() {
        for sc in ["S1", "S2", "S3", "S4"] {
            let row: Vec<&Outcome> = outs
                .iter()
                .filter(|o| o.case.profile == pi && o.case.scenario == sc)
                .collect();
            let hops = if sc == "S4" { 2 } else { 1 };
            let dl = delay.get(&(pi, hops)).copied().unwrap_or(0.0);
            let mut cells = Vec::new();
            let (mut terr, mut ctrl, mut ndet, mut ratios) = (Vec::new(), 0, 0, Vec::new());
            for o in &row {
                let s = score(o, dl);
                cells.push(if s.false_alarms > 0 {
                    format!("{}/{} ({})", s.found, s.total, s.false_alarms)
                } else {
                    format!("{}/{}", s.found, s.total)
                });
                terr.extend(&s.timing_err_sym);
                ctrl += s.ctrl_ok;
                ndet += s.timing_err_sym.len();
                ratios.extend(&s.ratios);
                for d in &o.dets {
                    writeln!(
                        csv,
                        "{},{},{},{},{:.0},{},{:.3},{:.3},{:.3},{:.4},{:.3},{}",
                        o.case.id,
                        p.name,
                        sc,
                        o.case.snr,
                        o.case.drift_ppm,
                        d.profile.name,
                        d.start,
                        d.sfo_ppm,
                        d.ratio,
                        d.rho,
                        d.fit_residual,
                        d.ctrl.is_some()
                    )
                    .unwrap();
                }
            }
            let (_, rms, max) = stats(&terr);
            let rmin = ratios.iter().fold(f64::INFINITY, |m: f64, &r| m.min(r));
            writeln!(
                report,
                "| {} | {sc} | {dl:.1} | {} | {rms:.3} / {max:.3} | {ctrl}/{ndet} | {rmin:.1} |",
                p.name,
                cells.join(" | ")
            )
            .unwrap();
        }
    }
    let total_fa: usize = outs
        .iter()
        .map(|o| {
            let hops = o.case.hops();
            score(
                o,
                delay.get(&(o.case.profile, hops)).copied().unwrap_or(0.0),
            )
            .false_alarms
        })
        .sum();
    let (ms, win, secs) = outs.iter().fold((0.0, 0usize, 0.0), |a, o| {
        (a.0 + o.acquire_ms, a.1 + o.windows, a.2 + o.audio_s)
    });
    writeln!(
        report,
        "\nFalse alarms over all detection captures: {total_fa}. Acquisition: {:.1} ms per window on average ({win} windows, {secs:.0} s of audio).\n",
        ms / win.max(1) as f64
    )
    .unwrap();
}

fn part_sfo(args: &Args, acq: &Acquirer, speech20: &Path, report: &mut String, csv: &mut String) {
    let mut cases = Vec::new();
    for (pi, _) in FM_FAMILY.profiles.iter().enumerate() {
        for (k, &d) in SFOS.iter().enumerate() {
            cases.push(Case {
                id: "sfo".into(),
                profile: pi,
                scenario: "S1",
                snr: 15.0,
                drift_ppm: d,
                seed: 5000 + 10 * pi as u64 + k as u64,
            });
        }
    }
    eprintln!("[study] sfo: {} captures", cases.len());
    let outs = parallel(&cases, args.jobs, |c| {
        let o = simulate_and_scan(args, acq, c, speech20);
        eprintln!("[study] {} done", c.stem());
        o
    });
    // Delay from the 0 ppm capture of each profile.
    let delay: BTreeMap<usize, f64> = outs
        .iter()
        .filter(|o| o.case.drift_ppm == 0.0)
        .filter_map(|o| median(raw_offsets(o)).map(|m| (o.case.profile, m)))
        .collect();
    writeln!(report, "## SFO (S1, 15 dB)\n").unwrap();
    writeln!(report, "Cell = SFO error mean / max |error| (ppm), SFs found in brackets when not all; last column: timing max |error| (symbols) over the row.\n").unwrap();
    let head: Vec<String> = SFOS.iter().map(|d| format!("{d:+} ppm")).collect();
    writeln!(
        report,
        "| profile | {} | timing max (sym) |",
        head.join(" | ")
    )
    .unwrap();
    writeln!(report, "|---|{}---:|", "---|".repeat(SFOS.len())).unwrap();
    for (pi, p) in FM_FAMILY.profiles.iter().enumerate() {
        let dl = delay.get(&pi).copied().unwrap_or(0.0);
        let mut cells = Vec::new();
        let mut tmax = 0.0f64;
        for o in outs.iter().filter(|o| o.case.profile == pi) {
            let s = score(o, dl);
            let (mean, _, max) = stats(&s.sfo_err);
            let (_, _, tm) = stats(&s.timing_err_sym);
            if tm.is_finite() {
                tmax = tmax.max(tm);
            }
            cells.push(if s.found == s.total {
                format!("{mean:+.2} / {max:.2}")
            } else {
                format!("{mean:+.2} / {max:.2} ({}/{})", s.found, s.total)
            });
            for d in &o.dets {
                writeln!(
                    csv,
                    "{},{},S1,{},{:.0},{},{:.3},{:.3},{:.3},{:.4},{:.3},{}",
                    o.case.id,
                    p.name,
                    o.case.snr,
                    o.case.drift_ppm,
                    d.profile.name,
                    d.start,
                    d.sfo_ppm,
                    d.ratio,
                    d.rho,
                    d.fit_residual,
                    d.ctrl.is_some()
                )
                .unwrap();
            }
        }
        writeln!(report, "| {} | {} | {tmax:.3} |", p.name, cells.join(" | ")).unwrap();
    }
    writeln!(report).unwrap();
}

/// Seconds of noise and of speech for the false-alarm part.
const PFA_S: u32 = 300;
/// Thresholds at which the final detections (after the sub-block fit) are
/// counted on noise and speech.
const PFA_K: [f64; 5] = [3.0, 4.0, 5.0, 6.0, FM_FAMILY.carrier.detection_k];

/// Noise and speech, no modem signal: final detections at several
/// thresholds (the sub-block fit rejects what the threshold lets through),
/// largest candidate ratio, and the per-lag exceedance of metric / median.
fn part_pfa(args: &Args, acq: &Acquirer, speech: &Path, report: &mut String) {
    let zeros = args.work.join("zeros.wav");
    write_wav(&zeros, &vec![0.0; PFA_S as usize * FS as usize]);
    let gap = format!("{PFA_S}@0");
    let sources = [
        (
            "open-squelch noise (carrier off)",
            zeros.clone(),
            vec!["--if-noise".to_string(), "0.1".into(), "--gap".into(), gap],
        ),
        (
            "speech, 20 dB",
            speech.to_path_buf(),
            vec!["--snr-db".to_string(), "20".into()],
        ),
        (
            "speech over 2 hops, 20 dB",
            speech.to_path_buf(),
            vec![
                "--snr-db".to_string(),
                "20".into(),
                "--hops".into(),
                "2".into(),
            ],
        ),
    ];
    writeln!(
        report,
        "## False alarms on noise and speech ({PFA_S} s each)
"
    )
    .unwrap();
    let step_s = 2.0;
    let n_win = ((PFA_S as f64 - WINDOW_S) / step_s) as usize + 1;
    writeln!(report, "No modem signal. Windows of {WINDOW_S} s every {step_s} s ({n_win} per source), all 8 profiles. `dets @ k` = final detections (after the sub-block fit) over all windows with the threshold at k; `max ratio` = largest candidate ratio; `P(r > k)` = fraction of trace lags whose metric exceeds k x the median of their trace.
").unwrap();
    let kh: Vec<String> = PFA_K.iter().map(|k| format!("dets @ {k}")).collect();
    writeln!(
        report,
        "| source | {} | max ratio | P(r > 3) | P(r > 4) | P(r > 5) |",
        kh.join(" | ")
    )
    .unwrap();
    writeln!(
        report,
        "|---|{}---:|---:|---:|---:|",
        "---:|".repeat(PFA_K.len())
    )
    .unwrap();
    for (k, (name, input, flags)) in sources.iter().enumerate() {
        let out = args.work.join(format!("pfa{k}.wav"));
        let mut cmd = vec![
            "study/nbfm_channel_sim.py".to_string(),
            input.display().to_string(),
            out.display().to_string(),
            "--seed".into(),
            (900 + k).to_string(),
            "--start-delay".into(),
            "0".into(),
        ];
        cmd.extend(flags.iter().cloned());
        run_python(&args.python, &cmd);
        let audio = read_wav(&out);
        let (w, h) = ((WINDOW_S * FS) as usize, (step_s * FS) as usize);
        let mut dets = [0usize; PFA_K.len()];
        let mut max_ratio = 0.0f64;
        let (mut lags, mut exceed) = (0usize, [0usize; 3]);
        let mut a = 0;
        while a + w <= audio.len() {
            let win = &audio[a..a + w];
            // The refinement does not depend on the threshold: one pass at
            // the lowest threshold, then count by ratio.
            for d in acq.acquire_with_threshold(win, PFA_K[0]) {
                for (n, &kk) in dets.iter_mut().zip(&PFA_K) {
                    *n += (d.ratio >= kk) as usize;
                }
            }
            for c in acq.candidates(win, 0.0) {
                max_ratio = max_ratio.max(c.ratio);
            }
            for tr in acq.correlate(win) {
                let mut v: Vec<f32> = tr.metric.iter().copied().filter(|&x| x > 0.0).collect();
                if v.is_empty() {
                    continue;
                }
                let mid = v.len() / 2;
                let med = *v.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1 as f64;
                lags += v.len();
                for (e, kk) in exceed.iter_mut().zip([3.0, 4.0, 5.0]) {
                    *e += v.iter().filter(|&&x| x as f64 > kk * med).count();
                }
            }
            a += h;
        }
        let pr: Vec<String> = exceed
            .iter()
            .map(|&e| format!("{:.1e}", e as f64 / lags.max(1) as f64))
            .collect();
        let ds: Vec<String> = dets.iter().map(|d| d.to_string()).collect();
        writeln!(
            report,
            "| {name} | {} | {max_ratio:.2} | {} |",
            ds.join(" | "),
            pr.join(" | ")
        )
        .unwrap();
        let _ = std::fs::remove_file(&out);
    }
    let _ = std::fs::remove_file(&zeros);
    writeln!(report).unwrap();
}

fn part_cpu(acq: &Acquirer, report: &mut String) {
    let p = &FM_FAMILY.profiles[5];
    let ch = common::Channel {
        hops: 1,
        snr_db: 15.0,
        drift_ppm: 50.0,
        seed: 1,
    };
    let cap = ch.capture(p, &random_burst(p, 3, 1), &[]);
    let win = &cap.audio[FS as usize..(11.0 * FS) as usize];
    let noise = common::Gauss::new(3).vec(win.len());
    writeln!(
        report,
        "## CPU (one 10 s window, all 8 profiles, this machine)\n"
    )
    .unwrap();
    writeln!(
        report,
        "| input | acquire (ms, best of 10) | correlation bank alone (ms) |"
    )
    .unwrap();
    writeln!(report, "|---|---:|---:|").unwrap();
    for (name, x) in [("HIGH+ burst, 15 dB, +50 ppm", win), ("noise", &noise[..])] {
        let (mut best, mut bank) = (f64::MAX, f64::MAX);
        for _ in 0..10 {
            let t = Instant::now();
            std::hint::black_box(acq.acquire(x));
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            std::hint::black_box(acq.correlate(x));
            bank = bank.min(t.elapsed().as_secs_f64() * 1e3);
        }
        writeln!(report, "| {name} | {best:.1} | {bank:.1} |").unwrap();
    }
    writeln!(report).unwrap();
    part_stream(acq, report);
}

/// Real-time load of the search on a continuous 48 kHz stream: sliding
/// stateless windows of WINDOW_S every HOP_S, one thread, all 8 profiles.
/// Load = processing time / stream duration.
fn part_stream(acq: &Acquirer, report: &mut String) {
    // Stream A: every profile in turn (2 SF each), separated by speech.
    let mut traffic = Vec::new();
    for (i, p) in FM_FAMILY.profiles.iter().enumerate() {
        let ch = common::Channel {
            hops: 1,
            snr_db: 15.0,
            drift_ppm: [-105.0, 50.0, 200.0, -50.0][i % 4],
            seed: 500 + i as u64,
        };
        let gap = common::speech_like((4.0 * FS) as usize, 600 + i as u64);
        traffic.extend(
            ch.capture(p, &random_burst(p, 2, 500 + i as u64), &gap)
                .audio,
        );
    }
    // Stream B: open-squelch noise only, same length.
    let quiet = common::Channel {
        hops: 1,
        snr_db: 20.0,
        drift_ppm: 0.0,
        seed: 700,
    }
    .run(&common::Gauss::new(701).vec(traffic.len()), &[]);
    writeln!(
        report,
        "## Real-time load (continuous 48 kHz stream, {WINDOW_S} s windows every {HOP_S} s, 1 thread, this machine)\n"
    )
    .unwrap();
    writeln!(
        report,
        "| stream | duration (s) | windows | detections | mean ms/window | max ms/window | load (% of one core) |"
    )
    .unwrap();
    writeln!(report, "|---|---:|---:|---:|---:|---:|---:|").unwrap();
    for (name, x) in [
        ("8 profiles x 2 SF + speech gaps", &traffic),
        ("noise only", &quiet),
    ] {
        let (w, h) = ((WINDOW_S * FS) as usize, (HOP_S * FS) as usize);
        let (mut a, mut times, mut n_det) = (0usize, Vec::new(), 0usize);
        // Steady state: one hop of new audio per window, as in a live stream.
        while a + w <= x.len() {
            let t = Instant::now();
            n_det += std::hint::black_box(acq.acquire(&x[a..a + w])).len();
            times.push(t.elapsed().as_secs_f64() * 1e3);
            a += h;
        }
        let total: f64 = times.iter().sum();
        let max = times.iter().cloned().fold(0.0, f64::max);
        let processed_s = times.len() as f64 * HOP_S;
        writeln!(
            report,
            "| {name} | {:.0} | {} | {n_det} | {:.1} | {max:.1} | {:.2} |",
            x.len() as f64 / FS,
            times.len(),
            total / times.len() as f64,
            100.0 * total / (processed_s * 1e3)
        )
        .unwrap();
    }
    writeln!(report).unwrap();
}

fn main() {
    let args = parse_args();
    std::fs::create_dir_all(&args.work).unwrap();
    std::fs::create_dir_all(&args.out).unwrap();
    let acq = Acquirer::new(FM_FAMILY.profiles);
    let speech = |secs: u32, seed: u32| {
        let path = std::path::absolute(args.work.join(format!("speech{secs}-{seed}.wav"))).unwrap();
        if !path.exists() {
            run_python(
                &args.python,
                &[
                    "study/gen_speech_like.py".into(),
                    path.display().to_string(),
                    "--duration".into(),
                    secs.to_string(),
                    "--seed".into(),
                    seed.to_string(),
                ],
            );
        }
        path
    };
    let speech20 = speech(20, 1);
    let mut report = String::from("# Acquisition study (rx::acquire)\n\n");
    writeln!(report, "Generated by `cargo run --release -p v5-phy --example acquire_study`. Channel: `study/nbfm_channel_sim.py`, preset hb9mm (S1 clean, S2 20 s open-squelch noise before, S3 20 s speech before, S4 S3 over 2 hops). Stateless windows of {WINDOW_S} s every {HOP_S} s; detection_k = {}.\n", FM_FAMILY.carrier.detection_k).unwrap();
    let mut csv =
        String::from("part,profile,scenario,snr_db,drift_ppm,detected,start,sfo_ppm,ratio,rho,fit_residual,ctrl_ok\n");
    let all = args.part == "all";
    let t = Instant::now();
    if all || args.part == "cpu" {
        part_cpu(&acq, &mut report);
    }
    if all || args.part == "pfa" {
        part_pfa(&args, &acq, &speech(PFA_S, 2), &mut report);
    }
    if all || args.part == "sfo" {
        part_sfo(&args, &acq, &speech20, &mut report, &mut csv);
    }
    if all || args.part == "detect" {
        part_detect(&args, &acq, &speech20, &mut report, &mut csv);
    }
    if args.part == "qo100" {
        report = String::from("# Acquisition study, QO-100 carrier policy (rx::acquire)\n\n");
        let qo = Acquirer::new(QO100_FAMILY.profiles);
        let c = QO100_FAMILY.carrier;
        writeln!(report, "Generated by `cargo run --release -p v5-phy --example acquire_study -- --part qo100`. Channel: the QO-100 link of `tests/common` (Pluto USB 2.7 kHz TX/RX filters, CFO, AWGN by SNR in 2.7 kHz, SFO). Policy: m_det = {}, CFO search +-{} Hz, grid span +-{} Hz around the coarse estimate (+ fc x 200 ppm), detection_k = {}, prior_k = {}. Stateless windows of {WINDOW_S} s.\n", c.m_det, c.cfo_search_hz, c.cfo_grid_span_hz, c.detection_k, c.prior_k).unwrap();
        writeln!(
            report,
            "| profile | grid step (Hz) | hypotheses |\n|---|---:|---:|"
        )
        .unwrap();
        for (i, p) in QO100_FAMILY.profiles.iter().enumerate() {
            let (step, n) = qo.hypothesis_grid(i);
            writeln!(report, "| {} | {step:.3} | {n} |", p.name).unwrap();
        }
        writeln!(report).unwrap();
        part_qo100_cpu(&qo, &acq, &mut report);
        part_qo100_detect(&args, &qo, &mut report);
        part_qo100_pfa(&args, &qo, &speech(QO100_PFA_S, 3), &mut report);
    }
    std::fs::write(args.out.join("report.md"), &report).unwrap();
    std::fs::write(args.out.join("detections.csv"), &csv).unwrap();
    eprintln!(
        "[study] done in {:.0} s -> {}",
        t.elapsed().as_secs_f64(),
        args.out.display()
    );
    print!("{report}");
}

/// Seconds of noise and of speech for the QO-100 false-alarm part.
const QO100_PFA_S: u32 = 600;
/// Thresholds at which QO-100 final detections are counted.
const QO100_K: [f64; 8] = [2.0, 2.5, 3.0, 3.5, 4.0, 4.5, 5.0, 6.0];

/// QO-100 false alarms: open-receiver noise (white noise through the
/// link) and speech at 20 dB, windows of WINDOW_S every 2 s, all 7
/// profiles; final detections at several thresholds and the largest
/// candidate ratio per source.
fn part_qo100_pfa(args: &Args, acq: &Acquirer, speech: &Path, report: &mut String) {
    let n = QO100_PFA_S as usize * FS as usize;
    let link = |seed: u64| common::Qo100Link {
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
        ("noise", link(901).run(&common::Gauss::new(900).vec(n), &[])),
        ("speech, 20 dB", link(903).run(&read_wav(speech)[..n], &[])),
    ];
    let step_s = 2.0;
    writeln!(
        report,
        "## QO-100 false alarms ({QO100_PFA_S} s per source)\n"
    )
    .unwrap();
    writeln!(report, "No modem signal. Windows of {WINDOW_S} s every {step_s} s, all 7 profiles. `dets @ k` = final detections (after the sub-block fit and the CTRL profile check) over all windows; `max ratio` = largest candidate ratio; `ctrl` = final detections at the lowest k whose CTRL decoded.\n").unwrap();
    let kh: Vec<String> = QO100_K.iter().map(|k| format!("dets @ {k}")).collect();
    writeln!(
        report,
        "| source | windows | {} | ctrl | max ratio | max ratio per profile |",
        kh.join(" | ")
    )
    .unwrap();
    writeln!(
        report,
        "|---|---:|{}---:|---:|---|",
        "---:|".repeat(QO100_K.len())
    )
    .unwrap();
    for (name, audio) in &sources {
        let (w, h) = ((WINDOW_S * FS) as usize, (step_s * FS) as usize);
        let starts: Vec<usize> = (0..)
            .map(|i| i * h)
            .take_while(|a| a + w <= audio.len())
            .collect();
        let per: Vec<(Vec<f64>, Vec<f64>, usize)> = parallel(&starts, args.jobs.min(4), |&a| {
            let win = &audio[a..a + w];
            let dets: Vec<f64> = acq
                .acquire_with_threshold(win, QO100_K[0])
                .iter()
                .map(|d| d.ratio)
                .collect();
            let ctrl = acq
                .acquire_with_threshold(win, QO100_K[0])
                .iter()
                .filter(|d| d.ctrl.is_some())
                .count();
            let mut best = vec![0.0f64; QO100_FAMILY.profiles.len()];
            for c in acq.candidates(win, 0.0) {
                let slot = QO100_FAMILY
                    .profiles
                    .iter()
                    .position(|p| p.index == c.profile_index)
                    .expect("QO-100 profile");
                let b = &mut best[slot];
                *b = b.max(c.ratio);
            }
            (dets, best, ctrl)
        });
        let mut dets = [0usize; QO100_K.len()];
        let mut best = vec![0.0f64; QO100_FAMILY.profiles.len()];
        let mut ctrl = 0;
        for (d, b, c) in &per {
            for r in d {
                for (n, &k) in dets.iter_mut().zip(&QO100_K) {
                    *n += (*r >= k) as usize;
                }
            }
            for (x, y) in best.iter_mut().zip(b) {
                *x = x.max(*y);
            }
            ctrl += c;
        }
        let max = best.iter().copied().fold(0.0, f64::max);
        let ds: Vec<String> = dets.iter().map(|d| d.to_string()).collect();
        let bp: Vec<String> = QO100_FAMILY
            .profiles
            .iter()
            .zip(&best)
            .map(|(p, b)| format!("{} {b:.2}", p.name))
            .collect();
        writeln!(
            report,
            "| {name} | {} | {} | {ctrl} | {max:.2} | {} |",
            starts.len(),
            ds.join(" | "),
            bp.join(", ")
        )
        .unwrap();
    }
    writeln!(report).unwrap();
}

/// QO-100 detection: every profile, SNR in 2.7 kHz x CFO, a clock offset,
/// 2 SFs after 0.5 s of silence, one window per SF (the SF centred in a
/// WINDOW_S window). Peak ratio of the true SF (candidate before any
/// check), final detections (sub-block fit, CTRL profile) at every
/// threshold of QO100_K, CTRL, CFO / SFO / timing errors, coarse CFO bias.
fn part_qo100_detect(args: &Args, acq: &Acquirer, report: &mut String) {
    const SNRS_QO: [f64; 10] = [-8.0, -6.0, -4.0, -2.0, 0.0, 2.0, 4.0, 6.0, 10.0, 14.0];
    const CFOS_QO: [f64; 5] = [-280.0, -120.0, 0.0, 150.0, 280.0];
    const DRIFTS_QO: [f64; 5] = [-150.0, 60.0, 0.0, 190.0, -80.0];
    struct Row {
        profile: usize,
        snr: f64,
        ratios: Vec<f64>,
        det: [usize; QO100_K.len()],
        ctrl: usize,
        e_cfo: f64,
        e_sfo: f64,
        e_t: f64,
        bias: f64,
    }
    let cases: Vec<(usize, f64, f64, f64, u64)> = (0..QO100_FAMILY.profiles.len())
        .flat_map(|i| {
            SNRS_QO.iter().enumerate().flat_map(move |(si, &snr)| {
                CFOS_QO.iter().enumerate().map(move |(k, &cfo)| {
                    (
                        i,
                        snr,
                        cfo,
                        DRIFTS_QO[(i + k + si) % 5],
                        8000 + 100 * i as u64 + 10 * si as u64 + k as u64,
                    )
                })
            })
        })
        .collect();
    let rows = parallel(&cases, args.jobs.min(4), |&(i, snr, cfo, drift, seed)| {
        let p = &QO100_FAMILY.profiles[i];
        let link = common::Qo100Link {
            snr_db: snr,
            cfo_hz: cfo,
            cfo_rate_hz_s: 0.0,
            linewidth_hz: 0.0,
            drift_ppm: drift,
            seed,
            rx_bw_hz: common::qo100_rx_bw_hz(p),
            rx_shift_hz: 0.0,
        };
        let silence = vec![0.0f32; (0.5 * FS) as usize];
        let cap = link.capture(p, &random_burst(p, 2, seed), &silence);
        let want = link.expected_cfo_hz(&cap);
        let sps = p.sps as f64;
        let w = (WINDOW_S * FS) as usize;
        let mut row = Row {
            profile: i,
            snr,
            ratios: Vec::new(),
            det: [0; QO100_K.len()],
            ctrl: 0,
            e_cfo: 0.0,
            e_sfo: 0.0,
            e_t: 0.0,
            bias: 0.0,
        };
        for &t in &cap.sf_starts {
            let a = ((t as isize) - (w as isize) / 2)
                .clamp(0, (cap.audio.len() - w.min(cap.audio.len())) as isize)
                as usize;
            let win = &cap.audio[a..(a + w).min(cap.audio.len())];
            row.bias = row.bias.max((acq.coarse_cfo(win)[i] - want).abs());
            let tw = t - a as f64;
            let r = acq
                .candidates(win, 0.0)
                .iter()
                .filter(|c| {
                    c.profile_index == p.index
                        && (c.lag + v5_phy::modulate::symbol0_sample(p) as f64 - tw).abs()
                            < 4.0 * sps
                })
                .map(|c| c.ratio)
                .fold(0.0, f64::max);
            row.ratios.push(r);
            if let Some(d) = acq
                .acquire_with_threshold(win, QO100_K[0])
                .iter()
                .find(|d| d.profile == p && (d.start - tw).abs() < sps)
            {
                for (n, &k) in row.det.iter_mut().zip(&QO100_K) {
                    *n += (d.ratio >= k) as usize;
                }
                row.ctrl += d.ctrl.is_some() as usize;
                row.e_cfo = row.e_cfo.max((d.cfo_hz - want).abs());
                row.e_sfo = row.e_sfo.max((d.sfo_ppm - cap.sfo_ppm).abs());
                row.e_t = row.e_t.max((d.start - tw).abs() / sps);
            }
        }
        row
    });
    writeln!(
        report,
        "## QO-100 detection (2 SF per case, 5 CFOs in -280..+280 Hz, clocks -150..+190 ppm)\n"
    )
    .unwrap();
    writeln!(report, "Per profile and SNR in 2.7 kHz (10 SFs): smallest and median peak ratio of a true SF (candidate before any check), final detections at each threshold k (sub-block fit and CTRL profile check passed), CTRL decoded and largest CFO / SFO / timing errors of the SFs detected at k = {}, largest |coarse CFO - true CFO|.\n", QO100_K[0]).unwrap();
    let kh: Vec<String> = QO100_K.iter().map(|k| format!("@ {k}")).collect();
    writeln!(report, "| profile | SNR (dB) | Es/N0 (dB) | min ratio | median ratio | {} | CTRL | cfo err (Hz) | sfo err (ppm) | timing (sym) | coarse bias (Hz) |", kh.join(" | ")).unwrap();
    writeln!(
        report,
        "|---|---:|---:|---:|---:|{}---:|---:|---:|---:|---:|",
        "---:|".repeat(QO100_K.len())
    )
    .unwrap();
    for (i, p) in QO100_FAMILY.profiles.iter().enumerate() {
        for &snr in &SNRS_QO {
            let r: Vec<&Row> = rows
                .iter()
                .filter(|r| r.profile == i && r.snr == snr)
                .collect();
            let mut ratios: Vec<f64> = r.iter().flat_map(|r| r.ratios.iter().copied()).collect();
            ratios.sort_by(f64::total_cmp);
            let n = ratios.len();
            let dets: Vec<String> = (0..QO100_K.len())
                .map(|k| format!("{}/{n}", r.iter().map(|r| r.det[k]).sum::<usize>()))
                .collect();
            let mx = |g: fn(&Row) -> f64| r.iter().map(|r| g(r)).fold(0.0, f64::max);
            let esn0 = snr + 10.0 * (2700.0 / p.symbol_rate()).log10();
            writeln!(
                report,
                "| {} | {snr} | {esn0:.1} | {:.2} | {:.2} | {} | {} | {:.3} | {:.2} | {:.3} | {:.2} |",
                p.name,
                ratios[0],
                ratios[n / 2],
                dets.join(" | "),
                r.iter().map(|r| r.ctrl).sum::<usize>(),
                mx(|r| r.e_cfo),
                mx(|r| r.e_sfo),
                mx(|r| r.e_t),
                mx(|r| r.bias),
            )
            .unwrap();
        }
    }
    writeln!(report).unwrap();
}

/// CPU of one WINDOW_S window, this machine: the 15 FM profiles and the 7
/// QO-100 profiles, idle (noise) and with a HIGH+ burst.
fn part_qo100_cpu(qo: &Acquirer, fm: &Acquirer, report: &mut String) {
    let w = (WINDOW_S * FS) as usize;
    let hp_qo = QO100_FAMILY.profile_by_name("HIGH+").expect("profile");
    let link = common::Qo100Link {
        snr_db: 14.0,
        cfo_hz: -120.0,
        cfo_rate_hz_s: 0.0,
        linewidth_hz: 0.0,
        drift_ppm: 50.0,
        seed: 1,
        rx_bw_hz: common::QO100_BW_HZ,
        rx_shift_hz: 0.0,
    };
    let cap_qo = link.capture(hp_qo, &random_burst(hp_qo, 3, 1), &[]);
    let qo_burst = &cap_qo.audio[FS as usize..FS as usize + w];
    let qo_noise = link.run(&common::Gauss::new(3).vec(w), &[]);
    let hp_fm = &FM_FAMILY.profiles[5];
    let ch = common::Channel {
        hops: 1,
        snr_db: 15.0,
        drift_ppm: 50.0,
        seed: 1,
    };
    let cap_fm = ch.capture(hp_fm, &random_burst(hp_fm, 3, 1), &[]);
    let fm_burst = &cap_fm.audio[FS as usize..FS as usize + w];
    let fm_noise = ch.run(&common::Gauss::new(3).vec(w), &[]);
    writeln!(
        report,
        "## CPU per {WINDOW_S} s window (this machine, bank threads as in the receiver)\n"
    )
    .unwrap();
    writeln!(report, "| family | input | acquire (ms, median of 15) | correlation bank alone (ms) |\n|---|---|---:|---:|").unwrap();
    for (fam, acq, name, x) in [
        ("FM, 15 profiles", fm, "noise", &fm_noise[..]),
        ("FM, 15 profiles", fm, "HIGH+ burst", fm_burst),
        ("QO-100, 7 profiles", qo, "noise", &qo_noise[..]),
        (
            "QO-100, 7 profiles",
            qo,
            "HIGH+ burst, CFO -120 Hz",
            qo_burst,
        ),
    ] {
        let mut a = Vec::new();
        let mut b = Vec::new();
        for _ in 0..15 {
            let t = Instant::now();
            std::hint::black_box(acq.acquire(x));
            a.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            std::hint::black_box(acq.correlate(x));
            b.push(t.elapsed().as_secs_f64() * 1e3);
        }
        a.sort_by(f64::total_cmp);
        b.sort_by(f64::total_cmp);
        writeln!(report, "| {fam} | {name} | {:.1} | {:.1} |", a[7], b[7]).unwrap();
    }
    writeln!(report).unwrap();
}

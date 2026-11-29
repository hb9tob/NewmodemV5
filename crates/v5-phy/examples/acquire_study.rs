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
//! Writes `report.md` and `detections.csv` to `--out`
//! (default `results/acquire/<UTC date>`). Stateless sliding windows of
//! 10 s every 5 s, as a streaming RX would run them.

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use common::random_burst;
use v5_phy::modulate::{modulate_symbols, symbol0_sample, TxOptions};
use v5_phy::profile::PROFILES;
use v5_phy::rx::acquire::{Acquirer, Detection, DETECTION_K};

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

/// Days since 1970-01-01 -> (year, month, day) (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

fn write_wav(path: &Path, x: &[f32]) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).expect("create wav");
    for &v in x {
        w.write_sample((v.clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .unwrap();
    }
    w.finalize().unwrap();
}

fn read_wav(path: &Path) -> Vec<f32> {
    let mut r = hound::WavReader::open(path).expect("open wav");
    r.samples::<i16>()
        .map(|s| s.unwrap() as f32 / 32768.0)
        .collect()
}

fn run_python(python: &Path, args: &[String]) {
    let out = Command::new(python).args(args).output().expect("python");
    if !out.status.success() {
        panic!(
            "{} failed:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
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
            self.id, PROFILES[self.profile].name, self.scenario, self.drift_ppm, self.snr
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
        for mut d in dets {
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
    let p = &PROFILES[c.profile];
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

fn parallel<T: Sync, R: Send>(items: &[T], jobs: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<(usize, R)>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= items.len() {
                    break;
                }
                let r = f(&items[i]);
                out.lock().unwrap().push((i, r));
            });
        }
    });
    let mut v = out.into_inner().unwrap();
    v.sort_by_key(|x| x.0);
    v.into_iter().map(|x| x.1).collect()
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
    let p = &PROFILES[o.case.profile];
    let tol = (p.l_sf() * p.sps) as f64 / 4.0;
    o.dets
        .iter()
        .filter(|d| d.profile_index == p.index)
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
    let p = &PROFILES[o.case.profile];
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
        |d: &Detection, t: f64| d.profile_index == p.index && (d.start - t - delay).abs() < sps;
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
    for (pi, _) in PROFILES.iter().enumerate() {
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
    for (pi, p) in PROFILES.iter().enumerate() {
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
                        PROFILES[d.profile_index as usize].name,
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
    for (pi, _) in PROFILES.iter().enumerate() {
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
    for (pi, p) in PROFILES.iter().enumerate() {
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
                    PROFILES[d.profile_index as usize].name,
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
const PFA_K: [f64; 5] = [3.0, 4.0, 5.0, 6.0, DETECTION_K];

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
    let p = &PROFILES[5];
    let ch = common::Channel {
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
    for (i, p) in PROFILES.iter().enumerate() {
        let ch = common::Channel {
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
    let acq = Acquirer::default();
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
    writeln!(report, "Generated by `cargo run --release -p v5-phy --example acquire_study`. Channel: `study/nbfm_channel_sim.py`, preset hb9mm (S1 clean, S2 20 s open-squelch noise before, S3 20 s speech before, S4 S3 over 2 hops). Stateless windows of {WINDOW_S} s every {HOP_S} s; DETECTION_K = {DETECTION_K}.\n").unwrap();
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
    std::fs::write(args.out.join("report.md"), &report).unwrap();
    std::fs::write(args.out.join("detections.csv"), &csv).unwrap();
    eprintln!(
        "[study] done in {:.0} s -> {}",
        t.elapsed().as_secs_f64(),
        args.out.display()
    );
    print!("{report}");
}

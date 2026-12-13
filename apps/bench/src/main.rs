//! Reproducible modem bench: every modem runs the same channel scenarios
//! (`bench/scenarios.toml`, simulated by `study/nbfm_channel_sim.py`) and
//! is measured with the same RX metrics in two pacing modes.
//!
//! Pipeline: payloads and assets -> each modem's TX audio (re-levelled
//! to a common peak) -> channel simulator per case x SNR -> RX runs
//! (fast and realtime) -> `report.md` + `results.csv`.

mod modem;
mod pacing;
mod report;
mod scenario;
mod stream;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use clap::Parser;

use modem::{Modem, Oracle, V5};
use pacing::{RxInput, FS};
use report::{Record, ReportHeader, PACINGS};
use scenario::{payload_bytes, BenchFile, Case};

/// Error type of the bench.
pub type BenchResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Parser, Debug)]
#[command(about = "Run the modem bench and write the report")]
struct Args {
    /// Scenario file.
    #[arg(long, default_value = "bench/scenarios.toml")]
    scenarios: PathBuf,
    /// Report directory (default results/bench/<UTC date>).
    #[arg(long)]
    out: Option<PathBuf>,
    /// Working directory for generated audio.
    #[arg(long, default_value = "target/bench-work")]
    work: PathBuf,
    /// Python interpreter with GNU Radio and scipy.
    #[arg(long, default_value = "python")]
    python: PathBuf,
    /// Path of the oracle `nbfm-modem` binary (no oracle runs without it).
    #[arg(long)]
    oracle_bin: Option<PathBuf>,
    /// V5 profiles to run (comma separated), instead of the file's list.
    #[arg(long, value_delimiter = ',')]
    v5_profiles: Vec<String>,
    /// Only these case ids (comma separated).
    #[arg(long, value_delimiter = ',')]
    cases: Vec<String>,
    /// Only these SNRs (comma separated), instead of the file's sweep.
    #[arg(long, value_delimiter = ',')]
    snr: Vec<f64>,
    /// Only these pacing modes (fast, realtime).
    #[arg(long, value_delimiter = ',', default_values_t = PACINGS.map(String::from))]
    pacing: Vec<String>,
    /// Oracle records taken from a previous run's CSV (same scenarios and
    /// seeds) instead of running the oracle, e.g.
    /// results/bench/baseline/results.csv.
    #[arg(long)]
    reference_csv: Option<PathBuf>,
    /// Parallel jobs (simulations and RX runs).
    #[arg(long, default_value_t = 6)]
    jobs: usize,
    /// Stop after the channel simulations (captures are cached in the work
    /// directory and reused by the next run).
    #[arg(long)]
    sim_only: bool,
}

/// FNV-1a hash of a file's bytes, to key cached captures on their TX audio.
fn file_hash(path: &Path) -> BenchResult<u64> {
    let bytes = std::fs::read(path)?;
    Ok(bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    }))
}

/// Civil UTC date (YYYY-MM-DD) of the current time.
fn utc_date() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    civil_date(secs.div_euclid(86_400))
}

/// Days since 1970-01-01 -> YYYY-MM-DD (proleptic Gregorian).
fn civil_date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn run(cmd: &mut Command, what: &str) -> BenchResult<()> {
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(format!(
            "{what} failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(())
}

/// Wall-clock limit of one channel simulation (a normal one takes about a
/// minute with 16 jobs).
const SIM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// Attempts per simulation: a GNU Radio flowgraph occasionally hangs at
/// start-up when many are launched at once.
const SIM_ATTEMPTS: u32 = 3;

/// Runs `cmd` with a wall-clock limit, killing and restarting it when it
/// hangs. Output goes to `log` (no pipe to drain).
fn run_with_retry(cmd: &mut Command, what: &str, log: &Path) -> BenchResult<()> {
    for attempt in 1..=SIM_ATTEMPTS {
        let file = std::fs::File::create(log)?;
        let mut child = cmd
            .stdout(file.try_clone()?)
            .stderr(file)
            .stdin(std::process::Stdio::null())
            .spawn()?;
        let t0 = std::time::Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break Some(s);
            }
            if t0.elapsed() > SIM_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        };
        match status {
            Some(s) if s.success() => return Ok(()),
            Some(_) => {
                let text = std::fs::read_to_string(log).unwrap_or_default();
                return Err(format!("{what} failed:\n{text}").into());
            }
            None => {
                eprintln!("[bench] {what}: no exit after {SIM_TIMEOUT:?}, attempt {attempt} killed")
            }
        }
    }
    Err(format!("{what}: hung {SIM_ATTEMPTS} times").into())
}

fn read_wav(path: &Path) -> BenchResult<Vec<i16>> {
    let r = hound::WavReader::open(path)?;
    let spec = r.spec();
    if spec.sample_rate != FS || spec.channels != 1 || spec.bits_per_sample != 16 {
        return Err(format!("{}: expected 48 kHz mono 16-bit", path.display()).into());
    }
    Ok(r.into_samples::<i16>().collect::<Result<_, _>>()?)
}

fn write_wav(path: &Path, samples: &[i16]) -> BenchResult<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: FS,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        w.write_sample(s)?;
    }
    w.finalize()?;
    Ok(())
}

/// Scale a modem's TX audio to a common peak level (dBFS).
fn relevel(samples: &[i16], peak_dbfs: f64) -> Vec<i16> {
    let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    if peak == 0 {
        return samples.to_vec();
    }
    let g = 10f64.powf(peak_dbfs / 20.0) * 32767.0 / f64::from(peak);
    samples
        .iter()
        .map(|&s| (f64::from(s) * g).round().clamp(-32768.0, 32767.0) as i16)
        .collect()
}

/// Run `f` over `items` on `jobs` threads; results keep item order.
fn parallel<T: Sync, R: Send>(
    items: &[T],
    jobs: usize,
    f: impl Fn(&T) -> BenchResult<R> + Sync,
) -> BenchResult<Vec<R>> {
    let next = Mutex::new(0usize);
    let results: Mutex<Vec<Option<BenchResult<R>>>> =
        Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1) {
            s.spawn(|| loop {
                let i = {
                    let mut n = next.lock().unwrap();
                    let i = *n;
                    *n += 1;
                    i
                };
                if i >= items.len() {
                    break;
                }
                let r = f(&items[i]);
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|r| r.expect("job not run"))
        .collect()
}

/// Simulator output of one case x SNR for one modem.
struct Capture<'a> {
    case: &'a Case,
    snr: f64,
    modem: &'a dyn Modem,
    wav: PathBuf,
    info: PathBuf,
}

/// Landmarks read back from the simulator's info file.
struct SimInfo {
    burst_start_s: f64,
    snr_measured_db: Option<f64>,
}

fn read_info(path: &Path) -> BenchResult<SimInfo> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let burst_start_s = v["burst_start_out_s"]
        .as_f64()
        .ok_or("info: burst_start_out_s missing")?;
    Ok(SimInfo {
        burst_start_s,
        snr_measured_db: v["snr_db_measured"].as_f64(),
    })
}

fn tag(snr: f64) -> String {
    format!("{snr}").replace('.', "p")
}

fn main() -> BenchResult<()> {
    let args = Args::parse();
    let file = BenchFile::load(&args.scenarios)?;
    let out_dir = args
        .out
        .clone()
        .unwrap_or_else(|| PathBuf::from("results/bench").join(utc_date()));
    let work = &args.work;
    for d in ["assets", "payload", "tx", "sim", "rx"] {
        std::fs::create_dir_all(work.join(d))?;
    }
    std::fs::create_dir_all(&out_dir)?;

    let v5_names = if args.v5_profiles.is_empty() {
        file.modem.v5.profiles.clone()
    } else {
        args.v5_profiles.clone()
    };
    let v5s: Vec<V5> = v5_names
        .iter()
        .map(|n| V5::new(n, file.modem.v5.clone()))
        .collect::<BenchResult<_>>()?;
    if args.oracle_bin.is_some() && file.modem.v5.family != v5_phy::FamilyId::Fm {
        return Err("the oracle is an FM modem: no --oracle-bin with QO-100 cases".into());
    }
    let oracle = args
        .oracle_bin
        .clone()
        .map(|bin| Oracle::new(bin, file.modem.oracle.clone()))
        .transpose()?;
    let mut modems: Vec<&dyn Modem> = v5s.iter().map(|m| m as &dyn Modem).collect();
    if let Some(o) = &oracle {
        modems.push(o);
    }

    // Assets (generated once per run).
    let mut assets = BTreeMap::new();
    for (name, a) in &file.asset {
        let path = std::path::absolute(work.join("assets").join(format!("{name}.wav")))?;
        eprintln!("[bench] asset {name}");
        run(
            Command::new(&args.python)
                .arg(&a.script)
                .args(&a.args)
                .arg(&path),
            &format!("asset {name}"),
        )?;
        assets.insert(name.clone(), path);
    }

    // Payloads and each modem's TX audio.
    let mut payloads = BTreeMap::new();
    let mut tx = BTreeMap::new();
    for (name, p) in &file.payload {
        let bytes = payload_bytes(p);
        let path = work.join("payload").join(format!("{name}.bin"));
        std::fs::write(&path, &bytes)?;
        for m in &modems {
            let raw = work.join("tx").join(format!("{}-{name}-raw.wav", m.id()));
            let wav = work.join("tx").join(format!("{}-{name}.wav", m.id()));
            let scratch = work.join("tx").join(format!("{}-{name}-check", m.id()));
            std::fs::create_dir_all(&scratch)?;
            let info = m.transmit(&path, &raw, &scratch)?;
            write_wav(&wav, &relevel(&read_wav(&raw)?, file.bench.tx_peak_dbfs))?;
            eprintln!("[bench] tx {} {name}: {} codewords", m.id(), info.cw_sent);
            tx.insert((m.id(), name.clone()), (wav, info));
        }
        payloads.insert(name.clone(), bytes);
    }

    let cases: Vec<&Case> = file
        .case
        .iter()
        .filter(|c| args.cases.is_empty() || args.cases.contains(&c.id))
        .collect();
    let snrs = |c: &Case| {
        if args.snr.is_empty() {
            c.snrs(&file.bench)
        } else {
            args.snr.clone()
        }
    };

    // SSB taps of the QO-100 link, written from sdr-dsp (one design for
    // the Pluto chain and the simulator).
    let taps_dir = std::path::absolute(work.join("ssb-taps"))?;
    let mut taps_key = Vec::new();
    let qo100 = cases
        .iter()
        .map(|c| c.family())
        .collect::<BenchResult<Vec<_>>>()?
        .contains(&v5_phy::FamilyId::Qo100);
    if qo100 {
        std::fs::create_dir_all(&taps_dir)?;
        let mut bws: Vec<u32> = cases.iter().map(|c| c.rx_bw_hz()).collect();
        bws.push(scenario::QO100_RX_BW_HZ);
        bws.sort_unstable();
        bws.dedup();
        for bw in bws {
            let path = sdr_dsp::write_ssb_taps_csv(&taps_dir, bw)?;
            taps_key.push(file_hash(&path)?);
        }
    }

    // Channel simulation, one capture per case x SNR x modem.
    let mut captures = Vec::new();
    for c in &cases {
        for snr in snrs(c) {
            for m in &modems {
                let stem = format!("{}-{}-{}", c.id, tag(snr), m.id());
                captures.push(Capture {
                    case: c,
                    snr,
                    modem: *m,
                    wav: work.join("sim").join(format!("{stem}.wav")),
                    info: work.join("sim").join(format!("{stem}.json")),
                });
            }
        }
    }
    // A capture is reused when the same command already ran on the same TX
    // audio and assets (key stored next to it).
    let mut audio_hash = BTreeMap::new();
    for (wav, _) in tx.values() {
        audio_hash.insert(wav.clone(), file_hash(wav)?);
    }
    for path in assets.values() {
        audio_hash.insert(path.clone(), file_hash(path)?);
    }
    let assets_key: Vec<u64> = assets.values().map(|p| audio_hash[p]).collect();
    eprintln!("[bench] simulating {} captures", captures.len());
    parallel(&captures, args.jobs, |cap| {
        let input = &tx[&(cap.modem.id(), cap.case.payload.clone())].0;
        let mut cmd = Command::new(&args.python);
        cmd.arg("study/nbfm_channel_sim.py")
            .arg(input)
            .arg(&cap.wav)
            .args(["--snr-db", &cap.snr.to_string()])
            .args(["--seed", &cap.case.seed.to_string()])
            .arg("--info-json")
            .arg(&cap.info)
            .args(cap.case.sim_args(&file.bench, &assets)?);
        if cap.case.family()? == v5_phy::FamilyId::Qo100 {
            cmd.arg("--ssb-taps-dir").arg(&taps_dir);
        }
        let key = format!(
            "{cmd:?} tx={:016x} assets={assets_key:x?} taps={taps_key:x?}",
            audio_hash[input]
        );
        let key_path = cap.info.with_extension("key");
        let cached = cap.wav.exists()
            && cap.info.exists()
            && std::fs::read_to_string(&key_path).is_ok_and(|k| k == key);
        if !cached {
            let _ = std::fs::remove_file(&key_path);
            run_with_retry(
                &mut cmd,
                &format!("simulation {}", cap.wav.display()),
                &cap.info.with_extension("log"),
            )?;
            std::fs::write(&key_path, &key)?;
        }
        eprintln!(
            "[bench] sim {} {} dB {}{}",
            cap.case.id,
            cap.snr,
            cap.modem.id(),
            if cached { " (cached)" } else { "" }
        );
        Ok(())
    })?;
    if args.sim_only {
        return Ok(());
    }

    // RX runs.
    let runs: Vec<(&Capture, &str)> = captures
        .iter()
        .flat_map(|c| {
            PACINGS
                .iter()
                .filter(|p| args.pacing.iter().any(|q| q == *p))
                .map(move |p| (c, *p))
        })
        .collect();
    eprintln!("[bench] {} RX runs", runs.len());
    let records = parallel(&runs, args.jobs, |(cap, pacing)| {
        let info = read_info(&cap.info)?;
        let all = read_wav(&cap.wav)?;
        let cut = cap
            .case
            .rx_start_s
            .map(|t| ((info.burst_start_s + t) * FS as f64) as usize)
            .unwrap_or(0)
            .min(all.len());
        let samples = &all[cut..];
        let input = RxInput {
            samples,
            signal_start_s: (info.burst_start_s - cut as f64 / FS as f64).max(0.0),
            rx_audio_shift_hz: cap.case.rx_shift_hz(),
        };
        let dir = work.join("rx").join(format!(
            "{}-{}-{}-{pacing}",
            cap.case.id,
            tag(cap.snr),
            cap.modem.id()
        ));
        std::fs::create_dir_all(&dir)?;
        let payload = &payloads[&cap.case.payload];
        let outcome = match *pacing {
            "fast" => pacing::run_fast(
                cap.modem,
                &input,
                payload,
                &dir,
                file.bench.latency_resolution_s,
            )?,
            _ => pacing::run_realtime(
                cap.modem,
                &input,
                payload,
                &dir,
                file.bench.chunk_ms,
                file.bench.redecode_s,
            )?,
        };
        eprintln!(
            "[bench] rx {} {} dB {} {pacing}: entry {} file {} latency {:?}",
            cap.case.id,
            cap.snr,
            cap.modem.id(),
            outcome.entry_ok,
            outcome.file_ok,
            outcome.latency_s
        );
        Ok(Record {
            case_id: cap.case.id.clone(),
            group: cap.case.group.clone(),
            snr_db: cap.snr,
            snr_measured_db: info.snr_measured_db,
            modem: cap.modem.id().to_string(),
            pacing: pacing.to_string(),
            true_ppm: cap.case.true_ppm(),
            cw_sent: tx[&(cap.modem.id(), cap.case.payload.clone())].1.cw_sent,
            audio_s: samples.len() as f64 / FS as f64,
            outcome,
        })
    })?;

    // Oracle records from a previous run, for the runs made here.
    let mut records = records;
    let mut ids: Vec<String> = modems.iter().map(|m| m.id().to_string()).collect();
    if let Some(path) = &args.reference_csv {
        let text = std::fs::read_to_string(path)?;
        let keys: Vec<(String, f64, String)> = records
            .iter()
            .map(|r| (r.case_id.clone(), r.snr_db, r.pacing.clone()))
            .collect();
        let refs: Vec<Record> = report::read_csv(&text)?
            .into_iter()
            .filter(|r| r.modem == report::ORACLE)
            .filter(|r| keys.contains(&(r.case_id.clone(), r.snr_db, r.pacing.clone())))
            .collect();
        eprintln!(
            "[bench] {} oracle records from {}",
            refs.len(),
            path.display()
        );
        records.extend(refs);
        if !ids.iter().any(|i| i == report::ORACLE) {
            ids.push(report::ORACLE.to_string());
        }
    }

    // Report.
    let groups: Vec<(String, String)> = file
        .group_order()
        .into_iter()
        .map(|g| (g.to_string(), file.group[g].clone()))
        .collect();
    let titles: Vec<(String, String)> = file
        .case
        .iter()
        .map(|c| (c.id.clone(), c.title.clone()))
        .collect();
    let mut lines = vec![
        format!("date (UTC): {}", utc_date()),
        format!("scenarios: `{}`", args.scenarios.display()),
        match file.modem.v5.family {
            v5_phy::FamilyId::Fm => {
                "channel: `study/nbfm_channel_sim.py`, preset hb9mm, \
                                     SNR = end-to-end demodulated-audio SNR"
            }
            v5_phy::FamilyId::Qo100 => {
                "channel: `study/nbfm_channel_sim.py --family qo100` \
                                        (SSB link), SNR = SNR in 2.7 kHz"
            }
        }
        .to_string(),
        format!(
            "TX audio re-levelled to {} dBFS peak; realtime pacing: {} ms chunks, \
             re-decode every {} s of new audio; fast latency resolution {} s",
            file.bench.tx_peak_dbfs,
            file.bench.chunk_ms,
            file.bench.redecode_s,
            file.bench.latency_resolution_s
        ),
    ];
    for m in &modems {
        lines.push(format!("{}: {}", m.id(), m.describe()));
    }
    if let Some(path) = &args.reference_csv {
        lines.push(format!(
            "oracle: records of `{}` (same scenarios and seeds, not re-run)",
            path.display()
        ));
    }
    let header = ReportHeader {
        title: "Modem bench report",
        lines,
    };
    std::fs::write(
        out_dir.join("report.md"),
        report::markdown(&header, &ids, &groups, &titles, &records),
    )?;
    std::fs::write(out_dir.join("results.csv"), report::csv(&records))?;
    eprintln!("[bench] report in {}", out_dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(19_782), "2024-02-29");
        assert_eq!(civil_date(20_786), "2026-11-29");
    }

    #[test]
    fn relevel_hits_the_peak() {
        let x = relevel(&[100, -400, 200], -6.0);
        assert_eq!(x[1], -16_422);
        assert_eq!(relevel(&[0, 0], -6.0), [0, 0]);
    }

    #[test]
    fn parallel_keeps_order() {
        let items: Vec<u32> = (0..50).collect();
        let out = parallel(&items, 4, |i| Ok(i * 2)).unwrap();
        assert_eq!(out, items.iter().map(|i| i * 2).collect::<Vec<_>>());
    }
}

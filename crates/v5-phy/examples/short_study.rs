//! Short frames of the connected mode against ROBUST, through the bench
//! channel (`study/nbfm_channel_sim.py`, GNU Radio):
//!
//! - `frames`: share of S and L frames and of ROBUST codewords decoded on
//!   bench cases S1, S4, S10, S11 and S12. One recording holds the three
//!   waveforms at the same peak level, so they meet the same channel and
//!   the same noise; the SNR is calibrated on its head, the ROBUST burst;
//! - `pfa`: candidates and decoded frames on noise and speech;
//! - `coding`: frame error rate of N = 576 against N = 2304 (QPSK 1/2,
//!   AWGN, ideal reception);
//! - `cpu`: processing time of the sliding reception.
//!
//! ```text
//! cargo run --release -p v5-phy --example short_study -- \
//!     --python <python with GNU Radio> [--part frames|pfa|coding|cpu|all] \
//!     [--jobs 8] [--seeds 4] [--out results/short/report.md]
//! ```

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use common::{random_burst, random_content, read_wav, run_python, write_wav, Gauss, FS};
use v5_dsp::ldpc::{LdpcDecoder, LdpcEncoder, LdpcRate};
use v5_dsp::types::Complex64;
use v5_phy::modulate::{modulate_symbols, TxOptions};
use v5_phy::pn::Xorshift64Star;
use v5_phy::rx::short::{ShortDecoder, ShortFrame};
use v5_phy::rx::symbols::LDPC_MAX_ITER;
use v5_phy::rx::window::{CwKind, Prior, WindowDecoder};
use v5_phy::short::{short_frame, short_transmission};
use v5_phy::{ShortKind, FM_FAMILY};

const SNRS: [f64; 6] = [0.0, 2.0, 4.0, 6.0, 8.0, 10.0];
/// Transmissions (S frame, then every fourth time one L frame) per run.
const N_TX: usize = 20;
/// Superframes of the ROBUST burst.
const N_SF: usize = 3;
/// Reception hop (s) and window beyond the frame (s).
const HOP_S: f64 = 0.05;
const CONTEXT_S: f64 = 0.7;
/// Seconds of noise and of speech for the false detections.
const PFA_S: u32 = 900;

/// (label, simulator flags; `SPEECH` = the speech prefix of S4).
const CASES: [(&str, &[&str]); 11] = [
    ("S1", &[]),
    ("S4", &["SPEECH", "--hops", "2"]),
    (
        "S10 20 us -1 dB",
        &["--hops", "2", "--multipath", "20:-1:0.3"],
    ),
    ("S11 +6 dB", &["--hops", "2", "--burst-gain-db", "6"]),
    ("S11 +9 dB", &["--hops", "2", "--burst-gain-db", "9"]),
    ("S11 +12 dB", &["--hops", "2", "--burst-gain-db", "12"]),
    ("S11 +15 dB", &["--hops", "2", "--burst-gain-db", "15"]),
    (
        "S12 +6 dB, 20 us -3 dB",
        &[
            "--hops",
            "2",
            "--multipath",
            "20:-3:0.3",
            "--burst-gain-db",
            "6",
        ],
    ),
    (
        "S12 +6 dB, 20 us -1 dB",
        &[
            "--hops",
            "2",
            "--multipath",
            "20:-1:0.3",
            "--burst-gain-db",
            "6",
        ],
    ),
    (
        "S12 +9 dB, 20 us -3 dB",
        &[
            "--hops",
            "2",
            "--multipath",
            "20:-3:0.3",
            "--burst-gain-db",
            "9",
        ],
    ),
    (
        "S12 +9 dB, 20 us -1 dB",
        &[
            "--hops",
            "2",
            "--multipath",
            "20:-1:0.3",
            "--burst-gain-db",
            "9",
        ],
    ),
];

struct Args {
    part: String,
    python: PathBuf,
    jobs: usize,
    seeds: usize,
    work: PathBuf,
    out: Option<PathBuf>,
}

fn parse_args() -> Args {
    let mut a = Args {
        part: "all".into(),
        python: "python".into(),
        jobs: 8,
        seeds: 4,
        work: std::env::temp_dir().join("v5-short-study"),
        out: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or_else(|| panic!("{k}: missing value"));
        match k.as_str() {
            "--part" => a.part = v,
            "--python" => a.python = v.into(),
            "--jobs" => a.jobs = v.parse().expect("--jobs"),
            "--seeds" => a.seeds = v.parse().expect("--seeds"),
            "--work" => a.work = v.into(),
            "--out" => a.out = Some(v.into()),
            _ => panic!("unknown option {k}"),
        }
    }
    a
}

/// Sliding reception of a stream, `HOP_S` at a time.
fn receive(dec: &ShortDecoder, audio: &[f32]) -> Vec<ShortFrame> {
    let hop = (HOP_S * FS) as usize;
    let (before, after) = dec.reach();
    let window = before + after + (CONTEXT_S * FS) as usize;
    let mut out = Vec::new();
    let (mut done, mut end) = (0.0, hop);
    while end <= audio.len() {
        let a = end.saturating_sub(window);
        let limit = end as f64 - after as f64;
        if limit > done {
            out.extend(dec.decode(&audio[a..end], a as u64, done..limit));
            done = limit;
        }
        end += hop;
    }
    out
}

fn speech(args: &Args, seconds: u32, seed: u32) -> PathBuf {
    let path = args.work.join(format!("speech{seconds}-{seed}.wav"));
    if !path.exists() {
        run_python(
            &args.python,
            &[
                "study/gen_speech_like.py".into(),
                path.display().to_string(),
                "--duration".into(),
                seconds.to_string(),
                "--seed".into(),
                seed.to_string(),
            ],
        );
    }
    path
}

#[derive(Clone, Copy, Default)]
struct Count {
    robust: (usize, usize),
    s: (usize, usize),
    l: (usize, usize),
    /// S frames decoded, sum of their MER.
    mer_sum: f64,
    /// Candidates that did not decode.
    failed: usize,
}

fn run_case(args: &Args, speech: &Path, case: usize, snr: f64, seed: u64) -> Count {
    let robust = &FM_FAMILY.profiles[1];
    let opts = TxOptions::default();
    let mut tx = modulate_symbols(robust, &random_burst(robust, N_SF, seed).symbols, &opts);
    tx.extend(std::iter::repeat_n(0.0, (0.3 * FS) as usize));
    let mut g = Xorshift64Star::from_state((seed << 8) | 1);
    let mut bytes =
        |k: ShortKind| -> Vec<u8> { (0..k.k_bytes()).map(|_| g.next_u64() as u8).collect() };
    let (mut sent_s, mut sent_l) = (HashSet::new(), HashSet::new());
    let mut symbols: Vec<Complex64> = Vec::new();
    for i in 0..N_TX {
        let head = bytes(ShortKind::S);
        let texts: Vec<Vec<u8>> = (0..usize::from(i % 4 == 0))
            .map(|_| bytes(ShortKind::L))
            .collect();
        symbols.extend(short_transmission(0.1, &[&head], &texts));
        sent_s.insert(head);
        sent_l.extend(texts);
    }
    tx.extend(modulate_symbols(ShortKind::S.waveform(), &symbols, &opts));
    tx.extend(std::iter::repeat_n(0.0, (0.2 * FS) as usize));

    let stem = format!("f{case}-{snr}-{seed}");
    let (tx_wav, rx_wav) = (
        args.work.join(format!("{stem}-tx.wav")),
        args.work.join(format!("{stem}-rx.wav")),
    );
    write_wav(&tx_wav, &tx);
    let mut cmd: Vec<String> = [
        "study/nbfm_channel_sim.py",
        &tx_wav.display().to_string(),
        &rx_wav.display().to_string(),
        "--snr-db",
        &snr.to_string(),
        "--seed",
        &seed.to_string(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for f in CASES[case].1 {
        if *f == "SPEECH" {
            let p = speech.display().to_string();
            cmd.extend(["--prefix-wav".into(), p]);
            cmd.extend(["--prefix-gain-db", "-6", "--prefix-gap", "0.3"].map(String::from));
        } else {
            cmd.push((*f).into());
        }
    }
    run_python(&args.python, &cmd);
    let audio = read_wav(&rx_wav);
    let _ = std::fs::remove_file(&tx_wav);
    let _ = std::fs::remove_file(&rx_wav);

    let mut c = Count::default();
    let (packets, meta) = random_content(robust, N_SF, seed);
    let res = WindowDecoder::new([robust]).decode(&audio, 0, &Prior::default(), &[]);
    let got: HashSet<&Vec<u8>> = res
        .sfs
        .iter()
        .flat_map(|sf| &sf.cws)
        .filter(|cw| matches!(cw.kind, CwKind::Data { .. }) || cw.bytes == meta)
        .map(|cw| &cw.bytes)
        .collect();
    c.robust = (
        packets.iter().filter(|p| got.contains(p)).count(),
        packets.len(),
    );
    for kind in ShortKind::ALL {
        let sent = match kind {
            ShortKind::S => &sent_s,
            ShortKind::L => &sent_l,
        };
        let mut got = HashSet::new();
        for f in receive(&ShortDecoder::new(kind), &audio) {
            match f.bytes {
                Some(b) if sent.contains(&b) => {
                    if got.insert(b) && kind == ShortKind::S {
                        c.mer_sum += f.mer_db;
                    }
                }
                _ => c.failed += 1,
            }
        }
        let n = (got.len(), sent.len());
        match kind {
            ShortKind::S => c.s = n,
            ShortKind::L => c.l = n,
        }
    }
    c
}

fn frames(args: &Args, out: &mut String) {
    let sp = speech(args, 5, 1);
    let mut runs = Vec::new();
    for case in 0..CASES.len() {
        for &snr in &SNRS {
            for s in 0..args.seeds {
                runs.push((case, snr, 100 + s as u64));
            }
        }
    }
    let counts = common::parallel(&runs, args.jobs, |&(case, snr, seed)| {
        run_case(args, &sp, case, snr, seed)
    });
    writeln!(out, "## Frames decoded (%), ROBUST codewords / S / L\n").unwrap();
    write!(out, "| case |").unwrap();
    for snr in SNRS {
        write!(out, " {snr:.0} dB |").unwrap();
    }
    writeln!(out, "\n|---|{}", "---:|".repeat(SNRS.len())).unwrap();
    let pct = |(a, b): (usize, usize)| 100.0 * a as f64 / b.max(1) as f64;
    let mut per = counts.chunks(args.seeds);
    let mut mer = String::from("| case |");
    for snr in SNRS {
        write!(mer, " {snr:.0} dB |").unwrap();
    }
    writeln!(mer, "\n|---|{}", "---:|".repeat(SNRS.len())).unwrap();
    let mut failed = 0;
    for (name, _) in CASES {
        write!(out, "| {name} |").unwrap();
        write!(mer, "| {name} |").unwrap();
        for _ in SNRS {
            let mut t = Count::default();
            for c in per.next().unwrap() {
                for (a, b) in [(&mut t.robust, c.robust), (&mut t.s, c.s), (&mut t.l, c.l)] {
                    a.0 += b.0;
                    a.1 += b.1;
                }
                t.mer_sum += c.mer_sum;
                failed += c.failed;
            }
            write!(
                out,
                " {:.0} / {:.0} / {:.0} |",
                pct(t.robust),
                pct(t.s),
                pct(t.l)
            )
            .unwrap();
            write!(mer, " {:.1} |", t.mer_sum / t.s.0 as f64).unwrap();
        }
        writeln!(out).unwrap();
        writeln!(mer).unwrap();
    }
    let n = args.seeds;
    writeln!(
        out,
        "\nPer cell: {} ROBUST codewords, {} S, {} L. Candidates that did not decode: {failed}.\n\n\
         Mean MER (dB) of the S frames decoded, same columns:\n\n{mer}",
        n * N_SF * FM_FAMILY.profiles[1].n_cw(),
        n * N_TX,
        n * N_TX.div_ceil(4)
    )
    .unwrap();
}

fn pfa(args: &Args, out: &mut String) {
    let zeros = args.work.join("zeros.wav");
    write_wav(&zeros, &vec![0.0; PFA_S as usize * FS as usize]);
    let gap = format!("{PFA_S}@0");
    let talk = speech(args, PFA_S, 2);
    let sources: [(&str, &Path, Vec<&str>); 2] = [
        (
            "open-squelch noise",
            &zeros,
            vec!["--if-noise", "0.1", "--gap", &gap],
        ),
        (
            "speech over 2 hops, 20 dB",
            &talk,
            vec!["--snr-db", "20", "--hops", "2"],
        ),
    ];
    const K: [f64; 5] = [4.5, 5.0, 5.5, 6.0, 6.5];
    writeln!(
        out,
        "## False detections, {PFA_S} s per source\n\n| source | frame |{} codewords decoded |\n|---|---|{}---:|",
        K.iter().map(|k| format!(" score >= {k} |")).collect::<String>(),
        "---:|".repeat(K.len())
    )
    .unwrap();
    for (i, (name, input, flags)) in sources.iter().enumerate() {
        let rx = args.work.join(format!("pfa{i}.wav"));
        let mut cmd: Vec<String> = vec![
            "study/nbfm_channel_sim.py".into(),
            input.display().to_string(),
            rx.display().to_string(),
            "--seed".into(),
            (900 + i).to_string(),
            "--start-delay".into(),
            "0".into(),
        ];
        cmd.extend(flags.iter().map(|s| s.to_string()));
        run_python(&args.python, &cmd);
        let audio = read_wav(&rx);
        for kind in ShortKind::ALL {
            let f = receive(&ShortDecoder::new(kind), &audio);
            write!(out, "| {name} | {kind:?} |").unwrap();
            for k in K {
                write!(out, " {} |", f.iter().filter(|f| f.score >= k).count()).unwrap();
            }
            let decoded = f.iter().filter(|f| f.bytes.is_some()).count();
            writeln!(out, " {decoded} |").unwrap();
        }
    }
}

fn coding(args: &Args, out: &mut String) {
    const FRAMES: usize = 4000;
    let snrs: Vec<f64> = (0..10).map(|i| 0.25 * i as f64).collect();
    writeln!(
        out,
        "## Frame error rate, QPSK 1/2, AWGN, {FRAMES} frames\n\n| Es/N0 dB | N = 576 | N = 2304 |\n|---:|---:|---:|"
    )
    .unwrap();
    let points: Vec<(f64, usize)> = snrs.iter().flat_map(|&s| [(s, 24), (s, 96)]).collect();
    let fer = common::parallel(&points, args.jobs, |&(snr, z)| {
        let enc = LdpcEncoder::with_expansion(LdpcRate::R1_2, z);
        let dec = LdpcDecoder::with_expansion(LdpcRate::R1_2, z, LDPC_MAX_ITER);
        let mut g = Gauss::new(7 + z as u64);
        let mut bits = Xorshift64Star::from_state(11);
        // Per real dimension: amplitude 1 / sqrt 2, variance N0 / 2.
        let n0 = 10f64.powf(-snr / 10.0);
        let (a, sd) = (0.5f64.sqrt(), (n0 / 2.0).sqrt());
        let errors = (0..FRAMES)
            .filter(|_| {
                let info: Vec<u8> = (0..enc.k()).map(|_| bits.next_bit()).collect();
                let llr: Vec<f32> = enc
                    .encode(&info)
                    .iter()
                    .map(|&b| {
                        let y = if b == 0 { a } else { -a } + sd * g.next();
                        (4.0 * a * y / n0) as f32
                    })
                    .collect();
                dec.decode(&llr).0 != info
            })
            .count();
        errors as f64 / FRAMES as f64
    });
    for (s, f) in snrs.iter().zip(fer.chunks(2)) {
        writeln!(out, "| {s:.2} | {:.4} | {:.4} |", f[0], f[1]).unwrap();
    }
}

fn cpu(out: &mut String) {
    let seconds = 20.0;
    const RUNS: usize = 50;
    let noise = Gauss::new(5).vec((seconds * FS) as usize);
    writeln!(
        out,
        "## Processing time, hop {HOP_S} s\n\n`frame` = the window that completes one, 5 dB, decode included.\n\n\
         | frame | idle, ms per hop | share of realtime | frame, ms |\n|---|---:|---:|---:|"
    )
    .unwrap();
    for kind in ShortKind::ALL {
        let dec = ShortDecoder::new(kind);
        let t = Instant::now();
        receive(&dec, &noise);
        let idle = t.elapsed().as_secs_f64();

        let bytes = vec![0xA5; kind.k_bytes()];
        let mut tx = vec![0.0; (CONTEXT_S * FS) as usize];
        tx.extend(modulate_symbols(
            kind.waveform(),
            &short_frame(kind, &bytes),
            &TxOptions::default(),
        ));
        tx.resize(tx.len() + dec.reach().1, 0.0);
        let ch = common::Channel {
            snr_db: 5.0,
            drift_ppm: 0.0,
            seed: 6,
            hops: 1,
        };
        let audio = ch.run(&[], &tx);
        let t = Instant::now();
        for _ in 0..RUNS {
            let f = dec.decode(&audio, 0, 0.0..f64::INFINITY);
            assert!(f.iter().any(|f| f.bytes.as_ref() == Some(&bytes)));
        }
        writeln!(
            out,
            "| {kind:?} | {:.2} | {:.3} | {:.1} |",
            idle / (seconds / HOP_S) * 1e3,
            idle / seconds,
            t.elapsed().as_secs_f64() / RUNS as f64 * 1e3
        )
        .unwrap();
    }
}

fn main() {
    let mut args = parse_args();
    std::fs::create_dir_all(&args.work).expect("work directory");
    args.work = std::path::absolute(&args.work).expect("work directory");
    let mut out = String::from("# Short frames (connected mode) study\n\n");
    let all = args.part == "all";
    if all || args.part == "coding" {
        coding(&args, &mut out);
        out.push('\n');
    }
    if all || args.part == "cpu" {
        cpu(&mut out);
        out.push('\n');
    }
    if all || args.part == "pfa" {
        pfa(&args, &mut out);
        out.push('\n');
    }
    if all || args.part == "frames" {
        frames(&args, &mut out);
    }
    print!("{out}");
    if let Some(path) = &args.out {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("create output directory");
        }
        std::fs::write(path, &out).expect("write report");
    }
}

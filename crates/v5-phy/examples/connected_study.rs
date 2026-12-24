//! Bursts of the connected mode through the bench channel
//! (`study/nbfm_channel_sim.py`, GNU Radio):
//!
//! - `thresholds`: codeword loss of every transfer profile in full
//!   superframes against the SNR, and the MER measured there;
//! - `sizes`: codeword loss against the number of codewords of the
//!   superframe (the choice of N_MIN), around the threshold of each profile.
//!   One recording holds every size, so they meet the same channel and the
//!   same noise;
//! - `cpu`: time to build the decoder of a superframe size and to decode a
//!   superframe.
//!
//! ```text
//! cargo run --release -p v5-phy --example connected_study -- \
//!     --python <python with GNU Radio> [--part thresholds|sizes|cpu|all] \
//!     [--jobs 6] [--seeds 6] [--profiles HIGH4,HIGH+] \
//!     [--out results/connected/report.md]
//! ```

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use common::{read_wav, run_python, write_wav, FS};
use v5_phy::connected::{burst_transmission_samples, transfer_profiles, BurstPlan};
use v5_phy::modulate::TxOptions;
use v5_phy::pn::Xorshift64Star;
use v5_phy::rx::connected::BurstDecoder;
use v5_phy::rx::short::ShortDecoder;
use v5_phy::{Profile, ShortKind};

/// Superframe sizes compared, besides the profile's N.
const SIZES: [usize; 7] = [1, 2, 3, 4, 5, 6, 8];
/// Codewords at least per size in one recording.
const CW_PER_SIZE: usize = 12;
/// Span of the thresholds sweep (dB), from [`first_db`].
const COARSE_SPAN_DB: i32 = 36;
/// SNR of the sizes part, from the threshold at 10 % loss (dB).
const OFFSETS_DB: [f64; 10] = [-1.5, -1.0, -0.5, 0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0];
/// The same on the faded channel.
const FADED_OFFSETS_DB: [f64; 3] = [2.0, 5.0, 8.0];

const HOPS: [(&str, &[&str]); 2] = [("1 hop", &[]), ("2 hops", &["--hops", "2"])];
const FADED: &[&str] = &[
    "--hops",
    "2",
    "--multipath",
    "20:-3:0.3",
    "--burst-gain-db",
    "6",
];

struct Args {
    part: String,
    python: PathBuf,
    jobs: usize,
    seeds: usize,
    profiles: Vec<&'static Profile>,
    work: PathBuf,
    out: Option<PathBuf>,
}

fn parse_args() -> Args {
    let transfer = transfer_profiles;
    let mut a = Args {
        part: "all".into(),
        python: "python".into(),
        jobs: 6,
        seeds: 6,
        profiles: transfer().collect(),
        work: std::env::temp_dir().join("v5-connected-study"),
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
            "--profiles" => {
                a.profiles = v
                    .split(',')
                    .map(|n| transfer().find(|p| p.name == n).expect("transfer profile"))
                    .collect()
            }
            "--work" => a.work = v.into(),
            "--out" => a.out = Some(v.into()),
            _ => panic!("unknown option {k}"),
        }
    }
    a
}

/// Codewords sent and lost, and the MER of the superframes.
#[derive(Clone, Copy, Default)]
struct Count {
    sent: usize,
    lost: usize,
    /// Superframes demodulated, sum of their MER (dB).
    sfs: usize,
    mer_sum: f64,
}

impl Count {
    fn add(&mut self, o: &Count) {
        self.sent += o.sent;
        self.lost += o.lost;
        self.sfs += o.sfs;
        self.mer_sum += o.mer_sum;
    }

    /// Share of codewords lost; all of them when no S frame was decoded.
    fn loss(&self) -> f64 {
        if self.sent == 0 {
            return 1.0;
        }
        self.lost as f64 / self.sent as f64
    }

    fn mer_db(&self) -> f64 {
        self.mer_sum / self.sfs as f64
    }
}

/// One superframe burst per entry of `sizes` through the simulator; the
/// counts by size.
fn run(
    args: &Args,
    p: &'static Profile,
    sizes: &[usize],
    flags: &[&str],
    snr: f64,
    seed: u64,
) -> HashMap<usize, Count> {
    let mut g = Xorshift64Star::from_state((seed << 8) | 1);
    let mut tx = Vec::new();
    let mut sent = Vec::new();
    for (i, &n) in sizes.iter().enumerate() {
        let plan = BurstPlan {
            sizes: vec![n],
            ..BurstPlan::new(p, 1, i as u8, 0, p.n_cw())
        };
        let mut head = vec![0xA0; 36];
        head[0] = i as u8;
        let packets: Vec<Vec<u8>> = (0..n)
            .map(|_| (0..p.k_bytes()).map(|_| g.next_u64() as u8).collect())
            .collect();
        let opts = TxOptions::default();
        tx.extend(burst_transmission_samples(
            0.1,
            &[&head],
            &plan,
            &packets,
            &opts,
        ));
        sent.push((head, plan, packets));
    }
    tx.extend(std::iter::repeat_n(0.0, (0.1 * FS) as usize));
    let stem = format!(
        "{}-{}-{snr:.2}-{seed}-{}",
        p.index,
        flags.len(),
        sizes.len()
    );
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
    cmd.extend(flags.iter().map(|f| f.to_string()));
    run_python(&args.python, &cmd);
    let audio = read_wav(&rx_wav);
    let _ = std::fs::remove_file(&tx_wav);
    let _ = std::fs::remove_file(&rx_wav);

    let heads = ShortDecoder::new(ShortKind::S).decode(&audio, 0, 0.0..f64::INFINITY);
    let mut out: HashMap<usize, Count> = HashMap::new();
    for (head, plan, packets) in sent {
        // A lost S frame is another matter: its burst is not counted.
        let Some(h) = heads.iter().find(|f| f.bytes.as_ref() == Some(&head)) else {
            continue;
        };
        let n = packets.len();
        let sfs = BurstDecoder::new(plan).decode_all(&audio, 0, h);
        let ok = sfs
            .iter()
            .flat_map(|sf| &sf.cws)
            .filter(|c| packets.contains(&c.bytes))
            .count();
        let mer: Vec<f64> = sfs
            .iter()
            .map(|sf| -sf.evm_db)
            .filter(|m| m.is_finite())
            .collect();
        out.entry(n).or_default().add(&Count {
            sent: n,
            lost: n - ok,
            sfs: mer.len(),
            mer_sum: mer.iter().sum(),
        });
    }
    out
}

/// SNR where the loss falls to `target`, from points sorted by SNR; `None`
/// when the highest SNR is still above it.
fn crossing(points: &[(f64, f64)], target: f64) -> Option<f64> {
    let i = points.iter().rposition(|p| p.1 > target)?;
    let (a, b) = (points[i], points.get(i + 1)?);
    Some(a.0 + (b.0 - a.0) * (a.1 - target) / (a.1 - b.1))
}

fn db(v: Option<f64>) -> String {
    v.map_or("-".into(), |v| format!("{v:.1}"))
}

/// Lowest SNR of the thresholds sweep: well under the threshold of the
/// constellation.
fn first_db(p: &Profile) -> i32 {
    3 * p.bps() as i32 - 10
}

/// Report of the thresholds; returns the SNR at 10 % loss by (profile,
/// hops).
fn thresholds(args: &Args, out: &mut String) -> HashMap<(u8, usize), f64> {
    let snrs_of = |p: &Profile| -> Vec<f64> {
        (0..=COARSE_SPAN_DB)
            .map(|i| f64::from(first_db(p) + i))
            .collect()
    };
    let n_snr = COARSE_SPAN_DB as usize + 1;
    let mut points = Vec::new();
    for &p in &args.profiles {
        for h in 0..HOPS.len() {
            for snr in snrs_of(p) {
                points.push((p, h, snr));
            }
        }
    }
    let counts = common::parallel(&points, args.jobs, |&(p, h, snr)| {
        let sizes = vec![p.n_cw(); args.seeds];
        run(args, p, &sizes, HOPS[h].1, snr, (320.0 + snr) as u64)
            .remove(&p.n_cw())
            .unwrap_or_default()
    });
    writeln!(
        out,
        "## Thresholds, full superframes\n\nSNR (dB, in the audio band) where the codeword \
         loss falls to 10 % and 1 %, and MER (dB) measured by the receiver at the 1 % point. \
         SNR step 1 dB, {} superframes per point.\n\n\
         | profile | net bit/s | 1 hop, 10 % | 1 hop, 1 % | MER | 2 hops, 10 % | 2 hops, 1 % | MER |\n\
         |---|---:|---:|---:|---:|---:|---:|---:|",
        args.seeds
    )
    .unwrap();
    let mut found = HashMap::new();
    for (pc, &p) in counts.chunks(n_snr * HOPS.len()).zip(&args.profiles) {
        let snrs = snrs_of(p);
        write!(out, "| {} | {:.0} |", p.name, p.net_bit_rate()).unwrap();
        for (h, c) in pc.chunks(n_snr).enumerate() {
            let loss: Vec<(f64, f64)> = snrs.iter().zip(c).map(|(&s, c)| (s, c.loss())).collect();
            let (t10, t1) = (crossing(&loss, 0.10), crossing(&loss, 0.01));
            if let Some(t) = t10 {
                found.insert((p.index, h), t);
            }
            // MER interpolated at the 1 % point.
            let mer = t1.map(|t| {
                let i = snrs.iter().position(|&s| s >= t).unwrap_or(0).max(1);
                let (a, b) = (c[i - 1].mer_db(), c[i].mer_db());
                a + (b - a) * (t - snrs[i - 1])
            });
            write!(out, " {} | {} | {} |", db(t10), db(t1), db(mer)).unwrap();
        }
        writeln!(out).unwrap();
    }
    found
}

fn sizes(args: &Args, t10: &HashMap<(u8, usize), f64>, out: &mut String) {
    let list = |p: &Profile| -> Vec<usize> {
        let mut s: Vec<usize> = SIZES.into_iter().filter(|&n| n < p.n_cw()).collect();
        s.push(p.n_cw());
        s
    };
    // (profile, channel, SNR offset, seed); channel 2 = faded.
    let mut points = Vec::new();
    for &p in &args.profiles {
        for c in 0..=HOPS.len() {
            let Some(&t) = t10.get(&(p.index, c.min(HOPS.len() - 1))) else {
                continue;
            };
            let offsets: &[f64] = if c == HOPS.len() {
                &FADED_OFFSETS_DB
            } else {
                &OFFSETS_DB
            };
            for &o in offsets {
                for s in 0..args.seeds {
                    points.push((p, c, t + o, o, 500 + s as u64));
                }
            }
        }
    }
    let counts = common::parallel(&points, args.jobs, |&(p, c, snr, _, seed)| {
        let mut bursts: Vec<usize> = list(p)
            .into_iter()
            .flat_map(|n| std::iter::repeat_n(n, CW_PER_SIZE.div_ceil(n)))
            .collect();
        // Sizes spread over the recording.
        let mut g = Xorshift64Star::from_state(seed | 1);
        for i in (1..bursts.len()).rev() {
            bursts.swap(i, (g.next_u64() >> 33) as usize % (i + 1));
        }
        let flags = HOPS.get(c).map_or(FADED, |h| h.1);
        run(args, p, &bursts, flags, snr, seed)
    });
    let mut total: HashMap<(u8, usize, i64, usize), Count> = HashMap::new();
    for ((p, c, _, o, _), by_size) in points.iter().zip(&counts) {
        for (&n, k) in by_size {
            total
                .entry((p.index, *c, (o * 10.0) as i64, n))
                .or_default()
                .add(k);
        }
    }
    let loss = |p: &Profile, c: usize, o: f64, n: usize| {
        total
            .get(&(p.index, c, (o * 10.0) as i64, n))
            .map(Count::loss)
    };
    let head: String = SIZES.iter().map(|n| format!(" {n} |")).collect();
    let rule = "---:|".repeat(SIZES.len() + 1);
    for (c, (name, _)) in HOPS.iter().enumerate() {
        writeln!(
            out,
            "\n## Superframe size, {name}\n\nSNR (dB) needed for 10 % codeword loss, above that \
             of the full superframe, by codewords in the superframe. At least {} codewords per \
             size and SNR, SNR step 0.5 dB; `<` = under 10 % over the whole \
             range swept, `>` = still above at its end, `?` = no value for the full superframe.\n\n\
             | profile |{head} N |\n|---|{rule}",
            CW_PER_SIZE * args.seeds
        )
        .unwrap();
        for &p in &args.profiles {
            let points_of = |n: usize| -> Vec<(f64, f64)> {
                OFFSETS_DB
                    .iter()
                    .filter_map(|&o| Some((o, loss(p, c, o, n)?)))
                    .collect()
            };
            let at = |n: usize| crossing(&points_of(n), 0.10);
            let full = at(p.n_cw());
            write!(out, "| {} |", p.name).unwrap();
            for n in SIZES {
                let cell = match (n < p.n_cw(), at(n), full) {
                    (false, ..) => "".into(),
                    (_, Some(a), Some(f)) => format!("{:+.1}", a - f),
                    (_, _, None) => "?".into(),
                    _ if points_of(n).iter().all(|q| q.1 <= 0.10) => "<".into(),
                    _ => ">".into(),
                };
                write!(out, " {cell} |").unwrap();
            }
            writeln!(out, " {} |", p.n_cw()).unwrap();
        }
    }
    writeln!(
        out,
        "\n## Superframe size, fading\n\nCodeword loss (%): 2 hops, TX overdriven by 6 dB, echo \
         20 us -3 dB with 0.3 Hz Doppler, SNR = 2-hop threshold plus the offset.\n\n\
         | profile | offset dB |{head} N |\n|---|---:|{rule}"
    )
    .unwrap();
    for &p in &args.profiles {
        for o in FADED_OFFSETS_DB {
            write!(out, "| {} | +{o:.0} |", p.name).unwrap();
            for n in SIZES {
                let v = loss(p, HOPS.len(), o, n).filter(|_| n < p.n_cw());
                write!(
                    out,
                    " {} |",
                    v.map_or(String::new(), |v| format!("{:.0}", 100.0 * v))
                )
                .unwrap();
            }
            let v = loss(p, HOPS.len(), o, p.n_cw());
            writeln!(
                out,
                " {} |",
                v.map_or("-".into(), |v| format!("{:.0}", 100.0 * v))
            )
            .unwrap();
        }
    }
}

fn cpu(args: &Args, out: &mut String) {
    writeln!(
        out,
        "## Processing time\n\nOne thread, 4 codewords and a full superframe, 28 dB, linear \
         channel. `build`: tables of one superframe size.\n\n\
         | profile | build 4, ms | decode 4, ms | build N, ms | decode N, ms | share of realtime |\n\
         |---|---:|---:|---:|---:|---:|"
    )
    .unwrap();
    for &p in &args.profiles {
        write!(out, "| {} |", p.name).unwrap();
        let mut share = 0.0;
        for n in [4, p.n_cw()] {
            let plan = BurstPlan::new(p, 1, 0, 0, n);
            let packets: Vec<Vec<u8>> = (0..n).map(|i| vec![i as u8; p.k_bytes()]).collect();
            let tx =
                burst_transmission_samples(0.1, &[[1; 36]], &plan, &packets, &TxOptions::default());
            let ch = common::Channel {
                snr_db: 28.0,
                drift_ppm: 50.0,
                seed: 4,
                hops: 1,
            };
            let audio = ch.run(&vec![0.0; (0.5 * FS) as usize], &tx);
            let heads = ShortDecoder::new(ShortKind::S).decode(&audio, 0, 0.0..f64::INFINITY);
            let h = heads.iter().find(|f| f.bytes.is_some()).expect("S frame");
            const RUNS: usize = 10;
            let t = Instant::now();
            for _ in 0..RUNS {
                std::hint::black_box(BurstDecoder::new(plan.clone()));
            }
            let build = t.elapsed().as_secs_f64() / RUNS as f64;
            let dec = BurstDecoder::new(plan.clone());
            let t = Instant::now();
            for _ in 0..RUNS {
                let sfs = dec.decode_all(&audio, 0, h);
                assert_eq!(sfs[0].cws.len(), n, "{}", p.name);
            }
            let decode = t.elapsed().as_secs_f64() / RUNS as f64;
            write!(out, " {:.1} | {:.1} |", build * 1e3, decode * 1e3).unwrap();
            share = decode / plan.duration_s();
        }
        writeln!(out, " {share:.3} |").unwrap();
    }
}

fn main() {
    let mut args = parse_args();
    std::fs::create_dir_all(&args.work).expect("work directory");
    args.work = std::path::absolute(&args.work).expect("work directory");
    let mut out = String::from("# Connected burst study\n\n");
    let all = args.part == "all";
    if all || args.part == "cpu" {
        cpu(&args, &mut out);
        out.push('\n');
    }
    if all || args.part == "thresholds" || args.part == "sizes" {
        let t10 = thresholds(&args, &mut out);
        if args.part != "thresholds" {
            sizes(&args, &t10, &mut out);
        }
    }
    print!("{out}");
    if let Some(path) = &args.out {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("create output directory");
        }
        std::fs::write(path, &out).expect("write report");
    }
}

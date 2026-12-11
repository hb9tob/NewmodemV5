//! Does a T/2 FFE trained by regularised LS on the sparse known symbols of
//! one superframe (CTRL sync + pilots) match one trained on a contiguous
//! block? Measured through the calibrated NBFM simulator
//! (`study/nbfm_channel_sim.py`, preset hb9mm).
//!
//! ```text
//! cargo run --release -p v5-phy --example ls_ffe_study -- \
//!     --python <python with GNU Radio + scipy> [--jobs 12] [--out results/ls_ffe]
//! ```
//!
//! Training sets (all evaluated on the DATA symbols of the same SF):
//! - A: CTRL sync + pilots of the SF;
//! - B: same over the SF and its neighbour SF;
//! - C: A, then a decision-aided pass adding the data symbols whose
//!   posterior LLRs (first LDPC pass) all exceed a threshold;
//! - D: a contiguous 256-symbol known block placed just before the SF
//!   (test-only reference, never part of the PHY);
//! - E_M: A plus the last M symbols of that block, i.e. M contiguous known
//!   symbols glued to the CTRL sync (what adding M symbols to CTRL buys).
//!
//! The equaliser is isolated: the capture is resampled with the true SFO,
//! the SF positions are the truth plus a channel delay measured once per
//! (profile, hops) by `rx::acquire`, the phase is not tracked (no CFO on
//! the FM family). Required SNR = lowest SNR (0.25 dB bisection) from which
//! the post-LDPC BER stays below 1e-5 over >= 2e5 info bits.

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex};

use common::{civil_from_days, parallel, read_wav, run_python, write_wav};
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::{interp, interp_complex};
use v5_dsp::ffe::{confident_decisions, train_ls};
use v5_dsp::interleaver::{apply_permutation_f32, deinterleave_table, interleave_table};
use v5_dsp::ldpc::decoder::LdpcDecoder;
use v5_dsp::rrc::rrc_taps;
use v5_dsp::scrambler::scramble;
use v5_dsp::soft_demod::llr_maxlog;
use v5_dsp::types::Complex64;
use v5_phy::burst::{build_burst, Burst, BurstContent};
use v5_phy::codeword::META_BYTES;
use v5_phy::modulate::{modulate_symbols, symbol0_sample, TxOptions};
use v5_phy::pn::{qpsk_symbol, Xorshift64Star};
use v5_phy::profile::{Profile, LDPC_N, RRC_SPAN_SYM};
use v5_phy::rx::acquire::Acquirer;
use v5_phy::superframe::{SymbolKind, SymbolMap};
use v5_phy::FM_FAMILY;

const FS: f64 = 48_000.0;
const STUDY_PROFILES: [&str; 4] = ["HIGH++", "HIGH", "ROBUST", "ULTRA"];
/// (hops, SFO ppm).
const CHANNELS: [(u32, f64); 4] = [(1, 0.0), (1, -105.0), (2, 0.0), (2, -105.0)];
const COARSE_SNRS: [f64; 6] = [5.0, 10.0, 15.0, 20.0, 25.0, 30.0];
/// SNRs of the MSE comparison (the decision rule).
const TABLE_SNRS: [f64; 5] = [10.0, 15.0, 20.0, 25.0, 30.0];
const SNR_MIN: f64 = -20.0;
const SNR_MAX: f64 = 40.0;
const SNR_RES: f64 = 0.25;
const TAPS: [usize; 6] = [5, 9, 13, 17, 25, 33];
const RIDGES: [f64; 4] = [1e-4, 1e-3, 1e-2, 1e-1];
const DA_THRESHOLDS: [f32; 3] = [3.0, 6.0, 12.0];
/// Contiguous known block of the reference D (symbols).
const BLOCK: usize = 256;
/// Sizes M of the CTRL extension E_M.
const EXT: [usize; 3] = [32, 64, 128];
const BER_TARGET: f64 = 1e-5;
const BITS_PER_POINT: usize = 200_000;
const MAX_CAPTURE_S: f64 = 150.0;
const LDPC_ITERS: usize = 50;
/// Symbols of margin around the symbols an SF analysis needs.
const MARGIN_SYM: usize = 24;
const START_DELAY_S: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Method {
    A,
    B,
    C,
    D,
    E(usize),
}

impl Method {
    fn label(&self) -> String {
        match self {
            Method::A => "A".into(),
            Method::B => "B".into(),
            Method::C => "C".into(),
            Method::D => "D".into(),
            Method::E(m) => format!("E{m}"),
        }
    }
}

fn methods() -> Vec<Method> {
    let mut v = vec![Method::A, Method::B, Method::C, Method::D];
    v.extend(EXT.iter().map(|&m| Method::E(m)));
    v
}

#[derive(Clone, Copy, Debug)]
struct Config {
    method: Method,
    taps: usize,
    ridge: f64,
    /// Decision-aided threshold (C only).
    thr: f32,
}

fn all_configs() -> Vec<Config> {
    let mut v = Vec::new();
    for m in methods() {
        for &taps in &TAPS {
            for &ridge in &RIDGES {
                if m == Method::C {
                    for &thr in &DA_THRESHOLDS {
                        v.push(Config {
                            method: m,
                            taps,
                            ridge,
                            thr,
                        });
                    }
                } else {
                    v.push(Config {
                        method: m,
                        taps,
                        ridge,
                        thr: 0.0,
                    });
                }
            }
        }
    }
    v
}

/// Accumulated statistics of one configuration at one SNR.
#[derive(Clone, Copy, Debug, Default)]
struct Acc {
    se: f64,
    n_sym: usize,
    bit_err: usize,
    bits: usize,
    cw_fail: usize,
    cws: usize,
    /// SFs where the equaliser could not be trained.
    untrained: usize,
}

impl Acc {
    fn add(&mut self, o: &Acc) {
        self.se += o.se;
        self.n_sym += o.n_sym;
        self.bit_err += o.bit_err;
        self.bits += o.bits;
        self.cw_fail += o.cw_fail;
        self.cws += o.cws;
        self.untrained += o.untrained;
    }
    fn mse_db(&self) -> f64 {
        10.0 * (self.se / self.n_sym.max(1) as f64).log10()
    }
    fn ber(&self) -> f64 {
        self.bit_err as f64 / self.bits.max(1) as f64
    }
    fn passes(&self) -> bool {
        self.bits > 0 && self.ber() < BER_TARGET
    }
}

struct Args {
    python: PathBuf,
    out: PathBuf,
    work: PathBuf,
    jobs: usize,
}

fn parse_args() -> Args {
    let mut a = Args {
        python: PathBuf::from("python"),
        out: PathBuf::from("results/ls_ffe"),
        work: PathBuf::from("target/ls-ffe-study"),
        jobs: 12,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or_else(|| panic!("{k}: missing value"));
        match k.as_str() {
            "--python" => a.python = v.into(),
            "--out" => a.out = v.into(),
            "--work" => a.work = v.into(),
            "--jobs" => a.jobs = v.parse().expect("--jobs"),
            _ => panic!("unknown option {k}"),
        }
    }
    a
}

/// Counting semaphore bounding the concurrent simulator runs.
struct Semaphore {
    free: Mutex<usize>,
    cv: Condvar,
}

impl Semaphore {
    fn new(n: usize) -> Self {
        Self {
            free: Mutex::new(n),
            cv: Condvar::new(),
        }
    }
    fn run<R>(&self, f: impl FnOnce() -> R) -> R {
        let mut g = self.free.lock().unwrap();
        while *g == 0 {
            g = self.cv.wait(g).unwrap();
        }
        *g -= 1;
        drop(g);
        let r = f();
        *self.free.lock().unwrap() += 1;
        self.cv.notify_one();
        r
    }
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The transmitted test stream: lead-in, then [block][SF] per SF, then EOT.
struct Stream {
    symbols: Vec<Complex64>,
    /// Stream index of CTRL sync 0 of each SF.
    sf_j: Vec<usize>,
    maps: Vec<SymbolMap>,
    /// Packets (DATA codeword payloads) of each SF.
    packets: Vec<Vec<Vec<u8>>>,
}

fn build_stream(p: &Profile, n_sf: usize, seed: u64) -> Stream {
    let mut g = Xorshift64Star::from_state(splitmix(seed) | 1);
    let n = p.n_cw();
    let packets: Vec<Vec<u8>> = (0..n_sf * n)
        .map(|_| (0..p.k_bytes()).map(|_| g.next_u64() as u8).collect())
        .collect();
    let meta: Vec<u8> = (0..META_BYTES).map(|_| g.next_u64() as u8).collect();
    let burst: Burst = build_burst(
        p,
        &BurstContent {
            session_id: 0x4242,
            base_esi: 0,
            meta_payload: &meta,
            packets: &packets,
        },
    );
    let mut symbols = burst.symbols[..burst.lead_in_len].to_vec();
    let mut sf_j = Vec::new();
    let mut maps = Vec::new();
    for sf in &burst.superframes {
        let r = p.r_out();
        symbols.extend((0..BLOCK).map(|_| qpsk_symbol(g.next_quarter(), r)));
        sf_j.push(symbols.len());
        symbols.extend_from_slice(&burst.symbols[sf.start..sf.start + sf.map.len()]);
        maps.push(sf.map.clone());
    }
    symbols.extend_from_slice(&burst.symbols[burst.eot_starts[0]..]);
    Stream {
        symbols,
        sf_j,
        maps,
        packets: packets.chunks(n).map(|c| c.to_vec()).collect(),
    }
}

/// A received capture, resampled back to the TX clock.
struct Rx {
    audio: Vec<f32>,
    /// Position (samples) of the centre of stream symbol 0, delay excluded.
    sym0: f64,
}

fn simulate(
    args: &Args,
    p: &Profile,
    stream: &Stream,
    hops: u32,
    sfo: f64,
    snr: f64,
    seed: u64,
) -> Rx {
    let tx = modulate_symbols(p, &stream.symbols, &TxOptions::default());
    let stem = format!("{:016x}", splitmix(seed ^ 0x5EED));
    let tx_wav = args.work.join(format!("{stem}-tx.wav"));
    let rx_wav = args.work.join(format!("{stem}-rx.wav"));
    let info = args.work.join(format!("{stem}.json"));
    write_wav(&tx_wav, &tx);
    let cmd: Vec<String> = vec![
        "study/nbfm_channel_sim.py".into(),
        tx_wav.display().to_string(),
        rx_wav.display().to_string(),
        "--snr-db".into(),
        snr.to_string(),
        "--seed".into(),
        // The simulator seeds GNU Radio with seed * 16 + hop (int32).
        (seed % 100_000_000).to_string(),
        "--drift-ppm".into(),
        sfo.to_string(),
        "--thermal-ppm".into(),
        "0".into(),
        "--hops".into(),
        hops.to_string(),
        "--start-delay".into(),
        START_DELAY_S.to_string(),
        "--info-json".into(),
        info.display().to_string(),
    ];
    run_python(&args.python, &cmd);
    let y = read_wav(&rx_wav);
    let j: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&info).unwrap()).unwrap();
    for f in [&tx_wav, &rx_wav, &info] {
        let _ = std::fs::remove_file(f);
    }
    let burst_in = j["burst_start_s"].as_f64().unwrap() * FS;
    // Undo the clock offset: input time t appears at output t / (1 - d).
    let r = 1.0 / (1.0 - sfo * 1e-6);
    let n_out = ((y.len() as f64 - 3.0) / r).floor() as usize;
    let audio = if sfo == 0.0 {
        y
    } else {
        (0..n_out).map(|n| interp(&y, n as f64 * r)).collect()
    };
    Rx {
        audio,
        sym0: burst_in + symbol0_sample(p) as f64,
    }
}

/// Channel delay (samples) of (profile, hops): median offset of the
/// `rx::acquire` detections against the truth at 30 dB, 0 ppm.
fn measure_delay(args: &Args, p: &'static Profile, hops: u32) -> f64 {
    let stream = build_stream(p, 4, 0xDE1A + hops as u64 * 7 + p.index as u64 * 131);
    let rx = simulate(args, p, &stream, hops, 0.0, 30.0, 0xDE1A + p.index as u64);
    let acq = Acquirer::new([p]);
    let truth: Vec<f64> = stream
        .sf_j
        .iter()
        .map(|&j| rx.sym0 + (j * p.sps) as f64)
        .collect();
    let (w, h) = ((10.0 * FS) as usize, (5.0 * FS) as usize);
    let tol = (p.l_sf() * p.sps) as f64 / 4.0;
    let mut offs = Vec::new();
    let mut a = 0usize;
    loop {
        let b = (a + w).min(rx.audio.len());
        for d in acq
            .acquire(&rx.audio[a..b])
            .into_iter()
            .filter(|d| d.template_inside)
        {
            let s = d.start + a as f64;
            if let Some(e) = truth.iter().map(|&t| s - t).find(|e| e.abs() < tol) {
                offs.push(e);
            }
        }
        if b == rx.audio.len() {
            break;
        }
        a += h;
    }
    assert!(!offs.is_empty(), "{}: no detection for the delay", p.name);
    offs.sort_by(|x, y| x.total_cmp(y));
    offs[offs.len() / 2]
}

/// Per-profile decoding resources.
struct Codec {
    ldpc: LdpcDecoder,
    deint: Vec<usize>,
    inter: Vec<usize>,
    rrc: Vec<f64>,
}

impl Codec {
    fn new(p: &Profile) -> Self {
        let n_pad = p.cw_data_syms() * p.bps();
        Self {
            ldpc: LdpcDecoder::new(p.ldpc_rate, LDPC_ITERS),
            deint: deinterleave_table(n_pad, p.constellation),
            inter: interleave_table(n_pad, p.constellation),
            rrc: rrc_taps(p.beta, RRC_SPAN_SYM, p.sps),
        }
    }
}

fn info_bits(packet: &[u8]) -> Vec<u8> {
    scramble(packet)
        .iter()
        .flat_map(|&b| (0..8).rev().map(move |i| (b >> i) & 1))
        .collect()
}

/// One SF prepared for equalisation: T/2 samples and index sets, symbol
/// indices relative to `j0`.
struct SfView {
    z: Vec<Complex64>,
    j0: usize,
    known_sf: Vec<isize>,
    known_nb: Vec<isize>,
    block: Vec<isize>,
    /// Data symbols of each DATA codeword, in codeword symbol order.
    cw_syms: Vec<Vec<isize>>,
}

fn known_positions(map: &SymbolMap) -> Vec<usize> {
    map.positions(|k| matches!(k, SymbolKind::CtrlSync(_) | SymbolKind::Pilot(_)))
}

fn sf_view(p: &Profile, codec: &Codec, rx: &Rx, delay: f64, st: &Stream, s: usize) -> SfView {
    let nb = if s + 1 < st.sf_j.len() { s + 1 } else { s - 1 };
    let block_j = st.sf_j[s] - BLOCK;
    let j0 = block_j.min(st.sf_j[nb]) - MARGIN_SYM;
    let j1 = (st.sf_j[s] + st.maps[s].len()).max(st.sf_j[nb] + st.maps[nb].len()) + MARGIN_SYM;
    let sps = p.sps as f64;
    let centre = |j: usize| rx.sym0 + delay + j as f64 * sps;
    let span = (RRC_SPAN_SYM * p.sps) as f64;
    let a = (centre(j0) - span).floor().max(0.0) as usize;
    let b = ((centre(j1) + span).ceil() as usize).min(rx.audio.len());
    let mf = matched_filter(&downmix(&rx.audio[a..b], p.centre_hz), &codec.rrc);
    let half = sps / 2.0;
    let z: Vec<Complex64> = (0..2 * (j1 - j0))
        .map(|m| interp_complex(&mf, centre(j0) - a as f64 + m as f64 * half))
        .collect();
    let rel = |base: usize, v: Vec<usize>| -> Vec<isize> {
        v.into_iter().map(|x| (base + x - j0) as isize).collect()
    };
    SfView {
        z,
        j0,
        known_sf: rel(st.sf_j[s], known_positions(&st.maps[s])),
        known_nb: rel(st.sf_j[nb], known_positions(&st.maps[nb])),
        block: rel(block_j, (0..BLOCK).collect()),
        cw_syms: (0..p.n_cw() as u16)
            .map(|c| rel(st.sf_j[s], st.maps[s].data_positions(c)))
            .collect(),
    }
}

/// Equalised, gain-corrected data symbols of every codeword and the noise
/// variance estimated on the training rows.
struct Equalised {
    cw_y: Vec<Vec<Complex64>>,
    sigma2: f64,
}

fn equalise(
    v: &SfView,
    known: &[(isize, Complex64)],
    taps: usize,
    ridge: f64,
) -> Option<Equalised> {
    let ffe = train_ls(&v.z, 0, known, taps, ridge)?;
    let idx: Vec<isize> = known.iter().map(|k| k.0).collect();
    let y = ffe.apply(&v.z, 0, &idx);
    // Complex gain (removes the LS / ridge shrink), then noise variance
    // with the LS degrees of freedom.
    let (mut num, mut den) = (Complex64::new(0.0, 0.0), 0.0);
    for (yi, k) in y.iter().zip(known) {
        num += yi * k.1.conj();
        den += k.1.norm_sqr();
    }
    let g = num / den;
    let rss: f64 = y
        .iter()
        .zip(known)
        .map(|(yi, k)| (yi / g - k.1).norm_sqr())
        .sum();
    let dof = (ffe.n_train.saturating_sub(taps)).max(1) as f64;
    Some(Equalised {
        cw_y: v
            .cw_syms
            .iter()
            .map(|c| ffe.apply(&v.z, 0, c).into_iter().map(|x| x / g).collect())
            .collect(),
        sigma2: (rss / dof).max(1e-9),
    })
}

/// MSE, BER and posteriors of one equalisation of one SF.
fn score(
    p: &Profile,
    codec: &Codec,
    v: &SfView,
    st: &Stream,
    s: usize,
    eq: &Equalised,
    acc: &mut Acc,
) -> Vec<Vec<f32>> {
    let c = p.data_constellation();
    let mut posts = Vec::new();
    for (cw, y) in eq.cw_y.iter().enumerate() {
        for (yi, &n) in y.iter().zip(&v.cw_syms[cw]) {
            acc.se += (yi - st.symbols[v.j0 + n as usize]).norm_sqr();
            acc.n_sym += 1;
        }
        let llr = llr_maxlog(y, &c, eq.sigma2);
        let deint = apply_permutation_f32(&llr, &codec.deint);
        let out = codec.ldpc.decode_full(&deint[..LDPC_N]);
        let truth = info_bits(&st.packets[s][cw]);
        let e = out
            .info_bits
            .iter()
            .zip(&truth)
            .filter(|(a, b)| a != b)
            .count();
        acc.bit_err += e;
        acc.bits += truth.len();
        acc.cws += 1;
        acc.cw_fail += usize::from(e > 0 || !out.converged);
        posts.push(out.posterior);
    }
    posts
}

type FirstPass = HashMap<(usize, u64), Option<(Acc, Vec<Vec<f32>>)>>;

/// Equalise with training set A at the taps/ridge of `cfg` (cached): the
/// statistics and the LDPC posteriors of every DATA codeword.
fn first_pass<'a>(
    cache: &'a mut FirstPass,
    p: &Profile,
    codec: &Codec,
    v: &SfView,
    st: &Stream,
    s: usize,
    known_a: &[(isize, Complex64)],
    cfg: &Config,
) -> Option<&'a (Acc, Vec<Vec<f32>>)> {
    cache
        .entry((cfg.taps, cfg.ridge.to_bits()))
        .or_insert_with(|| {
            let mut a = Acc::default();
            equalise(v, known_a, cfg.taps, cfg.ridge).map(|eq| {
                let posts = score(p, codec, v, st, s, &eq, &mut a);
                (a, posts)
            })
        })
        .as_ref()
}

/// Evaluate `configs` on every SF of one capture.
fn eval_capture(
    p: &Profile,
    codec: &Codec,
    rx: &Rx,
    delay: f64,
    st: &Stream,
    configs: &[Config],
) -> Vec<Acc> {
    let c = p.data_constellation();
    let mut accs = vec![Acc::default(); configs.len()];
    let val = |n: isize, j0: usize| st.symbols[j0 + n as usize];
    for s in 0..st.sf_j.len() {
        let v = sf_view(p, codec, rx, delay, st, s);
        let pairs = |idx: &[isize]| -> Vec<(isize, Complex64)> {
            idx.iter().map(|&n| (n, val(n, v.j0))).collect()
        };
        let known_a = pairs(&v.known_sf);
        // First pass of A per (taps, ridge), shared by A and C.
        let mut first: FirstPass = HashMap::new();
        for (cfg, acc) in configs.iter().zip(accs.iter_mut()) {
            let known: Vec<(isize, Complex64)> = match cfg.method {
                Method::A => {
                    match first_pass(&mut first, p, codec, &v, st, s, &known_a, cfg) {
                        Some((a, _)) => acc.add(a),
                        None => acc.untrained += 1,
                    }
                    continue;
                }
                Method::B => {
                    let mut k = known_a.clone();
                    k.extend(pairs(&v.known_nb));
                    k
                }
                Method::D => pairs(&v.block),
                Method::E(m) => {
                    let mut k = known_a.clone();
                    k.extend(pairs(&v.block[BLOCK - m..]));
                    k
                }
                Method::C => {
                    let Some((_, posts)) =
                        first_pass(&mut first, p, codec, &v, st, s, &known_a, cfg)
                    else {
                        acc.untrained += 1;
                        continue;
                    };
                    let mut k = known_a.clone();
                    for (cw, post) in posts.iter().enumerate() {
                        // Coded-bit posteriors in symbol order; the zero
                        // padding bits are known.
                        let mut bits = post.clone();
                        bits.resize(codec.inter.len(), 30.0);
                        let sym_llr = apply_permutation_f32(&bits, &codec.inter);
                        let dec = confident_decisions(&sym_llr, &c, cfg.thr);
                        k.extend(
                            v.cw_syms[cw]
                                .iter()
                                .zip(dec)
                                .filter_map(|(&n, d)| d.map(|x| (n, x))),
                        );
                    }
                    k
                }
            };
            match equalise(&v, &known, cfg.taps, cfg.ridge) {
                Some(eq) => {
                    score(p, codec, &v, st, s, &eq, acc);
                }
                None => acc.untrained += 1,
            }
        }
    }
    accs
}

/// Simulate and evaluate one SNR point (several captures when needed).
fn eval_point(ctx: &Ctx, p: &Profile, ch: usize, snr: f64, configs: &[Config]) -> Vec<Acc> {
    let (hops, sfo) = CHANNELS[ch];
    let bits_sf = p.n_cw() * p.k_bits();
    let total_sf = BITS_PER_POINT.div_ceil(bits_sf).max(2);
    let sf_s = p.symbols_to_s(p.l_sf() + BLOCK) + 0.6;
    let per_capture = ((MAX_CAPTURE_S / sf_s) as usize).max(2);
    let n_cap = total_sf.div_ceil(per_capture);
    let n_sf = total_sf.div_ceil(n_cap).max(2);
    let delay = ctx.delays[&(p.index, hops)];
    let codec = Codec::new(p);
    let caps: Vec<usize> = (0..n_cap).collect();
    let parts = parallel(&caps, n_cap, |&k| {
        ctx.sem.run(|| {
            let seed = splitmix(
                (p.index as u64) << 40
                    ^ (ch as u64) << 32
                    ^ ((snr * 8.0).round() as u64) << 8
                    ^ k as u64,
            );
            let st = build_stream(p, n_sf, seed);
            let rx = simulate(&ctx.args, p, &st, hops, sfo, snr, seed);
            eval_capture(p, &codec, &rx, delay, &st, configs)
        })
    });
    let mut out = vec![Acc::default(); configs.len()];
    for part in parts {
        for (o, a) in out.iter_mut().zip(&part) {
            o.add(a);
        }
    }
    eprintln!(
        "[ls_ffe] {} ch{} {:>5.2} dB: {} captures x {} SF",
        p.name, ch, snr, n_cap, n_sf
    );
    out
}

struct Ctx {
    args: Args,
    sem: Semaphore,
    delays: BTreeMap<(u8, u32), f64>,
}

fn key(snr: f64) -> i64 {
    (snr * 8.0).round() as i64
}

/// Results of one (profile, channel).
struct TaskOut {
    profile: usize,
    ch: usize,
    /// Coarse SNR -> all configs.
    coarse: BTreeMap<i64, Vec<Acc>>,
    /// Chosen config index (into `all_configs()`) per method.
    chosen: Vec<(Method, usize)>,
    /// SNR -> accs of the chosen configs (coarse points included).
    curve: BTreeMap<i64, Vec<Acc>>,
}

/// Lowest SNR from which every evaluated point passes, and the highest
/// failing point below it.
fn bracket(curve: &BTreeMap<i64, Vec<Acc>>, i: usize) -> (Option<i64>, Option<i64>) {
    let pts: Vec<(i64, bool)> = curve.iter().map(|(&k, v)| (k, v[i].passes())).collect();
    let mut hi = None;
    for &(k, ok) in pts.iter().rev() {
        if ok {
            hi = Some(k);
        } else {
            break;
        }
    }
    let lo = match hi {
        Some(h) => pts.iter().filter(|(k, _)| *k < h).map(|x| x.0).max(),
        None => pts.last().map(|x| x.0),
    };
    (hi, lo)
}

fn run_task(ctx: &Ctx, profile: usize, ch: usize) -> TaskOut {
    let p = &FM_FAMILY.profiles[profile];
    let configs = all_configs();
    let mut coarse = BTreeMap::new();
    for &snr in &COARSE_SNRS {
        coarse.insert(key(snr), eval_point(ctx, p, ch, snr, &configs));
    }
    // Best configuration per method: lowest mean output MSE over the table SNRs.
    let chosen: Vec<(Method, usize)> = methods()
        .into_iter()
        .map(|m| {
            let best = (0..configs.len())
                .filter(|&i| configs[i].method == m)
                .min_by(|&a, &b| {
                    let f = |i: usize| -> f64 {
                        TABLE_SNRS
                            .iter()
                            .map(|&s| coarse[&key(s)][i].mse_db())
                            .sum()
                    };
                    f(a).total_cmp(&f(b))
                })
                .unwrap();
            (m, best)
        })
        .collect();
    let sel: Vec<Config> = chosen.iter().map(|&(_, i)| configs[i]).collect();
    let mut curve: BTreeMap<i64, Vec<Acc>> = coarse
        .iter()
        .map(|(&k, v)| (k, chosen.iter().map(|&(_, i)| v[i]).collect()))
        .collect();
    let step = key(SNR_RES);
    for i in 0..sel.len() {
        loop {
            let (hi, lo) = bracket(&curve, i);
            let next = match (hi, lo) {
                (None, Some(l)) if l + key(5.0) <= key(SNR_MAX) => l + key(5.0),
                (None, _) => break,
                (Some(h), None) if h - key(5.0) >= key(SNR_MIN) => h - key(5.0),
                (Some(_), None) => break,
                (Some(h), Some(l)) => {
                    if h - l <= step {
                        break;
                    }
                    let mid = ((h + l) as f64 / 2.0 / step as f64).round() as i64 * step;
                    if mid <= l || mid >= h {
                        break;
                    }
                    mid
                }
            };
            let r = eval_point(ctx, p, ch, next as f64 / 8.0, &sel);
            curve.insert(next, r);
        }
    }
    TaskOut {
        profile,
        ch,
        coarse,
        chosen,
        curve,
    }
}

fn required_snr(t: &TaskOut, i: usize) -> Option<f64> {
    bracket(&t.curve, i).0.map(|k| k as f64 / 8.0)
}

fn ch_label(ch: usize) -> String {
    let (h, s) = CHANNELS[ch];
    format!("{h} hop{}, {s:+} ppm", if h > 1 { "s" } else { "" })
}

fn cfg_label(c: &Config) -> String {
    if c.method == Method::C {
        format!("L={} λ={:.0e} T={}", c.taps, c.ridge, c.thr)
    } else {
        format!("L={} λ={:.0e}", c.taps, c.ridge)
    }
}

fn fmt_ber(a: &Acc) -> String {
    if a.bit_err == 0 {
        format!("0/{:.0e}", a.bits as f64)
    } else {
        format!("{:.1e}", a.ber())
    }
}

fn main() {
    let args = parse_args();
    std::fs::create_dir_all(&args.work).unwrap();
    std::fs::create_dir_all(&args.out).unwrap();
    let profiles: Vec<usize> = STUDY_PROFILES
        .iter()
        .map(|n| {
            FM_FAMILY
                .profiles
                .iter()
                .position(|p| p.name == *n)
                .unwrap()
        })
        .collect();
    let jobs = args.jobs;

    // Channel delays per (profile, hops).
    let pairs: Vec<(usize, u32)> = profiles
        .iter()
        .flat_map(|&p| [1u32, 2].map(|h| (p, h)))
        .collect();
    let d = parallel(&pairs, jobs, |&(pi, h)| {
        measure_delay(&args, &FM_FAMILY.profiles[pi], h)
    });
    let delays: BTreeMap<(u8, u32), f64> = pairs
        .iter()
        .zip(d)
        .map(|(&(pi, h), v)| ((FM_FAMILY.profiles[pi].index, h), v))
        .collect();
    eprintln!("[ls_ffe] delays {delays:?}");
    let ctx = Ctx {
        sem: Semaphore::new(jobs),
        args,
        delays,
    };

    let tasks: Vec<(usize, usize)> = profiles
        .iter()
        .flat_map(|&p| (0..CHANNELS.len()).map(move |c| (p, c)))
        .collect();
    let t0 = std::time::Instant::now();
    let outs = parallel(&tasks, tasks.len(), |&(p, c)| run_task(&ctx, p, c));
    let elapsed = t0.elapsed().as_secs_f64();
    write_outputs(&ctx, &profiles, &outs, elapsed);
}

fn write_outputs(ctx: &Ctx, profiles: &[usize], outs: &[TaskOut], elapsed: f64) {
    let configs = all_configs();
    let ms = methods();
    let mi = |m: Method| ms.iter().position(|&x| x == m).unwrap();

    // CSV of every evaluated point.
    let mut csv = String::from(
        "profile,hops,sfo_ppm,snr_db,method,taps,ridge,thr,mse_db,bits,bit_err,cws,cw_fail,untrained\n",
    );
    for t in outs {
        let (h, s) = CHANNELS[t.ch];
        let name = FM_FAMILY.profiles[t.profile].name;
        for (&k, v) in &t.coarse {
            for (c, a) in configs.iter().zip(v) {
                writeln!(
                    csv,
                    "{name},{h},{s},{},{},{},{},{},{:.3},{},{},{},{},{}",
                    k as f64 / 8.0,
                    c.method.label(),
                    c.taps,
                    c.ridge,
                    c.thr,
                    a.mse_db(),
                    a.bits,
                    a.bit_err,
                    a.cws,
                    a.cw_fail,
                    a.untrained
                )
                .unwrap();
            }
        }
        for (&k, v) in t.curve.iter().filter(|(k, _)| !t.coarse.contains_key(k)) {
            for (&(_, ci), a) in t.chosen.iter().zip(v) {
                let c = &configs[ci];
                writeln!(
                    csv,
                    "{name},{h},{s},{},{},{},{},{},{:.3},{},{},{},{},{}",
                    k as f64 / 8.0,
                    c.method.label(),
                    c.taps,
                    c.ridge,
                    c.thr,
                    a.mse_db(),
                    a.bits,
                    a.bit_err,
                    a.cws,
                    a.cw_fail,
                    a.untrained
                )
                .unwrap();
            }
        }
    }
    std::fs::write(ctx.args.out.join("points.csv"), csv).unwrap();

    let mut r = String::new();
    let w = &mut r;
    writeln!(
        w,
        "# LS T/2 FFE on sparse known symbols vs a contiguous block\n"
    )
    .unwrap();
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let (y, mo, da) = civil_from_days(secs.div_euclid(86_400));
    writeln!(
        w,
        "Generated {y:04}-{mo:02}-{da:02} by `cargo run --release -p v5-phy --example ls_ffe_study` \
         ({:.0} min). Raw data: `points.csv` (every configuration at every coarse point, the \
         chosen configurations at the bisection points).\n",
        elapsed / 60.0
    )
    .unwrap();
    writeln!(w, "## Setup\n").unwrap();
    writeln!(
        w,
        "- Channel: `study/nbfm_channel_sim.py`, preset hb9mm, 1 and 2 hops, clock offset 0 and \
         -105 ppm. The capture is resampled with the true SFO (cubic Farrow) to isolate the \
         equaliser; SF positions = truth + channel delay measured once per (profile, hops) with \
         `rx::acquire` at 30 dB (delays in samples: {}).\n\
         - RX: downmix, RRC matched filter, T/2 samples (Farrow), FFE `v5_dsp::ffe::train_ls` \
         (Cholesky, ridge λ relative to the mean Gram diagonal), complex gain and noise variance \
         from the training rows (LS degrees of freedom), max-log LLRs, LNMS LDPC ({LDPC_ITERS} \
         iterations). No phase tracking (FM family, CFO 0).\n\
         - Training sets: **A** CTRL sync + pilots of the SF; **B** same over the SF and its \
         neighbour SF; **C** A then one decision-aided pass (data symbols whose posterior LLRs \
         after the first LDPC pass all exceed T); **D** test-only reference, a contiguous \
         {BLOCK}-symbol QPSK block at R_out just before the SF; **E_M** A plus the last M symbols \
         of that block (M contiguous known symbols adjacent to the CTRL sync, i.e. a CTRL \
         extension of M symbols).\n\
         - Sweep: L (T/2 taps) in {TAPS:?}, λ in {RIDGES:?}, T in {DA_THRESHOLDS:?}. Per \
         (profile, channel, method) the configuration with the lowest mean output MSE over \
         10..30 dB is kept for the BER curves.\n\
         - Output MSE: mean |y - s|^2 over every DATA symbol (Es = 1), after the gain \
         correction. BER: post-LDPC info-bit errors over the DATA codewords, >= {BITS_PER_POINT} \
         bits per point. Required SNR: lowest SNR from which every evaluated point has BER < \
         1e-5, found by bisection to {SNR_RES} dB (so it is an upper bound with {SNR_RES} dB \
         resolution; zero errors over 2e5 bits is read as BER < 1e-5).\n",
        ctx.delays
            .iter()
            .map(|((pi, h), d)| format!(
                "{} {h} hop(s) {d:.1}",
                FM_FAMILY.profiles[*pi as usize].name
            ))
            .collect::<Vec<_>>()
            .join(", ")
    )
    .unwrap();

    let find = |pi: usize, ch: usize| outs.iter().find(|t| t.profile == pi && t.ch == ch).unwrap();

    // Chosen configurations.
    writeln!(w, "## Chosen configurations\n").unwrap();
    write!(w, "| profile | channel |").unwrap();
    for m in &ms {
        write!(w, " {} |", m.label()).unwrap();
    }
    writeln!(w).unwrap();
    writeln!(w, "|---|---|{}", "---|".repeat(ms.len())).unwrap();
    for &pi in profiles {
        for ch in 0..CHANNELS.len() {
            let t = find(pi, ch);
            write!(w, "| {} | {} |", FM_FAMILY.profiles[pi].name, ch_label(ch)).unwrap();
            for &(_, ci) in &t.chosen {
                write!(w, " {} |", cfg_label(&configs[ci])).unwrap();
            }
            writeln!(w).unwrap();
        }
    }
    writeln!(w).unwrap();

    // MSE tables.
    writeln!(w, "## Output MSE (dB), chosen configurations\n").unwrap();
    writeln!(
        w,
        "Δ columns: method minus D (negative = better than the contiguous block).\n"
    )
    .unwrap();
    write!(w, "| profile | channel | SNR |").unwrap();
    for m in &ms {
        write!(w, " {} |", m.label()).unwrap();
    }
    writeln!(w, " ΔA | ΔC | ΔE32 | ΔE64 |").unwrap();
    writeln!(w, "|---|---|---:|{}", "---:|".repeat(ms.len() + 4)).unwrap();
    for &pi in profiles {
        for ch in 0..CHANNELS.len() {
            let t = find(pi, ch);
            for &snr in &TABLE_SNRS {
                let v = &t.curve[&key(snr)];
                write!(
                    w,
                    "| {} | {} | {snr} |",
                    FM_FAMILY.profiles[pi].name,
                    ch_label(ch)
                )
                .unwrap();
                for a in v {
                    write!(w, " {:.2} |", a.mse_db()).unwrap();
                }
                let dd = v[mi(Method::D)].mse_db();
                for m in [Method::A, Method::C, Method::E(32), Method::E(64)] {
                    write!(w, " {:+.2} |", v[mi(m)].mse_db() - dd).unwrap();
                }
                writeln!(w).unwrap();
            }
        }
    }
    writeln!(w).unwrap();

    // Sweep tables at 20 dB.
    writeln!(
        w,
        "## L / λ sweep: output MSE (dB) at 20 dB\n\nRows L (T/2 taps), columns λ. C at its best T.\n"
    )
    .unwrap();
    for &pi in profiles {
        for ch in [0, CHANNELS.len() - 1] {
            let t = find(pi, ch);
            let v = &t.coarse[&key(20.0)];
            for m in [Method::A, Method::C, Method::D] {
                writeln!(
                    w,
                    "**{} — {} — {}**\n",
                    FM_FAMILY.profiles[pi].name,
                    ch_label(ch),
                    m.label()
                )
                .unwrap();
                write!(w, "| L |").unwrap();
                for r in RIDGES {
                    write!(w, " λ={r:.0e} |").unwrap();
                }
                writeln!(w).unwrap();
                writeln!(w, "|---:|{}", "---:|".repeat(RIDGES.len())).unwrap();
                for taps in TAPS {
                    write!(w, "| {taps} |").unwrap();
                    for ridge in RIDGES {
                        let best = (0..configs.len())
                            .filter(|&i| {
                                let c = &configs[i];
                                c.method == m && c.taps == taps && c.ridge == ridge
                            })
                            .map(|i| v[i].mse_db())
                            .fold(f64::INFINITY, f64::min);
                        write!(w, " {best:.2} |").unwrap();
                    }
                    writeln!(w).unwrap();
                }
                writeln!(w).unwrap();
            }
        }
    }

    // BER at the coarse points.
    writeln!(
        w,
        "## Post-LDPC BER at the coarse points (chosen configurations)\n"
    )
    .unwrap();
    writeln!(w, "`0/2e5` = no error over that many bits.\n").unwrap();
    write!(w, "| profile | channel | SNR |").unwrap();
    for m in &ms {
        write!(w, " {} |", m.label()).unwrap();
    }
    writeln!(w).unwrap();
    writeln!(w, "|---|---|---:|{}", "---:|".repeat(ms.len())).unwrap();
    for &pi in profiles {
        for ch in 0..CHANNELS.len() {
            let t = find(pi, ch);
            for &snr in &COARSE_SNRS {
                let v = &t.curve[&key(snr)];
                write!(
                    w,
                    "| {} | {} | {snr} |",
                    FM_FAMILY.profiles[pi].name,
                    ch_label(ch)
                )
                .unwrap();
                for a in v {
                    write!(w, " {} |", fmt_ber(a)).unwrap();
                }
                writeln!(w).unwrap();
            }
        }
    }
    writeln!(w).unwrap();

    // Required SNR.
    writeln!(w, "## Required SNR for BER < 1e-5 (dB)\n").unwrap();
    writeln!(w, "`>40` = not reached at the highest SNR tried.\n").unwrap();
    write!(w, "| profile | channel |").unwrap();
    for m in &ms {
        write!(w, " {} |", m.label()).unwrap();
    }
    writeln!(w, " ΔA | ΔC | ΔE32 | ΔE64 |").unwrap();
    writeln!(w, "|---|---|{}", "---:|".repeat(ms.len() + 4)).unwrap();
    let req = |t: &TaskOut, m: Method| required_snr(t, mi(m));
    let fmt_req = |x: Option<f64>| match x {
        None => format!(">{SNR_MAX}"),
        Some(v) if v <= SNR_MIN => format!("<={SNR_MIN}"),
        Some(v) => format!("{v:.2}"),
    };
    // A required SNR at the lowest SNR tried is a floor, not a measurement.
    let floored = outs
        .iter()
        .any(|t| (0..ms.len()).any(|i| required_snr(t, i) == Some(SNR_MIN)));
    let delta = |x: Option<f64>, d: Option<f64>| match (x, d) {
        (Some(a), Some(b)) => format!("{:+.2}", a - b),
        (None, None) => "n/a".into(),
        _ => "∞".into(),
    };
    for &pi in profiles {
        for ch in 0..CHANNELS.len() {
            let t = find(pi, ch);
            write!(w, "| {} | {} |", FM_FAMILY.profiles[pi].name, ch_label(ch)).unwrap();
            for &m in &ms {
                write!(w, " {} |", fmt_req(req(t, m))).unwrap();
            }
            let d = req(t, Method::D);
            for m in [Method::A, Method::C, Method::E(32), Method::E(64)] {
                write!(w, " {} |", delta(req(t, m), d)).unwrap();
            }
            writeln!(w).unwrap();
        }
    }
    writeln!(w).unwrap();

    // Decision rule.
    // A method X meets the criterion on a profile when, on every channel,
    // its output MSE is <= D + 0.5 dB at every table SNR and its required
    // SNR is <= D + 0.3 dB (a target not reached by D either counts as met).
    let meets = |pi: usize, m: Method| -> (bool, f64, f64) {
        let (mut worst_mse, mut worst_req) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        let mut ok = true;
        for ch in 0..CHANNELS.len() {
            let t = find(pi, ch);
            for &snr in &TABLE_SNRS {
                let v = &t.curve[&key(snr)];
                let dm = v[mi(m)].mse_db() - v[mi(Method::D)].mse_db();
                worst_mse = worst_mse.max(dm);
            }
            match (req(t, m), req(t, Method::D)) {
                (Some(a), Some(b)) => worst_req = worst_req.max(a - b),
                (None, Some(_)) => {
                    worst_req = f64::INFINITY;
                }
                (_, None) => {}
            }
        }
        ok &= worst_mse <= 0.5 && worst_req <= 0.3;
        (ok, worst_mse, worst_req)
    };
    writeln!(w, "## Decision\n").unwrap();
    writeln!(
        w,
        "Rule: GO if A or C is within 0.5 dB of D in output MSE (every channel, every SNR \
         10..30 dB) and within 0.3 dB of D in required SNR for BER < 1e-5 (every channel), for \
         every tested profile. Otherwise NO-GO, with the smallest contiguous training block M \
         added to CTRL (E_M) that meets the same criterion, and its throughput cost.\n"
    )
    .unwrap();
    write!(w, "| profile |").unwrap();
    let cand: Vec<Method> = ms
        .iter()
        .copied()
        .filter(|m| *m != Method::D && *m != Method::B)
        .collect();
    for m in &cand {
        write!(w, " {} worst ΔMSE / ΔSNR |", m.label()).unwrap();
    }
    writeln!(w, " met by |").unwrap();
    writeln!(w, "|---|{}---|", "---:|".repeat(cand.len())).unwrap();
    let mut all_go = true;
    let mut need_ext: Vec<(usize, Option<usize>)> = Vec::new();
    for &pi in profiles {
        write!(w, "| {} |", FM_FAMILY.profiles[pi].name).unwrap();
        let mut met = Vec::new();
        for &m in &cand {
            let (ok, a, b) = meets(pi, m);
            let fb = if b == f64::NEG_INFINITY {
                "n/a".to_string()
            } else {
                format!("{b:+.2}")
            };
            write!(w, " {a:+.2} / {fb} |").unwrap();
            if ok {
                met.push(m.label());
            }
        }
        writeln!(
            w,
            " {} |",
            if met.is_empty() {
                "none".into()
            } else {
                met.join(", ")
            }
        )
        .unwrap();
        let go = meets(pi, Method::A).0 || meets(pi, Method::C).0;
        all_go &= go;
        if !go {
            need_ext.push((pi, EXT.iter().copied().find(|&m| meets(pi, Method::E(m)).0)));
        }
    }
    writeln!(w).unwrap();
    if floored {
        writeln!(
            w,
            "**Warning:** some required SNRs sit at the lowest SNR tried ({SNR_MIN} dB); \
             those comparisons are not resolved.\n"
        )
        .unwrap();
    }
    if all_go {
        writeln!(
            w,
            "**Verdict: GO.** Sparse-pilot LS training (A or C) meets the criterion on every \
             tested profile; no contiguous training block is needed.\n"
        )
        .unwrap();
    } else {
        writeln!(w, "**Verdict: NO-GO.**\n").unwrap();
        let worst = need_ext
            .iter()
            .map(|x| x.1)
            .max_by_key(|x| x.unwrap_or(usize::MAX));
        for (pi, m) in &need_ext {
            match m {
                Some(m) => {
                    writeln!(w, "- {}: met with E{m}.", FM_FAMILY.profiles[*pi].name).unwrap()
                }
                None => writeln!(
                    w,
                    "- {}: not met even with E{} (largest tested).",
                    FM_FAMILY.profiles[*pi].name,
                    EXT[EXT.len() - 1]
                )
                .unwrap(),
            }
        }
        if let Some(Some(m)) = worst {
            writeln!(
                w,
                "\nSmallest block meeting the criterion on every failing profile: **M = {m} \
                 contiguous known symbols added to CTRL**. Throughput cost (SF without META, \
                 M / (L_SF + M)):\n"
            )
            .unwrap();
            writeln!(w, "| profile | L_SF | cost % | net bit/s before | after |").unwrap();
            writeln!(w, "|---|---:|---:|---:|---:|").unwrap();
            for pr in FM_FAMILY.profiles {
                let l = pr.l_sf() as f64;
                let cost = m as f64 / (l + m as f64);
                writeln!(
                    w,
                    "| {} | {} | {:.2} | {:.1} | {:.1} |",
                    pr.name,
                    pr.l_sf(),
                    100.0 * cost,
                    pr.net_bit_rate(),
                    pr.net_bit_rate() * (1.0 - cost)
                )
                .unwrap();
            }
            writeln!(w).unwrap();
        }
        writeln!(w, "The spec is unchanged; the decision is the user's.\n").unwrap();
    }
    writeln!(
        w,
        "## Notes on resolution\n\n\
         - BER < 1e-5 over >= 2e5 bits is in practice \"no failed codeword\" (a failed LDPC \
         block costs tens to hundreds of bit errors), i.e. a codeword error rate below about \
         1 %. Near the waterfall one codeword more or less moves the required SNR by one \
         {SNR_RES} dB bisection step, so differences of +-{SNR_RES}..{} dB between methods are \
         at the Monte Carlo noise level; all methods are evaluated on the same captures \
         (paired comparison), which removes the channel-realisation part of that noise.\n\
         - The MSE columns are the precise comparison (every DATA symbol of every SF; \
         differences of a few hundredths of a dB are resolved).\n\
         - Timing is genie-aided (truth + measured channel delay) and the SFO is removed with \
         its true value: the study isolates the equaliser. The residual acquisition timing \
         error (<= 0.05 symbol) is a constant fractional delay the T/2 FFE absorbs in every \
         method alike.\n",
        2.0 * SNR_RES
    )
    .unwrap();
    std::fs::write(ctx.args.out.join("report.md"), r).unwrap();
    eprintln!(
        "[ls_ffe] wrote {}",
        ctx.args.out.join("report.md").display()
    );
}

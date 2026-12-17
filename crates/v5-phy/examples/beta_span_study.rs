//! RRC roll-off and span study for the 2000 Bd profiles of the coming QO-100
//! family (linear transponder, flat channel): is the workspace RRC span
//! (`RRC_SPAN_SYM` = 12 symbols) enough at beta = 0.15?
//!
//! ```text
//! cargo run --profile release-fast -p v5-phy --example beta_span_study -- \
//!     [--cws 1000] [--jobs 16] [--cpu-reps 20] [--out results/beta_span]
//! ```
//!
//! sps = 24 (2000 Bd), centre 1450 Hz, LDPC 3/4, constellations 8PSK,
//! 16APSK (2.85) and 32APSK (2.84, 5.27): the FM profiles HIGH8, HIGH and
//! HIGH+ with only beta and the centre changed. For beta in {0.20, 0.15} and
//! span in {12, 16, 20} symbols (the same span at TX and RX):
//! 1. EVM floor: clean burst (no noise, CFO or SFO), RX = the window
//!    decoder's front end (downmix, RRC matched filter, T/2 sampling on the
//!    true grid) and its LS T/2 FFE trained on CTRL sync + pilots, then one
//!    complex gain. EVM and per-ring MER on the DATA symbols against the
//!    transmitted ones, after the FFE and, for reference, straight out of
//!    the matched filter.
//! 2. CER: the same burst plus white Gaussian noise at Es/N0 = 12, 15, 18,
//!    21 dB, decoded as the window decoder does (per-ring gain and variance
//!    from hard decisions over the SF, max-log LLRs, LDPC). A codeword is in
//!    error unless the LDPC converges to the transmitted bits. Payloads and
//!    noise are the same for every span (paired comparison: the noise is
//!    indexed on the symbol grid). A finer sweep near the waterfall
//!    (beta 0.15, spans 12 and 20, 0.5 dB steps) locates the operating
//!    point (lowest Es/N0 with CER <= 1 %) and compares the spans where
//!    they could differ.
//! 3. CPU: front end (downmix + matched filter + T/2 sampling) and FFE
//!    (train + apply) per second of signal, single thread, per span.
//!
//! Es/N0 is set at the matched filter output: the unnormalised passband
//! `Re(sum a_k h(t - kT) e^{j w t})` (data Es = 1, energy-normalised taps)
//! gets real noise of variance 1 / (4 Es/N0) per sample.
//!
//! The per-ring model mirrors the window decoder's private `RingModel`
//! (a study copy, not a production path).

#[path = "../tests/common/mod.rs"]
mod common;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use common::parallel;
use v5_dsp::constellation::Constellation;
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::interp_complex;
use v5_dsp::ffe::train_ls;
use v5_dsp::interleaver::{apply_permutation_f32, deinterleave_table, padded_cw_bits};
use v5_dsp::ldpc::decoder::LdpcDecoder;
use v5_dsp::modulator::shape_passband;
use v5_dsp::rrc::rrc_taps;
use v5_dsp::scrambler::scramble;
use v5_dsp::soft_demod::llr_maxlog_per_ring;
use v5_dsp::types::Complex64;
use v5_phy::burst::{build_burst, Burst, BurstContent, SfLayout};
use v5_phy::codeword::META_BYTES;
use v5_phy::pn::{ctrl_sync, pilot_sequence, Xorshift64Star};
use v5_phy::profile::{constellation_of, Profile, LDPC_N, RRC_SPAN_SYM};
use v5_phy::rx::symbols::{ffe_taps, FFE_RIDGE_REL, LDPC_MAX_ITER, RING_MIN_SYMBOLS};
use v5_phy::superframe::SymbolKind;
use v5_phy::FM_FAMILY;

const CENTRE_HZ: f64 = 1450.0;
const BETAS: [f64; 2] = [0.20, 0.15];
const SPANS: [usize; 3] = [12, 16, 20];
const SPAN_REF: usize = 20;
const ESN0_DB: [f64; 4] = [12.0, 15.0, 18.0, 21.0];
/// (FM base profile, label, waterfall sweep range in dB).
const CONSTS: [(&str, &str, f64, f64); 3] = [
    ("HIGH8", "8PSK", 6.0, 12.0),
    ("HIGH", "16APSK", 8.0, 14.0),
    ("HIGH+", "32APSK", 10.0, 16.0),
];
const SWEEP_STEP_DB: f64 = 0.5;
/// CER defining the operating point.
const OP_CER: f64 = 0.01;
/// Required margin of the EVM floor below the operating point (dB).
const FLOOR_MARGIN_DB: f64 = 10.0;

struct Args {
    cws: usize,
    jobs: usize,
    cpu_reps: usize,
    out: PathBuf,
}

fn parse_args() -> Args {
    let mut a = Args {
        cws: 1000,
        jobs: std::thread::available_parallelism().map_or(4, |n| n.get()),
        cpu_reps: 20,
        out: PathBuf::from("results/beta_span"),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or_else(|| panic!("{k}: missing value"));
        match k.as_str() {
            "--cws" => a.cws = v.parse().expect("--cws"),
            "--jobs" => a.jobs = v.parse().expect("--jobs"),
            "--cpu-reps" => a.cpu_reps = v.parse().expect("--cpu-reps"),
            "--out" => a.out = PathBuf::from(v),
            _ => panic!("unknown argument {k}"),
        }
    }
    assert!(a.cws >= 200, "--cws must be >= 200");
    a
}

/// The FM profile `base` with roll-off `beta` and the study centre.
fn study_profile(base: &str, beta: f64) -> Profile {
    let p = FM_FAMILY.profile_by_name(base).expect("base profile");
    assert_eq!(p.sps, 24);
    Profile {
        beta,
        centre_hz: CENTRE_HZ,
        ..*p
    }
}

/// A clean burst: symbols, payloads and the unnormalised passband.
struct Tx {
    burst: Burst,
    packets: Vec<Vec<u8>>,
    pass: Vec<f32>,
    /// Sample of the centre of burst symbol 0.
    sym0: usize,
}

fn content(p: &Profile, n_cw: usize, seed: u64) -> (Vec<Vec<u8>>, Vec<u8>) {
    let n = n_cw.div_ceil(p.n_cw()) * p.n_cw();
    let mut g = Xorshift64Star::from_state(seed | 1);
    let packets = (0..n)
        .map(|_| (0..p.k_bytes()).map(|_| g.next_u64() as u8).collect())
        .collect();
    let meta = (0..META_BYTES).map(|_| g.next_u64() as u8).collect();
    (packets, meta)
}

fn transmit(p: &Profile, span: usize, n_cw: usize, seed: u64) -> Tx {
    let (packets, meta) = content(p, n_cw, seed);
    let burst = build_burst(
        p,
        &BurstContent {
            session_id: 0x0515,
            base_esi: 0,
            meta_payload: &meta,
            packets: &packets,
        },
    );
    let taps = rrc_taps(p.beta, span, p.sps);
    let pass = shape_passband(&burst.symbols, p.sps, &taps, p.centre_hz);
    Tx {
        burst,
        packets,
        pass,
        sym0: span * p.sps / 2,
    }
}

/// Unit-variance Gaussian samples (Box-Muller on xorshift64*).
fn gaussian(n: usize, seed: u64) -> Vec<f64> {
    let mut g = Xorshift64Star::from_state(seed | 1);
    let mut u = || ((g.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64;
    let mut out = Vec::with_capacity(n + 1);
    while out.len() < n {
        let (r, th) = ((-2.0 * u().ln()).sqrt(), 2.0 * std::f64::consts::PI * u());
        out.push(r * th.cos());
        out.push(r * th.sin());
    }
    out.truncate(n);
    out
}

/// `tx.pass` plus noise at `esn0_db`, the noise indexed on the symbol grid
/// so that every span sees the same noise around the same symbol.
fn noisy(p: &Profile, tx: &Tx, esn0_db: f64, seed: u64) -> Vec<f32> {
    let shift = SPAN_REF * p.sps / 2 - tx.sym0;
    let w = gaussian(tx.pass.len() + shift, seed);
    let sigma = 0.5 / 10f64.powf(esn0_db / 10.0).sqrt();
    tx.pass
        .iter()
        .enumerate()
        .map(|(i, &x)| x + (sigma * w[i + shift]) as f32)
        .collect()
}

/// RX output of one SF: per SF symbol, after FFE + gain and after the
/// matched filter + gain only; residual variance on the known symbols.
struct SfOut {
    ffe: Vec<Complex64>,
    mf: Vec<Complex64>,
    sigma2_known: f64,
}

/// LS complex gain of `y` on `d`.
fn ls_gain(y: &[Complex64], d: &[Complex64]) -> Complex64 {
    let (mut num, mut den) = (Complex64::new(0.0, 0.0), 0.0);
    for (a, b) in y.iter().zip(d) {
        num += a * b.conj();
        den += b.norm_sqr();
    }
    num / den
}

/// Front end of the window decoder (`WindowDecoder::resample`) on the true
/// grid, with `taps` as matched filter.
fn front_end(
    p: &Profile,
    taps: &[f64],
    span: usize,
    x: &[f32],
    start: f64,
    len: usize,
) -> (Vec<Complex64>, usize) {
    let t = p.sps as f64;
    let m = ffe_taps(p) / 4 + 2;
    let reach = (m + span / 2 + 2) as f64 * t;
    let a = (start - reach).floor().max(0.0) as usize;
    let b = ((start + len as f64 * t + reach).ceil() as usize).min(x.len());
    let mf = matched_filter(&downmix(&x[a..b], p.centre_hz), taps);
    let pos0 = start - m as f64 * t - a as f64;
    let z = (0..2 * (len + 2 * m))
        .map(|i| interp_complex(&mf, pos0 + i as f64 * t / 2.0))
        .collect();
    (z, 2 * m)
}

fn known_of(sf: &SfLayout, sync: &[Complex64], pilots: &[Complex64]) -> Vec<(isize, Complex64)> {
    sf.map
        .kinds
        .iter()
        .enumerate()
        .filter_map(|(n, k)| match *k {
            SymbolKind::CtrlSync(i) => Some((n as isize, sync[i as usize])),
            SymbolKind::Pilot(k) => Some((n as isize, pilots[k as usize])),
            _ => None,
        })
        .collect()
}

fn receive_sf(
    p: &Profile,
    taps: &[f64],
    span: usize,
    x: &[f32],
    sym0: usize,
    sf: &SfLayout,
) -> SfOut {
    let len = sf.map.len();
    let start = (sym0 + sf.start * p.sps) as f64;
    let (z, origin) = front_end(p, taps, span, x, start, len);
    let sync = ctrl_sync(p);
    let pilots = pilot_sequence(p, sf.map.n_pilots());
    let known = known_of(sf, &sync, &pilots);
    let kd: Vec<Complex64> = known.iter().map(|k| k.1).collect();
    let all: Vec<isize> = (0..len as isize).collect();

    let ffe = train_ls(&z, origin, &known, ffe_taps(p), FFE_RIDGE_REL).expect("FFE");
    let y = ffe.apply(&z, origin, &all);
    let yk: Vec<Complex64> = known.iter().map(|k| y[k.0 as usize]).collect();
    let g = ls_gain(&yk, &kd);
    let y: Vec<Complex64> = y.iter().map(|v| v / g).collect();
    let rss: f64 = known
        .iter()
        .map(|k| (y[k.0 as usize] - k.1).norm_sqr())
        .sum();
    let dof = ffe.n_train.saturating_sub(ffe.taps.len()).max(1) as f64;

    let ymf: Vec<Complex64> = (0..len).map(|n| z[origin + 2 * n]).collect();
    let ykm: Vec<Complex64> = known.iter().map(|k| ymf[k.0 as usize]).collect();
    let gm = ls_gain(&ykm, &kd);
    SfOut {
        ffe: y,
        mf: ymf.iter().map(|v| v / gm).collect(),
        sigma2_known: (rss / dof).max(1e-9),
    }
}

/// Per-ring gain and variance from hard decisions (as the window decoder's
/// `RingModel::estimate`).
fn ring_model(c: &Constellation, y: &[Complex64], sigma2_known: f64) -> (Constellation, Vec<f64>) {
    let (radii, ring_of_point) = c.rings();
    let nr = radii.len();
    let idx = c.slice_nearest(y);
    let (mut num, mut den, mut cnt) = (vec![0.0; nr], vec![0.0; nr], vec![0usize; nr]);
    for (yi, &k) in y.iter().zip(&idx) {
        let s = c.points[k];
        let r = ring_of_point[k];
        num[r] += (yi * s.conj()).re;
        den[r] += s.norm_sqr();
        cnt[r] += 1;
    }
    let ok = |r: usize| cnt[r] >= RING_MIN_SYMBOLS;
    let gain: Vec<f64> = (0..nr)
        .map(|r| {
            if ok(r) && num[r] > 0.0 {
                num[r] / den[r]
            } else {
                1.0
            }
        })
        .collect();
    let mut se = vec![0.0; nr];
    for (yi, &k) in y.iter().zip(&idx) {
        let r = ring_of_point[k];
        se[r] += (yi - c.points[k] * gain[r]).norm_sqr();
    }
    let sigma2 = (0..nr)
        .map(|r| {
            if ok(r) {
                (se[r] / cnt[r] as f64).max(1e-6)
            } else {
                sigma2_known.max(1e-6)
            }
        })
        .collect();
    let mut scaled = c.clone();
    for (pt, &r) in scaled.points.iter_mut().zip(&ring_of_point) {
        *pt *= gain[r];
    }
    (scaled, sigma2)
}

/// Error energy and reference energy per ring, after FFE and after MF.
#[derive(Clone, Default)]
struct RingAcc {
    n: Vec<usize>,
    sig: Vec<f64>,
    err_ffe: Vec<f64>,
    err_mf: Vec<f64>,
}

fn db(x: f64) -> f64 {
    10.0 * x.log10()
}

/// Split of the matched-filter error of the clean burst (diagnostic): the
/// downmixed real passband is `bb/2 + conj(bb) e^{-2jwt}/2`; returns the
/// power, relative to the data symbol power, of (ISI of the truncated
/// TX x RX pulse pair at the symbol instants, the image term after the
/// matched filter), in dB.
fn mf_error_split(p: &Profile, tx: &Tx, taps: &[f64]) -> (f64, f64) {
    let n_out = tx.pass.len();
    let mut bb = vec![Complex64::new(0.0, 0.0); n_out];
    for (k, &a) in tx.burst.symbols.iter().enumerate() {
        for (t, &h) in taps.iter().enumerate() {
            bb[k * p.sps + t] += a * h;
        }
    }
    let w = -2.0 * 2.0 * std::f64::consts::PI * p.centre_hz / 48_000.0;
    let image: Vec<Complex64> = bb
        .iter()
        .enumerate()
        .map(|(n, v)| v.conj() * Complex64::from_polar(1.0, w * n as f64))
        .collect();
    let (mf_d, mf_i) = (matched_filter(&bb, taps), matched_filter(&image, taps));
    let p0: f64 = taps.iter().map(|h| h * h).sum();
    let (mut sig, mut isi, mut img) = (0.0, 0.0, 0.0);
    for sf in &tx.burst.superframes {
        for n in sf.map.positions(|k| matches!(k, SymbolKind::Data { .. })) {
            let k = sf.start + n;
            let a = tx.burst.symbols[k];
            let c = tx.sym0 + k * p.sps;
            sig += a.norm_sqr();
            isi += (mf_d[c] / p0 - a).norm_sqr();
            img += (mf_i[c] / p0).norm_sqr();
        }
    }
    (db(isi / sig), db(img / sig))
}

/// Peak-to-average power ratio (dB) of the passband over the superframes
/// (lead-in and EOT excluded). The TX is peak-normalised: a higher PAPR is
/// that much less average power at the same TX level.
fn papr_db(p: &Profile, tx: &Tx) -> f64 {
    let a = tx.sym0 + tx.burst.superframes[0].start * p.sps;
    let b = tx.sym0 + tx.burst.eot_starts[0] * p.sps;
    let x = &tx.pass[a..b];
    let peak = x.iter().fold(0.0f64, |m, &v| m.max((v as f64).abs()));
    let ms = x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / x.len() as f64;
    db(peak * peak / ms)
}

/// EVM floor of the clean burst, the ISI / image split and the PAPR.
fn evm_floor(p: &Profile, span: usize, n_cw: usize) -> (Vec<f64>, RingAcc, (f64, f64, f64)) {
    let tx = transmit(p, span, n_cw, 0xE7A1);
    let taps = rrc_taps(p.beta, span, p.sps);
    let (isi, img) = mf_error_split(p, &tx, &taps);
    let split = (isi, img, papr_db(p, &tx));
    let c = constellation_of(p.constellation);
    let (radii, ring_of_point) = c.rings();
    let nr = radii.len();
    let mut acc = RingAcc {
        n: vec![0; nr],
        sig: vec![0.0; nr],
        err_ffe: vec![0.0; nr],
        err_mf: vec![0.0; nr],
    };
    for sf in &tx.burst.superframes {
        let out = receive_sf(p, &taps, span, &tx.pass, tx.sym0, sf);
        let data = sf.map.positions(|k| matches!(k, SymbolKind::Data { .. }));
        let s: Vec<Complex64> = data
            .iter()
            .map(|&n| tx.burst.symbols[sf.start + n])
            .collect();
        for ((&n, &sv), &k) in data.iter().zip(&s).zip(&c.slice_nearest(&s)) {
            let r = ring_of_point[k];
            acc.n[r] += 1;
            acc.sig[r] += sv.norm_sqr();
            acc.err_ffe[r] += (out.ffe[n] - sv).norm_sqr();
            acc.err_mf[r] += (out.mf[n] - sv).norm_sqr();
        }
    }
    (radii, acc, split)
}

/// Outcome of a CER point: per-codeword failure flags (burst order) and
/// the measured data MER (dB).
struct CerOut {
    fails: Vec<bool>,
    mer_db: f64,
}

fn cer_point(p: &Profile, span: usize, esn0_db: f64, n_cw: usize, seed: u64) -> CerOut {
    let tx = transmit(p, span, n_cw, seed);
    let x = noisy(
        p,
        &tx,
        esn0_db,
        seed ^ ((esn0_db * 16.0) as u64) << 40 ^ 0x9015E,
    );
    let taps = rrc_taps(p.beta, span, p.sps);
    let c = constellation_of(p.constellation);
    let deint = deinterleave_table(padded_cw_bits(LDPC_N, p.constellation), p.constellation);
    let ldpc = LdpcDecoder::new(p.ldpc_rate, LDPC_MAX_ITER);
    let (mut fails, mut sig, mut err) = (Vec::new(), 0.0, 0.0);
    let mut pkt = 0;
    for sf in &tx.burst.superframes {
        let out = receive_sf(p, &taps, span, &x, tx.sym0, sf);
        let data = sf.map.positions(|k| matches!(k, SymbolKind::Data { .. }));
        let data_y: Vec<Complex64> = data.iter().map(|&n| out.ffe[n]).collect();
        for &n in &data {
            let s = tx.burst.symbols[sf.start + n];
            sig += s.norm_sqr();
            err += (out.ffe[n] - s).norm_sqr();
        }
        let (model, sigma2) = ring_model(&c, &data_y, out.sigma2_known);
        for cw in 0..p.n_cw() as u16 {
            let y: Vec<Complex64> = sf
                .map
                .data_positions(cw)
                .iter()
                .map(|&n| out.ffe[n])
                .collect();
            let llr = llr_maxlog_per_ring(&y, &model, &sigma2);
            let llr = apply_permutation_f32(&llr, &deint);
            let dec = ldpc.decode_full(&llr[..LDPC_N]);
            let want: Vec<u8> = scramble(&tx.packets[pkt])
                .iter()
                .flat_map(|&b| (0..8).rev().map(move |i| (b >> i) & 1))
                .collect();
            fails.push(!(dec.converged && dec.info_bits == want));
            pkt += 1;
        }
    }
    CerOut {
        fails,
        mer_db: db(sig / err),
    }
}

/// Wilson 95 % interval of `k` successes in `n`.
fn wilson(k: usize, n: usize) -> (f64, f64) {
    let (z, n, ph) = (1.96, n as f64, k as f64 / n as f64);
    let d = 1.0 + z * z / n;
    let c = (ph + z * z / (2.0 * n)) / d;
    let h = z * (ph * (1.0 - ph) / n + z * z / (4.0 * n * n)).sqrt() / d;
    ((c - h).max(0.0), (c + h).min(1.0))
}

/// Two-sided exact McNemar p-value from the discordant counts.
fn mcnemar(b: usize, c: usize) -> f64 {
    let n = b + c;
    if n == 0 {
        return 1.0;
    }
    let k = b.min(c);
    let mut lc = 0.0f64; // ln C(n, i)
    let mut tail = 0.0;
    for i in 0..=k {
        if i > 0 {
            lc += ((n - i + 1) as f64).ln() - (i as f64).ln();
        }
        tail += (lc - n as f64 * std::f64::consts::LN_2).exp();
    }
    (2.0 * tail).min(1.0)
}

/// Median seconds of `reps` runs of `f`.
fn median_time(reps: usize, mut f: impl FnMut()) -> f64 {
    f();
    let mut v: Vec<f64> = (0..reps)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64()
        })
        .collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// CPU cost per second of signal of the front end and of the FFE, for the
/// most expensive constellation (32APSK, one SF without META).
fn cpu_cost(span: usize, reps: usize) -> (f64, f64, usize) {
    let p = study_profile("HIGH+", 0.15);
    let tx = transmit(&p, span, 2 * p.n_cw(), 0xC0DE);
    let sf = &tx.burst.superframes[1];
    let taps = rrc_taps(p.beta, span, p.sps);
    let len = sf.map.len();
    let start = (tx.sym0 + sf.start * p.sps) as f64;
    let sf_s = len as f64 / p.symbol_rate();
    let t_fe = median_time(reps, || {
        std::hint::black_box(front_end(&p, &taps, span, &tx.pass, start, len));
    });
    let (z, origin) = front_end(&p, &taps, span, &tx.pass, start, len);
    let known = known_of(sf, &ctrl_sync(&p), &pilot_sequence(&p, sf.map.n_pilots()));
    let all: Vec<isize> = (0..len as isize).collect();
    let t_ffe = median_time(reps, || {
        let f = train_ls(&z, origin, &known, ffe_taps(&p), FFE_RIDGE_REL).unwrap();
        std::hint::black_box(f.apply(&z, origin, &all));
    });
    (1e3 * t_fe / sf_s, 1e3 * t_ffe / sf_s, taps.len())
}

#[derive(Clone, Copy)]
struct Job {
    ci: usize,
    beta: f64,
    span: usize,
    esn0_db: f64,
}

fn main() {
    let args = parse_args();
    std::fs::create_dir_all(&args.out).expect("output directory");
    assert_eq!(
        RRC_SPAN_SYM, 12,
        "study written for the 12-symbol workspace span"
    );
    let t0 = Instant::now();

    // 3. CPU first, single thread, nothing else running.
    let cpu: Vec<(usize, f64, f64, usize)> = SPANS
        .iter()
        .map(|&s| {
            let (fe, ffe, nt) = cpu_cost(s, args.cpu_reps);
            (s, fe, ffe, nt)
        })
        .collect();
    eprintln!("cpu done ({:.1} s)", t0.elapsed().as_secs_f64());

    // 1. EVM floor.
    let floor_jobs: Vec<(usize, f64, usize)> = (0..CONSTS.len())
        .flat_map(|ci| {
            BETAS
                .iter()
                .flat_map(move |&b| SPANS.iter().map(move |&s| (ci, b, s)))
        })
        .collect();
    let floors = parallel(&floor_jobs, args.jobs, |&(ci, b, s)| {
        evm_floor(&study_profile(CONSTS[ci].0, b), s, args.cws.min(300))
    });
    eprintln!("evm done ({:.1} s)", t0.elapsed().as_secs_f64());

    // 2. CER grid, then the waterfall sweep (beta 0.15, spans 12 and 20).
    let mut jobs: Vec<Job> = Vec::new();
    for ci in 0..CONSTS.len() {
        for &beta in &BETAS {
            for &span in &SPANS {
                for &esn0_db in &ESN0_DB {
                    jobs.push(Job {
                        ci,
                        beta,
                        span,
                        esn0_db,
                    });
                }
            }
        }
    }
    let n_grid = jobs.len();
    for (ci, c) in CONSTS.iter().enumerate() {
        let steps = ((c.3 - c.2) / SWEEP_STEP_DB).round() as usize;
        for i in 0..=steps {
            for (beta, span) in [(0.15, 12), (0.15, SPAN_REF), (0.20, 12)] {
                jobs.push(Job {
                    ci,
                    beta,
                    span,
                    esn0_db: c.2 + i as f64 * SWEEP_STEP_DB,
                });
            }
        }
    }
    let results = parallel(&jobs, args.jobs, |j| {
        let p = study_profile(CONSTS[j.ci].0, j.beta);
        let seed = 0x5EED_0000 + (j.ci as u64) * 0x100 + (j.beta * 100.0) as u64;
        cer_point(&p, j.span, j.esn0_db, args.cws, seed)
    });
    eprintln!("cer done ({:.1} s)", t0.elapsed().as_secs_f64());

    write_outputs(
        &args,
        &cpu,
        &floor_jobs,
        &floors,
        &jobs,
        n_grid,
        &results,
        t0,
    );
}

#[allow(clippy::type_complexity)]
fn write_outputs(
    args: &Args,
    cpu: &[(usize, f64, f64, usize)],
    floor_jobs: &[(usize, f64, usize)],
    floors: &[(Vec<f64>, RingAcc, (f64, f64, f64))],
    jobs: &[Job],
    n_grid: usize,
    results: &[CerOut],
    t0: Instant,
) {
    let find = |ci: usize, beta: f64, span: usize, e: f64, sweep: bool| -> usize {
        let r = if sweep { n_grid..jobs.len() } else { 0..n_grid };
        r.into_iter()
            .find(|&i| {
                let j = jobs[i];
                j.ci == ci && j.beta == beta && j.span == span && (j.esn0_db - e).abs() < 1e-9
            })
            .expect("job")
    };

    // EVM floor CSV + ring MER CSV.
    let mut evm_csv = String::from(
        "const,beta,span,rrc_taps,n_data_sym,evm_mf_db,evm_ffe_db,mf_isi_db,mf_image_db,papr_db\n",
    );
    let mut ring_csv = String::from("const,beta,span,ring,radius,n_sym,mer_mf_db,mer_ffe_db\n");
    let mut evm_of = std::collections::HashMap::new();
    for (&(ci, b, s), (radii, a, (isi, img, papr))) in floor_jobs.iter().zip(floors) {
        let sig: f64 = a.sig.iter().sum();
        let (ef, em) = (a.err_ffe.iter().sum::<f64>(), a.err_mf.iter().sum::<f64>());
        let n: usize = a.n.iter().sum();
        let (evm_mf, evm_ffe) = (db(em / sig), db(ef / sig));
        evm_of.insert(
            (ci, (b * 100.0) as u32, s),
            (evm_mf, evm_ffe, a.clone(), *isi, *img, *papr),
        );
        let _ = writeln!(
            evm_csv,
            "{},{b:.2},{s},{},{n},{evm_mf:.2},{evm_ffe:.2},{isi:.2},{img:.2},{papr:.2}",
            CONSTS[ci].1,
            s * 24 + 1
        );
        for r in 0..radii.len() {
            let _ = writeln!(
                ring_csv,
                "{},{b:.2},{s},{r},{:.4},{},{:.2},{:.2}",
                CONSTS[ci].1,
                radii[r],
                a.n[r],
                db(a.sig[r] / a.err_mf[r]),
                db(a.sig[r] / a.err_ffe[r])
            );
        }
    }

    let cer_row = |j: &Job, r: &CerOut| -> String {
        let n = r.fails.len();
        let k = r.fails.iter().filter(|&&f| f).count();
        let (lo, hi) = wilson(k, n);
        format!(
            "{},{:.2},{},{:.1},{n},{k},{:.4},{lo:.4},{hi:.4},{:.2}",
            CONSTS[j.ci].1,
            j.beta,
            j.span,
            j.esn0_db,
            k as f64 / n as f64,
            r.mer_db
        )
    };
    let head = "const,beta,span,esn0_db,n_cw,n_err,cer,ci95_lo,ci95_hi,mer_meas_db\n";
    let mut cer_csv = String::from(head);
    let mut sweep_csv = String::from(head);
    for (i, (j, r)) in jobs.iter().zip(results).enumerate() {
        let line = cer_row(j, r);
        let csv = if i < n_grid {
            &mut cer_csv
        } else {
            &mut sweep_csv
        };
        csv.push_str(&line);
        csv.push('\n');
    }

    let mut cpu_csv = String::from(
        "span,rrc_taps,front_end_ms_per_s,ffe_ms_per_s,total_ms_per_s,realtime_fraction\n",
    );
    for &(s, fe, ffe, nt) in cpu {
        let _ = writeln!(
            cpu_csv,
            "{s},{nt},{fe:.3},{ffe:.3},{:.3},{:.5}",
            fe + ffe,
            (fe + ffe) / 1e3
        );
    }

    // Paired comparison span 12 vs 20 on every CER point (grid + sweep).
    let mut paired_csv = String::from(
        "set,const,beta,esn0_db,n_cw,err_span12,err_span20,only12,only20,mcnemar_p,ci_overlap\n",
    );
    let mut paired_ok = vec![true; CONSTS.len()];
    let mut paired_lines = Vec::new();
    for (i, j) in jobs.iter().enumerate() {
        if j.span != 12 || j.beta != 0.15 {
            continue;
        }
        let sweep = i >= n_grid;
        let r12 = &results[i];
        let r20 = &results[find(j.ci, j.beta, SPAN_REF, j.esn0_db, sweep)];
        let n = r12.fails.len();
        let k12 = r12.fails.iter().filter(|&&f| f).count();
        let k20 = r20.fails.iter().filter(|&&f| f).count();
        let only12 = r12
            .fails
            .iter()
            .zip(&r20.fails)
            .filter(|(a, b)| **a && !**b)
            .count();
        let only20 = r12
            .fails
            .iter()
            .zip(&r20.fails)
            .filter(|(a, b)| !**a && **b)
            .count();
        let (a, b) = (wilson(k12, n), wilson(k20, n));
        let overlap = a.0 <= b.1 && b.0 <= a.1;
        let p = mcnemar(only12, only20);
        if !overlap || p < 0.05 {
            paired_ok[j.ci] = false;
        }
        let _ = writeln!(
            paired_csv,
            "{},{},{:.2},{:.1},{n},{k12},{k20},{only12},{only20},{p:.3},{overlap}",
            if sweep { "sweep" } else { "grid" },
            CONSTS[j.ci].1,
            j.beta,
            j.esn0_db
        );
        paired_lines.push((
            j.ci, j.esn0_db, sweep, n, k12, k20, only12, only20, p, overlap,
        ));
    }

    // Operating points: lowest sweep Es/N0 with CER <= OP_CER.
    let op = |ci: usize, beta: f64, span: usize| -> Option<f64> {
        let c = CONSTS[ci];
        let steps = ((c.3 - c.2) / SWEEP_STEP_DB).round() as usize;
        (0..=steps)
            .map(|i| c.2 + i as f64 * SWEEP_STEP_DB)
            .find(|&e| {
                let r = &results[find(ci, beta, span, e, true)];
                let k = r.fails.iter().filter(|&&f| f).count();
                (k as f64 / r.fails.len() as f64) <= OP_CER
            })
    };

    for (name, body) in [
        ("evm_floor.csv", &evm_csv),
        ("ring_mer.csv", &ring_csv),
        ("cer.csv", &cer_csv),
        ("cer_sweep.csv", &sweep_csv),
        ("paired_12_vs_20.csv", &paired_csv),
        ("cpu.csv", &cpu_csv),
    ] {
        std::fs::write(args.out.join(name), body).expect("write csv");
    }

    // README.
    let mut md = String::new();
    let _ = writeln!(
        md,
        "# RRC roll-off / span study (QO-100 2000 Bd candidates)\n"
    );
    let _ = writeln!(
        md,
        "Generated by `cargo run --profile release-fast -p v5-phy --example beta_span_study -- --cws {}`.\n\
         sps 24 (2000 Bd), centre {CENTRE_HZ} Hz, LDPC 3/4, same span at TX and RX, LS T/2 FFE \
         ({} taps, ridge {FFE_RIDGE_REL:e}) trained on CTRL sync + pilots, true timing, no CFO/SFO. \
         Es/N0 at the matched filter output (data Es = 1). {} codewords per CER point, Wilson 95 % \
         intervals; span 12 and span 20 see the same payloads and the same noise (paired). \
         Run time {:.0} s.\n",
        args.cws,
        ffe_taps(&study_profile("HIGH+", 0.15)),
        results[0].fails.len(),
        t0.elapsed().as_secs_f64()
    );

    let _ = writeln!(md, "## 1. EVM floor (clean channel, dB)\n");
    let _ = writeln!(md, "| const | beta | span | EVM after MF | of which ISI | of which image | EVM after FFE | MER per ring after FFE (inner -> outer) |");
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---:|---:|---|");
    for &(ci, b, s) in floor_jobs {
        let (em, ef, a, isi, img, _) = &evm_of[&(ci, (b * 100.0) as u32, s)];
        let rings: Vec<String> = (0..a.n.len())
            .map(|r| format!("{:.1}", db(a.sig[r] / a.err_ffe[r])))
            .collect();
        let _ = writeln!(
            md,
            "| {} | {b:.2} | {s} | {em:.1} | {isi:.1} | {img:.1} | {ef:.1} | {} |",
            CONSTS[ci].1,
            rings.join(" / ")
        );
    }

    let _ = writeln!(
        md,
        "\nEVM after MF = straight out of the matched filter (one LS complex gain). ISI = truncation ISI of \
         the TX x RX RRC pair at the symbol instants; image = the conj(bb) e^(-2jwt) term of the real passband \
         after the matched filter. The RRC is cut without a window, so the ISI does not fall monotonically with \
         the span. The {}-tap T/2 FFE spans +-{} symbols and cannot reach the tail error at +-span/2..span symbols.",
        ffe_taps(&study_profile("HIGH+", 0.15)),
        ffe_taps(&study_profile("HIGH+", 0.15)) / 4
    );

    let _ = writeln!(
        md,
        "\n## 2. Codeword error rate (CER [95 % CI], errors / codewords)\n"
    );
    let _ = writeln!(
        md,
        "| const | beta | span | {} |",
        ESN0_DB.map(|e| format!("{e} dB")).join(" | ")
    );
    let _ = writeln!(md, "|---|---:|---:|{}", "---|".repeat(ESN0_DB.len()));
    for ci in 0..CONSTS.len() {
        for &b in &BETAS {
            for &s in &SPANS {
                let cells: Vec<String> = ESN0_DB
                    .iter()
                    .map(|&e| {
                        let r = &results[find(ci, b, s, e, false)];
                        let n = r.fails.len();
                        let k = r.fails.iter().filter(|&&f| f).count();
                        let (lo, hi) = wilson(k, n);
                        format!("{:.4} [{lo:.4}, {hi:.4}] {k}/{n}", k as f64 / n as f64)
                    })
                    .collect();
                let _ = writeln!(
                    md,
                    "| {} | {b:.2} | {s} | {} |",
                    CONSTS[ci].1,
                    cells.join(" | ")
                );
            }
        }
    }
    let _ = writeln!(
        md,
        "\nMeasured data MER at the grid points (sanity check of the Es/N0 calibration): see `cer.csv`, column `mer_meas_db`.\n"
    );

    let _ = writeln!(
        md,
        "### Waterfall, beta 0.15, span 12 vs span 20 (paired)\n"
    );
    let _ = writeln!(
        md,
        "| const | Es/N0 dB | err span 12 | err span 20 | only 12 | only 20 | McNemar p |"
    );
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---:|---:|");
    for &(ci, e, sweep, n, k12, k20, o12, o20, p, _) in &paired_lines {
        if sweep && (k12 > 0 || k20 > 0) && (k12 < n || k20 < n) {
            let _ = writeln!(
                md,
                "| {} | {e:.1} | {k12}/{n} | {k20}/{n} | {o12} | {o20} | {p:.3} |",
                CONSTS[ci].1
            );
        }
    }
    let _ = writeln!(md, "\n(Sweep points where both spans have CER 0 or both 1 are omitted; all points in `cer_sweep.csv`.)\n");

    let _ = writeln!(
        md,
        "## 3. CPU per second of signal (x86, release-fast, one thread, 32APSK SF)\n"
    );
    let _ = writeln!(md, "| span | RRC taps | front end (downmix + MF + T/2) ms/s | FFE (train + apply) ms/s | total ms/s |");
    let _ = writeln!(md, "|---:|---:|---:|---:|---:|");
    for &(s, fe, ffe, nt) in cpu {
        let _ = writeln!(md, "| {s} | {nt} | {fe:.2} | {ffe:.2} | {:.2} |", fe + ffe);
    }

    let _ = writeln!(
        md,
        "\nThe matched filter takes the FFT path (`v5-dsp::demodulator`): its FFT length is set by the SF \
         segment, not by the tap count, so the span barely changes the cost."
    );

    let _ = writeln!(md, "\n## 4. Beta 0.20 vs 0.15 (span 12)\n");
    let _ = writeln!(
        md,
        "OP = lowest swept Es/N0 with CER <= {OP_CER} (AWGN, at the matched filter output). PAPR of the passband \
         over the superframes; the TX is peak-normalised, so a PAPR increase is an equal loss of average power \
         (and of Es/N0) at the same TX level. Occupied band = centre +- (1 + beta) Rs / 2.\n"
    );
    let _ = writeln!(
        md,
        "| const | OP beta 0.20 (dB) | OP beta 0.15 (dB) | PAPR beta 0.20 (dB) | PAPR beta 0.15 (dB) | PAPR cost of 0.15 (dB) |"
    );
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---:|");
    for ci in 0..CONSTS.len() {
        let f = |x: Option<f64>| x.map_or("> sweep".to_string(), |v| format!("{v:.1}"));
        let (p20, p15) = (evm_of[&(ci, 20, 12)].5, evm_of[&(ci, 15, 12)].5);
        let _ = writeln!(
            md,
            "| {} | {} | {} | {p20:.2} | {p15:.2} | {:+.2} |",
            CONSTS[ci].1,
            f(op(ci, 0.20, 12)),
            f(op(ci, 0.15, 12)),
            p15 - p20
        );
    }
    let rs = 48_000.0 / 24.0;
    let _ = writeln!(
        md,
        "\nOccupied band at {CENTRE_HZ} Hz: beta 0.20 {:.0}-{:.0} Hz, beta 0.15 {:.0}-{:.0} Hz.",
        CENTRE_HZ - 0.6 * rs,
        CENTRE_HZ + 0.6 * rs,
        CENTRE_HZ - 0.575 * rs,
        CENTRE_HZ + 0.575 * rs
    );

    let _ = writeln!(md, "\n## Verdict: is span 12 enough at beta 0.15?\n");
    let _ = writeln!(
        md,
        "Criteria: (a) EVM floor after FFE at least {FLOOR_MARGIN_DB} dB below the 32APSK 3/4 operating point \
         (lowest swept Es/N0 with CER <= {OP_CER}, span 20, beta 0.15), i.e. EVM <= -(OP + {FLOOR_MARGIN_DB}) dB; \
         (b) no CER difference between span 12 and span 20 (Wilson intervals overlap and exact McNemar p >= 0.05 \
         on every grid and sweep point).\n"
    );
    let op32 = op(2, 0.15, SPAN_REF);
    let _ = writeln!(md, "| const | OP span 20 (dB) | OP span 12 (dB) | EVM floor span 12 (dB) | margin to OP (dB) | (a) | (b) |");
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---|---|");
    let mut verdict = true;
    for ci in 0..CONSTS.len() {
        let (o20, o12) = (op(ci, 0.15, SPAN_REF), op(ci, 0.15, 12));
        let floor = evm_of[&(ci, 15, 12)].1;
        let reference = if ci == 2 { o20 } else { op32 };
        let margin = reference.map(|o| -floor - o);
        let a_ok = margin.is_some_and(|m| m >= FLOOR_MARGIN_DB);
        let b_ok = paired_ok[ci];
        verdict &= a_ok && b_ok;
        let f = |x: Option<f64>| x.map_or("> sweep".to_string(), |v| format!("{v:.1}"));
        let _ = writeln!(
            md,
            "| {} | {} | {} | {floor:.1} | {} | {} | {} |",
            CONSTS[ci].1,
            f(o20),
            f(o12),
            margin.map_or("-".into(), |m| format!("{m:.1}")),
            if a_ok { "pass" } else { "FAIL" },
            if b_ok { "pass" } else { "FAIL" }
        );
    }
    let _ = writeln!(
        md,
        "\n(a) is checked for every constellation against the 32APSK 3/4 operating point (its own OP for 32APSK).\n\n\
         **Span 12 at beta 0.15: {}.**",
        if verdict { "enough (both criteria met)" } else { "NOT enough (see FAIL above)" }
    );
    std::fs::write(args.out.join("README.md"), md).expect("write README");
    eprintln!("wrote {}", args.out.display());
}

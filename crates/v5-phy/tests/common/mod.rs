//! Test support for TX -> channel -> RX tests of the PHY.
//!
//! The channel is a linear model of the HB9MM repeater: the end-to-end
//! magnitude response measured by the sounder, split evenly between two
//! hops, as a linear-phase FIR (known group delay) applied once per hop
//! (a repeater = 2 hops reproduces the measurement),
//! additive noise shaped by the one-hop response at a given output SNR, and an end-to-end clock offset with the simulator's
//! convention (a landmark at input time t appears at output time
//! t / (1 - d)). The limiter and the FM discriminator are not modelled; the
//! study example runs the real simulator.
//!
//! [`Qo100Link`] is the QO-100 SSB link of the bench simulator
//! (`study/nbfm_channel_sim.py --family qo100`, the "P3" channel) in Rust,
//! for `cargo test`: the Pluto analytic USB band-pass at TX (2.7 kHz) and
//! RX (the station's RX bandwidth; the taps of `sdr-dsp`, one design),
//! carrier offset and linear drift plus
//! Wiener phase noise applied to the analytic signal (shifted, never
//! mirrored), complex AWGN set by the SNR in 2.7 kHz, then the clock
//! offset. The PSD-shaped phase noise of the simulator (CSV) is not ported.

#![allow(dead_code)]

use rustfft::num_complex::Complex64;
use rustfft::FftPlanner;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::{interp, interp_complex};
use v5_dsp::rrc::rrc_taps;
use v5_phy::burst::{build_burst, Burst, BurstContent};
use v5_phy::codeword::META_BYTES;
use v5_phy::modulate::{modulate_symbols, symbol0_sample, TxOptions};
use v5_phy::pn::Xorshift64Star;
use v5_phy::profile::{Profile, RRC_SPAN_SYM};

pub const FS: f64 = 48_000.0;

/// End-to-end magnitude through HB9MM (Hz, dB vs 1200 Hz): median of the
/// 11 multitone probes of the sounding of 2026-12-05 13:05 (collector,
/// HB9TOB_130554_220b1dbf, 300-5000 Hz). Below 300 Hz (CTCSS filter) and
/// above 5000 Hz the probe has no tone: extrapolated.
const HB9MM_END_TO_END_DB: [(f64, f64); 22] = [
    (0.0, -60.0),
    (150.0, -30.0),
    (250.0, -11.0),
    (300.0, -6.8),
    (600.0, -1.6),
    (900.0, -0.4),
    (1200.0, 0.0),
    (1500.0, -0.1),
    (1800.0, -0.5),
    (2100.0, -1.2),
    (2400.0, -2.3),
    (2700.0, -3.9),
    (3000.0, -6.1),
    (3300.0, -8.9),
    (3600.0, -12.3),
    (3900.0, -16.2),
    (4200.0, -20.2),
    (4500.0, -24.8),
    (4800.0, -29.3),
    (5000.0, -30.0),
    (6000.0, -45.0),
    (24000.0, -60.0),
];

/// Taps of the response FIR (odd: integer group delay).
pub const RESPONSE_TAPS: usize = 1023;
/// Group delay of the response FIR (samples).
pub const RESPONSE_DELAY: f64 = ((RESPONSE_TAPS - 1) / 2) as f64;

/// Deterministic Gaussian noise (xorshift64* + Box-Muller).
pub struct Gauss(Xorshift64Star);

impl Gauss {
    pub fn new(seed: u64) -> Self {
        Self(Xorshift64Star::from_state(seed | 1))
    }

    fn uniform(&mut self) -> f64 {
        ((self.0.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    pub fn next(&mut self) -> f64 {
        let (u, v) = (self.uniform(), self.uniform());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }

    pub fn vec(&mut self, n: usize) -> Vec<f32> {
        (0..n).map(|_| self.next() as f32).collect()
    }
}

/// Linear-phase FIR with the `hb9mm` one-hop magnitude (frequency
/// sampling, Blackman window), unit gain at 900 Hz.
pub fn response_fir() -> Vec<f64> {
    let n = RESPONSE_TAPS;
    let mag = |f: f64| {
        let t = &HB9MM_END_TO_END_DB;
        let i = t.iter().rposition(|&(fi, _)| fi <= f).unwrap_or(0);
        let db = if i + 1 < t.len() {
            let (f0, d0) = t[i];
            let (f1, d1) = t[i + 1];
            d0 + (d1 - d0) * (f - f0) / (f1 - f0)
        } else {
            t[i].1
        };
        // One hop: half of the end-to-end response, in dB.
        10f64.powf(db / 2.0 / 20.0)
    };
    let mid = (n - 1) as f64 / 2.0;
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 - mid;
            let mut acc = mag(0.0);
            for k in 1..=(n - 1) / 2 {
                let f = k as f64 * FS / n as f64;
                acc += 2.0 * mag(f) * (2.0 * std::f64::consts::PI * k as f64 * t / n as f64).cos();
            }
            let w = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos()
                + 0.08 * (4.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos();
            acc / n as f64 * w
        })
        .collect();
    // Normalise to unit gain at 900 Hz.
    let w0 = 2.0 * std::f64::consts::PI * 900.0 / FS;
    let g = h
        .iter()
        .enumerate()
        .fold(Complex64::new(0.0, 0.0), |a, (i, &v)| {
            a + Complex64::from_polar(v, -w0 * i as f64)
        })
        .norm();
    for v in &mut h {
        *v /= g;
    }
    h
}

/// Linear convolution `x * h`, truncated to `x.len()` (FFT).
pub fn convolve(x: &[f32], h: &[f64]) -> Vec<f32> {
    let n = (x.len() + h.len()).next_power_of_two();
    let mut planner = FftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(n);
    let inv = planner.plan_fft_inverse(n);
    let mut a: Vec<Complex64> = x.iter().map(|&v| Complex64::new(v as f64, 0.0)).collect();
    a.resize(n, Complex64::new(0.0, 0.0));
    let mut b: Vec<Complex64> = h.iter().map(|&v| Complex64::new(v, 0.0)).collect();
    b.resize(n, Complex64::new(0.0, 0.0));
    fwd.process(&mut a);
    fwd.process(&mut b);
    for (p, q) in a.iter_mut().zip(&b) {
        *p *= q;
    }
    inv.process(&mut a);
    a[..x.len()]
        .iter()
        .map(|c| (c.re / n as f64) as f32)
        .collect()
}

fn power(x: &[f32]) -> f64 {
    x.iter().map(|&v| v as f64 * v as f64).sum::<f64>() / x.len().max(1) as f64
}

/// The linear NBFM stand-in.
#[derive(Clone, Copy, Debug)]
pub struct Channel {
    /// Output SNR (dB) over the burst, noise shaped by the response.
    pub snr_db: f64,
    /// End-to-end clock offset d (ppm): input time t -> output t / (1 - d).
    pub drift_ppm: f64,
    pub seed: u64,
    /// Passes through the one-hop response (>= 1).
    pub hops: u32,
}

/// A received capture and where each superframe landed in it.
pub struct Capture {
    pub audio: Vec<f32>,
    /// Output position of the centre of CTRL sync symbol 0 of each SF.
    pub sf_starts: Vec<f64>,
    /// SFO the RX should measure (ppm): received period = sps (1 + e).
    pub sfo_ppm: f64,
}

impl Channel {
    /// Output position of input sample position `t` (after the response).
    pub fn landmark(&self, t: f64) -> f64 {
        (t + self.hops as f64 * RESPONSE_DELAY) / (1.0 - self.drift_ppm * 1e-6)
    }

    /// Send `prefix` (input samples before the burst, e.g. speech or
    /// silence) then `tx`. The SNR is measured on `tx` (on `prefix` when
    /// `tx` is empty).
    pub fn run(&self, prefix: &[f32], tx: &[f32]) -> Vec<f32> {
        let (clean, noise) = self.parts(prefix, tx);
        let y: Vec<f32> = clean.iter().zip(&noise).map(|(s, n)| s + n).collect();
        self.drift(&y)
    }

    /// Signal and scaled noise of [`run`](Self::run), before the clock
    /// offset (apply [`drift`](Self::drift) to each).
    pub fn parts(&self, prefix: &[f32], tx: &[f32]) -> (Vec<f32>, Vec<f32>) {
        assert!(self.hops >= 1, "at least one hop");
        let hops = self.hops as usize;
        let mut x = prefix.to_vec();
        x.extend_from_slice(tx);
        x.extend(std::iter::repeat_n(0.0, RESPONSE_TAPS * hops));
        let h = response_fir();
        let mut clean = x.clone();
        for _ in 0..hops {
            clean = convolve(&clean, &h);
        }
        let noise = convolve(&Gauss::new(self.seed).vec(x.len()), &h);
        let lag = RESPONSE_TAPS * hops;
        let (a, b) = if tx.is_empty() {
            (lag, prefix.len())
        } else {
            (prefix.len() + lag, prefix.len() + tx.len())
        };
        let p_sig = power(&clean[a..b]).max(1e-30);
        let p_noise = power(&noise[a..b]).max(1e-30);
        let k = (p_sig / p_noise / 10f64.powf(self.snr_db / 10.0)).sqrt() as f32;
        (clean, noise.iter().map(|n| k * n).collect())
    }

    /// The end-to-end clock offset (linear: applies to signal and noise
    /// separately).
    pub fn drift(&self, y: &[f32]) -> Vec<f32> {
        if self.drift_ppm == 0.0 {
            return y.to_vec();
        }
        let r = 1.0 - self.drift_ppm * 1e-6;
        let n_out = ((y.len() as f64 - 3.0) / r).floor() as usize;
        (0..n_out).map(|n| interp(y, n as f64 * r)).collect()
    }

    /// Send a burst after `prefix`; the capture records the SF landmarks.
    pub fn capture(&self, p: &Profile, burst: &Burst, prefix: &[f32]) -> Capture {
        let tx = modulate_symbols(p, &burst.symbols, &TxOptions::default());
        let audio = self.run(prefix, &tx);
        let sf_starts = burst
            .superframes
            .iter()
            .map(|sf| self.landmark((prefix.len() + sf.start * p.sps + symbol0_sample(p)) as f64))
            .collect();
        let d = self.drift_ppm * 1e-6;
        Capture {
            audio,
            sf_starts,
            sfo_ppm: d / (1.0 - d) * 1e6,
        }
    }
}

/// Pseudo-random content of a burst of `n_sf` superframes: DATA packets
/// (ESI = [`BURST_BASE_ESI`] + index) and META payload.
pub fn random_content(p: &Profile, n_sf: usize, seed: u64) -> (Vec<Vec<u8>>, Vec<u8>) {
    let mut g = Xorshift64Star::from_state(seed ^ (p.index as u64) << 32 | 1);
    let packets: Vec<Vec<u8>> = (0..n_sf * p.n_cw())
        .map(|_| (0..p.k_bytes()).map(|_| g.next_u64() as u8).collect())
        .collect();
    let meta: Vec<u8> = (0..META_BYTES).map(|_| g.next_u64() as u8).collect();
    (packets, meta)
}

/// ESI of the first packet of the test bursts.
pub const BURST_BASE_ESI: u32 = 7;
/// CTRL session_id of the test bursts.
pub const BURST_SESSION: u16 = 0x4242;

/// A burst of `n_sf` superframes of [`random_content`].
pub fn random_burst(p: &Profile, n_sf: usize, seed: u64) -> Burst {
    let (packets, meta) = random_content(p, n_sf, seed);
    build_burst(
        p,
        &BurstContent {
            session_id: BURST_SESSION,
            base_esi: BURST_BASE_ESI,
            meta_payload: &meta,
            packets: &packets,
        },
    )
}

/// Speech-like test signal: voiced syllables (glottal harmonics through
/// three random formants, 3-6 Hz syllabic envelope, pitch glides) with
/// fricative noise bursts and pauses. Peak about 0.5.
pub fn speech_like(n: usize, seed: u64) -> Vec<f32> {
    use std::f64::consts::PI;
    let mut g = Gauss::new(seed);
    let mut out = vec![0.0f32; n];
    let mut t0 = 0usize;
    while t0 < n {
        let syl = (FS * (0.12 + 0.25 * g.uniform())) as usize;
        let pause = (FS * 0.3 * g.uniform().powi(3)) as usize;
        let voiced = g.uniform() < 0.8;
        let f0 = 90.0 + 130.0 * g.uniform();
        let glide = (g.uniform() - 0.5) * 0.4;
        let formants = [
            300.0 + 600.0 * g.uniform(),
            900.0 + 1300.0 * g.uniform(),
            2000.0 + 1200.0 * g.uniform(),
        ];
        let amp = 0.3 + 0.7 * g.uniform();
        let mut phase = 0.0f64;
        for i in 0..syl.min(n - t0) {
            let u = i as f64 / syl as f64;
            let env = (PI * u).sin().powf(0.7) * amp;
            let v = if voiced {
                let f = f0 * (1.0 + glide * u);
                phase += 2.0 * PI * f / FS;
                let mut acc = 0.0;
                let mut h = 1.0;
                while h * f < 3800.0 {
                    let fh = h * f;
                    let w: f64 = formants
                        .iter()
                        .map(|&fm| 1.0 / (1.0 + ((fh - fm) / 120.0).powi(2)))
                        .sum();
                    acc += w * (h * phase).sin() / h.sqrt();
                    h += 1.0;
                }
                0.12 * acc
            } else {
                0.15 * g.next()
            };
            out[t0 + i] = (env * v) as f32;
        }
        t0 += syl + pause;
    }
    let peak = out.iter().fold(0.0f32, |m, x| m.max(x.abs())).max(1e-9);
    out.iter().map(|x| x * 0.5 / peak).collect()
}

// ---- Window-decoder scenarios (tests/window.rs, examples/window_study.rs) ----

/// A bench scenario on the linear channel.
#[derive(Clone, Copy, Debug)]
pub struct Scenario {
    pub name: &'static str,
    pub hops: u32,
    pub drift_ppm: f64,
    pub speech: bool,
}

pub const S1: Scenario = Scenario {
    name: "S1",
    hops: 1,
    drift_ppm: 0.0,
    speech: false,
};
pub const S4: Scenario = Scenario {
    name: "S4",
    hops: 2,
    drift_ppm: 0.0,
    speech: true,
};
pub const S9: Scenario = Scenario {
    name: "S9",
    hops: 2,
    drift_ppm: -105.0,
    speech: true,
};
pub fn s7(drift_ppm: f64) -> Scenario {
    Scenario {
        name: "S7",
        hops: 1,
        drift_ppm,
        speech: false,
    }
}

/// Speech (-6 dB, as the bench) then 0.3 s of silence, or 0.5 s of
/// silence.
pub fn prefix(sc: &Scenario, seed: u64) -> Vec<f32> {
    let mut x: Vec<f32> = if sc.speech {
        speech_like((2.0 * FS) as usize, seed)
            .iter()
            .map(|v| 0.5 * v)
            .collect()
    } else {
        Vec::new()
    };
    x.extend(std::iter::repeat_n(0.0, (0.4 * FS) as usize));
    x
}

pub struct Run {
    pub burst: Burst,
    pub packets: Vec<Vec<u8>>,
    pub meta: Vec<u8>,
    pub cap: Capture,
    pub ch: Channel,
    pub prefix: Vec<f32>,
}

pub fn transmit(p: &Profile, sc: &Scenario, snr_db: f64, n_sf: usize, seed: u64) -> Run {
    let ch = Channel {
        snr_db,
        drift_ppm: sc.drift_ppm,
        seed,
        hops: sc.hops,
    };
    let burst = random_burst(p, n_sf, seed);
    let (packets, meta) = random_content(p, n_sf, seed);
    let prefix = prefix(sc, seed + 1);
    let cap = ch.capture(p, &burst, &prefix);
    Run {
        burst,
        packets,
        meta,
        cap,
        ch,
        prefix,
    }
}

/// True Es/N0 (dB) of SF `s`: signal and noise of the capture taken apart,
/// each through the RX front end at the true symbol instants; signal
/// level = LS gain on the transmitted symbols (data Es = 1).
pub fn true_esn0_db(p: &Profile, run: &Run, s: usize) -> f64 {
    let tx = modulate_symbols(p, &run.burst.symbols, &TxOptions::default());
    let (clean, noise) = run.ch.parts(&run.prefix, &tx);
    let (clean, noise) = (run.ch.drift(&clean), run.ch.drift(&noise));
    let e = run.cap.sfo_ppm * 1e-6;
    let t = p.sps as f64 * (1.0 + e);
    let sf = &run.burst.superframes[s];
    let start = run.cap.sf_starts[s];
    let n_sym = sf.map.len();
    let reach = (RRC_SPAN_SYM as f64 + 2.0) * t;
    let a = (start - reach).floor() as usize;
    let b = ((start + n_sym as f64 * t + reach).ceil() as usize).min(clean.len());
    let taps = rrc_taps(p.beta, RRC_SPAN_SYM, p.sps);
    let fc = p.centre_hz / (1.0 + e);
    let front = |x: &[f32]| -> Vec<Complex64> {
        let mf = matched_filter(&downmix(&x[a..b], fc), &taps);
        (0..n_sym)
            .map(|n| interp_complex(&mf, start + n as f64 * t - a as f64))
            .collect()
    };
    let (ys, ns) = (front(&clean), front(&noise));
    let refs = &run.burst.symbols[sf.start..sf.start + n_sym];
    let (mut num, mut den) = (Complex64::new(0.0, 0.0), 0.0);
    for (y, d) in ys.iter().zip(refs) {
        num += y * d.conj();
        den += d.norm_sqr();
    }
    let g = num / den;
    let sigma2 = ns.iter().map(|v| v.norm_sqr()).sum::<f64>() / n_sym as f64;
    10.0 * (g.norm_sqr() / sigma2).log10()
}

// ---- Study tool support (examples drive the GNU Radio simulator) ----

/// Days since 1970-01-01 -> (year, month, day) (H. Hinnant's algorithm).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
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

pub fn write_wav(path: &Path, x: &[f32]) {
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

pub fn read_wav(path: &Path) -> Vec<f32> {
    let mut r = hound::WavReader::open(path).expect("open wav");
    r.samples::<i16>()
        .map(|s| s.unwrap() as f32 / 32768.0)
        .collect()
}

pub fn run_python(python: &Path, args: &[String]) {
    let out = Command::new(python).args(args).output().expect("python");
    if !out.status.success() {
        panic!(
            "{} failed:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

pub fn parallel<T: Sync, R: Send>(items: &[T], jobs: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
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

/// Bandwidth of the Pluto SSB TX filter of the QO-100 link and of the
/// narrow (SSB transceiver) receiver (Hz), and the reference band of its
/// SNR (spec section 1).
pub const QO100_BW_HZ: f64 = 2700.0;
/// RX bandwidth of the SDR receiver assumed for the 2400 Bd QO-100
/// profiles (Hz, spec section 2.2).
pub const QO100_SDR_RX_BW_HZ: f64 = 3800.0;

/// RX bandwidth of the station receiving `p` on QO-100 (spec sections 1
/// and 2.2): 2.7 kHz up to 2000 Bd, the 3.8 kHz SDR above.
pub fn qo100_rx_bw_hz(p: &Profile) -> f64 {
    if p.symbol_rate() > 2000.0 {
        QO100_SDR_RX_BW_HZ
    } else {
        QO100_BW_HZ
    }
}

/// The QO-100 SSB link (see the module doc).
#[derive(Clone, Copy, Debug)]
pub struct Qo100Link {
    /// SNR in 2.7 kHz (dB): S / (N0 * 2700 Hz), S the received burst power.
    pub snr_db: f64,
    /// Carrier offset at the burst start (Hz).
    pub cfo_hz: f64,
    /// Linear carrier drift (Hz/s).
    pub cfo_rate_hz_s: f64,
    /// Wiener phase noise, Lorentzian full width (Hz).
    pub linewidth_hz: f64,
    /// End-to-end clock offset d (ppm), as [`Channel::drift_ppm`].
    pub drift_ppm: f64,
    pub seed: u64,
    /// RX filter bandwidth (Hz), see [`qo100_rx_bw_hz`].
    pub rx_bw_hz: f64,
    /// RX audio shift (Hz, spec section 1): the receiver LO sits this much
    /// lower, so the whole received band moves up before the RX filter.
    pub rx_shift_hz: f64,
}

/// `x` through the linear-phase complex FIR `h` (odd length), group delay
/// removed: output aligned on the input (FFT convolution).
pub fn fir_aligned_complex(x: &[Complex64], h: &[Complex64]) -> Vec<Complex64> {
    let n = (x.len() + h.len()).next_power_of_two();
    let mut planner = FftPlanner::<f64>::new();
    let (fwd, inv) = (planner.plan_fft_forward(n), planner.plan_fft_inverse(n));
    let mut a = x.to_vec();
    a.resize(n, Complex64::new(0.0, 0.0));
    let mut b = h.to_vec();
    b.resize(n, Complex64::new(0.0, 0.0));
    fwd.process(&mut a);
    fwd.process(&mut b);
    for (u, v) in a.iter_mut().zip(&b) {
        *u *= v / n as f64;
    }
    inv.process(&mut a);
    let d = (h.len() - 1) / 2;
    a[d..d + x.len()].to_vec()
}

/// The Pluto analytic USB band-pass (100 Hz .. `bw_hz`) of `sdr-dsp`.
pub fn ssb_taps(bw_hz: f64) -> Vec<Complex64> {
    sdr_dsp::ssb_tx_chain::ssb_tx_analytic_taps(bw_hz as f32, sdr_dsp::complex_fir::Sideband::Usb)
        .iter()
        .map(|c| Complex64::new(c.re as f64, c.im as f64))
        .collect()
}

impl Qo100Link {
    fn clock(&self) -> Channel {
        Channel {
            snr_db: self.snr_db,
            drift_ppm: self.drift_ppm,
            seed: self.seed,
            hops: 1,
        }
    }

    /// Send `prefix` then `tx`; the carrier time origin is the start of
    /// `tx`, the SNR is measured on the received `tx` (on `prefix` when
    /// `tx` is empty).
    pub fn run(&self, prefix: &[f32], tx: &[f32]) -> Vec<f32> {
        let taps = ssb_taps(QO100_BW_HZ);
        let rx_taps = ssb_taps(self.rx_bw_hz);
        let n = prefix.len() + tx.len();
        let x: Vec<Complex64> = prefix
            .iter()
            .chain(tx)
            .map(|&v| Complex64::new(2.0 * v as f64, 0.0))
            .collect();
        let z = fir_aligned_complex(&x, &taps);
        // Carrier phase: offset, drift, Wiener phase noise.
        let mut g = Gauss::new(self.seed ^ 0x51DE);
        let sd = (2.0 * std::f64::consts::PI * self.linewidth_hz / FS).sqrt();
        let mut wiener = 0.0;
        let t0 = prefix.len() as f64 / FS;
        let rotated: Vec<Complex64> = z
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let t = i as f64 / FS - t0;
                if self.linewidth_hz > 0.0 {
                    wiener += sd * g.next();
                }
                let phi = 2.0
                    * std::f64::consts::PI
                    * ((self.cfo_hz + self.rx_shift_hz) * t + 0.5 * self.cfo_rate_hz_s * t * t)
                    + wiener;
                v * Complex64::from_polar(1.0, phi)
            })
            .collect();
        let y: Vec<f64> = fir_aligned_complex(&rotated, &rx_taps)
            .iter()
            .map(|c| c.re)
            .collect();
        let (a, b) = if tx.is_empty() {
            (0, n)
        } else {
            (prefix.len(), n)
        };
        let s = y[a..b].iter().map(|v| v * v).sum::<f64>() / (b - a).max(1) as f64;
        // Complex noise of variance v: Re{USB filter} has the one-sided
        // density N0 = v / (2 fs) in the passband.
        let n0 = s / (10f64.powf(self.snr_db / 10.0) * QO100_BW_HZ);
        let k = (2.0 * FS * n0 / 2.0).sqrt();
        let mut gn = Gauss::new(self.seed);
        let w: Vec<Complex64> = (0..n)
            .map(|_| Complex64::new(k * gn.next(), k * gn.next()))
            .collect();
        let noise = fir_aligned_complex(&w, &rx_taps);
        let out: Vec<f32> = y
            .iter()
            .zip(&noise)
            .map(|(s, w)| (s + w.re) as f32)
            .collect();
        self.clock().drift(&out)
    }

    /// Send a burst after `prefix`; the capture records the SF landmarks
    /// (the filters are aligned: no group delay).
    pub fn capture(&self, p: &Profile, burst: &Burst, prefix: &[f32]) -> Capture {
        let tx = modulate_symbols(p, &burst.symbols, &TxOptions::default());
        let audio = self.run(prefix, &tx);
        let d = self.drift_ppm * 1e-6;
        let sf_starts = burst
            .superframes
            .iter()
            .map(|sf| (prefix.len() + sf.start * p.sps + symbol0_sample(p)) as f64 / (1.0 - d))
            .collect();
        Capture {
            audio,
            sf_starts,
            sfo_ppm: d / (1.0 - d) * 1e6,
        }
    }

    /// Carrier offset the receiver should measure at the burst start
    /// (Hz, from the profile centre, RX audio shift included): the RX
    /// clock offset scales every audio frequency, the CFO included
    /// (received carrier `(fc + shift + cfo) / (1 + e)`).
    pub fn expected_cfo_hz(&self, cap: &Capture) -> f64 {
        (self.cfo_hz + self.rx_shift_hz) / (1.0 + cap.sfo_ppm * 1e-6)
    }
}

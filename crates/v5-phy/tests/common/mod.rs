//! Test support for TX -> channel -> RX tests of the PHY.
//!
//! The channel is a linear stand-in for one hop of the `hb9mm` preset of
//! `study/nbfm_channel_sim.py` (the calibrated GNU Radio simulator used by
//! the bench): the measured one-hop magnitude response as a linear-phase
//! FIR (known group delay), additive noise shaped by the same response at a
//! given output SNR, and an end-to-end clock offset with the simulator's
//! convention (a landmark at input time t appears at output time
//! t / (1 - d)). The limiter and the FM discriminator are not modelled; the
//! study example runs the real simulator.

#![allow(dead_code)]

use rustfft::num_complex::Complex64;
use rustfft::FftPlanner;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use v5_dsp::farrow::interp;
use v5_phy::burst::{build_burst, Burst, BurstContent};
use v5_phy::codeword::META_BYTES;
use v5_phy::modulate::{modulate_symbols, symbol0_sample, TxOptions};
use v5_phy::pn::Xorshift64Star;
use v5_phy::profile::Profile;

pub const FS: f64 = 48_000.0;

/// One-hop magnitude target of the `hb9mm` preset (Hz, dB vs 900 Hz).
const HB9MM_RESPONSE_DB: [(f64, f64); 22] = [
    (0.0, -60.0),
    (150.0, -45.0),
    (250.0, -28.0),
    (300.0, -18.0),
    (400.0, -9.0),
    (500.0, -4.6),
    (560.0, -3.0),
    (650.0, -1.6),
    (800.0, -0.3),
    (900.0, 0.0),
    (1200.0, -0.5),
    (1500.0, -1.2),
    (1800.0, -2.0),
    (2000.0, -2.4),
    (2200.0, -3.0),
    (2400.0, -5.0),
    (2600.0, -9.0),
    (2800.0, -15.0),
    (3000.0, -22.0),
    (3500.0, -40.0),
    (4500.0, -60.0),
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
        let t = &HB9MM_RESPONSE_DB;
        let i = t.iter().rposition(|&(fi, _)| fi <= f).unwrap_or(0);
        let db = if i + 1 < t.len() {
            let (f0, d0) = t[i];
            let (f1, d1) = t[i + 1];
            d0 + (d1 - d0) * (f - f0) / (f1 - f0)
        } else {
            t[i].1
        };
        10f64.powf(db / 20.0)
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
        (t + RESPONSE_DELAY) / (1.0 - self.drift_ppm * 1e-6)
    }

    /// Send `prefix` (input samples before the burst, e.g. speech or
    /// silence) then `tx`. The SNR is measured on `tx` (on `prefix` when
    /// `tx` is empty).
    pub fn run(&self, prefix: &[f32], tx: &[f32]) -> Vec<f32> {
        let mut x = prefix.to_vec();
        x.extend_from_slice(tx);
        x.extend(std::iter::repeat_n(0.0, RESPONSE_TAPS));
        let h = response_fir();
        let clean = convolve(&x, &h);
        let noise = convolve(&Gauss::new(self.seed).vec(x.len()), &h);
        let (a, b) = if tx.is_empty() {
            (RESPONSE_TAPS, prefix.len())
        } else {
            (prefix.len() + RESPONSE_TAPS, prefix.len() + tx.len())
        };
        let p_sig = power(&clean[a..b]).max(1e-30);
        let p_noise = power(&noise[a..b]).max(1e-30);
        let k = (p_sig / p_noise / 10f64.powf(self.snr_db / 10.0)).sqrt() as f32;
        let y: Vec<f32> = clean.iter().zip(&noise).map(|(s, n)| s + k * n).collect();
        self.drift(&y)
    }

    fn drift(&self, y: &[f32]) -> Vec<f32> {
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

/// A burst of `n_sf` superframes of pseudo-random packets.
pub fn random_burst(p: &Profile, n_sf: usize, seed: u64) -> Burst {
    let mut g = Xorshift64Star::from_state(seed ^ (p.index as u64) << 32 | 1);
    let packets: Vec<Vec<u8>> = (0..n_sf * p.n_cw())
        .map(|_| (0..p.k_bytes()).map(|_| g.next_u64() as u8).collect())
        .collect();
    let meta: Vec<u8> = (0..META_BYTES).map(|_| g.next_u64() as u8).collect();
    build_burst(
        p,
        &BurstContent {
            session_id: 0x4242,
            base_esi: 7,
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

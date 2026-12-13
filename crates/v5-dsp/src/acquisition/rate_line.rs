//! Symbol-rate line of the squared envelope (Oerder & Meyr 1988; Gini &
//! Giannakis 1998).
//!
//! A linearly modulated signal with an excess-bandwidth pulse is
//! cyclostationary: after the matched filter, `|y(t)|^2` carries a spectral
//! line at the received symbol rate. Squaring the magnitude removes the
//! carrier, so the line does not depend on the carrier offset or on the
//! carrier phase noise; its position gives the clock offset.
//!
//! [`WindowSpectrum`] takes one FFT of a real 48 kHz window, shared by every
//! rate. [`WindowSpectrum::rate_line`] then, per rate: takes the band around
//! its centre, applies the root-raised-cosine matched filter in the
//! frequency domain, returns to the time domain at about 4 samples per
//! symbol, squares the magnitude, removes the mean, moves the expected line
//! to 0 Hz, decimates, and reads a zero-padded spectrum. The line ratio is
//! the peak power within the clock search range over the median power of
//! reference cells 2..10 % of the rate away (a relative statistic: same
//! window, same processing). The phase of the line gives the clock phase:
//! `|y|^2` peaks at the symbol centres, so its component at the received
//! rate is `cos(2 pi (t - t0) / T')` with `t0` a symbol centre.
//! [`WindowSpectrum::baseband`] returns the matched-filter output itself,
//! for a caller that reads it on the symbol grid.
//!
//! Pure DSP: no frame knowledge, no state.

use std::f64::consts::PI;

use super::fd_acquire::parabolic_peak;
use crate::demodulator::get_or_build_plans;
use crate::types::{Complex64, AUDIO_RATE};

/// Reference cells, as fractions of the symbol rate away from the line.
const REF_LO: f64 = 0.02;
const REF_HI: f64 = 0.10;

/// Zero padding of the line spectrum (cells per natural bin).
const PAD: usize = 8;

/// One linearly modulated band: centre (Hz), symbol rate (Bd), roll-off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateBand {
    pub center_hz: f64,
    pub symbol_rate: f64,
    pub beta: f64,
}

/// The symbol-rate line found in a window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RateLine {
    /// Peak power over the median power of the reference cells.
    pub ratio: f64,
    /// Clock offset read from the line position: the received symbol
    /// period is `(1 + sfo) / symbol_rate`.
    pub sfo: f64,
    /// Clock phase: time (s) from the window start of a symbol centre, in
    /// `[0, T')`.
    pub clock_s: f64,
}

/// Matched-filter output of one band, moved to 0 Hz: `y[i]` is the window
/// at `i / rate` seconds.
pub struct Baseband {
    pub y: Vec<Complex64>,
    /// Sampling rate of `y` (Hz), at least 4 samples per symbol.
    pub rate: f64,
}

/// Spectrum of one real window at [`AUDIO_RATE`], shared by every rate
/// and by the analytic signal of the window.
pub struct WindowSpectrum {
    spec: Vec<Complex64>,
    /// Window length (samples).
    len: usize,
}

impl WindowSpectrum {
    pub fn new(window: &[f32]) -> Self {
        let n = window.len().max(2).next_power_of_two();
        let mut spec: Vec<Complex64> = window
            .iter()
            .map(|&x| Complex64::new(x as f64, 0.0))
            .collect();
        spec.resize(n, Complex64::new(0.0, 0.0));
        get_or_build_plans(n).forward.process(&mut spec);
        Self {
            spec,
            len: window.len(),
        }
    }

    /// Analytic signal of the window (`x + j H{x}`, same length): positive
    /// frequencies doubled, negative ones removed. Its real part is the
    /// window; times `exp(-j 2 pi f n / fs)`, its real part is the window
    /// moved down by `f`, never mirrored.
    pub fn analytic(&self) -> Vec<Complex64> {
        let n = self.spec.len();
        let inv_n = 1.0 / n as f64;
        let mut buf: Vec<Complex64> = self
            .spec
            .iter()
            .enumerate()
            .map(|(k, &c)| {
                let g = if k == 0 || k == n / 2 {
                    inv_n
                } else if k < n / 2 {
                    2.0 * inv_n
                } else {
                    0.0
                };
                c * g
            })
            .collect();
        get_or_build_plans(n).inverse.process(&mut buf);
        buf.truncate(self.len);
        buf
    }

    /// The band `band` moved to 0 Hz and matched-filtered by the root
    /// raised cosine (frequency domain, zero phase), at >= 4 samples per
    /// symbol, over the window length.
    pub fn baseband(&self, band: &RateBand) -> Baseband {
        let fs = AUDIO_RATE as f64;
        let n = self.spec.len();
        let rs = band.symbol_rate;
        let bin = fs / n as f64;
        let m = ((n as f64 * 4.0 * rs / fs).ceil() as usize).next_power_of_two();
        let fs1 = fs * m as f64 / n as f64;
        let half_bw = rs * (1.0 + band.beta) / 2.0;
        let kh = (half_bw / bin).ceil() as isize;
        let c = (band.center_hz / bin).round() as isize;
        let mut y = vec![Complex64::new(0.0, 0.0); m];
        for k in -kh..=kh {
            let src = c + k;
            if src <= 0 || src >= (n / 2) as isize {
                continue;
            }
            let h = rrc_amplitude(k as f64 * bin, rs, band.beta);
            if h > 0.0 {
                y[k.rem_euclid(m as isize) as usize] = self.spec[src as usize] * h;
            }
        }
        get_or_build_plans(m).inverse.process(&mut y);
        let l1 = (self.len as f64 * m as f64 / n as f64).floor() as usize;
        y.truncate(l1.min(m));
        Baseband { y, rate: fs1 }
    }

    /// The symbol-rate line of `band`, searched over clock offsets within
    /// +-`max_sfo`. Ratio 0 for a silent window.
    pub fn rate_line(&self, band: &RateBand, max_sfo: f64) -> RateLine {
        let rs = band.symbol_rate;
        let Baseband { y, rate: fs1 } = self.baseband(band);
        let e: Vec<f64> = y.iter().map(|v| v.norm_sqr()).collect();
        let mean = e.iter().sum::<f64>() / e.len().max(1) as f64;
        if mean <= 0.0 {
            return RateLine::default();
        }
        // Expected line moved to 0 Hz, boxcar-decimated to >= Rs / 2.
        let d = ((fs1 / (0.5 * rs)).floor() as usize).max(1);
        let fs2 = fs1 / d as f64;
        let w = -2.0 * PI * rs / fs1;
        let l2 = e.len() / d;
        let n2 = (PAD * l2).max(2).next_power_of_two();
        let mut z = vec![Complex64::new(0.0, 0.0); n2];
        for (i, zi) in z.iter_mut().enumerate().take(l2) {
            let mut acc = Complex64::new(0.0, 0.0);
            for j in i * d..(i + 1) * d {
                acc += Complex64::from_polar(e[j] - mean, w * j as f64);
            }
            *zi = acc;
        }
        get_or_build_plans(n2).forward.process(&mut z);
        let bin2 = fs2 / n2 as f64;
        let idx = |f: f64| (f / bin2).round().rem_euclid(n2 as f64) as usize;
        let pow = |k: usize| z[k].norm_sqr();
        // Line: a received period T (1 + sfo) puts it at Rs / (1 + sfo).
        let reach = ((rs * max_sfo / bin2).ceil() as isize).max(1);
        let (mut best, mut best_k) = (-1.0, 0isize);
        for k in -reach..=reach {
            let p = pow(k.rem_euclid(n2 as isize) as usize);
            if p > best {
                best = p;
                best_k = k;
            }
        }
        // Reference cells, one per natural bin, either side.
        let mut refs: Vec<f64> = Vec::new();
        let step = PAD as f64 * bin2;
        let mut f = REF_LO * rs;
        while f <= REF_HI * rs {
            refs.push(pow(idx(f)));
            refs.push(pow(idx(-f)));
            f += step;
        }
        let mid = refs.len() / 2;
        let (_, med, _) = refs.select_nth_unstable_by(mid, f64::total_cmp);
        let med = *med;
        if med <= 0.0 {
            return RateLine::default();
        }
        let at = |k: isize| pow(k.rem_euclid(n2 as isize) as usize).sqrt();
        let frac = parabolic_peak(at(best_k - 1), at(best_k), at(best_k + 1));
        let f_line = (best_k as f64 + frac) * bin2;
        // Clock phase: the line component, read at its own frequency.
        let w_line = 2.0 * PI * (rs + f_line) / fs1;
        let x: Complex64 = e
            .iter()
            .enumerate()
            .map(|(j, &v)| Complex64::from_polar(v - mean, -w_line * j as f64))
            .sum();
        let period = 1.0 / (rs + f_line);
        let clock_s = (-x.arg() / w_line / fs1).rem_euclid(period);
        RateLine {
            ratio: best / med,
            sfo: rs / (rs + f_line) - 1.0,
            clock_s,
        }
    }
}

/// Root-raised-cosine amplitude response at `f` Hz from the band centre
/// (1 in the flat part).
fn rrc_amplitude(f: f64, rs: f64, beta: f64) -> f64 {
    let x = f.abs() / rs;
    let (lo, hi) = ((1.0 - beta) / 2.0, (1.0 + beta) / 2.0);
    if x <= lo {
        1.0
    } else if x >= hi {
        0.0
    } else {
        (PI / (2.0 * beta) * (x - lo)).cos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::farrow::interp;
    use crate::rrc::rrc_taps;

    /// xorshift64* in [0, 1).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let (u, v) = (self.next().max(1e-300), self.next());
            (-2.0 * u.ln()).sqrt() * (2.0 * PI * v).cos()
        }
    }

    /// `secs` of QPSK at `rs` Bd (RRC beta), carrier `fc + cfo`, clock
    /// offset `sfo` (received period T (1 + sfo)), AWGN at `snr_db` in the
    /// occupied band.
    fn signal(
        rs: f64,
        beta: f64,
        fc: f64,
        cfo: f64,
        sfo: f64,
        snr_db: f64,
        secs: f64,
        seed: u64,
    ) -> Vec<f32> {
        let fs = AUDIO_RATE as f64;
        let sps = (fs / rs) as usize;
        let mut rng = Rng(seed);
        let n_sym = (secs * rs) as usize;
        let taps = rrc_taps(beta, 10, sps);
        let mut i_up = vec![0.0f64; n_sym * sps + taps.len()];
        let mut q_up = i_up.clone();
        for k in 0..n_sym {
            let q = (rng.next() * 4.0) as usize;
            let a = PI / 4.0 + q as f64 * PI / 2.0;
            for (t, &h) in taps.iter().enumerate() {
                i_up[k * sps + t] += a.cos() * h;
                q_up[k * sps + t] += a.sin() * h;
            }
        }
        let tx: Vec<f32> = (0..i_up.len())
            .map(|t| {
                let ph = 2.0 * PI * (fc + cfo) * t as f64 / fs;
                (i_up[t] * ph.cos() - q_up[t] * ph.sin()) as f32
            })
            .collect();
        // Received sample t is transmitted sample t / (1 + sfo).
        let rx: Vec<f32> = (0..((tx.len() - 4) as f64 * (1.0 + sfo)) as usize)
            .map(|t| interp(&tx, 1.0 + t as f64 / (1.0 + sfo)))
            .collect();
        let p = rx.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / rx.len() as f64;
        let bw = rs * (1.0 + beta);
        let sd = (p / 10f64.powf(snr_db / 10.0) * fs / (2.0 * bw)).sqrt();
        rx.iter().map(|&x| x + (sd * rng.gauss()) as f32).collect()
    }

    const BAND: RateBand = RateBand {
        center_hz: 1450.0,
        symbol_rate: 2000.0,
        beta: 0.15,
    };

    #[test]
    fn line_gives_the_clock_offset_whatever_the_carrier() {
        for (cfo, sfo) in [(0.0, 0.0), (-280.0, 150e-6), (230.0, -190e-6)] {
            let x = signal(2000.0, 0.15, 1450.0, cfo, sfo, 6.0, 10.0, 7);
            let band = RateBand {
                center_hz: 1450.0 + cfo,
                ..BAND
            };
            let l = WindowSpectrum::new(&x).rate_line(&band, 250e-6);
            assert!(l.ratio > 100.0, "cfo {cfo}: ratio {}", l.ratio);
            assert!(
                (l.sfo - sfo).abs() < 3e-6,
                "cfo {cfo}: sfo {} ppm, want {} ppm",
                l.sfo * 1e6,
                sfo * 1e6
            );
        }
    }

    #[test]
    fn line_gives_the_clock_phase() {
        let fs = AUDIO_RATE as f64;
        for (rs, sfo, snr) in [
            (2000.0, 0.0, 6.0),
            (2000.0, 150e-6, 3.0),
            (1000.0, -120e-6, 6.0),
        ] {
            let x = signal(rs, 0.2, 1450.0, 37.0, sfo, snr, 7.0, 21);
            let band = RateBand {
                center_hz: 1487.0,
                symbol_rate: rs,
                beta: 0.2,
            };
            let l = WindowSpectrum::new(&x).rate_line(&band, 250e-6);
            // Symbol k is centred on transmitted sample k sps + 5 sps (RRC
            // span 10), received at (that - 1) (1 + sfo).
            let sps = fs / rs;
            let period = sps * (1.0 + sfo);
            let want = ((5.0 * sps - 1.0) * (1.0 + sfo)).rem_euclid(period);
            let got = l.clock_s * fs;
            let err = (got - want + period / 2.0).rem_euclid(period) - period / 2.0;
            assert!(
                err.abs() < 0.03 * sps,
                "{rs} Bd sfo {sfo}: clock {got:.2}, want {want:.2}"
            );
        }
    }

    #[test]
    fn line_at_every_rate() {
        for (rs, beta) in [(500.0, 0.2), (1000.0, 0.2), (1500.0, 0.2)] {
            let x = signal(rs, beta, 1450.0, 0.0, 80e-6, 6.0, 10.0, 11);
            let band = RateBand {
                center_hz: 1450.0,
                symbol_rate: rs,
                beta,
            };
            let l = WindowSpectrum::new(&x).rate_line(&band, 250e-6);
            assert!(l.ratio > 100.0, "{rs} Bd: ratio {}", l.ratio);
            assert!(
                (l.sfo - 80e-6).abs() < 5e-6,
                "{rs} Bd: sfo {} ppm",
                l.sfo * 1e6
            );
        }
    }

    #[test]
    fn no_line_in_noise_or_at_another_rate() {
        let mut rng = Rng(3);
        let noise: Vec<f32> = (0..480_000).map(|_| rng.gauss() as f32).collect();
        let l = WindowSpectrum::new(&noise).rate_line(&BAND, 250e-6);
        assert!(l.ratio < 40.0, "noise: {}", l.ratio);
        let x = signal(2000.0, 0.15, 1450.0, 0.0, 0.0, 10.0, 10.0, 9);
        for rs in [500.0, 1000.0, 1500.0] {
            let band = RateBand {
                center_hz: 1450.0,
                symbol_rate: rs,
                beta: 0.2,
            };
            let l = WindowSpectrum::new(&x).rate_line(&band, 250e-6);
            assert!(l.ratio < 40.0, "{rs} Bd on a 2000 Bd signal: {}", l.ratio);
        }
    }

    #[test]
    fn silent_window_has_no_line() {
        let l = WindowSpectrum::new(&vec![0.0; 48_000]).rate_line(&BAND, 250e-6);
        assert_eq!(l, RateLine::default());
    }

    #[test]
    fn analytic_signal_of_a_tone() {
        let f = 1234.5;
        let x: Vec<f32> = (0..9_000)
            .map(|i| (2.0 * PI * f * i as f64 / AUDIO_RATE as f64).cos() as f32)
            .collect();
        let a = WindowSpectrum::new(&x).analytic();
        assert_eq!(a.len(), x.len());
        // Away from the window edges: unit magnitude, real part = x.
        for i in 2_000..7_000 {
            assert!((a[i].norm() - 1.0).abs() < 2e-2, "{i}: {}", a[i].norm());
            assert!((a[i].re - x[i] as f64).abs() < 2e-2);
        }
    }

    #[test]
    fn rrc_amplitude_shape() {
        assert_eq!(rrc_amplitude(0.0, 2000.0, 0.2), 1.0);
        assert_eq!(rrc_amplitude(1300.0, 2000.0, 0.2), 0.0);
        // Half power at the Nyquist frequency Rs / 2.
        assert!((rrc_amplitude(1000.0, 2000.0, 0.2).powi(2) - 0.5).abs() < 1e-12);
    }
}

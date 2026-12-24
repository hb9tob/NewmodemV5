//! Carrier-frequency-offset (CFO) estimation from the occupied band shape.
//!
//! [`estimate_coarse_cfo`] is a frequency-domain band-power matched filter:
//! it cross-correlates a Welch PSD of the received window against the
//! raised-cosine power template of the expected band ([`CfoBand`]) and reports
//! the offset of the best-fitting centre, to within a few Hz. Integrating over
//! the whole band (hundreds of FFT bins) makes it robust to narrow QRM. The
//! caller resolves the fine offset with its own matched filter.
//! [`frequency_shift`] moves a real passband signal in frequency (analytic
//! signal, never mirrored).
//!
//! For the FM channel family the expected offset is 0 Hz; [`snap_deadband`]
//! turns estimator jitter around 0 into an exact 0.0.
//!
//! Pure DSP: no I/O and no state.

use std::f64::consts::PI;

use crate::demodulator::get_or_build_plans;
use crate::types::{Complex64, AUDIO_RATE};

/// Below this magnitude an estimated offset is treated as zero: above the
/// residual jitter of the estimators on a clean signal, so a CFO-free signal
/// snaps to an exact 0.0 and every downstream stage takes its no-op path.
pub const CFO_DEADBAND_HZ: f64 = 1.5;

/// FFT size for the coarse spectral estimate. 16384 @ 48 kHz → ~2.93 Hz/bin,
/// finer than the matched-filter main lobe (±5.86 Hz), and parabolic
/// interpolation on the band-power curve refines below the bin.
pub const COARSE_FFT_SIZE: usize = 16384;

/// Snap an estimated offset to exactly 0.0 inside the deadband (see
/// [`CFO_DEADBAND_HZ`]). Keeps the no-op-at-0 contract a single decision.
#[inline]
pub fn snap_deadband(cfo_hz: f64) -> f64 {
    if cfo_hz.abs() < CFO_DEADBAND_HZ {
        0.0
    } else {
        cfo_hz
    }
}

/// Spectral signature of the occupied modem band, derived from a profile.
/// The coarse estimator cross-correlates the measured PSD against the expected
/// raised-cosine power-spectrum template of this band (built from `symbol_rate`
/// and `beta`) over `center_hz ± search_radius_hz` and reports the offset of
/// the best-fitting centre. The template's sloped roll-off edges localise the
/// peak even though the band is ~flat-topped, and out-of-band interferers get
/// near-zero template weight.
#[derive(Clone, Copy, Debug)]
pub struct CfoBand {
    /// Nominal carrier centre (Hz).
    pub center_hz: f64,
    /// Symbol rate (Bd) — sets the occupied bandwidth.
    pub symbol_rate: f64,
    /// RRC roll-off factor.
    pub beta: f64,
    /// Search radius each side of `center_hz` (Hz).
    pub search_radius_hz: f64,
}

impl CfoBand {
    /// Band of an RRC-shaped signal centred on `center_hz`, searched over
    /// `search_radius_hz` each side (the caller's carrier policy).
    pub fn new(center_hz: f64, symbol_rate: f64, beta: f64, search_radius_hz: f64) -> Self {
        CfoBand {
            center_hz,
            symbol_rate,
            beta,
            search_radius_hz,
        }
    }

    /// Half the occupied RRC bandwidth, `(1+beta)·Rs / 2` (Hz).
    pub fn half_bw_hz(&self) -> f64 {
        (1.0 + self.beta) * self.symbol_rate / 2.0
    }

    /// Raised-cosine **power** response at frequency offset `f` (Hz) from the
    /// band centre — the expected shape of the received PSD before the matched
    /// filter (TX RRC pulse-shaping → power ∝ |RRC|² = raised cosine). Unity in
    /// the flat passband, cosine roll-off across the transition, zero beyond.
    fn rc_power(&self, f: f64) -> f64 {
        let f = f.abs();
        let edge_in = (1.0 - self.beta) * self.symbol_rate / 2.0;
        let edge_out = (1.0 + self.beta) * self.symbol_rate / 2.0;
        if f <= edge_in {
            1.0
        } else if f <= edge_out && self.beta > 0.0 {
            0.5 * (1.0 + (PI / (self.beta * self.symbol_rate) * (f - edge_in)).cos())
        } else {
            0.0
        }
    }
}

/// Estimate the coarse carrier offset (Hz) of the modem signal in `window`
/// (real passband audio at [`AUDIO_RATE`]) relative to `band.center_hz`. A
/// positive result means the signal sits **above** the nominal centre.
///
/// Method: average the Hann-windowed periodograms (Welch) of the whole
/// `window`, subtract a global noise floor, then cross-correlate the PSD with
/// the band's raised-cosine power template (see [`CfoBand::rc_power`]) over the
/// search range. The correlation peak — refined by parabolic interpolation —
/// gives the band centre; subtract the nominal centre for the offset. The
/// caller is expected to [`snap_deadband`] the result.
///
/// Returns `0.0` if `window` is too short to analyse.
pub fn estimate_coarse_cfo(window: &[f32], band: &CfoBand) -> f64 {
    match coarse_psd(window) {
        Some(psd) => estimate_coarse_cfo_from_psd(&psd, band),
        None => 0.0,
    }
}

/// Compute the noise-floor-subtracted positive-half PSD used by the coarse
/// estimator. Band-independent (depends only on `window` and the fixed FFT
/// size), so a caller scanning several bands over the same window should
/// compute it once and feed it to [`estimate_coarse_cfo_from_psd`] per band. Returns `None` if `window` is
/// too short to trust.
pub fn coarse_psd(window: &[f32]) -> Option<Vec<f64>> {
    let n = COARSE_FFT_SIZE;
    if window.len() < n / 4 {
        return None;
    }
    let mut psd = welch_psd(window, n);
    let half = n / 2;
    psd.truncate(half); // only the positive half is relevant (the band is a real passband signal)
                        // Subtract a robust global noise floor (median of the positive half) so the
                        // out-of-band noise plateau doesn't bias the correlation; clamp at 0.
    let floor = median(&psd);
    for p in &mut psd {
        *p = (*p - floor).max(0.0);
    }
    Some(psd)
}

/// Fraction of the floor-subtracted residual power that falls inside the band's
/// occupied region (over the search range). ≈ 1 when a modem signal occupies
/// the band, ≈ band-width/spectrum-width (small) for idle noise: a
/// scale-invariant statistic the caller compares against the same ratio on
/// noise-only windows. From a precomputed [`coarse_psd`].
pub fn band_signal_ratio(psd: &[f64], band: &CfoBand) -> f64 {
    let n = COARSE_FFT_SIZE;
    let bin_hz = AUDIO_RATE as f64 / n as f64;
    let half = psd.len();
    let edge = band.half_bw_hz() + band.search_radius_hz;
    let lo = ((band.center_hz - edge) / bin_hz).floor().max(0.0) as usize;
    let hi = (((band.center_hz + edge) / bin_hz).ceil() as usize).min(half);
    let total: f64 = psd.iter().sum();
    if total <= 0.0 {
        return 0.0;
    }
    let in_band: f64 = psd[lo..hi].iter().sum();
    in_band / total
}

/// Coarse offset (Hz) from a precomputed [`coarse_psd`] (positive half, floor
/// subtracted). See [`estimate_coarse_cfo`] for the method.
pub fn estimate_coarse_cfo_from_psd(psd: &[f64], band: &CfoBand) -> f64 {
    let n = COARSE_FFT_SIZE;
    let bin_hz = AUDIO_RATE as f64 / n as f64;

    // Raised-cosine power template, sampled at bin spacing, ±edge_out around 0.
    let edge_out = band.half_bw_hz();
    let tmpl_half = (edge_out / bin_hz).ceil() as isize;
    let tmpl: Vec<f64> = (-tmpl_half..=tmpl_half)
        .map(|b| band.rc_power(b as f64 * bin_hz))
        .collect();

    // A centre under Rs / 2 would put the band below 0 Hz.
    let lowest = band.center_hz - band.search_radius_hz;
    let lo_center = (lowest.max(band.symbol_rate / 2.0) / bin_hz).floor() as isize;
    let hi_center = ((band.center_hz + band.search_radius_hz) / bin_hz).ceil() as isize;
    if hi_center < lo_center || psd.iter().all(|&p| p <= 0.0) {
        return 0.0;
    }

    let first = lo_center - tmpl_half;
    let n_centers = (hi_center - lo_center + 1) as usize;
    let span: Vec<f64> = (first..first + (n_centers + tmpl.len() - 1) as isize)
        .map(|b| usize::try_from(b).ok().and_then(|b| psd.get(b)))
        .map(|p| p.copied().unwrap_or(0.0))
        .collect();
    let corr = sliding_correlation(&span, &tmpl);
    let best = (0..n_centers)
        .max_by(|&i, &j| corr[i].total_cmp(&corr[j]))
        .unwrap_or(0);
    let best_bin = lo_center + best as isize;

    // Parabolic interpolation on the correlation curve for sub-bin resolution
    // (only when the peak is interior to the search range).
    let mut frac = 0.0f64;
    if best > 0 && best + 1 < n_centers {
        let (pm, p0, pp) = (corr[best - 1], corr[best], corr[best + 1]);
        let denom = pm - 2.0 * p0 + pp;
        if denom.abs() > f64::EPSILON {
            frac = (0.5 * (pm - pp) / denom).clamp(-0.5, 0.5);
        }
    }

    let best_center_hz = (best_bin as f64 + frac) * bin_hz;
    best_center_hz - band.center_hz
}

/// `sum_j x[i + j] t[j]` for every `i` where `t` lies inside `x`, by FFT: the
/// cost hardly depends on the number of positions.
fn sliding_correlation(x: &[f64], t: &[f64]) -> Vec<f64> {
    let n = x.len().next_power_of_two();
    let plans = get_or_build_plans(n);
    let spectrum = |v: &[f64]| {
        let mut b: Vec<Complex64> = v.iter().map(|&v| Complex64::new(v, 0.0)).collect();
        b.resize(n, Complex64::new(0.0, 0.0));
        plans.forward.process(&mut b);
        b
    };
    let mut prod = spectrum(x);
    for (a, b) in prod.iter_mut().zip(spectrum(t)) {
        *a *= b.conj() / n as f64;
    }
    plans.inverse.process(&mut prod);
    prod[..=x.len() - t.len()].iter().map(|c| c.re).collect()
}

/// `x` (real passband at [`AUDIO_RATE`]) moved up by `shift_hz` (down when
/// negative): the real part of its analytic signal times
/// `exp(j 2 pi shift_hz n / fs)`. The spectrum is shifted, never mirrored;
/// what a negative shift pushes below 0 Hz is lost. The analytic signal is
/// formed over a zero-padded FFT of twice the length, so the ends of `x`
/// do not wrap into each other.
pub fn frequency_shift(x: &[f32], shift_hz: f64) -> Vec<f32> {
    if x.is_empty() {
        return Vec::new();
    }
    let n = (2 * x.len()).next_power_of_two();
    let plans = get_or_build_plans(n);
    let mut buf: Vec<Complex64> = x.iter().map(|&v| Complex64::new(v as f64, 0.0)).collect();
    buf.resize(n, Complex64::new(0.0, 0.0));
    plans.forward.process(&mut buf);
    // Analytic spectrum: positive frequencies doubled, DC and Nyquist once,
    // negative frequencies removed; 1/n for the inverse transform.
    let inv_n = 1.0 / n as f64;
    for (k, c) in buf.iter_mut().enumerate() {
        let g = if k == 0 || k == n / 2 {
            inv_n
        } else if k < n / 2 {
            2.0 * inv_n
        } else {
            0.0
        };
        *c *= g;
    }
    plans.inverse.process(&mut buf);
    let w = 2.0 * PI * shift_hz / AUDIO_RATE as f64;
    for (i, a) in buf.iter_mut().enumerate().take(x.len()) {
        *a *= Complex64::from_polar(1.0, w * i as f64);
    }
    for a in buf.iter_mut().skip(x.len()) {
        *a = Complex64::new(0.0, 0.0);
    }
    // Drop what the shift moved below 0 Hz (it would fold back into the
    // real part): Re{y+} has the spectrum Y[k] / 2 for 0 < k < n/2, its
    // conjugate mirror, and Re Y at DC and Nyquist.
    plans.forward.process(&mut buf);
    let half = n / 2;
    buf[0] = Complex64::new(buf[0].re, 0.0);
    buf[half] = Complex64::new(buf[half].re, 0.0);
    for k in 1..half {
        let c = buf[k] * 0.5;
        buf[k] = c;
        buf[n - k] = c.conj();
    }
    plans.inverse.process(&mut buf);
    buf[..x.len()]
        .iter()
        .map(|a| (a.re * inv_n) as f32)
        .collect()
}

/// Median of a slice (clones + sorts a working copy). Used for the noise-floor
/// estimate; called once per acquisition scan, so the allocation is fine.
fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let m = s.len() / 2;
    if s.len().is_multiple_of(2) {
        0.5 * (s[m - 1] + s[m])
    } else {
        s[m]
    }
}

/// Welch power spectral density: average the squared-magnitude spectra of
/// every Hann-windowed, 50%-overlapped segment of `window` (the last one
/// ends at the tail), so a signal anywhere in the window counts. Returns
/// `nfft` bins.
fn welch_psd(window: &[f32], nfft: usize) -> Vec<f64> {
    let plans = get_or_build_plans(nfft);
    let hann: Vec<f64> = (0..nfft)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / nfft as f64).cos())
        .collect();

    let avail = window.len();
    let hop = nfft / 2;

    let mut psd = vec![0.0f64; nfft];
    let mut nseg = 0usize;
    let mut buf = vec![Complex64::new(0.0, 0.0); nfft];

    for s in 0.. {
        // Segment ends `s*hop` samples before the tail.
        let end = avail.saturating_sub(s * hop);
        if end < nfft {
            break;
        }
        let start = end - nfft;
        for (i, b) in buf.iter_mut().enumerate() {
            *b = Complex64::new(window[start + i] as f64 * hann[i], 0.0);
        }
        plans.forward.process(&mut buf);
        for (p, c) in psd.iter_mut().zip(buf.iter()) {
            *p += c.norm_sqr();
        }
        nseg += 1;
    }

    if nseg == 0 {
        // Window shorter than nfft: a single zero-padded segment from the tail.
        let take = avail.min(nfft);
        let start = avail - take;
        for (i, b) in buf.iter_mut().enumerate() {
            let v = if i < take {
                window[start + i] as f64 * hann[i]
            } else {
                0.0
            };
            *b = Complex64::new(v, 0.0);
        }
        plans.forward.process(&mut buf);
        for (p, c) in psd.iter_mut().zip(buf.iter()) {
            *p += c.norm_sqr();
        }
        nseg = 1;
    }

    let inv = 1.0 / nseg as f64;
    for p in &mut psd {
        *p *= inv;
    }
    psd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_correlation_is_the_direct_sum() {
        for (nx, nt) in [(1600, 205), (1024, 1024), (300, 1)] {
            let v = |i: usize, k: f64| ((i as f64 * k).sin() + 1.0) * 1e3;
            let x: Vec<f64> = (0..nx).map(|i| v(i, 1.7)).collect();
            let t: Vec<f64> = (0..nt).map(|i| v(i, 0.9)).collect();
            let got = sliding_correlation(&x, &t);
            assert_eq!(got.len(), nx - nt + 1);
            for (i, g) in got.iter().enumerate() {
                let want: f64 = t.iter().zip(&x[i..]).map(|(a, b)| a * b).sum();
                assert!((g - want).abs() <= 1e-9 * want.abs(), "{i}: {g} {want}");
            }
        }
    }

    fn test_band() -> CfoBand {
        // Rs=1500, beta=0.20 → occupied ≈ 1800 Hz.
        CfoBand::new(1400.0, 1500.0, 0.20, 250.0)
    }

    /// A deterministic LCG so the tests stay reproducible without rand and
    /// without the forbidden Math.random/Date entropy.
    struct Lcg(u64);
    impl Lcg {
        fn next_f64(&mut self) -> f64 {
            // xorshift*-ish; just needs to be uniform-ish in [-1, 1).
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
        }
    }

    /// Build a real passband signal whose PSD follows the band's RRC power
    /// shape, centred at `center+delta`, plus white noise and a narrow QRM
    /// carrier that is strong per-bin (to exercise template rejection) but
    /// in-band. Dense tones (200) with RRC-shaped amplitudes approximate the
    /// continuous raised-cosine power spectrum.
    fn synth_band(band: &CfoBand, delta: f64, n: usize, snr_lin: f64) -> Vec<f32> {
        let mut rng = Lcg(0x1234_5678_9abc_def0);
        let half_bw = band.half_bw_hz();
        let ntone = 200usize;
        let mut phases = vec![0.0f64; ntone];
        let mut amps = vec![0.0f64; ntone];
        for m in 0..ntone {
            phases[m] = rng.next_f64() * PI;
            let f_off = -half_bw + 2.0 * half_bw * m as f64 / (ntone - 1) as f64;
            // amplitude ∝ sqrt(power) so the PSD matches the rc_power template.
            amps[m] = band.rc_power(f_off).sqrt();
        }
        let band_center = band.center_hz + delta;
        let mut out = vec![0.0f32; n];
        for (i, o) in out.iter_mut().enumerate() {
            let t = i as f64 / AUDIO_RATE as f64;
            let mut acc = 0.0f64;
            for m in 0..ntone {
                let f = band_center - half_bw + 2.0 * half_bw * m as f64 / (ntone - 1) as f64;
                acc += amps[m] * (2.0 * PI * f * t + phases[m]).cos();
            }
            // QRM: a single carrier, strong per-bin but a small fraction of the
            // band's total power — the regime template correlation rejects.
            let qrm = 3.0 * (2.0 * PI * (band.center_hz - 200.0) * t).cos();
            let noise = rng.next_f64() / snr_lin.sqrt();
            *o = (acc + qrm + noise) as f32;
        }
        out
    }

    #[test]
    fn coarse_recovers_offset_with_qrm() {
        let band = test_band();
        let n = COARSE_FFT_SIZE * 2;
        for &delta in &[
            -250.0, -200.0, -108.0, -50.0, 0.0, 50.0, 108.0, 200.0, 250.0,
        ] {
            let sig = synth_band(&band, delta, n, 10.0);
            let est = estimate_coarse_cfo(&sig, &band);
            assert!(
                (est - delta).abs() <= 5.0,
                "coarse δ={delta}: est={est:.2} (err {:.2} Hz > 5)",
                est - delta,
            );
        }
    }

    #[test]
    fn coarse_zero_on_centred_signal_snaps_in_deadband() {
        let band = test_band();
        let sig = synth_band(&band, 0.0, COARSE_FFT_SIZE * 2, 20.0);
        let est = estimate_coarse_cfo(&sig, &band);
        assert!(est.abs() <= 5.0, "centred signal coarse est = {est:.2}");
    }

    /// The estimate holds when the signal fills only the head of the
    /// window (the PSD averages the whole window, not its tail).
    #[test]
    fn coarse_sees_a_signal_at_the_head_of_the_window() {
        let band = test_band();
        let n = COARSE_FFT_SIZE * 3;
        let mut sig = synth_band(&band, 120.0, n, 10.0);
        let mut rng = Lcg(99);
        for v in sig.iter_mut().skip(n / 2) {
            *v = (0.1 * rng.next_f64()) as f32;
        }
        let est = estimate_coarse_cfo(&sig, &band);
        assert!((est - 120.0).abs() <= 5.0, "est {est:.2}");
    }

    /// A tone moves by the shift, with no mirror image; a shift below 0 Hz
    /// loses the tone.
    #[test]
    fn frequency_shift_moves_without_mirror() {
        let n = 48_000;
        let f0 = 1000.0;
        let x: Vec<f32> = (0..n)
            .map(|i| (2.0 * PI * f0 * i as f64 / AUDIO_RATE as f64).cos() as f32)
            .collect();
        let tone = |y: &[f32], f: f64| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, &v) in y.iter().enumerate().take(40_000).skip(4_000) {
                let a = 2.0 * PI * f * i as f64 / AUDIO_RATE as f64;
                re += v as f64 * a.cos();
                im += v as f64 * a.sin();
            }
            (re * re + im * im).sqrt() / 36_000.0
        };
        for df in [-280.0, 0.37, 150.0] {
            let y = frequency_shift(&x, df);
            assert!((tone(&y, f0 + df) - 0.5).abs() < 1e-3, "df {df}");
            if df.abs() > 10.0 {
                assert!(tone(&y, f0 - df) < 1e-3, "df {df}: mirror");
            }
        }
        let y = frequency_shift(&x, -1200.0);
        let p: f64 = y[4_000..40_000]
            .iter()
            .map(|&v| (v as f64).powi(2))
            .sum::<f64>()
            / 36_000.0;
        assert!(p < 1e-3, "tone pushed below 0 Hz kept: power {p}");
    }

    #[test]
    fn deadband_snaps_small_offsets() {
        assert_eq!(snap_deadband(0.0), 0.0);
        assert_eq!(snap_deadband(1.0), 0.0);
        assert_eq!(snap_deadband(-1.49), 0.0);
        assert_eq!(snap_deadband(2.0), 2.0);
        assert_eq!(snap_deadband(-108.0), -108.0);
    }
}

//! SNR per frequency of a received signal whose transmitted version is
//! known, by Welch cross-spectra.
//!
//! Over `M` windows, the part of the received spectrum `Y` that a linear
//! channel explains from the reference `X` is `|<Y X*>|^2 / <|X|^2>`; the
//! rest is noise, non-linear products included. The share explained by
//! chance, `1 / M`, is taken out.

use std::f64::consts::PI;

use rustfft::FftPlanner;

use crate::types::Complex64;

/// SNR (linear, 0 at least) at the bins `0..=n_fft / 2` of `received`
/// against `reference`, both sampled at the same instants. Hann windows of
/// `n_fft` samples, half overlapped: `n_fft` must be much longer than the
/// channel response and than the misalignment of the two signals. Panics
/// if fewer than two windows fit.
pub fn coherent_snr(received: &[f32], reference: &[f32], n_fft: usize) -> Vec<f64> {
    let len = received.len().min(reference.len());
    let hop = n_fft / 2;
    let count = (len + hop).saturating_sub(n_fft) / hop;
    assert!(count >= 2, "signal too short for {n_fft}-sample windows");
    // Independent windows: neighbours overlapped by half share 1/36 of
    // their power statistics.
    let m = count as f64 / (1.0 + 2.0 * (1.0 - 1.0 / count as f64) / 36.0);

    let hann: Vec<f64> = (0..n_fft)
        .map(|i| (PI * (i as f64 + 0.5) / n_fft as f64).sin().powi(2))
        .collect();
    let fft = FftPlanner::<f64>::new().plan_fft_forward(n_fft);
    let bins = n_fft / 2 + 1;
    let (mut yy, mut xx) = (vec![0.0; bins], vec![0.0; bins]);
    let mut yx = vec![Complex64::new(0.0, 0.0); bins];
    for w in 0..count {
        let a = w * hop;
        // Two real signals in one complex transform.
        let mut z: Vec<Complex64> = (0..n_fft)
            .map(|i| Complex64::new(received[a + i] as f64, reference[a + i] as f64) * hann[i])
            .collect();
        fft.process(&mut z);
        for k in 0..bins {
            let (p, q) = (z[k], z[(n_fft - k) % n_fft].conj());
            let y = (p + q) / 2.0;
            let x = (p - q) / Complex64::new(0.0, 2.0);
            yy[k] += y.norm_sqr();
            xx[k] += x.norm_sqr();
            yx[k] += y * x.conj();
        }
    }
    (0..bins)
        .map(|k| {
            let explained = yx[k].norm_sqr() / (xx[k] * yy[k]).max(f64::MIN_POSITIVE);
            let noise = ((1.0 - explained) * m / (m - 1.0)).max(1e-9);
            ((1.0 - noise) / noise).max(0.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::awgn;

    fn mean(v: &[f64]) -> f64 {
        v.iter().sum::<f64>() / v.len() as f64
    }

    #[test]
    fn recovers_the_snr_and_ignores_gain_and_delay() {
        let x = awgn(1.0, 0.1, 1);
        let n = awgn(1.0, 0.1, 2);
        for snr_db in [0.0, 10.0, 20.0] {
            let k = 10f32.powf(-snr_db / 20.0);
            let y: Vec<f32> = (0..x.len())
                .map(|i| 0.3 * (x[i.saturating_sub(5)] + k * n[i]))
                .collect();
            // Mean of the noise share: unbiased, unlike that of the SNR.
            let s = coherent_snr(&y, &x, 1024);
            let share = mean(
                &s[1..512]
                    .iter()
                    .map(|v| 1.0 / (1.0 + v))
                    .collect::<Vec<_>>(),
            );
            let got = 10.0 * (1.0 / share - 1.0).log10();
            assert!((got - snr_db as f64).abs() < 0.5, "{snr_db}: {got}");
        }
    }

    #[test]
    fn unrelated_signals_have_no_snr() {
        let s = coherent_snr(&awgn(0.5, 0.1, 3), &awgn(0.5, 0.1, 4), 1024);
        assert!(mean(&s) < 0.05, "{}", mean(&s));
    }

    #[test]
    fn clipping_counts_as_noise() {
        let x = awgn(1.0, 0.1, 5);
        let y: Vec<f32> = x.iter().map(|v| v.clamp(-0.1, 0.1)).collect();
        let s = coherent_snr(&y, &x, 1024);
        let db = 10.0 * mean(&s[1..512]).log10();
        assert!((3.0..20.0).contains(&db), "{db}");
    }
}

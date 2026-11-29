//! Modulator: symbols → upsample → RRC → passband.
//!
//! Shapes symbols with an RRC pulse at an integer samples-per-symbol and
//! upconverts them to a real audio passband at 48 kHz.

use std::f64::consts::PI;

use crate::types::{Complex64, AUDIO_RATE};

/// Modulate complex symbols to passband audio samples, peak-normalised to
/// `peak` (linear full-scale fraction, e.g. 0.398 for -8 dBFS): the
/// waveform of [`shape_passband`] scaled so that its largest sample has
/// magnitude `peak`.
///
/// Returns real-valued passband samples at `AUDIO_RATE`.
pub fn modulate(
    symbols: &[Complex64],
    _sps: usize,
    pitch: usize,
    taps: &[f64],
    center_freq_hz: f64,
    peak: f32,
) -> Vec<f32> {
    let mut passband = shape_passband(symbols, pitch, taps, center_freq_hz);
    let max_abs = passband.iter().map(|&x| x.abs()).fold(0.0f32, f32::max);
    if max_abs > 0.0 {
        let scale = peak / max_abs;
        for s in &mut passband {
            *s *= scale;
        }
    }
    passband
}

/// Pulse-shape and upconvert complex symbols to real passband samples,
/// without any level normalisation (the waveform is linear in `symbols`:
/// the sum of the shapes of two symbol vectors is the shape of their sum).
///
/// Pipeline:
/// 1. Polyphase-shape: each symbol scatters its contribution across
///    `taps.len()` samples starting at index `k * pitch`. Mathematically
///    equivalent to upsample-then-convolve, but skips the `pitch-1` zero
///    multiplications per symbol.
/// 2. Upmix to `center_freq_hz` via an incremental oscillator (one complex
///    multiply per sample instead of a fresh sin/cos); the carrier phase is
///    0 at output sample 0.
///
/// Output length `(symbols.len() - 1) * pitch + taps.len()`; symbol `k` is
/// centred at sample `k * pitch + (taps.len() - 1) / 2`.
pub fn shape_passband(
    symbols: &[Complex64],
    pitch: usize,
    taps: &[f64],
    center_freq_hz: f64,
) -> Vec<f32> {
    if symbols.is_empty() {
        return Vec::new();
    }

    let total_len = (symbols.len() - 1) * pitch + taps.len();

    let mut baseband = vec![Complex64::new(0.0, 0.0); total_len];
    for (k, &sym) in symbols.iter().enumerate() {
        if sym == Complex64::new(0.0, 0.0) {
            continue;
        }
        let base = k * pitch;
        for (t, &tap) in taps.iter().enumerate() {
            baseband[base + t] += sym * tap;
        }
    }

    // Re(baseband * exp(j * 2 pi * fc * t)), incremental oscillator.
    let phase_inc = 2.0 * PI * center_freq_hz / AUDIO_RATE as f64;
    let step = Complex64::new(phase_inc.cos(), phase_inc.sin());
    let mut carrier = Complex64::new(1.0, 0.0);
    let mut passband: Vec<f32> = Vec::with_capacity(baseband.len());
    for &bb in &baseband {
        passband.push((bb * carrier).re as f32);
        carrier *= step;
    }
    passband
}

/// Generate a CW tone with 10 ms raised edges.
pub fn tone(freq_hz: f64, duration_s: f64, amplitude: f32) -> Vec<f32> {
    let n = (duration_s * AUDIO_RATE as f64) as usize;
    let mut out = Vec::with_capacity(n);
    let fade = (0.01 * AUDIO_RATE as f64) as usize; // 10ms fade

    for i in 0..n {
        let phase = 2.0 * PI * freq_hz * i as f64 / AUDIO_RATE as f64;
        let mut env = 1.0f32;
        if i < fade {
            env = i as f32 / fade as f32;
        } else if i >= n - fade {
            env = (n - 1 - i) as f32 / fade as f32;
        }
        out.push(amplitude * env * phase.sin() as f32);
    }

    out
}

/// Generate silence.
pub fn silence(duration_s: f64) -> Vec<f32> {
    vec![0.0f32; (duration_s * AUDIO_RATE as f64) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrc::{check_integer_constraints, rrc_taps};
    const DATA_CENTER_HZ: f64 = 1100.0;
    const TEST_PEAK: f32 = 0.9;

    #[test]
    fn modulate_single_symbol() {
        let (sps, pitch) = check_integer_constraints(AUDIO_RATE, 1500.0, 1.0).unwrap();
        let taps = rrc_taps(0.25, 12, sps);
        let symbols = vec![Complex64::new(1.0, 0.0)];
        let out = modulate(&symbols, sps, pitch, &taps, DATA_CENTER_HZ, TEST_PEAK);
        assert!(!out.is_empty());
        let peak = out.iter().map(|&x| x.abs()).fold(0.0f32, f32::max);
        assert!((peak - TEST_PEAK).abs() < 0.01);
    }

    #[test]
    fn modulate_output_length() {
        let (sps, pitch) = check_integer_constraints(AUDIO_RATE, 1500.0, 1.0).unwrap();
        let taps = rrc_taps(0.25, 12, sps);
        let n_sym = 100;
        let symbols: Vec<Complex64> = (0..n_sym).map(|_| Complex64::new(1.0, 0.0)).collect();
        let out = modulate(&symbols, sps, pitch, &taps, DATA_CENTER_HZ, TEST_PEAK);
        let expected = (n_sym - 1) * pitch + taps.len();
        assert_eq!(out.len(), expected);
    }

    #[test]
    fn modulate_ftn() {
        // FTN: tau = 30/32, pitch < sps
        let (sps, pitch) = check_integer_constraints(AUDIO_RATE, 1500.0, 30.0 / 32.0).unwrap();
        assert_eq!(sps, 32);
        assert_eq!(pitch, 30);
        let taps = rrc_taps(0.20, 12, sps);
        let symbols: Vec<Complex64> = (0..50).map(|_| Complex64::new(0.5, 0.5)).collect();
        let out = modulate(&symbols, sps, pitch, &taps, DATA_CENTER_HZ, TEST_PEAK);
        assert!(!out.is_empty());
        let peak = out.iter().map(|&x| x.abs()).fold(0.0f32, f32::max);
        assert!((peak - TEST_PEAK).abs() < 0.01);
    }

    #[test]
    fn shape_is_linear_and_modulate_is_its_normalisation() {
        let taps = rrc_taps(0.20, 12, 32);
        let a: Vec<Complex64> = (0..40)
            .map(|k| Complex64::new((k % 3) as f64 - 1.0, (k % 2) as f64))
            .collect();
        let b: Vec<Complex64> = (0..40)
            .map(|k| Complex64::new(0.5, -((k % 5) as f64)))
            .collect();
        let ab: Vec<Complex64> = a.iter().zip(&b).map(|(x, y)| x + y).collect();
        let (sa, sb, sab) = (
            shape_passband(&a, 32, &taps, DATA_CENTER_HZ),
            shape_passband(&b, 32, &taps, DATA_CENTER_HZ),
            shape_passband(&ab, 32, &taps, DATA_CENTER_HZ),
        );
        for i in 0..sab.len() {
            assert!((sa[i] + sb[i] - sab[i]).abs() < 1e-5);
        }
        let m = modulate(&a, 32, 32, &taps, DATA_CENTER_HZ, TEST_PEAK);
        let max_abs = sa.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        for i in 0..m.len() {
            assert!((m[i] - sa[i] * TEST_PEAK / max_abs).abs() < 1e-6);
        }
    }

    #[test]
    fn silence_length() {
        let s = silence(1.0);
        assert_eq!(s.len(), 48000);
        assert!(s.iter().all(|&x| x == 0.0));
    }

    #[test]
    fn tone_length_and_bounded() {
        let t = tone(1100.0, 0.5, 0.8);
        assert_eq!(t.len(), 24000);
        assert!(t.iter().all(|&x| x.abs() <= 0.81));
    }
}

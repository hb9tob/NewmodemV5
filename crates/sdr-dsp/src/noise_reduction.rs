//! Noise reduction for listening, by spectral over-subtraction.
//!
//! Adapted from `spectral_nr_ff` of gr-anr, as tuned in Langstone-V3 (see
//! NOTICE). The audio is cut into overlapping frames; in each bin the noise
//! is the lowest power seen lately, and the bin is turned down by how little
//! it stands above that noise. What does not move for about a second, a
//! carrier included, counts as noise.
//!
//! Unlike the original, the noise is tracked on a smoothed power. The lowest
//! of raw spectra lies far below the mean of the noise: at the usual setting
//! that removed 3 dB of noise, against 11 dB so, with less harm to speech.

use std::sync::Arc;

use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

/// Rate the frame sizes below are meant for (Hz): frames of 64 ms every
/// 16 ms.
pub const NR_RATE_HZ: u32 = 8_000;

/// Delay of the output on the input, in samples.
pub const NR_DELAY: usize = FFT_LEN;

const FFT_LEN: usize = 512;
const HOP: usize = FFT_LEN / 4;
/// Sum of the squared Hann windows overlapping on a sample.
const OVERLAP_GAIN: f32 = 1.5;
/// Memory of the power the noise is tracked on, per hop (about 45 ms).
const POWER_MEMORY: f32 = 0.7;
/// Memory of the noise estimate while the power is above it, per hop.
const NOISE_MEMORY: f32 = 0.98;
/// Gain left to a bin of pure noise (-37 dB).
const GAIN_FLOOR: f32 = 0.014;
/// Over-subtraction factor at full strength; half of it is the usual value.
const BETA_MAX: f32 = 4.0;

/// Streaming noise reduction, one sample in, one sample out.
pub struct NoiseReduction {
    beta: f32,
    window: Vec<f32>,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    /// The last `FFT_LEN` inputs, oldest first once `filled` wraps.
    input: Vec<f32>,
    /// Overlap-add of the frames; its first hop is complete.
    output: Vec<f32>,
    ready: [f32; HOP],
    filled: usize,
    /// Smoothed power per bin; `None` before the first frame.
    smooth: Option<Vec<f32>>,
    noise: Vec<f32>,
}

impl NoiseReduction {
    /// `strength` from 0 (nothing removed) to 1.
    pub fn new(strength: f32) -> Self {
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(FFT_LEN);
        let inverse = planner.plan_fft_inverse(FFT_LEN);
        let scratch = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len());
        let mut nr = Self {
            beta: 0.0,
            window: (0..FFT_LEN)
                .map(|k| 0.5 - 0.5 * (std::f32::consts::TAU * k as f32 / FFT_LEN as f32).cos())
                .collect(),
            forward,
            inverse,
            scratch: vec![Complex32::new(0.0, 0.0); scratch],
            input: vec![0.0; FFT_LEN],
            output: vec![0.0; FFT_LEN],
            ready: [0.0; HOP],
            filled: 0,
            smooth: None,
            noise: vec![f32::INFINITY; FFT_LEN / 2 + 1],
        };
        nr.set_strength(strength);
        nr
    }

    pub fn set_strength(&mut self, strength: f32) {
        self.beta = BETA_MAX * strength.clamp(0.0, 1.0);
    }

    /// Takes one sample, returns the one of [`NR_DELAY`] samples ago.
    pub fn push(&mut self, x: f32) -> f32 {
        let out = self.ready[self.filled];
        self.input[FFT_LEN - HOP + self.filled] = x;
        self.filled += 1;
        if self.filled == HOP {
            self.filled = 0;
            self.frame();
        }
        out
    }

    fn frame(&mut self) {
        let mut z: Vec<Complex32> = self
            .input
            .iter()
            .zip(&self.window)
            .map(|(&x, &w)| Complex32::new(x * w, 0.0))
            .collect();
        self.forward.process_with_scratch(&mut z, &mut self.scratch);
        let smooth = self
            .smooth
            .get_or_insert_with(|| z[..=FFT_LEN / 2].iter().map(|c| c.norm_sqr()).collect());
        for (k, (noise, smooth)) in self.noise.iter_mut().zip(smooth).enumerate() {
            let power = z[k].norm_sqr();
            *smooth = POWER_MEMORY * *smooth + (1.0 - POWER_MEMORY) * power;
            *noise = if *smooth < *noise {
                *smooth
            } else {
                NOISE_MEMORY * *noise + (1.0 - NOISE_MEMORY) * *smooth
            };
            let gain = if power > 0.0 {
                (1.0 - self.beta * *noise / power).max(GAIN_FLOOR)
            } else {
                GAIN_FLOOR
            };
            z[k] *= gain;
            // The mirror bin of a real signal (none for DC and Nyquist).
            if k > 0 && k < FFT_LEN / 2 {
                z[FFT_LEN - k] *= gain;
            }
        }
        self.inverse.process_with_scratch(&mut z, &mut self.scratch);
        let scale = 1.0 / (FFT_LEN as f32 * OVERLAP_GAIN);
        for ((y, z), w) in self.output.iter_mut().zip(&z).zip(&self.window) {
            *y += z.re * w * scale;
        }
        self.ready.copy_from_slice(&self.output[..HOP]);
        self.output.copy_within(HOP.., 0);
        self.output[FFT_LEN - HOP..].fill(0.0);
        self.input.copy_within(HOP.., 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f32 = NR_RATE_HZ as f32;

    /// Uniform white noise of RMS `rms`.
    fn noise(n: usize, rms: f32) -> Vec<f32> {
        let mut s = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32 - 0.5) * 12f32.sqrt() * rms
            })
            .collect()
    }

    /// Syllables: 250 ms of a gliding harmonic voice, 250 ms of nothing.
    fn speech(n: usize) -> Vec<f32> {
        let mut phase = 0.0f32;
        (0..n)
            .map(|k| {
                let t = k as f32 / FS;
                let in_syllable = (t * 2.0).fract();
                phase = (phase + (140.0 + 30.0 * (t * 7.0).sin()) / FS).fract();
                if in_syllable >= 0.5 {
                    return 0.0;
                }
                let shape = (std::f32::consts::PI * in_syllable * 2.0).sin();
                (3..15)
                    .map(|h| (std::f32::consts::TAU * phase * h as f32).sin())
                    .sum::<f32>()
                    * 0.05
                    * shape
            })
            .collect()
    }

    fn run(x: &[f32], strength: f32) -> Vec<f32> {
        let mut nr = NoiseReduction::new(strength);
        let y: Vec<f32> = x.iter().map(|&v| nr.push(v)).collect();
        y[NR_DELAY..].to_vec()
    }

    fn db(num: f32, den: f32) -> f32 {
        10.0 * (num / den).log10()
    }

    fn power(x: &[f32]) -> f32 {
        x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32
    }

    #[test]
    fn strength_zero_gives_the_input_back() {
        let x = noise(FS as usize, 0.1);
        let y = run(&x, 0.0);
        // The first frames lack their overlap.
        for (k, (a, b)) in x.iter().zip(&y).enumerate().skip(FFT_LEN) {
            assert!((a - b).abs() < 1e-4, "sample {k}: {a} vs {b}");
        }
    }

    #[test]
    fn noise_goes_down_and_speech_stays() {
        let n = 8 * FS as usize;
        let voice = speech(n);
        let mixed: Vec<f32> = voice
            .iter()
            .zip(noise(n, 0.02))
            .map(|(v, n)| v + n)
            .collect();
        let out = run(&mixed, 0.5);
        // Middle of the gaps and of the syllables, once settled.
        let part = |x: &[f32], from: f32| -> Vec<f32> {
            (4..15)
                .flat_map(|s| {
                    let a = ((s as f32 * 0.5 + from) * FS) as usize;
                    x[a..a + (0.1 * FS) as usize].to_vec()
                })
                .collect()
        };
        let gap = db(power(&part(&out, 0.33)), power(&part(&mixed, 0.33)));
        assert!(gap < -8.0, "noise in the gaps: {gap:.1} dB");
        let level = db(power(&part(&out, 0.075)), power(&part(&voice, 0.075)));
        assert!(level.abs() < 1.5, "speech level: {level:.1} dB");
    }

    #[test]
    fn silence_stays_silent_and_finite() {
        assert!(run(&vec![0.0; 8_000], 1.0).iter().all(|&y| y == 0.0));
    }
}

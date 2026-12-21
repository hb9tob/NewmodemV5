//! Phase-continuous frequency shifter for complex baseband: multiplies by
//! `exp(j 2 pi f t)`, `f` changeable between blocks without a phase jump.

use num_complex::Complex32;
use std::f64::consts::TAU;

/// Complex mixer with a frequency that may change between blocks.
pub struct FreqShifter {
    sample_rate_hz: f64,
    /// Phase in turns, kept in [0, 1).
    phase: f64,
}

impl FreqShifter {
    pub fn new(sample_rate_hz: f64) -> Self {
        Self {
            sample_rate_hz,
            phase: 0.0,
        }
    }

    /// Shift `iq` up by `hz` (down if negative); the phase carries over to
    /// the next block whatever its frequency.
    pub fn shift(&mut self, iq: &mut [Complex32], hz: f64) {
        if hz == 0.0 {
            return;
        }
        let step = hz / self.sample_rate_hz;
        for z in iq.iter_mut() {
            let (s, c) = (TAU * self.phase).sin_cos();
            *z *= Complex32::new(c as f32, s as f32);
            self.phase = (self.phase + step).rem_euclid(1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, n: usize, rate: f64) -> Vec<Complex32> {
        (0..n)
            .map(|k| {
                let p = TAU * hz * k as f64 / rate;
                Complex32::new(p.cos() as f32, p.sin() as f32)
            })
            .collect()
    }

    /// Mean frequency of a complex tone, from the phase steps.
    fn freq(iq: &[Complex32], rate: f64) -> f64 {
        let turns: f64 = iq
            .windows(2)
            .map(|w| f64::from((w[1] * w[0].conj()).arg()))
            .sum::<f64>()
            / TAU;
        turns * rate / (iq.len() - 1) as f64
    }

    #[test]
    fn shifts_by_the_frequency_asked() {
        let rate = 576_000.0;
        let mut iq = tone(1_000.0, 20_000, rate);
        FreqShifter::new(rate).shift(&mut iq, 350.0);
        assert!((freq(&iq, rate) - 1_350.0).abs() < 0.01);
    }

    #[test]
    fn a_change_between_blocks_keeps_the_phase() {
        let rate = 48_000.0;
        let mut a = vec![Complex32::new(1.0, 0.0); 1_000];
        let mut b = a.clone();
        let mut s = FreqShifter::new(rate);
        s.shift(&mut a, 300.0);
        s.shift(&mut b, -200.0);
        // No phase jump: the next block starts one step of the old
        // frequency after the last sample.
        let last = a[a.len() - 1];
        let expected = TAU * 300.0 / rate;
        let jump = f64::from((b[0] * last.conj()).arg());
        assert!((jump - expected).abs() < 1e-4, "{jump}");
        assert!((freq(&b, rate) + 200.0).abs() < 0.01);
    }
}

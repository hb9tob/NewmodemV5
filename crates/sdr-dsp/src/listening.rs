//! What the operator hears of an SSB receiver.
//!
//! The decoder may get its audio shifted up (RX audio shift) through a wide
//! filter; speech is then unintelligible. This chain takes a copy of that
//! audio and brings it back to its natural place, through a voice filter:
//!
//! ```text
//! 48 kHz audio, shifted
//!   -> FreqXlatingFir /6 on the middle of the voice band   [8 kHz complex]
//!   -> mix up to the natural frequencies, real part        [8 kHz]
//!   -> noise reduction, if asked for
//!   -> gain control, measured ahead of the noise reduction so that it does
//!      not bring back up what was removed
//!   -> interpolation x6                                    [48 kHz]
//! ```

use std::collections::VecDeque;

use num_complex::Complex32;

use crate::audio_agc::AudioAgc;
use crate::decimator::kaiser_sinc_taps;
use crate::freq_xlating::FreqXlatingFir;
use crate::interpolator::PolyphaseInterpolator;
use crate::noise_reduction::{NoiseReduction, NR_DELAY, NR_RATE_HZ};
use crate::ssb_rx_chain::SSB_LOW_HZ;
use crate::AUDIO_RATE;

/// Rate the listening audio is processed at (Hz).
pub const LISTEN_RATE_HZ: u32 = NR_RATE_HZ;
const DECIM: usize = (AUDIO_RATE / LISTEN_RATE_HZ) as usize;

/// Widest band listened to (Hz), from [`SSB_LOW_HZ`] up.
pub const LISTEN_BANDWIDTH_MAX_HZ: f32 = 2_700.0;
/// Narrowest band built (Hz), when a negative shift leaves nothing of it.
const BANDWIDTH_MIN_HZ: f32 = 300.0;

const TRANSITION_HZ: f32 = 250.0;
const STOPBAND_DB: f32 = 60.0;

/// Streaming listening chain: 48 kHz audio in, 48 kHz audio out.
pub struct SsbListening {
    ddc: FreqXlatingFir,
    /// Natural frequency of the middle of the band (turns per sample).
    mix_step: f64,
    mix_phase: f64,
    agc: AudioAgc,
    /// Noise reduction and the gains waiting for its delayed output.
    nr: Option<(NoiseReduction, VecDeque<f32>)>,
    interp: PolyphaseInterpolator,
}

impl SsbListening {
    /// For the audio of a receiver with this RX audio shift and SSB
    /// bandwidth (Hz).
    pub fn new(audio_shift_hz: f32, ssb_bandwidth_hz: f32) -> Self {
        // The receiver cuts its audio below SSB_LOW_HZ, shifted or not.
        let low = SSB_LOW_HZ + audio_shift_hz.max(0.0);
        let high = (SSB_LOW_HZ + audio_shift_hz + ssb_bandwidth_hz.min(LISTEN_BANDWIDTH_MAX_HZ))
            .max(low + BANDWIDTH_MIN_HZ);
        let center = 0.5 * (low + high);
        let half = 0.5 * (high - low);
        let fs = AUDIO_RATE as f32;
        Self {
            ddc: FreqXlatingFir::new(
                DECIM,
                kaiser_sinc_taps(fs, half, half + TRANSITION_HZ, STOPBAND_DB),
                center,
                fs,
            ),
            mix_step: f64::from(center - audio_shift_hz) / f64::from(LISTEN_RATE_HZ),
            mix_phase: 0.0,
            agc: AudioAgc::new(LISTEN_RATE_HZ as f32),
            nr: None,
            interp: PolyphaseInterpolator::with_taps(
                kaiser_sinc_taps(fs, 3_200.0, 4_800.0, STOPBAND_DB),
                DECIM,
            ),
        }
    }

    /// Strength of the noise reduction, 0 to 1; `None` = off.
    pub fn set_noise_reduction(&mut self, strength: Option<f32>) {
        match (strength, self.nr.as_mut()) {
            (Some(s), Some((nr, _))) => nr.set_strength(s),
            (Some(s), None) => {
                self.nr = Some((NoiseReduction::new(s), VecDeque::from(vec![0.0; NR_DELAY])));
            }
            (None, _) => self.nr = None,
        }
    }

    pub fn process(&mut self, audio: &[f32]) -> Vec<f32> {
        let x: Vec<Complex32> = audio.iter().map(|&a| Complex32::new(a, 0.0)).collect();
        let voice: Vec<f32> = self
            .ddc
            .process(&x)
            .into_iter()
            .map(|z| {
                let (sin, cos) = (std::f64::consts::TAU * self.mix_phase).sin_cos();
                self.mix_phase = (self.mix_phase + self.mix_step).rem_euclid(1.0);
                // Half of a real signal is in its positive frequencies.
                let natural = 2.0 * (z.re * cos as f32 - z.im * sin as f32);
                let gain = self.agc.gain(2.0 * z.norm());
                let out = match self.nr.as_mut() {
                    Some((nr, gains)) => {
                        gains.push_back(gain);
                        nr.push(natural) * gains.pop_front().unwrap_or(gain)
                    }
                    None => natural * gain,
                };
                out.clamp(-1.0, 1.0)
            })
            .collect();
        self.interp.process(&voice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SsbRxChain, SsbRxChainConfig};
    use std::f32::consts::TAU;

    const N: usize = AUDIO_RATE as usize;

    fn tone(hz: f32, amp: f32) -> Vec<f32> {
        (0..N)
            .map(|k| amp * (TAU * ((hz * k as f32 / AUDIO_RATE as f32) % 1.0)).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Frequency of a tone, from its rising zero crossings.
    fn freq_hz(x: &[f32]) -> f32 {
        let up = x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        up as f32 * AUDIO_RATE as f32 / x.len() as f32
    }

    #[test]
    fn a_tone_is_heard_at_its_natural_frequency() {
        for shift in [0.0, 1_300.0, -300.0] {
            for hz in [700.0, 1_000.0, 2_300.0] {
                let out = SsbListening::new(shift, 5_500.0).process(&tone(hz + shift, 0.2));
                let tail = &out[N / 2..];
                let f = freq_hz(tail);
                assert!((f - hz).abs() <= 2.0, "shift {shift}: {hz} heard at {f}");
                assert!(rms(tail) > 0.2, "shift {shift}, {hz} Hz: {}", rms(tail));
            }
        }
    }

    /// The same through the receiver itself, as the radio session does.
    #[test]
    fn behind_the_shifted_receiver() {
        let fs = 576_000.0f32;
        let iq: Vec<Complex32> = (0..fs as usize)
            .map(|k| {
                let p = TAU * ((1_000.0 * k as f32 / fs) % 1.0);
                Complex32::new(0.1 * p.cos(), 0.1 * p.sin())
            })
            .collect();
        let audio =
            SsbRxChain::new(SsbRxChainConfig::new(576_000, 5_500.0, 0.0, 1_300.0)).process(&iq);
        let out = SsbListening::new(1_300.0, 5_500.0).process(&audio);
        let f = freq_hz(&out[N / 2..]);
        assert!((f - 1_000.0).abs() <= 2.0, "heard at {f}");
    }

    /// Out of the voice band: more than 50 dB under a wanted tone, which the
    /// gain control would hide for a lone tone.
    #[test]
    fn neighbours_are_cut() {
        let level = |hz: f32| {
            let mut l = SsbListening::new(1_300.0, 5_500.0);
            let x: Vec<Complex32> = tone(hz, 1.0)
                .iter()
                .map(|&a| Complex32::new(a, 0.0))
                .collect();
            let z = l.ddc.process(&x);
            let t = &z[z.len() / 2..];
            10.0 * (t.iter().map(|c| c.norm_sqr()).sum::<f32>() / t.len() as f32).log10()
        };
        let wanted = level(1_300.0 + 1_000.0);
        for hz in [500.0, 1_200.0, 4_500.0, 6_000.0] {
            assert!(level(hz) < wanted - 50.0, "{hz} Hz: {}", level(hz));
        }
    }

    #[test]
    fn chunk_boundary_is_seamless() {
        let x = tone(2_100.0, 0.1);
        let whole = SsbListening::new(1_300.0, 2_700.0).process(&x);
        let mut l = SsbListening::new(1_300.0, 2_700.0);
        let parts: Vec<f32> = x.chunks(1_201).flat_map(|c| l.process(c)).collect();
        assert_eq!(whole, parts);
    }

    /// Band noise alone: the gain control must not undo the reduction.
    #[test]
    fn noise_reduction_is_heard() {
        let mut s = 0x1234_5678u32;
        let x: Vec<f32> = (0..4 * N)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32 - 0.5) * 0.02
            })
            .collect();
        let level = |strength: Option<f32>| {
            let mut l = SsbListening::new(1_300.0, 5_500.0);
            l.set_noise_reduction(strength);
            rms(&l.process(&x)[2 * N..])
        };
        let (off, on) = (level(None), level(Some(0.5)));
        assert!(on < off * 0.5, "{off} -> {on}");
    }

    /// Any shift the GUI takes builds, and silence stays silent.
    #[test]
    fn extreme_shifts_and_silence() {
        for shift in [-3_000.0, 3_000.0] {
            let out = SsbListening::new(shift, 2_200.0).process(&vec![0.0; 4_800]);
            assert_eq!(out.len(), 4_800);
            assert!(out.iter().all(|&s| s == 0.0));
        }
    }
}

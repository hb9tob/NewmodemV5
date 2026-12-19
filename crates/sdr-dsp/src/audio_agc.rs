//! Gain control of the audio the operator listens to. SSB is a linear mode:
//! its audio follows the received amplitude, so without it a weak station
//! comes out tens of dB below a strong one. Never on the path to the
//! decoder, which normalises each burst itself.

/// Mean envelope the gain aims at: about -12 dBFS, with room for the peaks
/// of speech.
pub const AGC_TARGET_ENV: f32 = 0.35;

/// Largest make-up gain (linear, 40 dB).
pub const AGC_MAX_GAIN: f32 = 100.0;

/// Time for the gain to come down when the envelope rises (s): short, a
/// station starting to talk must not blast out at the gain of the noise.
pub const AGC_ATTACK_S: f32 = 0.002;

/// Time for the gain to come up when the envelope falls (s): long enough not
/// to bring the noise up between two words.
pub const AGC_RELEASE_S: f32 = 0.5;

/// Fast-attack / slow-release envelope follower and the gain it gives.
#[derive(Debug, Clone)]
pub struct AudioAgc {
    env: f32,
    attack: f32,
    release: f32,
}

impl AudioAgc {
    pub fn new(rate_hz: f32) -> Self {
        let coef = |tau_s: f32| 1.0 - (-1.0 / (tau_s * rate_hz)).exp();
        Self {
            // Unity gain to start with.
            env: AGC_TARGET_ENV,
            attack: coef(AGC_ATTACK_S),
            release: coef(AGC_RELEASE_S),
        }
    }

    /// Follow one sample of the envelope; returns the gain to apply.
    pub fn gain(&mut self, envelope: f32) -> f32 {
        let coef = if envelope > self.env {
            self.attack
        } else {
            self.release
        };
        self.env += coef * (envelope - self.env);
        (AGC_TARGET_ENV / self.env.max(AGC_TARGET_ENV / AGC_MAX_GAIN)).min(AGC_MAX_GAIN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(env: f32) -> f32 {
        let mut agc = AudioAgc::new(8_000.0);
        (0..40_000).fold(0.0, |_, _| agc.gain(env)) * env
    }

    #[test]
    fn strong_and_weak_stations_come_out_alike() {
        for env in [1.0, 0.3, 0.01] {
            let out = settled(env);
            assert!((out / AGC_TARGET_ENV - 1.0).abs() < 0.02, "{env}: {out}");
        }
        // Below the range the gain stays at its ceiling.
        assert!((settled(1e-4) - 1e-4 * AGC_MAX_GAIN).abs() < 1e-4);
        assert!(settled(0.0) == 0.0);
    }

    #[test]
    fn a_station_starting_is_tamed_at_once() {
        let mut agc = AudioAgc::new(8_000.0);
        for _ in 0..40_000 {
            agc.gain(0.001);
        }
        // 10 ms of a strong one.
        let gain = (0..80).fold(0.0, |_, _| agc.gain(0.5));
        assert!(gain * 0.5 < 1.2 * AGC_TARGET_ENV, "gain {gain}");
    }
}

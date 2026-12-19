//! Speech processor of the SSB phone TX: microphone to analytic signal.
//!
//! ```text
//! microphone, 48 kHz -> gain -> high-pass -> equaliser (compressor only)
//!   -> FreqXlatingFir /6 on the middle of the voice band  [8 kHz complex]
//!   -> compressor of the envelope |z|
//!   -> the same band again, against the products of the compressor
//!   -> interpolation x6, back up to the voice frequencies [48 kHz complex]
//!   -> look-ahead peak limiter: |z| <= 1
//! ```
//!
//! The equaliser is the one of Langstone-V3. The compressor works on the
//! envelope of the single sideband, the one the transmitter sees: unlike
//! clipped audio it makes no harmonics, and its gain is not undone by the
//! phase rotation of the SSB filter.

use std::collections::VecDeque;

use num_complex::Complex32;

use crate::audio_filters::SubAudioHpf;
use crate::decimator::kaiser_sinc_taps;
use crate::freq_xlating::FreqXlatingFir;
use crate::interpolator::PolyphaseInterpolator;
use crate::AUDIO_RATE;

/// Largest compression offered (dB).
pub const COMPRESSION_MAX_DB: f32 = 20.0;

const DECIM: usize = 6;
const BASEBAND_RATE_HZ: f32 = (AUDIO_RATE as usize / DECIM) as f32;

/// Lower edge of the voice band (Hz). The transition of the filters has the
/// same width, so nothing is left at the carrier nor in the other sideband.
const VOICE_LOW_HZ: f32 = 300.0;
const STOPBAND_DB: f32 = 70.0;

/// Equaliser bands: centre (Hz), gain (dB).
const EQ_BANDS: [(f32, f32); 3] = [(450.0, -6.0), (1_200.0, 4.6), (2_500.0, 6.0)];
const EQ_Q: f32 = 0.7;

/// Envelope the compressor holds the speech at.
const COMP_TARGET: f32 = 0.86;
/// Time constants of the compressor (s): fast enough to even out the
/// syllables and the peaks of the voice within them.
const COMP_ATTACK_S: f32 = 0.0005;
const COMP_RELEASE_S: f32 = 0.020;

/// Look-ahead of the limiter (samples, 2 ms) and its release (s).
const LOOK_AHEAD: usize = 96;
const LIMIT_RELEASE_S: f32 = 0.050;

/// Peaking equaliser section (RBJ cookbook).
#[derive(Debug, Clone)]
struct Peaking {
    b: [f32; 3],
    a: [f32; 2],
    x: [f32; 2],
    y: [f32; 2],
}

impl Peaking {
    fn new(rate_hz: f32, center_hz: f32, gain_db: f32) -> Self {
        let amp = 10f32.powf(gain_db / 40.0);
        let w = std::f32::consts::TAU * center_hz / rate_hz;
        let alpha = w.sin() / (2.0 * EQ_Q);
        let a0 = 1.0 + alpha / amp;
        let mid = -2.0 * w.cos() / a0;
        Self {
            b: [(1.0 + alpha * amp) / a0, mid, (1.0 - alpha * amp) / a0],
            a: [mid, (1.0 - alpha / amp) / a0],
            x: [0.0; 2],
            y: [0.0; 2],
        }
    }

    fn process(&mut self, samples: &mut [f32]) {
        for s in samples {
            let x = *s;
            let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
                - self.a[0] * self.y[0]
                - self.a[1] * self.y[1];
            self.x = [x, self.x[0]];
            self.y = [y, self.y[0]];
            *s = y;
        }
    }
}

/// Keeps `|z| <= 1`, turning the gain down ahead of each peak.
struct Limiter {
    /// The last samples and the gain each one needs, oldest first.
    delay: VecDeque<(Complex32, f32)>,
    /// Gain with its release, and its mean over the look-ahead.
    held: f32,
    ramp: VecDeque<f32>,
    release: f32,
}

impl Limiter {
    fn new() -> Self {
        Self {
            delay: VecDeque::from(vec![(Complex32::new(0.0, 0.0), 1.0); LOOK_AHEAD]),
            held: 1.0,
            ramp: VecDeque::from(vec![1.0; LOOK_AHEAD]),
            release: 1.0 - (-1.0 / (LIMIT_RELEASE_S * AUDIO_RATE as f32)).exp(),
        }
    }

    fn push(&mut self, z: Complex32) -> Complex32 {
        self.delay.push_back((z, 1.0 / z.norm().max(1.0)));
        let needed = self.delay.iter().fold(1.0f32, |m, &(_, g)| m.min(g));
        self.held = needed.min(self.held + self.release * (1.0 - self.held));
        self.ramp.pop_front();
        self.ramp.push_back(self.held);
        // Every gain of the ramp already knew the sample going out.
        let gain = self.ramp.iter().sum::<f32>() / LOOK_AHEAD as f32;
        let (out, own) = self.delay.pop_front().unwrap_or((z, 1.0));
        out * gain.min(own)
    }
}

/// Streaming speech processor.
pub struct SpeechProcessor {
    gain: f32,
    /// Largest gain of the compressor (linear); `None` = off.
    compression: Option<f32>,
    hpf: SubAudioHpf,
    eq: [Peaking; 3],
    ddc: FreqXlatingFir,
    envelope: f32,
    band: FreqXlatingFir,
    interp_re: PolyphaseInterpolator,
    interp_im: PolyphaseInterpolator,
    /// Middle of the voice band (turns per sample).
    mix_step: f64,
    mix_phase: f64,
    limiter: Limiter,
}

impl SpeechProcessor {
    /// `bandwidth_hz`: upper edge of the voice band.
    pub fn new(bandwidth_hz: f32) -> Self {
        let fs = AUDIO_RATE as f32;
        let center = 0.5 * (VOICE_LOW_HZ + bandwidth_hz);
        let half = 0.5 * (bandwidth_hz - VOICE_LOW_HZ);
        let stop = half + VOICE_LOW_HZ;
        let interp = PolyphaseInterpolator::with_taps(
            kaiser_sinc_taps(fs, stop, BASEBAND_RATE_HZ - stop, STOPBAND_DB),
            DECIM,
        );
        Self {
            gain: 1.0,
            compression: None,
            hpf: SubAudioHpf::new(fs, VOICE_LOW_HZ),
            eq: EQ_BANDS.map(|(hz, db)| Peaking::new(fs, hz, db)),
            ddc: FreqXlatingFir::new(
                DECIM,
                kaiser_sinc_taps(fs, half, stop, STOPBAND_DB),
                center,
                fs,
            ),
            envelope: 0.0,
            band: FreqXlatingFir::new(
                1,
                kaiser_sinc_taps(BASEBAND_RATE_HZ, half, stop, STOPBAND_DB),
                0.0,
                BASEBAND_RATE_HZ,
            ),
            interp_re: interp.clone(),
            interp_im: interp,
            mix_step: f64::from(center) / f64::from(AUDIO_RATE),
            mix_phase: 0.0,
            limiter: Limiter::new(),
        }
    }

    /// Microphone gain.
    pub fn set_gain_db(&mut self, db: f32) {
        self.gain = 10f32.powf(db / 20.0);
    }

    /// Amount of compression (dB): the gain given to the weak parts of the
    /// speech. `None` = compressor and equaliser off.
    pub fn set_compression(&mut self, db: Option<f32>) {
        self.compression = db.map(|db| 10f32.powf(db.clamp(0.0, COMPRESSION_MAX_DB) / 20.0));
    }

    /// Microphone samples at 48 kHz in, as many analytic samples out, upper
    /// sideband, `|z| <= 1`.
    pub fn process(&mut self, mic: &[f32]) -> Vec<Complex32> {
        let mut audio: Vec<f32> = mic.iter().map(|&x| x * self.gain).collect();
        self.hpf.process(&mut audio);
        if self.compression.is_some() {
            for eq in &mut self.eq {
                eq.process(&mut audio);
            }
        }
        // Half of a real signal is in its positive frequencies.
        let x: Vec<Complex32> = audio
            .iter()
            .map(|&a| Complex32::new(2.0 * a, 0.0))
            .collect();
        let mut z = self.ddc.process(&x);
        if let Some(max_gain) = self.compression {
            self.compress(&mut z, max_gain);
        }
        let z = self.band.process(&z);
        let re = self
            .interp_re
            .process(&z.iter().map(|c| c.re).collect::<Vec<_>>());
        let im = self
            .interp_im
            .process(&z.iter().map(|c| c.im).collect::<Vec<_>>());
        re.into_iter()
            .zip(im)
            .map(|(re, im)| {
                let (sin, cos) = (std::f64::consts::TAU * self.mix_phase).sin_cos();
                self.mix_phase = (self.mix_phase + self.mix_step).fract();
                self.limiter
                    .push(Complex32::new(re, im) * Complex32::new(cos as f32, sin as f32))
            })
            .collect()
    }

    fn compress(&mut self, z: &mut [Complex32], max_gain: f32) {
        let coef = |tau_s: f32| 1.0 - (-1.0 / (tau_s * BASEBAND_RATE_HZ)).exp();
        let (attack, release) = (coef(COMP_ATTACK_S), coef(COMP_RELEASE_S));
        for c in z {
            let level = c.norm();
            let k = if level > self.envelope {
                attack
            } else {
                release
            };
            self.envelope += k * (level - self.envelope);
            *c *= max_gain.min(COMP_TARGET / self.envelope.max(1e-6));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ssb_tx_interp_taps, SsbListening, SsbRxChain, SsbRxChainConfig};

    const N: usize = AUDIO_RATE as usize;

    fn tone(hz: f32, amp: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|k| {
                let turns = (f64::from(hz) * k as f64 / N as f64).fract();
                amp * (std::f64::consts::TAU * turns).sin() as f32
            })
            .collect()
    }

    /// A gliding harmonic voice, loud and weak syllables in turn.
    fn speech(n: usize) -> Vec<f32> {
        let mut phase = 0.0f32;
        (0..n)
            .map(|k| {
                let t = k as f32 / N as f32;
                phase = (phase + (140.0 + 30.0 * (t * 7.0).sin()) / N as f32).fract();
                let level = if ((t * 2.0) as usize).is_multiple_of(2) {
                    0.1
                } else {
                    0.02
                };
                let shape = (std::f32::consts::PI * (t * 4.0).fract()).sin();
                (1..25)
                    .map(|h| (std::f32::consts::TAU * phase * h as f32).cos())
                    .sum::<f32>()
                    * level
                    * shape
            })
            .collect()
    }

    fn run(mic: &[f32], gain_db: f32, compression: Option<f32>) -> Vec<Complex32> {
        let mut p = SpeechProcessor::new(2_700.0);
        p.set_gain_db(gain_db);
        p.set_compression(compression);
        p.process(mic)
    }

    fn mean_power(z: &[Complex32]) -> f32 {
        z.iter().map(|c| c.norm_sqr()).sum::<f32>() / z.len() as f32
    }

    /// Hann-windowed power spectrum of one second, 1 Hz per bin.
    fn spectrum(z: &[Complex32]) -> Vec<f32> {
        let mut x: Vec<Complex32> = z[..N]
            .iter()
            .enumerate()
            .map(|(k, c)| c * (0.5 - 0.5 * (std::f32::consts::TAU * k as f32 / N as f32).cos()))
            .collect();
        rustfft::FftPlanner::new()
            .plan_fft_forward(N)
            .process(&mut x);
        x.iter().map(|c| c.norm_sqr()).collect()
    }

    #[test]
    fn peaks_never_pass_full_scale() {
        for compression in [None, Some(12.0), Some(20.0)] {
            for gain_db in [-20.0, 0.0, 30.0] {
                let peak = run(&speech(2 * N), gain_db, compression)
                    .iter()
                    .fold(0.0f32, |m, c| m.max(c.norm()));
                assert!(peak <= 1.0001, "{compression:?}, {gain_db} dB: {peak}");
            }
        }
    }

    #[test]
    fn compression_raises_the_mean_power() {
        // Peaks near full scale in both cases.
        let db = |c| {
            let z = run(&speech(3 * N), 0.0, c);
            let peak = z.iter().fold(0.0f32, |m, c| m.max(c.norm_sqr()));
            10.0 * (mean_power(&z) / peak).log10()
        };
        let (off, on) = (db(None), db(Some(12.0)));
        assert!(on > off + 4.0, "{off:.1} -> {on:.1} dB");
    }

    #[test]
    fn stays_in_its_channel() {
        let z = run(&speech(3 * N), 10.0, Some(20.0));
        let s = spectrum(&z[N..]);
        let total: f32 = s.iter().sum();
        // Beyond 3.2 kHz and in the lower sideband.
        let out: f32 = s[3_200..].iter().sum();
        let db = 10.0 * (out / total).log10();
        assert!(db < -45.0, "out of the channel: {db:.1} dB");
    }

    #[test]
    fn a_tone_stays_pure() {
        let z = run(&tone(1_000.0, 0.5, 3 * N), 0.0, Some(12.0));
        let s = spectrum(&z[N..]);
        let near: f32 = s[990..=1_010].iter().sum();
        let rest = s.iter().sum::<f32>() - near;
        assert!(10.0 * (rest / near).log10() < -50.0);
    }

    #[test]
    fn chunk_boundary_is_seamless() {
        let mic = speech(N);
        let whole = run(&mic, 6.0, Some(12.0));
        let mut p = SpeechProcessor::new(2_700.0);
        p.set_gain_db(6.0);
        p.set_compression(Some(12.0));
        let parts: Vec<Complex32> = mic.chunks(1_201).flat_map(|c| p.process(c)).collect();
        assert_eq!(whole, parts);
    }

    /// Microphone to loudspeaker: up to the Pluto rate, through the receiver
    /// with its audio shift, and the listening chain.
    #[test]
    fn voice_goes_through_the_link_at_its_pitch() {
        let ratio = 12;
        let rate = AUDIO_RATE * ratio as u32;
        for hz in [600.0, 1_000.0, 2_200.0] {
            let z = run(&tone(hz, 0.3, 2 * N), 0.0, Some(12.0));
            let up = |part: fn(&Complex32) -> f32| {
                PolyphaseInterpolator::with_taps(ssb_tx_interp_taps(rate), ratio)
                    .process(&z.iter().map(part).collect::<Vec<_>>())
            };
            let iq: Vec<Complex32> = up(|c| c.re)
                .into_iter()
                .zip(up(|c| c.im))
                .map(|(re, im)| Complex32::new(0.1 * re, 0.1 * im))
                .collect();
            let audio =
                SsbRxChain::new(SsbRxChainConfig::new(rate, 5_500.0, 0.0, 1_300.0)).process(&iq);
            let heard = SsbListening::new(1_300.0, 5_500.0).process(&audio);
            let tail: Vec<Complex32> = heard[N..].iter().map(|&a| Complex32::new(a, 0.0)).collect();
            let s = spectrum(&tail);
            let best = (1..N / 2).max_by(|&a, &b| s[a].total_cmp(&s[b]));
            assert!(
                best.is_some_and(|f| f.abs_diff(hz as usize) <= 1),
                "{hz}: {best:?}"
            );
            assert!(mean_power(&tail) > 0.02, "{hz} Hz is heard");
        }
    }
}

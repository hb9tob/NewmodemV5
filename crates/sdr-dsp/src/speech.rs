//! Speech processor of the SSB phone TX: microphone to analytic signal.
//!
//! ```text
//! microphone, 48 kHz -> gain -> high-pass -> equaliser (compressor only)
//!   -> FreqXlatingFir /6 on the middle of the voice band  [8 kHz complex]
//!   -> compressor of the envelope |z|, looking 8 ms ahead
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

/// Lower edge of the voice band (Hz).
const VOICE_LOW_HZ: f32 = 300.0;
/// Width of the edges of the filters (Hz): steep, so that the fundamental of
/// the voice and the hum do not stand next to the carrier.
const VOICE_EDGE_HZ: f32 = 120.0;
const STOPBAND_DB: f32 = 70.0;

/// Equaliser bands: centre (Hz), gain (dB).
const EQ_BANDS: [(f32, f32); 3] = [(450.0, -6.0), (1_200.0, 4.6), (2_500.0, 6.0)];
const EQ_Q: f32 = 0.7;

/// Peak the compressor holds the speech at, with room for what the filter
/// after it adds: the limiter at the end must hardly ever act, its gain
/// changes widen the signal and no filter follows it.
const COMP_PEAK: f32 = 0.95;
/// The compressor sees the voice this far ahead (samples at 8 kHz, 8 ms): its
/// gain is down before a word starts, and moves slowly enough to keep the
/// signal narrow.
const COMP_LOOK_AHEAD: usize = 64;
/// Time for the gain to come back (s): short, to even out the syllables.
const COMP_RELEASE_S: f32 = 0.020;

/// Look-ahead (samples at 48 kHz, 5 ms) and release (s) of the limiter.
const LIMIT_LOOK_AHEAD: usize = 240;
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

/// Gain that holds `|z|` at or under a peak, coming down ahead of it.
struct Leveller {
    peak: f32,
    /// The last samples and the largest gain each one bears, oldest first.
    delay: VecDeque<(Complex32, f32)>,
    /// Gain with its release, and its last values: their mean is the gain.
    held: f32,
    ramp: VecDeque<f32>,
    release: f32,
}

impl Leveller {
    fn new(peak: f32, look_ahead: usize, release_s: f32, rate_hz: f32) -> Self {
        Self {
            peak,
            delay: VecDeque::from(vec![(Complex32::new(0.0, 0.0), f32::INFINITY); look_ahead]),
            held: 1.0,
            ramp: VecDeque::from(vec![1.0; look_ahead]),
            release: 1.0 - (-1.0 / (release_s * rate_hz)).exp(),
        }
    }

    /// Takes one sample, returns the one of the look-ahead ago, amplified by
    /// `max_gain` or less.
    fn push(&mut self, z: Complex32, max_gain: f32) -> Complex32 {
        self.delay.push_back((z, self.peak / z.norm().max(1e-9)));
        let bearable = self.delay.iter().fold(max_gain, |m, &(_, g)| m.min(g));
        self.held = bearable.min(self.held + self.release * (max_gain - self.held));
        self.ramp.pop_front();
        self.ramp.push_back(self.held);
        // Every gain of the ramp already knew the sample going out.
        let gain = self.ramp.iter().sum::<f32>() / self.ramp.len() as f32;
        let (out, own) = self.delay.pop_front().unwrap_or((z, max_gain));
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
    compressor: Leveller,
    band: FreqXlatingFir,
    interp_re: PolyphaseInterpolator,
    interp_im: PolyphaseInterpolator,
    /// Middle of the voice band (turns per sample).
    mix_step: f64,
    mix_phase: f64,
    limiter: Leveller,
}

impl SpeechProcessor {
    /// `bandwidth_hz`: upper edge of the voice band.
    pub fn new(bandwidth_hz: f32) -> Self {
        let fs = AUDIO_RATE as f32;
        let center = 0.5 * (VOICE_LOW_HZ + bandwidth_hz);
        let half = 0.5 * (bandwidth_hz - VOICE_LOW_HZ);
        let stop = half + VOICE_EDGE_HZ;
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
            compressor: Leveller::new(COMP_PEAK, COMP_LOOK_AHEAD, COMP_RELEASE_S, BASEBAND_RATE_HZ),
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
            limiter: Leveller::new(1.0, LIMIT_LOOK_AHEAD, LIMIT_RELEASE_S, fs),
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
        // Off, it still tames a microphone gain set too high.
        let max_gain = self.compression.unwrap_or(1.0);
        for c in &mut z {
            *c = self.compressor.push(*c, max_gain);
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
                self.limiter.push(
                    Complex32::new(re, im) * Complex32::new(cos as f32, sin as f32),
                    1.0,
                )
            })
            .collect()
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
        assert!(on > off + 3.0, "{off:.1} -> {on:.1} dB");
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

    /// A word starting after a pause, the gain fully up: no louder nor wider
    /// than the rest, whatever the microphone gain.
    #[test]
    fn a_word_starts_within_its_channel() {
        // Pulses of a 125 Hz voice, abrupt after half a second of silence.
        let mic: Vec<f32> = (0..N)
            .map(|k| {
                let turns = 125.0 * k as f32 / N as f32;
                let voice: f32 = (3..21)
                    .map(|h| (std::f32::consts::TAU * (turns * h as f32).fract()).cos())
                    .sum();
                if k < N / 2 {
                    0.0
                } else {
                    0.02 * voice
                }
            })
            .collect();
        const LEN: usize = 2_048;
        let outside = |z: &[Complex32]| {
            let mut x: Vec<Complex32> = (0..LEN)
                .map(|k| z[k] * (std::f32::consts::PI * k as f32 / LEN as f32).sin().powi(2))
                .collect();
            rustfft::FftPlanner::new()
                .plan_fft_forward(LEN)
                .process(&mut x);
            let power = |x: &[Complex32]| x.iter().map(|c| c.norm_sqr()).sum::<f32>();
            // Beyond 3.2 kHz and below the carrier.
            let top = 3_200 * LEN / N;
            10.0 * (power(&x[top..LEN - 4]) / power(&x)).log10()
        };
        for gain_db in [0.0, 20.0, 30.0] {
            for compression in [None, Some(13.0), Some(20.0)] {
                let z = run(&mic, gain_db, compression);
                let peak = |z: &[Complex32]| z.iter().fold(0.0f32, |m, c| m.max(c.norm()));
                let (start, steady) = (peak(&z[..N * 6 / 10]), peak(&z[N * 8 / 10..]));
                assert!(
                    start < 1.1 * steady,
                    "{gain_db} dB, {compression:?}: {start} then {steady}"
                );
                let first = z.iter().position(|c| c.norm() > 0.3 * steady).unwrap();
                let db = outside(&z[first - LEN / 2..]);
                assert!(db < -55.0, "{gain_db} dB, {compression:?}: {db:.0} dB");
            }
        }
    }

    #[test]
    fn the_low_end_is_cut_short() {
        let level = |hz: f32| {
            let z = run(&tone(hz, 0.05, N), 0.0, None);
            10.0 * mean_power(&z[N / 2..]).log10()
        };
        let middle = level(1_000.0);
        assert!(level(300.0) > middle - 4.0);
        for hz in [50.0, 120.0, 180.0] {
            assert!(level(hz) < middle - 60.0, "{hz} Hz: {}", level(hz) - middle);
        }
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

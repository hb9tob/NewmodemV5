//! Speech processor of the SSB phone TX: microphone to analytic signal.
//!
//! ```text
//! microphone, 48 kHz -> gain -> high-pass -> phase rotator
//!   -> equaliser (compressor only)
//!   -> FreqXlatingFir /6 on the middle of the voice band  [8 kHz complex]
//!   -> three-band soft-knee compressor -> peak leveller
//!   -> the same band again, against the products of the compressor
//!   -> interpolation x6, back up to the voice frequencies [48 kHz complex]
//!   -> look-ahead peak limiter: |z| <= 1
//! ```
//!
//! The equaliser is the one of Langstone-V3, with 3 dB more bass. The
//! compressor is the one of a mixing console: an RMS detector, a gain curve that flattens through a wide
//! knee, attack and release in dB, make-up gain. It works in three bands, so
//! that a whistle, all its power on one frequency, stays near the mean level
//! of the voice, which is spread over the three. Nothing is ever clipped:
//! every stage is a slowly varying gain on the single sideband itself.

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
const EQ_BANDS: [(f32, f32); 3] = [(450.0, -3.0), (1_200.0, 4.6), (2_500.0, 6.0)];
const EQ_Q: f32 = 0.7;

/// The phase rotator: all-pass sections at `ROTATOR_HZ`, pole radius at
/// 48 kHz. It spreads the pulses of the voice in time, which lowers their
/// peaks without touching the spectrum.
const ROTATOR_HZ: f32 = 500.0;
const ROTATOR_RADIUS: f32 = 0.96;

/// Crossovers of the compressor bands (Hz), and the width of their edges.
const CROSSOVERS_HZ: [f32; 2] = [900.0, 1_700.0];
const CROSSOVER_EDGE_HZ: f32 = 200.0;
const CROSSOVER_STOPBAND_DB: f32 = 55.0;
/// RMS level (dB re full scale) each band flattens at, whatever the make-up
/// gain: the threshold is the make-up gain below it. They set the balance of
/// the compressed voice, the equaliser hardly does.
const COMP_LEVEL_DB: [f32; 3] = [-5.0, -7.0, -7.0];
const COMP_RATIO: f32 = 20.0;
const COMP_KNEE_DB: f32 = 12.0;
/// Window of the RMS detector (samples at 8 kHz, 20 ms).
const COMP_RMS_WINDOW: usize = 160;
const COMP_ATTACK_S: f32 = 0.003;
const COMP_RELEASE_S: f32 = 0.030;
/// The voice waits for half the window and the attack: the gain is down when
/// a word starts.
const COMP_DELAY: usize = COMP_RMS_WINDOW / 2 + 24;

/// Peak the leveller holds the speech at, with room for what the filter
/// after it adds: the limiter at the end must hardly ever act, its gain
/// changes widen the signal and no filter follows it.
const LEVEL_PEAK: f32 = 0.95;
/// Its look-ahead (samples at 8 kHz, 2 ms) and release (s): short, to take
/// the peaks one by one and leave the mean level alone.
const LEVEL_LOOK_AHEAD: usize = 16;
const LEVEL_RELEASE_S: f32 = 0.010;

/// Look-ahead (samples at 48 kHz, 5 ms) and release (s) of the limiter.
const LIMIT_LOOK_AHEAD: usize = 240;
const LIMIT_RELEASE_S: f32 = 0.050;

/// Second-order filter section.
#[derive(Debug, Clone)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    x: [f32; 2],
    y: [f32; 2],
}

impl Biquad {
    /// Peaking equaliser (RBJ cookbook).
    fn peaking(rate_hz: f32, center_hz: f32, gain_db: f32) -> Self {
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

    /// Unit gain at every frequency, the phase turning around `center_hz`.
    fn all_pass(rate_hz: f32, center_hz: f32, radius: f32) -> Self {
        let mid = -2.0 * radius * (std::f32::consts::TAU * center_hz / rate_hz).cos();
        let end = radius * radius;
        Self {
            b: [end, mid, 1.0],
            a: [mid, end],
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

/// Gain curve (dB) of a compressor with a soft knee, `over` dB above its
/// threshold.
fn knee_gain_db(over: f32) -> f32 {
    let slope = 1.0 / COMP_RATIO - 1.0;
    let into = over + 0.5 * COMP_KNEE_DB;
    if into <= 0.0 {
        0.0
    } else if into < COMP_KNEE_DB {
        slope * into * into / (2.0 * COMP_KNEE_DB)
    } else {
        slope * over
    }
}

/// Mean power over the last `COMP_RMS_WINDOW` samples.
struct PowerMeter {
    window: VecDeque<f32>,
}

impl PowerMeter {
    fn new() -> Self {
        Self {
            window: VecDeque::from(vec![0.0; COMP_RMS_WINDOW]),
        }
    }

    fn push(&mut self, z: Complex32) -> f32 {
        self.window.pop_front();
        self.window.push_back(z.norm_sqr());
        self.window.iter().sum::<f32>() / COMP_RMS_WINDOW as f32
    }
}

/// Three-band compressor of the sideband, at 8 kHz.
struct BandCompressor {
    /// Last input samples, newest first, as long as the filters.
    history: VecDeque<Complex32>,
    /// Everything below each crossover.
    below: [Vec<Complex32>; 2],
    /// A band across each crossover: a whistle there is split between two
    /// bands, and has to count in full for both.
    across: [Vec<Complex32>; 2],
    band_power: [PowerMeter; 3],
    across_power: [PowerMeter; 2],
    /// Gain of each band (dB).
    gain_db: [f32; 3],
    delay: VecDeque<[Complex32; 3]>,
    attack: f32,
    release: f32,
}

impl BandCompressor {
    /// `center_hz`: voice frequency that sits at 0 Hz in the samples.
    fn new(center_hz: f32) -> Self {
        // Both kinds of filter have the same edges, so the same length.
        let filter = |from_hz: f32, to_hz: f32| -> Vec<Complex32> {
            let half = 0.5 * (to_hz - from_hz);
            let taps = kaiser_sinc_taps(
                BASEBAND_RATE_HZ,
                half - 0.5 * CROSSOVER_EDGE_HZ,
                half + 0.5 * CROSSOVER_EDGE_HZ,
                CROSSOVER_STOPBAND_DB,
            );
            let middle = 0.5 * (taps.len() - 1) as f32;
            let turns = (0.5 * (from_hz + to_hz) - center_hz) / BASEBAND_RATE_HZ;
            taps.iter()
                .enumerate()
                .map(|(k, &h)| {
                    Complex32::from_polar(h, std::f32::consts::TAU * turns * (k as f32 - middle))
                })
                .collect()
        };
        let below = CROSSOVERS_HZ.map(|hz| filter(-CROSSOVER_EDGE_HZ, hz));
        let across = CROSSOVERS_HZ.map(|hz| filter(hz - CROSSOVER_EDGE_HZ, hz + CROSSOVER_EDGE_HZ));
        let zero = Complex32::new(0.0, 0.0);
        let smoothing = |s: f32| 1.0 - (-1.0 / (s * BASEBAND_RATE_HZ)).exp();
        Self {
            history: VecDeque::from(vec![zero; below[0].len()]),
            below,
            across,
            band_power: std::array::from_fn(|_| PowerMeter::new()),
            across_power: std::array::from_fn(|_| PowerMeter::new()),
            gain_db: [0.0; 3],
            delay: VecDeque::from(vec![[zero; 3]; COMP_DELAY]),
            attack: smoothing(COMP_ATTACK_S),
            release: smoothing(COMP_RELEASE_S),
        }
    }

    /// Takes one sample, returns a delayed one. `makeup_db`: gain of the weak
    /// passages; `None` leaves the voice as it is.
    fn push(&mut self, z: Complex32, makeup_db: Option<f32>) -> Complex32 {
        self.history.pop_back();
        self.history.push_front(z);
        let history = &self.history;
        let fir = |taps: &Vec<Complex32>| -> Complex32 {
            taps.iter().zip(history).map(|(h, x)| h * x).sum()
        };
        let [low, low_mid] = [fir(&self.below[0]), fir(&self.below[1])];
        // The three add up to the voice itself.
        let bands = [
            low,
            low_mid - low,
            history[(history.len() - 1) / 2] - low_mid,
        ];
        let [first, second] = [
            self.across_power[0].push(fir(&self.across[0])),
            self.across_power[1].push(fir(&self.across[1])),
        ];
        let shared = [first, first.max(second), second];
        self.delay.push_back(bands);
        let out = self.delay.pop_front().unwrap_or(bands);
        let mut sum = Complex32::new(0.0, 0.0);
        for k in 0..3 {
            let power = self.band_power[k].push(bands[k]).max(shared[k]);
            let target = makeup_db.map_or(0.0, |makeup| {
                let level_db = 10.0 * power.max(1e-12).log10();
                makeup + knee_gain_db(level_db - (COMP_LEVEL_DB[k] - makeup))
            });
            let speed = if target < self.gain_db[k] {
                self.attack
            } else {
                self.release
            };
            self.gain_db[k] += speed * (target - self.gain_db[k]);
            sum += out[k] * 10f32.powf(self.gain_db[k] / 20.0);
        }
        sum
    }
}

/// Streaming speech processor.
pub struct SpeechProcessor {
    gain: f32,
    /// Make-up gain of the compressor (dB); `None` = off.
    compression: Option<f32>,
    hpf: SubAudioHpf,
    rotator: [Biquad; 4],
    eq: [Biquad; 3],
    ddc: FreqXlatingFir,
    compressor: BandCompressor,
    leveller: Leveller,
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
            rotator: std::array::from_fn(|_| Biquad::all_pass(fs, ROTATOR_HZ, ROTATOR_RADIUS)),
            eq: EQ_BANDS.map(|(hz, db)| Biquad::peaking(fs, hz, db)),
            ddc: FreqXlatingFir::new(
                DECIM,
                kaiser_sinc_taps(fs, half, stop, STOPBAND_DB),
                center,
                fs,
            ),
            compressor: BandCompressor::new(center),
            leveller: Leveller::new(
                LEVEL_PEAK,
                LEVEL_LOOK_AHEAD,
                LEVEL_RELEASE_S,
                BASEBAND_RATE_HZ,
            ),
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
        self.compression = db.map(|db| db.clamp(0.0, COMPRESSION_MAX_DB));
    }

    /// Microphone samples at 48 kHz in, as many analytic samples out, upper
    /// sideband, `|z| <= 1`.
    pub fn process(&mut self, mic: &[f32]) -> Vec<Complex32> {
        let mut audio: Vec<f32> = mic.iter().map(|&x| x * self.gain).collect();
        self.hpf.process(&mut audio);
        for section in &mut self.rotator {
            section.process(&mut audio);
        }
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
        for c in &mut z {
            let voice = self.compressor.push(*c, self.compression);
            *c = self.leveller.push(voice, 1.0);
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

    /// The gain curve flattens: above the knee 20 dB more in is 1 dB more out.
    #[test]
    fn the_gain_curve_flattens_with_the_level() {
        assert_eq!(knee_gain_db(-20.0), 0.0);
        assert!((20.0 + knee_gain_db(30.0) - knee_gain_db(10.0) - 1.0).abs() < 1e-3);
        let out: Vec<f32> = (-20..20)
            .map(|db| db as f32 + knee_gain_db(db as f32))
            .collect();
        for w in out.windows(3) {
            assert!(w[1] > w[0], "never less out for more in");
            assert!(w[2] - w[1] <= w[1] - w[0] + 1e-4, "ever flatter");
        }
    }

    /// A whistle has all its power on one frequency and no peaks to hold it
    /// back: it stays well under full power, between two bands too.
    #[test]
    fn a_whistle_stays_near_the_voice() {
        for hz in [700.0, 900.0, 1_300.0, 1_700.0, 2_200.0] {
            let z = run(&tone(hz, 0.1, N), 21.0, Some(13.0));
            let db = 10.0 * mean_power(&z[N / 2..]).log10();
            assert!((-8.0..-3.5).contains(&db), "{hz} Hz: {db:.1} dB");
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

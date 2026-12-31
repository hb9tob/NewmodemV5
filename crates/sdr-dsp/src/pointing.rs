//! Dish pointing: level of the QO-100 lower beacon over the noise, and the
//! tone that tells it by ear.
//!
//! The lower beacon is CW in F1A: one carrier that jumps between two tones
//! [`SHIFT_HZ`] apart, at a constant power. [`PointingMeter`] adds up both
//! tones, so the level does not follow the Morse code, and compares them
//! with the noise under the transponder, where nothing is transmitted.
//!
//! The beacon is present or not by a ratio to that noise, never by a level.

use std::collections::VecDeque;
use std::f64::consts::TAU;
use std::sync::Arc;

use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

use crate::decimator::kaiser_sinc_taps;
use crate::freq_xlating::FreqXlatingFir;
use crate::AUDIO_RATE;

/// Baseband rate of the pointing NCO path (Hz): an integer divisor of every
/// capture rate.
pub const POINTING_RATE_HZ: u32 = 48_000;
/// Bandwidth the SNR is given in (Hz), as for an SSB channel.
pub const SNR_BAND_HZ: f64 = 2_700.0;

/// Distance between the two tones of the beacon (Hz).
const SHIFT_HZ: f64 = 400.0;
/// Half-width of the band that holds one tone with the phase noise of the
/// LNB (Hz).
const TONE_HALF_HZ: f64 = 60.0;
/// Where the noise is measured, from the beacon (Hz): under the
/// transponder.
const NOISE_HZ: (f64, f64) = (-13_000.0, -5_000.0);
/// Spectrum: ~12 Hz bins, half overlapped.
const FFT: usize = 4_096;
const HOP: usize = FFT / 2;
/// Spectra averaged (~0.5 s), and hops between two measurements (~0.13 s).
const AVERAGE: usize = 12;
const EVERY: usize = 3;
/// Power in the two tone bands over the noise there: mean 1 without a
/// signal, about 1.4 at most over the widest search.
const PRESENT_MIN: f64 = 1.7;

/// The pointing NCO: brings `center_hz` (from the capture centre) to DC and
/// decimates to [`POINTING_RATE_HZ`]. `input_rate_hz` must be a multiple.
pub fn pointing_ddc(input_rate_hz: u32, center_hz: f32) -> FreqXlatingFir {
    let fs = input_rate_hz as f32;
    FreqXlatingFir::new(
        (input_rate_hz / POINTING_RATE_HZ) as usize,
        kaiser_sinc_taps(fs, 15_000.0, 24_000.0, 60.0),
        center_hz,
        fs,
    )
}

/// SNR of the lower beacon in a baseband centred on its nominal frequency.
pub struct PointingMeter {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    pending: Vec<Complex32>,
    /// Last power spectra, lowest frequency first.
    spectra: VecDeque<Vec<f32>>,
    since: usize,
}

impl Default for PointingMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl PointingMeter {
    pub fn new() -> Self {
        Self {
            fft: FftPlanner::new().plan_fft_forward(FFT),
            window: (0..FFT)
                .map(|i| 0.5 - 0.5 * (TAU * (i as f64 + 0.5) / FFT as f64).cos() as f32)
                .collect(),
            pending: Vec::new(),
            spectra: VecDeque::new(),
            since: 0,
        }
    }

    /// Forget the past: the baseband jumped.
    pub fn clear(&mut self) {
        self.pending.clear();
        self.spectra.clear();
        self.since = 0;
    }

    /// Take the next samples, the beacon being within +-`half_range_hz` of
    /// the centre. Returns the last measurement when there is a new one: the
    /// SNR (dB in [`SNR_BAND_HZ`]), or `None` inside without a beacon.
    pub fn push(&mut self, iq: &[[f32; 2]], half_range_hz: f64) -> Option<Option<f32>> {
        self.pending
            .extend(iq.iter().map(|s| Complex32::new(s[0], s[1])));
        let mut measured = None;
        let mut start = 0;
        while self.pending.len() - start >= FFT {
            let mut buf: Vec<Complex32> = self.pending[start..start + FFT]
                .iter()
                .zip(&self.window)
                .map(|(&x, &w)| x * w)
                .collect();
            start += HOP;
            self.fft.process(&mut buf);
            buf.rotate_right(FFT / 2);
            if self.spectra.len() == AVERAGE {
                self.spectra.pop_front();
            }
            self.spectra
                .push_back(buf.iter().map(|z| z.norm_sqr()).collect());
            self.since += 1;
            if self.spectra.len() == AVERAGE && self.since >= EVERY {
                self.since = 0;
                measured = Some(self.measure(half_range_hz));
            }
        }
        self.pending.drain(..start);
        measured
    }

    fn measure(&self, half_range_hz: f64) -> Option<f32> {
        let mean: Vec<f64> = (0..FFT)
            .map(|k| self.spectra.iter().map(|s| f64::from(s[k])).sum::<f64>() / AVERAGE as f64)
            .collect();
        let bin_hz = f64::from(POINTING_RATE_HZ) / FFT as f64;
        let bin = |hz: f64| (hz / bin_hz).round() as i64 + FFT as i64 / 2;

        let mut noise = mean[bin(NOISE_HZ.0) as usize..bin(NOISE_HZ.1) as usize].to_vec();
        let mid = noise.len() / 2;
        let noise = *noise.select_nth_unstable_by(mid, f64::total_cmp).1;
        if noise.is_nan() || noise <= 0.0 {
            return None;
        }

        // Which of the two tones is the nominal frequency does not matter:
        // the lower one is searched from a shift below.
        let half = (TONE_HALF_HZ / bin_hz) as i64;
        let shift = (SHIFT_HZ / bin_hz).round() as i64;
        let band = |k: i64| -> f64 { mean[(k - half) as usize..=(k + half) as usize].iter().sum() };
        let best = (bin(-half_range_hz - SHIFT_HZ)..=bin(half_range_hz))
            .map(|k| band(k) + band(k + shift))
            .fold(0.0, f64::max)
            / noise;
        let floor = 2.0 * (2 * half + 1) as f64;
        // Signal power over the noise of one bin, both seen through the same
        // window, then over the noise of the reference band.
        (best >= PRESENT_MIN * floor)
            .then(|| (10.0 * ((best - floor) * bin_hz / SNR_BAND_HZ).log10()) as f32)
    }
}

/// Pitch at [`TONE_SNR_DB`]`.0` and span of the SNR told by ear (dB).
const TONE_HZ: f64 = 300.0;
const TONE_SNR_DB: (f64, f64) = (-12.0, 28.0);
/// The pitch doubles every so many dB.
const TONE_OCTAVE_DB: f64 = 10.0;
const TONE_AMPLITUDE: f64 = 0.5;
/// Time constants of the pitch and of the loudness, against clicks (s).
const GLIDE_S: f64 = 0.05;
const FADE_S: f64 = 0.005;
/// Without a beacon: a short low beep, to tell that the search goes on (s).
const BEEP_EVERY_S: f64 = 2.0;
const BEEP_S: f64 = 0.08;

/// Pitch for an SNR (Hz): the better the pointing, the higher.
pub fn tone_hz(snr_db: f32) -> f64 {
    let db = f64::from(snr_db).clamp(TONE_SNR_DB.0, TONE_SNR_DB.1) - TONE_SNR_DB.0;
    TONE_HZ * 2f64.powf(db / TONE_OCTAVE_DB)
}

/// The pointing tone, at [`AUDIO_RATE`].
pub struct PointingTone {
    hz: f64,
    gain: f64,
    phase: f64,
    /// Time in the beep period (s).
    clock_s: f64,
}

impl Default for PointingTone {
    fn default() -> Self {
        Self::new()
    }
}

impl PointingTone {
    pub fn new() -> Self {
        Self {
            hz: TONE_HZ,
            gain: 0.0,
            phase: 0.0,
            clock_s: 0.0,
        }
    }

    /// Next `n` samples for the present SNR (`None`: no beacon).
    pub fn next(&mut self, n: usize, snr_db: Option<f32>) -> Vec<f32> {
        let dt = 1.0 / f64::from(AUDIO_RATE);
        let hz = snr_db.map_or(TONE_HZ / 1.5, tone_hz);
        (0..n)
            .map(|_| {
                self.clock_s = (self.clock_s + dt) % BEEP_EVERY_S;
                let on = snr_db.is_some() || self.clock_s < BEEP_S;
                let level = if on { TONE_AMPLITUDE } else { 0.0 };
                self.hz += (hz - self.hz) * dt / GLIDE_S;
                self.gain += (level - self.gain) * dt / FADE_S;
                self.phase = (self.phase + TAU * self.hz * dt) % TAU;
                (self.gain * self.phase.sin()) as f32
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Noise(u64);
    impl Noise {
        fn u(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }
        fn next(&mut self) -> Complex32 {
            let r = (-(1.0 - self.u()).ln()).sqrt() as f32;
            Complex32::from_polar(r, std::f32::consts::TAU * self.u() as f32)
        }
    }

    /// `seconds` of an F1A beacon in noise of unit power, `offset_hz` off;
    /// 0.1 s dots, `None` = noise only.
    fn signal(snr_db: Option<f64>, offset_hz: f64, seconds: f64, seed: u64) -> Vec<[f32; 2]> {
        let fs = f64::from(POINTING_RATE_HZ);
        let amp = snr_db.map_or(0.0, |s| (10f64.powf(s / 10.0) * SNR_BAND_HZ / fs).sqrt());
        let mut noise = Noise(seed);
        let mut keys = Noise(seed + 1);
        let (mut phase, mut mark) = (0.0f64, false);
        (0..(seconds * fs) as usize)
            .map(|i| {
                if i % (fs as usize / 10) == 0 {
                    mark = keys.u() < 0.5;
                }
                let hz = offset_hz + if mark { SHIFT_HZ } else { 0.0 };
                phase = (phase + TAU * hz / fs) % TAU;
                let z = noise.next() + Complex32::from_polar(amp as f32, phase as f32);
                [z.re, z.im]
            })
            .collect()
    }

    fn levels(iq: &[[f32; 2]], half_range_hz: f64) -> Vec<Option<f32>> {
        let mut m = PointingMeter::new();
        iq.chunks(2_400)
            .filter_map(|c| m.push(c, half_range_hz))
            .collect()
    }

    #[test]
    fn reads_the_snr_steadily_whatever_the_keying() {
        for (snr, spread) in [(-8.0, 3.0), (0.0, 1.5), (10.0, 0.8), (25.0, 0.6)] {
            for (offset, half) in [(-400.0, 200.0), (150.0, 200.0), (-3_600.0, 4_000.0)] {
                let seen = levels(&signal(Some(snr), offset, 10.0, 7), half);
                assert!(seen.len() > 60, "{}", seen.len());
                let got: Vec<f32> = seen.iter().flatten().copied().collect();
                assert_eq!(got.len(), seen.len(), "{snr} dB at {offset} Hz lost");
                let mean = got.iter().sum::<f32>() / got.len() as f32;
                let worst = got.iter().map(|g| (g - mean).abs()).fold(0.0, f32::max);
                println!("{snr} dB at {offset} Hz: {mean:.2} dB, +-{worst:.2}");
                assert!((f64::from(mean) - snr).abs() < 0.8, "{snr}: {mean}");
                assert!(f64::from(worst) < spread, "{snr}: {worst}");
            }
        }
    }

    #[test]
    fn noise_alone_is_no_beacon() {
        for half in [200.0, 4_000.0] {
            let seen = levels(&signal(None, 0.0, 300.0, 3), half);
            let wrong = seen.iter().flatten().count();
            assert_eq!(wrong, 0, "{wrong} of {} at +-{half} Hz", seen.len());
        }
    }

    #[test]
    fn follows_the_dish_within_a_second() {
        let mut iq = signal(Some(0.0), 0.0, 3.0, 5);
        iq.extend(signal(Some(15.0), 0.0, 1.0, 6));
        let last = levels(&iq, 200.0).pop().unwrap().unwrap();
        assert!((last - 15.0).abs() < 1.0, "{last}");
    }

    fn pitch(samples: &[f32]) -> f64 {
        let rising = samples
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        rising as f64 * f64::from(AUDIO_RATE) / samples.len() as f64
    }

    #[test]
    fn pitch_rises_with_the_snr() {
        let mut last = 0.0;
        for snr in (-12..=28).step_by(4) {
            let mut tone = PointingTone::new();
            tone.next(24_000, Some(snr as f32));
            let hz = pitch(&tone.next(48_000, Some(snr as f32)));
            assert!((hz - tone_hz(snr as f32)).abs() < 2.0, "{snr} dB: {hz} Hz");
            assert!(hz > last * 1.2, "{snr} dB: {hz} Hz after {last}");
            last = hz;
        }
    }

    #[test]
    fn only_short_beeps_without_a_beacon() {
        let audio = PointingTone::new().next(4 * 48_000, None);
        let loud = audio.iter().filter(|s| s.abs() > 0.05).count();
        assert!((4_000..14_000).contains(&loud), "{loud}");
    }
}

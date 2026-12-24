//! Receiver of the probe (`docs/V5_CONNECTED_SPEC.md` section 8): for each
//! segment, the MER an equalised receiver would have in the band of each
//! symbol rate of the transfer profiles.
//!
//! The received probe is compared with the transmitted one, bin by bin
//! ([`coherent_snr`]): what a linear channel does not explain is noise,
//! the products of a saturated transmitter included. The SNR per bin is
//! carried over to the pulse shape of each symbol rate at the same
//! transmitted power, and combined as a linear MMSE equaliser does:
//! `1 / (1 + MER) = mean of 1 / (1 + snr)` over the Nyquist band, the
//! aliases of the roll-off added.

use std::f64::consts::PI;

use v5_dsp::coherence::coherent_snr;
use v5_dsp::farrow::interp;
use v5_dsp::types::AUDIO_RATE;

use crate::connected::{head_to_element_samples, transfer_profiles};
use crate::modulate::symbol0_sample;
use crate::probe::{probe_waveform, shaped, PROBE_LEVELS_DB, PROBE_SEGMENT_SYMS};
use crate::profile::Profile;
use crate::rx::short::ShortFrame;
use crate::rx::window::SampleIndex;

/// Window of the spectra (samples): 47 Hz bins, 21 ms, much longer than the
/// response of a voice channel; 13 windows per segment.
const N_FFT: usize = 1024;
/// Roll-off of the probe under which its bins say nothing.
const MIN_SHAPE: f64 = 0.05;

/// MER in the band of one symbol rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BandMer {
    /// Samples per symbol of the profiles it stands for.
    pub sps: usize,
    pub mer_db: f64,
}

/// One segment of a received probe.
#[derive(Clone, Debug, PartialEq)]
pub struct SegmentMer {
    /// Level relative to the sender's present one (dB).
    pub level_db: f32,
    /// One entry per symbol rate of the transfer profiles, slowest first.
    pub bands: Vec<BandMer>,
}

/// Decoder of the probe: precomputed tables only.
pub struct ProbeDecoder {
    /// The transmitted probe, every segment at the same level.
    reference: Vec<f32>,
    /// One profile per symbol rate: they share centre and roll-off.
    rates: Vec<&'static Profile>,
}

impl Default for ProbeDecoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Power spectrum of the pulses of `p` at audio frequency `f`, 1 at the
/// centre (raised cosine).
fn shape(p: &Profile, f: f64) -> f64 {
    let x = (f - p.centre_hz).abs() / p.symbol_rate();
    let (lo, hi) = ((1.0 - p.beta) / 2.0, (1.0 + p.beta) / 2.0);
    if x <= lo {
        1.0
    } else if x >= hi {
        0.0
    } else {
        (1.0 + (PI * (x - lo) / p.beta).cos()) / 2.0
    }
}

/// MER of `p` from the SNR per bin of the probe.
fn band_mer_db(p: &Profile, snr: &[f64]) -> f64 {
    let w = probe_waveform();
    let rs = p.symbol_rate();
    let bin_hz = AUDIO_RATE as f64 / N_FFT as f64;
    let at = |f: f64| -> f64 {
        let seen = shape(w, f);
        if seen < MIN_SHAPE {
            return 0.0;
        }
        let x = f / bin_hz;
        let k = x as usize;
        let s = snr[k] + (snr[k + 1] - snr[k]) * x.fract();
        s * w.symbol_rate() / rs * shape(p, f) / seen
    };
    let n = (rs / bin_hz).ceil() as usize;
    let share: f64 = (0..n)
        .map(|i| p.centre_hz + ((i as f64 + 0.5) / n as f64 - 0.5) * rs)
        .map(|f| 1.0 / (1.0 + at(f) + at(f - rs) + at(f + rs)))
        .sum::<f64>()
        / n as f64;
    10.0 * (1.0 / share - 1.0).max(1e-3).log10()
}

impl ProbeDecoder {
    pub fn new() -> Self {
        let mut rates: Vec<&'static Profile> = Vec::new();
        for p in transfer_profiles() {
            if rates.iter().all(|r| r.sps != p.sps) {
                rates.push(p);
            }
        }
        rates.sort_by_key(|p| std::cmp::Reverse(p.sps));
        Self {
            reference: shaped(&[1.0; PROBE_LEVELS_DB.len()]),
            rates,
        }
    }

    /// Stream position from which the probe behind `head` can be measured.
    pub fn ready_at(&self, head: &ShortFrame) -> SampleIndex {
        let (start, step) = self.place(head);
        (start + self.reference.len() as f64 * step).ceil() as SampleIndex + 3
    }

    /// Received position of reference sample 0, received samples per
    /// transmitted one.
    fn place(&self, head: &ShortFrame) -> (f64, f64) {
        let w = probe_waveform();
        let step = 1.0 + head.sfo_ppm * 1e-6;
        let d = head_to_element_samples(w) - symbol0_sample(w) as f64;
        (head.start + d * step, step)
    }

    /// The segments of the probe behind `head`, from `samples` (first one =
    /// stream sample `t0`). Segments that are not entirely in the window are
    /// left out.
    pub fn measure(&self, samples: &[f32], t0: SampleIndex, head: &ShortFrame) -> Vec<SegmentMer> {
        let w = probe_waveform();
        let (start, step) = self.place(head);
        let len = PROBE_SEGMENT_SYMS * w.sps;
        PROBE_LEVELS_DB
            .iter()
            .enumerate()
            .filter_map(|(i, &level_db)| {
                // Half a symbol before the first symbol of the segment.
                let a = symbol0_sample(w) + i * len - w.sps / 2;
                let at = |n: usize| start + (a + n) as f64 * step - t0 as f64;
                if at(0) < 1.0 || at(len) + 2.0 >= samples.len() as f64 {
                    return None;
                }
                let rx: Vec<f32> = (0..len).map(|n| interp(samples, at(n))).collect();
                let snr = coherent_snr(&rx, &self.reference[a..a + len], N_FFT);
                Some(SegmentMer {
                    level_db,
                    bands: self
                        .rates
                        .iter()
                        .map(|p| BandMer {
                            sps: p.sps,
                            mer_db: band_mer_db(p, &snr),
                        })
                        .collect(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_rates_slowest_first() {
        let sps: Vec<usize> = ProbeDecoder::new().rates.iter().map(|p| p.sps).collect();
        assert_eq!(sps, [24, 20, 18]);
        for p in transfer_profiles() {
            let r = ProbeDecoder::new();
            let r = r.rates.iter().find(|r| r.sps == p.sps).unwrap();
            assert_eq!((p.centre_hz, p.beta), (r.centre_hz, r.beta), "{}", p.name);
        }
    }

    #[test]
    fn flat_snr_becomes_the_mer_of_each_rate() {
        // Flat noise: the SNR per bin follows the pulse shape of the probe.
        let bin_hz = AUDIO_RATE as f64 / N_FFT as f64;
        let snr: Vec<f64> = (0..=N_FFT / 2)
            .map(|k| 100.0 * shape(probe_waveform(), k as f64 * bin_hz))
            .collect();
        for p in ProbeDecoder::new().rates {
            // Same power over fewer symbols: more energy per symbol.
            let want = 20.0 + 10.0 * (2400.0 * 10.0 / 9.0 / p.symbol_rate()).log10();
            let got = band_mer_db(p, &snr);
            assert!((got - want).abs() < 0.3, "{}: {got} for {want}", p.name);
        }
    }
}

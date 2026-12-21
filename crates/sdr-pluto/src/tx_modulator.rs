//! Burst modulators of the Pluto TX: 48 kHz audio to blocks of S16 I/Q in
//! the wire format of `cf-ad9361-dds-core-lpc`.

use num_complex::Complex32;

use sdr_core::telemetry::DemodMode;
use sdr_dsp::ctcss_gen::CtcssToneGen;
use sdr_dsp::decimator::PolyphaseDecimator;
use sdr_dsp::interpolator::PolyphaseInterpolator;
use sdr_dsp::pm_mod::PhaseMod;
use sdr_dsp::{filter_burst, ssb_tx_analytic_taps, ssb_tx_interp_taps, Sideband, AUDIO_RATE};

use crate::device::{NegotiatedRate, PlutoSession};
use crate::xit::Xit;

/// Audio samples per TX block: ~21 ms at 48 kHz (49 KB on the wire at
/// 576 kHz), short enough that a full-duplex RX READBUF never waits long
/// behind a WRITEBUF on the shared iiod link. The IIO buffer holds exactly
/// one block, so no padding ever reaches the DAC.
pub(crate) const BLOCK_AUDIO_SAMPLES: usize = 1024;

/// Bytes per scan cycle on Pluto TX: I (i16 LE) + Q (i16 LE).
pub(crate) const BYTES_PER_SCAN: usize = 4;

/// Widest SSB TX filter (Hz): the 2.7 kHz QO-100 narrowband channel.
pub const TX_SSB_BANDWIDTH_MAX_HZ: f32 = 2700.0;

/// I/Q scale of the constant-envelope FM signal, with a margin below
/// `i16::MAX`.
pub(crate) const FM_SCALE: f32 = 32_000.0;

/// Peak of the SSB I/Q, as a fraction of the DAC full scale. SSB is linear:
/// the radiated power follows the digital level, so the peak of the whole
/// burst goes near full scale, without clipping (it would splatter over the
/// neighbouring QO-100 channels). The RF attenuation sets the power.
const SSB_PEAK_TARGET: f32 = 0.92;

/// I/Q scale of an SSB signal whose peaks are at 1.
pub(crate) const SSB_FULL_SCALE: f32 = SSB_PEAK_TARGET * i16::MAX as f32;

/// Analytic signal at the audio rate to I/Q on the wire.
pub(crate) struct SsbUpconverter {
    /// Scale to the DAC range.
    scale: f32,
    interp_re: PolyphaseInterpolator,
    interp_im: PolyphaseInterpolator,
    xit: Xit,
}

impl SsbUpconverter {
    pub(crate) fn new(rate: &NegotiatedRate, scale: f32) -> Self {
        let taps = ssb_tx_interp_taps(rate.sample_rate_hz as u32);
        Self {
            scale,
            interp_re: PolyphaseInterpolator::with_taps(taps.clone(), rate.ratio),
            interp_im: PolyphaseInterpolator::with_taps(taps, rate.ratio),
            xit: Xit::new(rate.sample_rate_hz as f64),
        }
    }

    pub(crate) fn block(&mut self, z: &[Complex32]) -> Vec<u8> {
        // Real taps keep the signal analytic and reject the images.
        let re = self
            .interp_re
            .process(&z.iter().map(|c| c.re).collect::<Vec<_>>());
        let im = self
            .interp_im
            .process(&z.iter().map(|c| c.im).collect::<Vec<_>>());
        let mut iq: Vec<Complex32> = re
            .iter()
            .zip(&im)
            .map(|(&i, &q)| Complex32::new(i, q) * self.scale)
            .collect();
        self.xit.apply(&mut iq);
        to_wire(iq.iter().map(|c| (c.re, c.im)))
    }
}

/// One burst ready to be sent, block by block.
pub(crate) struct Modulator {
    ratio: usize,
    samples: usize,
    kind: Kind,
}

enum Kind {
    Fm {
        audio: Vec<f32>,
        ctcss: Option<CtcssToneGen>,
        interp: PolyphaseInterpolator,
        pm: PhaseMod,
        xit: Xit,
    },
    Ssb {
        /// Analytic signal at the audio rate.
        z: Vec<Complex32>,
        up: SsbUpconverter,
    },
}

impl Modulator {
    pub(crate) fn new(session: &PlutoSession, audio: Vec<f32>) -> Self {
        let ratio = session.negotiated_rate.ratio;
        let if_rate = session.negotiated_rate.sample_rate_hz as u32;
        let samples = audio.len();
        let kind = match session.config.rx_demod_mode {
            DemodMode::Nbfm => {
                let taps = PolyphaseDecimator::hamming_sinc_taps(
                    if_rate as f32,
                    AUDIO_RATE as f32 / 2.0,
                    99,
                );
                // `k_p` scales linearly from its 5 kHz calibration.
                let k_p = (session.tx_deviation_hz / 5000.0) * PhaseMod::DEFAULT_K_P;
                Kind::Fm {
                    audio,
                    ctcss: (session.ctcss_freq_hz > 0.0).then(|| {
                        CtcssToneGen::new(
                            session.ctcss_freq_hz,
                            AUDIO_RATE as f32,
                            session.ctcss_level,
                        )
                    }),
                    interp: PolyphaseInterpolator::with_taps(taps, ratio),
                    pm: PhaseMod::new(k_p),
                    xit: Xit::new(session.negotiated_rate.sample_rate_hz as f64),
                }
            }
            DemodMode::SsbUsb => {
                // The TX filter follows the RX preset up to the 2.7 kHz
                // channel: a receiver opened wider never widens the uplink.
                let bandwidth = session
                    .config
                    .rx_ssb_bandwidth_hz
                    .min(TX_SSB_BANDWIDTH_MAX_HZ);
                let z = filter_burst(&ssb_tx_analytic_taps(bandwidth, Sideband::Usb), &audio);
                let peak = z.iter().fold(0.0f32, |m, c| m.max(c.norm()));
                let scale = if peak > 1e-6 {
                    SSB_FULL_SCALE / peak
                } else {
                    0.0
                };
                Kind::Ssb {
                    z,
                    up: SsbUpconverter::new(&session.negotiated_rate, scale),
                }
            }
        };
        Self {
            ratio,
            samples,
            kind,
        }
    }

    /// Audio samples of the burst.
    pub(crate) fn samples(&self) -> usize {
        self.samples
    }

    /// I/Q pairs per block.
    pub(crate) fn block_iq_samples(&self) -> usize {
        BLOCK_AUDIO_SAMPLES * self.ratio
    }

    /// The block of the burst that starts at audio sample `from`, silence
    /// past its end. Silence is the bare carrier in FM (with the CTCSS
    /// tone), nothing at all in SSB.
    pub(crate) fn block(&mut self, from: usize) -> Vec<u8> {
        match &mut self.kind {
            Kind::Fm {
                audio,
                ctcss,
                interp,
                pm,
                xit,
            } => {
                let mut block = take_block(audio, from, 0.0);
                if let Some(tone) = ctcss {
                    tone.process_add(&mut block);
                }
                let baseband = interp.process(&block);
                let mut iq = vec![Complex32::new(0.0, 0.0); baseband.len()];
                pm.process(&baseband, &mut iq);
                xit.apply(&mut iq);
                to_wire(iq.iter().map(|c| (c.re * FM_SCALE, c.im * FM_SCALE)))
            }
            Kind::Ssb { z, up } => up.block(&take_block(z, from, Complex32::new(0.0, 0.0))),
        }
    }

    /// A block of silence.
    pub(crate) fn silence(&mut self) -> Vec<u8> {
        self.block(self.samples)
    }
}

/// `BLOCK_AUDIO_SAMPLES` items of `signal` from `from`, padded with `pad`.
fn take_block<T: Copy>(signal: &[T], from: usize, pad: T) -> Vec<T> {
    let start = from.min(signal.len());
    let end = (start + BLOCK_AUDIO_SAMPLES).min(signal.len());
    let mut block = signal[start..end].to_vec();
    block.resize(BLOCK_AUDIO_SAMPLES, pad);
    block
}

/// Interleaved S16 LE I/Q.
fn to_wire(iq: impl Iterator<Item = (f32, f32)>) -> Vec<u8> {
    iq.flat_map(|(i, q)| {
        // A float to integer cast saturates.
        let [a, b] = (i.round() as i16).to_le_bytes();
        let [c, d] = (q.round() as i16).to_le_bytes();
        [a, b, c, d]
    })
    .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::device::{NegotiatedRate, PlutoConfig};

    pub(crate) fn session(mode: DemodMode, ctcss_freq_hz: f32) -> PlutoSession {
        let config = PlutoConfig {
            rx_demod_mode: mode,
            ctcss_freq_hz,
            ..PlutoConfig::default()
        };
        PlutoSession::new(&config, NegotiatedRate::PREFERRED)
    }

    fn amplitudes(wire: &[u8]) -> Vec<f32> {
        wire.chunks_exact(4)
            .map(|b| {
                let i = i16::from_le_bytes([b[0], b[1]]) as f32;
                let q = i16::from_le_bytes([b[2], b[3]]) as f32;
                i.hypot(q)
            })
            .collect()
    }

    fn tone(len: usize) -> Vec<f32> {
        (0..len)
            .map(|k| 0.3 * (std::f32::consts::TAU * 1500.0 * k as f32 / 48_000.0).sin())
            .collect()
    }

    #[test]
    fn ssb_peaks_near_full_scale_and_its_silence_is_nothing() {
        let mut m = Modulator::new(&session(DemodMode::SsbUsb, 0.0), tone(10_000));
        assert_eq!(m.samples(), 10_000);
        assert!(m.silence().iter().all(|&b| b == 0));
        let mut peak = 0.0f32;
        for from in (0..10_000).step_by(BLOCK_AUDIO_SAMPLES) {
            let block = m.block(from);
            assert_eq!(block.len(), m.block_iq_samples() * BYTES_PER_SCAN);
            peak = amplitudes(&block).into_iter().fold(peak, f32::max);
        }
        let full = i16::MAX as f32;
        assert!((0.85 * full..full).contains(&peak), "peak {peak}");
    }

    #[test]
    fn fm_keeps_its_carrier_during_silence() {
        for ctcss in [0.0, 67.0] {
            let mut m = Modulator::new(&session(DemodMode::Nbfm, ctcss), tone(2_000));
            for block in [m.silence(), m.block(0), m.block(1024), m.silence()] {
                let worst = amplitudes(&block)
                    .into_iter()
                    .map(|a| (a - FM_SCALE).abs())
                    .fold(0.0, f32::max);
                assert!(worst < 2.0, "envelope off by {worst}");
            }
        }
    }
    /// Mean frequency (Hz) of the I/Q on the wire, from the phase steps.
    fn wire_freq(wire: &[u8], rate: f64) -> f64 {
        let iq: Vec<Complex32> = wire
            .chunks_exact(4)
            .map(|b| {
                Complex32::new(
                    i16::from_le_bytes([b[0], b[1]]) as f32,
                    i16::from_le_bytes([b[2], b[3]]) as f32,
                )
            })
            .collect();
        let turns: f64 = iq
            .windows(2)
            .map(|w| f64::from((w[1] * w[0].conj()).arg()))
            .sum::<f64>()
            / std::f64::consts::TAU;
        turns * rate / (iq.len() - 1) as f64
    }

    /// The XIT moves the SSB signal from the next block on, during the
    /// burst. (The only test that sets it: the value is program-wide.)
    #[test]
    fn xit_moves_the_signal_during_the_burst() {
        let s = session(DemodMode::SsbUsb, 0.0);
        let rate = s.negotiated_rate.sample_rate_hz as f64;
        let mut m = Modulator::new(&s, tone(20_000));
        m.block(4_096 - BLOCK_AUDIO_SAMPLES); // interpolator history
        let before = wire_freq(&m.block(4_096), rate);
        crate::xit::set_xit_hz(250.0);
        let after = wire_freq(&m.block(4_096 + BLOCK_AUDIO_SAMPLES), rate);
        crate::xit::set_xit_hz(0.0);
        assert!((before - 1_500.0).abs() < 2.0, "{before}");
        assert!((after - 1_750.0).abs() < 2.0, "{after}");
    }
}

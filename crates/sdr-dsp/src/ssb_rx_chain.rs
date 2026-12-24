//! Canonical SSB (USB-data) SDR RX chain — the linear-modulation
//! counterpart of [`NbfmRxChain`](crate::nbfm_rx_chain::NbfmRxChain),
//! shared by every backend the same way.
//!
//! Built for the QO-100 ground rehearsal: receive a raw xAPSK modem
//! signal transmitted as USB-data SSB (no FM carrier), and hand the
//! existing modem RX **exactly the real audio it already expects** — the
//! data sitting on its native audio carrier (1100 Hz today). That makes
//! the SDR front-end and a real SSB transceiver's AF output interchange-
//! able: one decoder, two front-ends.
//!
//! ```text
//! I/Q at input_rate_hz
//!   → FreqXlatingFir(decim, kaiser_lpf, lo_offset_hz, input_rate_hz)
//!         ↪ NCO brings the suppressed carrier f_sc down to DC
//!         ↪ LPF rejects adjacent channels, decimates to AUDIO_RATE
//!   → ComplexFir(analytic_bandpass)  [keeps the sideband, rejects image]
//!   → Re{·}                          [→ real audio, wanted sideband only]
//!   → SubAudioHpf (200 Hz)           [kills carrier / DC residual]
//!   → 48 kHz f32 mono audio (data at its native ~1100 Hz)
//! ```
//!
//! RX audio shift: the NCO can sit `audio_shift_hz` below the suppressed
//! carrier (the "LO tuned lower"), so a signal `f` above the carrier comes
//! out at `f + audio_shift_hz`. With a filter opened accordingly
//! (`ssb_bandwidth_hz` up to [`SSB_BANDWIDTH_MAX_HZ`]), a received band
//! carried low by a negative carrier offset stays clear of the low audio
//! edge. The tuned (displayed) frequency is unchanged.
//!
//! Deliberately **no de-emphasis** (SSB carries none) — that's the only
//! structural difference from the NBFM chain besides the demod stage.
//! `NbfmRxChain` and its blocks are not touched; this is an additive,
//! parallel chain selected by [`RxChain`](crate::rx_chain::RxChain).

use num_complex::Complex32;

use crate::audio_filters::SubAudioHpf;
use crate::complex_fir::{analytic_bandpass_taps, ComplexFir, Sideband};
use crate::decimator::kaiser_sinc_taps;
use crate::freq_xlating::FreqXlatingFir;
use crate::nbfm_rx_chain::{AUDIO_MARGIN_HZ, DEFAULT_STOPBAND_DB, TRANSITION_RATIO};
use crate::AUDIO_RATE;

/// Lowest audio frequency the chain passes (Hz, -3 dB): corner of its
/// high-pass, which cleans up the carrier and DC.
pub const SSB_LOW_HZ: f32 = 200.0;

/// Highest audio frequency a chain of this channel bandwidth passes flat
/// (Hz): the bandwidth is the width of the received band, from
/// [`SSB_LOW_HZ`] up, as on a transceiver.
pub fn ssb_high_hz(ssb_bandwidth_hz: f32) -> f32 {
    SSB_LOW_HZ + ssb_bandwidth_hz.min(SSB_BANDWIDTH_MAX_HZ)
}

/// Lower edge of the analytic band-pass, in Hz. Kept low (the
/// `SubAudioHpf` at [`SSB_LOW_HZ`] does the final carrier/DC cleanup); the analytic
/// filter's real job is rejecting the negative-frequency image, so this
/// only has to clear the suppressed-carrier line at DC.
pub const DEFAULT_AUDIO_LOW_EDGE_HZ: f32 = 100.0;

/// Widest SSB channel bandwidth the chain builds (Hz): the presets are
/// 2200 / 2400 / 2700 (transceiver-like), 3600, 5500 and 7000 (SDR receiver
/// with an RX audio shift). A wider request is clamped to it.
pub const SSB_BANDWIDTH_MAX_HZ: f32 = 7000.0;

/// SSB channel bandwidth presets (Hz) offered to the operator.
pub const SSB_BANDWIDTH_PRESETS_HZ: [f32; 6] = [2200.0, 2400.0, 2700.0, 3600.0, 5500.0, 7000.0];

/// Configuration for [`SsbRxChain`]. Mirrors
/// [`NbfmRxChainConfig`](crate::nbfm_rx_chain::NbfmRxChainConfig) so the
/// two chains plug into the same orchestration.
#[derive(Debug, Clone)]
pub struct SsbRxChainConfig {
    /// Input I/Q rate, Hz. Must be an integer multiple of [`AUDIO_RATE`]
    /// (same constraint as the NBFM chain).
    pub input_rate_hz: u32,
    /// SSB channel bandwidth, Hz — the width of the received audio band,
    /// from [`SSB_LOW_HZ`] to [`ssb_high_hz`], at most
    /// [`SSB_BANDWIDTH_MAX_HZ`] (clamped). Presets
    /// [`SSB_BANDWIDTH_PRESETS_HZ`]; default 2700 (QO-100 allows 2.7 kHz
    /// anywhere).
    pub ssb_bandwidth_hz: f32,
    /// RX audio shift, Hz: the NCO sits this much below the suppressed
    /// carrier, so a signal `f` above the carrier lands at audio
    /// `f + audio_shift_hz`. 0 = transceiver-like audio.
    pub audio_shift_hz: f32,
    /// LO-offset compensation, Hz. **Same sign convention as the NBFM
    /// chain**: positive when the hardware LO was programmed above the
    /// user's target; the NCO multiplies by `exp(+j·2π·lo_offset·n/fs)`
    /// to bring the wanted signal back to DC. 0 on Pluto (hardware DC
    /// comp), +75 000 on SDRplay, +250 000 on RTL-SDR.
    pub lo_offset_hz: f32,
    /// Which sideband to keep. `Usb` today.
    pub sideband: Sideband,
    /// Lower edge of the analytic band-pass, Hz. [`DEFAULT_AUDIO_LOW_EDGE_HZ`].
    pub audio_low_edge_hz: f32,
    /// Channel + image-rejection stop-band depth, dB. [`DEFAULT_STOPBAND_DB`].
    pub stopband_db: f32,
}

impl SsbRxChainConfig {
    /// Build a USB config with the defaults filled in. The caller picks
    /// the rate, bandwidth, LO offset (backend-dependent) and RX audio
    /// shift (station setting).
    pub fn new(
        input_rate_hz: u32,
        ssb_bandwidth_hz: f32,
        lo_offset_hz: f32,
        audio_shift_hz: f32,
    ) -> Self {
        Self {
            input_rate_hz,
            ssb_bandwidth_hz,
            audio_shift_hz,
            lo_offset_hz,
            sideband: Sideband::Usb,
            audio_low_edge_hz: DEFAULT_AUDIO_LOW_EDGE_HZ,
            stopband_db: DEFAULT_STOPBAND_DB,
        }
    }
}

/// Stateful SSB RX chain. Same lifecycle as
/// [`NbfmRxChain`](crate::nbfm_rx_chain::NbfmRxChain): construct once,
/// feed `Complex32` chunks via [`Self::process`] for 48 kHz mono f32
/// audio. Internal state crosses chunk boundaries.
pub struct SsbRxChain {
    /// Channel-select: NCO + LPF + decim from `input_rate_hz` to
    /// AUDIO_RATE. Identical block + sign convention as the NBFM chain.
    xlating: FreqXlatingFir,
    /// One-sided analytic band-pass at audio rate — selects the wanted
    /// sideband, rejects the image. This is the SSB-specific stage.
    analytic: ComplexFir,
    /// CTCSS/DC reject — kills the suppressed-carrier line and any DC
    /// residual. Reused verbatim from the NBFM chain.
    hpf: SubAudioHpf,
    /// Scratch for the real-part audio so `process` doesn't allocate it
    /// per call.
    audio_scratch: Vec<f32>,
    /// Cached input rate for [`Self::set_channel_freq`].
    input_rate_hz: f32,
    /// RX audio shift (Hz) the NCO sits below the tuned carrier.
    audio_shift_hz: f32,
    /// Mean `|baseband|²` of the last `process` — the channel-selected
    /// power feeding the S-meter (identical semantics to the NBFM chain).
    last_channel_power: f32,
    /// Peak analytic-envelope `|z|` of the last `process` — a **linear**
    /// level (the FM excursion meter is meaningless for SSB). Read-only
    /// side-channel for the Radio-tab level meter.
    last_level_peak: f32,
    /// RMS analytic-envelope of the last `process`.
    last_level_rms: f32,
}

impl SsbRxChain {
    /// Build the chain. Panics if `input_rate_hz` isn't a positive
    /// integer multiple of [`AUDIO_RATE`].
    pub fn new(cfg: SsbRxChainConfig) -> Self {
        assert!(
            cfg.input_rate_hz > 0 && cfg.input_rate_hz.is_multiple_of(AUDIO_RATE),
            "input_rate_hz {} must be a positive integer multiple of AUDIO_RATE {}",
            cfg.input_rate_hz,
            AUDIO_RATE
        );
        assert!(
            cfg.ssb_bandwidth_hz > 0.0,
            "ssb_bandwidth_hz must be positive"
        );
        let high_hz = ssb_high_hz(cfg.ssb_bandwidth_hz);
        assert!(
            cfg.audio_low_edge_hz >= 0.0 && cfg.audio_low_edge_hz < high_hz,
            "audio_low_edge_hz {} must be in [0, {high_hz})",
            cfg.audio_low_edge_hz
        );
        assert!(cfg.stopband_db > 0.0, "stopband_db must be positive");
        let decim = (cfg.input_rate_hz / AUDIO_RATE) as usize;

        // Stage-1 channel filter, sized like the NBFM chain (the sharp
        // sideband selection is done cheaply at audio rate downstream, so
        // this just has to pass the wanted band and anti-alias the decim).
        let passband_end = high_hz + AUDIO_MARGIN_HZ;
        let stopband_start = passband_end * TRANSITION_RATIO;
        let taps = kaiser_sinc_taps(
            cfg.input_rate_hz as f32,
            passband_end,
            stopband_start,
            cfg.stopband_db,
        );
        // Same sign flip as nbfm_rx_chain: `lo_offset_hz` is "I offset my
        // LO upward", so the wanted carrier sits at `−lo_offset_hz`; the NCO
        // sits `audio_shift_hz` below it.
        let xlating = FreqXlatingFir::new(
            decim,
            taps,
            -cfg.lo_offset_hz - cfg.audio_shift_hz,
            cfg.input_rate_hz as f32,
        );

        let analytic = ComplexFir::new(analytic_bandpass_taps(
            AUDIO_RATE as f32,
            cfg.audio_low_edge_hz,
            high_hz,
            cfg.sideband,
            cfg.stopband_db,
        ));
        let hpf = SubAudioHpf::new(AUDIO_RATE as f32, SSB_LOW_HZ);

        Self {
            xlating,
            analytic,
            hpf,
            audio_scratch: Vec::new(),
            input_rate_hz: cfg.input_rate_hz as f32,
            audio_shift_hz: cfg.audio_shift_hz,
            last_channel_power: 0.0,
            last_level_peak: 0.0,
            last_level_rms: 0.0,
        }
    }

    /// Live-retune the channel-select NCO (digital DDC fine-tune), same
    /// semantics as [`NbfmRxChain::set_channel_freq`](crate::nbfm_rx_chain::NbfmRxChain::set_channel_freq):
    /// `center_hz` is the suppressed carrier; the NCO sits the RX audio
    /// shift below it.
    #[inline]
    pub fn set_channel_freq(&mut self, center_hz: f32) {
        self.xlating
            .set_center_freq(center_hz - self.audio_shift_hz, self.input_rate_hz);
    }

    /// Mean `|baseband|²` of the last `process` — drives the S-meter.
    #[inline]
    pub fn last_channel_power(&self) -> f32 {
        self.last_channel_power
    }

    /// Peak analytic envelope of the last `process` — a linear level for
    /// the Radio-tab meter (unlike NBFM there is no deviation to report).
    #[inline]
    pub fn last_level_peak(&self) -> f32 {
        self.last_level_peak
    }

    /// RMS analytic envelope of the last `process`.
    #[inline]
    pub fn last_level_rms(&self) -> f32 {
        self.last_level_rms
    }

    /// Input I/Q sample rate, Hz.
    #[inline]
    pub fn input_rate_hz(&self) -> f32 {
        self.input_rate_hz
    }

    /// Channel-select FIR tap count (for session-start logging).
    #[inline]
    pub fn channel_filter_taps(&self) -> usize {
        self.xlating.num_taps()
    }

    /// Decimation factor of the channel-select stage.
    #[inline]
    pub fn decimation_factor(&self) -> usize {
        self.xlating.factor()
    }

    /// Process a chunk of complex baseband, returning 48 kHz audio.
    pub fn process(&mut self, iq: &[Complex32]) -> Vec<f32> {
        // Stage 1: channel select → 48 kHz complex baseband (f_sc at DC).
        let baseband = self.xlating.process(iq);
        if baseband.is_empty() {
            return Vec::new();
        }

        // S-meter: mean |baseband|² over the wanted channel.
        let power_sum: f32 = baseband.iter().map(|c| c.re * c.re + c.im * c.im).sum();
        self.last_channel_power = power_sum / baseband.len() as f32;

        // Stage 2: one-sided analytic band-pass (USB) at 48 kHz.
        let z = self.analytic.process(&baseband);

        // Real part = wanted-sideband audio; linear level from |z|.
        if self.audio_scratch.len() < z.len() {
            self.audio_scratch.resize(z.len(), 0.0);
        }
        let audio = &mut self.audio_scratch[..z.len()];
        let mut peak = 0.0f32;
        let mut sumsq = 0.0f32;
        for (i, c) in z.iter().enumerate() {
            let m2 = c.re * c.re + c.im * c.im;
            if m2 > peak {
                peak = m2;
            }
            sumsq += m2;
            audio[i] = c.re;
        }
        self.last_level_peak = peak.sqrt();
        self.last_level_rms = (sumsq / z.len() as f32).sqrt();

        // Stage 3: sub-audio HPF (carrier/DC reject). No de-emphasis.
        self.hpf.process(audio);

        audio.to_vec()
    }

    /// Reset every internal state — between unrelated sessions / retunes.
    pub fn reset(&mut self) {
        self.xlating.reset();
        self.analytic.reset();
        self.hpf.reset();
        self.audio_scratch.clear();
        self.last_channel_power = 0.0;
        self.last_level_peak = 0.0;
        self.last_level_rms = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::complex_fir::{SSB_MIN_TRANSITION_HZ, SSB_TRANSITION_RATIO};
    use std::f32::consts::PI;

    /// Synthesize an SDR IQ stream carrying a single USB tone: a real
    /// audio tone at `f_audio`, transmitted as USB with the suppressed
    /// carrier parked at `f_sc` within the captured band.
    fn synth_usb_iq(f_audio: f32, f_sc: f32, input_rate: f32, n: usize) -> Vec<Complex32> {
        // USB of a single tone = a single complex exponential at
        // f_sc + f_audio (the analytic upconversion of cos is exp(+j)).
        (0..n)
            .map(|k| {
                let phi = 2.0 * PI * (f_sc + f_audio) * k as f32 / input_rate;
                Complex32::new(phi.cos(), phi.sin())
            })
            .collect()
    }

    /// A USB tone at +1000 Hz lands at 1000 Hz in the audio; its LSB
    /// mirror (carrier − 1000) is rejected.
    #[test]
    fn usb_tone_lands_in_audio_and_mirror_is_rejected() {
        let input_rate = 576_000.0_f32;
        let n = 576_000usize; // 1 s
                              // Pluto-style: lo_offset 0, carrier at DC of the captured band.
        let mut chain = SsbRxChain::new(SsbRxChainConfig::new(576_000, 2700.0, 0.0, 0.0));
        let usb = synth_usb_iq(1000.0, 0.0, input_rate, n);
        let audio = chain.process(&usb);
        let skip = 4_000usize;
        let rms_usb: f32 = (audio.iter().skip(skip).map(|s| s * s).sum::<f32>()
            / (audio.len() - skip) as f32)
            .sqrt();
        assert!(rms_usb > 0.05, "USB tone should pass, rms={rms_usb}");

        // LSB mirror: tone at carrier − 1000 = −1000 in baseband.
        let mut chain2 = SsbRxChain::new(SsbRxChainConfig::new(576_000, 2700.0, 0.0, 0.0));
        let lsb = synth_usb_iq(-1000.0, 0.0, input_rate, n);
        let audio2 = chain2.process(&lsb);
        let rms_lsb: f32 = (audio2.iter().skip(skip).map(|s| s * s).sum::<f32>()
            / (audio2.len() - skip) as f32)
            .sqrt();
        let rej_db = 20.0 * (rms_lsb / rms_usb).log10();
        assert!(
            rej_db <= -60.0,
            "LSB mirror rejection = {rej_db:.1} dB (want <= -60)"
        );
    }

    /// The LO-offset path (SDRplay) lands the carrier at DC too: a USB
    /// tone with carrier at −75 kHz and `lo_offset = 75 kHz` recovers the
    /// same audio.
    #[test]
    fn lo_offset_recovers_same_audio() {
        let input_rate = 576_000.0_f32;
        let n = 576_000usize;
        let mut chain = SsbRxChain::new(SsbRxChainConfig::new(576_000, 2700.0, 75_000.0, 0.0));
        let usb = synth_usb_iq(1000.0, -75_000.0, input_rate, n);
        let audio = chain.process(&usb);
        let skip = 4_000usize;
        let rms: f32 = (audio.iter().skip(skip).map(|s| s * s).sum::<f32>()
            / (audio.len() - skip) as f32)
            .sqrt();
        assert!(rms > 0.05, "LO-offset USB tone should pass, rms={rms}");
    }

    /// Frequency (Hz) of the strongest bin of `x` at [`AUDIO_RATE`], from
    /// a Hann-windowed DFT on a 1 Hz grid between `lo` and `hi`.
    fn peak_hz(x: &[f32], lo: f32, hi: f32) -> f32 {
        let n = x.len();
        let w = |k: usize| 0.5 - 0.5 * (2.0 * PI * k as f32 / n as f32).cos();
        let power = |f: f32| {
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for (k, &v) in x.iter().enumerate() {
                let phi = 2.0 * std::f64::consts::PI * f as f64 * k as f64 / AUDIO_RATE as f64;
                let a = (w(k) * v) as f64;
                re += a * phi.cos();
                im -= a * phi.sin();
            }
            re * re + im * im
        };
        let mut best = (lo, 0.0);
        let mut f = lo;
        while f <= hi {
            let p = power(f);
            if p > best.1 {
                best = (f, p);
            }
            f += 1.0;
        }
        best.0
    }

    /// RX audio shift: a USB tone 1500 Hz above the tuned carrier lands at
    /// 1500 + 1300 = 2800 Hz with a 1300 Hz shift (5.5 kHz filter), at
    /// 1500 Hz without; a live retune keeps the shift.
    #[test]
    fn audio_shift_moves_the_tone_up() {
        let input_rate = 576_000.0_f32;
        let n = 576_000usize / 2; // 0.5 s
        let usb = synth_usb_iq(1500.0, 20_000.0, input_rate, n);
        let tail = |audio: Vec<f32>| audio[audio.len() / 2..].to_vec();

        let mut plain = SsbRxChain::new(SsbRxChainConfig::new(576_000, 2700.0, 0.0, 0.0));
        plain.set_channel_freq(20_000.0);
        let f0 = peak_hz(&tail(plain.process(&usb)), 500.0, 5000.0);
        assert!((f0 - 1500.0).abs() <= 2.0, "no shift: tone at {f0} Hz");

        let mut cfg = SsbRxChainConfig::new(576_000, 5500.0, 0.0, 0.0);
        cfg.audio_shift_hz = 1300.0;
        let mut shifted = SsbRxChain::new(cfg);
        shifted.set_channel_freq(20_000.0);
        let f1 = peak_hz(&tail(shifted.process(&usb)), 500.0, 5000.0);
        assert!((f1 - 2800.0).abs() <= 2.0, "shift 1300: tone at {f1} Hz");

        // The same tone 300 Hz below the carrier (a -300 Hz CFO on a low
        // band edge) is in the audio only with the shift: 1000 Hz.
        let low = synth_usb_iq(-300.0, 20_000.0, input_rate, n);
        let mut cfg = SsbRxChainConfig::new(576_000, 5500.0, 0.0, 0.0);
        cfg.audio_shift_hz = 1300.0;
        let mut shifted = SsbRxChain::new(cfg);
        shifted.set_channel_freq(20_000.0);
        let f2 = peak_hz(&tail(shifted.process(&low)), 500.0, 5000.0);
        assert!(
            (f2 - 1000.0).abs() <= 2.0,
            "shift 1300, -300 Hz: tone at {f2} Hz"
        );
    }

    /// A 5 kHz tone passes the 5.5 kHz preset, not the 2.7 kHz one; a
    /// request above [`SSB_BANDWIDTH_MAX_HZ`] builds the widest chain.
    #[test]
    fn wide_bandwidths_pass_high_tones() {
        let input_rate = 576_000.0_f32;
        let n = 576_000usize / 2;
        let usb = synth_usb_iq(5000.0, 0.0, input_rate, n);
        let rms = |bw: f32| {
            let mut c = SsbRxChain::new(SsbRxChainConfig::new(576_000, bw, 0.0, 0.0));
            let a = c.process(&usb);
            let t = &a[a.len() / 2..];
            (t.iter().map(|s| s * s).sum::<f32>() / t.len() as f32).sqrt()
        };
        assert!(
            rms(5500.0) > 0.5,
            "5 kHz tone through 5.5 kHz: {}",
            rms(5500.0)
        );
        assert!(
            rms(2700.0) < 1e-3,
            "5 kHz tone through 2.7 kHz: {}",
            rms(2700.0)
        );
        assert!(rms(9000.0) > 0.5, "clamped to {SSB_BANDWIDTH_MAX_HZ}");
    }

    /// The bandwidth is a width: 2.7 kHz passes 200 to 2900 Hz.
    #[test]
    fn bandwidth_is_the_width_from_the_low_edge() {
        let gain_db = |bw: f32, hz: f32| {
            let usb = synth_usb_iq(hz, 0.0, 576_000.0, 576_000 / 2);
            let a = SsbRxChain::new(SsbRxChainConfig::new(576_000, bw, 0.0, 0.0)).process(&usb);
            let t = &a[a.len() / 2..];
            10.0 * (2.0 * t.iter().map(|s| s * s).sum::<f32>() / t.len() as f32).log10()
        };
        for bw in SSB_BANDWIDTH_PRESETS_HZ {
            let high = ssb_high_hz(bw);
            assert_eq!(high - SSB_LOW_HZ, bw);
            let (low, mid, top) = (
                gain_db(bw, SSB_LOW_HZ),
                gain_db(bw, 1500.0),
                gain_db(bw, high),
            );
            println!("{bw} Hz: {low:.1} dB at 200 Hz, {mid:.1} at 1500, {top:.1} at {high}");
            assert!((low + 3.0).abs() < 0.5, "{bw}: {low} dB at the low edge");
            assert!(mid.abs() < 0.5 && top.abs() < 0.5, "{bw}: {mid}, {top} dB");
            // The skirt is a share of the half width (analytic_bandpass_taps).
            let skirt = (0.5 * bw * SSB_TRANSITION_RATIO).max(SSB_MIN_TRANSITION_HZ) + 100.0;
            assert!(gain_db(bw, high + skirt) < -50.0, "{bw}: not cut above");
        }
    }

    /// Splitting input across two calls is bit-identical to one call.
    #[test]
    fn chunk_boundary_is_seamless() {
        let input_rate = 576_000.0_f32;
        let n = 120_000usize;
        let usb = synth_usb_iq(1200.0, 0.0, input_rate, n);
        let mut a = SsbRxChain::new(SsbRxChainConfig::new(576_000, 2700.0, 0.0, 0.0));
        let mut b = SsbRxChain::new(SsbRxChainConfig::new(576_000, 2700.0, 0.0, 0.0));
        let out_a = a.process(&usb);
        let mid = n / 2;
        let mut out_b = b.process(&usb[..mid]);
        out_b.extend(b.process(&usb[mid..]));
        assert_eq!(out_a.len(), out_b.len());
        for (i, (x, y)) in out_a.iter().zip(out_b.iter()).enumerate() {
            assert_eq!(
                x.to_bits(),
                y.to_bits(),
                "audio mismatch at {i}: a={x} b={y}"
            );
        }
    }
}

//! Pluto device discovery + AD9361/AD9363 control via iiod over TCP.
//!
//! Opens a short-lived [`IiodClient`] (control plane), programs every
//! AD9361 knob (gain, freq, bandwidth, FIR, sample rate) via WRITE
//! attr commands, then drops the control connection. The chip retains
//! its kernel-side state after the connection closes — RX and TX
//! threads open their own independent iiod connections for streaming.
//!
//! ## Why a stateless session
//!
//! With libiio FFI we kept a live `Context` around because cloning was
//! cheap (Arc-wrapped) and channel handles came from the device. With
//! iiod-TCP we want one connection per active stream, no shared state
//! across threads — so the session becomes a *snapshot of the
//! configuration that's been programmed into the chip* plus the
//! negotiated rate. Cloning is trivial; the loopback test path is
//! happy; multi-thread streaming opens fresh connections per direction
//! without any locking.
//!
//! The 4× FIR is the gating piece for sub-2.083 MS/s rates. Stock
//! Pluto firmware exposes a BBPLL minimum of 2.083 MS/s without a
//! custom FIR loaded, which is why `sampling_frequency_available`
//! reads `[2083333 1 61440000]` on a fresh context. Loading a 4×
//! decimating FIR effectively divides that floor by 4, so the chip
//! then accepts 576 kSa/s (the project's preferred small-prime
//! composite of 48 kHz audio).

use crate::error::PlutoError;
use sdr_core::telemetry::DemodMode;

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use crate::iiod::{ChanDir, IiodClient};
use crate::uplink;

/// Names of the three IIO devices the Pluto exposes that we drive.
///
/// `ad9361-phy` is the control-plane device (frequencies, gains,
/// bandwidth, FIR config — no buffer). The other two are the RX and TX
/// buffer-capable devices.
pub mod iio_names {
    pub const PHY: &str = "ad9361-phy";
    pub const RX_BUFFER: &str = "cf-ad9361-lpc";
    pub const TX_BUFFER: &str = "cf-ad9361-dds-core-lpc";
}

/// Static configuration the driver applies after opening a context.
/// The defaults match a typical 2 m amateur-radio NBFM setup; the CLI
/// / GUI override the freq + gain fields per session.
///
/// RX and TX have **independent** LOs on the AD9361 (`altvoltage0` =
/// RX_LO, `altvoltage1` = TX_LO). Set them to the same value for
/// simplex; offset them for repeater duplex (e.g. RX 145.625 MHz /
/// TX 145.025 MHz on a 2 m repeater with a -600 kHz shift).
#[derive(Clone, Debug)]
pub struct PlutoConfig {
    /// iiod target — anything `parse_pluto_target` accepts. Typical
    /// forms:
    ///   * `"ip:192.168.2.1"`  Pluto over USB-NCM (default)
    ///   * `"ip:pluto.local"`  mDNS hostname
    ///   * `"192.168.10.50:31000"`  remote Pluto on a different LAN
    pub uri: String,
    /// RX_LO frequency in Hz.
    pub rx_freq_hz: u64,
    /// TX_LO frequency in Hz. May differ from `rx_freq_hz` for
    /// repeater duplex.
    pub tx_freq_hz: u64,
    /// AD9361 AGC mode. One of `manual`, `fast_attack`, `slow_attack`,
    /// `hybrid` (the chip's `gain_control_mode_available` set). Only
    /// when this is `manual` does [`Self::rx_gain_db`] take effect; in
    /// the three AGC modes the AD9361 picks gain dynamically.
    pub rx_gain_mode: RxGainMode,
    /// Manual RX gain in dB. Range `[-3, 71]` step 1 dB on the AD9363.
    /// Only honoured when [`Self::rx_gain_mode`] is
    /// [`RxGainMode::Manual`].
    pub rx_gain_db: i32,
    /// TX attenuation in dB (positive value = more attenuation; the
    /// AD9361 driver internally writes it as a negative `hardwaregain`).
    /// Range `[0.0, 89.75]` dB step 0.25. Lower value = more output
    /// power; 0 dB = full Pluto rated output (~7 dBm).
    pub tx_attenuation_db: f64,
    /// AD9361 RF bandwidth, in Hz. 200 kHz is comfortable for ±5 kHz
    /// deviation NBFM; the 4× FIR + decimation chain shapes the rest.
    /// Range `[200000, 56000000]` on RX and `[200000, 40000000]` on TX.
    pub rf_bandwidth_hz: u64,
    /// Whether to attempt [`crate::PREFERRED_SAMPLE_RATE_HZ`]
    /// (576 kS/s, ratio ÷12) first. Always falls back to
    /// [`crate::FALLBACK_SAMPLE_RATE_HZ`] (2304 kS/s, ratio ÷48) on
    /// `EINVAL`.
    pub prefer_low_rate: bool,
    /// Maximum RX FM deviation in Hz, used to scale the discriminator
    /// gain on the demodulator (`gain = sample_rate / (2π · max_dev)`).
    /// 5000 Hz = standard NBFM; 2500 Hz = narrow NFM (some repeaters,
    /// PMR-style channels). Picking a value below the actual on-air
    /// deviation clips the audio amplitude; picking it above attenuates
    /// it. Default 5000.
    pub rx_max_deviation_hz: f32,
    /// RX demodulation mode (NBFM or SSB-USB). Default NBFM.
    pub rx_demod_mode: DemodMode,
    /// SSB channel bandwidth in Hz (used in SSB-USB mode). Default 2700.
    pub rx_ssb_bandwidth_hz: f32,
    /// SSB RX audio shift in Hz (`SdrConfig::rx_audio_shift_hz`). Default 0.
    pub rx_audio_shift_hz: f32,
    /// Effective TX FM deviation in Hz (= preset + fine-tune offset
    /// already resolved by the caller). Drives the phase modulator's
    /// `k_p` so audio at unit amplitude produces ±tx_deviation_hz on
    /// the air. Linearly scales `PhaseMod::DEFAULT_K_P` from the 5000 Hz
    /// calibration. Default 5000.
    pub tx_deviation_hz: f32,
    /// CTCSS sub-audible tone frequency in Hz, mixed into the TX
    /// audio to open repeater squelches. `0.0` = disabled (no tone
    /// added). Otherwise one of the 39 EIA standard values
    /// (67.0 Hz – 254.1 Hz, see
    /// [`sdr_dsp::ctcss_gen::EIA_CTCSS_TONES_HZ`]).
    pub ctcss_freq_hz: f32,
    /// Linear amplitude of the CTCSS tone vs the unit-amplitude
    /// voice signal. `0.1` (= -20 dB) gives ±500 Hz deviation on
    /// a 5 kHz NBFM channel — the conventional 10 % CTCSS pilot
    /// level. Bump to ~0.2 for narrower channels (NFM 2.5 kHz).
    /// Default 0.1.
    pub ctcss_level: f32,
    /// Silence sent between keying the PA and the first sample of a burst,
    /// ms: the relays of the amplifier chain close during it. Default
    /// [`DEFAULT_TX_CHAIN_DELAY_MS`].
    pub tx_chain_delay_ms: u32,
}

/// Default of [`PlutoConfig::tx_chain_delay_ms`].
pub const DEFAULT_TX_CHAIN_DELAY_MS: u32 = 100;

impl Default for PlutoConfig {
    fn default() -> Self {
        Self {
            uri: crate::DEFAULT_URI.to_string(),
            rx_freq_hz: 145_500_000,
            tx_freq_hz: 145_500_000,
            rx_gain_mode: RxGainMode::Manual,
            rx_gain_db: 30,
            tx_attenuation_db: 10.0,
            rf_bandwidth_hz: 200_000,
            prefer_low_rate: true,
            rx_max_deviation_hz: 5000.0,
            rx_demod_mode: DemodMode::Nbfm,
            rx_ssb_bandwidth_hz: 2700.0,
            rx_audio_shift_hz: 0.0,
            tx_deviation_hz: 5000.0,
            ctcss_freq_hz: 0.0,
            ctcss_level: 0.1,
            tx_chain_delay_ms: DEFAULT_TX_CHAIN_DELAY_MS,
        }
    }
}

/// AD9361 RX gain control modes. Maps directly to the strings the
/// libiio attribute `voltage0/gain_control_mode` accepts.
///
/// Recommendations:
/// * **Manual** — best when the operator knows the expected RF level
///   (lab tests, fixed-power loopback). Uses [`PlutoConfig::rx_gain_db`].
/// * **SlowAttack** — the AD9361 driver's own default. Smooth gain
///   tracking; fine for stable HAM-band receive.
/// * **FastAttack** — reacts quickly to bursty signals. Good for
///   intermittent transmissions but can pump on noise.
/// * **Hybrid** — ADI's compromise; works well for speech / NBFM
///   audio with occasional level swings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxGainMode {
    Manual,
    FastAttack,
    SlowAttack,
    Hybrid,
}

impl RxGainMode {
    /// libiio attribute string for this mode.
    pub fn as_iio_str(&self) -> &'static str {
        match self {
            RxGainMode::Manual => "manual",
            RxGainMode::FastAttack => "fast_attack",
            RxGainMode::SlowAttack => "slow_attack",
            RxGainMode::Hybrid => "hybrid",
        }
    }

    /// Parse from the same string set the libiio attribute reports.
    /// Returns `None` for any unknown value (caller decides whether
    /// to fall back to a default or surface an error).
    pub fn from_iio_str(s: &str) -> Option<Self> {
        match s {
            "manual" => Some(Self::Manual),
            "fast_attack" => Some(Self::FastAttack),
            "slow_attack" => Some(Self::SlowAttack),
            "hybrid" => Some(Self::Hybrid),
            _ => None,
        }
    }
}

/// Outcome of negotiating a sample rate with the AD9363. The driver
/// picks the ratio that matches the rate that actually locked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NegotiatedRate {
    pub sample_rate_hz: u64,
    pub ratio: usize,
}

impl NegotiatedRate {
    pub const PREFERRED: Self = Self {
        sample_rate_hz: crate::PREFERRED_SAMPLE_RATE_HZ,
        ratio: crate::PREFERRED_RATIO,
    };
    pub const FALLBACK: Self = Self {
        sample_rate_hz: crate::FALLBACK_SAMPLE_RATE_HZ,
        ratio: crate::FALLBACK_RATIO,
    };
}

/// Snapshot of a fully-configured Pluto.
///
/// Doesn't own any iiod connection: configuration has been programmed
/// into the AD9361's kernel-side state via a transient control
/// connection, and is retained until something else writes new values.
/// Streaming threads open their own connections; cloning the session
/// is just a memcpy.
#[derive(Clone, Debug)]
pub struct PlutoSession {
    /// The config that was programmed. `uri` points at the same Pluto
    /// the streaming threads will reconnect to.
    pub config: PlutoConfig,
    /// Whichever sample rate actually locked.
    pub negotiated_rate: NegotiatedRate,
    /// RX FM max deviation copied from the [`PlutoConfig`] used to
    /// open this session. Read by `rx::capture_loop` to size the
    /// `QuadratureDemod` discriminator gain.
    pub rx_max_deviation_hz: f32,
    /// RX demodulation mode copied from the [`PlutoConfig`]. Read by
    /// `rx::capture_loop` to pick the NBFM or SSB chain.
    pub rx_demod_mode: DemodMode,
    /// SSB channel bandwidth copied from the [`PlutoConfig`] (SSB mode).
    pub rx_ssb_bandwidth_hz: f32,
    /// SSB RX audio shift in Hz (`SdrConfig::rx_audio_shift_hz`). Default 0.
    pub rx_audio_shift_hz: f32,
    /// TX FM deviation copied from the [`PlutoConfig`]. Read by
    /// `tx::run_tx` to scale the `PhaseMod`'s `k_p` from its 5 kHz
    /// calibration.
    pub tx_deviation_hz: f32,
    /// CTCSS sub-audible tone frequency. `0.0` disables CTCSS.
    pub ctcss_freq_hz: f32,
    /// Linear CTCSS amplitude (default 0.1 = -20 dB).
    pub ctcss_level: f32,
}

impl PlutoSession {
    pub(crate) fn new(config: &PlutoConfig, negotiated_rate: NegotiatedRate) -> Self {
        Self {
            config: config.clone(),
            negotiated_rate,
            rx_max_deviation_hz: config.rx_max_deviation_hz,
            rx_demod_mode: config.rx_demod_mode,
            rx_ssb_bandwidth_hz: config.rx_ssb_bandwidth_hz,
            rx_audio_shift_hz: config.rx_audio_shift_hz,
            tx_deviation_hz: config.tx_deviation_hz,
            ctcss_freq_hz: config.ctcss_freq_hz,
            ctcss_level: config.ctcss_level,
        }
    }
}

/// Open a control connection to the Pluto, apply `config`, and drop
/// the connection. Returns a [`PlutoSession`] snapshot.
///
/// Programs the RX gain, the RF bandwidths, the RX LO, the 4× FIR and the
/// sample rate, and leaves the TX side at rest on its frequency: TX LO
/// powered down (PA released), full attenuation. A transmission in progress
/// on this Pluto keeps its TX side.
pub fn open(config: &PlutoConfig) -> Result<PlutoSession, PlutoError> {
    let mut client = IiodClient::connect(&config.uri)?;
    program_rx_gain(&mut client, config)?;
    let uplink = uplink::of(&config.uri);
    if !uplink.is_on_air() {
        set_tx_gain_db(&mut client, TX_REST_GAIN_DB)?;
        write_tx_lo(&mut client, config.tx_freq_hz)?;
        power_down_tx_lo(&mut client);
        uplink.lo_written(config.tx_freq_hz);
    }
    write_attr(
        &mut client,
        ChanDir::Output,
        "altvoltage0",
        "frequency",
        &config.rx_freq_hz.to_string(),
        "altvoltage0/frequency (RX_LO)",
    )?;
    let negotiated_rate = program_baseband(&mut client, config)?;
    // Chip state is retained server-side.
    client.close()?;
    Ok(PlutoSession::new(config, negotiated_rate))
}

/// Make the chip ready to transmit `config`, without touching the RX LO nor
/// the RX gain: a full-duplex RX owns them, and the saved `rx_freq_hz` may
/// be stale. What the chip already holds is read back and left alone (1 ms
/// per attribute): rewriting the rate and the FIR, common to both
/// directions, takes 0.2 s and disturbs a running RX. The TX attenuation is
/// set by the burst itself.
pub(crate) fn open_tx(config: &PlutoConfig) -> Result<PlutoSession, PlutoError> {
    let mut client = IiodClient::connect(&config.uri)?;
    let negotiated_rate = match baseband_in_place(&mut client, config) {
        Some(rate) => rate,
        None => program_baseband(&mut client, config)?,
    };
    tune_tx_lo(&mut client, config.tx_freq_hz)?;
    uplink::of(&config.uri).lo_written(config.tx_freq_hz);
    client.close()?;
    Ok(PlutoSession::new(config, negotiated_rate))
}

/// TX gain between transmissions, dB: the largest attenuation.
pub(crate) const TX_REST_GAIN_DB: f64 = -89.75;

/// The AD9361 synthesizer rounds an LO by up to ~2.4 Hz: two frequencies
/// this close are the same setting.
const LO_STEP_HZ: u64 = 5;

fn write_attr(
    client: &mut IiodClient,
    dir: ChanDir,
    channel: &str,
    name: &str,
    value: &str,
    attr: &'static str,
) -> Result<(), PlutoError> {
    client
        .write_chn_attr(iio_names::PHY, dir, channel, name, value)
        .map_err(|e| PlutoError::Attribute {
            device: iio_names::PHY,
            attr,
            detail: format!("'{value}' rejected: {e}"),
        })
}

fn program_rx_gain(client: &mut IiodClient, config: &PlutoConfig) -> Result<(), PlutoError> {
    write_attr(
        client,
        ChanDir::Input,
        "voltage0",
        "gain_control_mode",
        config.rx_gain_mode.as_iio_str(),
        "voltage0/gain_control_mode",
    )?;
    // The driver ignores the gain in the AGC modes.
    if config.rx_gain_mode == RxGainMode::Manual {
        write_attr(
            client,
            ChanDir::Input,
            "voltage0",
            "hardwaregain",
            &config.rx_gain_db.to_string(),
            "voltage0/hardwaregain (RX)",
        )?;
    }
    Ok(())
}

/// TX gain in dB, negative: the opposite of the attenuation.
pub(crate) fn set_tx_gain_db(client: &mut IiodClient, gain_db: f64) -> Result<(), PlutoError> {
    write_attr(
        client,
        ChanDir::Output,
        "voltage0",
        "hardwaregain",
        &gain_db.to_string(),
        "voltage0/hardwaregain (TX)",
    )
}

fn write_tx_lo(client: &mut IiodClient, hz: u64) -> Result<(), PlutoError> {
    write_attr(
        client,
        ChanDir::Output,
        "altvoltage1",
        "frequency",
        &hz.to_string(),
        "altvoltage1/frequency (TX_LO)",
    )
}

/// Put the TX LO on `hz`, unless the chip is there already.
pub(crate) fn tune_tx_lo(client: &mut IiodClient, hz: u64) -> Result<(), PlutoError> {
    let now = client
        .read_chn_attr(iio_names::PHY, ChanDir::Output, "altvoltage1", "frequency")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok());
    if now.is_some_and(|now| now.abs_diff(hz) <= LO_STEP_HZ) {
        return Ok(());
    }
    write_tx_lo(client, hz)
}

/// Power the TX LO down if it is up. The F5OEO firmware pulls the relays of
/// the amplifier chain on this attribute: it is written only when needed.
fn power_down_tx_lo(client: &mut IiodClient) {
    let state = client.read_chn_attr(iio_names::PHY, ChanDir::Output, "altvoltage1", "powerdown");
    if state.is_ok_and(|v| v.trim() == "1") {
        return;
    }
    let _ = client.write_chn_attr(
        iio_names::PHY,
        ChanDir::Output,
        "altvoltage1",
        "powerdown",
        "1",
    );
}

/// Move the TX LO of a Pluto that is not transmitting; it stays powered
/// down.
pub(crate) fn write_tx_lo_at_rest(uri: &str, hz: u64) -> Result<(), PlutoError> {
    let mut client = IiodClient::connect(uri)?;
    tune_tx_lo(&mut client, hz)?;
    power_down_tx_lo(&mut client);
    client.close()?;
    Ok(())
}

/// FIR cutoff loaded in each Pluto by this program; the chip does not
/// tell which taps it runs.
static LOADED_FIR: LazyLock<Mutex<HashMap<String, f64>>> = LazyLock::new(Mutex::default);

/// FIR cutoff for `config`, in units of the FIR rate. 0.10 (≈230 kHz at
/// 576 kS/s) is relaxed for NBFM and clips the outer ~20% of the band,
/// visible on a wideband signal like the QO-100 NB transponder (±250 kHz).
/// Wideband captures get the near-Nyquist passband a 4× decimator supports.
/// `rf_bandwidth` tells which: both are set together for QO-100.
fn fir_cutoff(config: &PlutoConfig) -> f64 {
    if config.rf_bandwidth_hz >= 450_000 {
        0.124
    } else {
        0.10
    }
}

/// RF bandwidths, FIR and sample rate, common to both directions.
fn program_baseband(
    client: &mut IiodClient,
    config: &PlutoConfig,
) -> Result<NegotiatedRate, PlutoError> {
    let bandwidth = config.rf_bandwidth_hz.to_string();
    for (dir, attr) in [
        (ChanDir::Input, "voltage0/rf_bandwidth (RX)"),
        (ChanDir::Output, "voltage0/rf_bandwidth (TX)"),
    ] {
        write_attr(client, dir, "voltage0", "rf_bandwidth", &bandwidth, attr)?;
    }
    let cutoff = fir_cutoff(config);
    load_decim4_fir(client, cutoff)?;
    LOADED_FIR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(config.uri.clone(), cutoff);
    negotiate_sample_rate(client, config.prefer_low_rate)
}

/// The sample rate of the chip when [`program_baseband`] would change
/// nothing, `None` when it has to run: another setting, a Pluto restarted
/// or taken by another program, a transceiver out of its running state.
fn baseband_in_place(client: &mut IiodClient, config: &PlutoConfig) -> Option<NegotiatedRate> {
    let fir = LOADED_FIR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&config.uri)
        .copied();
    if fir != Some(fir_cutoff(config)) {
        return None;
    }
    if client
        .read_dev_attr(iio_names::PHY, "ensm_mode")
        .ok()?
        .trim()
        != "fdd"
    {
        return None;
    }
    let mut rate_hz = None;
    for dir in [ChanDir::Input, ChanDir::Output] {
        let mut number = |name: &str| -> Option<u64> {
            let value = client.read_chn_attr(iio_names::PHY, dir, "voltage0", name);
            value.ok()?.trim().parse().ok()
        };
        if number("filter_fir_en")? != 1 || number("rf_bandwidth")? != config.rf_bandwidth_hz {
            return None;
        }
        let hz = number("sampling_frequency")?;
        if rate_hz.is_some_and(|other| other != hz) {
            return None;
        }
        rate_hz = Some(hz);
    }
    // The chip reports 575999 for 576000.
    let running = |r: &NegotiatedRate| rate_hz.is_some_and(|hz| hz.abs_diff(r.sample_rate_hz) <= 2);
    rate_candidates(config.prefer_low_rate)
        .iter()
        .copied()
        .find(running)
}

/// Generate the 4× decimating FIR + load it onto the AD9361.
///
/// On EINVAL (which the AD9361 driver returns when the chosen tap
/// count or gain combo doesn't match the BBPLL state), we surface the
/// error rather than silently fall back — the caller can choose to
/// rebuild with a different rate.
fn load_decim4_fir(client: &mut IiodClient, fc_norm: f64) -> Result<(), PlutoError> {
    let taps = design_decim4_lpf_fc(fc_norm);
    let blob = format_fir_blob(&taps, &taps);

    client
        .write_dev_attr(iio_names::PHY, "filter_fir_config", &blob)
        .map_err(|e| PlutoError::Attribute {
            device: iio_names::PHY,
            attr: "filter_fir_config",
            detail: format!("FIR config rejected: {e}"),
        })?;
    client
        .write_chn_attr(
            iio_names::PHY,
            ChanDir::Input,
            "voltage0",
            "filter_fir_en",
            "1",
        )
        .map_err(|e| PlutoError::Attribute {
            device: iio_names::PHY,
            attr: "voltage0/filter_fir_en (RX)",
            detail: e.to_string(),
        })?;
    client
        .write_chn_attr(
            iio_names::PHY,
            ChanDir::Output,
            "voltage0",
            "filter_fir_en",
            "1",
        )
        .map_err(|e| PlutoError::Attribute {
            device: iio_names::PHY,
            attr: "voltage0/filter_fir_en (TX)",
            detail: e.to_string(),
        })?;
    Ok(())
}

/// Rates to try, in order.
fn rate_candidates(prefer_low_rate: bool) -> &'static [NegotiatedRate] {
    if prefer_low_rate {
        &[NegotiatedRate::PREFERRED, NegotiatedRate::FALLBACK]
    } else {
        &[NegotiatedRate::FALLBACK]
    }
}

/// Try [`crate::PREFERRED_SAMPLE_RATE_HZ`] first; on `EINVAL` (or any
/// other write failure) retry [`crate::FALLBACK_SAMPLE_RATE_HZ`]. The
/// rate is set on both RX and TX baseband channels, which on the
/// AD9361 are clocked together — writing one effectively writes both,
/// but we set both explicitly for robustness against driver versions.
fn negotiate_sample_rate(
    client: &mut IiodClient,
    prefer_low_rate: bool,
) -> Result<NegotiatedRate, PlutoError> {
    let candidates = rate_candidates(prefer_low_rate);

    let mut last_err: Option<String> = None;
    for cand in candidates {
        let rate_str = cand.sample_rate_hz.to_string();
        let rx_res = client.write_chn_attr(
            iio_names::PHY,
            ChanDir::Input,
            "voltage0",
            "sampling_frequency",
            &rate_str,
        );
        let tx_res = client.write_chn_attr(
            iio_names::PHY,
            ChanDir::Output,
            "voltage0",
            "sampling_frequency",
            &rate_str,
        );
        match (rx_res, tx_res) {
            (Ok(()), Ok(())) => return Ok(*cand),
            (Err(e), _) | (_, Err(e)) => {
                last_err = Some(format!("{cand:?}: {e}"));
            }
        }
    }
    Err(PlutoError::SampleRate {
        rate: candidates
            .last()
            .map(|c| c.sample_rate_hz)
            .unwrap_or_default(),
        detail: last_err.unwrap_or_else(|| "no candidates accepted".into()),
    })
}

// ---------------------------------------------------------------------
// FIR design (pure-Rust, runtime-computed) — unchanged from the
// libiio-FFI version. Lives here because it's tightly bound to the
// AD9361's expected blob format.
// ---------------------------------------------------------------------

/// Number of taps in the AD9361 RFIR/TFIR when running 4× dec/int.
/// 128 is the AD9361 hard maximum; the driver allows 16-tap multiples.
const FIR_TAP_COUNT: usize = 128;

/// Quantization peak for AD9361 FIR taps. Signed int16 range, but
/// staying a safety margin under the absolute peak prevents overflow
/// in the AD9361's accumulator on rare in-band peaks.
const FIR_QUANT_PEAK: f64 = 32_000.0;

/// Design a 128-tap low-pass FIR for AD9361 4× decimation/interpolation.
///
/// The FIR runs at 4× the requested baseband rate (so 2.304 MS/s when
/// the negotiated output rate is 576 kSa/s). For an anti-alias /
/// anti-image LPF in front of a 4× decimator/interpolator, the
/// passband edge sits at `f_out/2` and the stopband starts at the
/// folding frequency on the other side of the output Nyquist —
/// expressed in normalized FIR-rate frequency, that's
/// `f_pass = 1/8 (= 0.5 / 4)` and `f_stop ≈ 1/4`. The design here is
/// intentionally relaxed (passband to ~0.10 of the FIR rate ≈ 230 kHz
/// when running at 2.304 MS/s) — the modem only uses ~16 kHz of
/// bandwidth for ±5 kHz NBFM (Carson rule), so this leaves more than
/// 14× margin and frees the AD9361's HB chain to do most of the
/// shaping.
///
/// Window is Hamming for a clean ~52 dB stopband; coefficients are
/// quantized to int16 with a peak just under the 16-bit ceiling so
/// the AD9361's internal accumulator has headroom.
pub fn design_decim4_lpf() -> [i16; FIR_TAP_COUNT] {
    // Default relaxed cutoff (0.10 / ~230 kHz at 2.304 MS/s) — the NBFM /
    // narrow path. Wideband callers pass an explicit cutoff via
    // [`design_decim4_lpf_fc`].
    design_decim4_lpf_fc(0.10)
}

/// Design the 4× decimation FIR with an explicit normalized cutoff (-6 dB point
/// in FIR-rate units). Valid range ≈ 0.10..0.125 (0.125 = the output Nyquist,
/// `f_out/2`, i.e. no transition band); the QO-100 wideband case uses ~0.12 to
/// pass ±250 kHz, NBFM keeps 0.10.
pub fn design_decim4_lpf_fc(fc_norm: f64) -> [i16; FIR_TAP_COUNT] {
    let fc_norm = fc_norm.clamp(0.10, 0.124);

    let n = FIR_TAP_COUNT as i32;
    let mid = (n - 1) as f64 / 2.0;
    let two_pi_fc = 2.0 * std::f64::consts::PI * fc_norm;

    // Build float taps: windowed sinc.
    let mut taps_f = [0.0f64; FIR_TAP_COUNT];
    for (i, t) in taps_f.iter_mut().enumerate() {
        let k = i as f64 - mid;
        let sinc = if k == 0.0 {
            two_pi_fc
        } else {
            (two_pi_fc * k).sin() / k
        };
        let hamming = 0.54 - 0.46 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos();
        *t = sinc * hamming;
    }

    // Normalize so the absolute peak hits FIR_QUANT_PEAK.
    let peak = taps_f.iter().map(|t| t.abs()).fold(0.0f64, f64::max);
    let scale = if peak > 0.0 {
        FIR_QUANT_PEAK / peak
    } else {
        1.0
    };

    let mut taps_i16 = [0i16; FIR_TAP_COUNT];
    for (out, t) in taps_i16.iter_mut().zip(taps_f.iter()) {
        let q = (t * scale).round();
        *out = q.clamp(i16::MIN as f64, i16::MAX as f64) as i16;
    }
    taps_i16
}

/// Format a tap pair list as the AD9361 driver's `filter_fir_config`
/// blob.
///
/// Header convention (`pyadi-iio` / `iio-fir-filter-design` idiom):
///
/// ```text
/// RX 3 GAIN -6 DEC 4
/// TX 3 GAIN 0 INT 4
/// <rx_tap0>,<tx_tap0>
/// <rx_tap1>,<tx_tap1>
/// ...
/// ```
///
/// `rx_taps` and `tx_taps` must have the same length, which must be a
/// multiple of 16 (AD9361 driver constraint).
pub fn format_fir_blob(rx_taps: &[i16], tx_taps: &[i16]) -> String {
    assert_eq!(rx_taps.len(), tx_taps.len());
    assert_eq!(rx_taps.len() % 16, 0);
    let mut blob = String::with_capacity(48 + rx_taps.len() * 14);
    blob.push_str("RX 3 GAIN -6 DEC 4\n");
    blob.push_str("TX 3 GAIN 0 INT 4\n");
    for (rx, tx) in rx_taps.iter().zip(tx_taps.iter()) {
        // The AD9361 driver tolerates either CRLF or LF terminators
        // and either tab or comma separator; comma+LF is the form the
        // ADI tooling emits.
        use std::fmt::Write;
        let _ = writeln!(&mut blob, "{rx},{tx}");
    }
    blob
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The FIR is the gating piece for sub-2.083 MS/s rates. Sanity-check
    /// the design's symmetry, peak, and DC gain so a regression in the
    /// math at least shows up locally before we even talk to a Pluto.
    #[test]
    fn fir_is_symmetric_and_normalized() {
        let taps = design_decim4_lpf();
        // Linear-phase symmetry: tap[i] == tap[N-1-i].
        for i in 0..taps.len() / 2 {
            assert_eq!(taps[i], taps[taps.len() - 1 - i], "tap {i} not symmetric");
        }
        // Quantization peak hits the documented ceiling within rounding.
        let peak = taps.iter().map(|t| t.unsigned_abs()).max().unwrap();
        assert!(
            peak as f64 >= FIR_QUANT_PEAK - 1.0 && peak as f64 <= FIR_QUANT_PEAK + 1.0,
            "peak {peak} not at FIR_QUANT_PEAK ({})",
            FIR_QUANT_PEAK
        );
        // DC gain (tap sum) is positive and within a sane band — for a
        // Hamming-windowed sinc with fc = 0.10 normalized, the float
        // sum is ~0.20 of the peak, so the int16 sum should be near
        // 0.20 × 32000 × 2π × fc ≈ a comfortably positive integer.
        let sum: i64 = taps.iter().map(|&t| t as i64).sum();
        assert!(sum > 0, "DC gain non-positive: {sum}");
    }

    #[test]
    fn fir_blob_formats_with_correct_header_and_line_count() {
        let taps = design_decim4_lpf();
        let blob = format_fir_blob(&taps, &taps);
        let mut lines = blob.lines();
        assert_eq!(lines.next(), Some("RX 3 GAIN -6 DEC 4"));
        assert_eq!(lines.next(), Some("TX 3 GAIN 0 INT 4"));
        let tap_lines: Vec<&str> = lines.collect();
        assert_eq!(tap_lines.len(), FIR_TAP_COUNT);
        // Each tap line is `<rx>,<tx>` — both values parse as i16.
        for l in &tap_lines {
            let mut it = l.split(',');
            let rx: i16 = it.next().unwrap().parse().expect("rx tap");
            let tx: i16 = it.next().unwrap().parse().expect("tx tap");
            assert!(it.next().is_none(), "extra fields on {l}");
            assert_eq!(rx, tx, "asymmetric RX/TX taps in blob");
        }
    }

    #[test]
    fn negotiated_rate_constants_match_crate_constants() {
        assert_eq!(
            NegotiatedRate::PREFERRED.sample_rate_hz,
            crate::PREFERRED_SAMPLE_RATE_HZ
        );
        assert_eq!(NegotiatedRate::PREFERRED.ratio, crate::PREFERRED_RATIO);
        assert_eq!(
            NegotiatedRate::FALLBACK.sample_rate_hz,
            crate::FALLBACK_SAMPLE_RATE_HZ
        );
        assert_eq!(NegotiatedRate::FALLBACK.ratio, crate::FALLBACK_RATIO);
        assert_eq!(
            NegotiatedRate::PREFERRED.sample_rate_hz as usize,
            sdr_dsp::AUDIO_RATE as usize * NegotiatedRate::PREFERRED.ratio,
            "preferred rate must be an integer multiple of the audio rate"
        );
        assert_eq!(
            NegotiatedRate::FALLBACK.sample_rate_hz as usize,
            sdr_dsp::AUDIO_RATE as usize * NegotiatedRate::FALLBACK.ratio,
            "fallback rate must be an integer multiple of the audio rate"
        );
    }
}

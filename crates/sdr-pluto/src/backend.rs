//! `sdr_core::SdrBackend` implementation for the ADALM-PLUTO.
//!
//! [`PlutoBackend`] is a zero-sized type that registers in
//! `modem-gui/src-tauri/src/sdr_registry.rs` behind the `pluto`
//! cargo feature. It exposes the Pluto family's static
//! [`BackendCapabilities`], discovers reachable Plutos in
//! [`PlutoBackend::list_devices`], and opens a [`PlutoDevice`] in
//! [`PlutoBackend::open`].
//!
//! ## Discovery
//!
//! With the iiod-TCP transport, "discovery" means: try to handshake
//! with the well-known endpoints and report whichever respond. We
//! probe two by default:
//!
//! * `192.168.2.1:30431` — Pluto over USB-NCM. The AD USB driver on
//!   Windows / Linux's cdc-ncm kernel module assigns this address by
//!   default. **No driver install needed on Windows** — USB-NCM is a
//!   standard class.
//! * `pluto.local:30431` — mDNS hostname Pluto advertises on the
//!   network it's on. Useful for Pluto+ on real Ethernet, or any LAN
//!   reachable Pluto regardless of its USB-NCM IP.
//!
//! For everything else (custom IP, remote LAN, multiple Plutos), the
//! GUI keeps a list of its own, completed by [`discover_missing`], and
//! passes the URI directly via `SdrConfig.device_uri` —
//! that gets stored in `DeviceDescriptor.id` and reaches `device::open`
//! intact. See `crate::iiod::target::parse_pluto_target` for the full
//! list of accepted spellings.
//!
//! ## Pluto-specific keys recognized in [`SdrConfig::backend_extras`]
//!
//! - `tx_attenuation_db: f64` — AD9361 TX hardware-gain attenuation.
//!   Range `[0.0, 89.75]` dB step 0.25. Default `10.0`, never below the
//!   floor set by `tx_power_max_db`.
//! - `voice_tx_attenuation_db: f64` — the same for SSB phone. Default: 6 dB
//!   more than `tx_attenuation_db`.
//! - `tx_power_max_db: f64` — highest TX power the operator allows, dB
//!   relative to full output (`<= 0`). Default `-20.0`, so a wrong slider
//!   cannot drive a QO-100 PA at full power.
//! - `prefer_low_rate: bool` — try 576 kS/s first (true) vs go
//!   directly to 2304 kS/s (false). Default `true`.
//!
//! Unknown keys are silently ignored.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

use sdr_core::{
    AgcMode, AntennaChoice, BackendCapabilities, BackendFeatures, DeviceDescriptor, GainSetting,
    ManualGainShape, ManualGainValue, RadioTuning, SampleRateStrategy, SdrBackend,
    SdrCaptureHandle, SdrConfig, SdrDevice, SdrError, VoiceSink,
};

use crate::device::{PlutoConfig, RxGainMode, DEFAULT_TX_CHAIN_DELAY_MS};
use crate::iiod::{connect_stream, parse_pluto_target};
use crate::rx;
use crate::tx::PlutoSink;

/// Stable backend ID. Used as the dropdown grouping key, MRU
/// favourites bucket, and prefix in `<backend_id>:<device_id>`
/// composite names.
pub const BACKEND_ID: &str = "pluto";
const DISPLAY_NAME: &str = "PlutoSDR (ADALM-PLUTO)";

/// Hosts probed when searching for devices.
const DISCOVERY_HOSTS: &[(&str, &str)] = &[
    // (host, friendly suffix)
    ("192.168.2.1", "USB-NCM"),
    ("pluto.local", "mDNS"),
];

/// How long to wait for each TCP probe. 250 ms is plenty for a LAN
/// hop; we don't want a slow probe to stall the GUI device dropdown.
const DISCOVERY_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

static PLUTO_CAPS: OnceLock<BackendCapabilities> = OnceLock::new();

fn pluto_capabilities() -> &'static BackendCapabilities {
    PLUTO_CAPS.get_or_init(|| BackendCapabilities {
        rx_supported: true,
        tx_supported: true,
        // AD9363 RF tuning range as advertised by Analog Devices.
        // Practical lower bound is closer to 47 MHz on AD9361 silicon
        // but the driver clamps tunings to spec.
        rx_freq_range_hz: Some((70_000_000, 6_000_000_000)),
        tx_freq_range_hz: Some((70_000_000, 6_000_000_000)),
        independent_rx_tx_freq: true,
        manual_gain: ManualGainShape::DbContinuous {
            min_db: -3,
            max_db: 71,
            step_db: 1,
        },
        agc_modes: vec![
            // Pluto runs the DbContinuous shape — no LNA-state input
            // to keep enabled, so `keeps_lna_manual = false` everywhere.
            AgcMode {
                id: "manual".into(),
                label: "Manuel (gain fixe)".into(),
                manual: true,
                keeps_lna_manual: false,
            },
            AgcMode {
                id: "fast_attack".into(),
                label: "AGC rapide".into(),
                manual: false,
                keeps_lna_manual: false,
            },
            AgcMode {
                id: "slow_attack".into(),
                label: "AGC lente (défaut driver)".into(),
                manual: false,
                keeps_lna_manual: false,
            },
            AgcMode {
                id: "hybrid".into(),
                label: "AGC hybride".into(),
                manual: false,
                keeps_lna_manual: false,
            },
        ],
        antennas: vec![],
        // Pluto is a single-tuner part — no selector to render.
        tuner_options: vec![],
        features: BackendFeatures {
            ctcss_tx: true,
            rf_bandwidth_range_hz: Some((200_000, 56_000_000)),
            ..Default::default()
        },
        sample_rate_strategy: SampleRateStrategy {
            host_iq_rate_hz: crate::PREFERRED_SAMPLE_RATE_HZ,
            audio_decim_ratio: crate::PREFERRED_RATIO as u32,
        },
        // AD9363 has hardware DC compensation, so the channel may sit on
        // DC (lo_offset = 0). The digital fine-tune window is kept well
        // inside the captured band (576 kHz → ±288 kHz Nyquist) with
        // margin for the channel filter.
        radio_tuning: RadioTuning {
            dc_tunable: true,
            lo_offset_hz: 0.0,
            digital_window_hz: 200_000.0,
            dc_guard_hz: 0.0,
        },
    })
}

/// Zero-sized backend handle. Registered statically by the GUI.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlutoBackend;

impl SdrBackend for PlutoBackend {
    fn id(&self) -> &'static str {
        BACKEND_ID
    }

    fn display_name(&self) -> &'static str {
        DISPLAY_NAME
    }

    fn capabilities(&self) -> &BackendCapabilities {
        pluto_capabilities()
    }

    fn list_devices(&self) -> Result<Vec<DeviceDescriptor>, SdrError> {
        // Probe each well-known endpoint with a short TCP-connect
        // timeout. Any host that opens the iiod port fast enough
        // gets an entry in the dropdown. We deliberately do NOT
        // surface failures as errors — the GUI just shows an empty
        // group when no Pluto is plugged in or reachable.
        let mut out = Vec::new();
        for &(host, suffix) in DISCOVERY_HOSTS {
            let uri = format!("ip:{host}");
            if probe_iiod(&uri).is_some() {
                let friendly = format!("Pluto SDR — {host} ({suffix})");
                out.push(DeviceDescriptor::new(BACKEND_ID, uri, friendly));
            }
        }
        Ok(out)
    }

    fn open(
        &self,
        descriptor: &DeviceDescriptor,
        config: &SdrConfig,
    ) -> Result<Box<dyn SdrDevice>, SdrError> {
        let pluto_config = build_pluto_config(descriptor, config)?;
        // Don't actually open the iiod connection here — keep the
        // existing semantics where opening happens lazily inside
        // `rx::start` / `PlutoSink::play_buffer`. Eager-opening would
        // burn a TCP handshake and serialise the two directions
        // through one connection that we don't actually want shared
        // (RX and TX each get their own).
        let device = PlutoDevice {
            descriptor: descriptor.clone(),
            config: config.clone(),
            pluto_config,
        };
        Ok(Box::new(device))
    }
}

/// TCP-probe the iiod endpoint of `uri` to decide whether to surface it in
/// the device list. Returns the address that answered, `None` when none did
/// inside [`DISCOVERY_PROBE_TIMEOUT`]. We don't bother with the VERSION
/// handshake: anything listening on port 30431 is iiod by convention,
/// and the full handshake happens later in `device::open`.
fn probe_iiod(uri: &str) -> Option<IpAddr> {
    let target = parse_pluto_target(uri).ok()?;
    let stream = connect_stream(&target.socket_addr_str(), DISCOVERY_PROBE_TIMEOUT).ok()?;
    Some(stream.peer_addr().ok()?.ip())
}

/// URIs of the reachable Plutos that are not among `known` (URIs). A Pluto
/// that answers at the address of a known one, or under a second name, is
/// the same Pluto and is left out.
pub fn discover_missing(known: &[String]) -> Vec<String> {
    missing(&discovery_uris(), known, probe_iiod)
}

/// URIs the discovery tries.
pub fn discovery_uris() -> Vec<String> {
    DISCOVERY_HOSTS
        .iter()
        .map(|(host, _)| format!("ip:{host}"))
        .collect()
}

fn missing(
    candidates: &[String],
    known: &[String],
    probe: impl Fn(&str) -> Option<IpAddr>,
) -> Vec<String> {
    let mut seen: Vec<IpAddr> = known.iter().filter_map(|uri| probe(uri)).collect();
    let mut found = Vec::new();
    for uri in candidates.iter().filter(|uri| !known.contains(uri)) {
        if let Some(addr) = probe(uri).filter(|addr| !seen.contains(addr)) {
            seen.push(addr);
            found.push(uri.clone());
        }
    }
    found
}

/// Open Pluto — owns its [`PlutoConfig`] until dropped.
pub struct PlutoDevice {
    descriptor: DeviceDescriptor,
    config: SdrConfig,
    pluto_config: PlutoConfig,
}

impl SdrDevice for PlutoDevice {
    fn descriptor(&self) -> &DeviceDescriptor {
        &self.descriptor
    }

    fn config(&self) -> &SdrConfig {
        &self.config
    }

    fn capabilities(&self) -> &BackendCapabilities {
        pluto_capabilities()
    }

    fn start_rx(
        &mut self,
    ) -> Result<(SdrCaptureHandle, std::sync::mpsc::Receiver<Vec<f32>>), SdrError> {
        // Always wire the Radio-tab channels: the telemetry/control
        // overhead is negligible and the GUI decides whether to consume
        // them. Keeps one code path for the SDR RX session.
        let (handle, rx, telemetry, control) =
            rx::start_radio(&self.pluto_config).map_err(SdrError::backend)?;
        Ok((SdrCaptureHandle::with_radio(handle, telemetry, control), rx))
    }

    fn tx_sink(&self) -> Option<Arc<dyn io_audio::SampleSink>> {
        Some(Arc::new(PlutoSink::new(self.pluto_config.clone())))
    }

    fn voice_sink(&self) -> Option<Arc<dyn VoiceSink>> {
        Some(Arc::new(PlutoSink::new(PlutoConfig {
            tx_attenuation_db: voice_tx_attenuation_db(&self.config),
            ..self.pluto_config.clone()
        })))
    }

    fn update_rx_freq(&mut self, hz: u64) -> Result<(), SdrError> {
        // Out-of-stream LO retune (capture not running, or one-shot).
        // The live Radio-tab path retunes from inside the capture
        // thread via RadioCommand instead; this serves callers that
        // hold the device object directly.
        rx::live_lo_write(&self.pluto_config.uri, hz).map_err(SdrError::backend)?;
        self.pluto_config.rx_freq_hz = hz;
        self.config.rx_freq_hz = hz;
        Ok(())
    }
    fn update_tx_freq(&mut self, _hz: u64) -> Result<(), SdrError> {
        Err(SdrError::NotImplemented)
    }
    fn update_gain(&mut self, _gain: GainSetting) -> Result<(), SdrError> {
        Err(SdrError::NotImplemented)
    }
    fn update_antenna(&mut self, _choice: AntennaChoice) -> Result<(), SdrError> {
        Err(SdrError::NotImplemented)
    }
}

/// TX attenuation of a config without one (dB).
const DEFAULT_TX_ATTENUATION_DB: f64 = 10.0;

/// Attenuation added for voice while its own power was never set (dB).
const VOICE_TX_BACKOFF_DB: f64 = 6.0;

/// `backend_extras` key of the TX attenuation of the modem, dB.
pub const TX_ATTENUATION_KEY: &str = "tx_attenuation_db";
/// `backend_extras` key of the TX attenuation of SSB phone, dB.
pub const VOICE_TX_ATTENUATION_KEY: &str = "voice_tx_attenuation_db";

/// `backend_extras` key of the highest TX power allowed, dB re full output.
pub const TX_POWER_MAX_KEY: &str = "tx_power_max_db";
/// Default of [`TX_POWER_MAX_KEY`]: 20 dB below full output.
pub const DEFAULT_TX_POWER_MAX_DB: f64 = -20.0;
/// AD9361 TX attenuation range, dB.
const TX_ATTENUATION_MAX_DB: f64 = 89.75;

/// Lowest TX attenuation (dB) `cfg` allows: minus its TX power limit,
/// within the AD9361 range. Every TX path (burst, tune carrier, live
/// power) clamps to it.
pub fn min_tx_attenuation_db(cfg: &SdrConfig) -> f64 {
    let max_db = cfg
        .backend_extras
        .get(TX_POWER_MAX_KEY)
        .and_then(|v| v.as_f64())
        .unwrap_or(DEFAULT_TX_POWER_MAX_DB);
    (-max_db).clamp(0.0, TX_ATTENUATION_MAX_DB)
}

/// `atten_db` clamped to the AD9361 range and to the power limit of `cfg`.
pub fn limit_tx_attenuation_db(cfg: &SdrConfig, atten_db: f64) -> f64 {
    atten_db.clamp(min_tx_attenuation_db(cfg), TX_ATTENUATION_MAX_DB)
}

/// TX attenuation (dB) of SSB phone, within the power limit of `cfg`.
fn voice_tx_attenuation_db(cfg: &SdrConfig) -> f64 {
    let extra = |key: &str| cfg.backend_extras.get(key).and_then(|v| v.as_f64());
    let own = extra(VOICE_TX_ATTENUATION_KEY).unwrap_or_else(|| {
        extra(TX_ATTENUATION_KEY).unwrap_or(DEFAULT_TX_ATTENUATION_DB) + VOICE_TX_BACKOFF_DB
    });
    limit_tx_attenuation_db(cfg, own)
}

/// Translate a generic [`SdrConfig`] into the Pluto-specific
/// [`PlutoConfig`].
///
/// Validation is deliberate but light — out-of-range frequencies and
/// gain shapes that don't match this backend's capabilities are
/// rejected with [`SdrError::InvalidConfig`]; everything else is
/// passed through and let the iiod attribute write fail loudly if the
/// chip doesn't like it.
pub fn build_pluto_config(
    descriptor: &DeviceDescriptor,
    cfg: &SdrConfig,
) -> Result<PlutoConfig, SdrError> {
    // Gain — Pluto has only the DbContinuous shape. Reject anything
    // else outright so a forgotten settings.json migration surfaces
    // as an InvalidConfig rather than a silent gain default.
    let (rx_gain_mode, rx_gain_db) = match &cfg.gain {
        GainSetting::Manual(ManualGainValue::Db { db }) => (RxGainMode::Manual, *db),
        GainSetting::Manual(other) => {
            return Err(SdrError::InvalidConfig {
                field: "gain",
                detail: format!("Pluto expects Manual::Db, got {other:?}"),
            });
        }
        GainSetting::AgcMode { id, .. } => {
            // `lna_state` is irrelevant on the AD9361 (DbContinuous shape);
            // we accept the field on the wire but ignore its value.
            let mode = RxGainMode::from_iio_str(id).ok_or_else(|| SdrError::InvalidConfig {
                field: "gain",
                detail: format!("unknown AGC mode '{id}' for Pluto"),
            })?;
            // Default manual gain when AGC is engaged; the AD9361
            // ignores `rx_gain_db` outside Manual but PlutoConfig
            // still needs an i32 for the field.
            (mode, 30)
        }
    };

    // backend_extras — read with sane defaults that match
    // PlutoConfig::default() so the GUI behaves identically.
    let tx_attenuation_db = limit_tx_attenuation_db(
        cfg,
        cfg.backend_extras
            .get(TX_ATTENUATION_KEY)
            .and_then(|v| v.as_f64())
            .unwrap_or(DEFAULT_TX_ATTENUATION_DB),
    );
    let prefer_low_rate = cfg
        .backend_extras
        .get("prefer_low_rate")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let tx_chain_delay_ms = cfg
        .backend_extras
        .get("tx_chain_delay_ms")
        .and_then(|v| v.as_u64())
        .map_or(DEFAULT_TX_CHAIN_DELAY_MS, |ms| ms.min(1000) as u32);

    Ok(PlutoConfig {
        uri: descriptor.id.clone(),
        rx_freq_hz: cfg.rx_freq_hz,
        tx_freq_hz: cfg.tx_freq_hz,
        rx_gain_mode,
        rx_gain_db,
        tx_attenuation_db,
        rf_bandwidth_hz: cfg.rf_bandwidth_hz.unwrap_or(200_000),
        prefer_low_rate,
        rx_max_deviation_hz: cfg.max_deviation_hz,
        rx_demod_mode: cfg.rx_demod_mode,
        rx_ssb_bandwidth_hz: cfg.ssb_bandwidth_hz,
        rx_audio_shift_hz: cfg.rx_audio_shift_hz(),
        tx_deviation_hz: cfg.tx_deviation_hz,
        ctcss_freq_hz: cfg.ctcss_freq_hz,
        ctcss_level: cfg.ctcss_level,
        tx_chain_delay_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_missing_plutos_are_found() {
        let usb = "ip:192.168.2.1".to_string();
        let mdns = "ip:pluto.local".to_string();
        let lan = "ip:192.168.1.50".to_string();
        let hosts = [usb.clone(), mdns.clone()];
        let network = |uri: &str| -> Option<IpAddr> {
            match uri {
                "ip:192.168.2.1" => "192.168.2.1".parse().ok(),
                "ip:pluto.local" | "ip:192.168.1.50" => "192.168.1.50".parse().ok(),
                _ => None,
            }
        };
        assert_eq!(missing(&hosts, &[], network), hosts);
        // The name leads to a Pluto already known by its address.
        assert_eq!(missing(&hosts, &[lan], network), [usb.as_str()]);
        assert!(missing(&hosts, &hosts, network).is_empty());
        // One Pluto on USB answers at both.
        let one = |_: &str| -> Option<IpAddr> { "192.168.2.1".parse().ok() };
        assert_eq!(missing(&hosts, &[], one), [usb]);
        // A known one that is off is not added again.
        assert!(missing(&hosts, &hosts, |_| None).is_empty());
        assert!(missing(&hosts, &[], |_| None).is_empty());
    }

    #[test]
    fn voice_has_its_own_power_under_the_same_limit() {
        let voice = |extras: &[(&str, f64)]| {
            voice_tx_attenuation_db(&SdrConfig {
                backend_extras: extras
                    .iter()
                    .map(|&(k, v)| (k.to_string(), v.into()))
                    .collect(),
                ..SdrConfig::default()
            })
        };
        let modem = ("tx_attenuation_db", 30.0);
        assert_eq!(voice(&[modem]), 36.0);
        assert_eq!(voice(&[modem, ("voice_tx_attenuation_db", 41.5)]), 41.5);
        // The default limit is 20 dB under full output.
        assert_eq!(voice(&[modem, ("voice_tx_attenuation_db", 5.0)]), 20.0);
    }
}

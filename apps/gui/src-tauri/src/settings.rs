//! Persistent GUI settings (`settings.json`), in their own folder so the
//! V5 GUI never reads or rewrites another modem's settings.

use crate::overlay::{default_overlay_slots, Overlay};
use sdr_core::{DemodMode, GainSetting, ManualGainValue, SdrConfig};
use sdr_pluto::backend as pluto;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use v5_phy::FamilyId;
use v5_worker_base::sounder::{DEFAULT_REPEATERS, SIMPLEX};

/// Application folder name under the OS config / data directories.
pub const APP_DIR: &str = "newmodem-v5";

/// Default base URL of the collector. An empty URL disables submission.
pub const DEFAULT_COLLECTOR_URL: &str = "https://hb9tob.ch";

/// Hosts the collector was reached at before [`DEFAULT_COLLECTOR_URL`]: a
/// saved URL on one of them moves to the default at load, so that a new
/// version takes every station to the new address.
const FORMER_COLLECTOR_HOSTS: &[&str] = &["hb9tob.duckdns.org", "hb9tob-modem.duckdns.org"];

/// True when `url` points at a former collector host (any scheme, case or
/// trailing slash).
fn is_former_collector_url(url: &str) -> bool {
    let url = url.trim().trim_end_matches('/').to_ascii_lowercase();
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(&url);
    FORMER_COLLECTOR_HOSTS.contains(&host)
}

/// TX level of one station setup, from a sounding (sweet spot - 2 dB) or
/// set by hand. A station is a callsign with a TX rig through a relay:
/// the sweet spot depends on all three.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationLevel {
    pub callsign: String,
    pub tx_rig: String,
    /// Repeater or "Simplex".
    pub relay: String,
    pub tx_level_dbfs: f32,
    /// Sweet spot the level was derived from (`None` when set by hand).
    #[serde(default)]
    pub sweet_spot_dbfs: Option<f32>,
    /// Unix time of the sounding or of the manual entry.
    #[serde(default)]
    pub ts_unix: i64,
}

impl StationLevel {
    fn same_station(&self, callsign: &str, tx_rig: &str, relay: &str) -> bool {
        self.callsign.trim().eq_ignore_ascii_case(callsign.trim())
            && self.tx_rig.trim().eq_ignore_ascii_case(tx_rig.trim())
            && self.relay.trim().eq_ignore_ascii_case(relay.trim())
    }
}

/// Image sizes the TX tab offers, and the one a new station starts with.
const TX_RESIZES: [&str; 4] = ["none", TX_RESIZE_DEFAULT, "800x600", "free"];
const TX_RESIZE_DEFAULT: &str = "1920x1080";

/// TX profile a family starts with.
fn default_tx_profile(family: FamilyId) -> &'static str {
    match family {
        FamilyId::Fm => "INSANE8",
        FamilyId::Qo100 => "TURBO8",
    }
}

/// What the station sets differently for FM and for QO-100: devices, PTT,
/// rigs, relay, TX level, image encoding, profiles and monitoring. Each
/// family keeps its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelSettings {
    /// Composite SDR name (`"pluto:usb:1.6.5"`) or a plain sound-card name;
    /// `sdr_registry::parse_composite_name` tells them apart.
    pub rx_device: String,
    pub tx_device: String,

    pub ptt_enabled: bool,
    pub ptt_port: String,
    pub ptt_use_rts: bool,
    pub ptt_use_dtr: bool,
    /// RTS line level when transmitting (true = high).
    pub ptt_rts_tx_high: bool,
    pub ptt_dtr_tx_high: bool,

    /// Peak TX level in dBFS when the current station has no stored level.
    pub tx_level_dbfs: f32,
    /// This station's transceivers and the relay in use. With `callsign`
    /// they select the entry of `station_levels` the TX uses, and they
    /// pre-fill the sounder form.
    pub tx_rig: String,
    pub rx_rig: String,
    pub relay: String,
    /// NBFM pre-emphasis +6 dB/octave on the TX audio (FM transceiver
    /// without the PM slope); the peak stays at the TX level.
    pub tx_preemphasis_enabled: bool,

    /// AVIF quality (0-100).
    pub tx_quality: u32,
    /// RaptorQ repair packets of a burst, percent of K.
    pub tx_repair_pct: u32,
    /// TX profile name.
    pub tx_mode: String,
    pub tx_resize: String,
    pub tx_free_w: u32,
    pub tx_free_h: u32,
    /// AVIF encoder speed.
    pub tx_speed: u32,
    /// Longest image transmission allowed, in minutes (estimated duration).
    pub tx_image_max_min: u32,
    pub tx_save_wav: bool,
    /// Profiles the receiver searches (names from the family's profile
    /// table); empty = all of them.
    pub rx_profiles: Vec<String>,
    /// TX no longer stops RX before transmitting (RX and TX on separate
    /// devices).
    pub full_duplex_enabled: bool,
    /// Persistent UI state for the Radio tab's monitoring controls.
    pub radio: RadioUiSettings,
}

impl Default for ChannelSettings {
    fn default() -> Self {
        Self::for_family(FamilyId::Fm)
    }
}

/// Relay of the QO-100 family: the transponder, never chosen.
pub const QO100_RELAY: &str = "QO100";

/// The relay a family imposes (QO-100: the transponder); none in FM, where
/// the operator chooses among the repeaters and Simplex.
pub fn fixed_relay(family: FamilyId) -> Option<&'static str> {
    (family == FamilyId::Qo100).then_some(QO100_RELAY)
}

impl ChannelSettings {
    /// Settings of a family on a new station.
    fn for_family(family: FamilyId) -> Self {
        ChannelSettings {
            rx_device: String::new(),
            tx_device: String::new(),
            ptt_enabled: false,
            ptt_port: String::new(),
            ptt_use_rts: true,
            ptt_use_dtr: false,
            ptt_rts_tx_high: true,
            ptt_dtr_tx_high: true,
            tx_level_dbfs: v5_phy::modulate::TX_LEVEL_DBFS_DEFAULT,
            tx_rig: String::new(),
            rx_rig: String::new(),
            relay: fixed_relay(family)
                .unwrap_or(DEFAULT_REPEATERS[0])
                .to_string(),
            tx_preemphasis_enabled: false,
            tx_quality: 30,
            tx_repair_pct: v5_framing::raptorq_codec::REPAIR_PCT_DEFAULT,
            tx_mode: default_tx_profile(family).to_string(),
            tx_resize: TX_RESIZE_DEFAULT.to_string(),
            tx_free_w: 800,
            tx_free_h: 600,
            tx_speed: 4,
            tx_image_max_min: 5,
            tx_save_wav: false,
            rx_profiles: Vec::new(),
            full_duplex_enabled: false,
            radio: RadioUiSettings::default(),
        }
    }

    /// Settings of a family used for the first time: its own profiles and
    /// image encoding, on the equipment in use.
    fn first_use(&self, family: FamilyId) -> Self {
        let new = Self::for_family(family);
        let mut first = ChannelSettings {
            tx_quality: new.tx_quality,
            tx_repair_pct: new.tx_repair_pct,
            tx_mode: new.tx_mode,
            tx_resize: new.tx_resize,
            tx_free_w: new.tx_free_w,
            tx_free_h: new.tx_free_h,
            tx_speed: new.tx_speed,
            tx_preemphasis_enabled: new.tx_preemphasis_enabled,
            rx_profiles: new.rx_profiles,
            ..self.clone()
        };
        first.check_relay(family);
        first
    }

    /// The relay of the family: the imposed one, or (FM) a repeater rather
    /// than the QO-100 transponder.
    fn check_relay(&mut self, family: FamilyId) {
        if let Some(relay) = fixed_relay(family) {
            self.relay = relay.to_string();
        } else if self.relay.eq_ignore_ascii_case(QO100_RELAY) {
            self.relay = DEFAULT_REPEATERS[0].to_string();
        }
    }

    /// An image size that is not offered becomes the default one.
    fn check_resize(&mut self) {
        if !TX_RESIZES.contains(&self.tx_resize.as_str()) {
            self.tx_resize = TX_RESIZE_DEFAULT.to_string();
        }
    }
}

/// A frequency kept by the operator under a short name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FreqMemory {
    pub name: String,
    /// Sky frequency.
    pub freq_hz: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub callsign: String,
    /// Maidenhead grid locator of the local station; sent with collector
    /// submissions. Empty = unset.
    pub locator: String,
    /// Repeaters offered in the relay lists (editable); "Simplex" is
    /// always offered after them.
    pub repeaters: Vec<String>,
    /// Calibrated TX levels, one per station setup.
    pub station_levels: Vec<StationLevel>,
    /// `"alsa"` (direct hw PCM, Linux default) or `"cpal"`.
    pub audio_backend: String,
    /// With the direct ALSA backend, let `default`/`pulse`/`pipewire` go
    /// through the sound server (the GUI asks for confirmation).
    pub audio_sound_server_fallback: bool,

    /// Base URL of the collector; empty disables submission.
    pub collector_url: String,
    /// Offer to send the modem journal when leaving after some activity.
    pub journal_prompt_on_exit: bool,

    pub tx_history_max: u32,
    /// Channel family of the station (spec section 2.1): selects the profile
    /// table of TX and RX; never signalled on air.
    pub channel_family: FamilyId,
    /// Show the messages of the QO-100 beacon in their own tab.
    pub beacon_messages: bool,
    /// Frequency memories of the Radio tab in QO-100, after the fixed one
    /// ([`QO100_CALL_HZ`]).
    pub qo100_memories: Vec<FreqMemory>,
    pub overlays: Vec<Overlay>,
    pub active_overlay: u32,
    pub overlay_default_seeded: bool,

    /// Per-backend SDR config and MRU favourites, keyed by
    /// `SdrBackend::id()`.
    pub sdr_settings: SdrSettings,

    /// Settings of the channel family in use.
    #[serde(flatten)]
    pub channel: ChannelSettings,
    /// Settings of the families not in use, back when the station returns
    /// to them (see [`Settings::switch_family`]).
    pub other_channels: HashMap<FamilyId, ChannelSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            callsign: String::new(),
            locator: String::new(),
            repeaters: DEFAULT_REPEATERS.iter().map(|r| r.to_string()).collect(),
            station_levels: Vec::new(),
            audio_backend: io_audio::AudioBackend::platform_default()
                .as_str()
                .to_string(),
            audio_sound_server_fallback: false,
            collector_url: DEFAULT_COLLECTOR_URL.to_string(),
            journal_prompt_on_exit: true,
            tx_history_max: 100,
            channel_family: FamilyId::Fm,
            beacon_messages: false,
            qo100_memories: Vec::new(),
            overlays: default_overlay_slots(),
            active_overlay: 0,
            overlay_default_seeded: false,
            sdr_settings: SdrSettings::default(),
            channel: ChannelSettings::for_family(FamilyId::Fm),
            other_channels: HashMap::new(),
        }
    }
}

/// Persistent UI state for the Radio tab's monitoring controls. These
/// are GUI-side preferences the frontend pushes to the live SDR session
/// via Tauri commands (`set_squelch` / `set_monitor_output` /
/// `set_monitor_volume`) plus the S-meter calibration trim it reads when
/// drawing the needle. None of them is read back from a running capture,
/// so the GUI re-applies them on Radio-tab entry. Global (not
/// per-backend): the monitoring chain is independent of which SDR feeds
/// it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RadioUiSettings {
    /// Audio squelch engaged on the monitor path.
    pub squelch_enabled: bool,
    /// Squelch threshold in dBFS (UI range -120..0).
    pub squelch_dbfs: f32,
    /// Monitor output device name; `None` = monitoring off.
    pub monitor_device: Option<String>,
    /// Monitor volume as a linear gain (UI shows 0..150 %).
    pub monitor_volume: f32,
    /// S-meter calibration trim in dB, added to the dBFS→dBm estimate.
    pub smeter_cal_trim_db: f32,
    /// RF FFT temporal-smoothing strength, 0..95 % (0 = off).
    pub fft_smooth_pct: f32,
    /// Spectrum peak-hold "hang" time in ms before the decay starts.
    pub hang_ms: f32,
    /// Spectrum peak-hold decay rate in dB/s (0 = disabled).
    pub decay_db_s: f32,
    /// Bottom of the spectrum/waterfall level window, dBFS.
    pub level_min_dbfs: f32,
    /// Top of the spectrum/waterfall level window, dBFS.
    pub level_max_dbfs: f32,
    /// SSB phone.
    pub voice: VoiceSettings,
}

/// SSB phone of the Radio tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSettings {
    /// Microphone; `None` = closed.
    pub mic_device: Option<String>,
    pub mic_gain_db: f32,
    pub compressor: bool,
    /// Amount of compression, 0..20 dB.
    pub compression_db: f32,
    /// Noise reduction of the listening.
    pub noise_reduction: bool,
    /// Its strength, 0..100 %.
    pub noise_reduction_pct: f32,
    /// Keep hearing the downlink while talking.
    pub listen_return: bool,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        VoiceSettings {
            mic_device: None,
            mic_gain_db: 0.0,
            compressor: true,
            compression_db: 12.0,
            noise_reduction: false,
            noise_reduction_pct: 50.0,
            listen_return: false,
        }
    }
}

impl Default for RadioUiSettings {
    fn default() -> Self {
        RadioUiSettings {
            squelch_enabled: false,
            squelch_dbfs: -80.0,
            monitor_device: None,
            monitor_volume: 0.80,
            smeter_cal_trim_db: 0.0,
            fft_smooth_pct: 50.0,
            hang_ms: 225.0,
            decay_db_s: 55.0,
            level_min_dbfs: -120.0,
            level_max_dbfs: -20.0,
            voice: VoiceSettings::default(),
        }
    }
}

/// SDR-side persistent state. One entry per registered backend.
/// The GUI seeds
/// each entry on demand via [`Settings::sdr_config_for`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SdrSettings {
    #[serde(default)]
    pub backends: HashMap<String, BackendSettings>,
    #[serde(default)]
    pub plutos: PlutoList,
}

/// How the Plutos offered as devices are found.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlutoList {
    /// Search the network each time the devices are listed.
    pub auto_discovery: bool,
    /// Plutos always offered, without asking the network.
    pub devices: Vec<PlutoEntry>,
    /// Levels of each Pluto, by URI, for each channel family. `None` in the
    /// files written before the split; [`load`] fills it.
    pub levels: Option<HashMap<String, HashMap<FamilyId, PlutoLevels>>>,
}

/// Levels of one Pluto: each has its own antenna, preamplifier and power
/// amplifier. The names are those of [`SdrConfig`], whose values
/// they replace (see [`Settings::sdr_config_for`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlutoLevels {
    pub gain: GainSetting,
    pub backend_extras: PlutoTxLevels,
    pub radio: ReceptionLevels,
}

impl Default for PlutoLevels {
    fn default() -> Self {
        PlutoLevels {
            // The AD9361 driver's own default: smooth tracking for ham-band
            // receive.
            gain: GainSetting::AgcMode {
                id: "slow_attack".into(),
                lna_state: None,
            },
            backend_extras: PlutoTxLevels::default(),
            radio: ReceptionLevels::default(),
        }
    }
}

/// TX levels of a Pluto. The defaults keep a Pluto used for the first time
/// far below full power.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlutoTxLevels {
    /// Highest TX power allowed, dB re full output.
    pub tx_power_max_db: f64,
    pub tx_attenuation_db: f64,
    /// SSB phone; `None` until set (it then follows the modem).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_tx_attenuation_db: Option<f64>,
}

impl Default for PlutoTxLevels {
    fn default() -> Self {
        PlutoTxLevels {
            tx_power_max_db: pluto::DEFAULT_TX_POWER_MAX_DB,
            tx_attenuation_db: 30.0,
            voice_tx_attenuation_db: None,
        }
    }
}

/// Levels of the Radio tab that depend on the receiver; same meaning as in
/// [`RadioUiSettings`], which holds those of the other receivers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReceptionLevels {
    pub squelch_enabled: bool,
    pub squelch_dbfs: f32,
    pub smeter_cal_trim_db: f32,
    pub level_min_dbfs: f32,
    pub level_max_dbfs: f32,
}

impl Default for ReceptionLevels {
    fn default() -> Self {
        Self::from(&RadioUiSettings::default())
    }
}

impl From<&RadioUiSettings> for ReceptionLevels {
    fn from(r: &RadioUiSettings) -> Self {
        ReceptionLevels {
            squelch_enabled: r.squelch_enabled,
            squelch_dbfs: r.squelch_dbfs,
            smeter_cal_trim_db: r.smeter_cal_trim_db,
            level_min_dbfs: r.level_min_dbfs,
            level_max_dbfs: r.level_max_dbfs,
        }
    }
}

impl PlutoLevels {
    /// Put these levels in the config a Pluto is opened with.
    fn apply_to(&self, cfg: &mut SdrConfig) {
        let tx = &self.backend_extras;
        cfg.gain = self.gain.clone();
        for (key, value) in [
            (pluto::TX_POWER_MAX_KEY, Some(tx.tx_power_max_db)),
            (pluto::TX_ATTENUATION_KEY, Some(tx.tx_attenuation_db)),
            (pluto::VOICE_TX_ATTENUATION_KEY, tx.voice_tx_attenuation_db),
        ] {
            match value {
                Some(v) => cfg.backend_extras.insert(key.into(), v.into()),
                None => cfg.backend_extras.remove(key),
            };
        }
    }

    /// Take the levels out of a config shared by all the Plutos.
    fn take_from(cfg: &mut SdrConfig, radio: ReceptionLevels) -> Self {
        let mut take = |key: &str| cfg.backend_extras.remove(key).and_then(|v| v.as_f64());
        let new = PlutoTxLevels::default();
        let backend_extras = PlutoTxLevels {
            tx_power_max_db: take(pluto::TX_POWER_MAX_KEY).unwrap_or(new.tx_power_max_db),
            tx_attenuation_db: take(pluto::TX_ATTENUATION_KEY).unwrap_or(new.tx_attenuation_db),
            voice_tx_attenuation_db: take(pluto::VOICE_TX_ATTENUATION_KEY),
        };
        PlutoLevels {
            gain: cfg.gain.clone(),
            backend_extras,
            radio,
        }
    }
}

impl Default for PlutoList {
    fn default() -> Self {
        PlutoList {
            auto_discovery: true,
            devices: Vec::new(),
            levels: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlutoEntry {
    /// `ip:<address>`, as `sdr_pluto::iiod::canonical_uri` writes it.
    pub uri: String,
    /// Name shown in the device lists; may be empty.
    pub name: String,
}

impl PlutoEntry {
    /// Row of the device lists.
    pub fn label(&self) -> String {
        let address = self.uri.strip_prefix("ip:").unwrap_or(&self.uri);
        match self.name.trim() {
            "" => format!("Pluto SDR — {address}"),
            name => format!("{name} ({address})"),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BackendSettings {
    /// Whether the GUI should attempt to enumerate this backend. **Off
    /// by default** so a fresh install (or an upgrade landing without
    /// this field) doesn't try to dlopen the vendor library for every
    /// compiled-in backend at startup. The Paramètres panel exposes a
    /// per-backend checkbox the operator ticks to opt in. Behaviour
    /// when this is `false`:
    ///   * `list_sdr_devices(backend_id)` returns an empty Vec without
    ///     touching the backend
    ///   * the GUI device dropdown carries no entry for that backend
    ///
    /// Enabling the checkbox triggers the one-shot library load
    /// (runtime-loaded backends like rtlsdr and sdrplay-on-Linux);
    /// failure to load surfaces as an inline "Bibliothèque manquante"
    /// status next to the checkbox.
    #[serde(default)]
    pub enabled: bool,
    /// SDR config of each channel family: FM and QO-100 keep their own
    /// frequencies, demodulator, filters, LNB/shift and TX power.
    #[serde(default)]
    pub configs: HashMap<FamilyId, SdrConfig>,
    /// Single config of settings files written before the per-family split;
    /// [`load`] moves it to the station's family.
    #[serde(default, skip_serializing)]
    config: Option<SdrConfig>,
    /// MRU list of recently-used frequencies, in Hz (most-recent
    /// first, capped at 6, deduplicated on insert).
    #[serde(default)]
    pub freq_favorites: Vec<u64>,
}

impl Settings {
    /// Build the [`SdrConfig`] to hand to a particular backend: the stored
    /// config of `backend_id` for the station's channel family if any, else
    /// [`default_sdr_config_for`]; the `device_id` is overwritten with the
    /// live composite parse. The demodulator follows the family, and a Pluto
    /// brings its own levels.
    pub fn sdr_config_for(&self, backend_id: &str, device_id: &str) -> SdrConfig {
        let family = self.channel_family;
        let mut cfg = self
            .sdr_settings
            .backends
            .get(backend_id)
            .and_then(|bs| bs.configs.get(&family).cloned())
            .unwrap_or_else(|| default_sdr_config_for(backend_id, family));
        cfg.backend_id = backend_id.to_string();
        cfg.device_id = device_id.to_string();
        cfg.rx_demod_mode = demod_mode_of(family);
        if backend_id == pluto::BACKEND_ID {
            let levels = self.sdr_settings.plutos.levels.as_ref();
            levels
                .and_then(|l| l.get(device_id)?.get(&family))
                .cloned()
                .unwrap_or_default()
                .apply_to(&mut cfg);
        }
        cfg
    }

    /// Change the channel family: the settings of the one left are kept,
    /// those of the new one come back as they were left.
    pub fn switch_family(&mut self, family: FamilyId) {
        if family == self.channel_family {
            return;
        }
        let next = self
            .other_channels
            .remove(&family)
            .unwrap_or_else(|| self.channel.first_use(family));
        let left = std::mem::replace(&mut self.channel, next);
        self.other_channels.insert(self.channel_family, left);
        self.channel_family = family;
    }

    /// Move the single config of an older settings file to the station's
    /// channel family.
    fn split_sdr_configs_by_family(&mut self) {
        let family = self.channel_family;
        for bs in self.sdr_settings.backends.values_mut() {
            if let Some(cfg) = bs.config.take() {
                bs.configs.entry(family).or_insert(cfg);
            }
        }
    }

    /// Give the levels all the Plutos shared in an older settings file to
    /// each of those it could reach or name; one met later starts with the
    /// defaults.
    fn split_levels_by_pluto(&mut self) {
        if self.sdr_settings.plutos.levels.is_some() {
            return;
        }
        let mut uris = pluto::discovery_uris();
        uris.extend(
            self.sdr_settings
                .plutos
                .devices
                .iter()
                .map(|p| p.uri.clone()),
        );
        for channel in self.other_channels.values().chain([&self.channel]) {
            for device in [&channel.rx_device, &channel.tx_device] {
                uris.extend(device.strip_prefix("pluto:").map(str::to_string));
            }
        }
        let mut levels: HashMap<String, HashMap<FamilyId, PlutoLevels>> = HashMap::new();
        if let Some(bs) = self.sdr_settings.backends.get_mut(pluto::BACKEND_ID) {
            for (&family, cfg) in &mut bs.configs {
                let channel = if family == self.channel_family {
                    Some(&self.channel)
                } else {
                    self.other_channels.get(&family)
                };
                let radio = channel.map(|c| (&c.radio).into()).unwrap_or_default();
                let shared = PlutoLevels::take_from(cfg, radio);
                for uri in &uris {
                    levels
                        .entry(uri.clone())
                        .or_default()
                        .insert(family, shared.clone());
                }
            }
        }
        self.sdr_settings.plutos.levels = Some(levels);
    }

    /// TX level of the current station (callsign, TX rig, relay), or the
    /// default level when it was never calibrated.
    pub fn effective_tx_level_dbfs(&self) -> f32 {
        self.station_level(&self.callsign, &self.channel.tx_rig, &self.channel.relay)
            .map_or(self.channel.tx_level_dbfs, |s| s.tx_level_dbfs)
    }

    pub fn station_level(
        &self,
        callsign: &str,
        tx_rig: &str,
        relay: &str,
    ) -> Option<&StationLevel> {
        self.station_levels
            .iter()
            .find(|s| s.same_station(callsign, tx_rig, relay))
    }

    /// Insert or replace the level of a station.
    pub fn store_station_level(&mut self, level: StationLevel) {
        self.station_levels
            .retain(|s| !s.same_station(&level.callsign, &level.tx_rig, &level.relay));
        self.station_levels.push(level);
    }

    /// Relays offered: the one the family imposes (QO-100), otherwise the
    /// editable repeater list, then "Simplex".
    pub fn relay_choices(&self) -> Vec<String> {
        if let Some(relay) = fixed_relay(self.channel_family) {
            return vec![relay.to_string()];
        }
        let mut out: Vec<String> = Vec::new();
        for r in &self.repeaters {
            let r = r.trim().to_uppercase();
            if !r.is_empty()
                && !r.eq_ignore_ascii_case(SIMPLEX)
                && !r.eq_ignore_ascii_case(QO100_RELAY)
                && !out.contains(&r)
            {
                out.push(r);
            }
        }
        out.push(SIMPLEX.to_string());
        out
    }
}

/// Demodulator of a channel family: NBFM for FM, SSB USB for QO-100.
pub fn demod_mode_of(family: FamilyId) -> DemodMode {
    match family {
        FamilyId::Fm => DemodMode::Nbfm,
        FamilyId::Qo100 => DemodMode::SsbUsb,
    }
}

/// QO-100 narrowband transponder: middle BPSK beacon (sky), universal LNB
/// LO and uplink shift (TX = sky + shift).
pub const QO100_BEACON_HZ: u64 = 10_489_750_000;
/// Calling frequency of the modem (sky): first memory of the Radio tab, and
/// dial of a new station.
pub const QO100_CALL_HZ: u64 = 10_489_934_000;
pub const QO100_LNB_LO_HZ: u64 = 9_750_000_000;
pub const QO100_SHIFT_HZ: i64 = -8_089_500_000;

/// Default config of a backend for a channel family. QO-100 starts on the
/// calling frequency, the LO on the middle beacon, with the LNB, the uplink shift, the 7 kHz SSB filter
/// (so the 2200 Hz RX audio shift, spec section 1), and on a Pluto an RF
/// filter that passes the whole transponder.
pub fn default_sdr_config_for(backend_id: &str, family: FamilyId) -> SdrConfig {
    let mut cfg = default_fm_sdr_config_for(backend_id);
    cfg.rx_demod_mode = demod_mode_of(family);
    if family == FamilyId::Qo100 {
        let if_hz = QO100_BEACON_HZ - QO100_LNB_LO_HZ;
        cfg.rx_freq_hz = QO100_CALL_HZ - QO100_LNB_LO_HZ;
        cfg.tx_freq_hz = (QO100_CALL_HZ as i64 + QO100_SHIFT_HZ) as u64;
        cfg.ssb_bandwidth_hz = 7_000.0;
        if backend_id == "pluto" {
            cfg.rf_bandwidth_hz = Some(540_000);
        }
        let ex = &mut cfg.backend_extras;
        ex.insert("lnb_enabled".into(), serde_json::json!(true));
        ex.insert("lnb_lo_hz".into(), serde_json::json!(QO100_LNB_LO_HZ));
        ex.insert("tx_rx_shift_hz".into(), serde_json::json!(QO100_SHIFT_HZ));
        ex.insert("rx_lo_hz".into(), serde_json::json!(if_hz));
    }
    cfg
}

/// FM defaults of the known backends. Keys come from the
/// `SdrBackend::id()` of each compiled-in impl. Unknown IDs get a
/// barely-useful blank config; the GUI's first save replaces it.
fn default_fm_sdr_config_for(backend_id: &str) -> SdrConfig {
    match backend_id {
        "pluto" => {
            let mut cfg = SdrConfig {
                backend_id: "pluto".into(),
                device_id: String::new(),
                rx_freq_hz: 145_500_000,
                tx_freq_hz: 145_500_000,
                max_deviation_hz: 5_000.0,
                tx_deviation_hz: 5_000.0,
                rf_bandwidth_hz: Some(200_000),
                ..SdrConfig::default()
            };
            PlutoLevels::default().apply_to(&mut cfg);
            cfg.backend_extras
                .insert("prefer_low_rate".into(), serde_json::json!(true));
            cfg
        }
        "sdrplay" => {
            let mut cfg = SdrConfig {
                backend_id: "sdrplay".into(),
                device_id: String::new(),
                rx_freq_hz: 145_500_000,
                tx_freq_hz: 145_500_000,
                // RSPduo VHF-default — LNA mid-band, IF gRdB at 40,
                // AGC off (manual gain). Maps onto SdrplayConfig
                // (lna_state=4, if_gain_reduction_db=40, AgcMode::Disable).
                gain: GainSetting::Manual(ManualGainValue::LnaPlusIf {
                    lna_state: 4,
                    if_grdb: 40,
                }),
                max_deviation_hz: 5_000.0,
                tx_deviation_hz: 5_000.0,
                antenna: "fifty".into(),
                ..SdrConfig::default()
            };
            cfg.backend_extras
                .insert("tuner".into(), serde_json::json!("B"));
            cfg.backend_extras
                .insert("decimation".into(), serde_json::json!(4));
            cfg
        }
        "rtlsdr" => {
            // RTL-SDR Blog V3 / V4 default: 2 m simplex, mid-table gain
            // (≈ 28 dB on the R820T-family ladder), bias-T off, PPM
            // correction 0. The frontend builds ManualGainValue::Discrete
            // with the matching index from BackendCapabilities.
            let mut cfg = SdrConfig {
                backend_id: "rtlsdr".into(),
                device_id: String::new(),
                rx_freq_hz: 145_500_000,
                tx_freq_hz: 145_500_000,
                // Step 22 ≈ 40.2 dB on the R820T-family ladder — much
                // better default for typical 2 m signals than the
                // mid-table 28 dB. The user can still drop it via the
                // GUI dropdown.
                gain: GainSetting::Manual(ManualGainValue::Discrete { step_idx: 22 }),
                max_deviation_hz: 5_000.0,
                tx_deviation_hz: 5_000.0,
                ..SdrConfig::default()
            };
            cfg.backend_extras
                .insert("ppm_correction".into(), serde_json::json!(0));
            cfg.backend_extras
                .insert("direct_sampling".into(), serde_json::json!(false));
            cfg
        }
        _ => SdrConfig {
            backend_id: backend_id.to_string(),
            ..SdrConfig::default()
        },
    }
}

/// Portable mode: if a `portable.txt` marker file sits next to the GUI
/// executable, all state (settings, RX captures, sessions) is confined
/// to `<exe_dir>/data/`. Otherwise `None` and we fall back to standard
/// OS paths (`%APPDATA%`, `~/Downloads`).
pub fn portable_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    if dir.join("portable.txt").exists() {
        Some(dir.join("data"))
    } else {
        None
    }
}

fn settings_path() -> PathBuf {
    if let Some(root) = portable_root() {
        return root.join("settings.json");
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR)
        .join("settings.json")
}

pub fn load() -> Settings {
    let mut s: Settings = std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    s.split_sdr_configs_by_family();
    s.split_levels_by_pluto();
    s.channel.check_resize();
    s.channel.check_relay(s.channel_family);
    for (family, channel) in &mut s.other_channels {
        channel.check_resize();
        channel.check_relay(*family);
    }
    if is_former_collector_url(&s.collector_url) {
        s.collector_url = DEFAULT_COLLECTOR_URL.to_string();
    }
    s
}

/// True when the operator chose an empty collector URL ("no submission").
pub fn collector_disabled() -> bool {
    load().collector_url.trim().is_empty()
}

pub fn save(s: &Settings) -> Result<(), String> {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(call: &str, rig: &str, relay: &str, l: f32) -> StationLevel {
        StationLevel {
            callsign: call.into(),
            tx_rig: rig.into(),
            relay: relay.into(),
            tx_level_dbfs: l,
            sweet_spot_dbfs: Some(l + 2.0),
            ts_unix: 0,
        }
    }

    #[test]
    fn empty_collector_url_is_kept() {
        let s: Settings = serde_json::from_str(r#"{"collector_url": ""}"#).unwrap();
        assert_eq!(s.collector_url, "");
        let missing: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.collector_url, DEFAULT_COLLECTOR_URL);
    }

    /// A URL saved on a former collector host moves to the new default; any
    /// other URL (or none) is the operator's choice and stays.
    #[test]
    fn former_collector_urls_are_recognised() {
        for url in [
            "https://hb9tob.duckdns.org",
            "https://hb9tob.duckdns.org/",
            "http://HB9TOB.duckdns.org",
            " https://hb9tob-modem.duckdns.org ",
        ] {
            assert!(is_former_collector_url(url), "{url}");
        }
        for url in [
            "",
            DEFAULT_COLLECTOR_URL,
            "https://example.org",
            "https://hb9tob.duckdns.org/x",
        ] {
            assert!(!is_former_collector_url(url), "{url}");
        }
    }

    #[test]
    fn plutos_are_searched_until_the_operator_says_otherwise() {
        let s: Settings = serde_json::from_str(r#"{"sdr_settings": {"backends": {}}}"#).unwrap();
        assert!(s.sdr_settings.plutos.devices.is_empty());
        assert!(s.sdr_settings.plutos.auto_discovery);
    }

    /// (max power, modem, voice) as the backend gets them.
    fn tx_levels(s: &Settings, uri: &str) -> (f64, f64, Option<f64>) {
        let cfg = s.sdr_config_for("pluto", uri);
        let level = |key: &str| cfg.backend_extras.get(key).and_then(|v| v.as_f64());
        (
            level(pluto::TX_POWER_MAX_KEY).unwrap(),
            level(pluto::TX_ATTENUATION_KEY).unwrap(),
            level(pluto::VOICE_TX_ATTENUATION_KEY),
        )
    }

    #[test]
    fn each_pluto_has_its_own_levels_in_each_family() {
        let mut s = Settings::default();
        let own = PlutoLevels {
            gain: GainSetting::Manual(ManualGainValue::Db { db: 12 }),
            backend_extras: PlutoTxLevels {
                tx_power_max_db: -3.0,
                tx_attenuation_db: 5.0,
                voice_tx_attenuation_db: Some(8.0),
            },
            radio: ReceptionLevels::default(),
        };
        s.sdr_settings.plutos.levels = Some(HashMap::from([(
            "ip:10.0.0.2".to_string(),
            HashMap::from([(FamilyId::Qo100, own)]),
        )]));
        let new = (-20.0, 30.0, None);
        assert_eq!(tx_levels(&s, "ip:10.0.0.2"), new);
        s.channel_family = FamilyId::Qo100;
        s = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(tx_levels(&s, "ip:10.0.0.2"), (-3.0, 5.0, Some(8.0)));
        assert!(matches!(
            s.sdr_config_for("pluto", "ip:10.0.0.2").gain,
            GainSetting::Manual(ManualGainValue::Db { db: 12 })
        ));
        // Never the power of another one.
        assert_eq!(tx_levels(&s, "ip:10.0.0.3"), new);
    }

    #[test]
    fn shared_levels_go_once_to_the_plutos_known() {
        let mut s: Settings = serde_json::from_str(
            r#"{"tx_device": "pluto:ip:10.0.0.2", "radio": {"squelch_dbfs": -91.0},
                "sdr_settings": {"backends": {"pluto": {"configs": {"fm": {
                  "gain": {"kind": "agc_mode", "id": "hybrid"},
                  "backend_extras": {"tx_power_max_db": -6.0, "tx_attenuation_db": 9.0,
                                     "voice_tx_attenuation_db": 14.0}}}}}}}"#,
        )
        .unwrap();
        s.split_levels_by_pluto();
        for uri in ["ip:10.0.0.2", "ip:pluto.local", "ip:192.168.2.1"] {
            assert_eq!(tx_levels(&s, uri), (-6.0, 9.0, Some(14.0)), "{uri}");
            let levels = &s.sdr_settings.plutos.levels.as_ref().unwrap()[uri][&FamilyId::Fm];
            assert_eq!(levels.radio.squelch_dbfs, -91.0);
            assert!(matches!(&levels.gain, GainSetting::AgcMode { id, .. } if id == "hybrid"));
        }
        // One selected later does not inherit them, even after a restart.
        s.channel.tx_device = "pluto:ip:10.0.0.3".into();
        s = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        s.split_levels_by_pluto();
        assert_eq!(tx_levels(&s, "ip:10.0.0.3"), (-20.0, 30.0, None));
        assert_eq!(tx_levels(&s, "ip:10.0.0.2"), (-6.0, 9.0, Some(14.0)));
    }

    #[test]
    fn a_pluto_shows_its_name() {
        let mut p = PlutoEntry {
            uri: "ip:192.168.1.50".into(),
            name: " Shack ".into(),
        };
        assert_eq!(p.label(), "Shack (192.168.1.50)");
        p.name.clear();
        assert_eq!(p.label(), "Pluto SDR — 192.168.1.50");
    }

    #[test]
    fn station_level_selects_by_callsign_rig_and_relay() {
        let mut s = Settings {
            callsign: "HB9TOB".into(),
            ..Settings::default()
        };
        s.channel.tx_rig = "FTX-1".into();
        s.channel.relay = "HB9MM".into();
        assert_eq!(s.effective_tx_level_dbfs(), s.channel.tx_level_dbfs);
        s.store_station_level(level("hb9tob", "FTX-1", "HB9MM", -11.0));
        s.store_station_level(level("HB9TOB", "FTX-1", "Simplex", -7.0));
        assert_eq!(s.effective_tx_level_dbfs(), -11.0);
        s.store_station_level(level("HB9TOB", "ftx-1", "hb9mm", -10.0));
        assert_eq!(s.station_levels.len(), 2);
        assert_eq!(s.effective_tx_level_dbfs(), -10.0);
        s.channel.relay = "Simplex".into();
        assert_eq!(s.effective_tx_level_dbfs(), -7.0);
    }

    #[test]
    fn single_sdr_config_moves_to_the_station_family() {
        let mut s: Settings = serde_json::from_str(
            r#"{"channel_family": "qo100",
                "sdr_settings": {"backends": {"pluto": {"enabled": true,
                  "config": {"rx_freq_hz": 739800000}}}}}"#,
        )
        .unwrap();
        s.split_sdr_configs_by_family();
        let bs = &s.sdr_settings.backends["pluto"];
        assert!(bs.config.is_none());
        assert_eq!(bs.configs[&FamilyId::Qo100].rx_freq_hz, 739_800_000);
        assert!(!bs.configs.contains_key(&FamilyId::Fm));
        let json = serde_json::to_value(&s).unwrap();
        assert!(json["sdr_settings"]["backends"]["pluto"]
            .get("config")
            .is_none());
        assert!(json["sdr_settings"]["backends"]["pluto"]["configs"]["qo100"].is_object());
    }

    #[test]
    fn each_family_keeps_its_own_sdr_config() {
        let mut s = Settings::default();
        let mut fm = default_sdr_config_for("pluto", FamilyId::Fm);
        fm.rx_freq_hz = 433_500_000;
        let mut qo = default_sdr_config_for("pluto", FamilyId::Qo100);
        qo.rx_freq_hz = 739_900_000;
        let bs = s.sdr_settings.backends.entry("pluto".into()).or_default();
        bs.configs.insert(FamilyId::Fm, fm);
        bs.configs.insert(FamilyId::Qo100, qo);
        assert_eq!(s.sdr_config_for("pluto", "usb:1").rx_freq_hz, 433_500_000);
        assert_eq!(
            s.sdr_config_for("pluto", "usb:1").rx_demod_mode,
            DemodMode::Nbfm
        );
        s.channel_family = FamilyId::Qo100;
        let cfg = s.sdr_config_for("pluto", "usb:1");
        assert_eq!(cfg.rx_freq_hz, 739_900_000);
        assert_eq!(cfg.rx_demod_mode, DemodMode::SsbUsb);
        assert_eq!(cfg.device_id, "usb:1");
    }

    #[test]
    fn qo100_default_sits_on_the_calling_frequency_with_lnb_and_shift() {
        let cfg = default_sdr_config_for("pluto", FamilyId::Qo100);
        assert_eq!(cfg.rx_freq_hz + QO100_LNB_LO_HZ, 10_489_934_000);
        assert_eq!(cfg.tx_freq_hz, 2_400_434_000);
        assert_eq!(
            cfg.backend_extras["rx_lo_hz"],
            serde_json::json!(QO100_BEACON_HZ - QO100_LNB_LO_HZ)
        );
        use crate::qo100_band::{tx_refusal, TxUse};
        assert!(tx_refusal(QO100_CALL_HZ, TxUse::Modem).is_none());
        assert_eq!(cfg.rx_demod_mode, DemodMode::SsbUsb);
        assert_eq!(cfg.rf_bandwidth_hz, Some(540_000));
        assert_eq!(cfg.backend_extras["lnb_enabled"], serde_json::json!(true));
        let fm = default_sdr_config_for("pluto", FamilyId::Fm);
        assert_eq!(fm.rx_freq_hz, 145_500_000);
        assert_eq!(fm.rx_demod_mode, DemodMode::Nbfm);
    }

    /// A new station: repair 10 %, AVIF quality 30 at speed 4, 1920x1080,
    /// INSANE8 in FM and TURBO8 on QO-100, both searched by the receiver.
    #[test]
    fn defaults_of_each_family() {
        let mut s: Settings = serde_json::from_str("{}").unwrap();
        for (family, profile) in [(FamilyId::Fm, "INSANE8"), (FamilyId::Qo100, "TURBO8")] {
            s.switch_family(family);
            let c = &s.channel;
            assert_eq!(c.tx_mode, profile);
            assert_eq!((c.tx_repair_pct, c.tx_quality, c.tx_speed), (10, 30, 4));
            assert_eq!(c.tx_resize, "1920x1080");
            let searched = crate::rx_session::rx_profiles(family.family(), &[]).unwrap();
            assert!(searched.iter().any(|p| p.name == profile));
        }
    }

    #[test]
    fn each_family_gets_its_settings_back() {
        let mut s = Settings::default();
        s.channel.rx_device = "pluto:usb:1".into();
        s.channel.ptt_port = "COM5".into();
        s.channel.tx_mode = "HIGH".into();
        s.channel.tx_quality = 12;
        s.channel.rx_profiles = vec!["HIGH".into()];
        let fm = s.channel.clone();

        // First time on QO-100: same equipment, profiles of the family.
        s.switch_family(FamilyId::Qo100);
        assert_eq!(s.channel.rx_device, "pluto:usb:1");
        assert_eq!(s.channel.tx_mode, "TURBO8");
        assert_eq!(s.channel.relay, QO100_RELAY);
        assert!(s.channel.rx_profiles.is_empty());
        s.channel.rx_device = "USB Audio".into();
        s.channel.relay = "QO100".into();
        s.channel.radio.squelch_dbfs = -93.0;
        s.channel.full_duplex_enabled = true;
        let qo100 = s.channel.clone();

        // Back and forth, through the settings file.
        for (family, kept) in [(FamilyId::Fm, &fm), (FamilyId::Qo100, &qo100)] {
            s.switch_family(family);
            s = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(s.channel_family, family);
            assert_eq!(&s.channel, kept);
            assert_eq!(s.other_channels.len(), 1);
        }
    }

    /// The settings of the family in use stay at the top level of the file.
    #[test]
    fn settings_of_the_family_in_use_are_flat_in_the_file() {
        let s: Settings =
            serde_json::from_str(r#"{"tx_mode": "TURBO", "tx_level_dbfs": -11.0}"#).unwrap();
        assert_eq!(s.channel.tx_mode, "TURBO");
        assert_eq!(s.channel.tx_level_dbfs, -11.0);
        assert_eq!(s.channel.tx_quality, 30);
        assert_eq!(serde_json::to_value(&s).unwrap()["tx_mode"], "TURBO");
    }

    #[test]
    fn an_image_size_no_longer_offered_becomes_the_default() {
        let mut c = ChannelSettings {
            tx_resize: "1920x1024".into(),
            ..ChannelSettings::default()
        };
        c.check_resize();
        assert_eq!(c.tx_resize, "1920x1080");
        c.tx_resize = "free".into();
        c.check_resize();
        assert_eq!(c.tx_resize, "free");
    }

    #[test]
    fn relays_end_with_simplex() {
        let s = Settings {
            repeaters: vec!["hb9mm".into(), "HB9F".into(), "simplex".into(), " ".into()],
            ..Settings::default()
        };
        assert_eq!(s.relay_choices(), vec!["HB9MM", "HB9F", "Simplex"]);
    }

    /// QO-100 has one relay, the transponder; FM never offers it.
    #[test]
    fn the_relay_follows_the_family() {
        let mut s = Settings {
            repeaters: vec!["QO100".into(), "HB9MM".into()],
            ..Settings::default()
        };
        assert_eq!(s.relay_choices(), vec!["HB9MM", "Simplex"]);
        s.channel.relay = "HB9MM".into();
        s.switch_family(FamilyId::Qo100);
        assert_eq!(s.relay_choices(), vec![QO100_RELAY]);
        assert_eq!(s.channel.relay, QO100_RELAY);
        s.switch_family(FamilyId::Fm);
        assert_eq!(s.channel.relay, "HB9MM");

        let mut c = ChannelSettings {
            relay: "qo100".into(),
            ..ChannelSettings::default()
        };
        c.check_relay(FamilyId::Fm);
        assert_eq!(c.relay, DEFAULT_REPEATERS[0]);
        c.check_relay(FamilyId::Qo100);
        assert_eq!(c.relay, QO100_RELAY);
    }
}

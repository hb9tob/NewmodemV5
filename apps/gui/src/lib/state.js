// Shared layer — the single mutable app-state store.
// `currentSettings` / `modemProfiles` are reassigned only through the setters
// here (ESM imported bindings are read-only in other modules), while every tab
// reads them live and mutates their PROPERTIES (currentSettings.x = y) freely.
// Imports nothing.

export let currentSettings = {
  callsign: "",
  rx_device: "",
  tx_device: "",
  ptt_enabled: false,
  ptt_port: "",
  ptt_use_rts: true,
  ptt_use_dtr: false,
  ptt_rts_tx_high: true,
  ptt_dtr_tx_high: true,
  /// Default TX peak level (dBFS); a calibrated station level wins.
  tx_level_dbfs: -8,
  tx_rig: "",
  rx_rig: "",
  /// Repeater in use ("Simplex" for a direct link).
  relay: "",
  repeaters: ["HB9MM"],
  /// Calibrated TX levels, one per (callsign, TX rig, relay).
  station_levels: [],
  tx_preemphasis_enabled: false,
  tx_save_wav: false,
  audio_backend: "alsa",
  audio_sound_server_fallback: false,
  collector_url: "",
  /// Offer to send the modem journal on exit (see tabs/journal.js).
  journal_prompt_on_exit: true,
  tx_quality: 30,
  tx_repair_pct: 10,
  tx_mode: "INSANE8",
  tx_resize: "1920x1080",
  tx_free_w: 800,
  tx_free_h: 600,
  tx_speed: 4,
  /// Channel family (station setting): "fm" or "qo100". Mirror of the
  /// Rust-side `channel_family`.
  channel_family: "fm",
  /// Profiles searched by the RX (names in the family's table); empty = all.
  rx_profiles: [],
  /// If true, TX no longer stops RX before transmitting and a dedicated
  /// TX progress bar (violet → logo blue) appears above the RX bar
  /// while both run concurrently. Mirror of the Rust-side
  /// `full_duplex_enabled`.
  full_duplex_enabled: false,
  /// Show the Beacon tab (QO-100, SDR receiver). Mirror of the Rust-side
  /// `beacon_messages`.
  beacon_messages: false,
  /// QO-100 frequency memories of the operator, [{name, freq_hz}] (sky).
  qo100_memories: [],
  overlays: [],
  active_overlay: 0,
  // Radio-tab monitoring controls (mirror of the Rust RadioUiSettings).
  radio: {
    squelch_enabled: false,
    squelch_dbfs: -80,
    monitor_device: null,
    monitor_volume: 0.80,
    smeter_cal_trim_db: 0,
  },
};

export let modemProfiles = [];

/// QO-100 TX gate: French reasons why a TX at the dialed frequency is refused
/// (band plan, qo100_band.rs), or null, for the modem, voice and the Tune
/// carrier. Set by the Radio tab, read by the TX buttons; the backend refuses
/// the same TX on its own.
export const txBand = { modem: null, voice: null, tune: null };

/// SSB phone on the air (tabs/voice.js): no other transmission meanwhile.
export const voiceTx = { active: false };

// Reassign the store bindings. Other modules import `currentSettings` /
// `modemProfiles` as live read-only bindings and must call these to REPLACE the
// object (property mutation `currentSettings.x = y` stays direct everywhere).
export function setSettings(s) {
  currentSettings = s;
}

export function setModemProfiles(p) {
  modemProfiles = p;
}

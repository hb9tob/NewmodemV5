#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! NewModem V5 GUI (Tauri 2). The frontend (`../src`) is the ported legacy
//! HTML/JS; this backend drives `v5-worker` only:
//!
//! * [`rx_session`]: capture (sound card, SDR, WAV replay) -> ring -> RX worker;
//! * [`tx_session`]: payload preparation, bursts, TX history, continuation;
//! * [`sounder_cmd`]: channel sounder and TX level calibration;
//! * the Radio tab commands below drive the SDR session of an RX capture.
//!
//! Command-line argument: `--kiosk` forces the borderless fullscreen layout
//! (screens of at most 900x600 logical pixels get it anyway).

mod app_log;
mod collector_client;
mod journal_exit;
mod loss_capture;
mod modem_journal;
mod overlay;
mod ptt;
mod qo100_band;
mod rx_plan;
mod rx_session;
mod sdr_registry;
mod settings;
mod sounder_cmd;
mod tx_encode;
mod tx_session;
mod voice_cmd;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use io_audio::devices::{list_input_devices, list_output_devices, DeviceInfo};
use qo100_band::TxUse;
use sdr_core::{DeviceDescriptor, GainSetting, ManualGainValue};
use tauri::{AppHandle, Emitter, Manager, State};
use v5_worker::journal::Journal;
use v5_worker_base::radio::RadioUiCommand;
use v5_worker_base::{EventSink, SharedWavSink, TxHandle, WavSink};

use ptt::SharedPtt;
use rx_session::{CaptureSession, Source, StopReason};
use settings::Settings;
use sounder_cmd::SounderCapture;

/// Audio rate (Hz).
pub const FS: f64 = v5_dsp::types::AUDIO_RATE as f64;
/// Command-line argument forcing kiosk mode.
const KIOSK_ARG: &str = "--kiosk";

/// Command channel into the Radio session of the running SDR capture.
pub struct RadioControl {
    pub ui_tx: Sender<RadioUiCommand>,
}

pub struct AppState {
    /// What the modem does over time, publishable (see `modem_journal`).
    pub journal: Journal,
    pub exit: journal_exit::ExitControl,
    pub session: Mutex<Option<CaptureSession>>,
    pub save_dir: Arc<Mutex<PathBuf>>,
    /// Raw recording of the RX audio, teed by the capture pump.
    pub wav_sink: SharedWavSink,
    pub tx_source: Arc<Mutex<Option<Vec<u8>>>>,
    /// Payload ready to send (`tx_preview.avif` / `.zst`, or an archive).
    pub tx_payload_path: Arc<Mutex<Option<PathBuf>>>,
    /// TX history entry of the current payload once it was sent.
    pub tx_archive: Mutex<Option<String>>,
    /// One encode at a time (see `tx_session::compress_image`).
    pub tx_compressing: Mutex<()>,
    /// Bumped whenever the TX source changes, so a late encode of an old
    /// source does not become the payload.
    pub tx_source_gen: AtomicU64,
    /// File TX, sounder probe or voice in progress.
    pub tx_handle: Mutex<Option<TxHandle>>,
    pub ptt: SharedPtt,
    pub sounder_capture: Mutex<Option<SounderCapture>>,
    pub radio: Mutex<Option<RadioControl>>,
    /// Stop flag of the running Pluto CW tune carrier.
    pub tune_stop: Mutex<Option<Arc<AtomicBool>>>,
    /// Live TX attenuation of the tune carrier, in 1/100 dB, and the
    /// lowest attenuation (dB) its config allows.
    pub tune_atten: Mutex<Option<(Arc<AtomicU32>, f64)>>,
    /// Microphone and processing of the SSB phone.
    pub voice: voice_cmd::VoiceState,
}

impl AppState {
    /// A file, a sounder probe, voice or a tune carrier is on the air.
    pub fn transmitting(&self) -> bool {
        let slot = self
            .tx_handle
            .lock()
            .is_ok_and(|h| h.as_ref().is_some_and(|h| !h.is_finished()));
        slot || self.tuning()
    }

    /// A tune carrier is on the air.
    pub fn tuning(&self) -> bool {
        self.tune_stop
            .lock()
            .is_ok_and(|s| s.as_ref().is_some_and(|s| !s.load(Ordering::Relaxed)))
    }
}

/// `EventSink` onto the Tauri event bus.
pub struct TauriEventSink(pub AppHandle);

impl EventSink for TauriEventSink {
    fn emit_json(&self, name: &str, payload: serde_json::Value) {
        let _ = self.0.emit(name, payload);
    }
}

pub(crate) fn default_save_dir() -> PathBuf {
    if let Some(root) = settings::portable_root() {
        return root.join("rx");
    }
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(settings::APP_DIR)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ------------------------------------------------------------ devices

#[tauri::command]
fn list_audio_devices() -> Result<Vec<DeviceInfo>, String> {
    let devices = app_log::step("audio", "enumerating input devices", || {
        list_input_devices().map_err(|e| e.to_string())
    })?;
    log_devices("input", &devices);
    Ok(devices)
}

#[tauri::command]
fn list_output_audio_devices() -> Result<Vec<DeviceInfo>, String> {
    let devices = app_log::step("audio", "enumerating output devices", || {
        list_output_devices().map_err(|e| e.to_string())
    })?;
    log_devices("output", &devices);
    Ok(devices)
}

fn log_devices(kind: &str, devices: &[DeviceInfo]) {
    let names: Vec<&str> = devices.iter().map(|d| d.name.as_str()).collect();
    app_log::log(
        "audio",
        format!("{} {kind} devices: {names:?}", names.len()),
    );
}

/// Hardware playback level of an ALSA TX card (0..=100 %), `None` when the
/// card has no mixer (the frontend then hides the slider).
#[tauri::command]
fn get_tx_volume(device_name: String) -> Result<Option<u8>, String> {
    io_audio::alsa_mixer::playback_volume_pct(&device_name)
}

#[tauri::command]
fn set_tx_volume(device_name: String, pct: u8) -> Result<bool, String> {
    io_audio::alsa_mixer::set_playback_volume_pct(&device_name, pct)
}

#[tauri::command]
fn tx_device_has_mixer(device_name: String) -> bool {
    io_audio::alsa_mixer::is_alsa_card(&device_name)
}

#[derive(serde::Serialize)]
struct SdrBackendInfo {
    id: String,
    display_name: String,
    capabilities: sdr_core::BackendCapabilities,
}

#[tauri::command]
fn list_sdr_backends() -> Vec<SdrBackendInfo> {
    sdr_registry::registered_backends()
        .iter()
        .map(|b| SdrBackendInfo {
            id: b.id().to_string(),
            display_name: b.display_name().to_string(),
            capabilities: b.capabilities().clone(),
        })
        .collect()
}

/// Devices of one SDR backend; empty when the backend is disabled in the
/// settings (no library load as a side effect) or nothing is plugged in.
#[tauri::command]
fn list_sdr_devices(backend_id: String) -> Result<Vec<DeviceDescriptor>, String> {
    let sdr_settings = settings::load().sdr_settings;
    let enabled = sdr_settings
        .backends
        .get(&backend_id)
        .is_some_and(|b| b.enabled);
    if !enabled {
        return Ok(Vec::new());
    }
    let backend = sdr_registry::backend_by_id(&backend_id).map_err(|e| e.to_string())?;
    let devices = app_log::step("sdr", &format!("enumerating {backend_id} devices"), || {
        sdr_registry::list_devices(backend.as_ref(), &sdr_settings).map_err(|e| e.to_string())
    })?;
    let ids: Vec<&str> = devices.iter().map(|d| d.id.as_str()).collect();
    app_log::log(
        "sdr",
        format!("{backend_id}: {} devices {ids:?}", ids.len()),
    );
    Ok(devices)
}

/// The URI under which a Pluto address typed by the operator is kept.
#[tauri::command]
fn pluto_uri(address: String) -> Result<String, String> {
    sdr_pluto::iiod::canonical_uri(&address).map_err(|e| e.to_string())
}

/// URIs of the reachable Plutos that are not among `known`.
#[tauri::command(async)]
fn discover_plutos(known: Vec<String>) -> Vec<String> {
    let found = app_log::step("sdr", "searching for Plutos", || {
        Ok::<_, String>(sdr_pluto::backend::discover_missing(&known))
    })
    .unwrap_or_default();
    app_log::log("sdr", format!("Plutos not in the list: {found:?}"));
    found
}

#[derive(serde::Serialize)]
struct BackendLibraryStatus {
    available: bool,
    message: Option<String>,
}

/// Whether the runtime library of a backend loads on this host.
#[tauri::command]
fn get_backend_library_status(backend_id: String) -> BackendLibraryStatus {
    app_log::log("sdr", format!("loading the {backend_id} library"));
    let (available, missing) = match backend_id.as_str() {
        "pluto" => (true, ""),
        #[cfg(feature = "sdrplay")]
        "sdrplay" => (
            sdr_sdrplay::backend::SdrplayBackend.library_available(),
            "Bibliothèque libsdrplay_api introuvable : installer le SDK depuis https://www.sdrplay.com/api/.",
        ),
        "rtlsdr" => (
            sdr_rtlsdr::backend::RtlsdrBackend.library_available(),
            "Bibliothèque librtlsdr introuvable : installer le paquet `librtlsdr0`.",
        ),
        _ => {
            return BackendLibraryStatus {
                available: false,
                message: Some(format!("Backend inconnu : {backend_id}")),
            }
        }
    };
    app_log::log(
        "sdr",
        format!("{backend_id} library available: {available}"),
    );
    BackendLibraryStatus {
        available,
        message: (!available).then(|| missing.to_string()),
    }
}

/// Capabilities of the device behind a composite name (antennas, tuners,
/// gain table), falling back to the family capabilities.
#[tauri::command]
fn get_sdr_device_capabilities(
    composite_name: String,
) -> Result<sdr_core::BackendCapabilities, String> {
    let (backend, device_id) = sdr_registry::parse_composite_name(&composite_name)
        .ok_or_else(|| format!("nom de périphérique invalide : {composite_name}"))?;
    let descriptor = app_log::step("sdr", &format!("capabilities of {composite_name}"), || {
        sdr_registry::list_devices(backend.as_ref(), &settings::load().sdr_settings)
            .map_err(|e| e.to_string())
    })?
    .into_iter()
    .find(|d| d.id == device_id)
    .unwrap_or_else(|| {
        DeviceDescriptor::new(
            backend.id(),
            device_id,
            format!("{}:{device_id}", backend.id()),
        )
    });
    Ok(backend.capabilities_for(&descriptor).clone())
}

/// One row of the profile table (`v5-phy`).
#[derive(serde::Serialize)]
struct ProfileInfo {
    index: u8,
    name: &'static str,
    constellation: String,
    symbol_rate: f64,
    net_bit_rate: f64,
    superframe_s: f64,
    /// Bytes per codeword (RaptorQ symbol size T): profiles with the same
    /// value continue one session.
    k_bytes: usize,
    /// Searched by the receiver when the settings list none.
    default_rx: bool,
}

/// The profile table of the station's channel family (settings; spec
/// sections 2, 2.2).
#[tauri::command]
fn list_modem_profiles() -> Vec<ProfileInfo> {
    settings::load()
        .channel_family
        .family()
        .profiles
        .iter()
        .map(|p| ProfileInfo {
            index: p.index,
            name: p.name,
            constellation: format!("{:?}", p.constellation),
            symbol_rate: p.symbol_rate(),
            net_bit_rate: p.net_bit_rate(),
            superframe_s: p.symbols_to_s(p.l_sf()),
            k_bytes: p.k_bytes(),
            default_rx: rx_session::default_rx(p),
        })
        .collect()
}

#[tauri::command]
fn get_app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

// ------------------------------------------------------------ settings and PTT

#[derive(serde::Serialize, Clone)]
struct PttStatusEvent {
    /// "ok", "off" (disabled) or "error" (`message` explains).
    state: &'static str,
    message: String,
}

fn compute_ptt_status(slot: &SharedPtt, settings: &Settings) -> PttStatusEvent {
    match ptt::refresh(slot, settings) {
        Ok(Some(msg)) => PttStatusEvent {
            state: "ok",
            message: msg,
        },
        Ok(None) => PttStatusEvent {
            state: "off",
            message: "PTT désactivée".into(),
        },
        Err(e) => PttStatusEvent {
            state: "error",
            message: format!("PTT indisponible : {e}"),
        },
    }
}

#[tauri::command]
fn get_settings() -> Settings {
    settings::load()
}

#[tauri::command]
fn save_settings(
    settings: Settings,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    store_settings(&settings, &app, &state)
}

/// Change the channel family and return the settings, with those of the new
/// family as they were left. Refused during a transmission: the PTT and the
/// TX device may change with the family.
#[tauri::command]
fn set_channel_family(
    family: v5_phy::FamilyId,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Settings, String> {
    if state.transmitting() {
        return Err("transmitting".into());
    }
    let mut settings = settings::load();
    settings.switch_family(family);
    store_settings(&settings, &app, &state)?;
    Ok(settings)
}

fn store_settings(settings: &Settings, app: &AppHandle, state: &AppState) -> Result<(), String> {
    let previous = settings::load();
    settings::save(settings)?;
    modem_journal::record_settings_change(&state.journal, &previous, settings);
    // Re-opening the serial port flips RTS/DTR for a few ms and keys the
    // radio: only when a PTT field changed, or to recover a failed open.
    let ptt_changed = previous.channel.ptt_enabled != settings.channel.ptt_enabled
        || previous.channel.ptt_port != settings.channel.ptt_port
        || previous.channel.ptt_use_rts != settings.channel.ptt_use_rts
        || previous.channel.ptt_use_dtr != settings.channel.ptt_use_dtr
        || previous.channel.ptt_rts_tx_high != settings.channel.ptt_rts_tx_high
        || previous.channel.ptt_dtr_tx_high != settings.channel.ptt_dtr_tx_high;
    let needs_recovery =
        settings.channel.ptt_enabled && state.ptt.lock().map(|g| g.is_none()).unwrap_or(false);
    if (ptt_changed || needs_recovery) && !state.exit.is_quitting() {
        let _ = app.emit("ptt_status", compute_ptt_status(&state.ptt, settings));
    }
    follow_tx_dial(settings);
    Ok(())
}

/// Keep the TX LO of a Pluto used for TX on the frequency dialed, so that a
/// transmission finds it tuned.
fn follow_tx_dial(settings: &Settings) {
    if let Some((backend, device_id)) =
        sdr_registry::parse_composite_name(&settings.channel.tx_device)
    {
        let tx_hz = settings.sdr_config_for(backend.id(), device_id).tx_freq_hz;
        if backend.id() == "pluto" && tx_hz > 0 {
            sdr_pluto::follow_tx_dial(device_id, tx_hz);
        }
    }
}

/// The saved XIT of a Pluto used for TX, at start-up. Afterwards only
/// `set_xit` changes it: saves that finish out of order (one per keystroke)
/// would otherwise put back an older value.
fn apply_saved_xit(settings: &Settings) {
    if let Some((backend, device_id)) =
        sdr_registry::parse_composite_name(&settings.channel.tx_device)
    {
        if backend.id() == "pluto" {
            sdr_pluto::xit::set_xit_hz(settings.sdr_config_for(backend.id(), device_id).xit_hz);
        }
    }
}

/// Operator XIT (Hz) of the SDR transmitter, live, the running
/// transmission included; the frontend saves it.
#[tauri::command]
fn set_xit(hz: f32) {
    sdr_pluto::xit::set_xit_hz(hz);
}

#[tauri::command]
fn list_serial_ports() -> Vec<String> {
    app_log::log("ptt", "enumerating serial ports");
    let ports = ptt::list_ports();
    app_log::log("ptt", format!("serial ports: {ports:?}"));
    ports
}

#[tauri::command]
fn ptt_status(state: State<'_, AppState>) -> PttStatusEvent {
    if !settings::load().channel.ptt_enabled {
        return PttStatusEvent {
            state: "off",
            message: "PTT désactivée".into(),
        };
    }
    let active = state
        .ptt
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|c| c.port_name().to_string()));
    match active {
        Some(name) => PttStatusEvent {
            state: "ok",
            message: format!("PTT prête sur {name}"),
        },
        None => PttStatusEvent {
            state: "error",
            message: "PTT configurée mais port indisponible".into(),
        },
    }
}

/// Switch the PTT back to RX (no-op without a controller).
pub fn release_ptt_sounder(slot: &SharedPtt) {
    if let Ok(mut g) = slot.lock() {
        if let Some(ctrl) = g.as_mut() {
            if let Err(e) = ctrl.set_rx() {
                eprintln!("[ptt] set_rx: {e}");
            }
        }
    }
}

/// TX level used by the next burst (calibrated level of the current
/// station, else the default level of the settings).
#[tauri::command]
fn effective_tx_level() -> f32 {
    settings::load().effective_tx_level_dbfs()
}

// ------------------------------------------------------------ RX

#[tauri::command]
fn start_capture(
    device_name: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let mut guard = state.session.lock().map_err(|e| e.to_string())?;
    state.exit.ensure_running()?;
    if guard.is_some() {
        return Err("réception déjà en cours".into());
    }
    if state
        .sounder_capture
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false)
    {
        return Err("capture sondeur en cours".into());
    }
    *guard = Some(app_log::step(
        "rx",
        &format!("starting RX on {device_name:?}"),
        || rx_session::start(Source::Device(&device_name), &app, &state),
    )?);
    Ok(())
}

/// Replay a 48 kHz WAV in real time as if it were live audio.
#[tauri::command]
fn start_capture_from_wav(
    bytes: Vec<u8>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let samples = rx_session::decode_wav(bytes)?;
    let mut guard = state.session.lock().map_err(|e| e.to_string())?;
    state.exit.ensure_running()?;
    if guard.is_some() {
        return Err("réception déjà en cours".into());
    }
    *guard = Some(rx_session::start(Source::Wav(samples), &app, &state)?);
    Ok(())
}

#[tauri::command]
fn stop_capture(reason: StopReason, state: State<'_, AppState>) -> Result<(), String> {
    state.voice.close_mic();
    let session = state.session.lock().map_err(|e| e.to_string())?.take();
    if let Some(s) = session {
        s.stop(reason);
    }
    *state.radio.lock().map_err(|e| e.to_string())? = None;
    let recording = state.wav_sink.lock().map_err(|e| e.to_string())?.take();
    if let Some(sink) = recording {
        let _ = sink.finalize();
    }
    Ok(())
}

/// Open a received HTML page in the default browser. Only a `.html` /
/// `.htm` file under the save directory is opened.
#[tauri::command]
fn open_received_html(
    app: AppHandle,
    path: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let file = saved_file(&state, &path)?;
    if !is_html(&file) {
        return Err(format!("{path} : pas une page HTML reçue"));
    }
    app.opener()
        .open_path(file.to_string_lossy(), None::<&str>)
        .map_err(|e| e.to_string())
}

/// Bytes of a file under the save directory, for the page to use without
/// a cross-origin URL (the 360-degree viewer uploads them to WebGL).
#[tauri::command]
fn read_saved_file(
    path: String,
    state: State<'_, AppState>,
) -> Result<tauri::ipc::Response, String> {
    const MAX_BYTES: u64 = 64 << 20;
    let file = saved_file(&state, &path)?;
    let len = std::fs::metadata(&file).map_err(|e| e.to_string())?.len();
    if len > MAX_BYTES {
        return Err(format!("{path} : fichier trop gros"));
    }
    std::fs::read(&file)
        .map(tauri::ipc::Response::new)
        .map_err(|e| e.to_string())
}

/// `path` resolved, if it lies under the save directory.
fn saved_file(state: &AppState, path: &str) -> Result<PathBuf, String> {
    let dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    let dir = dir.canonicalize().map_err(|e| e.to_string())?;
    let file = PathBuf::from(path)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if file.starts_with(&dir) {
        Ok(file)
    } else {
        Err(format!("{path} : hors du dossier de réception"))
    }
}

fn is_html(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
}

#[tauri::command]
fn start_raw_recording(state: State<'_, AppState>) -> Result<String, String> {
    let mut slot = state.wav_sink.lock().map_err(|e| e.to_string())?;
    if slot.is_some() {
        return Err("enregistrement déjà en cours".into());
    }
    let dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("capture-{}.wav", now_unix()));
    let sink = WavSink::create(&path).map_err(|e| format!("{} : {e}", path.display()))?;
    *slot = Some(sink);
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
fn stop_raw_recording(state: State<'_, AppState>) -> Result<sounder_cmd::RecordingStatus, String> {
    let sink = state
        .wav_sink
        .lock()
        .map_err(|e| e.to_string())?
        .take()
        .ok_or_else(|| "aucun enregistrement en cours".to_string())?;
    let (path, samples) = sink.finalize().map_err(|e| e.to_string())?;
    Ok(sounder_cmd::RecordingStatus {
        path: path.to_string_lossy().into_owned(),
        samples,
        duration_sec: samples as f64 / FS,
    })
}

#[tauri::command]
fn is_raw_recording(state: State<'_, AppState>) -> bool {
    state.wav_sink.lock().map(|g| g.is_some()).unwrap_or(false)
}

#[tauri::command]
async fn submit_capture(
    args: collector_client::SubmitCaptureArgs,
) -> Result<collector_client::SubmitResult, String> {
    collector_client::submit(args).await
}

#[tauri::command]
async fn submit_sounding(
    args: collector_client::SubmitSoundingArgs,
) -> Result<collector_client::SubmitResult, String> {
    collector_client::submit_sounding(args).await
}

// ------------------------------------------------------------ Radio tab (SDR RX)

fn send_radio_cmd(state: &State<'_, AppState>, cmd: RadioUiCommand) -> Result<(), String> {
    let guard = state.radio.lock().map_err(|e| e.to_string())?;
    match guard.as_ref() {
        Some(ctrl) => ctrl
            .ui_tx
            .send(cmd)
            .map_err(|_| "session radio terminée".to_string()),
        None => Err("Radio indisponible : la source RX active n'est pas une SDR".into()),
    }
}

#[tauri::command]
fn set_radio_freq(hz: u64, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetFreq(hz))
}

/// RX audio plan of an SSB receiver with a `filter_hz` filter.
#[derive(serde::Serialize)]
struct RxPlan {
    /// The RX audio shift that goes with the filter.
    shift_hz: f32,
    /// French warnings when the CFO search of a searched profile does not
    /// fit (spec sections 1 and 8); empty when the plan is sound.
    warnings: Vec<String>,
}

#[tauri::command]
fn rx_audio_plan(filter_hz: f32) -> Result<RxPlan, String> {
    let cfg = settings::load();
    let profiles = rx_session::rx_profiles(cfg.channel_family.family(), &cfg.channel.rx_profiles)?;
    let shift_hz = sdr_core::rx_audio_shift_for(filter_hz);
    let warnings = rx_plan::warnings(&profiles, f64::from(shift_hz), f64::from(filter_hz));
    Ok(RxPlan { shift_hz, warnings })
}

#[tauri::command]
fn recenter_lo(state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::Recenter)
}

/// The tuned point is the QO-100 beacon: correct the LNB LO from it, put
/// the receiver back on the beacon and search it again. Ignored while the
/// beacon is locked. The result comes as `radio_lnb_corrected`.
#[tauri::command]
fn calibrate_beacon(state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::CalibrateBeacon)
}

/// Dish pointing on the QO-100 lower beacon, on or off: its level comes as
/// `radio_pointing`. Needs the beacon lock (QO-100 behind an LNB).
#[tauri::command]
fn set_pointing(on: bool, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetPointing(on))
}

/// Tell the pointing by a tone on the monitor output, in place of the
/// listening.
#[tauri::command]
fn set_pointing_tone(on: bool, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetPointingTone(on))
}

/// LNB LO (Hz) typed by the operator: the receiver moves, the dial stays.
#[tauri::command]
fn set_lnb_lo(hz: u64, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetLnb(hz))
}

/// TX attenuation in 1/100 dB, clamped to the AD9361 range and to `floor_db`
/// (the TX power limit of the Pluto config).
fn tune_atten_centi_db(atten_db: f64, floor_db: f64) -> u32 {
    (atten_db.clamp(floor_db, 89.75) * 100.0) as u32
}

/// Start a CW tune carrier on the Pluto TX (uplink), full-duplex with a
/// running RX; it stops by itself after 30 s. `atten_db` is the initial TX
/// attenuation, `set_tune_power` rides it live. Pluto only.
#[tauri::command]
fn start_tune(
    device_name: String,
    atten_db: f64,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.exit.ensure_running()?;
    let (backend, device_id) = sdr_registry::parse_composite_name(&device_name)
        .ok_or_else(|| "Périphérique inconnu.".to_string())?;
    if backend.id() != "pluto" {
        return Err("La fonction Tune n'est disponible que sur le Pluto.".into());
    }
    let settings = settings::load();
    qo100_band::check_station_tx(&settings, &device_name, TxUse::Tune)?;
    if !v5_worker_base::tx_slot_free(&mut *state.tx_handle.lock().map_err(|e| e.to_string())?) {
        return Err("TX déjà en cours".into());
    }
    let cfg = settings.sdr_config_for("pluto", device_id);
    if cfg.tx_freq_hz == 0 {
        return Err("Fréquence TX nulle — accordez d'abord (QO-100).".into());
    }
    if let Some(old) = state.tune_stop.lock().map_err(|e| e.to_string())?.take() {
        old.store(true, Ordering::Relaxed);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let floor_db = sdr_pluto::backend::min_tx_attenuation_db(&cfg);
    let atten = Arc::new(AtomicU32::new(tune_atten_centi_db(atten_db, floor_db)));
    let (uri, tx_lo) = (device_id.to_string(), cfg.tx_freq_hz);
    let (stop_t, atten_t) = (Arc::clone(&stop), Arc::clone(&atten));
    std::thread::spawn(move || {
        if let Err(e) = sdr_pluto::tx::run_tune_carrier(
            &uri,
            tx_lo,
            sdr_pluto::PREFERRED_SAMPLE_RATE_HZ,
            &stop_t,
            &atten_t,
            30,
        ) {
            eprintln!("[tune] {e}");
        }
        // Ended by itself (30 s, error): no longer on the air.
        stop_t.store(true, Ordering::Relaxed);
    });
    *state.tune_stop.lock().map_err(|e| e.to_string())? = Some(stop);
    *state.tune_atten.lock().map_err(|e| e.to_string())? = Some((atten, floor_db));
    Ok(())
}

/// The QO-100 NB band plan, for the Radio-tab overlay.
#[tauri::command]
fn qo100_band_plan() -> Vec<qo100_band::Segment> {
    qo100_band::BAND_PLAN.to_vec()
}

/// Why a QO-100 transmission dialed at `sky_hz` (downlink) is refused
/// (French), or `None` when it may go, for each use.
#[derive(serde::Serialize)]
struct TxRefusals {
    modem: Option<String>,
    voice: Option<String>,
    tune: Option<String>,
}

#[tauri::command]
fn qo100_tx_refusals(sky_hz: f64) -> TxRefusals {
    let refusal = |what| {
        if !sky_hz.is_finite() || sky_hz < 0.0 {
            return Some("Fréquence TX inconnue.".into());
        }
        qo100_band::tx_refusal(sky_hz.round() as u64, what)
    };
    TxRefusals {
        modem: refusal(TxUse::Modem),
        voice: refusal(TxUse::Voice),
        tune: refusal(TxUse::Tune),
    }
}

/// Stop the CW tune carrier, if any.
#[tauri::command]
fn stop_tune(state: State<'_, AppState>) -> Result<(), String> {
    if let Some(stop) = state.tune_stop.lock().map_err(|e| e.to_string())?.take() {
        stop.store(true, Ordering::Relaxed);
    }
    *state.tune_atten.lock().map_err(|e| e.to_string())? = None;
    Ok(())
}

/// Ride the tune-carrier TX attenuation live (dB). No-op when not tuning.
#[tauri::command]
fn set_tune_power(atten_db: f64, state: State<'_, AppState>) -> Result<(), String> {
    if let Some((atten, floor_db)) = state.tune_atten.lock().map_err(|e| e.to_string())?.as_ref() {
        atten.store(tune_atten_centi_db(atten_db, *floor_db), Ordering::Relaxed);
    }
    Ok(())
}

/// Live Pluto TX power: write the AD9361 TX hardware gain on a side
/// connection, so it applies at once to a TX in progress (the Radio-tab
/// power slider rides this), never above the TX power limit. No-op for
/// other devices.
#[tauri::command]
fn set_tx_power(device_name: String, atten_db: f64) -> Result<(), String> {
    match sdr_registry::parse_composite_name(&device_name) {
        Some((backend, device_id)) if backend.id() == "pluto" => {
            let cfg = settings::load().sdr_config_for("pluto", device_id);
            let atten_db = sdr_pluto::backend::limit_tx_attenuation_db(&cfg, atten_db);
            sdr_pluto::tx::set_tx_hardwaregain(device_id, atten_db).map_err(|e| e.to_string())
        }
        _ => Ok(()),
    }
}

/// `agc_mode = "manual"` uses `gain_db`; anything else is an AGC mode id.
#[tauri::command]
fn set_rx_gain(agc_mode: String, gain_db: i32, state: State<'_, AppState>) -> Result<(), String> {
    let gain = if agc_mode == "manual" {
        GainSetting::Manual(ManualGainValue::Db { db: gain_db })
    } else {
        GainSetting::AgcMode {
            id: agc_mode,
            lna_state: None,
        }
    };
    send_radio_cmd(&state, RadioUiCommand::SetGain(gain))
}

#[tauri::command]
fn set_radio_gain(gain: GainSetting, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetGain(gain))
}

#[tauri::command]
fn set_antenna(id: String, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetAntenna(id))
}

#[tauri::command]
fn set_deviation(hz: f32, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetDeviation(hz))
}

#[tauri::command]
fn set_ssb_bandwidth(hz: f32, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetSsbBandwidth(hz))
}

#[tauri::command]
fn set_squelch(dbfs: f32, enabled: bool, state: State<'_, AppState>) -> Result<(), String> {
    let threshold = if enabled { dbfs } else { f32::NEG_INFINITY };
    send_radio_cmd(&state, RadioUiCommand::SetSquelch(threshold))
}

/// Where the searched profiles land in the received audio, one band per
/// symbol rate: with the RX audio shift of an SDR receiver in SSB. Also
/// the top of that receiver's SSB filter, so that the spectrum shows the
/// whole searched range.
#[tauri::command]
fn rx_mode_bands() -> Result<rx_plan::RxAudioView, String> {
    let cfg = settings::load();
    let profiles = rx_session::rx_profiles(cfg.channel_family.family(), &cfg.channel.rx_profiles)?;
    let sdr = sdr_registry::parse_composite_name(&cfg.channel.rx_device)
        .map(|(backend, id)| cfg.sdr_config_for(backend.id(), id));
    let shift_hz = sdr.as_ref().map_or(0.0, |c| c.rx_audio_shift_hz());
    let audio_top_hz = sdr
        .filter(|c| c.rx_demod_mode == sdr_core::DemodMode::SsbUsb)
        .map(|c| f64::from(sdr_dsp::ssb_rx_chain::ssb_high_hz(c.ssb_bandwidth_hz)));
    Ok(rx_plan::RxAudioView {
        bands: rx_plan::mode_bands(&profiles, f64::from(shift_hz)),
        audio_top_hz,
    })
}

/// Operator RIT (Hz) of the SDR receiver, live; the frontend saves it.
#[tauri::command]
fn set_rit(hz: f64, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetOperatorRit(hz))
}

#[tauri::command]
fn set_monitor_output(device: Option<String>, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(
        &state,
        RadioUiCommand::SetMonitorDevice(device.filter(|d| !d.is_empty())),
    )
}

#[tauri::command]
fn set_monitor_volume(gain: f32, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetVolume(gain))
}

/// Noise reduction of the SSB listening, strength 0 to 1; `None` = off.
#[tauri::command]
fn set_noise_reduction(strength: Option<f32>, state: State<'_, AppState>) -> Result<(), String> {
    send_radio_cmd(&state, RadioUiCommand::SetNoiseReduction(strength))
}

// ------------------------------------------------------------ history

#[derive(serde::Serialize)]
struct RxHistoryItem {
    session_id: String,
    timestamp: i64,
    callsign: String,
    filename: String,
    /// Displayable / relayable file (the reassembled payload).
    file_path: String,
    is_image: bool,
    size_bytes: u64,
    mode: Option<String>,
}

fn image_ext(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [".avif", ".jpg", ".jpeg", ".png", ".webp"]
        .iter()
        .any(|e| p.ends_with(e))
}

#[tauri::command]
fn list_rx_history(state: State<'_, AppState>) -> Result<Vec<RxHistoryItem>, String> {
    let save_dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    Ok(rx_session::read_history(&save_dir)
        .into_iter()
        .filter(|r| std::path::Path::new(&r.path).exists())
        .map(|r| RxHistoryItem {
            session_id: format!("{:08x}", r.session_id),
            timestamp: r.timestamp,
            callsign: r.callsign,
            is_image: image_ext(&r.path),
            size_bytes: std::fs::metadata(&r.path).map(|m| m.len()).unwrap_or(0),
            filename: r.filename,
            file_path: r.path,
            mode: r.profile,
        })
        .collect())
}

/// Delete a history entry: `kind` "tx" (key = archived payload path) or
/// "rx" (key = received file path, which stays on disk).
#[tauri::command]
fn delete_history_item(
    kind: String,
    key: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let save_dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    match kind.as_str() {
        "tx" => {
            let meta = tx_session::tx_history_meta_path(&save_dir, &key)?;
            let _ = std::fs::remove_file(&key);
            let _ = std::fs::remove_file(meta);
            Ok(())
        }
        "rx" => rx_session::forget(&save_dir, &key),
        other => Err(format!("type inconnu : {other} (tx|rx)")),
    }
}

// ------------------------------------------------------------ files and overlays

#[tauri::command]
fn overlays_import_logo(bytes: Vec<u8>, original_name: String) -> Result<String, String> {
    overlay::import_logo_bytes(&bytes, &original_name)
}

#[tauri::command]
fn overlays_logos_dir() -> Result<String, String> {
    let dir = overlay::logos_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().into_owned())
}

#[tauri::command]
fn get_save_dir(state: State<'_, AppState>) -> Result<String, String> {
    Ok(state
        .save_dir
        .lock()
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned())
}

#[tauri::command]
fn set_save_dir(path: String, state: State<'_, AppState>) -> Result<(), String> {
    let p = PathBuf::from(path);
    std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    *state.save_dir.lock().map_err(|e| e.to_string())? = p;
    Ok(())
}

// ------------------------------------------------------------ start-up

/// Panics go to the journal (location only) and to the local log with a
/// backtrace and a dialog: the release profile aborts on panic and a
/// desktop launch has no stderr.
fn install_panic_hook() {
    let prior = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        prior(info);
        modem_journal::on_panic(info);
        app_log::on_panic(info);
    }));
}

/// Install the default logo in overlay slot 1 once per profile.
fn seed_default_overlay() {
    let mut s = settings::load();
    if s.overlay_default_seeded {
        return;
    }
    match overlay::ensure_default_logo() {
        Ok(filename) => {
            if let Some(slot) = s.overlays.get_mut(1) {
                if slot.text.is_none() && slot.logo.is_none() {
                    slot.name = "NewModem".to_string();
                    slot.logo = Some(overlay::LogoElement {
                        filename,
                        anchor: overlay::Anchor::TopLeft,
                        margin_x_pct: 0.0,
                        margin_y_pct: 0.0,
                        size_pct: 10.0,
                    });
                    if s.active_overlay == 0 {
                        s.active_overlay = 1;
                    }
                }
            }
            s.overlay_default_seeded = true;
            if let Err(e) = settings::save(&s) {
                eprintln!("[overlay] could not save seeded settings: {e}");
            }
        }
        Err(e) => eprintln!("[overlay] could not write default logo: {e}"),
    }
}

/// Borderless fullscreen on small screens or with `--kiosk`.
fn setup_kiosk(app: &tauri::App) {
    let forced = std::env::args().any(|a| a == KIOSK_ARG);
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let small = match win.primary_monitor() {
        Ok(Some(m)) => {
            let f = m.scale_factor().max(0.01);
            let (w, h) = (m.size().width as f64 / f, m.size().height as f64 / f);
            w <= 900.0 || h <= 600.0
        }
        _ => false,
    };
    if !(forced || small) {
        return;
    }
    let _ = win.set_decorations(false);
    let _ = win.set_fullscreen(true);
    // On Wayland the surface may not be mapped yet: try once more.
    let again = win.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let _ = again.set_decorations(false);
        let _ = again.set_fullscreen(true);
    });
    let _ = app.handle().emit("kiosk_mode", true);
}

fn main() {
    app_log::init();
    install_panic_hook();
    app_log::install_native_crash_handler();

    // WebKitGTK on the Pi: the DMA-BUF renderer corrupts the surface after a
    // fullscreen switch, and native Wayland drops the compositor link; both
    // are process settings of the web view, not modem switches. A value
    // already set by the environment wins: newer WebKitGTK (the Flatpak
    // runtime) renders in software without the DMA-BUF renderer, so the
    // Flatpak sets WEBKIT_DISABLE_DMABUF_RENDERER=0.
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
        if std::env::var_os("GDK_BACKEND").is_none() {
            std::env::set_var("GDK_BACKEND", "x11");
        }
    }
    // WebKitGTK asks for an OpenGL ES 3.2 context for WebGL; the Pi 5's V3D
    // reports 3.1, the context is refused and every WebGL canvas (the
    // 360-degree viewer) stays blank. WebGL needs only ES 3.0 features.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if std::env::var_os("MESA_GLES_VERSION_OVERRIDE").is_none() {
            std::env::set_var("MESA_GLES_VERSION_OVERRIDE", "3.2");
        }
    }

    let save_dir = default_save_dir();
    let _ = std::fs::create_dir_all(&save_dir);
    app_log::log("start", format!("save dir {}", save_dir.display()));
    app_log::log("start", "seeding the default overlay");
    seed_default_overlay();

    app_log::log("start", "building the Tauri application (WebView)");
    let built = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    journal_exit::on_close_requested(window.app_handle(), api);
                }
            }
        })
        .setup(move |app| {
            app_log::log("setup", "window created, loading settings");
            let ptt: SharedPtt = Arc::new(Mutex::new(None));
            let startup = settings::load();
            apply_saved_xit(&startup);
            app_log::log(
                "setup",
                format!(
                    "settings: family {}, rx_device {:?}, tx_device {:?}, audio backend {:?}, PTT {} on {:?}",
                    startup.channel_family.as_str(),
                    startup.channel.rx_device,
                    startup.channel.tx_device,
                    startup.audio_backend,
                    if startup.channel.ptt_enabled { "on" } else { "off" },
                    startup.channel.ptt_port
                ),
            );
            let status = compute_ptt_status(&ptt, &startup);
            if status.state == "error" {
                eprintln!("[ptt] {}", status.message);
            }
            let _ = app.handle().emit("ptt_status", status);
            app_log::log("setup", "opening the modem journal");
            let journal = modem_journal::open(app.handle(), &startup);
            app.manage(AppState {
                journal,
                exit: journal_exit::ExitControl::new(),
                session: Mutex::new(None),
                save_dir: Arc::new(Mutex::new(save_dir.clone())),
                wav_sink: Arc::new(Mutex::new(None)),
                tx_source: Arc::new(Mutex::new(None)),
                tx_payload_path: Arc::new(Mutex::new(None)),
                tx_archive: Mutex::new(None),
                tx_compressing: Mutex::new(()),
                tx_source_gen: AtomicU64::new(0),
                tx_handle: Mutex::new(None),
                ptt,
                sounder_capture: Mutex::new(None),
                radio: Mutex::new(None),
                tune_stop: Mutex::new(None),
                tune_atten: Mutex::new(None),
                voice: voice_cmd::VoiceState::default(),
            });
            setup_kiosk(app);
            app_log::log("setup", "done, loading the interface");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_audio_devices,
            list_output_audio_devices,
            get_tx_volume,
            set_tx_volume,
            tx_device_has_mixer,
            list_sdr_backends,
            list_sdr_devices,
            pluto_uri,
            discover_plutos,
            get_backend_library_status,
            get_sdr_device_capabilities,
            list_modem_profiles,
            get_app_version,
            list_serial_ports,
            ptt_status,
            get_settings,
            save_settings,
            set_channel_family,
            effective_tx_level,
            start_capture,
            start_capture_from_wav,
            stop_capture,
            get_save_dir,
            set_save_dir,
            open_received_html,
            read_saved_file,
            start_raw_recording,
            stop_raw_recording,
            is_raw_recording,
            submit_capture,
            submit_sounding,
            journal_exit::journal_exit_ack,
            journal_exit::journal_exit_cancel,
            journal_exit::journal_exit_send,
            loss_capture::loss_report,
            journal_exit::journal_exit_quit,
            journal_exit::journal_current,
            journal_exit::journal_previous,
            journal_exit::journal_crashed,
            journal_exit::journal_send,
            journal_exit::journal_decline,
            journal_exit::journal_preview,
            journal_exit::journal_set_prompt,
            sounder_cmd::relay_choices,
            sounder_cmd::sounding_tx_emit,
            sounder_cmd::sounding_rx_start_capture,
            sounder_cmd::sounding_rx_stop_capture,
            sounder_cmd::sounding_analyze,
            sounder_cmd::store_tx_level,
            tx_session::set_tx_source,
            tx_session::set_tx_source_from_path,
            tx_session::clear_tx_source,
            tx_session::compress_image,
            tx_session::compress_file_zstd,
            tx_session::tx_estimate,
            tx_session::tx_start,
            tx_session::tx_set_next_esi,
            tx_session::tx_resume,
            tx_session::tx_stop,
            tx_session::tx_reset,
            tx_session::list_tx_history,
            list_rx_history,
            delete_history_item,
            overlays_import_logo,
            overlays_logos_dir,
            set_radio_freq,
            calibrate_beacon,
            set_pointing,
            set_pointing_tone,
            set_lnb_lo,
            recenter_lo,
            rx_audio_plan,
            set_rit,
            rx_mode_bands,
            set_xit,
            start_tune,
            stop_tune,
            set_tune_power,
            set_tx_power,
            set_rx_gain,
            set_radio_gain,
            set_antenna,
            set_deviation,
            qo100_band_plan,
            qo100_tx_refusals,
            voice_cmd::set_voice_mic,
            voice_cmd::set_voice_processing,
            voice_cmd::set_voice_return,
            voice_cmd::voice_start,
            voice_cmd::voice_stop,
            set_ssb_bandwidth,
            set_squelch,
            set_monitor_output,
            set_monitor_volume,
            set_noise_reduction,
            frontend_log,
            startup_status,
        ])
        .build(tauri::generate_context!());
    let app = match built {
        Ok(app) => app,
        Err(e) => {
            app_log::fatal(
                "Impossible de démarrer l'interface (WebView2 / fenêtre)",
                &e.to_string(),
            );
            std::process::exit(1);
        }
    };
    app_log::log("start", "event loop starting");
    app.run(|app, event| match event {
        tauri::RunEvent::Ready => app_log::log("start", "event loop ready"),
        tauri::RunEvent::Exit => {
            journal_exit::on_exit(app);
            app_log::clean_exit("event loop exit");
        }
        _ => {}
    });
}

/// A line from the frontend into the local log (init steps, JS errors).
#[tauri::command]
fn frontend_log(tag: String, message: String) {
    app_log::log(&format!("ui/{tag}"), message);
}

#[derive(serde::Serialize)]
struct StartupStatus {
    /// The previous launch crashed or was killed: no RX auto-start, the
    /// settings tab opens.
    previous_crashed: bool,
    log_path: String,
}

#[tauri::command]
fn startup_status() -> StartupStatus {
    StartupStatus {
        previous_crashed: app_log::previous_crashed(),
        log_path: app_log::log_path().display().to_string(),
    }
}

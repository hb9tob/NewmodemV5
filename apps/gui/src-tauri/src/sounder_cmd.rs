//! Channel sounder of the GUI, over `v5_worker_base::sounder`.
//!
//! TX station: [`sounding_tx_emit`] plays the standard probe schedule with
//! PTT. RX station: [`sounding_rx_start_capture`] / [`sounding_rx_stop_capture`]
//! record the probe into a WAV, [`sounding_analyze`] writes the signature.
//! Both sides use the standard schedule, so nothing but the signature has
//! to travel. The TX station does not know its receivers: it sends the
//! probe with no link data. The RX station describes the link as far as it
//! knows it (every field optional).
//!
//! TX level calibration: [`sounding_load_signature`] reads a signature and
//! proposes the TX level (sweet spot - 2 dB); [`store_tx_level`] stores it
//! for this station (callsign, TX rig, relay of the settings).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use sdr_core::DeviceDescriptor;
use serde_json::Value;
use tauri::{AppHandle, State};
use v5_worker_base::sounder::{
    analyze_capture, build_probe_schedule, proposed_tx_level_dbfs, standard_request,
    ChannelSignature, SoundingMetadata, TX_LEVEL_MARGIN_DB,
};
use v5_worker_base::{run_playback, EventSink, TxHandle, WavSink};

use crate::rx_session::CaptureKind;
use crate::settings::{self, StationLevel};
use crate::{sdr_registry, AppState, TauriEventSink};

/// Sync-chirp detection threshold (peak over RMS) of the analyser.
const SYNC_THRESHOLD: f32 = 6.0;

/// Raw capture of the RX sounder (independent of the modem RX, which must
/// be stopped to free the device).
pub struct SounderCapture {
    pub capture: CaptureKind,
    /// Drains the samples into the WAV; returns `(path, samples)` once the
    /// capture closes its channel.
    pub writer_thread: Option<JoinHandle<(PathBuf, usize)>>,
}

/// Trim the free-text fields, upper-case the callsigns and stamp the time.
/// Every field may stay empty: the RX operator fills in what they know.
pub fn normalised_metadata(mut m: SoundingMetadata) -> SoundingMetadata {
    m.tx_callsign = m.tx_callsign.trim().to_uppercase();
    m.rx_callsign = m.rx_callsign.trim().to_uppercase();
    m.tx_locator = m.tx_locator.trim().to_string();
    for f in [
        &mut m.relay,
        &mut m.tx_rig,
        &mut m.rx_rig,
        &mut m.mode,
        &mut m.notes,
    ] {
        *f = f.trim().to_string();
    }
    if m.ts_unix == 0 {
        m.ts_unix = now_unix();
    }
    m
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Relays offered by the form: the editable repeater list, then Simplex.
#[tauri::command]
pub fn relay_choices() -> Vec<String> {
    settings::load().relay_choices()
}

/// Forwards events under a prefixed name, so the TX tab does not take the
/// probe playback for a file transmission.
struct PrefixSink {
    prefix: &'static str,
    inner: Arc<dyn EventSink>,
}

impl EventSink for PrefixSink {
    fn emit_json(&self, name: &str, payload: Value) {
        self.inner
            .emit_json(&format!("{}{name}", self.prefix), payload);
    }
}

#[derive(serde::Serialize)]
pub struct SoundingTxResult {
    duration_s: f64,
    /// Directory holding probe.wav and schedule.json.
    dir: String,
}

/// Play the standard probe on `tx_device` with PTT. Events arrive as
/// `sounder_tx_progress` / `sounder_tx_complete` / `sounder_tx_error`;
/// `tx_stop` interrupts it.
#[tauri::command]
pub fn sounding_tx_emit(
    tx_device: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SoundingTxResult, String> {
    if tx_device.trim().is_empty() || sdr_registry::parse_composite_name(&tx_device).is_some() {
        return Err("Choisir une carte son de sortie (Paramètres)".into());
    }
    let mut slot = state.tx_handle.lock().map_err(|e| e.to_string())?;
    state.exit.ensure_running()?;
    if slot.is_some() {
        return Err("TX déjà en cours".into());
    }
    let (audio, schedule) = build_probe_schedule(&standard_request(SoundingMetadata::default()));
    let duration_s = audio.len() as f64 / crate::FS;

    let save_dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    let dir = save_dir.join("sounder").join(format!("tx-{}", now_unix()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{} : {e}", dir.display()))?;
    let mut probe = WavSink::create(&dir.join("probe.wav")).map_err(|e| e.to_string())?;
    probe.write_chunk(&audio);
    probe.finalize().map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&schedule).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("schedule.json"), json).map_err(|e| e.to_string())?;

    let cfg = settings::load();
    let sink = io_audio::make_sink(
        io_audio::AudioBackend::from_setting(&cfg.audio_backend),
        &tx_device,
        cfg.audio_sound_server_fallback,
    );
    let events: Arc<dyn EventSink> = Arc::new(PrefixSink {
        prefix: "sounder_",
        inner: Arc::new(TauriEventSink(app)),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let ptt = state.ptt.clone();
    let thread = std::thread::Builder::new()
        .name("v5-sounder-tx".into())
        .spawn(move || {
            run_playback(
                &tx_device,
                audio,
                0,
                duration_s,
                String::new(),
                false,
                sink,
                flag,
                ptt,
                events,
            )
        })
        .map_err(|e| e.to_string())?;
    *slot = Some(TxHandle {
        stop,
        thread: Some(thread),
    });
    Ok(SoundingTxResult {
        duration_s,
        dir: dir.to_string_lossy().into_owned(),
    })
}

/// Record `device_name` (sound card or SDR) into
/// `<save_dir>/sounder/rx-<ts>/capture.wav`. Returns the WAV path.
#[tauri::command]
pub fn sounding_rx_start_capture(
    device_name: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let mut guard = state.sounder_capture.lock().map_err(|e| e.to_string())?;
    state.exit.ensure_running()?;
    if guard.is_some() {
        return Err("Capture sondeur déjà active".into());
    }
    if state.session.lock().map(|g| g.is_some()).unwrap_or(false) {
        return Err("Arrêter d'abord la réception : le périphérique audio doit être libre".into());
    }
    if device_name.trim().is_empty() {
        return Err("Sélectionner une carte RX dans Paramètres".into());
    }
    let cfg = settings::load();
    let (capture, chunks): (CaptureKind, Receiver<Vec<f32>>) =
        if let Some((backend, device_id)) = sdr_registry::parse_composite_name(&device_name) {
            let sdr_cfg = cfg.sdr_config_for(backend.id(), device_id);
            let descriptor = DeviceDescriptor::new(
                backend.id(),
                device_id,
                format!("{}:{device_id}", backend.id()),
            );
            let mut device = backend
                .open(&descriptor, &sdr_cfg)
                .map_err(|e| format!("{}: {e}", backend.id()))?;
            let (handle, rx) = device
                .start_rx()
                .map_err(|e| format!("{}: {e}", backend.id()))?;
            (CaptureKind::Sdr(device, handle), rx)
        } else {
            let backend = io_audio::AudioBackend::from_setting(&cfg.audio_backend);
            let (h, rx) =
                io_audio::start_capture(backend, &device_name, cfg.audio_sound_server_fallback)?;
            (CaptureKind::Audio(h), rx)
        };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = state
        .save_dir
        .lock()
        .map_err(|e| e.to_string())?
        .join("sounder")
        .join(format!("rx-{ts}"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{} : {e}", dir.display()))?;
    let path = dir.join("capture.wav");
    let mut wav = WavSink::create(&path).map_err(|e| format!("{} : {e}", path.display()))?;
    let path_str = path.to_string_lossy().into_owned();
    let writer_thread = std::thread::Builder::new()
        .name("v5-sounder-rx".into())
        .spawn(move || {
            let mut total = 0usize;
            while let Ok(chunk) = chunks.recv() {
                wav.write_chunk(&chunk);
                total += chunk.len();
            }
            let path = wav.finalize().map(|(p, _)| p).unwrap_or(path);
            (path, total)
        })
        .map_err(|e| e.to_string())?;
    *guard = Some(SounderCapture {
        capture,
        writer_thread: Some(writer_thread),
    });
    Ok(path_str)
}

#[derive(serde::Serialize)]
pub struct RecordingStatus {
    pub path: String,
    pub samples: u64,
    pub duration_sec: f64,
}

/// Stop the sounder capture and return the finished WAV.
#[tauri::command]
pub fn sounding_rx_stop_capture(state: State<'_, AppState>) -> Result<RecordingStatus, String> {
    let cap = state
        .sounder_capture
        .lock()
        .map_err(|e| e.to_string())?
        .take()
        .ok_or_else(|| "Aucune capture sondeur active".to_string())?;
    cap.capture.stop();
    let (path, samples) = cap
        .writer_thread
        .ok_or_else(|| "pas d'enregistreur".to_string())?
        .join()
        .map_err(|_| "l'enregistreur a planté".to_string())?;
    Ok(RecordingStatus {
        path: path.to_string_lossy().into_owned(),
        samples: samples as u64,
        duration_sec: samples as f64 / crate::FS,
    })
}

/// A signature and the TX level it proposes.
#[derive(serde::Serialize)]
pub struct SoundingReport {
    signature: ChannelSignature,
    signature_path: String,
    /// Sweet spot - 2 dB, capped at 0 dBFS (`None`: no level sweep).
    proposed_tx_level_dbfs: Option<f32>,
    margin_db: f32,
}

fn report(signature: ChannelSignature, path: &Path) -> SoundingReport {
    SoundingReport {
        proposed_tx_level_dbfs: proposed_tx_level_dbfs(&signature),
        signature,
        signature_path: path.to_string_lossy().into_owned(),
        margin_db: TX_LEVEL_MARGIN_DB,
    }
}

/// Analyse a capture of the standard probe; writes `signature.json` next
/// to the capture.
#[tauri::command]
pub async fn sounding_analyze(
    capture_wav: String,
    metadata: SoundingMetadata,
) -> Result<SoundingReport, String> {
    let metadata = normalised_metadata(metadata);
    tauri::async_runtime::spawn_blocking(move || analyze_file(Path::new(&capture_wav), metadata))
        .await
        .map_err(|e| e.to_string())?
}

pub fn analyze_file(
    capture_wav: &Path,
    metadata: SoundingMetadata,
) -> Result<SoundingReport, String> {
    let bytes =
        std::fs::read(capture_wav).map_err(|e| format!("{} : {e}", capture_wav.display()))?;
    let capture = crate::rx_session::decode_wav(bytes)?;
    let request = standard_request(SoundingMetadata::default());
    let (_, schedule) = build_probe_schedule(&request);
    let sig = analyze_capture(
        &capture,
        &schedule,
        request.channel_family,
        metadata,
        SYNC_THRESHOLD,
    )
    .map_err(|e| format!("analyse : {e}"))?;
    let path = capture_wav.with_file_name("signature.json");
    let json = serde_json::to_string_pretty(&sig).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("{} : {e}", path.display()))?;
    Ok(report(sig, &path))
}

/// Read a signature (e.g. sent back by the RX station) for calibration.
#[tauri::command]
pub fn sounding_load_signature(path: String) -> Result<SoundingReport, String> {
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path} : {e}"))?;
    let sig = ChannelSignature::from_json(&text).map_err(|e| format!("signature : {e}"))?;
    Ok(report(sig, Path::new(&path)))
}

/// Store `tx_level_dbfs` for this station (callsign, TX rig and relay of
/// the settings). Returns the settings as saved.
#[tauri::command]
pub fn store_tx_level(
    tx_level_dbfs: f32,
    sweet_spot_dbfs: Option<f32>,
) -> Result<settings::Settings, String> {
    if !(-40.0..=0.0).contains(&tx_level_dbfs) {
        return Err("niveau TX hors plage (-40 à 0 dBFS)".into());
    }
    let mut s = settings::load();
    if s.callsign.trim().is_empty() || s.tx_rig.trim().is_empty() {
        return Err("Indicatif et rig TX de la station à renseigner (Paramètres)".into());
    }
    s.store_station_level(StationLevel {
        callsign: s.callsign.trim().to_uppercase(),
        tx_rig: s.tx_rig.trim().to_string(),
        relay: s.relay.trim().to_string(),
        tx_level_dbfs,
        sweet_spot_dbfs,
        ts_unix: now_unix(),
    });
    settings::save(&s)?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> SoundingMetadata {
        SoundingMetadata {
            tx_callsign: " hb9tob ".into(),
            rx_callsign: "hb9xyz".into(),
            relay: "hb9mm".into(),
            tx_rig: " FT-991 ".into(),
            rx_rig: "IC-705".into(),
            ..Default::default()
        }
    }

    #[test]
    fn metadata_is_normalised() {
        let m = normalised_metadata(meta());
        assert_eq!(m.tx_callsign, "HB9TOB");
        assert_eq!(m.relay, "hb9mm");
        assert_eq!(m.tx_rig, "FT-991");
        assert!(m.ts_unix > 0);
    }

    #[test]
    fn an_empty_link_is_accepted() {
        let m = normalised_metadata(SoundingMetadata::default());
        assert!(m.relay.is_empty() && m.tx_rig.is_empty() && m.rx_rig.is_empty());
    }

    /// The probe, recorded unchanged, gives a signature and a proposal.
    #[test]
    fn analyse_a_clean_probe() {
        let dir = tempfile::tempdir().unwrap();
        let (audio, _) = build_probe_schedule(&standard_request(SoundingMetadata::default()));
        let path = dir.path().join("capture.wav");
        let mut w = WavSink::create(&path).unwrap();
        w.write_chunk(&vec![0.0; 4800]);
        w.write_chunk(&audio);
        w.finalize().unwrap();
        let r = analyze_file(&path, normalised_metadata(meta())).unwrap();
        assert!(dir.path().join("signature.json").exists());
        assert_eq!(r.signature.metadata.relay, "hb9mm");
        let loaded = sounding_load_signature(r.signature_path.clone()).unwrap();
        assert_eq!(loaded.proposed_tx_level_dbfs, r.proposed_tx_level_dbfs);
    }
}

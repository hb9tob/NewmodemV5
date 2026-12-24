//! SSB phone commands of the Radio tab: microphone, processing, PTT.
//!
//! Errors are i18n keys of the frontend, with a detail for its `{detail}`.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use io_audio::AudioBackend;
use sdr_pluto::tx::TX_SSB_BANDWIDTH_MAX_HZ;
use tauri::{AppHandle, State};
use v5_worker_base::radio::RadioUiCommand;
use v5_worker_base::voice::{SharedProcessing, VoiceMic, VoiceProcessing, VoiceTx, VOICE_TX_MAX};

use crate::qo100_band::TxUse;
use crate::{app_log, sdr_registry, settings, AppState, TauriEventSink};

#[derive(Debug, serde::Serialize)]
pub struct VoiceError {
    key: &'static str,
    detail: String,
}

fn err(key: &'static str, detail: impl ToString) -> VoiceError {
    VoiceError {
        key,
        detail: detail.to_string(),
    }
}

fn poisoned<T>(e: std::sync::PoisonError<T>) -> VoiceError {
    err("voice.err_tx", e)
}

struct OpenMic {
    device: String,
    capture: io_audio::cpal_capture::CaptureHandle,
    mic: VoiceMic,
}

impl OpenMic {
    fn close(self) {
        self.capture.stop();
        self.mic.join();
    }
}

#[derive(Default)]
pub struct VoiceState {
    mic: Mutex<Option<OpenMic>>,
    processing: SharedProcessing,
}

impl VoiceState {
    /// Close the microphone; a voice transmission going on ends.
    pub fn close_mic(&self) {
        let open = self.mic.lock().ok().and_then(|mut m| m.take());
        if let Some(m) = open {
            m.close();
        }
    }
}

/// Open the microphone `device` (`None` closes it). It is open only while a
/// radio session runs, and ends with it.
#[tauri::command(async)]
pub fn set_voice_mic(
    device: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), VoiceError> {
    let radio = state.radio.lock().map_err(poisoned)?.is_some();
    let wanted = device.filter(|d| radio && !d.is_empty());
    let mut slot = state.voice.mic.lock().map_err(poisoned)?;
    if let (Some(open), Some(wanted)) = (slot.as_ref(), wanted.as_ref()) {
        if open.device == *wanted && !open.mic.is_finished() {
            return Ok(());
        }
    }
    if let Some(open) = slot.take() {
        open.close();
    }
    let Some(device) = wanted else { return Ok(()) };
    let cfg = settings::load();
    let (capture, chunks) =
        app_log::step("voice", &format!("opening microphone {device:?}"), || {
            io_audio::start_capture(
                AudioBackend::from_setting(&cfg.audio_backend),
                &device,
                cfg.audio_sound_server_fallback,
            )
        })
        .map_err(|e| err("voice.err_mic", e))?;
    let mic = VoiceMic::new(
        chunks,
        Arc::clone(&state.voice.processing),
        Arc::new(TauriEventSink(app)),
    );
    *slot = Some(OpenMic {
        device,
        capture,
        mic,
    });
    Ok(())
}

/// Microphone gain and compression (dB, `None` = off), live.
#[tauri::command]
pub fn set_voice_processing(
    mic_gain_db: f32,
    compression_db: Option<f32>,
    state: State<'_, AppState>,
) -> Result<(), VoiceError> {
    *state.voice.processing.lock().map_err(poisoned)? = VoiceProcessing {
        mic_gain_db,
        compression_db,
    };
    Ok(())
}

/// Go on the air with the microphone, on the TX device of the settings.
/// `listen`: keep hearing the downlink meanwhile. The end comes as
/// `voice_ended`.
#[tauri::command(async)]
pub fn voice_start(
    listen: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), VoiceError> {
    let mic = state.voice.mic.lock().map_err(poisoned)?;
    let mic = mic
        .as_ref()
        .filter(|m| !m.mic.is_finished())
        .ok_or_else(|| err("voice.err_no_mic", ""))?;
    let mut slot = state.tx_handle.lock().map_err(poisoned)?;
    state
        .exit
        .ensure_running()
        .map_err(|e| err("voice.err_tx", e))?;
    // A voice just released still holds the transmitter for a moment: the
    // new one follows it.
    let releasing = slot
        .as_ref()
        .is_some_and(|tx| tx.stop.load(Ordering::Relaxed));
    if !releasing && !v5_worker_base::tx_slot_free(&mut slot) || state.tuning() {
        return Err(err("voice.err_busy", ""));
    }
    let cfg = settings::load();
    let device = cfg.channel.tx_device.as_str();
    crate::qo100_band::check_station_tx(&cfg, device, TxUse::Voice)
        .map_err(|e| err("voice.err_refused", e))?;
    let (sdr, sdr_cfg) = sdr_registry::open_tx_device(device, &cfg)
        .ok_or_else(|| err("voice.err_no_tx", ""))?
        .map_err(|e| err("voice.err_tx", e))?;
    let sink = sdr.voice_sink().ok_or_else(|| err("voice.err_no_tx", ""))?;
    let mute = if listen {
        None
    } else {
        let radio = state.radio.lock().map_err(poisoned)?;
        radio.as_ref().map(|r| r.ui_tx.clone())
    };
    let tx = VoiceTx {
        sink,
        bandwidth_hz: sdr_cfg.ssb_bandwidth_hz.min(TX_SSB_BANDWIDTH_MAX_HZ),
        ptt: state.ptt.clone(),
        previous: slot.take(),
        mute,
        events: Arc::new(TauriEventSink(app)),
    };
    *slot = Some(tx.spawn(&mic.mic, VOICE_TX_MAX));
    Ok(())
}

/// Release the PTT: what was said still goes out, then `voice_ended` comes.
#[tauri::command(async)]
pub fn voice_stop(state: State<'_, AppState>) -> Result<(), VoiceError> {
    if let Some(tx) = state.tx_handle.lock().map_err(poisoned)?.as_ref() {
        tx.stop.store(true, Ordering::Relaxed);
    }
    Ok(())
}

/// Hear the downlink or not during the voice transmission going on.
#[tauri::command]
pub fn set_voice_return(listen: bool, state: State<'_, AppState>) -> Result<(), VoiceError> {
    if let Some(radio) = state.radio.lock().map_err(poisoned)?.as_ref() {
        let _ = radio.ui_tx.send(RadioUiCommand::SetMuted(!listen));
    }
    Ok(())
}

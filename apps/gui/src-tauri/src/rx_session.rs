//! RX side of the GUI: one capture (sound card, SDR or WAV replay) drained
//! into the `v5-worker` ring by the capture pump, decoded by the streaming
//! RX worker. SDR sources get the Radio-tab session between the capture
//! and the pump.
//!
//! Every decoded file is also appended to `<save_dir>/rx_history.jsonl`
//! (the History tab reads it): the V5 session store keeps no state on disk.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use io_audio::cpal_capture::CaptureHandle;
use sdr_core::{DeviceDescriptor, SdrCaptureHandle, SdrDevice};
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};
use v5_dsp::profile_types::LdpcRate;
use v5_phy::{ChannelFamily, Profile};
use v5_worker::journal::{Journal, JournalSink, RingQueue};
use v5_worker::{spawn_capture_pump, spawn_rx_worker, AudioRing, RxConfig};
use v5_worker_base::radio::{self, RadioSessionHandle, RadioTuner, RadioUiCommand};
use v5_worker_base::{EventSink, SharedWavSink, WorkerHandle};

use crate::{
    loss_capture, modem_journal, sdr_registry, settings, AppState, RadioControl, TauriEventSink,
};

/// Ring poll period of the RX worker when no window is ready.
const RX_POLL: Duration = Duration::from_millis(50);
/// WAV replay: chunk length and pace (real time).
const REPLAY_CHUNK_MS: u64 = 100;
/// Name of the RX history file under the save directory.
pub const RX_HISTORY_FILE: &str = "rx_history.jsonl";
/// `backend_extras` key of the hardware LO (Hz) the Radio tab last reported;
/// `rx_freq_hz` stays the channel the operator listens to.
const RX_LO_KEY: &str = "rx_lo_hz";

/// Active RX source. Dropping or stopping it releases the hardware.
pub enum CaptureKind {
    /// Sound card (cpal or direct ALSA).
    Audio(CaptureHandle),
    /// Any registered SDR backend; the device handle lives as long as the
    /// capture stream.
    Sdr(Box<dyn SdrDevice>, SdrCaptureHandle),
    /// WAV file replayed in real time.
    WavFile {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    },
}

impl CaptureKind {
    pub fn stop(self) {
        match self {
            CaptureKind::Audio(h) => h.stop(),
            CaptureKind::Sdr(dev, cap) => {
                // Stream first, then the device.
                drop(cap);
                drop(dev);
            }
            CaptureKind::WavFile { stop, thread } => {
                stop.store(true, Ordering::Relaxed);
                if let Some(t) = thread {
                    let _ = t.join();
                }
            }
        }
    }
}

/// Who stopped the RX, recorded with `run_stop` in the journal.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The RX tab's stop button (confirmed by the operator).
    Button,
    /// The settings tab, to change a parameter of the running RX.
    Settings,
    /// Half-duplex modem TX; restarted after it.
    Tx,
    /// Sounder probe TX or sound-card capture; restarted after it.
    Sounder,
    /// Radio tab: restart of the SDR receiver.
    Radio,
    /// Application exit.
    Exit,
}

impl StopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::Button => "button",
            StopReason::Settings => "settings",
            StopReason::Tx => "tx",
            StopReason::Sounder => "sounder",
            StopReason::Radio => "radio",
            StopReason::Exit => "exit",
        }
    }
}

/// A running RX: capture, pump into the ring, RX worker.
pub struct CaptureSession {
    capture: CaptureKind,
    pump: WorkerHandle,
    worker: WorkerHandle,
    /// Level meter between the capture and the pump; ends when the
    /// capture closes its channel.
    meter: JoinHandle<()>,
    /// Loss-of-signal recorder after the meter, when the station records.
    recorder: Option<JoinHandle<()>>,
    journal: Journal,
    run: u32,
    /// Radio-tab session of an SDR source; dropping it stops the session
    /// thread and the monitor.
    _radio_session: Option<RadioSessionHandle>,
}

impl CaptureSession {
    /// Stop the capture first (closes the chunk channel), then the pump and
    /// the worker (which flushes its sessions).
    pub fn stop(self, reason: StopReason) {
        self.capture.stop();
        let _ = self.meter.join();
        if let Some(recorder) = self.recorder {
            let _ = recorder.join();
        }
        self.pump.stop();
        self.worker.stop();
        self.journal.worker_stopped(self.run, reason.as_str());
    }
}

/// Searched by default (empty list in the settings): every profile but the
/// LDPC 5/6 ones, which the operator may still check by hand.
pub fn default_rx(p: &Profile) -> bool {
    p.ldpc_rate != LdpcRate::R5_6
}

/// Profiles searched by the RX worker: the names in the settings, the
/// [`default_rx`] profiles of `family` when the list is empty. Unknown
/// names are an error, not ignored.
pub fn rx_profiles(
    family: &'static ChannelFamily,
    names: &[String],
) -> Result<Vec<&'static Profile>, String> {
    if names.is_empty() {
        return Ok(family.profiles.iter().filter(|p| default_rx(p)).collect());
    }
    names
        .iter()
        .map(|n| {
            family
                .profile_by_name(n)
                .ok_or_else(|| format!("profil inconnu : {n}"))
        })
        .collect()
}

/// Read a 48 kHz WAV (any channel count, first channel kept) from memory.
pub fn decode_wav(bytes: Vec<u8>) -> Result<Vec<f32>, String> {
    let mut reader =
        hound::WavReader::new(std::io::Cursor::new(bytes)).map_err(|e| format!("WAV : {e}"))?;
    let spec = reader.spec();
    if spec.sample_rate != v5_dsp::types::AUDIO_RATE {
        return Err(format!(
            "le WAV doit être à 48 kHz (lu : {} Hz)",
            spec.sample_rate
        ));
    }
    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let full = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.unwrap_or(0) as f32 / full)
                .collect()
        }
        hound::SampleFormat::Float => reader.samples::<f32>().map(|s| s.unwrap_or(0.0)).collect(),
    };
    let ch = spec.channels.max(1) as usize;
    let mono: Vec<f32> = interleaved.chunks(ch).map(|c| c[0]).collect();
    if mono.is_empty() {
        return Err("WAV vide".into());
    }
    Ok(mono)
}

/// Where an RX source comes from.
pub enum Source<'a> {
    Device(&'a str),
    Wav(Vec<f32>),
}

/// Seeded tuner and channels of an SDR source with Radio support.
struct RadioSetup {
    telemetry: Receiver<sdr_core::RadioTelemetry>,
    control: Sender<sdr_core::RadioCommand>,
    tuner: RadioTuner,
}

/// Open `source`, start the pump and the RX worker.
pub fn start(
    source: Source<'_>,
    app: &AppHandle,
    state: &State<'_, AppState>,
) -> Result<CaptureSession, String> {
    let cfg = settings::load();
    // The family fixes the profile table: a new family means a new
    // decoder (templates, acquirer), built here at every RX start.
    let family = cfg.channel_family.family();
    let profiles = rx_profiles(family, &cfg.rx_profiles)?;
    let save_dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    std::fs::create_dir_all(&save_dir).map_err(|e| format!("{}: {e}", save_dir.display()))?;
    // RX audio shift (spec section 1): an SDR receiver in SSB may be tuned
    // lower on purpose; a sound card (transceiver audio) never is.
    let ssb_plan = match &source {
        Source::Device(name) => sdr_registry::parse_composite_name(name)
            .map(|(backend, id)| cfg.sdr_config_for(backend.id(), id))
            .filter(|c| c.rx_demod_mode == sdr_core::DemodMode::SsbUsb)
            .map(|c| {
                (
                    f64::from(c.rx_audio_shift_hz),
                    f64::from(c.ssb_bandwidth_hz),
                )
            }),
        Source::Wav(_) => None,
    };
    let rx_cfg = RxConfig {
        audio_shift_hz: ssb_plan.map_or(0.0, |(shift, _)| shift),
        profiles,
        out_dir: Some(save_dir.clone()),
    };

    let mut radio_setup = None;
    let (capture, chunks, source_kind, audio_backend) = match source {
        Source::Device(name) => {
            if name.trim().is_empty() {
                return Err("périphérique RX non sélectionné (Paramètres)".into());
            }
            if let Some((backend, device_id)) = sdr_registry::parse_composite_name(name) {
                let mut sdr_cfg = cfg.sdr_config_for(backend.id(), device_id);
                let descriptor = DeviceDescriptor::new(
                    backend.id(),
                    device_id,
                    format!("{}:{device_id}", backend.id()),
                );
                // Reopen on the hardware LO the operator left (QO-100: the
                // beacon at the spectrum centre), then tune the channel
                // they left digitally from there.
                let channel_hz = sdr_cfg.rx_freq_hz;
                let saved_lo = sdr_cfg
                    .backend_extras
                    .get(RX_LO_KEY)
                    .and_then(Value::as_u64)
                    .filter(|&lo| lo > 0);
                if let Some(lo) = saved_lo {
                    let tuning = &backend.capabilities_for(&descriptor).radio_tuning;
                    sdr_cfg.rx_freq_hz = RadioTuner::open_rf_for_lo(tuning, lo);
                }
                let mut device =
                    crate::app_log::step("rx", &format!("opening SDR {name}"), || {
                        backend
                            .open(&descriptor, &sdr_cfg)
                            .map_err(|e| format!("{}: {e}", backend.id()))
                    })?;
                let (mut handle, rx) =
                    crate::app_log::step("rx", &format!("starting the SDR stream {name}"), || {
                        device
                            .start_rx()
                            .map_err(|e| format!("{}: {e}", backend.id()))
                    })?;
                if let (Some(telemetry), Some(control)) =
                    (handle.take_telemetry(), handle.control().cloned())
                {
                    let caps = device.capabilities();
                    let input_rate = caps.sample_rate_strategy.host_iq_rate_hz as u32;
                    let mut tuner =
                        RadioTuner::new(&caps.radio_tuning, sdr_cfg.rx_freq_hz, input_rate);
                    // Wideband captures (QO-100) keep the LO fixed across the
                    // transponder: widen the digital window toward Nyquist.
                    if sdr_cfg.rf_bandwidth_hz.is_some_and(|bw| bw >= 450_000) {
                        tuner.set_digital_window_hz(280_000.0);
                    }
                    if channel_hz != sdr_cfg.rx_freq_hz {
                        let _ = control.send(tuner.tune_to(channel_hz));
                    }
                    radio_setup = Some(RadioSetup {
                        telemetry,
                        control,
                        tuner,
                    });
                }
                (
                    CaptureKind::Sdr(device, handle),
                    rx,
                    modem_journal::device_kind(name),
                    None,
                )
            } else {
                let backend = io_audio::AudioBackend::from_setting(&cfg.audio_backend);
                let (h, rx) = crate::app_log::step(
                    "rx",
                    &format!("opening sound card {name:?} ({})", cfg.audio_backend),
                    || io_audio::start_capture(backend, name, cfg.audio_sound_server_fallback),
                )?;
                (
                    CaptureKind::Audio(h),
                    rx,
                    "soundcard".to_string(),
                    Some(cfg.audio_backend.clone()),
                )
            }
        }
        Source::Wav(samples) => {
            let (tx, rx) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let thread = spawn_replay(samples, tx, Arc::clone(&stop), app.clone());
            (
                CaptureKind::WavFile {
                    stop,
                    thread: Some(thread),
                },
                rx,
                "wav".to_string(),
                None,
            )
        }
    };

    let ui: Arc<dyn EventSink> = Arc::new(TauriEventSink(app.clone()));
    let chunks = match radio_setup {
        Some(setup) => {
            let (ui_tx, ui_rx) = mpsc::channel::<RadioUiCommand>();
            let (handle, audio) = radio::spawn_session(
                chunks,
                setup.telemetry,
                setup.control,
                ui_rx,
                Arc::clone(&ui),
                setup.tuner,
            );
            *state.radio.lock().map_err(|e| e.to_string())? = Some(RadioControl { ui_tx });
            (audio, Some(handle))
        }
        None => {
            *state.radio.lock().map_err(|e| e.to_string())? = None;
            (chunks, None)
        }
    };
    let (chunks, radio_session) = chunks;

    modem_journal::record_rx_source(
        &state.journal,
        &source_kind,
        audio_backend.as_deref(),
        ssb_plan,
    );
    let ring = Arc::new(AudioRing::new(rx_cfg.ring_capacity()));
    let queue = RingQueue::new(Arc::clone(&ring));
    let mut about = serde_json::Map::new();
    about.insert(
        "profiles".into(),
        rx_cfg
            .profiles
            .iter()
            .map(|p| p.name)
            .collect::<Vec<_>>()
            .into(),
    );
    let run = state.journal.worker_started(queue.clone(), about);
    let history: Arc<dyn EventSink> = Arc::new(RxHistorySink::new(
        Arc::clone(&ui),
        family,
        history_path(&save_dir),
    ));
    let sink: Arc<dyn EventSink> =
        Arc::new(JournalSink::new(history, state.journal.clone(), Some(run)).with_queue(queue));

    let (chunks, meter) = spawn_level_meter(chunks, Arc::clone(&ui));
    let (chunks, sink, recorder) = if loss_capture::records(&cfg.callsign) {
        let outlet = loss_capture::Outlet {
            ui: Arc::clone(&ui),
            journal: state.journal.clone(),
            run,
            fallback_dir: save_dir.clone(),
        };
        let (chunks, sink, thread) = loss_capture::spawn(chunks, sink, outlet);
        (chunks, sink, Some(thread))
    } else {
        (chunks, sink, None)
    };
    let pump = spawn_capture_pump(
        chunks,
        Arc::clone(&ring),
        SharedWavSink::clone(&state.wav_sink),
    );
    let worker = spawn_rx_worker(rx_cfg, ring, sink, RX_POLL);
    Ok(CaptureSession {
        capture,
        pump,
        worker,
        meter,
        recorder,
        journal: state.journal.clone(),
        run,
        _radio_session: radio_session,
    })
}

/// Audio level of the capture: RMS and peak over a period.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct AudioLevel {
    pub rms: f32,
    pub peak: f32,
}

/// Accumulates samples and yields one [`AudioLevel`] per `period` samples.
pub struct LevelMeter {
    period: usize,
    n: usize,
    sum_sq: f64,
    peak: f32,
}

impl LevelMeter {
    pub fn new(period: usize) -> Self {
        Self {
            period: period.max(1),
            n: 0,
            sum_sq: 0.0,
            peak: 0.0,
        }
    }

    /// Feed a chunk; returns the level of the last completed period, if any.
    pub fn push(&mut self, chunk: &[f32]) -> Option<AudioLevel> {
        let mut out = None;
        for &x in chunk {
            self.sum_sq += f64::from(x) * f64::from(x);
            self.peak = self.peak.max(x.abs());
            self.n += 1;
            if self.n == self.period {
                out = Some(AudioLevel {
                    rms: (self.sum_sq / self.n as f64).sqrt() as f32,
                    peak: self.peak,
                });
                self.n = 0;
                self.sum_sq = 0.0;
                self.peak = 0.0;
            }
        }
        out
    }
}

/// Level-meter period (s): the `audio_level` event rate.
const LEVEL_PERIOD_S: f64 = 0.1;

/// Forward every chunk unchanged and emit `audio_level` events.
fn spawn_level_meter(
    chunks: Receiver<Vec<f32>>,
    ui: Arc<dyn EventSink>,
) -> (Receiver<Vec<f32>>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("v5-level".into())
        .spawn(move || {
            let mut meter = LevelMeter::new((crate::FS * LEVEL_PERIOD_S) as usize);
            while let Ok(chunk) = chunks.recv() {
                if let Some(level) = meter.push(&chunk) {
                    if let Ok(v) = serde_json::to_value(level) {
                        ui.emit_json("audio_level", v);
                    }
                }
                if tx.send(chunk).is_err() {
                    return;
                }
            }
        })
        .expect("spawn level meter");
    (rx, thread)
}

/// Feed `samples` in real time, then tell the frontend the file is done.
fn spawn_replay(
    samples: Vec<f32>,
    tx: Sender<Vec<f32>>,
    stop: Arc<AtomicBool>,
    app: AppHandle,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("v5-wav-replay".into())
        .spawn(move || {
            let chunk = (crate::FS as u64 * REPLAY_CHUNK_MS / 1000) as usize;
            let t0 = Instant::now();
            for (k, c) in samples.chunks(chunk).enumerate() {
                if stop.load(Ordering::Relaxed) || tx.send(c.to_vec()).is_err() {
                    return;
                }
                let due = Duration::from_millis((k as u64 + 1) * REPLAY_CHUNK_MS);
                if let Some(wait) = due.checked_sub(t0.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
            let _ = app.emit("wav_playback_done", ());
        })
        .expect("spawn WAV replay")
}

pub fn history_path(save_dir: &Path) -> PathBuf {
    save_dir.join(RX_HISTORY_FILE)
}

/// One decoded file of the RX history.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct RxHistoryRecord {
    pub timestamp: i64,
    pub session_id: u32,
    pub path: String,
    pub filename: String,
    pub callsign: String,
    pub bytes: usize,
    /// Profile name, when the META that announced the session was seen.
    pub profile: Option<String>,
}

/// Appends every `FileComplete` to the RX history, then forwards all
/// events unchanged.
pub struct RxHistorySink {
    inner: Arc<dyn EventSink>,
    /// Family that resolves the profile_index of the events.
    family: &'static ChannelFamily,
    path: PathBuf,
    /// session_id -> profile index, from `MetaRecovered`.
    profiles: Mutex<HashMap<u32, u8>>,
}

impl RxHistorySink {
    pub fn new(inner: Arc<dyn EventSink>, family: &'static ChannelFamily, path: PathBuf) -> Self {
        Self {
            inner,
            family,
            path,
            profiles: Mutex::new(HashMap::new()),
        }
    }

    fn record(&self, payload: &Value) {
        let Some(session_id) = payload["session_id"].as_u64().map(|v| v as u32) else {
            return;
        };
        let profile = self
            .profiles
            .lock()
            .ok()
            .and_then(|m| m.get(&session_id).copied())
            .and_then(|i| self.family.profile(i))
            .map(|p| p.name.to_string());
        let rec = RxHistoryRecord {
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            session_id,
            path: payload["path"].as_str().unwrap_or_default().to_string(),
            filename: payload["filename"].as_str().unwrap_or_default().to_string(),
            callsign: payload["callsign"].as_str().unwrap_or_default().to_string(),
            bytes: payload["bytes"].as_u64().unwrap_or(0) as usize,
            profile,
        };
        let line = match serde_json::to_string(&rec) {
            Ok(l) => l,
            Err(_) => return,
        };
        let res = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| writeln!(f, "{line}"));
        if let Err(e) = res {
            eprintln!("[rx_history] {}: {e}", self.path.display());
        }
    }
}

impl EventSink for RxHistorySink {
    fn emit_json(&self, name: &str, payload: Value) {
        match name {
            "MetaRecovered" => {
                if let (Some(id), Some(idx)) = (
                    payload["session_id"].as_u64(),
                    payload["profile_index"].as_u64(),
                ) {
                    if let Ok(mut m) = self.profiles.lock() {
                        m.insert(id as u32, idx as u8);
                    }
                }
            }
            "FileComplete" => self.record(&payload),
            _ => {}
        }
        self.inner.emit_json(name, payload);
    }
}

/// Every record of the RX history, newest first. A missing file is an
/// empty history; unreadable lines are skipped.
pub fn read_history(save_dir: &Path) -> Vec<RxHistoryRecord> {
    let Ok(text) = std::fs::read_to_string(history_path(save_dir)) else {
        return Vec::new();
    };
    let mut out: Vec<RxHistoryRecord> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    out.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    out
}

/// Drop the records whose file is `path` from the RX history.
pub fn forget(save_dir: &Path, path: &str) -> Result<(), String> {
    let file = history_path(save_dir);
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Ok(());
    };
    let kept: String = text
        .lines()
        .filter(|l| {
            serde_json::from_str::<RxHistoryRecord>(l)
                .map(|r| r.path != path)
                .unwrap_or(true)
        })
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(&file, kept).map_err(|e| format!("{}: {e}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use v5_phy::{FM_FAMILY, QO100_FAMILY};
    use v5_worker_base::RecordingSink;

    #[test]
    fn empty_profile_list_means_all_but_5_6() {
        let fm: Vec<&str> = rx_profiles(&FM_FAMILY, &[])
            .unwrap()
            .iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(fm.len(), FM_FAMILY.profiles.len() - 2);
        assert!(!fm.contains(&"HIGH56") && !fm.contains(&"HIGH+56"));
        let by_hand = rx_profiles(&FM_FAMILY, &["HIGH56".into()]).unwrap();
        assert_eq!(by_hand[0].name, "HIGH56");
        assert_eq!(
            rx_profiles(&QO100_FAMILY, &[]).unwrap().len(),
            QO100_FAMILY.profiles.len()
        );
        let two = rx_profiles(&FM_FAMILY, &["insane++".into(), "ROBUST".into()]).unwrap();
        assert_eq!(
            two.iter().map(|p| p.name).collect::<Vec<_>>(),
            ["INSANE++", "ROBUST"]
        );
        assert!(rx_profiles(&FM_FAMILY, &["TURBO".into()]).is_err());
        // Names resolve in the station's family only.
        assert!(rx_profiles(&QO100_FAMILY, &["INSANE++".into()]).is_err());
    }

    #[test]
    fn decoded_files_go_to_the_history() {
        let dir = tempfile::tempdir().unwrap();
        let inner = Arc::new(RecordingSink::default());
        let sink = RxHistorySink::new(inner.clone(), &FM_FAMILY, history_path(dir.path()));
        sink.emit_json(
            "MetaRecovered",
            json!({"event":"MetaRecovered","session_id":7,"file_size":10,"k":1,"profile_index":3,"at_s":1.0}),
        );
        sink.emit_json(
            "FileComplete",
            json!({"event":"FileComplete","session_id":7,"path":"/x/a.avif","filename":"a.avif",
                   "callsign":"HB9TOB","bytes":10,"at_s":2.0}),
        );
        sink.emit_json(
            "FileComplete",
            json!({"event":"FileComplete","session_id":8,"path":"/x/b.bin","filename":"b.bin",
                   "callsign":"HB9MM","bytes":5,"at_s":3.0}),
        );
        let h = read_history(dir.path());
        assert_eq!(h.len(), 2);
        let a = h.iter().find(|r| r.session_id == 7).unwrap();
        assert_eq!(a.profile.as_deref(), Some("HIGH"));
        assert_eq!(a.callsign, "HB9TOB");
        assert_eq!(h.iter().find(|r| r.session_id == 8).unwrap().profile, None);
        assert_eq!(inner.events().len(), 3, "events are forwarded");

        forget(dir.path(), "/x/a.avif").unwrap();
        let h = read_history(dir.path());
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].session_id, 8);
    }

    #[test]
    fn level_meter_measures_a_sine() {
        let mut m = LevelMeter::new(480);
        let x: Vec<f32> = (0..1000).map(|i| 0.5 * (i as f32 * 0.1).sin()).collect();
        let l = m.push(&x).unwrap();
        assert!((l.rms - 0.5 / 2f32.sqrt()).abs() < 0.01, "{l:?}");
        assert!(l.peak <= 0.5 && l.peak > 0.49);
        assert_eq!(m.push(&[0.0; 10]), None);
    }

    #[test]
    fn wav_must_be_48k() {
        let mut buf = std::io::Cursor::new(Vec::new());
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        {
            let mut w = hound::WavWriter::new(&mut buf, spec).unwrap();
            for i in 0..100 {
                w.write_sample(if i % 2 == 0 { 16384i16 } else { 0 })
                    .unwrap();
            }
            w.finalize().unwrap();
        }
        let x = decode_wav(buf.into_inner()).unwrap();
        assert_eq!(x.len(), 50);
        assert!((x[0] - 0.5).abs() < 1e-6);
    }
}

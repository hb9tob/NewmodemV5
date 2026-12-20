//! TX runtime: playback orchestration, PTT coordination, on-disk WAV
//! archiving, and the event payloads the GUI listens to.
//!
//! - The four TX event payloads (`TxPlanEvent`, `TxProgressEvent`,
//!   `TxCompleteEvent`, `TxErrorEvent`) and the arithmetic [`TxPlan`].
//! - `TxHandle`: stop flag + join handle of a TX thread.
//! - [`run_playback`]: PTT engage -> `SampleSink` -> progress polling ->
//!   PTT release, on a pre-rendered `Vec<f32>`.
//! - [`archive_payload`], [`build_tx_wav_path`], [`write_tx_wav`],
//!   [`sanitize_filename`]: file-system glue around the TX history.
//!
//! Modulation and the plan arithmetic live in `v5-worker::tx_worker`; this
//! module has no frame knowledge. The TX level is set by the modulator
//! (`TxOptions::level_dbfs`), not here.

use hound::{SampleFormat, WavSpec, WavWriter};
use io_audio::SampleSink;
use sdr_dsp::audio_filters::PreemphasisHpf;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use v5_dsp::types::AUDIO_RATE;

use crate::event_sink::{EventSink, EventSinkExt};
use crate::ptt::{SharedPtt, PTT_GUARD_MS};

#[derive(Serialize, Clone)]
pub struct TxPlanEvent {
    pub duration_s: f64,
    pub total_blocks: u32,
    pub wire_bytes: u32,
    pub wav_path: String,
    pub mode: String,
    pub callsign: String,
    pub filename: String,
}

#[derive(Serialize, Clone)]
pub struct TxProgressEvent {
    pub pos_samples: u64,
    pub total_samples: u64,
    pub elapsed_s: f64,
    pub duration_s: f64,
    pub blocks_sent: u32,
    pub total_blocks: u32,
}

#[derive(Serialize, Clone)]
pub struct TxCompleteEvent {
    pub duration_s: f64,
    pub wav_path: String,
    pub stopped_early: bool,
}

/// Where the time went between the order to play a burst and its first
/// sample, from a sink that can tell.
#[derive(Serialize, Clone)]
pub struct TxStagesEvent {
    /// Order to play -> first sample of the burst out of the device, ms.
    pub signal_ms: f64,
    /// Names of the steps of the sink before that, in order.
    pub stages: String,
    /// Their durations, ms.
    pub stages_ms: Vec<f64>,
}

#[derive(Serialize, Clone)]
pub struct TxErrorEvent {
    pub message: String,
}

/// Transmission plan, by arithmetic only (no symbol synthesis): lets the
/// GUI show durations and the RaptorQ counts before sending. Computed by
/// `v5-worker::tx_worker::tx_plan`.
pub struct TxPlan {
    /// Number of LDPC codewords required at RX to reconstruct the payload
    /// (the RaptorQ "K" source-symbol count). The RX must accumulate at
    /// least this many unique ESIs before `try_decode` succeeds.
    pub k_source: u32,
    /// Codewords the burst emits (K + repair, or the count of a "more"
    /// burst, padded to whole superframes). The progress bar counts up to
    /// here.
    pub n_initial: u32,
    /// Seconds of audio needed to transmit `n_initial` codewords at this
    /// profile's net bitrate. Includes pilot + LDPC overhead.
    pub duration_s_initial: f64,
    /// Seconds of audio needed just for `k_source` codewords — the minimum
    /// theoretical time before RX could decode if no packet was ever lost.
    pub duration_s_k: f64,
    /// Seconds per one additional codeword at this profile — used by the UI
    /// to convert "+N% More" to a duration estimate.
    pub seconds_per_cw: f64,
}

/// Per-TX cancellation token + join handle. Same shape as
/// [`WorkerHandle`](crate::worker_handle::WorkerHandle), distinct type so an
/// RX worker and a TX worker are never confused.
pub struct TxHandle {
    pub stop: Arc<AtomicBool>,
    pub thread: Option<JoinHandle<()>>,
}

impl TxHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }

    /// The playback thread has ended (complete, error or stopped).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

/// Whether a new transmission may start in `slot`. A transmission whose
/// thread has ended is cleared here, whoever started it (file TX or
/// sounder probe), so the slot never stays busy after the end of a TX.
pub fn tx_slot_free(slot: &mut Option<TxHandle>) -> bool {
    if slot.as_ref().is_some_and(TxHandle::is_finished) {
        if let Some(h) = slot.take() {
            h.stop();
        }
    }
    slot.is_none()
}

/// Build the path the TX worker writes the synthesised WAV to when the
/// user enables the `tx_save_wav` toggle. Lives under `tx_history/` so
/// it sits next to the archived source file produced by
/// [`archive_payload`]. Includes a UNIX timestamp prefix to disambiguate
/// repeat TX of the same file, plus an `-r{esi}` tag for "More" bursts
/// so they don't overwrite the initial burst's WAV.
pub fn build_tx_wav_path(save_dir: &Path, filename: &str, esi_start: u32) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let history_dir = save_dir.join("tx_history");
    let _ = std::fs::create_dir_all(&history_dir);
    let safe = sanitize_filename(filename);
    let suffix = if esi_start == 0 {
        String::new()
    } else {
        format!("-r{esi_start}")
    };
    history_dir
        .join(format!("tx-{ts}-{safe}{suffix}.wav"))
        .to_string_lossy()
        .into_owned()
}

/// Write a mono int16 48 kHz WAV at `path` from a slice of f32 samples
/// in [-1.0, 1.0].
/// Errors are logged via stderr but never propagated — saving the WAV
/// is a best-effort side-channel, never a reason to abort the TX.
pub fn write_tx_wav(path: &str, samples: &[f32]) {
    let spec = WavSpec {
        channels: 1,
        sample_rate: AUDIO_RATE,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut writer = match WavWriter::create(path, spec) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("[tx_save_wav] create {path}: {e}");
            return;
        }
    };
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        if let Err(e) = writer.write_sample(v) {
            eprintln!("[tx_save_wav] write {path}: {e}");
            return;
        }
    }
    if let Err(e) = writer.finalize() {
        eprintln!("[tx_save_wav] finalize {path}: {e}");
    }
}

/// Switch the PTT to TX polarity. Best-effort: if writing to the port
/// fails (cable unplugged mid-session, ...) we log and keep going — the
/// worker is not in the business of aborting a transmission for that.
pub(crate) fn ptt_engage(ptt: &SharedPtt) -> bool {
    let mut g = match ptt.lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    let Some(ctrl) = g.as_mut() else { return false };
    match ctrl.set_tx() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("[ptt] set_tx: {e}");
            false
        }
    }
}

pub(crate) fn ptt_release(ptt: &SharedPtt) {
    let mut g = match ptt.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(ctrl) = g.as_mut() {
        if let Err(e) = ctrl.set_rx() {
            eprintln!("[ptt] set_rx: {e}");
        }
    }
}

/// Play the pre-built audio buffer on `tx_sink`, emitting `tx_progress`
/// every ~200 ms and observing the `stop` flag. Optional pre-emphasis is
/// applied first; the processed buffer is also what is written to
/// `wav_path` (non-empty), so the file is the on-air audio.
///
/// PTT discipline: switch to TX, play no sooner than `PTT_GUARD_MS` later
/// (the sink opens meanwhile), wait `PTT_GUARD_MS`, switch back to RX. A
/// failed `play_buffer` flashes the PTT briefly before `tx_error`. A
/// backend that stops before the end (Pluto link lost) gives `tx_error`
/// instead of `tx_complete`.
pub fn run_playback(
    device_name: &str,
    mut samples: Vec<f32>,
    total_blocks: u32,
    duration_s: f64,
    wav_path: String,
    preemphasis_enabled: bool,
    tx_sink: Arc<dyn SampleSink>,
    stop: Arc<AtomicBool>,
    ptt: SharedPtt,
    sink: Arc<dyn EventSink>,
) {
    if preemphasis_enabled {
        apply_preemphasis(&mut samples);
    }
    // Optional WAV dump of the processed signal (what the sound card
    // plays). Best-effort: errors are logged, never abort the TX.
    if !wav_path.is_empty() {
        write_tx_wav(&wav_path, &samples);
    }
    let total_samples = samples.len();

    let ordered = Instant::now();
    let ptt_engaged = ptt_engage(&ptt);
    let not_before = if ptt_engaged {
        Instant::now() + Duration::from_millis(PTT_GUARD_MS)
    } else {
        ordered
    };

    let handle = match tx_sink.play_buffer(device_name, AUDIO_RATE, samples, not_before) {
        Ok(h) => h,
        Err(e) => {
            if ptt_engaged {
                ptt_release(&ptt);
            }
            sink.emit(
                "tx_error",
                TxErrorEvent {
                    message: e.to_string(),
                },
            );
            return;
        }
    };

    if let Some(s) = handle.start() {
        let ms = |d: Duration| (d.as_secs_f64() * 1e4).round() / 10.0;
        let names: Vec<&str> = s.stages.iter().map(|(name, _)| *name).collect();
        sink.emit(
            "tx_stages",
            TxStagesEvent {
                signal_ms: ms(s.signal_at.saturating_duration_since(ordered)),
                stages: names.join(" "),
                stages_ms: s.stages.iter().map(|(_, d)| ms(*d)).collect(),
            },
        );
    }

    let start = Instant::now();
    let mut last_tick = Instant::now() - Duration::from_millis(300);
    let mut stopped_early = false;
    loop {
        thread::sleep(Duration::from_millis(100));
        if let Some(message) = handle.failure() {
            // The backend stopped short: no tx_complete, the burst did not
            // go out whole.
            drop(handle);
            if ptt_engaged {
                ptt_release(&ptt);
            }
            sink.emit("tx_error", TxErrorEvent { message });
            return;
        }
        let p = handle.pos();
        let done = handle.is_done();
        if stop.load(Ordering::Relaxed) {
            stopped_early = true;
        }
        let now = Instant::now();
        let should_emit =
            now.duration_since(last_tick) >= Duration::from_millis(200) || done || stopped_early;
        if should_emit {
            let elapsed_s = start.elapsed().as_secs_f64();
            let frac = if total_samples > 0 {
                p as f64 / total_samples as f64
            } else {
                1.0
            };
            let blocks_sent = ((frac * total_blocks as f64).round() as u32).min(total_blocks);
            sink.emit(
                "tx_progress",
                TxProgressEvent {
                    pos_samples: p as u64,
                    total_samples: total_samples as u64,
                    elapsed_s,
                    duration_s,
                    blocks_sent,
                    total_blocks,
                },
            );
            last_tick = now;
        }
        if done || stopped_early {
            break;
        }
    }

    drop(handle);
    // 200 ms of silence before releasing the PTT, then switch back to RX.
    if ptt_engaged {
        thread::sleep(Duration::from_millis(PTT_GUARD_MS));
        ptt_release(&ptt);
    }
    sink.emit(
        "tx_complete",
        TxCompleteEvent {
            duration_s: start.elapsed().as_secs_f64(),
            wav_path,
            stopped_early,
        },
    );
}

/// PM-emulation pre-emphasis (+6 dB/oct, 300 Hz zero / 12 kHz pole): a
/// plain FM radio that lacks the PM slope gets it painted on by the modem,
/// so the on-air signal matches what a PM radio produces. The shelf lifts
/// the band edge by up to ~18 dB, so the result is scaled back to the
/// input peak (the TX level chosen by the modulator), never above it.
pub fn apply_preemphasis(samples: &mut [f32]) {
    let peak_in = peak_abs(samples);
    PreemphasisHpf::calibrated(AUDIO_RATE as f32).process(samples);
    let peak_out = peak_abs(samples);
    if peak_out > 0.0 {
        let scale = peak_in / peak_out;
        samples.iter_mut().for_each(|s| *s *= scale);
    }
}

fn peak_abs(samples: &[f32]) -> f32 {
    samples.iter().map(|x| x.abs()).fold(0.0, f32::max)
}

/// Archive the TX payload file under `<save_dir>/tx_history/` at the
/// moment the user starts a transmission. Guarantees that the TX
/// history traces every attempt, including the ones aborted mid-burst
/// (PTT released, audio error). Emits `tx_archived` on the frontend
/// and purges the oldest entries if `max_items` is exceeded.
///
/// `payload_path` must point at an existing file (`tx_preview.avif` or
/// `tx_preview.zst`). `filename` is the original name chosen by the
/// user, preserved as-is in the metadata for thumbnail display.
///
/// `mode` is the profile name, stored as an opaque string; the mime type
/// is inferred from the file extension.
pub fn archive_payload(
    save_dir: &Path,
    payload_path: &Path,
    mode: &str,
    filename: &str,
    repair_pct: u32,
    max_items: u32,
    sink: &dyn EventSink,
) {
    let history_dir = save_dir.join("tx_history");
    if let Err(e) = std::fs::create_dir_all(&history_dir) {
        eprintln!("[tx_history] mkdir {:?}: {e}", history_dir);
        return;
    }
    let ext = payload_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("bin");
    let mime_type: u8 = match ext {
        "avif" => v5_framing::app_header::mime::IMAGE_AVIF,
        "zst" => v5_framing::app_header::mime::ZSTD,
        _ => v5_framing::app_header::mime::BINARY,
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let safe = sanitize_filename(filename);
    let stem = format!("{ts}-{safe}");
    let archive_path = history_dir.join(format!("{stem}.{ext}"));
    let meta_path = history_dir.join(format!("{stem}.json"));

    if let Err(e) = std::fs::copy(payload_path, &archive_path) {
        eprintln!("[tx_history] copy {:?}: {e}", payload_path);
        return;
    }
    let meta = serde_json::json!({
        "timestamp": ts,
        "mode": mode,
        "mime_type": mime_type,
        "filename": filename,
        "repair_pct": repair_pct,
    });
    if let Err(e) = std::fs::write(&meta_path, meta.to_string()) {
        eprintln!("[tx_history] write meta {:?}: {e}", meta_path);
    }
    purge_history(&history_dir, max_items);
    sink.emit("tx_archived", ());
}

/// Cap the `tx_history/` folder to `max_items` file+json pairs. Sort
/// the `.json` files by descending mtime and remove the oldest ones
/// (along with their twin source file).
fn purge_history(history_dir: &Path, max_items: u32) {
    let max = max_items.max(1) as usize;
    let mut metas: Vec<(SystemTime, PathBuf)> = match std::fs::read_dir(history_dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.path()
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case("json"))
                    .unwrap_or(false)
            })
            .filter_map(|e| {
                let m = e.metadata().ok()?.modified().ok()?;
                Some((m, e.path()))
            })
            .collect(),
        Err(_) => return,
    };
    if metas.len() <= max {
        return;
    }
    metas.sort_by_key(|m| std::cmp::Reverse(m.0)); // newest first
    for (_, json_path) in metas.into_iter().skip(max) {
        if let Some(stem) = json_path.file_stem().and_then(|s| s.to_str()) {
            if let Some(parent) = json_path.parent() {
                for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
                    let p = entry.path();
                    if p.file_stem().and_then(|s| s.to_str()) == Some(stem) {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
    }
}

/// Sanitize a filename for the filesystem: replace Windows/Linux
/// reserved characters with `_`, and truncate to 80 characters to
/// leave room for the timestamp prefix + extension.
pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        return "fichier".to_string();
    }
    if trimmed.len() > 80 {
        trimmed.chars().take(80).collect()
    } else {
        trimmed
    }
}

/// File of `<save_dir>` holding, per TX session, the next ESI to send.
pub const TX_ESI_FILE: &str = "tx_esi.json";
/// Sessions remembered in [`TX_ESI_FILE`] (the least recently sent are
/// forgotten beyond).
pub const MAX_TX_ESI_SESSIONS: usize = 4096;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct EsiMark {
    next_esi: u32,
    ts: i64,
}

fn esi_marks(save_dir: &Path) -> std::collections::BTreeMap<String, EsiMark> {
    std::fs::read_to_string(save_dir.join(TX_ESI_FILE))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// The next ESI to send for `session_id`: one past the last packet ever
/// sent for it, 0 for a session never sent. As in NewModem, sending a
/// payload again never renumbers its RaptorQ packets from 0: every burst
/// carries packets the receivers do not hold yet.
pub fn next_tx_esi(save_dir: &Path, session_id: u32) -> u32 {
    esi_marks(save_dir)
        .get(&format!("{session_id:08x}"))
        .map_or(0, |m| m.next_esi)
}

/// Record that the packets of `session_id` up to `next_esi - 1` were sent
/// (never moves back).
pub fn record_tx_esi(save_dir: &Path, session_id: u32, next_esi: u32) -> std::io::Result<()> {
    let mut marks = esi_marks(save_dir);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let key = format!("{session_id:08x}");
    let next_esi = marks
        .get(&key)
        .map_or(next_esi, |m| m.next_esi.max(next_esi));
    marks.insert(key, EsiMark { next_esi, ts });
    if marks.len() > MAX_TX_ESI_SESSIONS {
        let mut by_age: Vec<(i64, String)> = marks.iter().map(|(k, m)| (m.ts, k.clone())).collect();
        by_age.sort();
        for (_, k) in by_age.into_iter().take(marks.len() - MAX_TX_ESI_SESSIONS) {
            marks.remove(&k);
        }
    }
    std::fs::create_dir_all(save_dir)?;
    let json = serde_json::to_string_pretty(&marks).map_err(std::io::Error::other)?;
    std::fs::write(save_dir.join(TX_ESI_FILE), json)
}

#[cfg(test)]
mod slot_tests {
    use super::*;

    fn handle(run_ms: u64) -> TxHandle {
        TxHandle {
            stop: Arc::new(AtomicBool::new(false)),
            thread: Some(std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(run_ms))
            })),
        }
    }

    #[test]
    fn a_finished_transmission_frees_the_slot() {
        let mut slot = Some(handle(0));
        while !slot.as_ref().unwrap().is_finished() {
            std::thread::yield_now();
        }
        assert!(tx_slot_free(&mut slot));
        assert!(slot.is_none());
    }

    /// A scratch directory removed on drop.
    struct TestDir(PathBuf);

    impl TestDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_tx_esi_continues_and_never_moves_back() {
        let dir = std::env::temp_dir().join(format!("v5-tx-esi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dir = TestDir(dir);
        assert_eq!(next_tx_esi(dir.path(), 0xABCD), 0);
        record_tx_esi(dir.path(), 0xABCD, 96).unwrap();
        assert_eq!(next_tx_esi(dir.path(), 0xABCD), 96);
        record_tx_esi(dir.path(), 0xABCD, 40).unwrap();
        assert_eq!(next_tx_esi(dir.path(), 0xABCD), 96, "never back");
        record_tx_esi(dir.path(), 0xABCD, 150).unwrap();
        assert_eq!(next_tx_esi(dir.path(), 0xABCD), 150);
        assert_eq!(next_tx_esi(dir.path(), 0x1234), 0, "per session");
    }

    #[test]
    fn a_running_transmission_keeps_the_slot() {
        let mut slot = Some(handle(2000));
        assert!(!tx_slot_free(&mut slot));
        slot.take().unwrap().stop();
        assert!(tx_slot_free(&mut None));
    }
}

#[cfg(test)]
mod playback_tests {
    use super::*;
    use io_audio::{IoError, PlaybackHandle};
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    /// Plays a third of the burst, then fails as a lost Pluto link does.
    struct FailingSink;

    impl SampleSink for FailingSink {
        fn play_buffer(
            &self,
            _device_name: &str,
            _sample_rate: u32,
            samples: Vec<f32>,
            _not_before: Instant,
        ) -> Result<PlaybackHandle, IoError> {
            let pos = Arc::new(AtomicUsize::new(samples.len() / 3));
            let failure = Arc::new(Mutex::new(Some("link lost".to_string())));
            Ok(PlaybackHandle::new(pos, samples.len(), Box::new(())).with_failure(failure))
        }
    }

    #[derive(Default)]
    struct Events(Mutex<Vec<(String, serde_json::Value)>>);

    impl EventSink for Events {
        fn emit_json(&self, name: &str, payload: serde_json::Value) {
            self.0.lock().unwrap().push((name.to_string(), payload));
        }
    }

    #[test]
    fn a_backend_that_stops_short_reports_an_error_not_an_end() {
        let events = Arc::new(Events::default());
        run_playback(
            "pluto",
            vec![0.0; 48_000],
            10,
            1.0,
            String::new(),
            false,
            Arc::new(FailingSink),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(None)),
            events.clone(),
        );
        let got = events.0.lock().unwrap();
        let names: Vec<&str> = got.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(names, ["tx_error"]);
        assert_eq!(got[0].1["message"], "link lost");
    }
}

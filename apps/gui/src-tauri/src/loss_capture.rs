//! Audio around an unexpected loss of signal, for analysis.
//!
//! When the RX worker reports `SignalLost` (a burst under way stopped
//! before its last superframe), the received audio from [`PRE_S`] before
//! the end of the last superframe decoded to [`POST_S`] after it is kept
//! as 48 kHz 16-bit FLAC in the journal directory. The operator is then
//! asked to send it with the journal of the session (collector `audio`
//! field); cancelling deletes it.
//!
//! Only the stations of [`STATIONS`] record: HB9SHF lost the relay in the
//! middle of long bursts on 2026-12-07 for an unknown reason. Others will
//! be added if they meet the problem.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use tauri::{AppHandle, Manager};
use v5_worker::journal::Journal;
use v5_worker_base::EventSink;

use crate::collector_client::{self, SubmitResult};
use crate::{settings, AppState, FS};

/// Callsigns whose RX records the audio of a loss of signal.
pub const STATIONS: &[&str] = &["HB9SHF"];
/// Audio kept before the end of the last superframe decoded (s).
pub const PRE_S: f64 = 15.0;
/// Audio kept after it (s).
pub const POST_S: f64 = 30.0;
/// Audio held while no clip is wanted (s): [`PRE_S`] plus the time the
/// worker takes to notice (next SF length + its margin + a hop, under
/// 20 s for every profile).
const HISTORY_S: f64 = PRE_S + 45.0;
/// Recordings offered per application session at most.
const MAX_PER_SESSION: u32 = 3;
/// Public note sent with the journal.
const NOTES: &str = "Perte du signal en cours de réception : enregistrement audio joint.";

/// Recordings made in this application session.
static RECORDED: AtomicU32 = AtomicU32::new(0);
/// The recording waiting for the operator's answer.
static PENDING: Mutex<Option<PathBuf>> = Mutex::new(None);

fn pending() -> std::sync::MutexGuard<'static, Option<PathBuf>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the RX of `callsign` records losses of signal.
pub fn records(callsign: &str) -> bool {
    let call = callsign.trim().to_uppercase();
    STATIONS.iter().any(|s| *s == call)
}

/// Rolling capture history and at most one clip being recorded. Sample
/// indices are absolute, counted from the first sample of the RX run like
/// the worker's stream time.
pub struct ClipBuffer {
    history: VecDeque<i16>,
    /// Absolute index of `history[0]`.
    base: u64,
    keep: usize,
    want: Option<(u64, u64)>,
}

impl ClipBuffer {
    pub fn new(keep: usize) -> Self {
        Self {
            history: VecDeque::with_capacity(keep),
            base: 0,
            keep,
            want: None,
        }
    }

    /// Ask for samples `[start, end)`. Refused while another clip is
    /// recorded. The start is clamped to the oldest sample held.
    pub fn request(&mut self, start: u64, end: u64) -> bool {
        if self.want.is_some() || end <= start {
            return false;
        }
        self.want = Some((start.max(self.base), end));
        true
    }

    /// Append a capture chunk; returns the clip (absolute start, samples)
    /// once its last sample is in.
    pub fn push(&mut self, chunk: &[f32]) -> Option<(u64, Vec<i16>)> {
        self.history.extend(
            chunk
                .iter()
                .map(|&x| (x.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16),
        );
        let mut clip = None;
        if let Some((start, end)) = self.want {
            if self.base + self.history.len() as u64 >= end {
                let a = (start - self.base) as usize;
                let b = (end - self.base) as usize;
                clip = Some((start, self.history.range(a..b).copied().collect()));
                self.want = None;
            }
        }
        // Keep `keep` samples, and everything a wanted clip still needs.
        let mut drop = self.history.len().saturating_sub(self.keep);
        if let Some((start, _)) = self.want {
            drop = drop.min((start - self.base) as usize);
        }
        self.history.drain(..drop);
        self.base += drop as u64;
        clip
    }
}

/// 16-bit mono FLAC at the capture rate.
pub fn encode_flac(samples: &[i16]) -> Result<Vec<u8>, String> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;

    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| format!("FLAC config: {e:?}"))?;
    let wide: Vec<i32> = samples.iter().map(|&s| i32::from(s)).collect();
    let source = flacenc::source::MemSource::from_samples(&wide, 1, 16, FS as usize);
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| format!("FLAC: {e:?}"))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| format!("FLAC: {e:?}"))?;
    Ok(sink.as_slice().to_vec())
}

/// Forwards every event, and the stream time of the last superframe of a
/// `SignalLost` to the recorder.
pub struct LossSink {
    inner: Arc<dyn EventSink>,
    triggers: Mutex<Sender<u64>>,
}

impl EventSink for LossSink {
    fn emit_json(&self, name: &str, payload: Value) {
        if name == "SignalLost" {
            if let Some(end_s) = payload["last_end_s"].as_f64() {
                if let Ok(tx) = self.triggers.lock() {
                    let _ = tx.send((end_s * FS).round() as u64);
                }
            }
        }
        self.inner.emit_json(name, payload);
    }
}

/// Where a finished recording goes and who is told.
pub struct Outlet {
    pub ui: Arc<dyn EventSink>,
    pub journal: Journal,
    pub run: u32,
    /// Used when the journal is disabled.
    pub fallback_dir: PathBuf,
}

/// Insert the recorder between the capture chunks and the pump; wrap the
/// worker's sink so `SignalLost` reaches it. The thread ends when the
/// capture closes its channel.
pub fn spawn(
    chunks: Receiver<Vec<f32>>,
    sink: Arc<dyn EventSink>,
    outlet: Outlet,
) -> (Receiver<Vec<f32>>, Arc<dyn EventSink>, JoinHandle<()>) {
    let (trig_tx, trig_rx) = mpsc::channel::<u64>();
    let (tx, rx) = mpsc::channel();
    let outlet = Arc::new(outlet);
    let thread = std::thread::Builder::new()
        .name("v5-loss-rec".into())
        .spawn(move || {
            let mut buf = ClipBuffer::new((HISTORY_S * FS) as usize);
            while let Ok(chunk) = chunks.recv() {
                while let Ok(end) = trig_rx.try_recv() {
                    let busy =
                        pending().is_some() || RECORDED.load(Ordering::Relaxed) >= MAX_PER_SESSION;
                    if !busy {
                        let pre = (PRE_S * FS) as u64;
                        buf.request(end.saturating_sub(pre), end + (POST_S * FS) as u64);
                    }
                }
                if let Some((start, samples)) = buf.push(&chunk) {
                    let outlet = Arc::clone(&outlet);
                    std::thread::spawn(move || finish(&outlet, start, &samples));
                }
                if tx.send(chunk).is_err() {
                    return;
                }
            }
        })
        .expect("spawn loss recorder");
    let sink: Arc<dyn EventSink> = Arc::new(LossSink {
        inner: sink,
        triggers: Mutex::new(trig_tx),
    });
    (rx, sink, thread)
}

/// Encode, store, journal and offer one recording.
fn finish(outlet: &Outlet, start: u64, samples: &[i16]) {
    if pending().is_some() || RECORDED.fetch_add(1, Ordering::Relaxed) >= MAX_PER_SESSION {
        return;
    }
    let flac = match encode_flac(samples) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("[loss] {e}");
            return;
        }
    };
    let dir = outlet
        .journal
        .dir()
        .map_or_else(|| outlet.fallback_dir.clone(), |d| d.to_path_buf());
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = dir.join(format!("loss-{unix}.flac"));
    if let Err(e) = std::fs::write(&path, &flac) {
        eprintln!("[loss] {}: {e}", path.display());
        return;
    }
    let mut fields = Map::new();
    fields.insert("start_s".into(), (start as f64 / FS).into());
    fields.insert(
        "end_s".into(),
        ((start + samples.len() as u64) as f64 / FS).into(),
    );
    fields.insert("bytes".into(), flac.len().into());
    outlet
        .journal
        .record("loss_audio", Some(outlet.run), fields);
    *pending() = Some(path);
    outlet
        .ui
        .emit_json("loss_recorded", Value::Object(Map::new()));
}

/// The operator's answer: send the journal of this session with the
/// recording, or delete it.
#[tauri::command]
pub async fn loss_report(app: AppHandle, send: bool) -> Result<Option<SubmitResult>, String> {
    let Some(path) = pending().take() else {
        return Err("aucun enregistrement en attente".into());
    };
    if !send {
        let _ = std::fs::remove_file(&path);
        return Ok(None);
    }
    let result = upload(&app, &path).await;
    if result.is_err() {
        // Kept for another try.
        *pending() = Some(path);
    }
    result.map(Some)
}

async fn upload(app: &AppHandle, path: &std::path::Path) -> Result<SubmitResult, String> {
    if settings::collector_disabled() {
        return Err("URL collecteur vide (Paramètres → Collecteur)".into());
    }
    let audio = std::fs::read(path).map_err(|e| format!("enregistrement : {e}"))?;
    let journal = app.state::<AppState>().journal.clone();
    journal.flush(Duration::from_secs(1));
    let dir = journal
        .dir()
        .ok_or_else(|| "journal indisponible".to_string())?
        .to_path_buf();
    let cfg = settings::load();
    collector_client::submit_journal(dir, &cfg.callsign, &cfg.collector_url, NOTES, Some(audio))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_stations_record() {
        assert!(records(" hb9shf "));
        assert!(!records("HB9TOB"));
        assert!(!records(""));
    }

    /// A clip asked after its start was captured comes from the history,
    /// in order, once its end is captured; the history then shrinks back.
    #[test]
    fn clip_spans_history_and_later_audio() {
        let mut b = ClipBuffer::new(1000);
        let ramp =
            |a: usize, n: usize| -> Vec<f32> { (a..a + n).map(|i| i as f32 / 100_000.0).collect() };
        for k in 0..30 {
            assert!(b.push(&ramp(k * 100, 100)).is_none());
        }
        // Held: samples 2000..3000.
        assert!(b.request(1500, 3500));
        assert!(!b.request(2500, 2600), "one clip at a time");
        assert!(b.push(&ramp(3000, 400)).is_none());
        let (start, clip) = b.push(&ramp(3400, 200)).expect("clip");
        assert_eq!(start, 2000, "clamped to the oldest sample");
        assert_eq!(clip.len(), 1500);
        let want = |i: u64| (i as f32 / 100_000.0 * f32::from(i16::MAX)).round() as i16;
        assert_eq!(clip[0], want(2000));
        assert_eq!(clip[1499], want(3499));
        assert_eq!(b.history.len(), 1000);
        assert_eq!(b.base, 2600);
    }

    #[test]
    fn flac_has_its_magic_and_compresses_silence() {
        let flac = encode_flac(&vec![0i16; 48_000]).unwrap();
        assert!(flac.starts_with(b"fLaC"));
        assert!(flac.len() < 10_000, "{} bytes", flac.len());
    }
}

//! V5 RX through the streaming worker (`v5-worker`), the receiver a station
//! runs, in both pacing modes:
//!
//! - fast: the capture is pushed in `FAST_CHUNK_MS` chunks into the ring
//!   and the engine is stepped after every chunk, as fast as the CPU goes.
//!   Latency = stream time of the window that produced the first codeword
//!   minus the signal start (audio time). CPU duty = window wall time
//!   summed / audio duration.
//! - realtime: a feeder pushes chunk `k` at wall time `(k + 1) chunk`, the
//!   worker runs on its own thread and its events are time-stamped on the
//!   same clock. Latency = wall time of the first codeword minus the signal
//!   start; lag = wall time a window's result is out minus the arrival of
//!   its last sample.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use v5_worker::{spawn_rx_worker, AudioRing, RxConfig, RxEngine, RxEvent};
use v5_worker_base::EventSink;

use crate::pacing::{Outcome, RxInput, FS};
use crate::BenchResult;

/// Chunk size of the fast mode (ms).
pub const FAST_CHUNK_MS: u32 = 20;
/// Longest wait for the worker to catch up after the last chunk (s).
const DRAIN_TIMEOUT_S: f64 = 120.0;

fn to_f32(x: &[i16]) -> Vec<f32> {
    x.iter().map(|&v| f32::from(v) / 32768.0).collect()
}

/// Events stamped with the wall time (s) since the start of the feed.
struct TimedSink {
    t0: Instant,
    events: Mutex<Vec<(f64, RxEvent)>>,
}

impl EventSink for TimedSink {
    fn emit_json(&self, _name: &str, payload: serde_json::Value) {
        if let Some(e) = RxEvent::from_json(&payload) {
            let t = self.t0.elapsed().as_secs_f64();
            self.events.lock().expect("sink").push((t, e));
        }
    }
}

/// Run the worker over `input`; files go to `dir`.
pub fn run(
    input: &RxInput,
    payload: &[u8],
    realtime_chunk_ms: Option<u32>,
    dir: &Path,
) -> BenchResult<Outcome> {
    let x = to_f32(input.samples);
    let out_dir = dir.join("files");
    let _ = std::fs::remove_dir_all(&out_dir);
    let cfg = RxConfig {
        out_dir: Some(out_dir),
        ..RxConfig::default()
    };
    let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
    let audio_s = x.len() as f64 / f64::from(FS);
    match realtime_chunk_ms {
        None => {
            let mut engine = RxEngine::new(cfg, Arc::clone(&ring));
            let mut events = Vec::new();
            for chunk in x.chunks((FS * FAST_CHUNK_MS / 1000) as usize) {
                ring.push(chunk);
                while let Some(ev) = engine.step() {
                    events.extend(ev);
                }
            }
            events.extend(engine.finish());
            let timed: Vec<(f64, RxEvent)> = events.into_iter().map(|e| (at_s(&e), e)).collect();
            Ok(summarise(&timed, input, payload, audio_s, None))
        }
        Some(chunk_ms) => {
            let chunk = (FS * chunk_ms / 1000) as usize;
            let hop_max = (v5_worker::rx_worker::HOP_MAX_S * f64::from(FS)) as u64;
            let sink = Arc::new(TimedSink {
                t0: Instant::now(),
                events: Mutex::new(Vec::new()),
            });
            let h = spawn_rx_worker(
                cfg,
                Arc::clone(&ring),
                sink.clone(),
                Duration::from_millis(5),
            );
            for (k, c) in x.chunks(chunk).enumerate() {
                let due = Duration::from_millis((k as u64 + 1) * u64::from(chunk_ms));
                if let Some(wait) = due.checked_sub(sink.t0.elapsed()) {
                    std::thread::sleep(wait);
                }
                ring.push(c);
            }
            // Let the worker decode the last regular windows.
            let n = x.len() as u64;
            let deadline = Instant::now() + Duration::from_secs_f64(DRAIN_TIMEOUT_S);
            while Instant::now() < deadline {
                let last = sink
                    .events
                    .lock()
                    .expect("sink")
                    .iter()
                    .filter_map(|(_, e)| match e {
                        RxEvent::Stats { window_end, .. } => Some(*window_end),
                        _ => None,
                    })
                    .max()
                    .unwrap_or(0);
                if last + hop_max + u64::from(FS / 10) >= n {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            h.stop();
            let events = sink.events.lock().expect("sink").clone();
            let arrival = |end: u64| {
                let chunks = end.div_ceil(chunk as u64);
                chunks as f64 * f64::from(chunk_ms) / 1e3
            };
            Ok(summarise(&events, input, payload, audio_s, Some(&arrival)))
        }
    }
}

fn at_s(e: &RxEvent) -> f64 {
    match e {
        RxEvent::SignalDetected { at_s, .. }
        | RxEvent::CwDecoded { at_s, .. }
        | RxEvent::MetaRecovered { at_s, .. }
        | RxEvent::Progress { at_s, .. }
        | RxEvent::FileComplete { at_s, .. }
        | RxEvent::BurstEnd { at_s, .. }
        | RxEvent::Backlog { at_s, .. }
        | RxEvent::Stats { at_s, .. } => *at_s,
    }
}

/// Bench metrics from time-stamped events (`arrival`: realtime only, wall
/// time at which stream sample `n` was delivered).
fn summarise(
    events: &[(f64, RxEvent)],
    input: &RxInput,
    payload: &[u8],
    audio_s: f64,
    arrival: Option<&dyn Fn(u64) -> f64>,
) -> Outcome {
    let mut o = Outcome::default();
    let mut busy_ms = 0.0;
    let mut unique = 0u32;
    let mut max_lag: f64 = 0.0;
    for (t, e) in events {
        match e {
            RxEvent::CwDecoded { .. } if o.latency_s.is_none() => {
                o.latency_s = Some(t - input.signal_start_s);
            }
            RxEvent::MetaRecovered { k, .. } if o.k.is_none() => o.k = Some(*k),
            RxEvent::Progress { unique_esi, .. } | RxEvent::BurstEnd { unique_esi, .. } => {
                unique = unique.max(*unique_esi);
            }
            RxEvent::FileComplete { path, .. } => {
                if std::fs::read(path).is_ok_and(|b| b == payload) {
                    o.file_ok = true;
                }
            }
            RxEvent::Stats {
                wall_ms,
                cw_total,
                ppm,
                window_end,
                ..
            } => {
                busy_ms += wall_ms;
                o.decodes += 1;
                o.cw_ok = o.cw_ok.max(*cw_total as u32);
                if ppm.is_some() {
                    o.ppm = *ppm;
                }
                if let Some(arr) = arrival {
                    max_lag = max_lag.max(t - arr(*window_end));
                }
            }
            _ => {}
        }
    }
    o.entry_ok = o.cw_ok > 0;
    o.unique_esi = Some(unique);
    o.lost = u32::from(!o.file_ok);
    o.duty = busy_ms / 1e3 / audio_s.max(1e-9);
    o.max_lag_s = arrival.map(|_| max_lag);
    o
}

//! V5 RX through the streaming worker (`v5-worker`), the receiver a station
//! runs, in both pacing modes:
//!
//! - fast: the capture is pushed in `FAST_CHUNK_MS` chunks into the ring
//!   and the engine is stepped after every chunk, as fast as the CPU goes.
//!   Latency = stream time of the window that produced the first codeword
//!   minus the signal start (audio time). CPU duty = window wall time
//!   summed / audio duration.
//! - realtime: sound-card emulation, not throttled. Chunk `k` arrives at
//!   virtual time `(k + 1) chunk`; the worker clock advances by the
//!   measured wall time of each engine step, and before a step every chunk
//!   arrived by the worker clock is pushed (a worker that falls behind
//!   finds the audio piled up in the ring, as live). Events are stamped
//!   with the worker clock. Latency = clock of the first codeword minus
//!   the signal start; lag = clock a window's result is out minus the
//!   arrival of its last sample.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use v5_phy::ChannelFamily;
use v5_worker::{AudioRing, RxConfig, RxEngine, RxEvent};

use crate::pacing::{Outcome, RxInput, FS};
use crate::BenchResult;

/// Chunk size of the fast mode (ms).
pub const FAST_CHUNK_MS: u32 = 20;

fn to_f32(x: &[i16]) -> Vec<f32> {
    x.iter().map(|&v| f32::from(v) / 32768.0).collect()
}

/// Run the worker (every profile of `family` searched) over `input`; files
/// go to `dir`.
pub fn run(
    family: &'static ChannelFamily,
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
        audio_shift_hz: input.rx_audio_shift_hz,
        ..RxConfig::new(family)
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
            // Sound-card emulation without throttling: chunk `k` arrives at
            // virtual time (k + 1) chunk; the worker clock advances by the
            // measured wall time of each step and only the chunks arrived
            // by then are in the ring (a slow worker sees audio pile up as
            // it would live).
            let chunk = (FS * chunk_ms / 1000) as usize;
            let chunks: Vec<&[f32]> = x.chunks(chunk).collect();
            let arrival = |k: usize| (k + 1) as f64 * f64::from(chunk_ms) / 1e3;
            let mut engine = RxEngine::new(cfg, Arc::clone(&ring));
            let mut events = Vec::new();
            let mut clock = 0.0;
            let mut next = 0;
            loop {
                if next < chunks.len() && arrival(next) <= clock {
                    ring.push(chunks[next]);
                    next += 1;
                    continue;
                }
                let t = Instant::now();
                match engine.step() {
                    Some(ev) => {
                        clock += t.elapsed().as_secs_f64();
                        events.extend(ev.into_iter().map(|e| (clock, e)));
                    }
                    None if next < chunks.len() => clock = arrival(next),
                    None => break,
                }
            }
            let t = Instant::now();
            let tail = engine.finish();
            clock += t.elapsed().as_secs_f64();
            events.extend(tail.into_iter().map(|e| (clock, e)));
            let arrival_of = |end: u64| {
                let k = end.div_ceil(chunk as u64);
                k as f64 * f64::from(chunk_ms) / 1e3
            };
            Ok(summarise(
                &events,
                input,
                payload,
                audio_s,
                Some(&arrival_of),
            ))
        }
    }
}

fn at_s(e: &RxEvent) -> f64 {
    match e {
        RxEvent::SignalDetected { at_s, .. }
        | RxEvent::CwDecoded { at_s, .. }
        | RxEvent::MetaRecovered { at_s, .. }
        | RxEvent::SessionRestored { at_s, .. }
        | RxEvent::Progress { at_s, .. }
        | RxEvent::FileComplete { at_s, .. }
        | RxEvent::BurstEnd { at_s, .. }
        | RxEvent::SignalLost { at_s, .. }
        | RxEvent::Backlog { at_s, .. }
        | RxEvent::Scope { at_s, .. }
        | RxEvent::Superframe { at_s, .. }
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

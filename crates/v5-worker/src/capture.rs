//! Live capture -> [`AudioRing`]: drains the 48 kHz mono chunks of an
//! `io_audio` capture into the RX ring on its own thread, and tees them
//! into a WAV while a recording is open (the shared slot of
//! `v5_worker_base::SharedWavSink`, opened and closed by the front end).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use v5_worker_base::{SharedWavSink, WorkerHandle};

use crate::ring::AudioRing;

/// How long the pump waits for a chunk before checking its stop flag.
const POLL: Duration = Duration::from_millis(50);

/// Push every chunk of `chunks` into `ring` (and the open WAV of `wav`, if
/// any) until stopped or until the capture closes its channel.
pub fn spawn_capture_pump(
    chunks: Receiver<Vec<f32>>,
    ring: Arc<AudioRing>,
    wav: SharedWavSink,
) -> WorkerHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("v5-capture-pump".into())
        .spawn(move || pump(&chunks, &ring, &wav, &flag))
        .expect("spawn capture pump");
    WorkerHandle {
        stop,
        thread: Some(thread),
    }
}

fn pump(chunks: &Receiver<Vec<f32>>, ring: &AudioRing, wav: &SharedWavSink, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        match chunks.recv_timeout(POLL) {
            Ok(chunk) => {
                ring.push(&chunk);
                if let Ok(mut g) = wav.lock() {
                    if let Some(w) = g.as_mut() {
                        w.write_chunk(&chunk);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Mutex};
    use v5_worker_base::WavSink;

    #[test]
    fn chunks_reach_the_ring_and_the_wav() {
        let dir = std::env::temp_dir().join(format!("v5-pump-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cap.wav");
        let wav: SharedWavSink = Arc::new(Mutex::new(Some(WavSink::create(&path).unwrap())));
        let ring = Arc::new(AudioRing::new(48_000));
        let (tx, rx) = mpsc::channel();
        let handle = spawn_capture_pump(rx, Arc::clone(&ring), Arc::clone(&wav));
        tx.send(vec![0.25; 960]).unwrap();
        tx.send(vec![-0.25; 960]).unwrap();
        drop(tx);
        handle.thread.unwrap().join().unwrap();
        assert_eq!(ring.written(), 1920);
        let (_, n) = wav.lock().unwrap().take().unwrap().finalize().unwrap();
        assert_eq!(n, 1920);
        assert_eq!(hound::WavReader::open(&path).unwrap().len(), 1920);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

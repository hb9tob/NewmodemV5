//! Bounded single-producer audio ring buffer between the capture thread and
//! the RX worker.
//!
//! The producer never blocks and never waits for the reader: it overwrites
//! the oldest samples when the reader falls behind. The reader copies a
//! range of absolute sample indices out and learns whether the producer
//! overwrote any of it (seqlock: the producer announces how far it is about
//! to write before writing, the reader checks that announcement after
//! copying). Samples are stored as `f32` bits in `AtomicU32` cells, so a
//! torn read is impossible and a stale one is detected.

use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};

/// Result of [`AudioRing::read`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    /// The range was copied intact.
    Ok,
    /// Part of the range is not written yet; nothing copied.
    NotYet { written: u64 },
    /// The start of the range was overwritten; `oldest` is the oldest
    /// absolute index still readable.
    Overwritten { oldest: u64 },
}

pub struct AudioRing {
    cells: Box<[AtomicU32]>,
    /// Samples whose writing has started (announced before the cells).
    claimed: AtomicU64,
    /// Samples fully written.
    written: AtomicU64,
}

impl AudioRing {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "empty ring");
        Self {
            cells: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            claimed: AtomicU64::new(0),
            written: AtomicU64::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.cells.len()
    }

    /// Samples written since creation (absolute index of the next sample).
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// Append samples. Single producer: call from one thread only. Never
    /// blocks; overwrites the oldest samples.
    pub fn push(&self, x: &[f32]) {
        let cap = self.cells.len();
        for chunk in x.chunks(cap) {
            let w = self.written.load(Ordering::Relaxed);
            let end = w + chunk.len() as u64;
            self.claimed.store(end, Ordering::Relaxed);
            fence(Ordering::Release);
            for (i, &v) in chunk.iter().enumerate() {
                let idx = ((w + i as u64) % cap as u64) as usize;
                self.cells[idx].store(v.to_bits(), Ordering::Relaxed);
            }
            self.written.store(end, Ordering::Release);
        }
    }

    /// Copy absolute samples `from .. from + out.len()` into `out`.
    pub fn read(&self, from: u64, out: &mut [f32]) -> Read {
        let cap = self.cells.len() as u64;
        let n = out.len() as u64;
        assert!(n <= cap, "read longer than the ring");
        let w = self.written.load(Ordering::Acquire);
        if from + n > w {
            return Read::NotYet { written: w };
        }
        let oldest = |c: u64| c.saturating_sub(cap);
        if from < oldest(w) {
            return Read::Overwritten { oldest: oldest(w) };
        }
        for (i, o) in out.iter_mut().enumerate() {
            let idx = ((from + i as u64) % cap) as usize;
            *o = f32::from_bits(self.cells[idx].load(Ordering::Relaxed));
        }
        fence(Ordering::Acquire);
        let c = self.claimed.load(Ordering::Relaxed);
        if from < oldest(c) {
            return Read::Overwritten { oldest: oldest(c) };
        }
        Read::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn reads_what_was_written() {
        let r = AudioRing::new(8);
        r.push(&[1.0, 2.0, 3.0]);
        let mut out = [0.0; 2];
        assert_eq!(r.read(1, &mut out), Read::Ok);
        assert_eq!(out, [2.0, 3.0]);
        assert_eq!(r.read(2, &mut out), Read::NotYet { written: 3 });
    }

    #[test]
    fn overwrite_is_reported() {
        let r = AudioRing::new(4);
        r.push(&(0..10).map(|v| v as f32).collect::<Vec<_>>());
        assert_eq!(r.written(), 10);
        let mut out = [0.0; 2];
        assert_eq!(r.read(5, &mut out), Read::Overwritten { oldest: 6 });
        assert_eq!(r.read(6, &mut out), Read::Ok);
        assert_eq!(out, [6.0, 7.0]);
        let mut all = [0.0; 4];
        assert_eq!(r.read(6, &mut all), Read::Ok);
        assert_eq!(all, [6.0, 7.0, 8.0, 9.0]);
    }

    /// A concurrent producer never makes the reader return wrong samples
    /// as `Ok` (sample value = its absolute index).
    #[test]
    fn concurrent_reads_are_consistent() {
        let r = Arc::new(AudioRing::new(1024));
        let w = Arc::clone(&r);
        let total = 400_000u64;
        let producer = std::thread::spawn(move || {
            let mut n = 0u64;
            while n < total {
                let chunk: Vec<f32> = (n..n + 97).map(|v| (v % 65_536) as f32).collect();
                w.push(&chunk);
                n += 97;
            }
        });
        let mut out = vec![0.0; 300];
        let (mut ok, mut over) = (0, 0);
        while !producer.is_finished() || ok == 0 {
            let w = r.written();
            let from = w.saturating_sub(700);
            match r.read(from, &mut out) {
                Read::Ok => {
                    ok += 1;
                    for (i, &v) in out.iter().enumerate() {
                        assert_eq!(v, ((from + i as u64) % 65_536) as f32);
                    }
                }
                Read::Overwritten { .. } => over += 1,
                Read::NotYet { .. } => {}
            }
        }
        producer.join().unwrap();
        assert!(ok > 0, "{ok} ok, {over} overwritten");
    }
}

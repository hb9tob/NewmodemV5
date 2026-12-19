//! Live SSB phone on the Pluto: voice as it comes, to the AD9361.
//!
//! Same keying, power and release as a burst ([`crate::tx`]), but the signal
//! is not known ahead: the DAC is kept only [`AHEAD`] in front, the voice
//! waits in a [`VoiceFifo`] that rides out the bursts in which a sound card
//! delivers and the drift between its clock and the one of the Pluto.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use num_complex::Complex32;
use sdr_core::telemetry::DemodMode;
use sdr_core::{SdrError, VoiceSink};

use crate::device;
use crate::error::PlutoError;
use crate::tx::{audio_duration, key_up, Laps, PlutoSink, TX_DRAIN_MARGIN};
use crate::tx_modulator::{SsbUpconverter, BLOCK_AUDIO_SAMPLES, SSB_FULL_SCALE};
use crate::uplink;

/// Signal kept queued in front of the DAC.
const AHEAD: Duration = Duration::from_millis(120);

/// Voice gathered before it starts going out (samples at 48 kHz, 150 ms): a
/// sound card may deliver only every 100 ms, and a block must be there
/// besides.
const PRIME: usize = 7_200;
/// Voice waiting beyond this is late for good: back to [`PRIME`].
const LATE: usize = 14_400;
/// Fade at each cut of the voice, 5 ms: a step would splatter over the
/// neighbouring channels.
const FADE: usize = 240;

const ZERO: Complex32 = Complex32::new(0.0, 0.0);

/// Voice between the microphone and the DAC, taken out in whole blocks.
struct VoiceFifo {
    samples: VecDeque<Complex32>,
    /// Voice is going out. While it does, at least [`FADE`] samples stay
    /// behind each block, to end it smoothly.
    flowing: bool,
}

impl VoiceFifo {
    fn new() -> Self {
        Self {
            samples: VecDeque::new(),
            flowing: false,
        }
    }

    fn push(&mut self, voice: Vec<Complex32>) {
        self.samples.extend(voice);
    }

    /// The next block: voice, or silence until enough of it is there.
    fn block(&mut self) -> Vec<Complex32> {
        let mut out = vec![ZERO; BLOCK_AUDIO_SAMPLES];
        let rising = |k: usize| (k as f32 + 0.5) / FADE as f32;
        let starting = !self.flowing;
        if starting {
            if self.samples.len() < PRIME {
                return out;
            }
            self.flowing = true;
        }
        // Late: jump forward, from the old place to the new one.
        let skipped: Vec<Complex32> = if self.samples.len() > LATE {
            let skip = self.samples.len() - PRIME;
            self.samples.drain(..skip).take(FADE).collect()
        } else {
            Vec::new()
        };
        let n = self.samples.len().min(BLOCK_AUDIO_SAMPLES);
        for (o, s) in out.iter_mut().zip(self.samples.drain(..n)) {
            *o = s;
        }
        if starting {
            for (k, o) in out[..FADE].iter_mut().enumerate() {
                *o *= rising(k);
            }
        } else {
            for (k, (o, old)) in out.iter_mut().zip(skipped).enumerate() {
                *o = *o * rising(k) + old * (1.0 - rising(k));
            }
        }
        if self.samples.len() < FADE {
            // Run dry: the voice ends in this block.
            self.samples.clear();
            self.flowing = false;
            for (k, o) in out[n - FADE..n].iter_mut().rev().enumerate() {
                *o *= rising(k);
            }
        }
        out
    }
}

impl PlutoSink {
    fn transmit_voice(
        &self,
        voice: &mut dyn FnMut() -> Vec<Complex32>,
        not_before: Instant,
        on_air: &mut dyn FnMut(),
        stop: &AtomicBool,
    ) -> Result<(), PlutoError> {
        let mut laps = Laps::start();
        let config = self.config();
        let air = uplink::of(&config.uri).go_on_air()?;
        let session = device::open_tx(config)?;
        let mut up = SsbUpconverter::new(&session.negotiated_rate, SSB_FULL_SCALE);
        let silence = [ZERO; BLOCK_AUDIO_SAMPLES];
        let (mut tx, mut queued_until) = key_up(
            config,
            air,
            BLOCK_AUDIO_SAMPLES * session.negotiated_rate.ratio,
            not_before,
            &mut || up.block(&silence),
            &mut laps,
        )?;
        on_air();

        // What was said before the transmitter was ready is lost.
        voice();
        let mut fifo = VoiceFifo::new();
        let mut released = None;
        loop {
            let now = Instant::now();
            thread::sleep(queued_until.saturating_duration_since(now + AHEAD));
            if stop.load(Ordering::Relaxed) {
                if released.is_none() && !fifo.flowing {
                    released = Some(queued_until);
                }
            } else {
                fifo.push(voice());
            }
            if released.is_some_and(|end| Instant::now() >= end + TX_DRAIN_MARGIN) {
                return Ok(());
            }
            let block = if released.is_some() {
                silence.to_vec()
            } else {
                fifo.block()
            };
            tx.push(&up.block(&block))?;
            // A late push finds the DAC already stopped: it starts again now.
            queued_until = queued_until.max(Instant::now()) + audio_duration(BLOCK_AUDIO_SAMPLES);
        }
    }
}

impl VoiceSink for PlutoSink {
    fn transmit(
        &self,
        voice: &mut dyn FnMut() -> Vec<Complex32>,
        not_before: Instant,
        on_air: &mut dyn FnMut(),
        stop: &AtomicBool,
    ) -> Result<(), SdrError> {
        if self.config().rx_demod_mode != DemodMode::SsbUsb {
            return Err(SdrError::NotSupported {
                backend: "pluto",
                detail: "live voice in FM".into(),
            });
        }
        self.transmit_voice(voice, not_before, on_air, stop)
            .map_err(SdrError::backend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(n: usize) -> Vec<Complex32> {
        vec![Complex32::new(1.0, 0.0); n]
    }

    /// Largest step between two samples, the previous block included.
    fn largest_step(out: &[Complex32]) -> f32 {
        out.windows(2)
            .map(|w| (w[1] - w[0]).norm())
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_card_that_delivers_every_100_ms_leaves_no_hole() {
        let mut fifo = VoiceFifo::new();
        let mut out = Vec::new();
        let mut given = 0;
        while out.len() < 480_000 {
            if given <= out.len() {
                fifo.push(voice(4_800));
                given += 4_800;
            }
            out.extend(fifo.block());
        }
        let from = out.iter().position(|z| z.re > 0.0);
        assert!(from.is_some_and(|k| k < 12_000), "starts at {from:?}");
        let settled = &out[from.unwrap_or(0) + FADE..];
        assert!(settled.iter().all(|z| (z.re - 1.0).abs() < 1e-5));
    }

    #[test]
    fn a_dry_microphone_gives_silence_then_voice_again_without_steps() {
        for left in [0, 100, FADE, 1_000, 1_100] {
            let mut fifo = VoiceFifo::new();
            fifo.push(voice(PRIME + left));
            let mut out: Vec<Complex32> = (0..10).flat_map(|_| fifo.block()).collect();
            assert!(!fifo.flowing);
            assert_eq!(out[out.len() - 1], ZERO);
            fifo.push(voice(PRIME));
            out.extend(fifo.block());
            assert!(fifo.flowing);
            assert!(largest_step(&out) < 2.0 / FADE as f32, "left {left}");
        }
    }

    #[test]
    fn late_voice_is_skipped_without_a_step() {
        let mut fifo = VoiceFifo::new();
        fifo.push(voice(PRIME));
        let mut out = fifo.block();
        fifo.push(vec![Complex32::new(-1.0, 0.0); LATE]);
        out.extend(fifo.block());
        assert!(fifo.samples.len() < PRIME);
        assert!(largest_step(&out) < 3.0 / FADE as f32);
    }
}

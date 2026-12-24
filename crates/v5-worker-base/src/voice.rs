//! SSB phone: the microphone, and a voice transmission.
//!
//! The microphone stays open between transmissions, so that its level shows
//! before going on the air and nothing has to open when the operator talks.
//! [`VoiceTx`] runs one transmission on a thread of its own, as a
//! [`TxHandle`] like any other.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sdr_core::VoiceSink;
use sdr_dsp::SpeechProcessor;
use serde::Serialize;

use crate::event_sink::{EventSink, EventSinkExt};
use crate::ptt::{SharedPtt, PTT_GUARD_MS};
use crate::radio::RadioUiCommand;
use crate::tx_runtime::{ptt_engage, ptt_release, TxHandle};

/// Longest transmission: a forgotten PTT does not hold the transponder.
pub const VOICE_TX_MAX: Duration = Duration::from_secs(300);

/// A microphone silent for this long (no samples at all) is gone.
const MIC_LOST: Duration = Duration::from_secs(2);

/// Adjustments of the operator, read at each piece of voice.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VoiceProcessing {
    pub mic_gain_db: f32,
    /// Amount of compression (dB), `None` = off.
    pub compression_db: Option<f32>,
}

pub type SharedProcessing = Arc<Mutex<VoiceProcessing>>;

fn current(processing: &SharedProcessing) -> VoiceProcessing {
    *processing.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Event `voice_level`: the microphone after its gain, before the compressor.
#[derive(Serialize, Clone)]
pub struct VoiceLevelEvent {
    pub peak_dbfs: f32,
}

/// Why a voice transmission ended.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceEnd {
    /// The operator released the PTT.
    Released,
    /// [`VOICE_TX_MAX`] reached.
    TooLong,
    MicLost,
    /// The transmitter failed.
    Failed,
}

/// Event `voice_ended`.
#[derive(Serialize, Clone)]
pub struct VoiceEndedEvent {
    pub reason: VoiceEnd,
    /// Detail of a failure.
    pub message: String,
}

type Feed = Arc<Mutex<Option<Sender<Vec<f32>>>>>;

fn set_feed(feed: &Feed, to: Option<Sender<Vec<f32>>>) {
    *feed.lock().unwrap_or_else(PoisonError::into_inner) = to;
}

/// An open microphone: emits `voice_level` and feeds the transmission.
pub struct VoiceMic {
    feed: Feed,
    processing: SharedProcessing,
    thread: JoinHandle<()>,
}

impl VoiceMic {
    /// `chunks`: the 48 kHz capture. The thread ends with it.
    pub fn new(
        chunks: Receiver<Vec<f32>>,
        processing: SharedProcessing,
        events: Arc<dyn EventSink>,
    ) -> Self {
        let feed = Feed::default();
        let (out, gains) = (Arc::clone(&feed), Arc::clone(&processing));
        let thread = thread::spawn(move || {
            for chunk in chunks {
                let gain = 10f32.powf(current(&gains).mic_gain_db / 20.0);
                let peak = chunk.iter().fold(0.0f32, |m, s| m.max(s.abs())) * gain;
                events.emit(
                    "voice_level",
                    VoiceLevelEvent {
                        peak_dbfs: 20.0 * peak.max(1e-6).log10(),
                    },
                );
                let mut feed = out.lock().unwrap_or_else(PoisonError::into_inner);
                if feed.as_ref().is_some_and(|tx| tx.send(chunk).is_err()) {
                    *feed = None;
                }
            }
            // A transmission going on learns that its microphone is gone.
            set_feed(&out, None);
        });
        Self {
            feed,
            processing,
            thread,
        }
    }

    /// The capture has ended.
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Wait for the end, once the capture is stopped.
    pub fn join(self) {
        let _ = self.thread.join();
    }
}

/// One voice transmission.
pub struct VoiceTx {
    pub sink: Arc<dyn VoiceSink>,
    /// Upper edge of the voice band (Hz).
    pub bandwidth_hz: f32,
    pub ptt: SharedPtt,
    /// A transmission still releasing the transmitter: waited for.
    pub previous: Option<TxHandle>,
    /// Radio session whose listening is cut meanwhile.
    pub mute: Option<Sender<RadioUiCommand>>,
    pub events: Arc<dyn EventSink>,
}

impl VoiceTx {
    /// Emits `voice_on_air` once the voice goes out, then `voice_ended`.
    pub fn spawn(mut self, mic: &VoiceMic, max: Duration) -> TxHandle {
        let (tx, voice) = mpsc::channel();
        set_feed(&mic.feed, Some(tx));
        let processing = Arc::clone(&mic.processing);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            if let Some(previous) = self.previous.take() {
                previous.stop();
            }
            let set_muted = |muted| {
                if let Some(m) = &self.mute {
                    let _ = m.send(RadioUiCommand::SetMuted(muted));
                }
            };
            set_muted(true);
            let ended = self.run(&voice, &processing, &flag, max);
            set_muted(false);
            self.events.emit("voice_ended", ended);
        });
        TxHandle {
            stop,
            thread: Some(thread),
        }
    }

    fn run(
        &self,
        voice: &Receiver<Vec<f32>>,
        processing: &SharedProcessing,
        stop: &AtomicBool,
        max: Duration,
    ) -> VoiceEndedEvent {
        let mut reason = VoiceEnd::Released;
        if stop.load(Ordering::Relaxed) {
            return VoiceEndedEvent {
                reason,
                message: String::new(),
            };
        }
        let keyed = ptt_engage(&self.ptt);
        let started = Instant::now();
        let guard = Duration::from_millis(if keyed { PTT_GUARD_MS } else { 0 });

        let mut speech = SpeechProcessor::new(self.bandwidth_hz);
        let mut heard = Instant::now();
        // The first reason stands.
        let mut end = |why| {
            if !stop.swap(true, Ordering::Relaxed) {
                reason = why;
            }
        };
        let result = self.sink.transmit(
            &mut || {
                let p = current(processing);
                speech.set_gain_db(p.mic_gain_db);
                speech.set_compression(p.compression_db);
                let mut out = Vec::new();
                loop {
                    match voice.try_recv() {
                        Ok(chunk) => {
                            heard = Instant::now();
                            out.extend(speech.process(&chunk));
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            end(VoiceEnd::MicLost);
                            break;
                        }
                    }
                }
                if heard.elapsed() > MIC_LOST {
                    end(VoiceEnd::MicLost);
                } else if started.elapsed() > max {
                    end(VoiceEnd::TooLong);
                }
                out
            },
            started + guard,
            &mut || self.events.emit("voice_on_air", ()),
            stop,
        );
        if keyed {
            thread::sleep(guard);
            ptt_release(&self.ptt);
        }
        match result {
            Ok(()) => VoiceEndedEvent {
                reason,
                message: String::new(),
            },
            Err(e) => VoiceEndedEvent {
                reason: VoiceEnd::Failed,
                message: e.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_sink::RecordingSink;
    use num_complex::Complex32;
    use sdr_core::SdrError;

    /// Transmitter that keeps what it is given.
    #[derive(Default)]
    struct Air {
        sent: Mutex<Vec<Complex32>>,
        fails: bool,
    }

    impl VoiceSink for Air {
        fn transmit(
            &self,
            voice: &mut dyn FnMut() -> Vec<Complex32>,
            _not_before: Instant,
            on_air: &mut dyn FnMut(),
            stop: &AtomicBool,
        ) -> Result<(), SdrError> {
            if self.fails {
                return Err(SdrError::NotImplemented);
            }
            on_air();
            while !stop.load(Ordering::Relaxed) {
                self.sent.lock().unwrap().extend(voice());
                thread::sleep(Duration::from_millis(2));
            }
            Ok(())
        }
    }

    struct Bench {
        air: Arc<Air>,
        events: Arc<RecordingSink>,
        card: Mutex<Option<Sender<Vec<f32>>>>,
        mic: VoiceMic,
    }

    impl Bench {
        fn new(fails: bool) -> Self {
            let events = Arc::new(RecordingSink::default());
            let (card, chunks) = mpsc::channel();
            Self {
                air: Arc::new(Air {
                    fails,
                    ..Air::default()
                }),
                mic: VoiceMic::new(chunks, SharedProcessing::default(), events.clone()),
                events,
                card: Mutex::new(Some(card)),
            }
        }

        fn talk(&self, previous: Option<TxHandle>, max: Duration) -> TxHandle {
            VoiceTx {
                sink: self.air.clone(),
                bandwidth_hz: 2_700.0,
                ptt: SharedPtt::default(),
                previous,
                mute: None,
                events: self.events.clone(),
            }
            .spawn(&self.mic, max)
        }

        fn say(&self) {
            let chunk = (0..4_800).map(|k| 0.5 * (k as f32 * 0.13).sin()).collect();
            if let Some(card) = self.card.lock().unwrap().as_ref() {
                let _ = card.send(chunk);
            }
        }

        fn unplug(&self) {
            self.card.lock().unwrap().take();
        }

        fn payloads(&self, name: &str) -> Vec<serde_json::Value> {
            let events = self.events.events().into_iter();
            events.filter(|e| e.0 == name).map(|e| e.1).collect()
        }

        fn sent(&self) -> usize {
            self.air.sent.lock().unwrap().len()
        }

        fn reasons(&self) -> Vec<String> {
            self.payloads("voice_ended")
                .iter()
                .map(|p| p["reason"].as_str().unwrap_or_default().to_string())
                .collect()
        }
    }

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_voice_goes_out_only_during_the_transmission() {
        let b = Bench::new(false);
        b.say();
        wait("level", || !b.payloads("voice_level").is_empty());
        let tx = b.talk(None, VOICE_TX_MAX);
        b.say();
        wait("voice", || b.sent() == 4_800);
        tx.stop();
        b.say();
        wait("level", || b.payloads("voice_level").len() == 3);
        assert_eq!(b.sent(), 4_800);
        assert_eq!(b.reasons(), ["released"]);
    }

    #[test]
    fn a_new_press_follows_the_one_being_released() {
        let b = Bench::new(false);
        let first = b.talk(None, VOICE_TX_MAX);
        first.stop.store(true, Ordering::Relaxed);
        let second = b.talk(Some(first), VOICE_TX_MAX);
        wait("on air", || b.reasons().len() == 1);
        b.say();
        wait("voice", || b.sent() == 4_800);
        second.stop();
        assert_eq!(b.reasons(), ["released", "released"]);
    }

    #[test]
    fn ends_by_itself() {
        let b = Bench::new(false);
        let tx = b.talk(None, Duration::ZERO);
        wait("limit", || tx.is_finished());
        assert_eq!(b.reasons(), ["too_long"]);

        let b = Bench::new(false);
        let tx = b.talk(None, VOICE_TX_MAX);
        b.unplug();
        wait("microphone", || tx.is_finished());
        assert_eq!(b.reasons(), ["mic_lost"]);

        let b = Bench::new(true);
        let tx = b.talk(None, VOICE_TX_MAX);
        wait("failure", || tx.is_finished());
        assert_eq!(b.reasons(), ["failed"]);
    }
}

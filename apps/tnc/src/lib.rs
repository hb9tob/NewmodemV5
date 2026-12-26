//! TNC for Winlink programs: a station of the connected mode
//! (`docs/V5_CONNECTED_SPEC.md`) between a radio and the TCP ports of a host.

mod bridge;
pub mod config;
mod level;

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use io_audio::AudioBackend;
use v5_arq::station::{Config, Doing, End, LEVEL_WARNING_DBFS};
use v5_host::{HostInput, HostServer, Reply};
use v5_worker::link_worker::LINK_RING;
use v5_worker::{
    spawn_capture_pump, spawn_link_worker, AudioRing, LinkEvent, LinkRequest, SoundCard,
};
use v5_worker_base::{SharedWavSink, WavSink};

use bridge::{Bridge, Out};
use config::Settings;
use level::LevelMemory;

/// Input peak from which the sound card clips.
const CLIPPING: f32 = 0.99;
/// Shortest time between two warnings of the same kind.
const WARNING_EVERY: Duration = Duration::from_secs(10);

/// What the user interface is told.
#[derive(Clone, Debug)]
pub enum Update {
    /// The ports are open and the sound cards run.
    Ready,
    /// One line, with its time of day (UTC).
    Log(String),
    /// A Winlink program is connected to the control port.
    Host(bool),
    Link(LinkEvent),
}

enum Event {
    Host(HostInput),
    Link(LinkEvent),
    Abort,
    Quit,
}

/// A TNC not started yet.
pub struct Tnc {
    settings: Settings,
    level: LevelMemory,
    record: Option<PathBuf>,
    tx: Sender<Event>,
    events: Receiver<Event>,
}

/// Acts on a running TNC.
#[derive(Clone)]
pub struct Handle(Sender<Event>);

impl Handle {
    /// The transmitter is off when [`Tnc::run`] returns.
    pub fn stop(&self) {
        let _ = self.0.send(Event::Quit);
    }

    /// Ends the session or the call at once.
    pub fn abort(&self) {
        let _ = self.0.send(Event::Abort);
    }
}

/// Terminal lines and log file, each line with the time of day (UTC).
struct Log<'a>(Option<File>, &'a mut dyn FnMut(Update));

impl Log<'_> {
    fn line(&mut self, what: &str) {
        let t = SystemTime::now().duration_since(UNIX_EPOCH);
        let ms = t.unwrap_or_default().as_millis() % 86_400_000;
        let (s, ms) = (ms / 1000, ms % 1000);
        let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
        let line = format!("{h:02}:{m:02}:{s:02}.{ms:03} {what}");
        if let Some(f) = &mut self.0 {
            let _ = writeln!(f, "{line}");
        }
        (self.1)(Update::Log(line));
    }

    fn tell(&mut self, u: Update) {
        (self.1)(u);
    }
}

impl Tnc {
    /// `path`: file the settings come from; the level found by the last
    /// session is kept beside it. `record`: WAV file for the audio received.
    pub fn new(settings: Settings, path: &Path, record: Option<PathBuf>) -> (Self, Handle) {
        let (tx, events) = mpsc::channel();
        let handle = Handle(tx.clone());
        let level = LevelMemory::open(path, &settings);
        let tnc = Self {
            settings,
            level,
            record,
            tx,
            events,
        };
        (tnc, handle)
    }

    /// Runs until stopped, or until the sound fails.
    pub fn run(mut self, mut tell: impl FnMut(Update)) -> Result<(), String> {
        let s = &self.settings;
        let open = |p: &PathBuf| File::create(p).map_err(|e| format!("{}: {e}", p.display()));
        let mut log = Log(s.log.as_ref().map(open).transpose()?, &mut tell);
        let wav = match &self.record {
            Some(p) => Some(WavSink::create(p).map_err(|e| format!("{}: {e}", p.display()))?),
            None => None,
        };
        let wav: SharedWavSink = Arc::new(Mutex::new(wav));

        // The ports first: they fail when another modem runs.
        let to_loop = Mutex::new(self.tx.clone());
        let server = HostServer::open(s.address, s.port, move |i| {
            if let Ok(t) = to_loop.lock() {
                let _ = t.send(Event::Host(i));
            }
        })
        .map_err(|e| format!("ports {} and {}: {e}", s.port, s.port.saturating_add(1)))?;
        let ptt = s.open_ptt()?;
        let backend = AudioBackend::platform_default();
        let (capture, chunks) = io_audio::start_capture(backend, &s.input, true)?;
        let ring = Arc::new(AudioRing::new(LINK_RING));
        let pump = spawn_capture_pump(chunks, Arc::clone(&ring), Arc::clone(&wav));
        let station = Config {
            max_rate: s.rate()?,
            max_keydown_s: s.max_keydown_s,
            level_dbfs: self.level.start(),
            opening_s: s.opening_s,
        };
        let (requests, r) = mpsc::channel();
        let (output, buffer_ms) = (s.output.clone(), s.output_buffer_ms);
        let to_loop = self.tx.clone();
        let worker = spawn_link_worker(
            station,
            s.preemphasis,
            ring,
            move || SoundCard::open(&output, buffer_ms, ptt),
            r,
            move |e| {
                let _ = to_loop.send(Event::Link(e));
            },
        );
        log.line(&format!(
            "ready, {} for the control port, level {:+.1} dBFS",
            server.addrs()[0],
            station.level_dbfs
        ));
        log.tell(Update::Ready);

        let origin = Instant::now();
        let now = || origin.elapsed().as_millis() as u64;
        let mut bridge = Bridge::new();
        let mut host = false;
        let mut warned_low = false;
        let mut warned_clipping: Option<Instant> = None;
        let mut result = Ok(());
        loop {
            let wait = bridge.deadline().map_or(1000, |d| d.saturating_sub(now()));
            let out = match self.events.recv_timeout(Duration::from_millis(wait)) {
                Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => bridge.tick(now()),
                Ok(Event::Abort) => {
                    log.line("operator: abort");
                    vec![Out::Link(LinkRequest::Abort)]
                }
                Ok(Event::Host(i)) => {
                    let here = !matches!(i, HostInput::Gone);
                    if here != host {
                        host = here;
                        log.tell(Update::Host(host));
                    }
                    match &i {
                        HostInput::Command(line, _) => log.line(&format!("host: {line}")),
                        HostInput::Data(b) => log.line(&format!("host: {} bytes", b.len())),
                        HostInput::Gone => log.line("host: gone"),
                    }
                    bridge.host(now(), i)
                }
                Ok(Event::Link(e)) => {
                    match &e {
                        LinkEvent::Log(l) => log.line(l),
                        LinkEvent::Failed(why) => result = Err(why.clone()),
                        LinkEvent::Ended(why) => {
                            log.line(&format!("ended: {why:?}"));
                            if *why == End::TooLoud {
                                log.line(
                                    "too loud at the lowest level: lower the audio into the radio",
                                );
                            }
                        }
                        LinkEvent::Status(s) if s.up || s.doing == Doing::Idle => {
                            if let Err(e) = self.level.keep(s.level_dbfs) {
                                log.line(&e);
                            }
                            let low = s.level_dbfs <= LEVEL_WARNING_DBFS;
                            if low && !warned_low {
                                log.line(&format!(
                                    "level {:+.1} dBFS: lower the audio into the radio",
                                    s.level_dbfs
                                ));
                            }
                            warned_low = low;
                        }
                        LinkEvent::InputPeak(p) if *p >= CLIPPING => {
                            if warned_clipping.is_none_or(|t| t.elapsed() > WARNING_EVERY) {
                                warned_clipping = Some(Instant::now());
                                log.line("the input clips: lower the audio out of the radio");
                            }
                        }
                        _ => {}
                    }
                    log.tell(Update::Link(e.clone()));
                    bridge.link(now(), e)
                }
            };
            for o in out {
                match o {
                    Out::Reply(r) => {
                        if !matches!(r, Reply::Ok | Reply::Ptt(_) | Reply::Busy(_)) {
                            log.line(&format!("to host: {r}"));
                        }
                        server.reply(&r);
                    }
                    Out::Data(b) => {
                        log.line(&format!("to host: {} bytes", b.len()));
                        server.deliver(&b);
                    }
                    // The worker is gone only after it has said why.
                    Out::Link(r) => drop(requests.send(r)),
                }
            }
            if result.is_err() {
                break;
            }
        }

        // The transmitter first.
        worker.stop();
        capture.stop();
        pump.stop();
        if let Some(w) = wav.lock().map_err(|e| e.to_string())?.take() {
            w.finalize().map_err(|e| e.to_string())?;
        }
        log.line("stopped");
        result
    }
}

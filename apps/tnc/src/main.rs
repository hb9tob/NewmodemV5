//! `v5-tnc`: connected mode of NewModem V5 for Winlink programs
//! (`docs/V5_CONNECTED_SPEC.md`), without a user interface.

mod bridge;
mod config;

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use io_audio::{devices, AudioBackend};
use v5_arq::station::Config;
use v5_host::{HostInput, HostServer, Reply};
use v5_worker::link_worker::LINK_RING;
use v5_worker::{spawn_capture_pump, spawn_link_worker, AudioRing, LinkEvent, SoundCard};
use v5_worker_base::{SharedWavSink, WavSink};

use bridge::{Bridge, Out};
use config::Settings;

#[derive(Parser)]
#[command(version, about = "NewModem V5 TNC for Winlink programs")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a station.
    Run {
        /// Settings of the station.
        config: PathBuf,
        /// Write the audio received to this WAV file.
        #[arg(long, value_name = "FILE")]
        record: Option<PathBuf>,
    },
    /// List the sound cards and the serial ports.
    Devices,
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Cmd::Run { config, record } => {
            Settings::read(&config).and_then(|s| run(&s, record.as_deref()))
        }
        Cmd::Devices => list_devices(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn list_devices() -> Result<(), String> {
    let cards = [
        ("input", devices::list_input_devices()),
        ("output", devices::list_output_devices()),
    ];
    for (kind, list) in cards {
        for d in list.map_err(|e| e.to_string())? {
            let note = if d.supports_48k { "" } else { "  (no 48 kHz)" };
            println!("{kind:7} {}{note}", d.name);
        }
    }
    for p in v5_worker_base::ptt::list_ports() {
        println!("serial  {p}");
    }
    Ok(())
}

/// Terminal and log file, each line with the time of day (UTC).
struct Log(Option<File>);

impl Log {
    fn line(&mut self, what: &str) {
        let t = SystemTime::now().duration_since(UNIX_EPOCH);
        let ms = t.unwrap_or_default().as_millis() % 86_400_000;
        let (s, ms) = (ms / 1000, ms % 1000);
        let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
        let line = format!("{h:02}:{m:02}:{s:02}.{ms:03} {what}");
        eprintln!("{line}");
        if let Some(f) = &mut self.0 {
            let _ = writeln!(f, "{line}");
        }
    }
}

enum Event {
    Host(HostInput),
    Link(LinkEvent),
    Quit,
}

fn run(s: &Settings, record: Option<&Path>) -> Result<(), String> {
    let open = |p: &PathBuf| File::create(p).map_err(|e| format!("{}: {e}", p.display()));
    let mut log = Log(s.log.as_ref().map(open).transpose()?);
    let wav = match record {
        Some(p) => Some(WavSink::create(p).map_err(|e| format!("{}: {e}", p.display()))?),
        None => None,
    };
    let wav: SharedWavSink = Arc::new(Mutex::new(wav));

    let (tx, events) = mpsc::channel();
    let quit = tx.clone();
    ctrlc::set_handler(move || {
        let _ = quit.send(Event::Quit);
    })
    .map_err(|e| e.to_string())?;

    let backend = AudioBackend::platform_default();
    let (capture, chunks) = io_audio::start_capture(backend, &s.input, true)?;
    let ring = Arc::new(AudioRing::new(LINK_RING));
    let pump = spawn_capture_pump(chunks, Arc::clone(&ring), Arc::clone(&wav));
    let station = Config {
        max_rate: s.rate()?,
        max_keydown_s: s.max_keydown_s,
        level_dbfs: s.level_dbfs,
    };
    let (requests, r) = mpsc::channel();
    let (output, buffer_ms, ptt) = (s.output.clone(), s.output_buffer_ms, s.open_ptt()?);
    let to_loop = tx.clone();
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
    let to_loop = Mutex::new(tx);
    let server = HostServer::open(s.address, s.port, move |i| {
        if let Ok(t) = to_loop.lock() {
            let _ = t.send(Event::Host(i));
        }
    })
    .map_err(|e| format!("ports {} and {}: {e}", s.port, s.port.saturating_add(1)))?;
    log.line(&format!(
        "ready, {} for the control port",
        server.addrs()[0]
    ));

    let origin = Instant::now();
    let now = || origin.elapsed().as_millis() as u64;
    let mut bridge = Bridge::new();
    let mut result = Ok(());
    loop {
        let wait = bridge.deadline().map_or(1000, |d| d.saturating_sub(now()));
        let out = match events.recv_timeout(Duration::from_millis(wait)) {
            Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => bridge.tick(now()),
            Ok(Event::Host(i)) => {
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
                    LinkEvent::Ended(why) => log.line(&format!("ended: {why:?}")),
                    _ => {}
                }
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

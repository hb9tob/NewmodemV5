//! `v5-modem rx`: the streaming receiver over a WAV or a live sound card.
//! Files go to `--out`; every event is also appended to
//! `<out>/events.jsonl` (one JSON object per line, `t_wall` = Unix time).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::{ArgGroup, Args};
use v5_phy::{ChannelFamily, Profile};
use v5_worker::{spawn_capture_pump, spawn_rx_worker, AudioRing, RxConfig, RxEngine, RxEvent};
use v5_worker_base::{EventSink, SharedWavSink, WavSink};

use crate::common::{
    interrupt_flag, profile_by_name, read_wav, AudioArgs, CliResult, FamilyArgs, FS,
};

/// Chunk the WAV input is fed in (ms), as a sound card would deliver it.
const CHUNK_MS: u32 = 20;
/// Poll period of the live worker when no window is ready.
const POLL: Duration = Duration::from_millis(20);

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("src").required(true).args(["input", "device"])))]
pub struct RxArgs {
    /// Read this WAV (48 kHz; first channel if stereo).
    #[arg(long = "in", value_name = "WAV")]
    input: Option<PathBuf>,
    /// Capture this sound card (`v5-modem devices`). Runs until Ctrl-C or
    /// --duration.
    #[arg(long, value_name = "DEV")]
    device: Option<String>,
    /// Directory for the received files and events.jsonl.
    #[arg(long, value_name = "DIR")]
    out: PathBuf,
    #[command(flatten)]
    family: FamilyArgs,
    /// Profiles searched, comma-separated [default: every profile of the
    /// family].
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    profiles: Vec<String>,
    /// QO-100 RX audio shift (Hz, spec section 1): a signal sent at audio
    /// frequency f is expected at f + shift (SDR receiver tuned lower).
    /// 0 for a transceiver's audio.
    #[arg(
        long,
        value_name = "HZ",
        default_value_t = 0.0,
        allow_negative_numbers = true
    )]
    rx_audio_shift_hz: f64,
    /// With --in: feed the WAV at the real-time pace through the threaded
    /// worker, as a live capture. Without it the WAV is decoded as fast as
    /// the CPU goes.
    #[arg(long, conflicts_with = "device")]
    realtime: bool,
    /// With --device: record the capture into this WAV.
    #[arg(long, value_name = "WAV", conflicts_with = "input")]
    capture: Option<PathBuf>,
    /// With --device: stop after this many seconds.
    #[arg(long, value_name = "S", conflicts_with = "input")]
    duration: Option<f64>,
    /// Print the events as JSON lines on stdout instead of text.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    audio: AudioArgs,
}

pub fn run(a: RxArgs) -> CliResult {
    std::fs::create_dir_all(&a.out).map_err(|e| format!("{}: {e}", a.out.display()))?;
    let family = a.family.family();
    let profiles: Vec<&'static Profile> = if a.profiles.is_empty() {
        family.profiles.iter().collect()
    } else {
        a.profiles
            .iter()
            .map(|n| profile_by_name(family, n))
            .collect::<CliResult<_>>()?
    };
    let cfg = RxConfig {
        profiles,
        out_dir: Some(a.out.clone()),
        audio_shift_hz: a.rx_audio_shift_hz,
    };
    let log_path = a.out.join("events.jsonl");
    let log = File::options()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("{}: {e}", log_path.display()))?;
    let console = Arc::new(RxConsole {
        family,
        json: a.json,
        log: Mutex::new(BufWriter::new(log)),
        files: Mutex::new(0),
        progress: Mutex::new(None),
    });
    let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
    let stop = interrupt_flag()?;

    if let Some(path) = &a.input {
        let x = read_wav(path)?;
        let chunk = (FS * CHUNK_MS / 1000) as usize;
        if a.realtime {
            let worker = spawn_rx_worker(cfg, Arc::clone(&ring), console.clone(), POLL);
            let t0 = Instant::now();
            for (k, c) in x.chunks(chunk).enumerate() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let due = Duration::from_millis((k as u64 + 1) * CHUNK_MS as u64);
                if let Some(wait) = due.checked_sub(t0.elapsed()) {
                    std::thread::sleep(wait);
                }
                ring.push(c);
            }
            worker.stop();
        } else {
            let mut engine = RxEngine::new(cfg, Arc::clone(&ring));
            for c in x.chunks(chunk) {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                ring.push(c);
                while let Some(ev) = engine.step() {
                    ev.iter().for_each(|e| e.emit(console.as_ref()));
                }
            }
            engine
                .finish()
                .iter()
                .for_each(|e| e.emit(console.as_ref()));
        }
    } else {
        let device = a.device.clone().expect("clap group");
        let (capture, chunks) =
            io_audio::start_capture(a.audio.backend(), &device, a.audio.allow_sound_server)?;
        let wav: SharedWavSink = Arc::new(Mutex::new(match &a.capture {
            Some(p) => Some(WavSink::create(p).map_err(|e| format!("{}: {e}", p.display()))?),
            None => None,
        }));
        let pump = spawn_capture_pump(chunks, Arc::clone(&ring), Arc::clone(&wav));
        let worker = spawn_rx_worker(cfg, Arc::clone(&ring), console.clone(), POLL);
        eprintln!("RX on '{device}', Ctrl-C to stop");
        let t0 = Instant::now();
        while !stop.load(Ordering::Relaxed)
            && a.duration.is_none_or(|d| t0.elapsed().as_secs_f64() < d)
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        capture.stop();
        pump.stop();
        worker.stop();
        let recording = wav.lock().unwrap().take();
        if let Some(w) = recording {
            let (p, n) = w.finalize().map_err(|e| e.to_string())?;
            eprintln!("capture: {} ({:.1} s)", p.display(), n as f64 / FS as f64);
        }
    }
    console
        .log
        .lock()
        .unwrap()
        .flush()
        .map_err(|e| e.to_string())?;
    eprintln!(
        "{} file(s) in {}",
        console.files.lock().unwrap(),
        a.out.display()
    );
    Ok(())
}

/// Prints the RX events and appends them to events.jsonl.
struct RxConsole {
    /// Family that resolves the profile_index of the events.
    family: &'static ChannelFamily,
    json: bool,
    log: Mutex<BufWriter<File>>,
    files: Mutex<u32>,
    /// Last progress line, printed once per analysis window.
    progress: Mutex<Option<String>>,
}

impl EventSink for RxConsole {
    fn emit_json(&self, _name: &str, payload: serde_json::Value) {
        let t_wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let mut line = payload.clone();
        line["t_wall"] = t_wall.into();
        if let Ok(mut f) = self.log.lock() {
            let _ = writeln!(f, "{line}");
        }
        let Some(ev) = RxEvent::from_json(&payload) else {
            return;
        };
        match ev {
            RxEvent::FileComplete { .. } => *self.files.lock().unwrap() += 1,
            // Display data for the GUI, too large for a terminal.
            RxEvent::Scope { .. } => return,
            _ => {}
        }
        if self.json {
            println!("{line}");
            return;
        }
        match ev {
            RxEvent::Progress { .. } => *self.progress.lock().unwrap() = describe(self.family, &ev),
            RxEvent::Stats { .. } => {
                if let Some(p) = self.progress.lock().unwrap().take() {
                    println!("{p}");
                }
            }
            _ => {
                if let Some(p) = self.progress.lock().unwrap().take() {
                    println!("{p}");
                }
                if let Some(text) = describe(self.family, &ev) {
                    println!("{text}");
                }
            }
        }
    }
}

/// One line per event worth reading; `None` for the per-window ones.
fn describe(family: &ChannelFamily, ev: &RxEvent) -> Option<String> {
    Some(match ev {
        RxEvent::SignalDetected { profile, at_s } => format!("[{at_s:8.2}] signal {profile}"),
        RxEvent::MetaRecovered {
            session_id,
            file_size,
            k,
            profile_index,
            at_s,
        } => {
            let p = family.profile(*profile_index).map_or("?", |p| p.name);
            format!("[{at_s:8.2}] session {session_id:08x} {p}: {file_size} bytes, K={k}")
        }
        RxEvent::Progress {
            session,
            unique_esi,
            k,
            at_s,
        } => format!(
            "[{at_s:8.2}] session {session:04x}: {unique_esi}/{} codewords",
            k.map_or("?".into(), |k| k.to_string())
        ),
        RxEvent::FileComplete {
            path,
            callsign,
            bytes,
            at_s,
            ..
        } => format!("[{at_s:8.2}] FILE {path} ({bytes} bytes, from {callsign})"),
        RxEvent::BurstEnd {
            session,
            reason,
            complete,
            unique_esi,
            k,
            at_s,
        } => format!(
            "[{at_s:8.2}] end {session:04x} ({reason:?}): {unique_esi}/{} {}",
            k.map_or("?".into(), |k| k.to_string()),
            if *complete { "complete" } else { "incomplete" }
        ),
        RxEvent::SignalLost {
            session,
            profile,
            last_end_s,
            at_s,
        } => format!(
            "[{at_s:8.2}] LOST {session:04x} {profile}: last superframe ended at {last_end_s:.2} s"
        ),
        RxEvent::Backlog { dropped_ms, at_s } => {
            format!("[{at_s:8.2}] BACKLOG {dropped_ms:.0} ms of audio lost")
        }
        RxEvent::SessionRestored {
            session,
            esis,
            at_s,
            ..
        } => format!(
            "[{at_s:8.2}] session {session:04x}: {} blocks received before",
            esis.len()
        ),
        RxEvent::CwDecoded { .. }
        | RxEvent::Scope { .. }
        | RxEvent::Superframe { .. }
        | RxEvent::Stats { .. } => return None,
    })
}

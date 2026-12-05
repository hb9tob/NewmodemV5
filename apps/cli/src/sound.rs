//! `v5-modem sound`: the channel sounder of `v5-worker-base`.
//!
//! The TX station runs `sound tx` (probe on the air or into a WAV, plus
//! schedule.json); the RX station records and runs `sound rx`, which
//! writes signature.json and proposes the TX level (sweet spot - 2 dB).
//! Both sides use the standard schedule, so the RX side can regenerate it
//! when schedule.json did not travel.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::{ArgGroup, Args, Subcommand};
use v5_worker_base::sounder::{
    analyze_capture, build_probe_schedule, proposed_tx_level_dbfs, standard_request,
    ChannelSignature, ProbeSchedule, SoundingMetadata,
};
use v5_worker_base::{run_playback, SharedWavSink, WavSink};

use crate::common::{
    interrupt_flag, read_wav, write_wav, AudioArgs, CliResult, PttArgs, TxConsole, FS,
};

/// Sync-chirp detection threshold (peak over RMS) of the analyser.
const SYNC_THRESHOLD: f32 = 6.0;

#[derive(Subcommand, Debug)]
pub enum SoundCmd {
    /// TX station: write probe.wav and schedule.json, and play the probe
    /// on a sound card with --device.
    Tx(SoundTxArgs),
    /// RX station: analyse a capture of the probe (WAV or live sound card).
    Rx(Box<SoundRxArgs>),
}

#[derive(Args, Debug)]
pub struct SoundTxArgs {
    /// Directory for probe.wav and schedule.json.
    #[arg(long, value_name = "DIR")]
    out: PathBuf,
    /// Play the probe on this sound card.
    #[arg(long, value_name = "DEV")]
    device: Option<String>,
    #[command(flatten)]
    ptt: PttArgs,
    #[command(flatten)]
    audio: AudioArgs,
}

/// What the RX station knows of the sounded link. Every field is optional:
/// the TX station does not know its receivers, and the RX station does not
/// necessarily know the sender.
#[derive(Args, Debug)]
pub struct LinkArgs {
    /// Callsign of the TX station, if known.
    #[arg(long, default_value = "")]
    tx_call: String,
    /// Callsign of the RX station.
    #[arg(long, default_value = "")]
    rx_call: String,
    /// Repeater or channel of the link (e.g. HB9MM, Simplex).
    #[arg(long, default_value = "")]
    relay: String,
    /// Transceiver of the TX station, if known.
    #[arg(long, default_value = "")]
    tx_rig: String,
    /// Transceiver of the RX station.
    #[arg(long, default_value = "")]
    rx_rig: String,
    /// Maidenhead locator of the TX station, if known.
    #[arg(long, default_value = "")]
    tx_locator: String,
    /// Mode of the link (e.g. "NBFM 5 kHz").
    #[arg(long, default_value = "")]
    mode: String,
    /// Free text stored with the signature.
    #[arg(long, default_value = "")]
    notes: String,
}

impl LinkArgs {
    fn metadata(&self) -> SoundingMetadata {
        SoundingMetadata {
            tx_callsign: self.tx_call.trim().to_uppercase(),
            rx_callsign: self.rx_call.trim().to_uppercase(),
            relay: self.relay.trim().to_string(),
            tx_rig: self.tx_rig.trim().to_string(),
            rx_rig: self.rx_rig.trim().to_string(),
            tx_locator: self.tx_locator.trim().to_string(),
            mode: self.mode.trim().to_string(),
            notes: self.notes.trim().to_string(),
            ts_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
        }
    }
}

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("src").required(true).args(["input", "device"])))]
pub struct SoundRxArgs {
    /// Capture of the probe (48 kHz WAV).
    #[arg(long = "in", value_name = "WAV")]
    input: Option<PathBuf>,
    /// Record this sound card for --duration seconds, then analyse.
    #[arg(long, value_name = "DEV", requires = "duration")]
    device: Option<String>,
    /// With --device: recording length (s); start before the TX station.
    #[arg(long, value_name = "S")]
    duration: Option<f64>,
    /// schedule.json of the TX station [default: the standard schedule].
    #[arg(long, value_name = "FILE")]
    schedule: Option<PathBuf>,
    /// Directory for signature.json (and capture.wav with --device).
    #[arg(long, value_name = "DIR")]
    out: PathBuf,
    #[command(flatten)]
    link: LinkArgs,
    #[command(flatten)]
    audio: AudioArgs,
}

pub fn run(cmd: SoundCmd) -> CliResult {
    match cmd {
        SoundCmd::Tx(a) => tx(a),
        SoundCmd::Rx(a) => rx(*a),
    }
}

fn mkdir(dir: &Path) -> CliResult {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
}

fn tx(a: SoundTxArgs) -> CliResult {
    mkdir(&a.out)?;
    let (audio, schedule) = build_probe_schedule(&standard_request(SoundingMetadata::default()));
    let probe = a.out.join("probe.wav");
    write_wav(&probe, &audio)?;
    let sched = a.out.join("schedule.json");
    let json = serde_json::to_string_pretty(&schedule).map_err(|e| e.to_string())?;
    std::fs::write(&sched, json).map_err(|e| format!("{}: {e}", sched.display()))?;
    let duration_s = audio.len() as f64 / FS as f64;
    eprintln!(
        "{} ({duration_s:.0} s), {}",
        probe.display(),
        sched.display()
    );
    let Some(device) = a.device else {
        if a.ptt.ptt.is_some() {
            return Err("--ptt needs --device".into());
        }
        return Ok(());
    };
    let stop = interrupt_flag()?;
    let console = Arc::new(TxConsole::default());
    let ptt = a.ptt.open()?;
    let sink = io_audio::make_sink(a.audio.backend(), &device, a.audio.allow_sound_server);
    let flag = Arc::new(AtomicBool::new(false));
    let f = Arc::clone(&flag);
    let c = console.clone();
    let player = std::thread::spawn(move || {
        run_playback(
            &device,
            audio,
            0,
            duration_s,
            String::new(),
            false,
            sink,
            f,
            ptt,
            c,
        )
    });
    while !console.done.load(Ordering::Relaxed) {
        if stop.load(Ordering::Relaxed) {
            flag.store(true, Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = player.join();
    let error = console.error.lock().unwrap().take();
    error.map_or(Ok(()), Err)
}

fn rx(a: SoundRxArgs) -> CliResult {
    let metadata = a.link.metadata();
    mkdir(&a.out)?;
    let schedule: ProbeSchedule = match &a.schedule {
        Some(p) => {
            let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?
        }
        None => build_probe_schedule(&standard_request(SoundingMetadata::default())).1,
    };
    let capture = match (&a.input, &a.device) {
        (Some(p), _) => read_wav(p)?,
        (None, Some(dev)) => record(dev, a.duration.expect("clap requires"), &a)?,
        (None, None) => unreachable!("clap group"),
    };
    let family = standard_request(SoundingMetadata::default()).channel_family;
    let sig = analyze_capture(&capture, &schedule, family, metadata, SYNC_THRESHOLD)
        .map_err(|e| e.to_string())?;
    let path = a.out.join("signature.json");
    let json = serde_json::to_string_pretty(&sig).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("{}: {e}", path.display()))?;
    print!("{}", summary(&sig));
    eprintln!("{}", path.display());
    Ok(())
}

/// Record `dev` for `seconds` into memory and into `<out>/capture.wav`.
fn record(dev: &str, seconds: f64, a: &SoundRxArgs) -> CliResult<Vec<f32>> {
    let stop = interrupt_flag()?;
    let (handle, chunks) =
        io_audio::start_capture(a.audio.backend(), dev, a.audio.allow_sound_server)?;
    let path = a.out.join("capture.wav");
    let wav: SharedWavSink = Arc::new(Mutex::new(Some(
        WavSink::create(&path).map_err(|e| format!("{}: {e}", path.display()))?,
    )));
    let mut out = Vec::new();
    let t0 = Instant::now();
    eprintln!("recording '{dev}' for {seconds:.0} s");
    while t0.elapsed().as_secs_f64() < seconds && !stop.load(Ordering::Relaxed) {
        if let Ok(c) = chunks.recv_timeout(Duration::from_millis(100)) {
            if let Some(w) = wav.lock().unwrap().as_mut() {
                w.write_chunk(&c);
            }
            out.extend(c);
        }
    }
    handle.stop();
    if let Some(w) = wav.lock().unwrap().take() {
        w.finalize().map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Headline numbers and the TX level proposal.
fn summary(sig: &ChannelSignature) -> String {
    let d = &sig.derived;
    let m = &sig.metadata;
    let known = |v: &str| {
        if v.is_empty() {
            "?".to_string()
        } else {
            v.to_string()
        }
    };
    let mut s = format!(
        "link       {} -> {} via {} (TX {}, RX {})\n",
        known(&m.tx_callsign),
        known(&m.rx_callsign),
        known(&m.relay),
        known(&m.tx_rig),
        known(&m.rx_rig)
    );
    s += &format!("SNR        {:.1} dB\n", d.snr_est_db);
    s += &format!(
        "-3 dB band {:.0} - {:.0} Hz\n",
        d.bw_3db_hz.0, d.bw_3db_hz.1
    );
    s += &format!("P1dB       {:.1} dBFS\n", d.p1db_dbfs);
    s += &format!("sweet spot {:.1} dBFS\n", d.sweet_spot_dbfs);
    if !sig.verdict.message.is_empty() {
        s += &format!("verdict    {}\n", sig.verdict.message);
    }
    match proposed_tx_level_dbfs(sig) {
        Some(l) => s += &format!("TX level   {l:.1} dBFS (tx --level-dbfs {l:.1})\n"),
        None => s += "TX level   no proposal (no level sweep in the capture)\n",
    }
    s
}

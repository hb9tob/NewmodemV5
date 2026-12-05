//! Options and helpers shared by the subcommands: sound card, PTT, WAV
//! files, profile names, console event sink.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use clap::{Args, ValueEnum};
use io_audio::AudioBackend;
use v5_phy::{FastRate, Profile, FAST_RATES};
use v5_worker_base::ptt::{PttConfig, PttController, SharedPtt};
use v5_worker_base::EventSink;

pub type CliResult<T = ()> = Result<T, String>;

/// Audio rate of every file and device (Hz).
pub const FS: u32 = v5_dsp::types::AUDIO_RATE;

/// Sound-card backend.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Backend {
    /// cpal (WASAPI, CoreAudio, ALSA through cpal).
    Cpal,
    /// Direct ALSA hw/plughw access (Linux).
    Alsa,
}

/// Sound-card options.
#[derive(Args, Clone, Debug)]
pub struct AudioArgs {
    /// Sound-card backend [default: alsa on Linux, cpal elsewhere].
    #[arg(long, value_enum)]
    pub backend: Option<Backend>,
    /// With the alsa backend, let the `default`/`pulse`/`pipewire` aliases
    /// go through the sound server.
    #[arg(long)]
    pub allow_sound_server: bool,
}

impl AudioArgs {
    pub fn backend(&self) -> AudioBackend {
        match self.backend {
            None => AudioBackend::platform_default(),
            Some(Backend::Cpal) => AudioBackend::Cpal,
            Some(Backend::Alsa) => AudioBackend::from_setting("alsa"),
        }
    }
}

/// Serial line that keys the transmitter.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum PttLine {
    Rts,
    Dtr,
    Both,
}

/// PTT options (serial RTS/DTR). Without `--ptt` the transmitter must key
/// itself (VOX): the burst lead-in opens it.
#[derive(Args, Clone, Debug)]
pub struct PttArgs {
    /// Serial port driving the PTT (COM3, /dev/ttyUSB0).
    #[arg(long, value_name = "PORT")]
    pub ptt: Option<String>,
    /// Line(s) asserted for TX.
    #[arg(long, value_enum, default_value = "rts", requires = "ptt")]
    pub ptt_line: PttLine,
    /// TX is the low level of the line (inverted interface).
    #[arg(long, requires = "ptt")]
    pub ptt_active_low: bool,
}

impl PttArgs {
    pub fn open(&self) -> CliResult<SharedPtt> {
        let Some(port) = &self.ptt else {
            return Ok(Arc::new(Mutex::new(None)));
        };
        let high = !self.ptt_active_low;
        let cfg = PttConfig {
            port: port.clone(),
            use_rts: matches!(self.ptt_line, PttLine::Rts | PttLine::Both),
            use_dtr: matches!(self.ptt_line, PttLine::Dtr | PttLine::Both),
            rts_tx_high: high,
            dtr_tx_high: high,
        };
        Ok(Arc::new(Mutex::new(Some(PttController::open(cfg)?))))
    }
}

/// Fast rate option (spec section 2.1), shared by `tx`, `rx` and
/// `profiles`.
#[derive(Args, Clone, Debug)]
pub struct RateArgs {
    /// Symbol rate of HIGH and the faster profiles, in Bd: 1500, 1714.29,
    /// 1846.15, 2000, 2181.82, 2400 or 2666.67. Not sent on air: the other
    /// station must use the same rate.
    #[arg(long, value_name = "BD", default_value = "2000", value_parser = parse_fast_rate)]
    pub rate: &'static FastRate,
}

/// The fast rate within 0.5 Bd of `s` (Bd).
pub fn parse_fast_rate(s: &str) -> CliResult<&'static FastRate> {
    let bd: f64 = s
        .trim()
        .parse()
        .map_err(|_| format!("'{s}' is not a symbol rate in Bd"))?;
    FAST_RATES
        .iter()
        .find(|f| (f.symbol_rate() - bd).abs() < 0.5)
        .ok_or_else(|| format!("no fast rate at {s} Bd (one of {})", rate_list()))
}

/// The fast rates, as `--rate` accepts them.
pub fn rate_list() -> String {
    let rates: Vec<String> = FAST_RATES.iter().map(|f| bd(f.symbol_rate())).collect();
    rates.join(", ")
}

/// A symbol rate for display: integer when it is one, else 2 decimals.
pub fn bd(rs: f64) -> String {
    if rs.fract() == 0.0 {
        format!("{rs:.0}")
    } else {
        format!("{rs:.2}")
    }
}

/// Profile by name, case-insensitive, at fast rate `rate`.
pub fn profile_by_name(rate: &FastRate, name: &str) -> CliResult<&'static Profile> {
    rate.profile_by_name(name).ok_or_else(|| {
        let names: Vec<&str> = rate.profiles().iter().map(|p| p.name).collect();
        format!("unknown profile '{name}' (one of {})", names.join(", "))
    })
}

/// Read a 48 kHz WAV as mono f32 (first channel of a multichannel file).
pub fn read_wav(path: &Path) -> CliResult<Vec<f32>> {
    let mut r = hound::WavReader::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let spec = r.spec();
    if spec.sample_rate != FS {
        return Err(format!(
            "{}: {} Hz, the modem needs {FS} Hz",
            path.display(),
            spec.sample_rate
        ));
    }
    let ch = spec.channels.max(1) as usize;
    let all: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().collect::<Result<_, _>>(),
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()
        }
    }
    .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(all.into_iter().step_by(ch).collect())
}

/// Write mono f32 samples as a 48 kHz 16-bit WAV.
pub fn write_wav(path: &Path, samples: &[f32]) -> CliResult {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: FS,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let err = |e: hound::Error| format!("{}: {e}", path.display());
    let mut w = hound::WavWriter::create(path, spec).map_err(err)?;
    for &s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)
            .map_err(err)?;
    }
    w.finalize().map_err(err)
}

/// Set on Ctrl-C; the long-running subcommands poll it.
pub fn interrupt_flag() -> CliResult<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    let f = Arc::clone(&flag);
    ctrlc::set_handler(move || f.store(true, Ordering::Relaxed))
        .map_err(|e| format!("Ctrl-C handler: {e}"))?;
    Ok(flag)
}

/// Prints the TX events on stderr and records whether the TX ended.
#[derive(Default)]
pub struct TxConsole {
    pub done: AtomicBool,
    pub error: Mutex<Option<String>>,
}

impl EventSink for TxConsole {
    fn emit_json(&self, name: &str, p: serde_json::Value) {
        match name {
            "tx_plan" => eprintln!(
                "TX {} : {} codewords, {:.1} s",
                p["mode"].as_str().unwrap_or("?"),
                p["total_blocks"],
                p["duration_s"].as_f64().unwrap_or(0.0)
            ),
            "tx_progress" => eprint!(
                "\r{:.1} / {:.1} s",
                p["elapsed_s"].as_f64().unwrap_or(0.0),
                p["duration_s"].as_f64().unwrap_or(0.0)
            ),
            "tx_complete" => {
                eprintln!(
                    "\nTX {} after {:.1} s",
                    if p["stopped_early"].as_bool() == Some(true) {
                        "stopped"
                    } else {
                        "complete"
                    },
                    p["duration_s"].as_f64().unwrap_or(0.0)
                );
                self.done.store(true, Ordering::Relaxed);
            }
            "tx_error" => {
                *self.error.lock().unwrap() = p["message"].as_str().map(str::to_string);
                self.done.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

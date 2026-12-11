//! `v5-modem tx`: one file -> one burst.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use clap::{ArgGroup, Args, ValueEnum};
use v5_framing::app_header::mime;
use v5_framing::raptorq_codec::REPAIR_PCT_DEFAULT;
use v5_link::{BurstSize, LinkTxOptions};
use v5_phy::TxOptions;
use v5_worker::{render, spawn_tx_worker, TxOutput, TxRequest};

use crate::common::{
    interrupt_flag, profile_by_name, write_wav, AudioArgs, CliResult, FamilyArgs, PttArgs,
    TxConsole,
};

/// Content type carried in the AppHeader.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Mime {
    Binary,
    Text,
    Avif,
    Jpeg,
    Png,
    Zstd,
}

impl Mime {
    fn code(self) -> u8 {
        match self {
            Mime::Binary => mime::BINARY,
            Mime::Text => mime::TEXT,
            Mime::Avif => mime::IMAGE_AVIF,
            Mime::Jpeg => mime::IMAGE_JPEG,
            Mime::Png => mime::IMAGE_PNG,
            Mime::Zstd => mime::ZSTD,
        }
    }

    fn from_extension(path: &std::path::Path) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "txt" => Mime::Text,
            "avif" => Mime::Avif,
            "jpg" | "jpeg" => Mime::Jpeg,
            "png" => Mime::Png,
            "zst" => Mime::Zstd,
            _ => Mime::Binary,
        }
    }
}

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("dest").required(true).args(["out", "device"])))]
pub struct TxArgs {
    #[command(flatten)]
    family: FamilyArgs,
    /// Profile name in the family's table (see `v5-modem profiles`).
    #[arg(long, value_name = "P")]
    profile: String,
    /// Peak output level in dBFS (<= 0). See `sound rx` for a proposal.
    #[arg(long, value_name = "X", allow_hyphen_values = true)]
    level_dbfs: f32,
    /// File to send.
    #[arg(long = "in", value_name = "FILE")]
    input: PathBuf,
    /// Write the burst into this WAV (48 kHz, 16 bit, mono).
    #[arg(long, value_name = "WAV")]
    out: Option<PathBuf>,
    /// Play the burst on this sound card (`v5-modem devices`).
    #[arg(long, value_name = "DEV")]
    device: Option<String>,
    /// Callsign carried in the payload envelope.
    #[arg(long, default_value = "")]
    callsign: String,
    /// Filename carried in the envelope [default: name of --in].
    #[arg(long)]
    filename: Option<String>,
    /// Content type [default: from the extension of --in].
    #[arg(long, value_enum)]
    mime: Option<Mime>,
    /// RaptorQ repair packets, percent of K.
    #[arg(long, default_value_t = REPAIR_PCT_DEFAULT)]
    repair: u32,
    /// ESI of the first packet (continue a session with fresh packets).
    #[arg(long, default_value_t = 0)]
    first_esi: u32,
    /// Apply the +6 dB/octave pre-emphasis (FM transceiver without the PM
    /// slope). The peak stays at --level-dbfs.
    #[arg(long)]
    preemphasis: bool,
    /// With --device: also write the played audio into this WAV.
    #[arg(long, value_name = "WAV", conflicts_with = "out")]
    save_wav: Option<PathBuf>,
    #[command(flatten)]
    ptt: PttArgs,
    #[command(flatten)]
    audio: AudioArgs,
}

pub fn run(a: TxArgs) -> CliResult {
    if a.level_dbfs > 0.0 {
        return Err(format!("--level-dbfs {} is above full scale", a.level_dbfs));
    }
    let profile = profile_by_name(a.family.family(), &a.profile)?;
    let payload = std::fs::read(&a.input).map_err(|e| format!("{}: {e}", a.input.display()))?;
    let filename = a.filename.clone().unwrap_or_else(|| {
        a.input
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let req = TxRequest {
        profile: *profile,
        payload,
        link: LinkTxOptions {
            phy: TxOptions {
                level_dbfs: a.level_dbfs,
            },
            filename,
            callsign: a.callsign.clone(),
            mime_type: a.mime.unwrap_or(Mime::from_extension(&a.input)).code(),
            size: BurstSize::Repair(a.repair),
            first_esi: a.first_esi,
        },
    };
    if let Some(out) = &a.out {
        if a.ptt.ptt.is_some() {
            return Err("--ptt needs --device".into());
        }
        let mut burst = render(&req).map_err(|e| e.to_string())?;
        if a.preemphasis {
            v5_worker_base::apply_preemphasis(&mut burst.samples);
        }
        write_wav(out, &burst.samples)?;
        eprintln!(
            "{}: {} K={} codewords={} {:.1} s",
            out.display(),
            profile.name,
            burst.k,
            burst.packets,
            burst.duration_s
        );
        return Ok(());
    }
    let device = a.device.clone().expect("clap group");
    let stop = interrupt_flag()?;
    let console = Arc::new(TxConsole::default());
    let handle = spawn_tx_worker(
        req,
        TxOutput {
            device,
            backend: a.audio.backend(),
            allow_sound_server: a.audio.allow_sound_server,
            preemphasis: a.preemphasis,
            wav_path: a
                .save_wav
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        },
        a.ptt.open()?,
        console.clone(),
    );
    while !console.done.load(Ordering::Relaxed) {
        if stop.load(Ordering::Relaxed) {
            handle.stop.store(true, Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    handle.stop();
    let error = console.error.lock().unwrap().take();
    error.map_or(Ok(()), Err)
}

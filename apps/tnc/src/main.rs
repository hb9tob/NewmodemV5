//! `v5-tnc`: connected mode of NewModem V5 for Winlink programs
//! (`docs/V5_CONNECTED_SPEC.md`), without a user interface.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use io_audio::devices;
use v5_tnc::config::Settings;
use v5_tnc::{Tnc, Update};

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
        Cmd::Run { config, record } => run(&config, record),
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

fn run(config: &Path, record: Option<PathBuf>) -> Result<(), String> {
    let (tnc, handle) = Tnc::new(Settings::read(config)?, config, record);
    ctrlc::set_handler(move || handle.stop()).map_err(|e| e.to_string())?;
    tnc.run(|u| {
        if let Update::Log(line) = u {
            eprintln!("{line}");
        }
    })
}

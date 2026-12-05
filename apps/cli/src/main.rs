//! `v5-modem`: NewModem V5 from the command line.
//!
//! - `tx`: one file -> one burst, into a WAV or onto a sound card with PTT.
//! - `rx`: the streaming receiver over a WAV or a live sound card.
//! - `profiles`: the profile table of `v5-phy` with net rates.
//! - `sound`: the channel sounder, TX side (probe) or RX side (analysis).
//! - `devices`: sound cards and serial ports.
//!
//! Every behaviour is an option listed by `--help`; nothing is read from
//! the environment.

mod common;
mod profiles;
mod rx;
mod sound;
mod tx;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "v5-modem",
    version,
    about = "NewModem V5 audio modem for NBFM amateur links"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Send one file as one burst, into a WAV or onto a sound card.
    Tx(tx::TxArgs),
    /// Receive files from a WAV or a live sound card.
    Rx(rx::RxArgs),
    /// Print the profile table with net bit rates at one fast rate.
    Profiles(profiles::ProfilesArgs),
    /// List the sound cards (input, output) and the serial ports for PTT.
    Devices,
    /// Channel sounder: emit the probe (tx) or analyse a capture (rx).
    #[command(subcommand)]
    Sound(sound::SoundCmd),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let res = match cli.cmd {
        Cmd::Tx(a) => tx::run(a),
        Cmd::Rx(a) => rx::run(a),
        Cmd::Profiles(a) => {
            profiles::run(a);
            Ok(())
        }
        Cmd::Sound(c) => sound::run(c),
        Cmd::Devices => devices(),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("v5-modem: {e}");
            ExitCode::FAILURE
        }
    }
}

fn devices() -> common::CliResult {
    let show = |title: &str, list: Result<Vec<io_audio::devices::DeviceInfo>, _>| {
        println!("{title}:");
        match list {
            Ok(l) => l.iter().for_each(|d| {
                println!(
                    "  {}{}",
                    d.name,
                    if d.supports_48k { "" } else { "  (no 48 kHz)" }
                )
            }),
            Err(e) => println!("  error: {e}"),
        }
    };
    show("input", io_audio::devices::list_input_devices());
    show("output", io_audio::devices::list_output_devices());
    println!("serial ports (PTT):");
    v5_worker_base::ptt::list_ports()
        .iter()
        .for_each(|p| println!("  {p}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn tx_needs_exactly_one_destination() {
        let base = [
            "v5-modem",
            "tx",
            "--profile",
            "HIGH",
            "--level-dbfs",
            "-6",
            "--in",
            "f",
        ];
        assert!(Cli::try_parse_from(base).is_err());
        assert!(Cli::try_parse_from([&base[..], &["--out", "a.wav"]].concat()).is_ok());
        assert!(
            Cli::try_parse_from([&base[..], &["--out", "a.wav", "--device", "x"]].concat())
                .is_err()
        );
    }

    #[test]
    fn realtime_is_for_wav_input_only() {
        let ok = [
            "v5-modem",
            "rx",
            "--in",
            "a.wav",
            "--out",
            "d",
            "--realtime",
        ];
        assert!(Cli::try_parse_from(ok).is_ok());
        let bad = [
            "v5-modem",
            "rx",
            "--device",
            "x",
            "--out",
            "d",
            "--realtime",
        ];
        assert!(Cli::try_parse_from(bad).is_err());
    }

    #[test]
    fn sounding_rx_needs_the_relay() {
        let args = [
            "v5-modem",
            "sound",
            "rx",
            "--in",
            "c.wav",
            "--out",
            "d",
            "--tx-call",
            "A",
            "--rx-call",
            "B",
            "--tx-rig",
            "X",
            "--rx-rig",
            "Y",
        ];
        assert!(Cli::try_parse_from(args).is_err());
        assert!(Cli::try_parse_from([&args[..], &["--relay", "HB9MM"]].concat()).is_ok());
    }
}

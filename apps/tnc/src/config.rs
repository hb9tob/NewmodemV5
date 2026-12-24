//! Settings of a station, one TOML file.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use v5_arq::frame::MaxRate;
use v5_arq::station::KEYDOWN_MIN_S;
use v5_worker_base::ptt::{PttConfig, PttController, SharedPtt};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Address and control port for the Winlink program; data on the next
    /// port.
    #[serde(default = "here")]
    pub address: IpAddr,
    #[serde(default = "port")]
    pub port: u16,
    /// Sound card names, as `v5-tnc devices` gives them.
    pub input: String,
    pub output: String,
    /// Peak level at the start of a session (dBFS); the peer adjusts it.
    #[serde(default = "level")]
    pub level_dbfs: f32,
    /// Longest transmission (s).
    #[serde(default = "keydown")]
    pub max_keydown_s: u8,
    /// Highest symbol rate received (Bd): 2000, 2400 or 2667.
    #[serde(default = "rate")]
    pub max_rate: u16,
    /// For a radio whose audio input has no pre-emphasis.
    #[serde(default)]
    pub preemphasis: bool,
    /// Buffer of the output device (ms), part of the turnaround.
    #[serde(default = "buffer")]
    pub output_buffer_ms: u32,
    pub ptt: Option<Ptt>,
    /// Log file; the log always goes to the terminal too.
    pub log: Option<PathBuf>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ptt {
    /// Serial port (COM5, /dev/ttyUSB0).
    pub port: String,
    pub line: Line,
    /// TX is the low level of the line.
    #[serde(default)]
    pub active_low: bool,
    /// From PTT to audio, and from the end of the audio to the release (ms).
    #[serde(default = "guard")]
    pub guard_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Line {
    Rts,
    Dtr,
    Both,
}

fn here() -> IpAddr {
    Ipv4Addr::LOCALHOST.into()
}
fn port() -> u16 {
    8300
}
fn level() -> f32 {
    -8.0
}
fn keydown() -> u8 {
    30
}
fn rate() -> u16 {
    2667
}
fn buffer() -> u32 {
    40
}
fn guard() -> u64 {
    50
}

impl Settings {
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn parse(text: &str) -> Result<Self, String> {
        let s: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        s.rate()?;
        if s.max_keydown_s < KEYDOWN_MIN_S {
            return Err(format!("max_keydown_s: {KEYDOWN_MIN_S} at least"));
        }
        if !(-60.0..=0.0).contains(&s.level_dbfs) {
            return Err("level_dbfs: -60 to 0".into());
        }
        if !(5..=500).contains(&s.output_buffer_ms) {
            return Err("output_buffer_ms: 5 to 500".into());
        }
        Ok(s)
    }

    pub fn rate(&self) -> Result<MaxRate, String> {
        match self.max_rate {
            2000 => Ok(MaxRate::Bd2000),
            2400 => Ok(MaxRate::Bd2400),
            2667 => Ok(MaxRate::Bd2667),
            _ => Err("max_rate: 2000, 2400 or 2667".into()),
        }
    }

    pub fn open_ptt(&self) -> Result<SharedPtt, String> {
        let ptt = match &self.ptt {
            None => None,
            Some(p) => Some(PttController::open(PttConfig {
                port: p.port.clone(),
                use_rts: p.line != Line::Dtr,
                use_dtr: p.line != Line::Rts,
                rts_tx_high: !p.active_low,
                dtr_tx_high: !p.active_low,
                guard: Duration::from_millis(p.guard_ms),
            })?),
        };
        Ok(Arc::new(Mutex::new(ptt)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_examples_are_valid() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let ports: Vec<u16> = ["cable-a.toml", "cable-b.toml", "radio.toml"]
            .map(|f| Settings::read(&dir.join(f)).unwrap().port)
            .into();
        assert_eq!(ports, [8300, 8310, 8300]);
    }

    #[test]
    fn mistakes_are_told() {
        let cards = "input = \"a\"\noutput = \"b\"\n";
        assert!(Settings::parse(cards).is_ok());
        for wrong in [
            "max_rate = 9600",
            "max_keydown_s = 2",
            "level_dbfs = 3.0",
            "outptu_buffer_ms = 40",
        ] {
            assert!(
                Settings::parse(&format!("{cards}{wrong}")).is_err(),
                "{wrong}"
            );
        }
    }
}

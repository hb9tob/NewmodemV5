//! Modems under test. A modem turns a payload into TX audio and decodes
//! a WAV file in one batch call; the pacing layer builds the fast and
//! realtime RX modes on top of that call.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use v5_link::{prepare_burst, BurstSize, LinkTxOptions};
use v5_phy::ctrl::FLAG_META;
use v5_phy::modulate::{modulate_symbols, TxOptions};
use v5_phy::{build_burst, ChannelFamily, Profile};

use crate::pacing::{Outcome, RxInput};
use crate::scenario::{OracleSettings, V5Settings};
use crate::BenchResult;

/// Result of one batch decode.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decode {
    /// Codewords decoded (LDPC converged).
    pub cw_ok: u32,
    /// Codewords the decoder found, decoded or not.
    pub cw_found: u32,
    /// RaptorQ source block size, when the decoder learnt it.
    pub k: Option<u32>,
    /// Unique DATA ESIs collected, when the decoder reports it.
    pub unique_esi: Option<u32>,
    /// Recovered file content, when the decoder produced one.
    pub output: Option<Vec<u8>>,
    /// Clock offset the RX applied (ppm), when it reports one.
    pub ppm: Option<f64>,
    /// Wall time of the decode call (s).
    pub wall_s: f64,
}

/// What a transmission put on the air.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TxInfo {
    /// Codewords emitted in the burst (the denominator of "CW ok").
    pub cw_sent: u32,
}

/// A modem the bench can drive.
pub trait Modem: Sync {
    /// Short id used in file names, CSV and report columns.
    fn id(&self) -> &str;
    /// One line identifying the build under test (for the report).
    fn describe(&self) -> String;
    /// Encode `payload` into a 48 kHz mono WAV at `wav`; `scratch` is a
    /// private directory.
    fn transmit(&self, payload: &Path, wav: &Path, scratch: &Path) -> BenchResult<TxInfo>;
    /// Decode the WAV at `wav`; `scratch` is a private directory.
    fn decode(&self, wav: &Path, scratch: &Path) -> BenchResult<Decode>;
    /// Streaming RX, for modems that have one: replaces the pacing layer's
    /// batch re-decodes (`realtime_chunk_ms`: `None` = fast pacing).
    fn stream(
        &self,
        _input: &RxInput,
        _payload: &[u8],
        _realtime_chunk_ms: Option<u32>,
        _scratch: &Path,
    ) -> Option<BenchResult<Outcome>> {
        None
    }
}

/// External WAV-in oracle: the previous modem's `nbfm-modem` binary,
/// driven through its command line only (no code link).
pub struct Oracle {
    bin: PathBuf,
    cfg: OracleSettings,
}

impl Oracle {
    pub fn new(bin: PathBuf, cfg: OracleSettings) -> BenchResult<Self> {
        if !bin.is_file() {
            return Err(format!("oracle binary not found: {}", bin.display()).into());
        }
        Ok(Self { bin, cfg })
    }
}

impl Modem for Oracle {
    fn id(&self) -> &str {
        "oracle"
    }

    fn describe(&self) -> String {
        let meta = std::fs::metadata(&self.bin).ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!(
            "`{}` ({} bytes, mtime {}), profile {}, repair {} %",
            self.bin.display(),
            size,
            mtime,
            self.cfg.profile,
            self.cfg.repair_pct
        )
    }

    /// The oracle does not report how many codewords it emits; they are
    /// counted by decoding the clean TX audio, which must decode them all.
    fn transmit(&self, payload: &Path, wav: &Path, scratch: &Path) -> BenchResult<TxInfo> {
        let out = Command::new(&self.bin)
            .arg("tx")
            .arg("-i")
            .arg(payload)
            .arg("-o")
            .arg(wav)
            .args(["-p", &self.cfg.profile])
            .args(["--callsign", &self.cfg.callsign])
            .args(["--session-id", &self.cfg.session_id])
            .args(["--repair-pct", &self.cfg.repair_pct.to_string()])
            .output()?;
        if !out.status.success() {
            return Err(
                format!("oracle tx failed: {}", String::from_utf8_lossy(&out.stderr)).into(),
            );
        }
        let clean = self.decode(wav, scratch)?;
        if clean.cw_found == 0 || clean.cw_ok != clean.cw_found {
            return Err(format!(
                "oracle clean loopback decoded {}/{} codewords",
                clean.cw_ok, clean.cw_found
            )
            .into());
        }
        Ok(TxInfo {
            cw_sent: clean.cw_found,
        })
    }

    fn decode(&self, wav: &Path, scratch: &Path) -> BenchResult<Decode> {
        let out_file = scratch.join("decoded.bin");
        let _ = std::fs::remove_file(&out_file);
        let t0 = Instant::now();
        let out = Command::new(&self.bin)
            .arg("rx")
            .arg("-i")
            .arg(wav)
            .arg("-o")
            .arg(&out_file)
            .args(["-p", &self.cfg.profile])
            .output()?;
        let wall_s = t0.elapsed().as_secs_f64();
        let log = String::from_utf8_lossy(&out.stderr);
        let mut d = parse_oracle_log(&log);
        d.wall_s = wall_s;
        if out.status.success() && d.cw_ok > 0 {
            d.output = std::fs::read(&out_file).ok();
        }
        Ok(d)
    }
}

/// The V5 modem at one profile: TX through `v5-link`, RX = the streaming
/// worker (`v5-worker`, all profiles searched) in both pacing modes; the
/// batch decode is the fast stream over the whole file.
pub struct V5 {
    id: String,
    family: &'static ChannelFamily,
    profile: &'static Profile,
    cfg: V5Settings,
}

impl V5 {
    pub fn new(profile_name: &str, cfg: V5Settings) -> BenchResult<Self> {
        let family = cfg.family.family();
        let profile = family
            .profiles
            .iter()
            .find(|p| p.name == profile_name)
            .ok_or_else(|| format!("unknown V5 {} profile {profile_name}", cfg.family))?;
        Ok(Self {
            id: format!("v5-{}", profile.name),
            family,
            profile,
            cfg,
        })
    }
}

impl Modem for V5 {
    fn id(&self) -> &str {
        &self.id
    }

    fn describe(&self) -> String {
        let cfg = v5_worker::RxConfig::new(self.family);
        format!(
            "V5 (this workspace: v5-worker streaming RX, {:.2} s windows / {} s hop,              all profiles searched), profile {}, repair {} %",
            cfg.window_s(v5_worker::rx_worker::HOP_S),
            v5_worker::rx_worker::HOP_S,
            self.profile.name,
            self.cfg.repair_pct
        )
    }

    fn transmit(&self, payload: &Path, wav: &Path, _scratch: &Path) -> BenchResult<TxInfo> {
        let bytes = std::fs::read(payload)?;
        let opts = LinkTxOptions {
            callsign: self.cfg.callsign.clone(),
            filename: "bench.bin".into(),
            size: BurstSize::Repair(self.cfg.repair_pct),
            ..LinkTxOptions::default()
        };
        let prep = prepare_burst(self.profile, &bytes, &opts)?;
        let burst = build_burst(self.profile, &prep.content());
        let audio = modulate_symbols(self.profile, &burst.symbols, &TxOptions::default());
        let samples: Vec<i16> = audio
            .iter()
            .map(|&x| (x * 32767.0).round().clamp(-32768.0, 32767.0) as i16)
            .collect();
        crate::pacing::write_wav(wav, &samples)?;
        let metas = burst
            .superframes
            .iter()
            .filter(|sf| sf.ctrl.has_flag(FLAG_META))
            .count();
        Ok(TxInfo {
            cw_sent: (prep.packets.len() + metas) as u32,
        })
    }

    fn decode(&self, wav: &Path, scratch: &Path) -> BenchResult<Decode> {
        let r = hound::WavReader::open(wav)?;
        let x: Vec<i16> = r.into_samples::<i16>().collect::<Result<_, _>>()?;
        let t0 = Instant::now();
        let input = RxInput {
            samples: &x,
            signal_start_s: 0.0,
            rx_audio_shift_hz: 0.0,
        };
        let o = crate::stream::run(self.family, &input, &[], None, scratch)?;
        let output = std::fs::read_dir(scratch.join("files"))
            .ok()
            .and_then(|mut d| d.next())
            .and_then(|e| std::fs::read(e.ok()?.path()).ok());
        Ok(Decode {
            cw_ok: o.cw_ok,
            cw_found: o.cw_ok,
            k: o.k,
            unique_esi: o.unique_esi,
            output,
            ppm: o.ppm,
            wall_s: t0.elapsed().as_secs_f64(),
        })
    }

    fn stream(
        &self,
        input: &RxInput,
        payload: &[u8],
        realtime_chunk_ms: Option<u32>,
        scratch: &Path,
    ) -> Option<BenchResult<Outcome>> {
        Some(crate::stream::run(
            self.family,
            input,
            payload,
            realtime_chunk_ms,
            scratch,
        ))
    }
}

/// Number following `key` in `line` (`key` immediately precedes it).
fn number_after(line: &str, key: &str) -> Option<f64> {
    let rest = &line[line.find(key)? + key.len()..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Extract the bench metrics from the oracle's stderr log.
pub fn parse_oracle_log(log: &str) -> Decode {
    let mut d = Decode::default();
    let mut ppms = Vec::new();
    for line in log.lines() {
        if let Some(rest) = line.strip_prefix("Decoded: ") {
            // "Decoded: N bytes, A/B LDPC blocks converged, ..."
            if let Some((a, b)) = rest.split(", ").nth(1).and_then(|s| s.split_once('/')) {
                d.cw_ok = a.trim().parse().unwrap_or(0);
                d.cw_found = b.split(' ').next().unwrap_or("").parse().unwrap_or(0);
            }
        } else if line.starts_with("App header:") {
            d.k = number_after(line, " K=").map(|k| k as u32);
        } else if let Some(p) = number_after(line, "ppm=") {
            ppms.push(p);
        }
    }
    if !ppms.is_empty() {
        ppms.sort_by(|a, b| a.total_cmp(b));
        d.ppm = Some(ppms[ppms.len() / 2]);
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_successful_log() {
        let log = "RX: 2059970 samples (42.92s) from tx.wav\n\
            [sync] 4 points, slope=0.999999902, ppm=-0.10, rms=0.05 samples\n\
            [sync] 4 points, slope=1.000000811, ppm=+0.81, rms=0.03 samples\n\
            [sync] 4 points, slope=1.000000576, ppm=+0.58, rms=0.06 samples\n\
            Decoded: 6014 bytes, 67/67 LDPC blocks converged, 39 segments, 5 lost, sigma²=0.0057\n\
            App header: session_id=0x0BE7C4A5, file_size=6014, K=42, T=144, mime=0x00, hash=0x4BCA\n";
        let d = parse_oracle_log(log);
        assert_eq!(d.cw_ok, 67);
        assert_eq!(d.cw_found, 67);
        assert_eq!(d.k, Some(42));
        assert_eq!(d.ppm, Some(0.58));
    }

    #[test]
    fn parses_a_failed_log() {
        let d = parse_oracle_log("RX failed: nothing found\n");
        assert_eq!(d, Decode::default());
        let d = parse_oracle_log("Decoded: 0 bytes, 3/5 LDPC blocks converged, 0 segments\n");
        assert_eq!((d.cw_ok, d.cw_found), (3, 5));
        assert_eq!(d.k, None);
    }

    #[test]
    fn number_after_stops_at_separator() {
        assert_eq!(number_after("a K=42, T=1", " K="), Some(42.0));
        assert_eq!(number_after("ppm=-105.25 x", "ppm="), Some(-105.25));
        assert_eq!(number_after("nothing", "ppm="), None);
    }
}

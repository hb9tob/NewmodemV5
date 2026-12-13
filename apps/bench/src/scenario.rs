//! Bench scenarios as data (`bench/scenarios.toml`): global settings,
//! payloads, generated assets and the cases, each a set of channel
//! simulator arguments plus a seed and a payload.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::BenchResult;

/// SSB filter bandwidth of the QO-100 link (Pluto TX, default RX), Hz.
pub const QO100_RX_BW_HZ: u32 = 2700;

/// The whole scenario file.
#[derive(Debug, Deserialize)]
pub struct BenchFile {
    pub bench: Settings,
    pub payload: BTreeMap<String, Payload>,
    #[serde(default)]
    pub asset: BTreeMap<String, Asset>,
    #[serde(default)]
    pub group: BTreeMap<String, String>,
    pub modem: ModemSettings,
    pub case: Vec<Case>,
}

/// Settings shared by every case.
#[derive(Debug, Deserialize)]
pub struct Settings {
    /// SNR sweep applied to every case (simulator `--snr-db`).
    pub snr_db: Vec<f64>,
    /// Realtime pacing: chunk size, delivered every `chunk_ms` of wall time.
    pub chunk_ms: u32,
    /// Realtime pacing: a batch decoder is re-run on the audio received so
    /// far every `redecode_s` seconds of new audio (back to back if slower).
    pub redecode_s: f64,
    /// Fast pacing: resolution of the entry-latency search (s).
    pub latency_resolution_s: f64,
    /// Carrier-only lead time when a case does not set `start-delay`.
    pub start_delay_s: f64,
    /// Every modem's TX audio is re-levelled to this peak before the channel.
    pub tx_peak_dbfs: f64,
}

/// Deterministic payload: `bytes` pseudo-random bytes from `seed`.
#[derive(Debug, Deserialize)]
pub struct Payload {
    pub bytes: usize,
    pub seed: u64,
}

/// A file produced once by a study script (e.g. a speech prefix); the
/// output path is appended to `args`.
#[derive(Debug, Deserialize)]
pub struct Asset {
    pub script: String,
    pub args: Vec<String>,
}

/// Per-modem TX/RX settings.
#[derive(Debug, Deserialize)]
pub struct ModemSettings {
    pub oracle: OracleSettings,
    pub v5: V5Settings,
}

/// Settings of the V5 modem; one bench modem per profile.
#[derive(Debug, Clone, Deserialize)]
pub struct V5Settings {
    /// Channel family of the profiles (`"fm"`, `"qo100"`).
    pub family: v5_phy::FamilyId,
    /// Profile names in that family's table, e.g. "HIGH+".
    pub profiles: Vec<String>,
    pub repair_pct: u32,
    pub callsign: String,
}

/// Settings of the external WAV-in oracle (`nbfm-modem`).
#[derive(Debug, Clone, Deserialize)]
pub struct OracleSettings {
    pub profile: String,
    pub repair_pct: u32,
    pub callsign: String,
    pub session_id: String,
}

/// One bench case.
#[derive(Debug, Deserialize)]
pub struct Case {
    pub id: String,
    pub group: String,
    pub title: String,
    pub seed: u64,
    pub payload: String,
    /// The receiver starts listening this many seconds after the burst
    /// start (it misses the head of the transmission).
    #[serde(default)]
    pub rx_start_s: Option<f64>,
    /// SNR sweep of this case, instead of `[bench].snr_db`.
    #[serde(default)]
    pub snr_db: Option<Vec<f64>>,
    /// Simulator flags without the leading `--`. Numbers and strings are
    /// passed as one value, arrays repeat the flag, `true` passes the bare
    /// flag, a string `@name` is the path of asset `name`.
    #[serde(default)]
    pub sim: BTreeMap<String, toml::Value>,
}

impl BenchFile {
    pub fn load(path: &Path) -> BenchResult<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> BenchResult<Self> {
        let file: BenchFile = toml::from_str(text).map_err(|e| e.to_string())?;
        file.validate()?;
        Ok(file)
    }

    fn validate(&self) -> BenchResult<()> {
        let mut seen = std::collections::BTreeSet::new();
        for c in &self.case {
            if !seen.insert(&c.id) {
                return Err(format!("duplicate case id {}", c.id).into());
            }
            if !self.payload.contains_key(&c.payload) {
                return Err(format!("case {}: unknown payload {}", c.id, c.payload).into());
            }
            if !self.group.contains_key(&c.group) {
                return Err(format!("case {}: unknown group {}", c.id, c.group).into());
            }
            let family = c.family()?;
            if family != self.modem.v5.family {
                return Err(format!(
                    "case {}: channel family {family} but [modem.v5] family {}",
                    c.id, self.modem.v5.family
                )
                .into());
            }
            for v in c.sim.values() {
                for s in flat_values(v) {
                    if let Some(name) = s.strip_prefix('@') {
                        if !self.asset.contains_key(name) {
                            return Err(format!("case {}: unknown asset {name}", c.id).into());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Group ids in order of first appearance.
    pub fn group_order(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for c in &self.case {
            if !out.contains(&c.group.as_str()) {
                out.push(&c.group);
            }
        }
        out
    }
}

fn scalar_string(v: &toml::Value) -> Option<String> {
    match v {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::Float(f) => Some(f.to_string()),
        _ => None,
    }
}

fn flat_values(v: &toml::Value) -> Vec<String> {
    match v {
        toml::Value::Array(a) => a.iter().filter_map(scalar_string).collect(),
        other => scalar_string(other).into_iter().collect(),
    }
}

impl Case {
    /// Channel family simulated (`sim.family`, default FM).
    pub fn family(&self) -> BenchResult<v5_phy::FamilyId> {
        match self.sim.get("family") {
            None => Ok(v5_phy::FamilyId::Fm),
            Some(toml::Value::String(s)) => s
                .parse()
                .map_err(|e| format!("case {}: {e}", self.id).into()),
            Some(_) => Err(format!("case {}: family must be a string", self.id).into()),
        }
    }

    /// RX filter bandwidth of a QO-100 case (`sim.rx-bw-hz`, Hz).
    pub fn rx_bw_hz(&self) -> u32 {
        match self.sim.get("rx-bw-hz") {
            Some(toml::Value::Integer(i)) => *i as u32,
            Some(toml::Value::Float(f)) => f.round() as u32,
            _ => QO100_RX_BW_HZ,
        }
    }

    /// RX audio shift of a QO-100 case (`sim.rx-shift-hz`, Hz, default 0):
    /// the simulator shifts the received band, the V5 receiver is told.
    pub fn rx_shift_hz(&self) -> f64 {
        match self.sim.get("rx-shift-hz") {
            Some(toml::Value::Integer(i)) => *i as f64,
            Some(toml::Value::Float(f)) => *f,
            _ => 0.0,
        }
    }

    /// SNRs this case is swept over.
    pub fn snrs(&self, settings: &Settings) -> Vec<f64> {
        self.snr_db
            .clone()
            .unwrap_or_else(|| settings.snr_db.clone())
    }

    /// Simulator arguments of this case (without input/output, SNR, seed
    /// and info file, which the runner adds).
    pub fn sim_args(
        &self,
        settings: &Settings,
        assets: &BTreeMap<String, PathBuf>,
    ) -> BenchResult<Vec<String>> {
        let resolve = |s: String| -> BenchResult<String> {
            match s.strip_prefix('@') {
                Some(name) => assets
                    .get(name)
                    .map(|p| p.display().to_string())
                    .ok_or_else(|| format!("asset {name} not generated").into()),
                None => Ok(s),
            }
        };
        let mut out = Vec::new();
        for (key, v) in &self.sim {
            let flag = format!("--{key}");
            match v {
                toml::Value::Boolean(true) => out.push(flag),
                toml::Value::Boolean(false) => {}
                toml::Value::Array(_) => {
                    for s in flat_values(v) {
                        out.push(flag.clone());
                        out.push(resolve(s)?);
                    }
                }
                other => {
                    let s = scalar_string(other)
                        .ok_or_else(|| format!("case {}: bad value for {key}", self.id))?;
                    out.push(flag);
                    out.push(resolve(s)?);
                }
            }
        }
        if !self.sim.contains_key("start-delay") {
            out.push("--start-delay".into());
            out.push(settings.start_delay_s.to_string());
        }
        Ok(out)
    }

    /// Clock offset injected by the simulator (ppm), the reference for
    /// the applied-ppm metric.
    pub fn true_ppm(&self) -> f64 {
        match self.sim.get("drift-ppm") {
            Some(toml::Value::Float(f)) => *f,
            Some(toml::Value::Integer(i)) => *i as f64,
            _ => 0.0,
        }
    }
}

/// Deterministic payload bytes (splitmix64 stream).
pub fn payload_bytes(p: &Payload) -> Vec<u8> {
    let mut state = p.seed;
    let mut out = Vec::with_capacity(p.bytes + 8);
    while out.len() < p.bytes {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        out.extend_from_slice(&z.to_le_bytes());
    }
    out.truncate(p.bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[bench]
snr_db = [10, 20]
chunk_ms = 20
redecode_s = 1.0
latency_resolution_s = 0.1
start_delay_s = 3.0
tx_peak_dbfs = -8.0

[payload.small]
bytes = 100
seed = 7

[asset.speech]
script = "study/gen_speech_like.py"
args = ["--duration", "20"]

[group]
A = "group a"

[modem.v5]
family = "fm"
profiles = ["NORMAL"]
repair_pct = 30
callsign = "BENCH"

[modem.oracle]
profile = "NORMAL"
repair_pct = 30
callsign = "BENCH"
session_id = "0BE7C4A5"

[[case]]
id = "A1"
group = "A"
title = "one"
seed = 1
payload = "small"
sim = { hops = 2, drift-ppm = -105.0, gap = ["0.5@10", "1@20"], prefix-wav = "@speech" }

[[case]]
id = "A2"
group = "A"
title = "two"
seed = 2
payload = "small"
rx_start_s = 6.0
snr_db = [14]
sim = { start-delay = 20.0 }
"#;

    #[test]
    fn parses_and_builds_sim_args() {
        let f = BenchFile::parse(SAMPLE).unwrap();
        let mut assets = BTreeMap::new();
        assets.insert("speech".to_string(), PathBuf::from("w/speech.wav"));
        let a = f.case[0].sim_args(&f.bench, &assets).unwrap();
        assert_eq!(
            a,
            [
                "--drift-ppm",
                "-105",
                "--gap",
                "0.5@10",
                "--gap",
                "1@20",
                "--hops",
                "2",
                "--prefix-wav",
                "w/speech.wav",
                "--start-delay",
                "3"
            ]
        );
        assert_eq!(f.case[0].true_ppm(), -105.0);
        let b = f.case[1].sim_args(&f.bench, &assets).unwrap();
        assert_eq!(b, ["--start-delay", "20"]);
        assert_eq!(f.case[1].rx_start_s, Some(6.0));
        assert_eq!(f.case[1].true_ppm(), 0.0);
        assert_eq!(f.group_order(), ["A"]);
        assert_eq!(f.case[0].snrs(&f.bench), [10.0, 20.0]);
        assert_eq!(f.case[1].snrs(&f.bench), [14.0]);
        assert_eq!(f.case[0].family().unwrap(), v5_phy::FamilyId::Fm);
    }

    #[test]
    fn qo100_cases_need_qo100_modems() {
        let qo = SAMPLE.replace("sim = { start-delay = 20.0 }", QO_SIM);
        assert!(BenchFile::parse(&qo).is_err());
        let f = BenchFile::parse(&qo.replace("family = \"fm\"", "family = \"qo100\""))
            .unwrap_err()
            .to_string();
        // Case A1 is an FM case.
        assert!(f.contains("case A1"), "{f}");
        let ok = qo
            .replace("family = \"fm\"", "family = \"qo100\"")
            .replace("profiles = [\"NORMAL\"]", "profiles = [\"HIGH8\"]")
            .replace(
                "sim = { hops = 2, drift-ppm = -105.0, gap = [\"0.5@10\", \"1@20\"], prefix-wav = \"@speech\" }",
                "sim = { family = \"qo100\" }",
            );
        let f = BenchFile::parse(&ok).unwrap();
        let c = &f.case[1];
        assert_eq!(c.family().unwrap(), v5_phy::FamilyId::Qo100);
        assert_eq!(c.rx_bw_hz(), 5500);
        assert_eq!(f.case[0].rx_bw_hz(), QO100_RX_BW_HZ);
        assert_eq!(c.rx_shift_hz(), 1300.0);
        assert_eq!(f.case[0].rx_shift_hz(), 0.0);
        assert_eq!(c.true_ppm(), -150.0);
        let a = c.sim_args(&f.bench, &BTreeMap::new()).unwrap();
        assert_eq!(
            a,
            [
                "--cfo-hz",
                "-280",
                "--cfo-rate-hz-s",
                "0.3",
                "--drift-ppm",
                "-150",
                "--family",
                "qo100",
                "--rx-bw-hz",
                "5500",
                "--rx-shift-hz",
                "1300",
                "--start-delay",
                "3"
            ]
        );
    }

    const QO_SIM: &str = "sim = { family = \"qo100\", cfo-hz = -280.0, cfo-rate-hz-s = 0.3, \
         drift-ppm = -150.0, rx-bw-hz = 5500, rx-shift-hz = 1300 }";

    #[test]
    fn rejects_unknown_references() {
        let bad = SAMPLE.replace(
            "payload = \"small\"\nrx_start_s",
            "payload = \"nope\"\nrx_start_s",
        );
        assert!(BenchFile::parse(&bad).is_err());
        let bad = SAMPLE.replace("\"@speech\"", "\"@nope\"");
        assert!(BenchFile::parse(&bad).is_err());
        let bad = SAMPLE.replace("id = \"A2\"", "id = \"A1\"");
        assert!(BenchFile::parse(&bad).is_err());
    }

    #[test]
    fn payload_is_deterministic() {
        let p = Payload { bytes: 21, seed: 3 };
        let a = payload_bytes(&p);
        assert_eq!(a.len(), 21);
        assert_eq!(a, payload_bytes(&p));
        assert_ne!(a, payload_bytes(&Payload { bytes: 21, seed: 4 }));
    }
}

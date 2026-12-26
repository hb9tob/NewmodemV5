//! The TX level found by the last session, kept beside the settings: the next
//! one starts there.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Settings;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Kept {
    /// Level found (dBFS).
    found_dbfs: f32,
    /// Settings it was found with: it says nothing of others.
    level_dbfs: f32,
    output: String,
}

pub struct LevelMemory {
    path: PathBuf,
    kept: Kept,
}

impl LevelMemory {
    /// `config`: file of the settings.
    pub fn open(config: &Path, s: &Settings) -> Self {
        let path = config.with_extension("level");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let kept = toml::from_str(&text)
            .ok()
            .filter(|k: &Kept| k.level_dbfs == s.level_dbfs && k.output == s.output)
            .unwrap_or(Kept {
                found_dbfs: s.level_dbfs,
                level_dbfs: s.level_dbfs,
                output: s.output.clone(),
            });
        Self { path, kept }
    }

    /// Level to start with (dBFS).
    pub fn start(&self) -> f32 {
        self.kept.found_dbfs
    }

    /// Written only when it changed.
    pub fn keep(&mut self, found_dbfs: f32) -> Result<(), String> {
        if self.kept.found_dbfs == found_dbfs {
            return Ok(());
        }
        self.kept.found_dbfs = found_dbfs;
        let text = toml::to_string(&self.kept).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, text).map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_until_the_settings_change() {
        let dir = std::env::temp_dir().join(format!("v5-tnc-level-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("station.toml");
        std::fs::write(&config, "input = \"a\"\noutput = \"b\"\n").unwrap();
        let mut s = Settings::read(&config).unwrap();
        let mut m = LevelMemory::open(&config, &s);
        assert_eq!(m.start(), -8.0);
        m.keep(-17.5).unwrap();
        assert_eq!(LevelMemory::open(&config, &s).start(), -17.5);
        s.output = "another radio".into();
        assert_eq!(LevelMemory::open(&config, &s).start(), -8.0);
        s.output = "b".into();
        s.level_dbfs = -6.0;
        assert_eq!(LevelMemory::open(&config, &s).start(), -6.0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

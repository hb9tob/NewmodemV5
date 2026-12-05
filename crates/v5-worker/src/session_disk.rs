//! On-disk copy of the session store, as in NewModem: a session keeps its
//! codewords across receptions, restarts and any silence, so new blocks of
//! a known session are added to the ones received before, however long ago.
//!
//! One folder per 32-bit session_id under `<out_dir>/sessions/`:
//! - `meta.json`: the AppHeader (hex of its 17 bytes, CRC-checked on
//!   read), whether the file is complete and, once it is, the file written;
//! - `packets.blob`: append-only `(u32 LE ESI)(T bytes)` records.
//!
//! Only the [`MAX_DISK_SESSIONS`] most recently used folders are kept.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use v5_framing::app_header::{AppHeader, APP_HEADER_SIZE};

/// Folder of the session folders, inside the RX output directory.
pub const SESSIONS_DIR: &str = "sessions";
/// Session folders kept (the least recently used are removed at start).
pub const MAX_DISK_SESSIONS: usize = 256;

const SUFFIX: &str = ".session";

/// The file of a complete session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFile {
    pub path: String,
    pub filename: String,
    pub callsign: String,
    pub bytes: usize,
}

#[derive(Serialize, Deserialize)]
struct MetaJson {
    header: String,
    complete: bool,
    #[serde(default)]
    file: Option<SavedFile>,
}

/// A session read back from disk.
#[derive(Debug)]
pub struct Restored {
    pub header: AppHeader,
    pub packets: HashMap<u32, Vec<u8>>,
    pub file: Option<SavedFile>,
}

impl Restored {
    pub fn complete(&self) -> bool {
        self.file.is_some()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<[u8; APP_HEADER_SIZE]> {
    let mut out = [0u8; APP_HEADER_SIZE];
    if s.len() != 2 * APP_HEADER_SIZE {
        return None;
    }
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Last use of a session folder: the newest of its files.
fn last_use(dir: &Path) -> SystemTime {
    ["meta.json", "packets.blob"]
        .iter()
        .filter_map(|f| fs::metadata(dir.join(f)).ok()?.modified().ok())
        .max()
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

pub struct SessionDisk {
    root: PathBuf,
}

impl SessionDisk {
    /// Sessions under `<out_dir>/sessions/`; prunes the least recently used
    /// beyond [`MAX_DISK_SESSIONS`].
    pub fn open(out_dir: &Path) -> Self {
        let disk = Self {
            root: out_dir.join(SESSIONS_DIR),
        };
        disk.prune(MAX_DISK_SESSIONS);
        disk
    }

    fn dir(&self, session_id: u32) -> PathBuf {
        self.root.join(format!("{session_id:08x}{SUFFIX}"))
    }

    /// Session ids of the folders on disk.
    fn ids(&self) -> Vec<u32> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                u32::from_str_radix(name.strip_suffix(SUFFIX)?, 16).ok()
            })
            .collect()
    }

    fn prune(&self, keep: usize) {
        let mut dirs: Vec<(SystemTime, PathBuf)> = self
            .ids()
            .into_iter()
            .map(|id| {
                let d = self.dir(id);
                (last_use(&d), d)
            })
            .collect();
        if dirs.len() <= keep {
            return;
        }
        dirs.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        for (_, d) in dirs.into_iter().skip(keep) {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// The session on disk whose CTRL tag (low 16 bits) is `tag`, if there
    /// is exactly one.
    pub fn find_by_tag(&self, tag: u16) -> Option<u32> {
        let mut found = self
            .ids()
            .into_iter()
            .filter(|id| (id & 0xFFFF) as u16 == tag);
        let id = found.next()?;
        found.next().is_none().then_some(id)
    }

    /// The session `session_id`, if its folder holds a valid header.
    pub fn load(&self, session_id: u32) -> Option<Restored> {
        let dir = self.dir(session_id);
        let meta: MetaJson =
            serde_json::from_str(&fs::read_to_string(dir.join("meta.json")).ok()?).ok()?;
        let header = AppHeader::from_bytes(&unhex(&meta.header)?)?;
        if header.session_id != session_id {
            return None;
        }
        let t = usize::from(header.t_bytes);
        let mut packets = HashMap::new();
        if let Ok(blob) = fs::read(dir.join("packets.blob")) {
            for rec in blob.chunks_exact(4 + t) {
                let esi = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
                packets.entry(esi).or_insert_with(|| rec[4..].to_vec());
            }
        }
        Some(Restored {
            header,
            packets,
            file: meta.file.filter(|_| meta.complete),
        })
    }

    /// Write `meta.json` of `header` (complete once `file` is given).
    pub fn write_meta(&self, header: &AppHeader, file: Option<&SavedFile>) {
        let dir = self.dir(header.session_id);
        let meta = MetaJson {
            header: hex(&header.to_bytes()),
            complete: file.is_some(),
            file: file.cloned(),
        };
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        if let Ok(json) = serde_json::to_string_pretty(&meta) {
            let _ = fs::write(dir.join("meta.json"), json);
        }
    }

    /// Append codewords to the blob of `session_id`.
    pub fn append<'a>(&self, session_id: u32, packets: impl IntoIterator<Item = (u32, &'a [u8])>) {
        let dir = self.dir(session_id);
        let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("packets.blob"))
        else {
            return;
        };
        let mut buf = Vec::new();
        for (esi, bytes) in packets {
            buf.extend_from_slice(&esi.to_le_bytes());
            buf.extend_from_slice(bytes);
        }
        let _ = f.write_all(&buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(session_id: u32) -> AppHeader {
        AppHeader {
            session_id,
            file_size: 1000,
            k_symbols: 8,
            t_bytes: 4,
            mode_code: 3,
            mime_type: 0,
            hash_short: 7,
        }
    }

    #[test]
    fn round_trip_of_header_packets_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let disk = SessionDisk::open(dir.path());
        let h = header(0x1234_ABCD);
        disk.write_meta(&h, None);
        disk.append(
            h.session_id,
            [(3, &[1u8, 2, 3, 4][..]), (9, &[5, 6, 7, 8][..])],
        );
        disk.append(h.session_id, [(3, &[0u8; 4][..])]);
        let r = disk.load(h.session_id).unwrap();
        assert_eq!(r.header, h);
        assert_eq!(r.packets.len(), 2);
        assert_eq!(r.packets[&3], vec![1, 2, 3, 4], "first copy of an ESI wins");
        assert!(!r.complete());
        let file = SavedFile {
            path: "p".into(),
            filename: "f".into(),
            callsign: "C".into(),
            bytes: 9,
        };
        disk.write_meta(&h, Some(&file));
        assert_eq!(disk.load(h.session_id).unwrap().file, Some(file));
        assert_eq!(disk.find_by_tag(0xABCD), Some(h.session_id));
        assert_eq!(disk.find_by_tag(0xABCE), None);
        assert!(disk.load(0x5555_5555).is_none());
    }

    #[test]
    fn an_ambiguous_tag_restores_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let disk = SessionDisk::open(dir.path());
        disk.write_meta(&header(0x0001_BEEF), None);
        disk.write_meta(&header(0x0002_BEEF), None);
        assert_eq!(disk.find_by_tag(0xBEEF), None);
    }

    #[test]
    fn prune_keeps_the_most_recent_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let disk = SessionDisk::open(dir.path());
        for id in 0..5 {
            disk.write_meta(&header(id), None);
        }
        disk.prune(3);
        assert_eq!(disk.ids().len(), 3);
    }
}

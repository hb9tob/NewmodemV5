//! Session store: the only cross-window RX state besides the hints
//! (CLAUDE.md rule 5). Decoded DATA codewords are kept per session by ESI
//! (deduplicated), the AppHeader comes from META, and the file is
//! reassembled by RaptorQ (`v5-framing`) as soon as K unique ESIs are in,
//! retried with every new ESI, and once more at EOT / LAST_SF.
//!
//! Sessions are addressed by the 16-bit CTRL tag (spec section 6) until
//! META gives the 32-bit session_id, which then keys the session: a META
//! whose session_id differs from the one a tag already carries starts a new
//! session (the old one ends with `SessionChange`). A session without any
//! new codeword for [`SESSION_TIMEOUT_S`] of stream time leaves memory.
//!
//! With an output directory the store is persistent ([`SessionDisk`]):
//! once its session_id is known a session is written to disk, and a
//! session met again (by its META, or by its CTRL tag when exactly one
//! session on disk carries it) takes back every codeword received before,
//! however long ago and across restarts. A session already complete gives
//! its file again.
//!
//! A file sent zstd-compressed (mime ZSTD) is decompressed before it is
//! saved, under its name without a `.zst` suffix.
//!
//! Once the file is complete the codeword bytes are dropped; later ESIs
//! are still counted (surplus shown by the GUI) but not kept.
//!
//! Memory is bounded: at most [`MAX_SESSIONS`] sessions (the least recently
//! active is evicted) and [`MAX_ESIS`] codewords per session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use std::io::Read;

use v5_framing::app_header::{mime, AppHeader};
use v5_framing::payload_envelope::PayloadEnvelope;
use v5_framing::raptorq_codec::try_decode;
use v5_worker_base::sanitize_filename;

use crate::events::{EndReason, RxEvent};
use crate::session_disk::{SavedFile, SessionDisk};
use crate::FS;

/// Stream time without a new codeword after which a session is dropped.
pub const SESSION_TIMEOUT_S: f64 = 60.0;
/// Sessions kept at once.
pub const MAX_SESSIONS: usize = 16;
/// Codewords kept per session.
pub const MAX_ESIS: usize = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Collecting,
    Complete,
    /// RaptorQ output that is not a valid payload envelope.
    Corrupt,
}

#[derive(Debug)]
struct Session {
    tag: u16,
    header: Option<AppHeader>,
    packets: HashMap<u32, Vec<u8>>,
    last_activity: u64,
    state: State,
    /// Unique ESI count at the last failed RaptorQ attempt.
    tried_at: usize,
    burst_ended: bool,
}

impl Session {
    fn new(tag: u16, now: u64) -> Self {
        Self {
            tag,
            header: None,
            packets: HashMap::new(),
            last_activity: now,
            state: State::Collecting,
            tried_at: 0,
            burst_ended: false,
        }
    }

    fn k(&self) -> Option<u32> {
        self.header.as_ref().map(|h| u32::from(h.k_symbols))
    }

    fn unique(&self) -> u32 {
        self.packets.len() as u32
    }
}

fn at(now: u64) -> f64 {
    now as f64 / FS
}

fn meta_event(h: &AppHeader, now: u64) -> RxEvent {
    RxEvent::MetaRecovered {
        session_id: h.session_id,
        file_size: h.file_size,
        k: u32::from(h.k_symbols),
        profile_index: h.mode_code,
        at_s: at(now),
    }
}

/// A path in `dir` for `name` that does not exist yet.
/// Largest size a zstd payload may expand to (guards against a bomb).
const MAX_UNZSTD_BYTES: u64 = 256 << 20;

/// Name and bytes of the file to save. A zstd payload is decompressed and
/// loses a `.zst` suffix; one that does not decompress is kept as received
/// with `.zst` appended, to be decompressed by hand.
fn file_to_save(mime_type: u8, filename: String, content: Vec<u8>) -> (String, Vec<u8>) {
    if mime_type != mime::ZSTD {
        return (filename, content);
    }
    let unzstd = || -> Option<Vec<u8>> {
        let dec = zstd::stream::Decoder::new(content.as_slice()).ok()?;
        let mut out = Vec::new();
        dec.take(MAX_UNZSTD_BYTES + 1).read_to_end(&mut out).ok()?;
        (out.len() as u64 <= MAX_UNZSTD_BYTES).then_some(out)
    };
    match unzstd() {
        Some(out) => {
            let name = match filename.strip_suffix(".zst") {
                Some(base) if !base.is_empty() => base.to_string(),
                _ => filename,
            };
            (name, out)
        }
        None if filename.ends_with(".zst") => (filename, content),
        None => (format!("{filename}.zst"), content),
    }
}

fn free_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|i| dir.join(format!("{stem}-{i}{ext}")))
        .find(|p| !p.exists())
        .expect("free file name")
}

pub struct SessionStore {
    sessions: Vec<Session>,
    out_dir: Option<PathBuf>,
    disk: Option<SessionDisk>,
}

impl SessionStore {
    /// Files are written to `out_dir`, sessions kept in its `sessions/`
    /// folder (neither when `None`).
    pub fn new(out_dir: Option<PathBuf>) -> Self {
        Self {
            sessions: Vec::new(),
            disk: out_dir.as_deref().map(SessionDisk::open),
            out_dir,
        }
    }

    fn find(&self, tag: u16) -> Option<usize> {
        self.sessions.iter().position(|s| s.tag == tag)
    }

    /// The session of `tag`, created if needed. A new session is taken
    /// back from disk by its tag when `by_tag` (not when a META is about to
    /// give its session_id).
    fn get_or_create(&mut self, tag: u16, by_tag: bool, now: u64, out: &mut Vec<RxEvent>) -> usize {
        if let Some(i) = self.find(tag) {
            return i;
        }
        if self.sessions.len() >= MAX_SESSIONS {
            let (i, _) = self
                .sessions
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.last_activity)
                .expect("sessions");
            self.end(i, EndReason::Timeout, now, out);
            self.sessions.remove(i);
        }
        self.sessions.push(Session::new(tag, now));
        let i = self.sessions.len() - 1;
        let restored = by_tag
            .then(|| self.disk.as_ref()?.find_by_tag(tag))
            .flatten()
            .and_then(|id| self.disk.as_ref()?.load(id));
        if let Some(r) = restored {
            let h = r.header.clone();
            out.push(meta_event(&h, now));
            self.sessions[i].header = Some(h);
            self.attach(i, now, out);
        }
        i
    }

    /// The session `i` just got its header: take back what the disk holds
    /// for its session_id, then write what it holds and the disk lacks.
    fn attach(&mut self, i: usize, now: u64, out: &mut Vec<RxEvent>) {
        let Some(disk) = &self.disk else {
            return;
        };
        let s = &mut self.sessions[i];
        let Some(h) = s.header.clone() else {
            return;
        };
        let restored = disk.load(h.session_id);
        let on_disk: std::collections::HashSet<u32> = restored
            .as_ref()
            .map(|r| r.packets.keys().copied().collect())
            .unwrap_or_default();
        let new: Vec<(u32, Vec<u8>)> = s
            .packets
            .iter()
            .filter(|(esi, b)| !on_disk.contains(esi) && !b.is_empty())
            .map(|(&e, b)| (e, b.clone()))
            .collect();
        match &restored {
            Some(r) if r.complete() => {}
            Some(_) => disk.append(h.session_id, new.iter().map(|(e, b)| (*e, b.as_slice()))),
            None => {
                disk.write_meta(&h, None);
                disk.append(h.session_id, new.iter().map(|(e, b)| (*e, b.as_slice())));
            }
        }
        let Some(r) = restored else {
            return;
        };
        let any = !r.packets.is_empty();
        for (esi, bytes) in r.packets {
            if s.packets.len() < MAX_ESIS {
                s.packets.entry(esi).or_insert(bytes);
            }
        }
        if any {
            let mut esis: Vec<u32> = s.packets.keys().copied().collect();
            esis.sort_unstable();
            out.push(RxEvent::SessionRestored {
                session: s.tag,
                session_id: h.session_id,
                esis,
                at_s: at(now),
            });
        }
        if let Some(f) = r.file {
            s.state = State::Complete;
            s.packets.values_mut().for_each(|v| *v = Vec::new());
            out.push(RxEvent::FileComplete {
                session_id: h.session_id,
                path: f.path,
                filename: f.filename,
                callsign: f.callsign,
                bytes: f.bytes,
                at_s: at(now),
            });
        }
    }

    /// State of the session of CTRL tag `tag`.
    pub fn state(&self, tag: u16) -> Option<State> {
        self.find(tag).map(|i| self.sessions[i].state)
    }

    /// The session already holds `esi`, or no longer needs codewords.
    pub fn has(&self, tag: u16, esi: u32) -> bool {
        self.find(tag).is_some_and(|i| {
            let s = &self.sessions[i];
            s.state != State::Collecting || s.packets.contains_key(&esi)
        })
    }

    pub fn unique(&self, tag: u16) -> u32 {
        self.find(tag).map_or(0, |i| self.sessions[i].unique())
    }

    /// A DATA codeword of session `tag`, carried by an SF of Es/N0
    /// `snr_db` (dB, NaN if unknown).
    pub fn add_cw(
        &mut self,
        tag: u16,
        esi: u32,
        bytes: &[u8],
        snr_db: f64,
        now: u64,
        out: &mut Vec<RxEvent>,
    ) {
        let i = self.get_or_create(tag, true, now, out);
        let s = &mut self.sessions[i];
        s.last_activity = now;
        if s.packets.contains_key(&esi) || s.packets.len() >= MAX_ESIS {
            return;
        }
        // A codeword of another symbol size (a 16-bit tag shared with
        // another session) never enters the RaptorQ decoder.
        if s.header
            .as_ref()
            .is_some_and(|h| bytes.len() != usize::from(h.t_bytes))
        {
            return;
        }
        if let (Some(disk), Some(h), State::Collecting) = (&self.disk, &s.header, s.state) {
            disk.append(h.session_id, [(esi, bytes)]);
        }
        // A complete session only counts the ESI.
        let kept = if s.state == State::Collecting {
            bytes.to_vec()
        } else {
            Vec::new()
        };
        s.packets.insert(esi, kept);
        out.push(RxEvent::CwDecoded {
            session: tag,
            session_id: s.header.as_ref().map(|h| h.session_id),
            esi,
            snr_db: snr_db.is_finite().then_some(snr_db),
            at_s: at(now),
        });
        out.push(RxEvent::Progress {
            session: tag,
            unique_esi: s.unique(),
            k: s.k(),
            at_s: at(now),
        });
        self.try_finish(i, now, out);
    }

    /// The AppHeader of a META codeword.
    pub fn add_meta(&mut self, header: AppHeader, now: u64, out: &mut Vec<RxEvent>) {
        let tag = (header.session_id & 0xFFFF) as u16;
        if let Some(i) = self.find(tag) {
            let other = self.sessions[i]
                .header
                .as_ref()
                .is_some_and(|h| h.session_id != header.session_id);
            if other {
                self.end(i, EndReason::SessionChange, now, out);
                self.sessions.remove(i);
            }
        }
        let i = self.get_or_create(tag, false, now, out);
        let s = &mut self.sessions[i];
        s.last_activity = now;
        if s.header.is_some() {
            return;
        }
        out.push(meta_event(&header, now));
        // Codewords collected by tag before META that are not of its symbol
        // size belong to another session.
        let t = usize::from(header.t_bytes);
        s.packets.retain(|_, b| b.len() == t);
        s.header = Some(header);
        self.attach(i, now, out);
        let s = &self.sessions[i];
        out.push(RxEvent::Progress {
            session: tag,
            unique_esi: s.unique(),
            k: s.k(),
            at_s: at(now),
        });
        self.try_finish(i, now, out);
    }

    /// EOT or LAST_SF of session `tag` decoded.
    pub fn burst_end(&mut self, tag: u16, reason: EndReason, now: u64, out: &mut Vec<RxEvent>) {
        let Some(i) = self.find(tag) else {
            return;
        };
        if self.sessions[i].burst_ended {
            return;
        }
        self.sessions[i].tried_at = 0;
        self.try_finish(i, now, out);
        self.end(i, reason, now, out);
        self.sessions[i].burst_ended = true;
    }

    /// Drop the sessions silent for [`SESSION_TIMEOUT_S`] at `now`.
    pub fn expire(&mut self, now: u64, out: &mut Vec<RxEvent>) {
        let limit = (SESSION_TIMEOUT_S * FS) as u64;
        let mut i = 0;
        while i < self.sessions.len() {
            if now.saturating_sub(self.sessions[i].last_activity) > limit {
                if !self.sessions[i].burst_ended {
                    self.end(i, EndReason::Timeout, now, out);
                }
                self.sessions.remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// End of the input: every session still open ends.
    pub fn finish(&mut self, now: u64, out: &mut Vec<RxEvent>) {
        for i in 0..self.sessions.len() {
            if !self.sessions[i].burst_ended {
                self.end(i, EndReason::StreamEnd, now, out);
                self.sessions[i].burst_ended = true;
            }
        }
    }

    fn end(&self, i: usize, reason: EndReason, now: u64, out: &mut Vec<RxEvent>) {
        let s = &self.sessions[i];
        out.push(RxEvent::BurstEnd {
            session: s.tag,
            reason,
            complete: s.state == State::Complete,
            unique_esi: s.unique(),
            k: s.k(),
            at_s: at(now),
        });
    }

    /// RaptorQ once K unique ESIs are in and the count grew since the last
    /// failed attempt.
    fn try_finish(&mut self, i: usize, now: u64, out: &mut Vec<RxEvent>) {
        let s = &mut self.sessions[i];
        let Some(h) = s.header.clone() else {
            return;
        };
        let n = s.packets.len();
        if s.state != State::Collecting || n < usize::from(h.k_symbols) || n <= s.tried_at {
            return;
        }
        let Some(env) = try_decode(&s.packets, h.file_size, u16::from(h.t_bytes)) else {
            s.tried_at = n;
            return;
        };
        let Ok(env) = PayloadEnvelope::decode(&env) else {
            s.state = State::Corrupt;
            return;
        };
        s.state = State::Complete;
        // The file is complete: the codeword bytes are no longer needed,
        // the ESIs stay to count the surplus.
        s.packets.values_mut().for_each(|v| *v = Vec::new());
        let (filename, content) = file_to_save(h.mime_type, env.filename, env.content);
        let path = match &self.out_dir {
            Some(dir) => {
                let p = free_path(dir, &sanitize_filename(&filename));
                match std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&p, &content)) {
                    Ok(()) => p.display().to_string(),
                    Err(_) => String::new(),
                }
            }
            None => String::new(),
        };
        if let Some(disk) = &self.disk {
            let file = SavedFile {
                path: path.clone(),
                filename: filename.clone(),
                callsign: env.callsign.clone(),
                bytes: content.len(),
            };
            disk.write_meta(&h, Some(&file));
        }
        out.push(RxEvent::FileComplete {
            session_id: h.session_id,
            path,
            filename,
            callsign: env.callsign,
            bytes: content.len(),
            at_s: at(now),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_framing::app_header::encode_meta_payload;
    use v5_framing::raptorq_codec::encode_packets;

    fn setup(n_bytes: usize) -> (AppHeader, Vec<Vec<u8>>, Vec<u8>) {
        let content: Vec<u8> = (0..n_bytes).map(|i| (i * 7 + 3) as u8).collect();
        let env = PayloadEnvelope::new("a/b.txt", "CALL", content.clone())
            .unwrap()
            .encode();
        let t: u16 = 64;
        let packets = encode_packets(&env, t, 30);
        let h = AppHeader {
            session_id: 0xDEAD_BEEF,
            file_size: env.len() as u32,
            k_symbols: env.len().div_ceil(t as usize) as u16,
            t_bytes: t as u8,
            mode_code: 3,
            mime_type: 0,
            hash_short: 0,
        };
        let _ = encode_meta_payload(&h, 144);
        (h, packets, content)
    }

    #[test]
    fn a_zstd_file_is_saved_decompressed() {
        let text = b"hello hello hello hello hello".repeat(40);
        let packed = zstd::encode_all(text.as_slice(), 19).unwrap();
        let (name, bytes) = file_to_save(mime::ZSTD, "notes.txt".into(), packed.clone());
        assert_eq!(
            (name.as_str(), bytes.as_slice()),
            ("notes.txt", text.as_slice())
        );
        let (name, _) = file_to_save(mime::ZSTD, "notes.txt.zst".into(), packed);
        assert_eq!(name, "notes.txt");
        // Not zstd after all: kept as received, marked .zst.
        let (name, bytes) = file_to_save(mime::ZSTD, "x.bin".into(), b"plain".to_vec());
        assert_eq!(
            (name.as_str(), bytes.as_slice()),
            ("x.bin.zst", &b"plain"[..])
        );
        // Other mime types are saved as received.
        let (name, bytes) = file_to_save(mime::BINARY, "a.zst".into(), b"z".to_vec());
        assert_eq!((name.as_str(), bytes.as_slice()), ("a.zst", &b"z"[..]));
    }

    fn names(ev: &[RxEvent]) -> Vec<&'static str> {
        ev.iter().map(|e| e.name()).collect()
    }

    #[test]
    fn reassembles_once_k_unique_esis_are_in() {
        let (h, packets, content) = setup(1000);
        let dir = std::env::temp_dir().join(format!("v5-store-{}", std::process::id()));
        let mut st = SessionStore::new(Some(dir.clone()));
        let mut ev = Vec::new();
        let tag = 0xBEEF;
        // Before META: collected, no file.
        for (esi, p) in packets.iter().enumerate().skip(1).take(5) {
            st.add_cw(tag, esi as u32, p, 12.0, 100, &mut ev);
            st.add_cw(tag, esi as u32, p, 12.0, 100, &mut ev); // duplicate
        }
        assert_eq!(st.unique(tag), 5);
        assert_eq!(names(&ev).iter().filter(|&&n| n == "CwDecoded").count(), 5);
        st.add_meta(h.clone(), 200, &mut ev);
        assert!(names(&ev).contains(&"MetaRecovered"));
        for (esi, p) in packets.iter().enumerate().skip(6) {
            st.add_cw(tag, esi as u32, p, 12.0, 300, &mut ev);
        }
        let file = ev.iter().find_map(|e| match e {
            RxEvent::FileComplete { path, filename, .. } => Some((path.clone(), filename.clone())),
            _ => None,
        });
        let (path, filename) = file.expect("file complete");
        assert_eq!(filename, "a/b.txt");
        assert_eq!(std::fs::read(&path).unwrap(), content);
        assert_eq!(st.state(tag), Some(State::Complete));
        assert!(st.has(tag, 0), "complete session needs nothing more");
        // Surplus ESIs after completion are counted, not kept.
        let n = st.unique(tag);
        ev.clear();
        st.add_cw(tag, 1000, &packets[0], 12.0, 350, &mut ev);
        st.add_cw(tag, 1000, &packets[0], 12.0, 350, &mut ev);
        assert_eq!(names(&ev), ["CwDecoded", "Progress"]);
        assert_eq!(st.unique(tag), n + 1);
        assert!(st.sessions[0].packets.values().all(Vec::is_empty));
        ev.clear();
        st.burst_end(tag, EndReason::Eot, 400, &mut ev);
        assert!(matches!(
            ev[0],
            RxEvent::BurstEnd {
                complete: true,
                reason: EndReason::Eot,
                ..
            }
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A file sent in two parts, the second long after the first and to a
    /// new store (application restarted): the blocks add up.
    #[test]
    fn a_known_session_adds_to_the_blocks_received_before() {
        let (h, packets, content) = setup(1000);
        let k = usize::from(h.k_symbols);
        let dir = tempfile::tempdir().unwrap();
        let tag = 0xBEEF;
        let mut ev = Vec::new();
        {
            let mut st = SessionStore::new(Some(dir.path().to_path_buf()));
            st.add_cw(tag, 0, &packets[0], 12.0, 0, &mut ev);
            st.add_meta(h.clone(), 0, &mut ev);
            for (esi, p) in packets.iter().enumerate().take(k / 2).skip(1) {
                st.add_cw(tag, esi as u32, p, 12.0, 10, &mut ev);
            }
            st.expire(10 + 100 * (SESSION_TIMEOUT_S * FS) as u64, &mut ev);
            assert_eq!(st.state(tag), None, "left memory");
        }
        // Second part, META first.
        let mut st = SessionStore::new(Some(dir.path().to_path_buf()));
        ev.clear();
        st.add_meta(h.clone(), 0, &mut ev);
        assert_eq!(st.unique(tag), (k / 2) as u32, "earlier blocks taken back");
        let restored = ev.iter().find_map(|e| match e {
            RxEvent::SessionRestored { esis, .. } => Some(esis.clone()),
            _ => None,
        });
        assert_eq!(
            restored,
            Some((0..(k / 2) as u32).collect()),
            "the grid gets them"
        );
        assert_eq!(
            names(&ev),
            ["MetaRecovered", "SessionRestored", "Progress"],
            "grid filled before the count"
        );
        for (esi, p) in packets.iter().enumerate().skip(k / 2) {
            st.add_cw(tag, esi as u32, p, 12.0, 10, &mut ev);
        }
        let path = ev.iter().find_map(|e| match e {
            RxEvent::FileComplete { path, .. } => Some(path.clone()),
            _ => None,
        });
        assert_eq!(std::fs::read(path.expect("complete")).unwrap(), content);

        // Met again, without META this time: the tag finds it on disk and
        // the file is given again.
        let mut st = SessionStore::new(Some(dir.path().to_path_buf()));
        ev.clear();
        st.add_cw(tag, 5000, &packets[0], 12.0, 0, &mut ev);
        assert_eq!(st.state(tag), Some(State::Complete));
        assert!(names(&ev).contains(&"MetaRecovered"));
        assert!(names(&ev).contains(&"FileComplete"));
    }

    /// Blocks received by tag only (META missed) are written once the
    /// META of a later burst names the session.
    #[test]
    fn blocks_before_meta_reach_the_disk() {
        let (h, packets, _) = setup(1000);
        let dir = tempfile::tempdir().unwrap();
        let tag = 0xBEEF;
        let mut ev = Vec::new();
        {
            let mut st = SessionStore::new(Some(dir.path().to_path_buf()));
            for esi in 0..3u32 {
                st.add_cw(tag, esi, &packets[esi as usize], 12.0, 0, &mut ev);
            }
            st.add_meta(h.clone(), 0, &mut ev);
        }
        let mut st = SessionStore::new(Some(dir.path().to_path_buf()));
        st.add_meta(h, 0, &mut ev);
        assert_eq!(st.unique(tag), 3);
    }

    /// A META naming another session with the same tag does not take back
    /// the session on disk.
    #[test]
    fn another_session_with_the_same_tag_starts_empty() {
        let (h, packets, _) = setup(1000);
        let dir = tempfile::tempdir().unwrap();
        let mut ev = Vec::new();
        {
            let mut st = SessionStore::new(Some(dir.path().to_path_buf()));
            st.add_meta(h.clone(), 0, &mut ev);
            st.add_cw(0xBEEF, 1, &packets[1], 12.0, 0, &mut ev);
        }
        let mut other = h.clone();
        other.session_id = 0x1234_BEEF;
        let mut st = SessionStore::new(Some(dir.path().to_path_buf()));
        st.add_meta(other, 0, &mut ev);
        assert_eq!(st.unique(0xBEEF), 0);
    }

    /// Codewords of another symbol size under the same tag, before or after
    /// META, are not kept; the file still decodes.
    #[test]
    fn codewords_of_another_size_are_ignored() {
        let (h, packets, content) = setup(1000);
        let mut st = SessionStore::new(None);
        let mut ev = Vec::new();
        let tag = 0xBEEF;
        let wrong = vec![0u8; usize::from(h.t_bytes) + 8];
        st.add_cw(tag, 0, &wrong, 12.0, 0, &mut ev);
        assert_eq!(st.unique(tag), 1, "size unknown before META");
        st.add_meta(h.clone(), 0, &mut ev);
        assert_eq!(st.unique(tag), 0, "dropped once META gives T");
        st.add_cw(tag, 1, &wrong, 12.0, 0, &mut ev);
        assert_eq!(st.unique(tag), 0);
        for (esi, p) in packets.iter().enumerate() {
            st.add_cw(tag, esi as u32, p, 12.0, 0, &mut ev);
        }
        let got = ev.iter().find_map(|e| match e {
            RxEvent::FileComplete { bytes, .. } => Some(*bytes),
            _ => None,
        });
        assert_eq!(got, Some(content.len()));
    }

    #[test]
    fn session_change_and_timeout() {
        let (h, packets, _) = setup(500);
        let mut st = SessionStore::new(None);
        let mut ev = Vec::new();
        st.add_meta(h.clone(), 0, &mut ev);
        st.add_cw(0xBEEF, 0, &packets[0], f64::NAN, 0, &mut ev);
        let mut h2 = h.clone();
        h2.session_id = 0x1234_BEEF;
        ev.clear();
        st.add_meta(h2, 10, &mut ev);
        assert!(matches!(
            ev[0],
            RxEvent::BurstEnd {
                reason: EndReason::SessionChange,
                ..
            }
        ));
        assert_eq!(st.unique(0xBEEF), 0);
        st.add_cw(0xBEEF, 3, &packets[3], f64::NAN, 10, &mut ev);
        ev.clear();
        st.expire(10 + (SESSION_TIMEOUT_S * FS) as u64, &mut ev);
        assert!(ev.is_empty(), "not yet");
        st.expire(11 + (SESSION_TIMEOUT_S * FS) as u64, &mut ev);
        assert!(matches!(
            ev[0],
            RxEvent::BurstEnd {
                reason: EndReason::Timeout,
                complete: false,
                ..
            }
        ));
        assert_eq!(st.state(0xBEEF), None);
    }
}

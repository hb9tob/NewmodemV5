//! Application-layer header (session metadata) carried in meta segments.
//!
//! Layout (17 bytes):
//! ```text
//!   session_id  : 4 B  — session identifier (hash/seed, multi-round merge key)
//!   file_size   : 4 B  — total payload size in bytes
//!   k_symbols   : 2 B  — RaptorQ source-symbol count (convergence threshold)
//!   t_bytes     : 1 B  — RaptorQ symbol size index (table lookup)
//!   mode_code   : 1 B  — modem profile code (sanity check)
//!   mime_type   : 1 B  — payload content type (0=binary, 1=text, 2=image/avif, …)
//!   hash_short  : 2 B  — truncated content hash (rapid identity + integrity check)
//!   crc16       : 2 B  — CCITT-FALSE over preceding 15 bytes
//! ```
//!
//! One `AppHeader` is transmitted via a dedicated "meta segment" of one LDPC
//! codeword. The header is **replicated `COPIES` times** inside the codeword's
//! info payload (each copy including its own CRC16) so that a single valid
//! copy suffices to recover the session metadata. This is cheap insurance
//! against LLR soft-failure at the edge of LDPC convergence.

use crate::crc::crc16;

/// Deterministic 32-bit session identifier of `content` cut into RaptorQ
/// symbols of `t_bytes` bytes. Same (content, T) → same session_id, so
/// retransmissions merge, also across profiles of the same LDPC rate (they
/// carry the same bytes at the same ESI); another content or T → another
/// session.
///
/// FNV-1a 32-bit over the T byte followed by the content: T goes through
/// the hash, so every bit depends on it, the low 16 bits (the CTRL tag)
/// included. The same file sent with two symbol sizes therefore gets two
/// CTRL tags, and their codewords (of different sizes) never merge.
pub fn compute_session_id(content: &[u8], t_bytes: u8) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for &b in std::iter::once(&t_bytes).chain(content) {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Serialized size of one AppHeader, including trailing CRC16.
pub const APP_HEADER_SIZE: usize = 17;

/// Number of redundant copies packed into a meta codeword payload.
pub const APP_HEADER_COPIES: usize = 4;

/// MIME type tag transmitted in the header.
pub mod mime {
    pub const BINARY: u8 = 0;
    pub const TEXT: u8 = 1;
    pub const IMAGE_AVIF: u8 = 2;
    pub const IMAGE_JPEG: u8 = 3;
    pub const IMAGE_PNG: u8 = 4;
    /// Zstd-compressed payload (the "arbitrary file" case). RX decompresses
    /// then saves with the envelope's filename, without the `.zst` suffix.
    pub const ZSTD: u8 = 5;
}

/// Parsed session-level header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppHeader {
    pub session_id: u32,
    pub file_size: u32,
    pub k_symbols: u16,
    pub t_bytes: u8,
    pub mode_code: u8,
    pub mime_type: u8,
    pub hash_short: u16,
}

impl AppHeader {
    /// Serialize to 17 bytes: 15 B fields + CRC16 CCITT-FALSE.
    pub fn to_bytes(&self) -> [u8; APP_HEADER_SIZE] {
        let mut buf = [0u8; APP_HEADER_SIZE];
        buf[0..4].copy_from_slice(&self.session_id.to_be_bytes());
        buf[4..8].copy_from_slice(&self.file_size.to_be_bytes());
        buf[8..10].copy_from_slice(&self.k_symbols.to_be_bytes());
        buf[10] = self.t_bytes;
        buf[11] = self.mode_code;
        buf[12] = self.mime_type;
        buf[13..15].copy_from_slice(&self.hash_short.to_be_bytes());
        let crc = crc16(&buf[0..15]);
        buf[15..17].copy_from_slice(&crc.to_be_bytes());
        buf
    }

    /// Deserialize from exactly 17 bytes. Returns None if CRC16 fails.
    pub fn from_bytes(buf: &[u8; APP_HEADER_SIZE]) -> Option<Self> {
        let expected = crc16(&buf[0..15]);
        let got = u16::from_be_bytes([buf[15], buf[16]]);
        if expected != got {
            return None;
        }
        Some(AppHeader {
            session_id: u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]),
            file_size: u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
            k_symbols: u16::from_be_bytes([buf[8], buf[9]]),
            t_bytes: buf[10],
            mode_code: buf[11],
            mime_type: buf[12],
            hash_short: u16::from_be_bytes([buf[13], buf[14]]),
        })
    }
}

/// Fill a meta codeword info payload of `payload_size` bytes with `APP_HEADER_COPIES`
/// redundant copies of the serialized header, then zero-pad the remainder.
///
/// Panics if `payload_size < APP_HEADER_SIZE * APP_HEADER_COPIES` (safety check:
/// the current LDPC rate-1/2 payload of 144 B fits 4 × 17 = 68 B plus 76 B pad).
pub fn encode_meta_payload(header: &AppHeader, payload_size: usize) -> Vec<u8> {
    let needed = APP_HEADER_SIZE * APP_HEADER_COPIES;
    assert!(
        payload_size >= needed,
        "payload_size {payload_size} < {needed} (need {APP_HEADER_COPIES} redundant copies)"
    );
    let bytes = header.to_bytes();
    let mut out = vec![0u8; payload_size];
    for c in 0..APP_HEADER_COPIES {
        let off = c * APP_HEADER_SIZE;
        out[off..off + APP_HEADER_SIZE].copy_from_slice(&bytes);
    }
    out
}

/// Recover an `AppHeader` from a meta codeword info payload by trying each of the
/// `APP_HEADER_COPIES` redundant copies and returning the first with a valid CRC16.
///
/// Returns `None` if no copy validates (meta codeword too corrupted).
pub fn decode_meta_payload(payload: &[u8]) -> Option<AppHeader> {
    if payload.len() < APP_HEADER_SIZE * APP_HEADER_COPIES {
        return None;
    }
    for c in 0..APP_HEADER_COPIES {
        let off = c * APP_HEADER_SIZE;
        let mut buf = [0u8; APP_HEADER_SIZE];
        buf.copy_from_slice(&payload[off..off + APP_HEADER_SIZE]);
        if let Some(h) = AppHeader::from_bytes(&buf) {
            return Some(h);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same (content, T) gives the same id; for one content, the three
    /// symbol sizes (LDPC 1/2, 3/4, 5/6) give three different CTRL tags
    /// (low 16 bits), for any of a set of contents.
    #[test]
    fn session_id_ctrl_tag_follows_the_symbol_size() {
        for n in [0usize, 1, 100, 6225, 60_000] {
            let content: Vec<u8> = (0..n).map(|i| (i * 31 + n) as u8).collect();
            assert_eq!(
                compute_session_id(&content, 216),
                compute_session_id(&content, 216)
            );
            let mut tags: Vec<u16> = [144u8, 216, 240]
                .iter()
                .map(|&t| compute_session_id(&content, t) as u16)
                .collect();
            tags.sort_unstable();
            tags.dedup();
            assert_eq!(tags.len(), 3, "content of {n} bytes");
        }
        let a = compute_session_id(b"file A", 144);
        assert_ne!(a, compute_session_id(b"file B", 144));
    }

    fn sample_header() -> AppHeader {
        AppHeader {
            session_id: 0xDEAD_BEEF,
            file_size: 818,
            k_symbols: 1152,
            t_bytes: 144,
            mode_code: 0xA5,
            mime_type: mime::IMAGE_AVIF,
            hash_short: 0xCAFE,
        }
    }

    #[test]
    fn roundtrip() {
        let h = sample_header();
        let bytes = h.to_bytes();
        let h2 = AppHeader::from_bytes(&bytes).expect("CRC valid");
        assert_eq!(h, h2);
    }

    #[test]
    fn bad_crc_rejected() {
        let h = sample_header();
        let mut bytes = h.to_bytes();
        bytes[0] ^= 0x01; // flip a bit in session_id
        assert!(
            AppHeader::from_bytes(&bytes).is_none(),
            "CRC should fail after data corruption"
        );
    }

    #[test]
    fn meta_payload_roundtrip_clean() {
        let h = sample_header();
        let payload = encode_meta_payload(&h, 144);
        let decoded = decode_meta_payload(&payload).expect("should decode");
        assert_eq!(h, decoded);
    }

    #[test]
    fn meta_payload_recovers_from_one_copy_corrupt() {
        let h = sample_header();
        let mut payload = encode_meta_payload(&h, 144);
        // Corrupt the first copy entirely
        for b in &mut payload[0..APP_HEADER_SIZE] {
            *b = 0xFF;
        }
        let decoded = decode_meta_payload(&payload).expect("should recover from copy 1..4");
        assert_eq!(h, decoded);
    }

    #[test]
    fn meta_payload_fails_when_all_copies_corrupt() {
        let h = sample_header();
        let mut payload = encode_meta_payload(&h, 144);
        for b in payload.iter_mut().take(APP_HEADER_SIZE * APP_HEADER_COPIES) {
            *b = 0x55;
        }
        assert!(decode_meta_payload(&payload).is_none());
    }
}

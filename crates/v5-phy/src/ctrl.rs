//! CTRL block (spec section 6): 32 PN sync symbols followed by 12 payload
//! bytes, Golay(24,12) x 8 -> 192 bits -> 96 QPSK symbols.
//!
//! Payload layout (big-endian):
//! ```text
//!   fmt_version 1 B (= 5) | profile_index 1 B | flags 1 B |
//!   session_id 2 B | base_esi 3 B | sf_counter 2 B | reserved 1 B | crc8 1 B
//! ```
//! Superframes of the connected mode (`docs/V5_CONNECTED_SPEC.md` section 5)
//! have fmt_version 6 and carry their number of codewords in `reserved`.
//! Bit order: the 96 payload bits are taken MSB first, byte 0 first, and cut
//! into eight 12-bit Golay information words; each 24-bit codeword
//! (`info << 12 | parity`) is emitted MSB first; bit pairs map to the
//! `v5-dsp` Gray QPSK at the outer-ring radius. `reserved` is sent as 0 in
//! broadcast.
//! CRC-8: polynomial 0x07, init 0xFF, no reflection, over bytes 0..11.

use v5_dsp::constellation::qpsk_gray;
use v5_dsp::golay::{golay_decode, golay_encode};
use v5_dsp::types::Complex64;

use crate::pn::ctrl_sync;
use crate::profile::{Profile, CTRL_PAYLOAD_SYMS};

/// Frame format version of the broadcast superframes.
pub const FMT_VERSION: u8 = 5;
/// Frame format version of the superframes of the connected mode.
pub const FMT_VERSION_CONNECTED: u8 = 6;
/// CTRL payload length in bytes.
pub const CTRL_BYTES: usize = 12;
/// CTRL payload length in coded bits.
pub const CTRL_CODED_BITS: usize = 2 * CTRL_PAYLOAD_SYMS;
/// Largest `base_esi` (24 bits).
pub const BASE_ESI_MAX: u32 = (1 << 24) - 1;

/// CW 0 of the superframe is the META codeword.
pub const FLAG_META: u8 = 1 << 0;
/// Last superframe of the burst.
pub const FLAG_LAST_SF: u8 = 1 << 1;
/// End-of-transmission block (no codewords follow).
pub const FLAG_EOT: u8 = 1 << 2;

/// The two kinds of superframe, told apart by `fmt_version`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtrlFormat {
    /// The profile's N codewords, plus META when flagged.
    Broadcast,
    /// `n_cw` codewords, never META.
    Connected { n_cw: u8 },
}

/// Decoded CTRL payload fields (`crc8` is implicit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CtrlPayload {
    pub profile_index: u8,
    pub flags: u8,
    pub session_id: u16,
    /// RaptorQ ESI of the first DATA codeword of the superframe (24 bits).
    pub base_esi: u32,
    pub sf_counter: u16,
    pub format: CtrlFormat,
}

/// Why a CTRL payload was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtrlError {
    /// A Golay word had more than 3 bit errors.
    Golay,
    Crc,
    FmtVersion(u8),
}

/// CRC-8, polynomial 0x07, init 0xFF.
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0xFF;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

impl CtrlPayload {
    pub fn has_flag(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    /// Serialise to the 12-byte layout. Panics if `base_esi` exceeds 24 bits.
    pub fn to_bytes(&self) -> [u8; CTRL_BYTES] {
        assert!(self.base_esi <= BASE_ESI_MAX, "base_esi exceeds 24 bits");
        let mut b = [0u8; CTRL_BYTES];
        (b[0], b[10]) = match self.format {
            CtrlFormat::Broadcast => (FMT_VERSION, 0),
            CtrlFormat::Connected { n_cw } => (FMT_VERSION_CONNECTED, n_cw),
        };
        b[1] = self.profile_index;
        b[2] = self.flags;
        b[3..5].copy_from_slice(&self.session_id.to_be_bytes());
        b[5..8].copy_from_slice(&self.base_esi.to_be_bytes()[1..]);
        b[8..10].copy_from_slice(&self.sf_counter.to_be_bytes());
        b[11] = crc8(&b[..11]);
        b
    }

    /// Parse the 12-byte layout, checking CRC and format version.
    pub fn from_bytes(b: &[u8; CTRL_BYTES]) -> Result<Self, CtrlError> {
        if crc8(&b[..11]) != b[11] {
            return Err(CtrlError::Crc);
        }
        let format = match b[0] {
            FMT_VERSION => CtrlFormat::Broadcast,
            FMT_VERSION_CONNECTED => CtrlFormat::Connected { n_cw: b[10] },
            v => return Err(CtrlError::FmtVersion(v)),
        };
        Ok(Self {
            profile_index: b[1],
            flags: b[2],
            session_id: u16::from_be_bytes([b[3], b[4]]),
            base_esi: u32::from_be_bytes([0, b[5], b[6], b[7]]),
            sf_counter: u16::from_be_bytes([b[8], b[9]]),
            format,
        })
    }

    /// Golay-encode to the 192 coded bits (one bit per byte, 0/1).
    pub fn to_coded_bits(&self) -> Vec<u8> {
        golay_encode_bytes(&self.to_bytes())
    }

    /// Decode 192 hard bits (0/1). Returns the payload and the number of
    /// bit errors the Golay decoder corrected.
    pub fn from_coded_bits(bits: &[u8]) -> Result<(Self, u32), CtrlError> {
        let (bytes, corrected) = golay_decode_bits(bits)?;
        Ok((Self::from_bytes(&bytes)?, corrected))
    }

    /// The 96 payload symbols at the outer-ring radius of `profile`.
    pub fn payload_symbols(&self, profile: &Profile) -> Vec<Complex64> {
        let r = profile.r_out();
        qpsk_gray()
            .map_bits(&self.to_coded_bits())
            .into_iter()
            .map(|s| s * r)
            .collect()
    }

    /// The full 128-symbol CTRL block: sync then payload.
    pub fn block_symbols(&self, profile: &Profile) -> Vec<Complex64> {
        let mut out = ctrl_sync(profile);
        out.extend(self.payload_symbols(profile));
        out
    }
}

/// 12 bytes -> eight Golay(24,12) codewords -> 192 bits.
fn golay_encode_bytes(bytes: &[u8; CTRL_BYTES]) -> Vec<u8> {
    let mut out = Vec::with_capacity(CTRL_CODED_BITS);
    // Three bytes hold two 12-bit information words.
    for chunk in bytes.chunks_exact(3) {
        let v = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | chunk[2] as u32;
        for info in [(v >> 12) as u16, (v & 0xFFF) as u16] {
            let cw = golay_encode(info);
            out.extend((0..24).rev().map(|i| ((cw >> i) & 1) as u8));
        }
    }
    out
}

/// 192 bits -> eight Golay codewords -> 12 bytes, with the corrected-bit
/// count.
fn golay_decode_bits(bits: &[u8]) -> Result<([u8; CTRL_BYTES], u32), CtrlError> {
    assert_eq!(bits.len(), CTRL_CODED_BITS);
    let mut infos = [0u16; 8];
    let mut corrected = 0;
    for (w, chunk) in bits.chunks_exact(24).enumerate() {
        let rx = chunk
            .iter()
            .fold(0u32, |acc, &b| (acc << 1) | (b & 1) as u32);
        let info = golay_decode(rx).ok_or(CtrlError::Golay)?;
        corrected += (golay_encode(info) ^ rx).count_ones();
        infos[w] = info;
    }
    let mut bytes = [0u8; CTRL_BYTES];
    for (pair, out) in infos.chunks_exact(2).zip(bytes.chunks_exact_mut(3)) {
        let v = ((pair[0] as u32) << 12) | pair[1] as u32;
        out.copy_from_slice(&v.to_be_bytes()[1..]);
    }
    Ok((bytes, corrected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::family::FM_FAMILY;
    use crate::profile::CTRL_SYMS;

    fn sample() -> CtrlPayload {
        CtrlPayload {
            profile_index: 5,
            flags: FLAG_META | FLAG_LAST_SF,
            session_id: 0xBEEF,
            base_esi: 0x12_3456,
            sf_counter: 0x0102,
            format: CtrlFormat::Broadcast,
        }
    }

    #[test]
    fn connected_format_carries_the_codeword_count() {
        let c = CtrlPayload {
            format: CtrlFormat::Connected { n_cw: 19 },
            ..sample()
        };
        let b = c.to_bytes();
        assert_eq!((b[0], b[10]), (6, 19));
        assert_eq!(CtrlPayload::from_bytes(&b), Ok(c));
    }

    #[test]
    fn crc8_check_value() {
        assert_eq!(crc8(b"123456789"), 0xFB);
    }

    #[test]
    fn byte_layout() {
        let b = sample().to_bytes();
        assert_eq!(
            &b[..11],
            &[5, 5, 3, 0xBE, 0xEF, 0x12, 0x34, 0x56, 0x01, 0x02, 0]
        );
        assert_eq!(b[11], crc8(&b[..11]));
    }

    #[test]
    fn bytes_round_trip() {
        let c = sample();
        assert_eq!(CtrlPayload::from_bytes(&c.to_bytes()), Ok(c));
    }

    #[test]
    fn crc_and_version_rejected() {
        let mut b = sample().to_bytes();
        b[3] ^= 0x10;
        assert_eq!(CtrlPayload::from_bytes(&b), Err(CtrlError::Crc));
        let mut b = sample().to_bytes();
        b[0] = 4;
        b[11] = crc8(&b[..11]);
        assert_eq!(CtrlPayload::from_bytes(&b), Err(CtrlError::FmtVersion(4)));
    }

    #[test]
    fn coded_round_trip_clean() {
        let c = sample();
        let bits = c.to_coded_bits();
        assert_eq!(bits.len(), CTRL_CODED_BITS);
        assert_eq!(CtrlPayload::from_coded_bits(&bits), Ok((c, 0)));
    }

    #[test]
    fn corrects_three_errors_per_golay_word() {
        let c = sample();
        let mut bits = c.to_coded_bits();
        for w in 0..8 {
            for e in [0, 9, 23] {
                bits[w * 24 + (e + w) % 24] ^= 1;
            }
        }
        assert_eq!(CtrlPayload::from_coded_bits(&bits), Ok((c, 24)));
    }

    #[test]
    fn four_errors_in_one_word_do_not_pass_silently() {
        let c = sample();
        let mut bits = c.to_coded_bits();
        for e in [0, 5, 11, 17] {
            bits[24 + e] ^= 1;
        }
        // Golay detects or miscorrects; a miscorrection is caught by CRC-8.
        assert!(CtrlPayload::from_coded_bits(&bits).is_err());
    }

    #[test]
    fn symbols_at_outer_radius_and_hard_demap_round_trip() {
        let c = sample();
        let qpsk = qpsk_gray();
        for p in FM_FAMILY.profiles {
            let block = c.block_symbols(p);
            assert_eq!(block.len(), CTRL_SYMS);
            assert!(block.iter().all(|s| (s.norm() - p.r_out()).abs() < 1e-12));
            let payload: Vec<Complex64> = block[32..].iter().map(|s| s / p.r_out()).collect();
            let bits = qpsk.symbols_to_bits(&qpsk.slice_nearest(&payload));
            assert_eq!(CtrlPayload::from_coded_bits(&bits), Ok((c, 0)));
        }
    }
}

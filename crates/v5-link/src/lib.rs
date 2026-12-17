//! NewModem V5 link layer: turns a user payload into a PHY burst.
//!
//! ```text
//!   payload --PayloadEnvelope--> envelope bytes --RaptorQ (T = k_bytes)-->
//!   packets ESI first_esi.. --+
//!   AppHeader (META payload) -+--> v5-phy burst --> 48 kHz samples
//! ```
//! This crate sits between `v5-phy` (which knows only codeword payloads and
//! ESIs) and the frame-agnostic `v5-framing`; neither of those imports the
//! other.
//!
//! [`object`] is the connected mode: RaptorQ packets of an object, no envelope
//! and no AppHeader.
//!
//! Field choices:
//! - `AppHeader.session_id` = FNV-1a of T (`k_bytes`) and the envelope
//!   bytes (`compute_session_id`); CTRL carries its low 16 bits. Profiles
//!   of the same LDPC rate share it, so a session may continue in any of
//!   them; profiles of different T never do.
//! - `AppHeader.mode_code` = `profile_index`.
//! - `AppHeader.t_bytes` = `k_bytes` of the profile (144, 216 or 240).
//! - `AppHeader.hash_short` = low 16 bits of the CRC-32 of the envelope.
//! - The packet count is [`BurstSize`]: K + repair for a burst that can
//!   decode alone, or a given count for a "more" burst continuing a
//!   session; either is rounded up to whole superframes with further repair
//!   packets.

pub mod object;

use thiserror::Error;
use v5_framing::app_header::{compute_session_id, encode_meta_payload, AppHeader};
use v5_framing::crc::crc32;
use v5_framing::payload_envelope::PayloadEnvelope;
use v5_framing::raptorq_codec::{encode_packets_range, k_from_payload, REPAIR_PCT_DEFAULT};
use v5_phy::burst::padded_packet_count;
use v5_phy::codeword::META_BYTES;
use v5_phy::{encode_burst_to_samples, BurstContent, Profile, TxOptions};

/// Packets of one burst, before rounding up to whole superframes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BurstSize {
    /// K source packets plus this percentage of K as repair.
    Repair(u32),
    /// This many packets ("more" burst after an earlier one).
    Packets(u32),
}

impl BurstSize {
    /// Packets wanted for `k` source packets.
    pub fn wanted(self, k: usize) -> usize {
        match self {
            BurstSize::Repair(pct) => k + k * pct as usize / 100,
            BurstSize::Packets(n) => n as usize,
        }
    }
}

/// TX options of the link layer.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkTxOptions {
    pub phy: TxOptions,
    pub filename: String,
    pub callsign: String,
    /// `v5_framing::app_header::mime` tag.
    pub mime_type: u8,
    /// Packets of the burst.
    pub size: BurstSize,
    /// ESI of the first packet of the burst (0 for a first burst).
    pub first_esi: u32,
}

impl Default for LinkTxOptions {
    fn default() -> Self {
        Self {
            phy: TxOptions::default(),
            filename: String::new(),
            callsign: String::new(),
            mime_type: v5_framing::app_header::mime::BINARY,
            size: BurstSize::Repair(REPAIR_PCT_DEFAULT),
            first_esi: 0,
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LinkError {
    #[error("filename or callsign too long, or contains NUL")]
    Envelope,
    #[error("payload too large: {0} source packets (max 65535)")]
    TooLarge(usize),
}

/// Everything the PHY needs for one burst, plus the header it carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedBurst {
    pub header: AppHeader,
    pub meta_payload: Vec<u8>,
    pub first_esi: u32,
    pub packets: Vec<Vec<u8>>,
}

impl PreparedBurst {
    pub fn content(&self) -> BurstContent<'_> {
        BurstContent {
            session_id: (self.header.session_id & 0xFFFF) as u16,
            base_esi: self.first_esi,
            meta_payload: &self.meta_payload,
            packets: &self.packets,
        }
    }
}

/// AppHeader.session_id of `payload` sent with `profile`, `filename` and
/// `callsign`: the key under which a sender continues a session's ESIs.
/// The same for every profile of the same `k_bytes`.
pub fn session_id_of(
    profile: &Profile,
    payload: &[u8],
    filename: &str,
    callsign: &str,
) -> Result<u32, LinkError> {
    let envelope = PayloadEnvelope::new(filename, callsign, payload.to_vec())
        .ok_or(LinkError::Envelope)?
        .encode();
    Ok(compute_session_id(&envelope, profile.k_bytes() as u8))
}

/// Envelope, AppHeader and RaptorQ packets of `payload` for `profile`.
pub fn prepare_burst(
    profile: &Profile,
    payload: &[u8],
    opts: &LinkTxOptions,
) -> Result<PreparedBurst, LinkError> {
    let envelope = PayloadEnvelope::new(&opts.filename, &opts.callsign, payload.to_vec())
        .ok_or(LinkError::Envelope)?
        .encode();
    let t = profile.k_bytes();
    let k = k_from_payload(envelope.len(), t);
    if k > u16::MAX as usize {
        return Err(LinkError::TooLarge(k));
    }
    let header = AppHeader {
        session_id: compute_session_id(&envelope, t as u8),
        file_size: envelope.len() as u32,
        k_symbols: k as u16,
        t_bytes: t as u8,
        mode_code: profile.index,
        mime_type: opts.mime_type,
        hash_short: (crc32(&envelope) & 0xFFFF) as u16,
    };
    let count = padded_packet_count(profile, opts.size.wanted(k).max(1)) as u32;
    let packets = encode_packets_range(&envelope, t as u16, opts.first_esi, count);
    Ok(PreparedBurst {
        meta_payload: encode_meta_payload(&header, META_BYTES),
        header,
        first_esi: opts.first_esi,
        packets,
    })
}

/// Encode `payload` into the 48 kHz samples of one burst.
pub fn encode_to_samples(
    profile: &Profile,
    payload: &[u8],
    opts: &LinkTxOptions,
) -> Result<Vec<f32>, LinkError> {
    let prepared = prepare_burst(profile, payload, opts)?;
    Ok(encode_burst_to_samples(
        profile,
        &prepared.content(),
        &opts.phy,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_phy::FM_FAMILY;

    #[test]
    fn packet_count_fills_superframes_and_covers_repair() {
        let p = &FM_FAMILY.profiles[2];
        let prep = prepare_burst(p, &[7u8; 5000], &LinkTxOptions::default()).unwrap();
        let k = prep.header.k_symbols as usize;
        assert_eq!(prep.packets.len() % p.n_cw(), 0);
        assert!(prep.packets.len() >= k + k * REPAIR_PCT_DEFAULT as usize / 100);
        assert!(prep.packets.iter().all(|pk| pk.len() == p.k_bytes()));
        assert_eq!(prep.header.t_bytes as usize, p.k_bytes());
        assert_eq!(prep.content().session_id, prep.header.session_id as u16);
    }

    #[test]
    fn session_id_of_matches_the_burst_header() {
        let p = &FM_FAMILY.profiles[4];
        let opts = LinkTxOptions {
            filename: "a.jpg".into(),
            callsign: "HB9TOB".into(),
            first_esi: 40,
            ..Default::default()
        };
        let prep = prepare_burst(p, &[3u8; 2000], &opts).unwrap();
        let id = session_id_of(p, &[3u8; 2000], "a.jpg", "HB9TOB").unwrap();
        assert_eq!(id, prep.header.session_id);
    }

    /// Two profiles of the same LDPC rate continue one session: same
    /// session_id, same bytes at the same ESI. Another rate is another
    /// session.
    #[test]
    fn profiles_of_the_same_rate_share_the_session() {
        let fm = &FM_FAMILY.profiles;
        let (high_plus, high8, normal) = (&fm[5], &fm[12], &fm[2]);
        assert_eq!(high_plus.k_bytes(), high8.k_bytes());
        let opts = LinkTxOptions {
            first_esi: 30,
            ..Default::default()
        };
        let a = prepare_burst(high_plus, &[9u8; 4000], &opts).unwrap();
        let b = prepare_burst(high8, &[9u8; 4000], &opts).unwrap();
        assert_eq!(a.header.session_id, b.header.session_id);
        assert_eq!(a.packets[0], b.packets[0]);
        assert_ne!(a.header.mode_code, b.header.mode_code);
        let c = prepare_burst(normal, &[9u8; 4000], &opts).unwrap();
        assert_ne!(a.header.session_id as u16, c.header.session_id as u16);
    }

    #[test]
    fn envelope_limits_are_reported() {
        let opts = LinkTxOptions {
            callsign: "WAY-TOO-LONG-CALL".into(),
            ..Default::default()
        };
        assert_eq!(
            prepare_burst(&FM_FAMILY.profiles[0], b"x", &opts),
            Err(LinkError::Envelope)
        );
    }

    #[test]
    fn first_esi_offsets_the_packets() {
        let p = &FM_FAMILY.profiles[3];
        let a = prepare_burst(p, &[1u8; 3000], &LinkTxOptions::default()).unwrap();
        let opts = LinkTxOptions {
            first_esi: 5,
            ..Default::default()
        };
        let b = prepare_burst(p, &[1u8; 3000], &opts).unwrap();
        assert_eq!(a.packets[5], b.packets[0]);
        assert_eq!(b.content().base_esi, 5);
    }

    /// A "more" burst: the given count rounded up to whole superframes,
    /// continuing the fountain where asked.
    #[test]
    fn packets_size_gives_whole_superframes() {
        let p = &FM_FAMILY.profiles[3];
        let n = p.n_cw();
        for count in [1, n as u32, n as u32 + 1] {
            let opts = LinkTxOptions {
                size: BurstSize::Packets(count),
                first_esi: 200,
                ..Default::default()
            };
            let b = prepare_burst(p, &[1u8; 3000], &opts).unwrap();
            assert_eq!(b.packets.len(), (count as usize).div_ceil(n) * n);
            assert_eq!(b.first_esi, 200);
        }
    }
}

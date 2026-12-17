//! Objects of the connected mode (`docs/V5_CONNECTED_SPEC.md` section 6.2):
//! bytes sent as RaptorQ packets of [`OBJECT_T_BYTES`], one per codeword,
//! the same in every LDPC 3/4 profile. An object carries no envelope and no
//! AppHeader: its size and CRC-32 travel in the S frame ahead of a burst
//! ([`ObjectInfo`]).

use std::collections::HashMap;

use v5_framing::crc::crc32;
use v5_framing::raptorq_codec::{encode_packets_range, k_from_payload, try_decode};

/// RaptorQ symbol: the codeword payload of the LDPC 3/4 profiles.
pub const OBJECT_T_BYTES: usize = 216;

/// What the receiver must know of an object to collect its packets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectInfo {
    pub size: u32,
    pub crc32: u32,
}

impl ObjectInfo {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            size: u32::try_from(bytes.len()).expect("object over 4 GiB"),
            crc32: crc32(bytes),
        }
    }

    /// K: source packets.
    pub fn k(&self) -> usize {
        k_from_payload(self.size as usize, OBJECT_T_BYTES)
    }
}

/// Packets of ESI `first_esi ..+ count` of the object `bytes`.
pub fn object_packets(bytes: &[u8], first_esi: u32, count: u32) -> Vec<Vec<u8>> {
    encode_packets_range(bytes, OBJECT_T_BYTES as u16, first_esi, count)
}

/// State of an object being received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectState {
    /// At least this many more packets are needed.
    Needs(usize),
    /// Decoded, size and CRC-32 checked.
    Complete(Vec<u8>),
    /// Decoded with a wrong CRC-32: every packet was dropped.
    Corrupt,
}

/// Packets of one object received so far, from any burst in any profile.
#[derive(Clone, Debug)]
pub struct ObjectReceiver {
    info: ObjectInfo,
    packets: HashMap<u32, Vec<u8>>,
}

impl ObjectReceiver {
    pub fn new(info: ObjectInfo) -> Self {
        Self {
            info,
            packets: HashMap::new(),
        }
    }

    pub fn info(&self) -> ObjectInfo {
        self.info
    }

    /// Different packets held.
    pub fn received(&self) -> usize {
        self.packets.len()
    }

    /// Add the packet of ESI `esi`; one already held is ignored. Panics on
    /// a packet that is not of [`OBJECT_T_BYTES`].
    pub fn insert(&mut self, esi: u32, bytes: Vec<u8>) {
        assert_eq!(bytes.len(), OBJECT_T_BYTES, "packet length");
        self.packets.entry(esi).or_insert(bytes);
    }

    /// Try to rebuild the object from the packets held.
    pub fn state(&mut self) -> ObjectState {
        let (have, k) = (self.packets.len(), self.info.k());
        if have < k {
            return ObjectState::Needs(k - have);
        }
        match try_decode(&self.packets, self.info.size, OBJECT_T_BYTES as u16) {
            // Enough packets in number but not independent.
            None => ObjectState::Needs(1),
            Some(b) if crc32(&b) == self.info.crc32 => ObjectState::Complete(b),
            Some(_) => {
                self.packets.clear();
                ObjectState::Corrupt
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_phy::FM_FAMILY;

    fn object(n: usize) -> Vec<u8> {
        (0..n as u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8)
            .collect()
    }

    #[test]
    fn one_packet_size_for_every_three_quarter_profile() {
        let n = FM_FAMILY
            .profiles
            .iter()
            .filter(|p| p.k_bytes() == OBJECT_T_BYTES)
            .count();
        assert_eq!(n, 13);
    }

    #[test]
    fn complete_from_any_k_packets_and_a_few() {
        for size in [0, 1, 216, 5000] {
            let bytes = object(size);
            let info = ObjectInfo::of(&bytes);
            let mut rx = ObjectReceiver::new(info);
            assert_eq!(rx.state(), ObjectState::Needs(info.k()));
            // Repair packets only.
            let first = info.k() as u32 + 5;
            let sent = object_packets(&bytes, first, info.k() as u32 + 2);
            for (esi, p) in (first..).zip(sent) {
                rx.insert(esi, p);
            }
            assert_eq!(rx.state(), ObjectState::Complete(bytes), "{size} bytes");
        }
    }

    #[test]
    fn a_packet_counts_once() {
        let bytes = object(2000);
        let mut rx = ObjectReceiver::new(ObjectInfo::of(&bytes));
        let p = object_packets(&bytes, 3, 1).remove(0);
        rx.insert(3, p.clone());
        rx.insert(3, p);
        assert_eq!(rx.received(), 1);
        assert_eq!(rx.state(), ObjectState::Needs(rx.info().k() - 1));
    }

    #[test]
    fn a_wrong_crc_drops_everything() {
        let bytes = object(2000);
        let mut info = ObjectInfo::of(&bytes);
        info.crc32 ^= 1;
        let mut rx = ObjectReceiver::new(info);
        for (esi, p) in (0..).zip(object_packets(&bytes, 0, info.k() as u32)) {
            rx.insert(esi, p);
        }
        assert_eq!(rx.state(), ObjectState::Corrupt);
        assert_eq!(rx.state(), ObjectState::Needs(info.k()));
    }
}

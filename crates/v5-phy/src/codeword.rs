//! Codeword encoding (spec section 7): `k_bytes` of payload -> G3RUH
//! scrambler (fresh state per codeword) -> WiMAX LDPC (N = 2304, or 576 in
//! the short frame S of the connected mode) -> zero
//! pad to a multiple of bps -> BICM interleaver -> constellation mapping.
//!
//! DATA codewords use the profile's constellation and LDPC rate; the META
//! codeword is always QPSK + LDPC 1/2. Output symbols are at Es = 1; pilots
//! and group padding are added by the superframe builder.

use v5_dsp::constellation::Constellation;
use v5_dsp::interleaver::{apply_permutation, interleave_table, padded_cw_bits};
use v5_dsp::ldpc::encoder::LdpcEncoder;
use v5_dsp::profile_types::{ConstellationType, LdpcRate};
use v5_dsp::scrambler::scramble;
use v5_dsp::types::Complex64;

use crate::profile::{constellation_of, Profile};
use crate::short::ShortKind;

/// Bytes carried by the META codeword (QPSK, LDPC 1/2).
pub const META_BYTES: usize = 1152 / 8;

/// Encoder for one kind of codeword (DATA of a profile, or META).
pub struct CwEncoder {
    constellation_type: ConstellationType,
    constellation: Constellation,
    ldpc: LdpcEncoder,
    interleave: Vec<usize>,
}

impl CwEncoder {
    fn new(constellation_type: ConstellationType, ldpc: LdpcEncoder) -> Self {
        let n_padded = padded_cw_bits(ldpc.n(), constellation_type);
        Self {
            constellation_type,
            constellation: constellation_of(constellation_type),
            ldpc,
            interleave: interleave_table(n_padded, constellation_type),
        }
    }

    /// Encoder of the DATA codewords of `profile`.
    pub fn data(profile: &Profile) -> Self {
        Self::new(profile.constellation, LdpcEncoder::new(profile.ldpc_rate))
    }

    /// Encoder of the META codeword (any profile).
    pub fn meta() -> Self {
        Self::new(ConstellationType::Qpsk, LdpcEncoder::new(LdpcRate::R1_2))
    }

    /// Encoder of a short frame of the connected mode (QPSK, LDPC 1/2).
    pub fn short(kind: ShortKind) -> Self {
        Self::new(
            ConstellationType::Qpsk,
            LdpcEncoder::with_expansion(LdpcRate::R1_2, kind.ldpc_z()),
        )
    }

    /// Payload bytes per codeword.
    pub fn k_bytes(&self) -> usize {
        self.ldpc.k() / 8
    }

    /// Coded bits per codeword, before padding.
    pub fn n(&self) -> usize {
        self.ldpc.n()
    }

    pub fn rate(&self) -> LdpcRate {
        self.ldpc.rate()
    }

    pub fn constellation_type(&self) -> ConstellationType {
        self.constellation_type
    }

    /// Encode one codeword payload into `ceil(n / bps)` symbols.
    pub fn encode(&self, payload: &[u8]) -> Vec<Complex64> {
        assert_eq!(payload.len(), self.k_bytes(), "codeword payload length");
        let scrambled = scramble(payload);
        let info: Vec<u8> = scrambled
            .iter()
            .flat_map(|&b| (0..8).rev().map(move |i| (b >> i) & 1))
            .collect();
        let mut bits = self.ldpc.encode(&info);
        bits.resize(self.interleave.len(), 0);
        self.constellation
            .map_bits(&apply_permutation(&bits, &self.interleave))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::family::FM_FAMILY;
    use crate::profile::LDPC_N;
    use v5_dsp::interleaver::{apply_permutation_f32, deinterleave_table};
    use v5_dsp::ldpc::decoder::LdpcDecoder;
    use v5_dsp::scrambler::descramble;

    /// Ideal hard-decision decode: demap, deinterleave, LDPC, descramble.
    fn decode(ct: ConstellationType, rate: LdpcRate, syms: &[Complex64]) -> (Vec<u8>, bool) {
        let c = constellation_of(ct);
        let bits = c.symbols_to_bits(&c.slice_nearest(syms));
        let llr: Vec<f32> = bits
            .iter()
            .map(|&b| if b == 0 { 4.0 } else { -4.0 })
            .collect();
        let deint = apply_permutation_f32(&llr, &deinterleave_table(llr.len(), ct));
        let (bytes, ok) = LdpcDecoder::new(rate, 20).decode_to_bytes(&deint[..LDPC_N]);
        (descramble(&bytes), ok)
    }

    #[test]
    fn data_codeword_round_trip_every_profile() {
        for p in FM_FAMILY.profiles {
            let enc = CwEncoder::data(p);
            assert_eq!(enc.k_bytes(), p.k_bytes());
            let payload: Vec<u8> = (0..p.k_bytes())
                .map(|i| (i * 37 + p.index as usize) as u8)
                .collect();
            let syms = enc.encode(&payload);
            assert_eq!(syms.len(), p.cw_data_syms(), "{}", p.name);
            let (got, ok) = decode(p.constellation, p.ldpc_rate, &syms);
            assert!(ok, "{}", p.name);
            assert_eq!(got, payload, "{}", p.name);
        }
    }

    #[test]
    fn meta_codeword_is_qpsk_half_rate() {
        let enc = CwEncoder::meta();
        assert_eq!(enc.k_bytes(), META_BYTES);
        let payload = vec![0u8; META_BYTES];
        let syms = enc.encode(&payload);
        assert_eq!(syms.len(), 1152);
        let (got, ok) = decode(ConstellationType::Qpsk, LdpcRate::R1_2, &syms);
        assert!(ok);
        assert_eq!(got, payload);
    }

    #[test]
    fn scrambler_breaks_constant_payloads() {
        // An all-zero payload must not give a constant symbol stream.
        let p = &FM_FAMILY.profiles[2];
        let syms = CwEncoder::data(p).encode(&vec![0u8; p.k_bytes()]);
        let first = syms[0];
        assert!(syms.iter().any(|&s| (s - first).norm() > 1e-6));
    }
}

//! PN sequences of the frame (spec sections 3, 5, 6): pilot symbols, CTRL
//! sync symbols, lead-in symbols and codeword group padding.
//!
//! # Generator
//! xorshift64* (Vigna 2016, "An experimental exploration of Marsaglia's
//! xorshift generators, scrambled"), 64-bit state:
//! ```text
//!   x ^= x >> 12;  x ^= x << 25;  x ^= x >> 27;   (state update)
//!   out = x * 0x2545F4914F6CDD1D  (mod 2^64)
//! ```
//! Only integer shifts, xors and a wrapping multiply: bit-exact on every
//! platform.
//!
//! # Seeding
//! Each sequence is named by `(profile_index, tag)`. The initial state is
//! the splitmix64 finaliser of `(tag << 8) | profile_index`:
//! ```text
//!   z = v + 0x9E3779B97F4A7C15
//!   z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9
//!   z = (z ^ (z >> 27)) * 0x94D049BB133111EB
//!   state0 = z ^ (z >> 31)
//! ```
//! which decorrelates neighbouring profile indices and is never 0 for the
//! tags used here (checked by a test). Tags: the frame sequence `0` (CTRL
//! sync and pilots, spec sections 5-6), lead-in `0x1EAD`, group padding
//! `0xFA11`.
//!
//! # Symbols
//! Output `i` of a sequence gives the QPSK quarter `q_i = out_i >> 62` (the
//! two most significant bits, the best ones of xorshift64*), and the symbol
//! `r * exp(j (pi/4 + q_i pi/2))`. One frame sequence per profile, restarted
//! at every CTRL block: CTRL sync symbol `i` (0..32) is output `i`, pilot `k`
//! of the superframe (k = 0 at the first pilot after CTRL) is output
//! `32 + k`.

use std::f64::consts::PI;

use v5_dsp::types::Complex64;

use crate::profile::{Profile, CTRL_SYNC_SYMS};

/// Tag of the frame sequence (CTRL sync, then pilots).
pub const FRAME_TAG: u16 = 0;
/// Tag of the lead-in sequence.
pub const LEAD_IN_TAG: u16 = 0x1EAD;
/// Tag of the sequence that opens a repeater, ahead of the lead-in.
pub const OPENING_TAG: u16 = 0x09E4;
/// Tag of the codeword group-padding bit sequence.
pub const PAD_TAG: u16 = 0xFA11;

/// xorshift64* generator.
#[derive(Clone, Debug)]
pub struct Xorshift64Star {
    state: u64,
}

impl Xorshift64Star {
    /// Generator with an explicit non-zero initial state.
    pub fn from_state(state: u64) -> Self {
        assert_ne!(state, 0, "xorshift64* state must be non-zero");
        Self { state }
    }

    /// Generator of the sequence `(profile_index, tag)` (module docs).
    pub fn new(profile_index: u8, tag: u16) -> Self {
        Self::from_state(splitmix64(((tag as u64) << 8) | profile_index as u64))
    }

    /// Next 64-bit output.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Next QPSK quarter `q` in 0..4 (two most significant output bits).
    pub fn next_quarter(&mut self) -> u8 {
        (self.next_u64() >> 62) as u8
    }

    /// Next bit (most significant output bit).
    pub fn next_bit(&mut self) -> u8 {
        (self.next_u64() >> 63) as u8
    }
}

/// splitmix64 finaliser (seed expansion).
fn splitmix64(v: u64) -> u64 {
    let mut z = v.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// QPSK symbol `r * exp(j (pi/4 + q pi/2))`.
pub fn qpsk_symbol(q: u8, r: f64) -> Complex64 {
    Complex64::from_polar(r, PI / 4.0 + (q & 3) as f64 * PI / 2.0)
}

/// First `count` symbols of the sequence `(profile, tag)` at radius `r`.
pub fn pn_qpsk(profile: &Profile, tag: u16, count: usize, r: f64) -> Vec<Complex64> {
    let mut g = Xorshift64Star::new(profile.index, tag);
    (0..count)
        .map(|_| qpsk_symbol(g.next_quarter(), r))
        .collect()
}

/// The first `count` pilot symbols of a superframe (pilot k = index k),
/// at the outer-ring radius.
pub fn pilot_sequence(profile: &Profile, count: usize) -> Vec<Complex64> {
    let mut seq = pn_qpsk(profile, FRAME_TAG, CTRL_SYNC_SYMS + count, profile.r_out());
    seq.drain(..CTRL_SYNC_SYMS);
    seq
}

/// Pilot symbols of one superframe without META (the fixed per-profile
/// pilot template).
pub fn pilot_symbols(profile: &Profile) -> Vec<Complex64> {
    let per_cw =
        crate::profile::cw_groups(profile.constellation, profile.pilot_d) * profile.pilot_p;
    pilot_sequence(profile, profile.n_cw() * per_cw)
}

/// The 32 CTRL sync symbols of a profile, at the outer-ring radius.
pub fn ctrl_sync(profile: &Profile) -> Vec<Complex64> {
    pn_qpsk(profile, FRAME_TAG, CTRL_SYNC_SYMS, profile.r_out())
}

/// Burst lead-in: `LEAD_IN_MS` of PN QPSK at unit radius (the mean power of
/// the Es = 1 data constellations).
pub fn lead_in(profile: &Profile) -> Vec<Complex64> {
    pn_qpsk(profile, LEAD_IN_TAG, profile.lead_in_syms(), 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::family::FM_FAMILY;

    #[test]
    fn golden_raw_outputs_seed_one() {
        // Reference xorshift64* outputs for state 1.
        let want: [u64; 16] = [
            0x47e4_ce4b_896c_dd1d,
            0xabcf_a6a8_e079_651d,
            0xb9d1_0d8f_eb73_1f57,
            0x4db4_18a0_bb1b_019d,
            0x0e61_99b0_4d5a_a600,
            0xc867_4bcb_42e3_aad9,
            0xd052_b2d8_d46e_7181,
            0xac71_8cf8_ce31_398d,
            0x56b2_b122_e948_3038,
            0xbffa_b238_424d_3a95,
            0x7fb3_3871_5ebc_2cde,
            0x2d53_666f_8cdb_ba9c,
            0x27a6_c0f1_4fd1_5210,
            0xbc75_2df0_c2a5_9aff,
            0xdff1_c948_ec62_1e61,
            0xa1e9_39fb_928e_0e31,
        ];
        let mut g = Xorshift64Star::from_state(1);
        let got: Vec<u64> = (0..16).map(|_| g.next_u64()).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn golden_seeds() {
        assert_eq!(splitmix64(0), 0xe220_a839_7b1d_cdaf);
    }

    #[test]
    fn golden_quarters() {
        let cases: [(u8, u16, [u8; 16]); 2] = [
            (
                0,
                FRAME_TAG,
                [1, 3, 2, 3, 1, 1, 1, 0, 3, 2, 3, 2, 1, 1, 3, 3],
            ),
            (
                7,
                FRAME_TAG,
                [0, 1, 1, 2, 2, 2, 1, 2, 2, 1, 1, 0, 2, 1, 3, 1],
            ),
        ];
        for (pi, tag, want) in cases {
            let mut g = Xorshift64Star::new(pi, tag);
            let got: Vec<u8> = (0..16).map(|_| g.next_quarter()).collect();
            assert_eq!(got, want, "profile {pi} tag {tag:#x}");
        }
    }

    #[test]
    fn seeds_are_non_zero_and_distinct() {
        let mut seen = std::collections::HashSet::new();
        for p in FM_FAMILY.profiles {
            for tag in [FRAME_TAG, LEAD_IN_TAG, PAD_TAG] {
                let s = splitmix64(((tag as u64) << 8) | p.index as u64);
                assert_ne!(s, 0);
                assert!(seen.insert(s));
            }
        }
    }

    #[test]
    fn pilots_are_qpsk_at_outer_radius() {
        for p in FM_FAMILY.profiles {
            let pilots = pilot_symbols(p);
            assert!(!pilots.is_empty());
            for s in &pilots {
                assert!((s.norm() - p.r_out()).abs() < 1e-12);
                let q = (s.arg() - PI / 4.0) / (PI / 2.0);
                assert!((q - q.round()).abs() < 1e-9);
            }
            assert_eq!(ctrl_sync(p).len(), CTRL_SYNC_SYMS);
        }
    }

    #[test]
    fn ctrl_sync_then_pilots_form_one_sequence() {
        for p in FM_FAMILY.profiles {
            let all = pn_qpsk(p, FRAME_TAG, CTRL_SYNC_SYMS + 64, p.r_out());
            assert_eq!(ctrl_sync(p), all[..CTRL_SYNC_SYMS]);
            assert_eq!(pilot_sequence(p, 64), all[CTRL_SYNC_SYMS..]);
        }
    }

    #[test]
    fn pilot_sequence_is_a_prefix_family() {
        let p = &FM_FAMILY.profiles[3];
        let long = pilot_sequence(p, 500);
        assert_eq!(&long[..100], &pilot_sequence(p, 100)[..]);
    }

    #[test]
    fn quarters_are_balanced() {
        let mut g = Xorshift64Star::new(2, FRAME_TAG);
        let mut hist = [0usize; 4];
        for _ in 0..40_000 {
            hist[g.next_quarter() as usize] += 1;
        }
        for h in hist {
            assert!((9_500..10_500).contains(&h), "{hist:?}");
        }
    }
}

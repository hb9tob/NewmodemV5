//! Profile table (spec section 2) and the geometry derived from it
//! (sections 4 and 7): codeword length with pilots, codewords per
//! superframe, superframe length and net bit rate.
//!
//! [`default_profiles`] is the only profile list of the workspace: the FM
//! family table of spec section 2 (section 2.1: one table per channel
//! family, FM only so far). Profiles are data, not switches: every consumer
//! reads the fields, none matches on a name.

use v5_dsp::constellation::{
    apsk16_dvbs2, apsk32_dvbs2, apsk64_dvbs2x, psk8_gray, qpsk_gray, Constellation,
};
use v5_dsp::profile_types::{ConstellationType, LdpcRate};
use v5_dsp::types::AUDIO_RATE;

/// LDPC codeword length in bits (WiMAX N = 2304, Z = 96).
pub const LDPC_N: usize = 2304;

/// CTRL block length in symbols (spec section 6).
pub const CTRL_SYMS: usize = 128;
/// CTRL sync symbols at the start of every CTRL block.
pub const CTRL_SYNC_SYMS: usize = 32;
/// CTRL payload symbols (12 bytes, Golay(24,12) x 8, QPSK).
pub const CTRL_PAYLOAD_SYMS: usize = CTRL_SYMS - CTRL_SYNC_SYMS;

/// Superframe target duration (spec section 4).
pub const SF_TARGET_S: f64 = 4.0;
/// Maximum interval between two superframes carrying META (spec section 4).
pub const META_EVERY_S: f64 = 16.0;
/// Burst lead-in duration (spec section 3).
pub const LEAD_IN_MS: u32 = 400;

/// APSK ring ratios (spec section 2).
pub const APSK16_GAMMA: f64 = 2.85;
pub const APSK32_GAMMA: (f64, f64) = (2.84, 5.27);
pub const APSK64_GAMMA: (f64, f64, f64) = (2.4, 4.3, 7.0);

/// RRC filter span used by the TX pulse shaper, in symbols.
pub const RRC_SPAN_SYM: usize = v5_dsp::types::RRC_SPAN_SYM;

/// One row of the profile table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    /// `profile_index` carried in CTRL (table order).
    pub index: u8,
    pub name: &'static str,
    pub constellation: ConstellationType,
    pub ldpc_rate: LdpcRate,
    /// Samples per symbol at 48 kHz (sets the symbol rate).
    pub sps: usize,
    /// RRC roll-off.
    pub beta: f64,
    /// Data symbols between two pilot groups.
    pub pilot_d: usize,
    /// Pilot symbols per group.
    pub pilot_p: usize,
    /// Passband centre frequency (Hz).
    pub centre_hz: f64,
}

const fn row(
    index: u8,
    name: &'static str,
    constellation: ConstellationType,
    ldpc_rate: LdpcRate,
    sps: usize,
    beta: f64,
    pilot_d: usize,
    pilot_p: usize,
    centre_hz: f64,
) -> Profile {
    Profile {
        index,
        name,
        constellation,
        ldpc_rate,
        sps,
        beta,
        pilot_d,
        pilot_p,
        centre_hz,
    }
}

use ConstellationType as C;
use LdpcRate as R;

/// The FM family table of spec section 2, indexed by `profile_index`.
static FM_PROFILES: [Profile; 15] = [
    row(0, "ULTRA", C::Qpsk, R::R1_2, 96, 0.25, 16, 2, 1200.0),
    row(1, "ROBUST", C::Qpsk, R::R1_2, 48, 0.25, 32, 2, 1300.0),
    row(2, "NORMAL", C::Psk8, R::R1_2, 32, 0.20, 32, 2, 1400.0),
    row(3, "HIGH", C::Apsk16, R::R3_4, 24, 0.20, 32, 2, 1500.0),
    row(4, "HIGH56", C::Apsk16, R::R5_6, 24, 0.20, 32, 2, 1500.0),
    row(5, "HIGH+", C::Apsk32, R::R3_4, 24, 0.20, 32, 2, 1500.0),
    row(6, "HIGH+56", C::Apsk32, R::R5_6, 24, 0.20, 32, 2, 1500.0),
    row(7, "HIGH++", C::Apsk64, R::R3_4, 24, 0.20, 16, 2, 1500.0),
    row(8, "TURBO+", C::Apsk32, R::R3_4, 20, 0.20, 32, 2, 1740.0),
    row(9, "TURBO++", C::Apsk64, R::R3_4, 20, 0.20, 16, 2, 1740.0),
    row(10, "INSANE+", C::Apsk32, R::R3_4, 18, 0.20, 32, 2, 1900.0),
    row(11, "INSANE++", C::Apsk64, R::R3_4, 18, 0.20, 16, 2, 1900.0),
    row(12, "HIGH8", C::Psk8, R::R3_4, 24, 0.20, 32, 2, 1500.0),
    row(13, "TURBO8", C::Psk8, R::R3_4, 20, 0.20, 32, 2, 1740.0),
    row(14, "INSANE8", C::Psk8, R::R3_4, 18, 0.20, 32, 2, 1900.0),
];

/// The profiles of the FM family (spec section 2), indexed by
/// `profile_index`.
pub fn default_profiles() -> &'static [Profile; 15] {
    &FM_PROFILES
}

/// The profile named `name` (case-insensitive).
pub fn profile_by_name(name: &str) -> Option<&'static Profile> {
    FM_PROFILES
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
}

/// Data constellation of a constellation type with the spec ring ratios,
/// normalised to Es = 1.
pub fn constellation_of(ct: ConstellationType) -> Constellation {
    match ct {
        C::Qpsk => qpsk_gray(),
        C::Psk8 => psk8_gray(),
        C::Apsk16 => apsk16_dvbs2(APSK16_GAMMA),
        C::Apsk32 => apsk32_dvbs2(APSK32_GAMMA.0, APSK32_GAMMA.1),
        C::Apsk64 => apsk64_dvbs2x(APSK64_GAMMA.0, APSK64_GAMMA.1, APSK64_GAMMA.2),
    }
}

/// Codeword length in symbols, pilots included, for a constellation and a
/// pilot pattern (spec section 4): `ceil(2304 / bps)` data symbols, then `p`
/// pilots after every `d` data symbols, the last group padded to `d`.
pub fn cw_len(ct: ConstellationType, pilot_d: usize, pilot_p: usize) -> usize {
    cw_groups(ct, pilot_d) * (pilot_d + pilot_p)
}

/// Data symbols of one LDPC codeword: `ceil(2304 / bps)`.
pub fn cw_data_syms(ct: ConstellationType) -> usize {
    LDPC_N.div_ceil(ct.bits_per_sym())
}

/// Pilot groups of one codeword.
pub fn cw_groups(ct: ConstellationType, pilot_d: usize) -> usize {
    cw_data_syms(ct).div_ceil(pilot_d)
}

impl Profile {
    /// Symbol rate (Bd): `48000 / sps`.
    pub fn symbol_rate(&self) -> f64 {
        AUDIO_RATE as f64 / self.sps as f64
    }

    /// Bits per data symbol.
    pub fn bps(&self) -> usize {
        self.constellation.bits_per_sym()
    }

    /// LDPC information bits per codeword.
    pub fn k_bits(&self) -> usize {
        self.ldpc_rate.k()
    }

    /// Bytes carried by one DATA codeword (one RaptorQ packet).
    pub fn k_bytes(&self) -> usize {
        self.k_bits() / 8
    }

    /// Data constellation (Es = 1).
    pub fn data_constellation(&self) -> Constellation {
        constellation_of(self.constellation)
    }

    /// Outer-ring radius of the data constellation: the amplitude of pilot
    /// and CTRL symbols (spec section 5).
    pub fn r_out(&self) -> f64 {
        self.data_constellation()
            .points
            .iter()
            .map(|p| p.norm())
            .fold(0.0, f64::max)
    }

    /// Data symbols of one DATA codeword.
    pub fn cw_data_syms(&self) -> usize {
        cw_data_syms(self.constellation)
    }

    /// L_CW: DATA codeword length in symbols, pilots included.
    pub fn l_cw(&self) -> usize {
        cw_len(self.constellation, self.pilot_d, self.pilot_p)
    }

    /// L_CW_META: META codeword length (always QPSK, LDPC 1/2) with this
    /// profile's pilot pattern.
    pub fn l_cw_meta(&self) -> usize {
        cw_len(C::Qpsk, self.pilot_d, self.pilot_p)
    }

    /// N: DATA codewords per superframe,
    /// `max(1, floor((SF_TARGET_S * Rs - 128) / L_CW))`.
    pub fn n_cw(&self) -> usize {
        let room = SF_TARGET_S * self.symbol_rate() - CTRL_SYMS as f64;
        ((room / self.l_cw() as f64).floor() as usize).max(1)
    }

    /// L_SF: superframe length in symbols without META.
    pub fn l_sf(&self) -> usize {
        CTRL_SYMS + self.n_cw() * self.l_cw()
    }

    /// Superframe length in symbols when it carries META.
    pub fn l_sf_meta(&self) -> usize {
        self.l_sf() + self.l_cw_meta()
    }

    /// Duration of `n_sym` symbols, in seconds.
    pub fn symbols_to_s(&self, n_sym: usize) -> f64 {
        n_sym as f64 / self.symbol_rate()
    }

    /// Lead-in length in symbols.
    pub fn lead_in_syms(&self) -> usize {
        (LEAD_IN_MS as usize * AUDIO_RATE as usize) / (1000 * self.sps)
    }

    /// Net bit rate (bit/s) of a stream of superframes without META:
    /// `N * K_LDPC / (L_SF / Rs)`.
    pub fn net_bit_rate(&self) -> f64 {
        (self.n_cw() * self.k_bits()) as f64 / self.symbols_to_s(self.l_sf())
    }

    /// Overhead of a superframe without META: the fraction of its symbols
    /// that carry no codeword data (CTRL, pilots, group padding).
    pub fn overhead(&self) -> f64 {
        1.0 - (self.n_cw() * self.cw_data_syms()) as f64 / self.l_sf() as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn all_profiles() -> impl Iterator<Item = &'static Profile> {
        default_profiles().iter()
    }

    #[test]
    fn indices_follow_table_order() {
        for (i, p) in default_profiles().iter().enumerate() {
            assert_eq!(p.index as usize, i);
        }
    }

    #[test]
    fn names_are_unique_and_found() {
        for p in all_profiles() {
            assert_eq!(profile_by_name(&p.name.to_lowercase()), Some(p));
        }
        assert!(profile_by_name("FAST").is_none());
    }

    #[test]
    fn symbol_rate_from_sps() {
        let rates: Vec<f64> = all_profiles().map(|p| p.symbol_rate()).collect();
        let r = 48000.0 / 18.0;
        assert_eq!(
            rates,
            [
                500.0, 1000.0, 1500.0, 2000.0, 2000.0, 2000.0, 2000.0, 2000.0, 2400.0, 2400.0, r,
                r, 2000.0, 2400.0, r
            ]
        );
        for p in all_profiles() {
            assert_eq!(
                p.sps as f64 * p.symbol_rate(),
                AUDIO_RATE as f64,
                "{}",
                p.name
            );
        }
    }

    #[test]
    fn band_stays_above_300_hz() {
        // Low band edge (centre - 0.6 Rs), spec section 2.
        for p in all_profiles() {
            let low = p.centre_hz - 0.6 * p.symbol_rate();
            assert!((299.0..=1000.0).contains(&low), "{}: {low}", p.name);
        }
    }

    #[test]
    fn geometry_from_spec_formulas() {
        // (L_CW, N, L_SF) computed by hand from spec sections 2 and 4.
        let expected = [
            (1296, 1, 1424),
            (1224, 3, 3800),
            (816, 7, 5840),
            (612, 12, 7472),
            (612, 12, 7472),
            (510, 15, 7778),
            (510, 15, 7778),
            (432, 18, 7904),
            (510, 18, 9308),
            (432, 21, 9200),
            (510, 20, 10328),
            (432, 24, 10496),
            (816, 9, 7472),
            (816, 11, 9104),
            (816, 12, 9920),
        ];
        assert_eq!(expected.len(), default_profiles().len());
        for (p, &(l_cw, n, l_sf)) in all_profiles().zip(&expected) {
            assert_eq!((p.l_cw(), p.n_cw(), p.l_sf()), (l_cw, n, l_sf), "{}", p.name);
        }
    }

    #[test]
    fn k_bytes_per_rate() {
        let p = default_profiles();
        assert_eq!(p[0].k_bytes(), 144);
        assert_eq!(p[3].k_bytes(), 216);
        assert_eq!(p[4].k_bytes(), 240);
    }

    #[test]
    fn r_out_matches_spec_formulas() {
        let g = APSK16_GAMMA;
        let (g1, g2) = APSK32_GAMMA;
        let (h1, h2, h3) = APSK64_GAMMA;
        let r16 = (4.0 / (1.0 / (g * g) + 3.0)).sqrt();
        let r32 = g2 * (8.0 / (1.0 + 3.0 * g1 * g1 + 4.0 * g2 * g2)).sqrt();
        let r64 = h3 * (16.0 / (1.0 + 3.0 * h1 * h1 + 5.0 * h2 * h2 + 7.0 * h3 * h3)).sqrt();
        for p in all_profiles() {
            let want = match p.constellation {
                C::Qpsk | C::Psk8 => 1.0,
                C::Apsk16 => r16,
                C::Apsk32 => r32,
                C::Apsk64 => r64,
            };
            assert!(
                (p.r_out() - want).abs() < 1e-9,
                "{}: {} vs {want}",
                p.name,
                p.r_out()
            );
        }
    }

    #[test]
    fn outer_ring_has_the_four_qpsk_angles() {
        for p in all_profiles() {
            let c = p.data_constellation();
            let r = p.r_out();
            for q in 0..4 {
                let want = v5_dsp::types::Complex64::from_polar(r, PI / 4.0 + q as f64 * PI / 2.0);
                assert!(
                    c.points.iter().any(|&s| (s - want).norm() < 1e-9),
                    "{}: no outer point at q={q}",
                    p.name
                );
            }
        }
    }

    #[test]
    fn constellations_have_unit_energy() {
        for p in all_profiles() {
            let c = p.data_constellation();
            let es = c.points.iter().map(|s| s.norm_sqr()).sum::<f64>() / c.points.len() as f64;
            assert!((es - 1.0).abs() < 1e-9, "{}", p.name);
        }
    }
}

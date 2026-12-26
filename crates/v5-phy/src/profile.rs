//! Profile tables (spec sections 2 and 2.2) and the geometry derived from
//! them (sections 4 and 7): codeword length with pilots, codewords per
//! superframe, superframe length and net bit rate.
//!
//! One table per channel family (section 2.1), reached through
//! [`crate::family::ChannelFamily::profiles`]; there is no global table.
//! Profiles are data, not switches: every consumer reads the fields, none
//! matches on a name.

use v5_dsp::constellation::{
    apsk128_dvbs2x, apsk16_dvbs2, apsk256_dvbs2x, apsk32_dvbs2, apsk64_dvbs2x, psk8_gray,
    qpsk_gray, Constellation,
};
use v5_dsp::profile_types::{ConstellationType, LdpcRate};
use v5_dsp::types::AUDIO_RATE;

use crate::family::FamilyId;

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
pub const APSK128_GAMMA: [f64; 5] = [1.715, 2.118, 2.681, 2.75, 3.819];
pub const APSK256_GAMMA: [f64; 7] = [1.794, 2.409, 2.986, 3.579, 4.045, 4.5, 5.2];

/// RRC filter span used by the TX pulse shaper, in symbols.
pub const RRC_SPAN_SYM: usize = v5_dsp::types::RRC_SPAN_SYM;

/// One row of the profile table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    /// Channel family whose table holds this profile.
    pub family: FamilyId,
    /// `profile_index` carried in CTRL (table order within the family).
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
    family: FamilyId,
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
        family,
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
use FamilyId::{Fm as FM, Qo100 as QO};
use LdpcRate as R;

/// The FM family table of spec section 2, indexed by `profile_index`.
pub(crate) static FM_PROFILES: [Profile; 24] = [
    row(FM, 0, "ULTRA", C::Qpsk, R::R1_2, 96, 0.25, 16, 2, 1200.0),
    row(FM, 1, "ROBUST", C::Qpsk, R::R1_2, 48, 0.25, 32, 2, 1300.0),
    row(FM, 2, "NORMAL", C::Psk8, R::R1_2, 32, 0.20, 32, 2, 1400.0),
    row(FM, 3, "HIGH", C::Apsk16, R::R3_4, 24, 0.20, 32, 2, 1500.0),
    row(FM, 4, "HIGH56", C::Apsk16, R::R5_6, 24, 0.20, 32, 2, 1500.0),
    row(FM, 5, "HIGH+", C::Apsk32, R::R3_4, 24, 0.20, 32, 2, 1500.0),
    row(
        FM,
        6,
        "HIGH+56",
        C::Apsk32,
        R::R5_6,
        24,
        0.20,
        32,
        2,
        1500.0,
    ),
    row(FM, 7, "HIGH++", C::Apsk64, R::R3_4, 24, 0.20, 16, 2, 1500.0),
    row(FM, 8, "TURBO+", C::Apsk32, R::R3_4, 20, 0.20, 32, 2, 1740.0),
    row(
        FM,
        9,
        "TURBO++",
        C::Apsk64,
        R::R3_4,
        20,
        0.20,
        16,
        2,
        1740.0,
    ),
    row(
        FM,
        10,
        "INSANE+",
        C::Apsk32,
        R::R3_4,
        18,
        0.20,
        32,
        2,
        1900.0,
    ),
    row(
        FM,
        11,
        "INSANE++",
        C::Apsk64,
        R::R3_4,
        18,
        0.20,
        16,
        2,
        1900.0,
    ),
    row(FM, 12, "HIGH8", C::Psk8, R::R3_4, 24, 0.20, 32, 2, 1500.0),
    row(FM, 13, "TURBO8", C::Psk8, R::R3_4, 20, 0.20, 32, 2, 1740.0),
    row(FM, 14, "INSANE8", C::Psk8, R::R3_4, 18, 0.20, 32, 2, 1900.0),
    row(
        FM,
        15,
        "HIGH128",
        C::Apsk128,
        R::R3_4,
        24,
        0.20,
        16,
        2,
        1500.0,
    ),
    row(
        FM,
        16,
        "HIGH256",
        C::Apsk256,
        R::R3_4,
        24,
        0.20,
        16,
        2,
        1500.0,
    ),
    row(
        FM,
        17,
        "TURBO128",
        C::Apsk128,
        R::R3_4,
        20,
        0.20,
        16,
        2,
        1740.0,
    ),
    row(
        FM,
        18,
        "TURBO256",
        C::Apsk256,
        R::R3_4,
        20,
        0.20,
        16,
        2,
        1740.0,
    ),
    row(
        FM,
        19,
        "INSANE128",
        C::Apsk128,
        R::R3_4,
        18,
        0.20,
        16,
        2,
        1900.0,
    ),
    row(
        FM,
        20,
        "INSANE256",
        C::Apsk256,
        R::R3_4,
        18,
        0.20,
        16,
        2,
        1900.0,
    ),
    row(FM, 21, "HIGH4", C::Qpsk, R::R3_4, 24, 0.20, 32, 2, 1500.0),
    row(FM, 22, "TURBO4", C::Qpsk, R::R3_4, 20, 0.20, 32, 2, 1740.0),
    row(FM, 23, "INSANE4", C::Qpsk, R::R3_4, 18, 0.20, 32, 2, 1900.0),
];

/// The QO-100 family table of spec section 2.2, in `profile_index` order.
/// Index 5 is not assigned (removed profile, never reused).
pub(crate) static QO100_PROFILES: [Profile; 12] = [
    row(QO, 0, "ULTRA", C::Qpsk, R::R1_2, 96, 0.20, 16, 2, 1450.0),
    row(QO, 1, "ROBUST", C::Qpsk, R::R1_2, 48, 0.20, 32, 2, 1450.0),
    row(QO, 2, "NORMAL", C::Psk8, R::R1_2, 32, 0.20, 32, 2, 1450.0),
    row(QO, 3, "HIGH8", C::Psk8, R::R3_4, 24, 0.15, 32, 2, 1450.0),
    row(QO, 4, "HIGH", C::Apsk16, R::R3_4, 24, 0.15, 32, 2, 1450.0),
    row(QO, 6, "HIGH+", C::Apsk32, R::R3_4, 24, 0.15, 32, 2, 1450.0),
    row(QO, 7, "HIGH4", C::Qpsk, R::R3_4, 24, 0.15, 32, 2, 1450.0),
    row(QO, 8, "TURBO4", C::Qpsk, R::R3_4, 20, 0.15, 32, 2, 1500.0),
    row(QO, 9, "TURBO8", C::Psk8, R::R3_4, 20, 0.15, 32, 2, 1500.0),
    row(QO, 10, "TURBO", C::Apsk16, R::R3_4, 20, 0.15, 32, 2, 1500.0),
    row(
        QO,
        11,
        "TURBO+",
        C::Apsk32,
        R::R3_4,
        20,
        0.15,
        32,
        2,
        1500.0,
    ),
    row(
        QO,
        12,
        "TURBO++",
        C::Apsk64,
        R::R3_4,
        20,
        0.15,
        16,
        2,
        1500.0,
    ),
];

/// Data constellation of a constellation type with the spec ring ratios,
/// normalised to Es = 1.
pub fn constellation_of(ct: ConstellationType) -> Constellation {
    match ct {
        C::Qpsk => qpsk_gray(),
        C::Psk8 => psk8_gray(),
        C::Apsk16 => apsk16_dvbs2(APSK16_GAMMA),
        C::Apsk32 => apsk32_dvbs2(APSK32_GAMMA.0, APSK32_GAMMA.1),
        C::Apsk64 => apsk64_dvbs2x(APSK64_GAMMA.0, APSK64_GAMMA.1, APSK64_GAMMA.2),
        C::Apsk128 => apsk128_dvbs2x(&APSK128_GAMMA),
        C::Apsk256 => apsk256_dvbs2x(&APSK256_GAMMA),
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
    use crate::family::{family, FamilyId, FM_FAMILY, QO100_FAMILY};
    use std::f64::consts::PI;

    fn all_profiles() -> impl Iterator<Item = &'static Profile> {
        FamilyId::ALL
            .into_iter()
            .flat_map(|id| family(id).profiles.iter())
    }

    #[test]
    fn indices_increase_in_table_order() {
        for id in FamilyId::ALL {
            let f = family(id);
            assert!(f.profiles.windows(2).all(|w| w[0].index < w[1].index));
        }
        let idx = |f: &crate::family::ChannelFamily| -> Vec<u8> {
            f.profiles.iter().map(|p| p.index).collect()
        };
        assert_eq!(idx(&FM_FAMILY), (0..24).collect::<Vec<u8>>());
        // Spec section 2.2: index 5 (former HIGH56) is not assigned.
        assert_eq!(idx(&QO100_FAMILY), [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12]);
    }

    #[test]
    fn names_are_unique_within_a_family() {
        for id in FamilyId::ALL {
            let f = family(id);
            for (i, p) in f.profiles.iter().enumerate() {
                assert!(
                    f.profiles[..i].iter().all(|q| q.name != p.name),
                    "{}",
                    p.name
                );
            }
        }
    }

    #[test]
    fn symbol_rate_from_sps() {
        let r = 48000.0 / 18.0;
        let fm: Vec<f64> = FM_FAMILY.profiles.iter().map(|p| p.symbol_rate()).collect();
        assert_eq!(
            fm,
            [
                500.0, 1000.0, 1500.0, 2000.0, 2000.0, 2000.0, 2000.0, 2000.0, 2400.0, 2400.0, r,
                r, 2000.0, 2400.0, r, 2000.0, 2000.0, 2400.0, 2400.0, r, r, 2000.0, 2400.0, r
            ]
        );
        let qo: Vec<f64> = QO100_FAMILY
            .profiles
            .iter()
            .map(|p| p.symbol_rate())
            .collect();
        assert_eq!(
            qo,
            [
                500.0, 1000.0, 1500.0, 2000.0, 2000.0, 2000.0, 2000.0, 2400.0, 2400.0, 2400.0,
                2400.0, 2400.0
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

    /// Occupied band centre +- Rs(1+beta)/2 inside the family's allowed
    /// band: FM 300-3500 Hz (spec section 2, widest INSANE band); QO-100
    /// 120-2880 Hz (section 2.2, widest TURBO band).
    #[test]
    fn occupied_band_inside_the_family_band() {
        for id in FamilyId::ALL {
            let (lo_min, hi_max) = match id {
                FamilyId::Fm => (300.0, 3500.0),
                FamilyId::Qo100 => (120.0, 2880.0),
            };
            for p in family(id).profiles {
                let half = p.symbol_rate() * (1.0 + p.beta) / 2.0;
                let (lo, hi) = (p.centre_hz - half, p.centre_hz + half);
                assert!(
                    lo >= lo_min - 1.0 && hi <= hi_max + 1.0,
                    "{id} {}: {lo}-{hi} Hz",
                    p.name
                );
            }
        }
    }

    #[test]
    fn qo100_occupied_bands_from_spec_section_2_2() {
        // (low, high) Hz, computed by hand: centre 1450 Hz up to 2000 Bd,
        // 1500 +- 1380 Hz at 2400 Bd.
        let expected = [
            (1150.0, 1750.0),
            (850.0, 2050.0),
            (550.0, 2350.0),
            (300.0, 2600.0),
            (300.0, 2600.0),
            (300.0, 2600.0),
            (300.0, 2600.0),
            (120.0, 2880.0),
            (120.0, 2880.0),
            (120.0, 2880.0),
            (120.0, 2880.0),
            (120.0, 2880.0),
        ];
        assert_eq!(expected.len(), QO100_FAMILY.profiles.len());
        for (p, &(lo, hi)) in QO100_FAMILY.profiles.iter().zip(&expected) {
            let half = p.symbol_rate() * (1.0 + p.beta) / 2.0;
            assert!((p.centre_hz - half - lo).abs() < 1e-9, "{}", p.name);
            assert!((p.centre_hz + half - hi).abs() < 1e-9, "{}", p.name);
        }
    }

    /// (L_CW, N, L_SF) per profile, by family.
    fn check_geometry(profiles: &[Profile], expected: &[(usize, usize, usize)]) {
        assert_eq!(expected.len(), profiles.len());
        for (p, &(l_cw, n, l_sf)) in profiles.iter().zip(expected) {
            assert_eq!(
                (p.l_cw(), p.n_cw(), p.l_sf()),
                (l_cw, n, l_sf),
                "{}",
                p.name
            );
        }
    }

    #[test]
    fn fm_geometry_from_spec_formulas() {
        // (L_CW, N, L_SF) computed by hand from spec sections 2 and 4.
        check_geometry(
            FM_FAMILY.profiles,
            &[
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
                // HIGH128: 330 data, 16/2: 21 groups * 18 = 378;
                //          (8000 - 128) / 378 = 20.8 -> 20.
                (378, 20, 7688),
                // HIGH256: 288 data, 16/2: 18 groups * 18 = 324;
                //          (8000 - 128) / 324 = 24.3 -> 24.
                (324, 24, 7904),
                // TURBO: (9600 - 128) / 378 = 25.06 -> 25; / 324 = 29.2 -> 29.
                (378, 25, 9578),
                (324, 29, 9524),
                // INSANE: (10666.67 - 128) / 378 = 27.9 -> 27; / 324 = 32.5 -> 32.
                (378, 27, 10334),
                (324, 32, 10496),
                (1224, 6, 7472),
                (1224, 7, 8696),
                (1224, 8, 9920),
            ],
        );
    }

    #[test]
    fn qo100_geometry_from_spec_formulas() {
        // By hand from spec sections 2.2 and 4 (N = floor((4 Rs - 128) /
        // L_CW), L_SF = 128 + N L_CW):
        // ULTRA  QPSK  1152 data, d/p 16/2: 72 groups * 18 = 1296;
        //        (2000 - 128) / 1296 = 1.44 -> 1; 128 + 1296 = 1424.
        // ROBUST QPSK  1152 data, 32/2: 36 * 34 = 1224;
        //        (4000 - 128) / 1224 = 3.16 -> 3; 128 + 3672 = 3800.
        // NORMAL 8PSK  768 data: 24 * 34 = 816;
        //        (6000 - 128) / 816 = 7.20 -> 7; 128 + 5712 = 5840.
        // HIGH8  8PSK  816; (8000 - 128) / 816 = 9.65 -> 9; 128 + 7344 = 7472.
        // HIGH   16APSK 576 data: 18 * 34 = 612;
        //        7872 / 612 = 12.86 -> 12; 128 + 7344 = 7472.
        // HIGH+  32APSK 461 data: 15 groups * 34 = 510;
        //        7872 / 510 = 15.44 -> 15; 128 + 7650 = 7778.
        // HIGH4  QPSK 1224; 7872 / 1224 = 6.43 -> 6; 128 + 7344 = 7472.
        // 2400 Bd: 4 * 2400 - 128 = 9472.
        // TURBO4 1224: 7.74 -> 7; 128 + 8568 = 8696.
        // TURBO8 816: 11.61 -> 11; 128 + 8976 = 9104.
        // TURBO  612: 15.48 -> 15; 128 + 9180 = 9308.
        // TURBO+ 510: 18.57 -> 18; 128 + 9180 = 9308.
        // TURBO++ 64APSK 384 data, 16/2: 24 * 18 = 432;
        //        9472 / 432 = 21.93 -> 21; 128 + 9072 = 9200.
        check_geometry(
            QO100_FAMILY.profiles,
            &[
                (1296, 1, 1424),
                (1224, 3, 3800),
                (816, 7, 5840),
                (816, 9, 7472),
                (612, 12, 7472),
                (510, 15, 7778),
                (1224, 6, 7472),
                (1224, 7, 8696),
                (816, 11, 9104),
                (612, 15, 9308),
                (510, 18, 9308),
                (432, 21, 9200),
            ],
        );
    }

    #[test]
    fn k_bytes_per_rate() {
        let p = FM_FAMILY.profiles;
        assert_eq!(p[0].k_bytes(), 144);
        assert_eq!(p[3].k_bytes(), 216);
        assert_eq!(p[4].k_bytes(), 240);
        let q = |name| QO100_FAMILY.profile_by_name(name).unwrap().k_bytes();
        assert_eq!(q("HIGH8"), 216);
        assert_eq!(q("HIGH4"), 216);
        assert_eq!(q("TURBO+"), 216);
        assert_eq!(q("TURBO++"), 216);
    }

    #[test]
    fn r_out_matches_spec_formulas() {
        let g = APSK16_GAMMA;
        let (g1, g2) = APSK32_GAMMA;
        let (h1, h2, h3) = APSK64_GAMMA;
        let r16 = (4.0 / (1.0 / (g * g) + 3.0)).sqrt();
        let r32 = g2 * (8.0 / (1.0 + 3.0 * g1 * g1 + 4.0 * g2 * g2)).sqrt();
        let r64 = h3 * (16.0 / (1.0 + 3.0 * h1 * h1 + 5.0 * h2 * h2 + 7.0 * h3 * h3)).sqrt();
        let [k1, k2, k3, k4, k5] = APSK128_GAMMA;
        let r128 =
            k5 * (8.0 / (1.0 + k1 * k1 + k2 * k2 + k3 * k3 + k4 * k4 + 3.0 * k5 * k5)).sqrt();
        let g256 = APSK256_GAMMA;
        let r256 = g256[6] * (8.0 / (1.0 + g256.iter().map(|g| g * g).sum::<f64>())).sqrt();
        for p in all_profiles() {
            let want = match p.constellation {
                C::Qpsk | C::Psk8 => 1.0,
                C::Apsk16 => r16,
                C::Apsk32 => r32,
                C::Apsk64 => r64,
                C::Apsk128 => r128,
                C::Apsk256 => r256,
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
        // Up to 64APSK only: the DVB-S2X 128APSK and 256APSK outer rings
        // have no point at the QPSK angles (spec section 5).
        for p in all_profiles().filter(|p| p.constellation.bits_per_sym() <= 6) {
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

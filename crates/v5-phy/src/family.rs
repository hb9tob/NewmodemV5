//! Channel families (spec sections 1, 2.1 and 8): each family is data, a
//! profile table with its own `profile_index` numbering and a carrier
//! policy. The family is a station setting, never signalled on air: TX and
//! RX are given the same family by the layer that owns the station
//! settings, and every crate below takes it explicitly.

use std::f64::consts::PI;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::profile::{Profile, FM_PROFILES, QO100_PROFILES};

/// Identifier of a channel family (serialised as `"fm"`, `"qo100"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FamilyId {
    /// NBFM via repeater (spec section 2).
    Fm,
    /// Linear SSB (USB) through the QO-100 narrowband transponder (spec
    /// section 2.2).
    Qo100,
}

impl FamilyId {
    /// Every family, in display order.
    pub const ALL: [FamilyId; 2] = [FamilyId::Fm, FamilyId::Qo100];

    /// Serialised name (`"fm"`, `"qo100"`).
    pub fn as_str(self) -> &'static str {
        match self {
            FamilyId::Fm => "fm",
            FamilyId::Qo100 => "qo100",
        }
    }

    /// The family's data.
    pub fn family(self) -> &'static ChannelFamily {
        family(self)
    }
}

impl fmt::Display for FamilyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Unknown family name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownFamily(pub String);

impl fmt::Display for UnknownFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown channel family '{}' (fm, qo100)", self.0)
    }
}

impl std::error::Error for UnknownFamily {}

impl FromStr for FamilyId {
    type Err = UnknownFamily;

    /// `fm` or `qo100` (case-insensitive, `qo-100` accepted).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fm" => Ok(FamilyId::Fm),
            "qo100" | "qo-100" => Ok(FamilyId::Qo100),
            _ => Err(UnknownFamily(s.to_string())),
        }
    }
}

/// Carrier-offset policy of a family (spec section 8). Physics of the
/// channel, read by the receiver as data.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CarrierPolicy {
    /// CFO searched each side of the expected audio centre (Hz); 0: the
    /// family has no CFO beyond the deadband.
    pub cfo_search_hz: f64,
    /// The carrier offset is tied to the clock (fc * eps) and the carrier
    /// phase of the sub-blocks refines the timing.
    pub carrier_tied_to_clock: bool,
    /// Sub-blocks of the non-coherent detection metric (1: coherent).
    pub m_det: usize,
    /// Span of the detection frequency grid each side of the coarse CFO
    /// estimate (Hz), beyond the carrier part of the clock offset: covers
    /// the bias of the coarse estimator. 0 when the CFO is not searched.
    pub cfo_grid_span_hz: f64,
    /// Error (Hz/s) allowed on the carrier predicted from the last
    /// superframe: the CFO grid of a followed burst spans this times the time
    /// since then, plus one grid step. 0 when the CFO is not searched.
    pub cfo_drift_hz_per_s: f64,
    /// Fastest carrier rate (Hz/s, either way) looked for within a
    /// superframe. 0 when the carrier is tied to the clock.
    pub cfo_rate_max_hz_per_s: f64,
    /// Widest span of the frequency grid each side of the CFO of the last
    /// superframe decoded (Hz).
    pub cfo_track_max_hz: f64,
    /// Near range of the coarse CFO (Hz): searched each side of the expected
    /// audio centre before the whole `cfo_search_hz`, so that a stronger
    /// station further away does not hide the one tuned to; and each side
    /// of the CFO of the last superframe decoded, in the further attempt at
    /// a superframe of a followed burst.
    pub cfo_near_hz: f64,
    /// Search windows per window searched beyond the near range.
    pub far_every: u64,
    /// Start offsets searched each side of the predicted start of a
    /// followed burst's superframe (s): a transmission gap delays the rest.
    pub track_reach_s: f64,
    /// Consecutive superframes missed after which a followed burst is lost.
    pub lost_sfs: usize,
    /// Further attempts at a followed burst's superframe that was not found
    /// or not fully decoded.
    pub retry_max: usize,
    /// Detection threshold: peak metric over the median sidelobe metric of
    /// the same window.
    pub detection_k: f64,
    /// Detection threshold near a superframe start predicted by the caller
    /// (grid prior: the next SF of a burst whose CTRL decoded). The prior
    /// narrows the search to a few symbols instead of a whole window of
    /// lags, so far fewer sidelobe trials compete; every other check (sub-
    /// block line fit, CTRL profile) still runs.
    pub prior_k: f64,
    /// Symbol-rate line threshold (spec section 8, QO-100 step 1): a rate
    /// is on air when its squared-envelope line is at least `line_k` times
    /// the median of its reference cells. Unused when the carrier is tied
    /// to the clock (every searched profile is correlated, the SFO comes
    /// from the carrier phase).
    pub line_k: f64,
    /// Blocks of the known symbols of an SF whose carrier phases give the
    /// fine CFO (N_CFO). Unused when the carrier is tied to the clock (CFO
    /// = 0).
    pub cfo_blocks: usize,
    /// Kalman-RTS initial phase-rate uncertainty (Hz, 1 sigma).
    pub rate_sd_hz: f64,
    /// Kalman-RTS phase-rate process noise: white frequency random walk
    /// (Hz^2 / s, variance growth of the rate per second).
    pub rate_noise_hz2_per_s: f64,
    /// Kalman-RTS phase random walk: Lorentzian line width of the carrier
    /// phase noise (Hz) the tracker is set for (0: none).
    pub phase_noise_hz: f64,
}

impl CarrierPolicy {
    /// Phase-rate process noise as a white phase acceleration (rad^2 / s^3).
    pub fn phase_q_per_s3(&self) -> f64 {
        self.rate_noise_hz2_per_s * ((2.0 * PI) * (2.0 * PI))
    }

    /// Phase random-walk intensity (rad^2 / s) of the line width.
    pub fn phase_walk_per_s(&self) -> f64 {
        2.0 * PI * self.phase_noise_hz
    }
}

/// One channel family: its profile table and its carrier policy.
#[derive(Debug)]
pub struct ChannelFamily {
    pub id: FamilyId,
    /// Profile table, indexed by `profile_index`.
    pub profiles: &'static [Profile],
    pub carrier: CarrierPolicy,
}

impl ChannelFamily {
    /// The profile named `name` (case-insensitive) in this family.
    pub fn profile_by_name(&self, name: &str) -> Option<&'static Profile> {
        self.profiles
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
    }

    /// The profile with `profile_index` `index` in this family (CTRL
    /// resolution, spec section 2.1).
    pub fn profile(&self, index: u8) -> Option<&'static Profile> {
        self.profiles.iter().find(|p| p.index == index)
    }

    /// Whether `p` is one of this family's profiles.
    pub fn contains(&self, p: &Profile) -> bool {
        p.family == self.id
    }
}

/// FM: CFO = 0 (deadband 1.5 Hz), carrier tied to the clock, coherent
/// detection (spec section 8).
///
/// Thresholds measured through the NBFM simulator
/// (`examples/acquire_study.rs`, results/acquire/): no final detection at
/// K >= 5 in 15 min of open-squelch noise and speech, largest speech
/// candidate 6.04, per-window false alarms extrapolated to ~3e-6 at 6.5;
/// SFs score >= 10.2 down to 10 dB (ULTRA, the lowest). Near a predicted
/// start, 5.0: no final detection at K >= 5 over the same 15 min searched
/// everywhere.
pub static FM_FAMILY: ChannelFamily = ChannelFamily {
    id: FamilyId::Fm,
    profiles: &FM_PROFILES,
    carrier: CarrierPolicy {
        cfo_search_hz: 0.0,
        carrier_tied_to_clock: true,
        m_det: 1,
        cfo_grid_span_hz: 0.0,
        cfo_drift_hz_per_s: 0.0,
        cfo_rate_max_hz_per_s: 0.0,
        cfo_track_max_hz: 0.0,
        cfo_near_hz: 0.0,
        far_every: 1,
        track_reach_s: 0.0,
        lost_sfs: 0,
        retry_max: 0,
        detection_k: 6.5,
        prior_k: 5.0,
        line_k: 0.0,
        cfo_blocks: 0,
        rate_sd_hz: 1.5,
        // 10 rad^2 / s^3 of white phase acceleration.
        rate_noise_hz2_per_s: 10.0 / ((2.0 * PI) * (2.0 * PI)),
        phase_noise_hz: 0.0,
    },
};

/// QO-100: CFO searched within +-2 kHz, carrier not tied to the clock
/// (spec section 8). `m_det` and the Kalman values are provisional: the
/// receiver still runs with CFO = 0 and the FM tracking values; they are
/// fixed with the QO-100 acquisition.
pub static QO100_FAMILY: ChannelFamily = ChannelFamily {
    id: FamilyId::Qo100,
    profiles: &QO100_PROFILES,
    carrier: CarrierPolicy {
        cfo_search_hz: 2000.0,
        carrier_tied_to_clock: false,
        m_det: 8,
        cfo_grid_span_hz: 25.0,
        // Spec sections 8 and 9.
        cfo_drift_hz_per_s: 0.5,
        // 1.7 Hz/s seen on air, at the start of a transmission.
        cfo_rate_max_hz_per_s: 3.0,
        cfo_track_max_hz: 5.0,
        cfo_near_hz: 300.0,
        far_every: 3,
        // Gaps of 34..103 ms seen on air.
        track_reach_s: 0.15,
        lost_sfs: 2,
        retry_max: 2,
        detection_k: 3.5,
        prior_k: 3.0,
        // results/acquire/2026-12-12-stages: true lines >= 150 at every
        // decoding limit, false lines <= 21.8 (noise) and 93 (speech).
        line_k: 40.0,
        cfo_blocks: 32,
        rate_sd_hz: 1.5,
        rate_noise_hz2_per_s: 10.0 / ((2.0 * PI) * (2.0 * PI)),
        phase_noise_hz: 1.0,
    },
};

/// The family `id`.
pub fn family(id: FamilyId) -> &'static ChannelFamily {
    match id {
        FamilyId::Fm => &FM_FAMILY,
        FamilyId::Qo100 => &QO100_FAMILY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        for id in FamilyId::ALL {
            assert_eq!(id.as_str().parse::<FamilyId>(), Ok(id));
            assert_eq!(family(id).id, id);
            assert_eq!(
                serde_json::to_string(&id).unwrap(),
                format!("\"{}\"", id.as_str())
            );
            assert_eq!(
                serde_json::from_str::<FamilyId>(&format!("\"{id}\"")).unwrap(),
                id
            );
        }
        assert_eq!("QO-100".parse::<FamilyId>(), Ok(FamilyId::Qo100));
        assert!("hf".parse::<FamilyId>().is_err());
    }

    #[test]
    fn profiles_belong_to_their_family() {
        for id in FamilyId::ALL {
            let f = family(id);
            for p in f.profiles {
                assert_eq!(p.family, id, "{}", p.name);
                assert_eq!(f.profile(p.index), Some(p));
                assert!(f.contains(p));
            }
            let last = f.profiles.last().unwrap().index;
            assert!(f.profile(last + 1).is_none());
        }
        // Spec section 2.2: QO-100 index 5 is not assigned.
        assert!(QO100_FAMILY.profile(5).is_none());
        assert_eq!(QO100_FAMILY.profile(6).unwrap().name, "HIGH+");
    }

    #[test]
    fn names_resolve_within_the_family() {
        for id in FamilyId::ALL {
            let f = family(id);
            for p in f.profiles {
                assert_eq!(f.profile_by_name(&p.name.to_lowercase()), Some(p));
            }
            assert!(f.profile_by_name("FAST").is_none());
        }
        // Same name, different index: resolution is per family.
        assert_eq!(FM_FAMILY.profile_by_name("HIGH8").unwrap().index, 12);
        assert_eq!(QO100_FAMILY.profile_by_name("HIGH8").unwrap().index, 3);
        assert!(QO100_FAMILY.profile_by_name("INSANE8").is_none());
        assert!(QO100_FAMILY.profile_by_name("HIGH56").is_none());
        assert_eq!(QO100_FAMILY.profile_by_name("TURBO8").unwrap().index, 9);
    }

    #[test]
    fn carrier_policy_from_spec_section_8() {
        let fm = FM_FAMILY.carrier;
        assert_eq!(
            (fm.cfo_search_hz, fm.carrier_tied_to_clock, fm.m_det),
            (0.0, true, 1)
        );
        assert_eq!(fm.phase_q_per_s3(), 10.0);
        let qo = QO100_FAMILY.carrier;
        assert_eq!(
            (qo.cfo_search_hz, qo.carrier_tied_to_clock),
            (2000.0, false)
        );
    }
}

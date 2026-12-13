//! RX audio plan of an SDR receiver in SSB (QO-100 station setting, spec
//! section 1): with an RX audio shift, the band a profile may occupy at the
//! receiver is its centre plus the shift, +- half its RRC band, +- the CFO
//! searched (spec section 8). It must lie inside the SSB chain's audio
//! passband: above the sub-audio high-pass, below the SSB filter edge.

use sdr_dsp::audio_filters::SubAudioHpf;
use v5_phy::{family, Profile};

/// Lowest audio frequency the SDR SSB chain passes (Hz): its sub-audio
/// high-pass corner.
pub const AUDIO_LOW_HZ: f64 = SubAudioHpf::DEFAULT_CORNER_HZ as f64;

/// A profile whose band does not fit the receiver.
#[derive(Clone, Debug, PartialEq)]
pub struct Misfit {
    pub profile: &'static str,
    /// Audio band the profile may occupy (Hz).
    pub lo_hz: f64,
    pub hi_hz: f64,
}

/// Audio band (Hz) `p` may occupy at a receiver shifted by `shift_hz`:
/// centre + shift +- (Rs (1 + beta) / 2 + CFO searched).
pub fn needed_band_hz(p: &Profile, shift_hz: f64) -> (f64, f64) {
    let reach = p.symbol_rate() * (1.0 + p.beta) / 2.0 + family(p.family).carrier.cfo_search_hz;
    let centre = p.centre_hz + shift_hz;
    (centre - reach, centre + reach)
}

/// Profiles of `profiles` whose band leaves the passband
/// `AUDIO_LOW_HZ ..= filter_hz` of a receiver shifted by `shift_hz`.
pub fn misfits(profiles: &[&'static Profile], shift_hz: f64, filter_hz: f64) -> Vec<Misfit> {
    profiles
        .iter()
        .filter_map(|p| {
            let (lo_hz, hi_hz) = needed_band_hz(p, shift_hz);
            (lo_hz < AUDIO_LOW_HZ || hi_hz > filter_hz).then_some(Misfit {
                profile: p.name,
                lo_hz,
                hi_hz,
            })
        })
        .collect()
}

/// Operator warnings (French, GUI strings) for an SSB receiver shifted by
/// `shift_hz` with a `filter_hz` filter searching `profiles`; empty when the
/// plan is sound.
pub fn warnings(profiles: &[&'static Profile], shift_hz: f64, filter_hz: f64) -> Vec<String> {
    let mut out = Vec::new();
    let searches_cfo = profiles
        .first()
        .is_some_and(|p| family(p.family).carrier.cfo_search_hz > 0.0);
    if shift_hz != 0.0 && !searches_cfo {
        out.push(
            "Le décalage audio RX n'est pris en compte qu'en famille QO-100 : \
             mettez-le à 0 Hz."
                .to_string(),
        );
    }
    for m in misfits(profiles, shift_hz, filter_hz) {
        out.push(format!(
            "{} occupe {:.0}–{:.0} Hz avec la recherche CFO ±{:.0} Hz : hors du filtre \
             {:.0}–{:.0} Hz (décalage ou largeur SSB à revoir).",
            m.profile,
            m.lo_hz,
            m.hi_hz,
            profiles
                .first()
                .map_or(0.0, |p| family(p.family).carrier.cfo_search_hz),
            AUDIO_LOW_HZ,
            filter_hz
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_phy::QO100_FAMILY;

    fn all() -> Vec<&'static Profile> {
        QO100_FAMILY.profiles.iter().collect()
    }

    fn by_name(n: &str) -> &'static Profile {
        QO100_FAMILY.profile_by_name(n).unwrap()
    }

    /// HIGH8: centre + shift +- (Rs (1 + beta) / 2 + 300 Hz).
    #[test]
    fn band_is_centre_plus_shift_plus_reach() {
        let p = by_name("HIGH8");
        let reach = p.symbol_rate() * (1.0 + p.beta) / 2.0 + 300.0;
        for shift in [0.0, 1300.0] {
            let (lo, hi) = needed_band_hz(p, shift);
            assert!((lo - (p.centre_hz + shift - reach)).abs() < 1e-9, "{lo}");
            assert!((hi - (p.centre_hz + shift + reach)).abs() < 1e-9, "{hi}");
        }
    }

    /// A transceiver-like 2.7 kHz receiver without shift cannot hold the
    /// CFO search of any 2000 Bd profile; the suggested QO-100 preset
    /// (1300 Hz, 5.5 kHz) holds every profile.
    #[test]
    fn suggested_preset_fits_every_profile() {
        assert!(misfits(&all(), 0.0, 2700.0)
            .iter()
            .any(|m| m.profile == "HIGH8"));
        assert_eq!(misfits(&all(), 1300.0, 5500.0), []);
        assert!(warnings(&all(), 1300.0, 5500.0).is_empty());
        // Too much shift pushes the top out of the filter.
        let w = warnings(&all(), 2500.0, 5500.0);
        assert!(!w.is_empty() && w[0].contains("hors du filtre"), "{w:?}");
    }

    /// A shift in the FM family is not used by the decoder: say so.
    #[test]
    fn shift_outside_qo100_is_flagged() {
        let fm: Vec<&'static Profile> = v5_phy::FM_FAMILY.profiles.iter().take(1).collect();
        let w = warnings(&fm, 1300.0, 5500.0);
        assert!(w[0].contains("QO-100"), "{w:?}");
    }
}

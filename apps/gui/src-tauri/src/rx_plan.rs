//! RX audio plan of an SDR receiver in SSB (QO-100 station setting, spec
//! section 1): a profile fits when its signal, received on frequency, goes
//! through the SSB chain: its centre plus the RX audio shift, +- half its
//! symbol rate, between the edges of its filter.
//! The roll-off outside that band may be cut, as the TX filter does with the
//! 2400 Bd profiles (spec section 2.2): the equaliser absorbs it.

use sdr_dsp::ssb_rx_chain::{ssb_high_hz, SSB_LOW_HZ};
use v5_phy::Profile;

/// Audio band (Hz) the SDR SSB chain passes with a `filter_hz` filter.
fn passband_hz(filter_hz: f64) -> (f64, f64) {
    (
        f64::from(SSB_LOW_HZ),
        f64::from(ssb_high_hz(filter_hz as f32)),
    )
}

/// A profile whose band does not fit the receiver.
#[derive(Clone, Debug, PartialEq)]
pub struct Misfit {
    pub profile: &'static str,
    /// Audio band the profile needs (Hz).
    pub lo_hz: f64,
    pub hi_hz: f64,
}

/// Audio band (Hz) `p` needs at a receiver on frequency, shifted by
/// `shift_hz`: centre + shift +- Rs / 2.
pub fn needed_band_hz(p: &Profile, shift_hz: f64) -> (f64, f64) {
    let reach = p.symbol_rate() / 2.0;
    let centre = p.centre_hz + shift_hz;
    (centre - reach, centre + reach)
}

/// Profiles of `profiles` whose band leaves the passband
/// of a `filter_hz` wide receiver shifted by `shift_hz`.
pub fn misfits(profiles: &[&'static Profile], shift_hz: f64, filter_hz: f64) -> Vec<Misfit> {
    let (pass_lo, pass_hi) = passband_hz(filter_hz);
    profiles
        .iter()
        .filter_map(|p| {
            let (lo_hz, hi_hz) = needed_band_hz(p, shift_hz);
            (lo_hz < pass_lo || hi_hz > pass_hi).then_some(Misfit {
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
    let (pass_lo, pass_hi) = passband_hz(filter_hz);
    for m in misfits(profiles, shift_hz, filter_hz) {
        out.push(format!(
            "{} occupe {:.0}–{:.0} Hz : hors du filtre {:.0}–{:.0} Hz (bande SSB à \
             revoir).",
            m.profile, m.lo_hz, m.hi_hz, pass_lo, pass_hi
        ));
    }
    out
}

/// Where the signals of a group of profiles land in the received audio: one
/// band per symbol rate and centre, centre + shift +- Rs(1+beta)/2.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ModeBand {
    /// Symbol rate, e.g. "2000 Bd".
    pub label: String,
    pub lo_hz: f64,
    pub hi_hz: f64,
    /// The profiles that use this band.
    pub profiles: Vec<&'static str>,
}

/// What the RX spectrum shows: the mode bands and, for an SDR receiver in
/// SSB, the top of its filter (Hz), which the shown span reaches.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct RxAudioView {
    pub bands: Vec<ModeBand>,
    pub audio_top_hz: Option<f64>,
}

/// The bands of `profiles` at a receiver shifted by `shift_hz`, lowest
/// symbol rate first.
pub fn mode_bands(profiles: &[&'static Profile], shift_hz: f64) -> Vec<ModeBand> {
    let mut out: Vec<ModeBand> = Vec::new();
    let mut sorted = profiles.to_vec();
    sorted.sort_by(|a, b| a.symbol_rate().total_cmp(&b.symbol_rate()));
    for p in sorted {
        let half = p.symbol_rate() * (1.0 + p.beta) / 2.0;
        let (lo_hz, hi_hz) = (p.centre_hz + shift_hz - half, p.centre_hz + shift_hz + half);
        match out
            .iter_mut()
            .find(|b| (b.lo_hz - lo_hz).abs() < 1.0 && (b.hi_hz - hi_hz).abs() < 1.0)
        {
            Some(b) => b.profiles.push(p.name),
            None => out.push(ModeBand {
                label: format!("{:.0} Bd", p.symbol_rate()),
                lo_hz,
                hi_hz,
                profiles: vec![p.name],
            }),
        }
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

    /// HIGH8: centre + shift +- Rs / 2.
    #[test]
    fn band_is_centre_plus_shift_plus_reach() {
        let p = by_name("HIGH8");
        let reach = p.symbol_rate() / 2.0;
        for shift in [0.0, 1300.0] {
            let (lo, hi) = needed_band_hz(p, shift);
            assert!((lo - (p.centre_hz + shift - reach)).abs() < 1e-9, "{lo}");
            assert!((hi - (p.centre_hz + shift + reach)).abs() < 1e-9, "{hi}");
        }
    }

    /// On frequency, a transceiver-like 2.7 kHz receiver without shift holds
    /// every profile, as does the suggested QO-100 preset (2200 Hz, 7 kHz), even
    /// for a station at either end of the CFO search range;
    /// 2.4 kHz (200-2600 Hz) does not hold 2400 Bd, 2.2 kHz not even 2000 Bd.
    #[test]
    fn suggested_preset_fits_every_profile() {
        assert_eq!(misfits(&all(), 0.0, 2700.0), []);
        let out = |filter_hz: f64, name: &str| {
            misfits(&all(), 0.0, filter_hz)
                .iter()
                .any(|m| m.profile == name)
        };
        assert!(out(2400.0, "TURBO8") && !out(2400.0, "HIGH8"));
        assert!(out(2200.0, "HIGH8") && !out(2200.0, "NORMAL"));
        let reach = QO100_FAMILY.carrier.cfo_search_hz;
        for cfo in [-reach, 0.0, reach] {
            assert_eq!(misfits(&all(), 2200.0 + cfo, 7000.0), []);
        }
        assert!(warnings(&all(), 2200.0, 7000.0).is_empty());
        // Too much shift pushes the top out of the filter.
        let w = warnings(&all(), 3500.0, 5500.0);
        assert!(!w.is_empty() && w[0].contains("hors du filtre"), "{w:?}");
    }

    /// One band per symbol rate, every profile in one of them, at the place
    /// of an on-frequency signal plus the shift.
    #[test]
    fn one_band_per_rate_with_its_profiles() {
        let bands = mode_bands(&all(), 2200.0);
        let rates: std::collections::BTreeSet<u64> = all()
            .iter()
            .map(|p| p.symbol_rate().round() as u64)
            .collect();
        assert_eq!(bands.len(), rates.len(), "{bands:?}");
        let listed: usize = bands.iter().map(|b| b.profiles.len()).sum();
        assert_eq!(listed, all().len());
        let p = by_name("HIGH8");
        let b = bands
            .iter()
            .find(|b| b.profiles.contains(&"HIGH8"))
            .unwrap();
        let half = p.symbol_rate() * (1.0 + p.beta) / 2.0;
        assert!((b.lo_hz - (p.centre_hz + 2200.0 - half)).abs() < 1e-9);
        assert_eq!(b.label, format!("{:.0} Bd", p.symbol_rate()));
        assert!(bands.windows(2).all(|w| w[0].label != w[1].label));
    }
}

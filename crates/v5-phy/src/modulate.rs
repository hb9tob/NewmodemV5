//! Symbols -> 48 kHz real audio: RRC pulse shaping at the profile's roll-off
//! and samples per symbol, upconversion to the profile centre frequency,
//! peak normalisation to the TX level (`v5-dsp::modulator`).

use v5_dsp::modulator::{modulate, shape_passband};
use v5_dsp::rrc::rrc_taps;
use v5_dsp::types::Complex64;

use crate::profile::{Profile, RRC_SPAN_SYM};

/// Default TX peak level (dBFS): middle of the -6..-9 dBFS sweet spot
/// measured end to end via HB9MM (spec section 1).
pub const TX_LEVEL_DBFS_DEFAULT: f32 = -8.0;

/// TX options of the PHY.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TxOptions {
    /// Output peak level in dBFS (<= 0).
    pub level_dbfs: f32,
}

impl Default for TxOptions {
    fn default() -> Self {
        Self {
            level_dbfs: TX_LEVEL_DBFS_DEFAULT,
        }
    }
}

impl TxOptions {
    /// Linear peak amplitude (full scale = 1.0).
    pub fn peak(&self) -> f32 {
        assert!(self.level_dbfs <= 0.0, "TX level above full scale");
        10f32.powf(self.level_dbfs / 20.0)
    }
}

/// Sample index of the centre of symbol 0 in the output of
/// [`modulate_symbols`] (symbol `n` is centred at `n * sps + offset`).
pub fn symbol0_sample(profile: &Profile) -> usize {
    RRC_SPAN_SYM * profile.sps / 2
}

/// Pulse-shape and upconvert `symbols` to real 48 kHz samples, peak
/// normalised to `opts.level_dbfs`.
pub fn modulate_symbols(profile: &Profile, symbols: &[Complex64], opts: &TxOptions) -> Vec<f32> {
    let taps = rrc_taps(profile.beta, RRC_SPAN_SYM, profile.sps);
    modulate(
        symbols,
        profile.sps,
        profile.sps,
        &taps,
        profile.centre_hz,
        opts.peak(),
    )
}

/// Pulse-shape and upconvert `symbols` exactly as [`modulate_symbols`] does,
/// without the level normalisation: the waveform is linear in `symbols`.
/// The RX builds its detection templates with it.
pub fn shape_symbols(profile: &Profile, symbols: &[Complex64]) -> Vec<f32> {
    let taps = rrc_taps(profile.beta, RRC_SPAN_SYM, profile.sps);
    shape_passband(symbols, profile.sps, &taps, profile.centre_hz)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pn::lead_in;
    use crate::profile::default_profiles;

    #[test]
    fn default_level_is_minus_8_dbfs() {
        let p = &default_profiles()[2];
        let out = modulate_symbols(p, &lead_in(p), &TxOptions::default());
        let peak = out.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!((20.0 * peak.log10() + 8.0).abs() < 1e-3, "peak {peak}");
    }

    #[test]
    fn level_is_configurable() {
        let p = &default_profiles()[0];
        let opts = TxOptions { level_dbfs: -3.0 };
        let out = modulate_symbols(p, &lead_in(p), &opts);
        let peak = out.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!((peak - opts.peak()).abs() < 1e-6);
    }

    #[test]
    fn shape_is_modulate_up_to_scale() {
        let p = &default_profiles()[3];
        let syms = lead_in(p);
        let m = modulate_symbols(p, &syms, &TxOptions::default());
        let s = shape_symbols(p, &syms);
        let k = m[1000] / s[1000];
        assert!(m.iter().zip(&s).all(|(a, b)| (a - k * b).abs() < 1e-5));
    }

    #[test]
    fn output_length() {
        for p in default_profiles() {
            let syms = lead_in(p);
            let out = modulate_symbols(p, &syms, &TxOptions::default());
            assert_eq!(
                out.len(),
                (syms.len() - 1) * p.sps + RRC_SPAN_SYM * p.sps + 1
            );
            assert_eq!(symbol0_sample(p) * 2 + 1, RRC_SPAN_SYM * p.sps + 1);
        }
    }
}

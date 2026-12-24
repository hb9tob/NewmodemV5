//! Probe of the connected mode (`docs/V5_CONNECTED_SPEC.md` section 8):
//! known symbols over the whole band of the fastest profiles, at several
//! levels around the station's present one, behind an S frame.
//!
//! ```text
//! [LEAD-IN][S frame][GAP][-9 dB][-6 dB][-3 dB][0 dB][+3 dB]
//! ```
//!
//! One PN sequence runs through the segments: segment `i` carries its
//! outputs `400 i ..+ 400`. The receiver is [`crate::rx::probe`].

use v5_dsp::profile_types::{ConstellationType, LdpcRate};
use v5_dsp::types::Complex64;

use crate::connected::after_head;
use crate::family::FamilyId;
use crate::modulate::{shape_symbols, TxOptions};
use crate::pn::{pn_qpsk, FRAME_TAG};
use crate::profile::Profile;

/// Symbols of one segment.
pub const PROBE_SEGMENT_SYMS: usize = 400;
/// Level of each segment relative to the station's present level (dB).
pub const PROBE_LEVELS_DB: [f32; 5] = [-9.0, -6.0, -3.0, 0.0, 3.0];

static WAVEFORM: Profile = Profile {
    family: FamilyId::Fm,
    index: 0xF2,
    name: "PROBE",
    constellation: ConstellationType::Qpsk,
    ldpc_rate: LdpcRate::R1_2,
    sps: 18,
    beta: 0.20,
    pilot_d: 32,
    pilot_p: 2,
    centre_hz: 1900.0,
};

/// Pulse shaping and carrier of the probe.
pub fn probe_waveform() -> &'static Profile {
    &WAVEFORM
}

/// Duration of the probe (s).
pub fn probe_duration_s() -> f64 {
    WAVEFORM.symbols_to_s(PROBE_LEVELS_DB.len() * PROBE_SEGMENT_SYMS)
}

/// The probe with segment `i` scaled by `gains[i]`, no level normalisation.
pub(crate) fn shaped(gains: &[f64]) -> Vec<f32> {
    let syms = pn_qpsk(&WAVEFORM, FRAME_TAG, gains.len() * PROBE_SEGMENT_SYMS, 1.0);
    let syms: Vec<Complex64> = syms
        .chunks(PROBE_SEGMENT_SYMS)
        .zip(gains)
        .flat_map(|(s, &g)| s.iter().map(move |v| v * g))
        .collect();
    shape_symbols(&WAVEFORM, &syms)
}

/// Amplitude of each segment relative to a peak of full scale, for a
/// station at `level_dbfs`: never over full scale.
fn segment_peaks(level_dbfs: f32) -> [f64; PROBE_LEVELS_DB.len()] {
    PROBE_LEVELS_DB.map(|d| 10f64.powf((level_dbfs + d).min(0.0) as f64 / 20.0))
}

/// `lead_in_s` of lead-in, the S frames `heads`, the gap, the probe, as
/// 48 kHz real samples around the TX level of `opts`.
pub fn probe_transmission_samples(
    lead_in_s: f64,
    heads: &[impl AsRef<[u8]>],
    opts: &TxOptions,
) -> Vec<f32> {
    let unit = shaped(&[1.0; PROBE_LEVELS_DB.len()]);
    let peak = unit.iter().fold(0.0f32, |m, v| m.max(v.abs())) as f64;
    let probe = shaped(&segment_peaks(opts.level_dbfs).map(|a| a / peak));
    after_head(lead_in_s, heads, &WAVEFORM, &probe, opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_from_the_spec() {
        assert!((probe_duration_s() - 0.75).abs() < 1e-9);
        let half = (1.0 + WAVEFORM.beta) * WAVEFORM.symbol_rate() / 2.0;
        assert!((WAVEFORM.centre_hz - half - 300.0).abs() < 1e-6);
        assert!((WAVEFORM.centre_hz + half - 3500.0).abs() < 1e-6);
    }

    #[test]
    fn segments_step_and_never_exceed_full_scale() {
        let peaks = |level: f32| -> Vec<f32> {
            let x = probe_transmission_samples(0.0, &[[1; 36]], &TxOptions { level_dbfs: level });
            let seg = PROBE_SEGMENT_SYMS * WAVEFORM.sps;
            let first = x.len() - 5 * seg;
            (0..5)
                .map(|i| {
                    let s = &x[first + i * seg + 400..first + (i + 1) * seg - 400];
                    20.0 * (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).log10() / 2.0
                })
                .collect()
        };
        let p = peaks(-8.0);
        for w in p.windows(2) {
            assert!((w[1] - w[0] - 3.0).abs() < 0.4, "{p:?}");
        }
        // At -1 dBFS the last step is limited to 1 dB.
        let p = peaks(-1.0);
        assert!((p[4] - p[3] - 1.0).abs() < 0.4, "{p:?}");
        let x = probe_transmission_samples(0.0, &[[1; 36]], &TxOptions { level_dbfs: 0.0 });
        assert!(x.iter().all(|v| v.abs() <= 1.0 + 1e-6));
    }
}

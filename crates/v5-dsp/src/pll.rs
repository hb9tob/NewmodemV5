//! DD-PLL 2nd order (Decision-Directed Phase-Locked Loop).
//!
//! Reference: Meyr/Moeneclaey ch 8.
//! Phase error for APSK: phi = Im(y * conj(d)) / |d|^2
//!
//! The loop is exposed both as a one-call step ([`DdPll::derotate_and_update`])
//! and as its three parts ([`DdPll::derotate`], [`phase_error`],
//! [`DdPll::update`]) for callers that gate the update on a confidence test
//! (see [`crate::phase_smoother`]).

use crate::types::Complex64;

#[derive(Clone)]
pub struct DdPll {
    pub theta: f64,
    pub nu: f64,
    pub alpha: f64,
    pub beta: f64,
}

impl DdPll {
    pub fn new(alpha: f64, beta: f64) -> Self {
        DdPll {
            theta: 0.0,
            nu: 0.0,
            alpha,
            beta,
        }
    }

    /// De-rotate `y` by the current phase estimate (no state change).
    pub fn derotate(&self, y: Complex64) -> Complex64 {
        y * Complex64::from_polar(1.0, -self.theta)
    }

    /// Advance the loop with phase error `phi` (rad): proportional + integral
    /// update, with the frequency state coasting the phase.
    pub fn update(&mut self, phi: f64) {
        self.theta += self.alpha * phi + self.nu;
        self.nu += self.beta * phi;
    }

    /// De-rotate input and update PLL state.
    /// Returns the de-rotated symbol.
    pub fn derotate_and_update(&mut self, y: Complex64, decision: Complex64) -> Complex64 {
        let y_rot = self.derotate(y);
        if let Some(phi) = phase_error(y_rot, decision) {
            self.update(phi);
        }
        y_rot
    }

    pub fn reset(&mut self) {
        self.theta = 0.0;
        self.nu = 0.0;
    }
}

/// Decision-directed phase error `Im(y_rot * conj(d)) / |d|^2` (rad, small
/// angle), or `None` when `d` is (numerically) zero.
pub fn phase_error(y_rot: Complex64, d: Complex64) -> Option<f64> {
    let d_mag_sq = d.norm_sqr();
    (d_mag_sq > 1e-12).then(|| (y_rot * d.conj()).im / d_mag_sq)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pll_tracks_constant_phase() {
        let mut pll = DdPll::new(0.05, 0.005);
        let phase_offset = 0.3; // radians

        // QPSK symbol at (1,0) rotated by phase_offset
        let d = Complex64::new(1.0, 0.0); // decision (ideal)
        let y = Complex64::from_polar(1.0, phase_offset); // received (rotated)

        // Run PLL for several iterations
        for _ in 0..50 {
            pll.derotate_and_update(y, d);
        }

        // Theta should converge near phase_offset (steady-state bias
        // is normal for a 2nd-order loop with finite gain)
        assert!(
            (pll.theta - phase_offset).abs() < 0.15,
            "PLL theta {} too far from {phase_offset}",
            pll.theta
        );
    }

    #[test]
    fn pll_tracks_frequency_offset() {
        let mut pll = DdPll::new(0.02, 0.002);
        let freq_offset = 0.01; // rad/symbol

        let d = Complex64::new(1.0, 0.0);
        let _last_err = f64::INFINITY;

        for k in 0..200 {
            let phase = freq_offset * k as f64;
            let y = Complex64::from_polar(1.0, phase);
            let y_rot = pll.derotate_and_update(y, d);
            let err = (y_rot - d).norm();
            if k > 100 {
                assert!(err < 0.2, "PLL not tracking at symbol {k}, err={err}");
            }
        }
    }
}

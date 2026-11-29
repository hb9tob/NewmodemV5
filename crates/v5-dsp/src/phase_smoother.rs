//! Bidirectional 2nd-order phase smoother over a block of symbols.
//!
//! Estimates the residual carrier phase `theta[k]` of a block of equalised
//! symbols from the known (or confidently estimated) references at anchor
//! positions. Two independent [`DdPll`] passes run over the block, one forward
//! and one time-reversed, each starting from a reset state; the smoothed
//! trajectory is their equal-weight average. Each pass updates only on an
//! anchor (`weights[k] > 0`) whose de-rotated symbol passes the confidence gate
//! `|d - y_rot|^2 < |d|^2`, and coasts on its frequency state elsewhere.
//!
//! This is the phase smoother of the previous iterative RX, ported as is. It
//! is NOT an inverse-covariance (Fraser-Potter / Rauch-Tung-Striebel)
//! smoother: the two passes are averaged with fixed 0.5/0.5 weights, so the
//! block edges, where one pass has not yet converged, carry half of that
//! pass's acquisition error.
//!
//! Both passes start from `theta = 0` at their first symbol, and the gate
//! rejects anchors more than 60 degrees off. The caller must therefore remove
//! any coarse phase first (e.g. a least-squares phase over the pilots), so the
//! residual stays well inside +-60 degrees at both block edges.
//!
//! The reverse pass is the forward [`DdPll`] recursion run on the reversed
//! block: the loop's frequency state then estimates the negated slope, which
//! is exactly the time-reversed recursion `theta += alpha*phi - nu`,
//! `nu -= beta*phi`.

use crate::pll::{phase_error, DdPll};
use crate::types::Complex64;

/// Smoothed residual phase (rad) for every symbol of `y`.
///
/// - `y`: equalised (gain-corrected) symbols of the block.
/// - `refs`: reference symbol per position; only read where `weights[k] > 0`.
/// - `weights`: anchor gate, `> 0` lets position `k` update the loop (pilots,
///   confident data), `0` makes the loop coast.
/// - `alpha`, `beta`: proportional and integral gains (critical damping at
///   `beta = alpha^2 / 4`).
///
/// `theta[k]` is the estimate *before* symbol `k` updates the loop, so the
/// caller de-rotates with `y[k] * exp(-j*theta[k])`.
pub fn smooth_phase(
    y: &[Complex64],
    refs: &[Complex64],
    weights: &[f64],
    alpha: f64,
    beta: f64,
) -> Vec<f64> {
    assert_eq!(y.len(), refs.len(), "y and refs must have the same length");
    assert_eq!(
        y.len(),
        weights.len(),
        "y and weights must have the same length"
    );
    let n = y.len();
    let forward = pll_pass(y, refs, weights, alpha, beta, 0..n);
    let backward = pll_pass(y, refs, weights, alpha, beta, (0..n).rev());
    forward
        .iter()
        .zip(&backward)
        .map(|(f, b)| 0.5 * (f + b))
        .collect()
}

/// One reset DD-PLL pass over `order`; returns the pre-update phase per symbol.
fn pll_pass(
    y: &[Complex64],
    refs: &[Complex64],
    weights: &[f64],
    alpha: f64,
    beta: f64,
    order: impl Iterator<Item = usize>,
) -> Vec<f64> {
    let mut pll = DdPll::new(alpha, beta);
    let mut theta = vec![0.0f64; y.len()];
    for k in order {
        theta[k] = pll.theta;
        if weights[k] <= 0.0 {
            continue;
        }
        let d = refs[k];
        let y_rot = pll.derotate(y[k]);
        if (d - y_rot).norm_sqr() >= d.norm_sqr() {
            continue;
        }
        if let Some(phi) = phase_error(y_rot, d) {
            pll.update(phi);
        }
    }
    theta
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qpsk(n: usize, seed: u32) -> Vec<Complex64> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                let q = ((s >> 16) & 3) as f64;
                Complex64::from_polar(
                    1.0,
                    std::f64::consts::FRAC_PI_4 + q * std::f64::consts::FRAC_PI_2,
                )
            })
            .collect()
    }

    fn rotate(refs: &[Complex64], phase: impl Fn(usize) -> f64) -> Vec<Complex64> {
        refs.iter()
            .enumerate()
            .map(|(k, &d)| d * Complex64::from_polar(1.0, phase(k)))
            .collect()
    }

    /// The recursion of the previous iterative RX, written out with its
    /// explicit direction sign. The port must reproduce it bit for bit.
    fn reference(
        y: &[Complex64],
        refs: &[Complex64],
        w: &[f64],
        alpha: f64,
        beta: f64,
    ) -> Vec<f64> {
        let span = y.len();
        let mut fwd = vec![0.0; span];
        let mut bwd = vec![0.0; span];
        for &forward in &[true, false] {
            let (mut theta, mut nu) = (0.0f64, 0.0f64);
            let dir = if forward { 1.0 } else { -1.0 };
            for kk in 0..span {
                let k = if forward { kk } else { span - 1 - kk };
                if forward {
                    fwd[k] = theta;
                } else {
                    bwd[k] = theta;
                }
                let yrot = y[k] * Complex64::from_polar(1.0, -theta);
                let d = refs[k];
                let dn2 = d.norm_sqr();
                if w[k] > 0.0 && dn2 > 1e-12 && (d - yrot).norm_sqr() < dn2 {
                    let phi = (yrot * d.conj()).im / dn2;
                    theta += alpha * phi + dir * nu;
                    nu += dir * beta * phi;
                }
            }
        }
        (0..span).map(|k| 0.5 * (fwd[k] + bwd[k])).collect()
    }

    #[test]
    fn matches_previous_recursion_bit_exact() {
        let n = 600;
        let refs = qpsk(n, 7);
        let y = rotate(&refs, |k| 0.4 + 3e-3 * k as f64);
        // Pilot-like anchors: 2 every 34 symbols, plus a few gated-out data.
        let w: Vec<f64> = (0..n)
            .map(|k| {
                if k % 34 >= 32 {
                    1.0
                } else if k % 7 == 0 {
                    0.3
                } else {
                    0.0
                }
            })
            .collect();
        let (alpha, beta) = (0.1, 0.0025);
        let got = smooth_phase(&y, &refs, &w, alpha, beta);
        let want = reference(&y, &refs, &w, alpha, beta);
        for (k, (g, r)) in got.iter().zip(&want).enumerate() {
            assert_eq!(g.to_bits(), r.to_bits(), "theta[{k}]: {g} vs {r}");
        }
    }

    #[test]
    fn recovers_constant_phase() {
        let n = 400;
        let refs = qpsk(n, 11);
        let y = rotate(&refs, |_| 0.3);
        let w = vec![1.0; n];
        let theta = smooth_phase(&y, &refs, &w, 0.1, 0.0025);
        for (k, &t) in theta.iter().enumerate().skip(60).take(n - 120) {
            assert!((t - 0.3).abs() < 0.02, "theta[{k}] = {t:.4}");
        }
    }

    /// On a residual phase ramp the two passes err at opposite edges; their
    /// average must beat the forward pass alone at the block start. The ramp
    /// stays inside the +-60 degree gate at both edges (0.2 -> 0.5 rad).
    #[test]
    fn smoothing_halves_the_start_error_on_a_ramp() {
        let n = 600;
        let refs = qpsk(n, 13);
        let slope = 5e-4;
        let truth = |k: usize| 0.2 + slope * k as f64;
        let y = rotate(&refs, truth);
        let w = vec![1.0; n];
        let (alpha, beta) = (0.1, 0.0025);
        let fwd = pll_pass(&y, &refs, &w, alpha, beta, 0..n);
        let sm = smooth_phase(&y, &refs, &w, alpha, beta);
        let head_err = |t: &[f64]| (0..20).map(|k| (t[k] - truth(k)).abs()).fold(0.0, f64::max);
        let (e_fwd, e_sm) = (head_err(&fwd), head_err(&sm));
        assert!(
            e_sm < 0.6 * e_fwd,
            "smoothed head error {e_sm:.4} vs forward {e_fwd:.4}"
        );
        // Mid-block both passes are locked: small error.
        for k in 200..400 {
            assert!(
                (sm[k] - truth(k)).abs() < 0.05,
                "theta[{k}] off by {:.4}",
                sm[k] - truth(k)
            );
        }
    }

    #[test]
    fn coasts_at_zero_without_anchors() {
        let n = 100;
        let refs = qpsk(n, 17);
        let y = rotate(&refs, |_| 0.5);
        let theta = smooth_phase(&y, &refs, &vec![0.0; n], 0.1, 0.0025);
        assert!(theta.iter().all(|&t| t == 0.0));
    }

    #[test]
    fn empty_block_gives_empty_trajectory() {
        assert!(smooth_phase(&[], &[], &[], 0.1, 0.0025).is_empty());
    }
}

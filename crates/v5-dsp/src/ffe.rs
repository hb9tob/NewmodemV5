//! Pilot-trained Feed-Forward Equalizer (FFE) at fractional spacing T/d_fse.
//!
//! Closed-form LS training on a set of known reference symbols (pilots and any
//! other symbols the frame makes known to the receiver).
//! The trained FFE is then applied to extract one complex sample per symbol slot,
//! absorbing sub-sample timing offset and mild channel ISI.
//!
//! Usage:
//! 1. Decimate MF with [`decimate_for_fse`] → fse_input, fse_start, d_fse
//! 2. Call `train_ffe_ls` with the known symbols as training references
//! 3. Call `apply_ffe` to extract a symbol-spaced complex stream

use crate::types::Complex64;

/// Compute the FSE decimation factor.
///
/// Largest divisor of GCD(sps, pitch) that is <= sps/2.
pub fn fse_decim_factor(sps: usize, pitch: usize) -> usize {
    let g = gcd(sps, pitch);
    let mut best = 1;
    for d in 1..=g {
        if g % d == 0 && d <= sps / 2 {
            best = d;
        }
    }
    best
}

/// Decimate the matched-filtered signal for FSE input.
///
/// Returns (fse_input, fse_start, d_fse) where:
/// - fse_input: decimated complex signal
/// - fse_start: index of the symbol at `sync_pos` in fse_input
/// - d_fse: decimation factor
pub fn decimate_for_fse(
    mf: &[Complex64],
    sync_pos: usize,
    sps: usize,
    pitch: usize,
) -> (Vec<Complex64>, usize, usize) {
    let d_fse = fse_decim_factor(sps, pitch);
    let history_syms = 4;

    let first_peak = sync_pos;
    let mut start_idx = if first_peak >= history_syms * pitch {
        first_peak - history_syms * pitch
    } else {
        0
    };

    // Align start_idx to same phase mod d_fse as first_peak
    let phase_diff = (start_idx as isize - first_peak as isize).rem_euclid(d_fse as isize) as usize;
    if phase_diff != 0 {
        start_idx += d_fse - phase_diff;
    }

    let mut indices = Vec::new();
    let mut idx = start_idx;
    while idx < mf.len() {
        indices.push(idx);
        idx += d_fse;
    }

    let fse_input: Vec<Complex64> = indices.iter().map(|&i| mf[i]).collect();
    let fse_start = (first_peak - start_idx) / d_fse;

    (fse_input, fse_start, d_fse)
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// LS-train a complex FFE on known reference symbols.
///
/// Solves the overdetermined system `A h = b` in the least-squares sense via the
/// normal equations `A^H A h = A^H b`, where each row of A is an `n_ff`-sample
/// window of `fse_input` centered on a training position, and `b[k]` is the
/// known TX symbol at that position.
///
/// Parameters
/// - `fse_input`: decimated matched-filter signal at T/d_fse spacing
/// - `training_refs`: known TX symbols at each training position
/// - `training_positions`: index in `fse_input` of each training symbol's center
/// - `n_ff`: FFE length (odd, centered tap index = n_ff/2)
///
/// Returns the trained complex FFE taps. If the Gram matrix is singular, returns
/// a unit-impulse-at-center (identity FFE).
pub fn train_ffe_ls(
    fse_input: &[Complex64],
    training_refs: &[Complex64],
    training_positions: &[usize],
    n_ff: usize,
) -> Vec<Complex64> {
    assert_eq!(training_refs.len(), training_positions.len());
    let half = n_ff / 2;
    let zero = Complex64::new(0.0, 0.0);

    let mut gram = vec![vec![zero; n_ff]; n_ff];
    let mut rhs = vec![zero; n_ff];

    for (k, &center) in training_positions.iter().enumerate() {
        if center < half {
            continue;
        }
        let lo = center - half;
        let hi = center + half + 1;
        if hi > fse_input.len() {
            break;
        }
        let r = &fse_input[lo..hi];
        let b = training_refs[k];
        for i in 0..n_ff {
            rhs[i] += r[i].conj() * b;
            for j in 0..n_ff {
                gram[i][j] += r[i].conj() * r[j];
            }
        }
    }

    match gauss_solve(gram, rhs) {
        Some(h) => h,
        None => {
            let mut fallback = vec![zero; n_ff];
            fallback[half] = Complex64::new(1.0, 0.0);
            fallback
        }
    }
}

/// Apply a trained FFE at a sequence of symbol positions.
///
/// For each symbol k=0..n_total_sym, computes
///   y[k] = sum_{i=0..n_ff-1} taps[i] * fse_input[center(k) - half + i]
/// where center(k) = first_center + k * pitch_fse.
///
/// Returns one Complex64 per symbol slot. Positions that would require samples
/// outside `fse_input` bounds return zero.
pub fn apply_ffe(
    fse_input: &[Complex64],
    ffe_taps: &[Complex64],
    first_center: usize,
    pitch_fse: usize,
    n_total_sym: usize,
) -> Vec<Complex64> {
    let n_ff = ffe_taps.len();
    let half = n_ff / 2;
    let zero = Complex64::new(0.0, 0.0);
    let mut out = Vec::with_capacity(n_total_sym);
    for k in 0..n_total_sym {
        let center = first_center + k * pitch_fse;
        if center < half || center + half + 1 > fse_input.len() {
            out.push(zero);
            continue;
        }
        let mut y = zero;
        for i in 0..n_ff {
            y += ffe_taps[i] * fse_input[center - half + i];
        }
        out.push(y);
    }
    out
}

/// Gauss-Jordan elimination with partial pivoting on a complex square system.
/// Returns Some(x) solving a*x = b, or None if a is singular.
fn gauss_solve(mut a: Vec<Vec<Complex64>>, mut b: Vec<Complex64>) -> Option<Vec<Complex64>> {
    let n = b.len();
    if a.len() != n || a.iter().any(|row| row.len() != n) {
        return None;
    }
    for p in 0..n {
        // Partial pivot: row with largest |a[r][p]| for r >= p
        let mut pivot_row = p;
        let mut pivot_mag = a[p][p].norm();
        for i in (p + 1)..n {
            let m = a[i][p].norm();
            if m > pivot_mag {
                pivot_mag = m;
                pivot_row = i;
            }
        }
        if pivot_mag < 1e-20 {
            return None;
        }
        a.swap(p, pivot_row);
        b.swap(p, pivot_row);

        let pivot = a[p][p];
        for j in p..n {
            a[p][j] = a[p][j] / pivot;
        }
        b[p] = b[p] / pivot;

        // Snapshot pivot row to resolve mutable-vs-immutable borrow
        let pivot_row_snapshot: Vec<Complex64> = a[p][p..n].to_vec();
        let b_p = b[p];

        for i in 0..n {
            if i == p {
                continue;
            }
            let factor = a[i][p];
            if factor.norm_sqr() < 1e-30 {
                continue;
            }
            for (col_offset, &pv) in pivot_row_snapshot.iter().enumerate() {
                a[i][p + col_offset] -= factor * pv;
            }
            b[i] -= factor * b_p;
        }
    }
    Some(b)
}

/// Apply a LS-trained FFE with continuous LMS adaptation (decision-directed
/// after the initial training region) across a symbol-rate pass over the stream.
///
/// The FFE starts from `initial_taps` (produced by `train_ffe_ls` on a known
/// training prefix) and then continues to refine the taps for every subsequent
/// symbol using DD-LMS. This absorbs residual ISI that the truncated FFE could
/// not capture from the training prefix alone — crucial on FTN profiles where the
/// RRC pulse tails span more symbols than the FFE's finite length.
///
/// For symbol k, the slicer uses `data_constellation` to pick the nearest point
/// as the training reference. The learning rate is `mu_dd` throughout. (Callers
/// who want a different mu during a known-training prefix can re-call
/// `train_ffe_ls` then feed the result here; the DD-LMS tracks from there.)
///
/// Returns `(outputs, final_taps)` where `outputs[k]` is the FFE result at
/// symbol slot k = first_center + k * pitch_fse.
pub fn apply_ffe_lms(
    fse_input: &[Complex64],
    initial_taps: &[Complex64],
    first_center: usize,
    pitch_fse: usize,
    n_total_sym: usize,
    data_constellation: &crate::constellation::Constellation,
    mu_dd: f64,
) -> (Vec<Complex64>, Vec<Complex64>) {
    let n_ff = initial_taps.len();
    let half = n_ff / 2;
    let zero = Complex64::new(0.0, 0.0);
    let mut taps = initial_taps.to_vec();
    let mut outputs = Vec::with_capacity(n_total_sym);

    for k in 0..n_total_sym {
        let center = first_center + k * pitch_fse;
        if center < half || center + half + 1 > fse_input.len() {
            outputs.push(zero);
            continue;
        }
        // FFE output
        let lo = center - half;
        let mut y = zero;
        for i in 0..n_ff {
            y += taps[i] * fse_input[lo + i];
        }
        outputs.push(y);

        // DD-LMS update using slicer on data constellation
        let idx = data_constellation.slice_nearest(&[y])[0];
        let d = data_constellation.points[idx];
        let e = d - y;
        // Normalise by input power to stabilise — classic NLMS
        let mut r_pow = 1e-12f64;
        for i in 0..n_ff {
            r_pow += fse_input[lo + i].norm_sqr();
        }
        let mu_eff = mu_dd / r_pow;
        for i in 0..n_ff {
            taps[i] += Complex64::new(mu_eff, 0.0) * e * fse_input[lo + i].conj();
        }
    }

    (outputs, taps)
}

/// Hybrid LS-then-DD-LMS apply: iterate over the stream, using KNOWN training
/// references at positions where they are available (training prefix + optionally
/// trailing pilots once segment layout is known) and slicer-decision references
/// elsewhere. This is the workhorse used by the v2 RX pipeline.
///
/// `training` is a slice of `(symbol_index, reference_symbol)` sorted by
/// symbol_index. At those indices, the LMS update uses the given reference
/// with learning rate `mu_train`. At all other indices, the update uses the
/// data-constellation slicer with rate `mu_dd`. Setting either rate to 0
/// freezes the taps for that class of symbol.
pub fn apply_ffe_lms_with_training(
    fse_input: &[Complex64],
    initial_taps: &[Complex64],
    first_center: usize,
    pitch_fse: usize,
    n_total_sym: usize,
    training: &[(usize, Complex64)],
    data_constellation: &crate::constellation::Constellation,
    mu_train: f64,
    mu_dd: f64,
) -> (Vec<Complex64>, Vec<Complex64>) {
    let n_ff = initial_taps.len();
    let half = n_ff / 2;
    let zero = Complex64::new(0.0, 0.0);
    let mut taps = initial_taps.to_vec();
    let mut outputs = Vec::with_capacity(n_total_sym);

    let mut train_cursor = 0usize;
    for k in 0..n_total_sym {
        let center = first_center + k * pitch_fse;
        if center < half || center + half + 1 > fse_input.len() {
            outputs.push(zero);
            continue;
        }
        let lo = center - half;
        let mut y = zero;
        for i in 0..n_ff {
            y += taps[i] * fse_input[lo + i];
        }
        outputs.push(y);

        // Advance training cursor to catch up
        while train_cursor < training.len() && training[train_cursor].0 < k {
            train_cursor += 1;
        }
        let (d, mu) = if train_cursor < training.len() && training[train_cursor].0 == k {
            (training[train_cursor].1, mu_train)
        } else {
            let idx = data_constellation.slice_nearest(&[y])[0];
            (data_constellation.points[idx], mu_dd)
        };
        if mu > 0.0 {
            let e = d - y;
            let mut r_pow = 1e-12f64;
            for i in 0..n_ff {
                r_pow += fse_input[lo + i].norm_sqr();
            }
            let mu_eff = mu / r_pow;
            for i in 0..n_ff {
                taps[i] += Complex64::new(mu_eff, 0.0) * e * fse_input[lo + i].conj();
            }
        }
    }

    (outputs, taps)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On an ideal channel (impulse), FFE should recover the delta-like response
    /// that perfectly reconstructs the training symbols.
    #[test]
    fn ffe_learns_identity_on_ideal_channel() {
        // Simulate: fse_input[fse_start + k*pitch_fse] = training_refs[k]
        // all other samples = 0 (clean impulse channel at symbol rate)
        let pitch_fse = 2;
        let fse_start = 10;
        let n_train = 32;

        let refs: Vec<Complex64> = (0..n_train)
            .map(|k| {
                let phase = (k % 4) as f64 * std::f64::consts::PI / 2.0;
                Complex64::new(phase.cos(), phase.sin())
            })
            .collect();

        let total_len = fse_start + n_train * pitch_fse + 10;
        let mut fse_input = vec![Complex64::new(0.0, 0.0); total_len];
        for (k, &r) in refs.iter().enumerate() {
            fse_input[fse_start + k * pitch_fse] = r;
        }

        let positions: Vec<usize> = (0..n_train).map(|k| fse_start + k * pitch_fse).collect();

        let n_ff = 5;
        let taps = train_ffe_ls(&fse_input, &refs, &positions, n_ff);

        // Apply and compare
        let out = apply_ffe(&fse_input, &taps, fse_start, pitch_fse, n_train);
        for (k, (&y, &r)) in out.iter().zip(refs.iter()).enumerate() {
            assert!(
                (y - r).norm() < 1e-6,
                "symbol {k}: got {:?}, want {:?}",
                y,
                r
            );
        }
    }

    /// FFE inverts a simple linear channel (RC-shaped symbol response with inter-symbol
    /// overlap). Each training symbol contributes energy to neighbouring fse samples,
    /// so the Gram matrix is non-singular and LS converges to a proper equalizer.
    #[test]
    fn ffe_inverts_short_channel() {
        let pitch_fse = 2;
        let fse_start = 10;
        let n_train = 64;

        let refs: Vec<Complex64> = (0..n_train)
            .map(|k| {
                let phase = (k % 4) as f64 * std::f64::consts::PI / 2.0;
                Complex64::new(phase.cos(), phase.sin())
            })
            .collect();

        // Channel impulse response over T/2 spacing: 3-tap, mild ISI
        let h = [
            Complex64::new(0.25, 0.05),
            Complex64::new(1.0, 0.0),
            Complex64::new(0.3, -0.1),
        ];

        let total_len = fse_start + n_train * pitch_fse + 10;
        let mut fse_input = vec![Complex64::new(0.0, 0.0); total_len];
        for (k, &r) in refs.iter().enumerate() {
            let center = fse_start + k * pitch_fse;
            for (di, &hi) in h.iter().enumerate() {
                let idx = center as isize + di as isize - 1;
                if idx >= 0 && (idx as usize) < total_len {
                    fse_input[idx as usize] += hi * r;
                }
            }
        }

        let positions: Vec<usize> = (0..n_train).map(|k| fse_start + k * pitch_fse).collect();
        let n_ff = 9;
        let taps = train_ffe_ls(&fse_input, &refs, &positions, n_ff);
        let out = apply_ffe(&fse_input, &taps, fse_start, pitch_fse, n_train);

        // After LS, FFE should recover training refs (edges excluded due to truncation)
        let mut err_sum = 0.0f64;
        let mut count = 0;
        let margin = 2;
        for k in margin..(n_train - margin) {
            err_sum += (out[k] - refs[k]).norm_sqr();
            count += 1;
        }
        let rms = (err_sum / count as f64).sqrt();
        assert!(rms < 0.05, "FFE failed to invert channel (rms={rms})");
    }

    #[test]
    fn fse_decim_tau1() {
        // tau=1, sps=32, pitch=32 -> d_fse = 16 (T/2)
        assert_eq!(fse_decim_factor(32, 32), 16);
    }

    #[test]
    fn fse_decim_ftn() {
        // tau=30/32, sps=32, pitch=30 -> GCD=2, d_fse=2
        assert_eq!(fse_decim_factor(32, 30), 2);
    }

    #[test]
    fn fse_decim_96() {
        // tau=1, sps=96, pitch=96 -> d_fse=48
        assert_eq!(fse_decim_factor(96, 96), 48);
    }
}

//! Fractionally spaced (T/2) feed-forward equaliser trained by regularised
//! least squares on known symbols.
//!
//! The known symbols may be sparse (scattered pilots between unknown data)
//! or contiguous: each known symbol contributes one regression row, the
//! window of `n_taps` T/2 samples centred on its instant. The taps solve
//!
//! ```text
//!   (R^H R + lambda I) w = R^H d,   lambda = ridge_rel * mean(diag(R^H R))
//! ```
//!
//! with a complex Cholesky factorisation. The ridge is relative to the
//! signal energy (never an absolute value): a T/2 window of a matched-filter
//! output is oversampled, so on a clean signal R^H R is close to singular and
//! the loading selects the minimum-norm equaliser.
//!
//! Sample convention: `z[origin + 2 n]` is the T/2 sample at the centre of
//! symbol `n`; tap `i` of an `n_taps` (odd) equaliser multiplies
//! `z[origin + 2 n - n_taps / 2 + i]`.
//!
//! [`confident_decisions`] turns per-bit posterior LLRs into hard symbol
//! decisions for a decision-aided second training pass.

use crate::constellation::Constellation;
use crate::types::Complex64;

/// Compute the FSE decimation factor.
///
/// Largest divisor of GCD(sps, pitch) that is <= sps/2.
pub fn fse_decim_factor(sps: usize, pitch: usize) -> usize {
    let g = gcd(sps, pitch);
    let mut best = 1;
    for d in 1..=g {
        if g.is_multiple_of(d) && d <= sps / 2 {
            best = d;
        }
    }
    best
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// A trained T/2 equaliser.
#[derive(Clone, Debug)]
pub struct LsFfe {
    /// Complex taps (odd count, centre tap `taps.len() / 2`).
    pub taps: Vec<Complex64>,
    /// Mean squared residual `|R w - d|^2` over the training rows.
    pub residual_mse: f64,
    /// Number of training rows used (known symbols whose window fits).
    pub n_train: usize,
}

/// Index in `z` of the first sample of the window of symbol `n`, if the
/// whole window fits.
fn window_start(z_len: usize, origin: usize, n: isize, n_taps: usize) -> Option<usize> {
    let c = origin as isize + 2 * n - (n_taps / 2) as isize;
    (c >= 0 && c as usize + n_taps <= z_len).then_some(c as usize)
}

/// Train an `n_taps` T/2 equaliser on `known` = (symbol index, symbol
/// value) pairs. Symbols whose window does not fit in `z` are skipped.
/// Returns `None` when fewer than `n_taps` rows fit or the system is not
/// positive definite (zero signal with `ridge_rel = 0`).
pub fn train_ls(
    z: &[Complex64],
    origin: usize,
    known: &[(isize, Complex64)],
    n_taps: usize,
    ridge_rel: f64,
) -> Option<LsFfe> {
    assert!(n_taps % 2 == 1, "n_taps must be odd");
    assert!(ridge_rel >= 0.0, "ridge must be non-negative");
    let zero = Complex64::new(0.0, 0.0);
    // Gram matrix, lower triangle only (Hermitian).
    let mut gram = vec![zero; n_taps * n_taps];
    let mut rhs = vec![zero; n_taps];
    let mut rows = Vec::with_capacity(known.len());
    for &(n, d) in known {
        let Some(s) = window_start(z.len(), origin, n, n_taps) else {
            continue;
        };
        let r = &z[s..s + n_taps];
        for i in 0..n_taps {
            let ri = r[i].conj();
            rhs[i] += ri * d;
            for j in 0..=i {
                gram[i * n_taps + j] += ri * r[j];
            }
        }
        rows.push((s, d));
    }
    if rows.len() < n_taps {
        return None;
    }
    let mean_diag = (0..n_taps).map(|i| gram[i * n_taps + i].re).sum::<f64>() / n_taps as f64;
    let lambda = ridge_rel * mean_diag;
    for i in 0..n_taps {
        gram[i * n_taps + i] += lambda;
    }
    let taps = cholesky_solve(&mut gram, &rhs, n_taps)?;
    let rss: f64 = rows
        .iter()
        .map(|&(s, d)| (dot(&taps, &z[s..s + n_taps]) - d).norm_sqr())
        .sum();
    Some(LsFfe {
        taps,
        residual_mse: rss / rows.len() as f64,
        n_train: rows.len(),
    })
}

fn dot(w: &[Complex64], r: &[Complex64]) -> Complex64 {
    w.iter().zip(r).map(|(a, b)| a * b).sum()
}

impl LsFfe {
    /// Equaliser output at symbol `n` (zero when its window leaves `z`).
    pub fn output(&self, z: &[Complex64], origin: usize, n: isize) -> Complex64 {
        match window_start(z.len(), origin, n, self.taps.len()) {
            Some(s) => dot(&self.taps, &z[s..s + self.taps.len()]),
            None => Complex64::new(0.0, 0.0),
        }
    }

    /// Outputs at the symbols `indices`.
    pub fn apply(&self, z: &[Complex64], origin: usize, indices: &[isize]) -> Vec<Complex64> {
        indices.iter().map(|&n| self.output(z, origin, n)).collect()
    }
}

/// In-place Cholesky `A = L L^H` of the Hermitian positive definite `n x n`
/// matrix `a` (row major, lower triangle read), then solve `A x = b`.
fn cholesky_solve(a: &mut [Complex64], b: &[Complex64], n: usize) -> Option<Vec<Complex64>> {
    for j in 0..n {
        let mut d = a[j * n + j].re;
        for k in 0..j {
            d -= a[j * n + k].norm_sqr();
        }
        // Relative pivot floor: a pivot below the round-off of the diagonal
        // means the matrix is not numerically positive definite.
        if d <= a[j * n + j].re.abs() * 1e-14 || d <= 0.0 {
            return None;
        }
        let ljj = d.sqrt();
        a[j * n + j] = Complex64::new(ljj, 0.0);
        for i in (j + 1)..n {
            let mut s = a[i * n + j];
            for k in 0..j {
                s -= a[i * n + k] * a[j * n + k].conj();
            }
            a[i * n + j] = s / ljj;
        }
    }
    // Forward: L y = b.
    let mut y = b.to_vec();
    for i in 0..n {
        let mut s = y[i];
        for k in 0..i {
            s -= a[i * n + k] * y[k];
        }
        y[i] = s / a[i * n + i].re;
    }
    // Backward: L^H x = y.
    for i in (0..n).rev() {
        let mut s = y[i];
        for k in (i + 1)..n {
            s -= a[k * n + i].conj() * y[k];
        }
        y[i] = s / a[i * n + i].re;
    }
    Some(y)
}

/// Hard decisions of the symbols whose bits are all confident.
///
/// `llr` holds `bits_per_sym` LLRs per symbol (positive = bit 0, MSB first
/// as in [`Constellation::map_bits`]). A symbol is decided when every one of
/// its bits has `|llr| >= threshold`; the result is its constellation point.
pub fn confident_decisions(
    llr: &[f32],
    constellation: &Constellation,
    threshold: f32,
) -> Vec<Option<Complex64>> {
    let bps = constellation.bits_per_sym;
    assert!(
        llr.len().is_multiple_of(bps),
        "LLR count not a multiple of bps"
    );
    llr.chunks(bps)
        .map(|c| {
            if c.iter().all(|l| l.abs() >= threshold) {
                let bits: Vec<u8> = c.iter().map(|&l| u8::from(l < 0.0)).collect();
                Some(constellation.map_bits(&bits)[0])
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constellation::{apsk16_dvbs2, qpsk_gray};

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn uniform(&mut self) -> f64 {
            (self.next() as f64 + 0.5) / (1u64 << 31) as f64
        }
        fn gauss(&mut self) -> Complex64 {
            let (u, v) = (self.uniform(), self.uniform());
            let r = (-u.ln()).sqrt();
            Complex64::from_polar(r, 2.0 * std::f64::consts::PI * v)
        }
        fn qpsk(&mut self) -> Complex64 {
            let q = (self.next() & 3) as f64;
            Complex64::from_polar(
                1.0,
                std::f64::consts::FRAC_PI_4 + q * std::f64::consts::FRAC_PI_2,
            )
        }
    }

    /// T/2 stream of `syms` through the T/2-spaced channel `h` (tap 0 at
    /// offset `-(h.len() / 2)` from the symbol instant) plus complex noise
    /// of variance `n0`. Returns (z, origin).
    fn channel(
        syms: &[Complex64],
        h: &[Complex64],
        n0: f64,
        g: &mut Lcg,
    ) -> (Vec<Complex64>, usize) {
        let origin = 40;
        let len = origin + 2 * syms.len() + 40;
        let mut z = vec![Complex64::new(0.0, 0.0); len];
        let half = (h.len() / 2) as isize;
        for (n, &s) in syms.iter().enumerate() {
            for (k, &hk) in h.iter().enumerate() {
                let idx = origin as isize + 2 * n as isize + k as isize - half;
                z[idx as usize] += hk * s;
            }
        }
        for v in &mut z {
            *v += g.gauss() * n0.sqrt();
        }
        (z, origin)
    }

    /// A raised-cosine-like T/2 pulse with ISI over a few symbols and a
    /// phase rotation.
    fn isi_channel() -> Vec<Complex64> {
        [0.05, -0.12, 0.1, 0.45, 1.0, 0.5, 0.08, -0.1, 0.04]
            .iter()
            .enumerate()
            .map(|(i, &a)| Complex64::from_polar(a, 0.6 + 0.05 * i as f64))
            .collect()
    }

    fn mse(ffe: &LsFfe, z: &[Complex64], o: usize, syms: &[Complex64], idx: &[isize]) -> f64 {
        idx.iter()
            .map(|&n| (ffe.output(z, o, n) - syms[n as usize]).norm_sqr())
            .sum::<f64>()
            / idx.len() as f64
    }

    #[test]
    fn cholesky_solves_hermitian_system() {
        // A = M^H M + I for a fixed M, x known.
        let n = 5;
        let mut g = Lcg(7);
        let m: Vec<Complex64> = (0..n * n).map(|_| g.gauss()).collect();
        let mut a = vec![Complex64::new(0.0, 0.0); n * n];
        for i in 0..n {
            for j in 0..n {
                let mut s = Complex64::new(if i == j { 1.0 } else { 0.0 }, 0.0);
                for k in 0..n {
                    s += m[k * n + i].conj() * m[k * n + j];
                }
                a[i * n + j] = s;
            }
        }
        let x: Vec<Complex64> = (0..n).map(|_| g.gauss()).collect();
        let b: Vec<Complex64> = (0..n)
            .map(|i| (0..n).map(|j| a[i * n + j] * x[j]).sum())
            .collect();
        let mut work = a.clone();
        let got = cholesky_solve(&mut work, &b, n).unwrap();
        for (p, q) in got.iter().zip(&x) {
            assert!((p - q).norm() < 1e-10, "{p} vs {q}");
        }
    }

    #[test]
    fn cholesky_rejects_singular() {
        let n = 2;
        let one = Complex64::new(1.0, 0.0);
        let mut a = vec![one, one, one, one];
        assert!(cholesky_solve(&mut a, &[one, one], n).is_none());
    }

    /// Contiguous training on an ISI channel: the equaliser reaches the
    /// noise floor.
    #[test]
    fn contiguous_training_inverts_isi() {
        let mut g = Lcg(1);
        let syms: Vec<Complex64> = (0..3000).map(|_| g.qpsk()).collect();
        let (z, o) = channel(&syms, &isi_channel(), 1e-3, &mut g);
        let known: Vec<(isize, Complex64)> = (20..276).map(|n| (n as isize, syms[n])).collect();
        let ffe = train_ls(&z, o, &known, 21, 1e-4).unwrap();
        let test: Vec<isize> = (400..2900).collect();
        let m = mse(&ffe, &z, o, &syms, &test);
        assert!(m < 0.01, "MSE {m}");
        assert_eq!(ffe.n_train, 256);
    }

    /// Sparse pilot pairs (2 known every 34 symbols, data in between)
    /// train the same equaliser as a contiguous block of as many symbols,
    /// within the LS estimation noise.
    #[test]
    fn sparse_pilots_match_contiguous_block() {
        let mut g = Lcg(2);
        let syms: Vec<Complex64> = (0..12_000).map(|_| g.qpsk()).collect();
        let (z, o) = channel(&syms, &isi_channel(), 3e-3, &mut g);
        let sparse: Vec<(isize, Complex64)> = (0..12_000)
            .filter(|n| n % 34 >= 32 && *n > 20 && *n < 11_980)
            .map(|n| (n as isize, syms[n]))
            .collect();
        let contiguous: Vec<(isize, Complex64)> = (20..20 + sparse.len())
            .map(|n| (n as isize, syms[n]))
            .collect();
        let a = train_ls(&z, o, &sparse, 21, 1e-4).unwrap();
        let b = train_ls(&z, o, &contiguous, 21, 1e-4).unwrap();
        let test: Vec<isize> = (100..11_900).collect();
        let (ma, mb) = (mse(&a, &z, o, &syms, &test), mse(&b, &z, o, &syms, &test));
        let db = 10.0 * (ma / mb).log10();
        assert!(
            db.abs() < 0.5,
            "sparse {ma:.2e} vs contiguous {mb:.2e} ({db:+.2} dB)"
        );
    }

    /// The training residual estimates the output MSE (up to the
    /// overfitting factor 1 - L/N).
    #[test]
    fn residual_tracks_output_mse() {
        let mut g = Lcg(3);
        let syms: Vec<Complex64> = (0..20_000).map(|_| g.qpsk()).collect();
        let (z, o) = channel(&syms, &isi_channel(), 1e-2, &mut g);
        let known: Vec<(isize, Complex64)> = (20..2020).map(|n| (n as isize, syms[n])).collect();
        let ffe = train_ls(&z, o, &known, 15, 1e-4).unwrap();
        let test: Vec<isize> = (3000..19_000).collect();
        let out = mse(&ffe, &z, o, &syms, &test);
        let corrected = ffe.residual_mse * ffe.n_train as f64 / (ffe.n_train - 15) as f64;
        let db = 10.0 * (corrected / out).log10();
        assert!(
            db.abs() < 0.5,
            "residual {corrected:.3e} vs output {out:.3e}"
        );
    }

    /// The ridge keeps the noiseless (rank-deficient) solution bounded.
    #[test]
    fn ridge_bounds_noiseless_solution() {
        let mut g = Lcg(4);
        let syms: Vec<Complex64> = (0..400).map(|_| g.qpsk()).collect();
        // T/2 stream: symbol on even samples, midpoint on odd ones.
        let o = 2;
        let mut z = vec![Complex64::new(0.0, 0.0); 2 * syms.len() + 4];
        for (n, &s) in syms.iter().enumerate() {
            z[o + 2 * n] = s;
            if n + 1 < syms.len() {
                z[o + 2 * n + 1] = (s + syms[n + 1]) * 0.5;
            }
        }
        let known: Vec<(isize, Complex64)> = (10..390).map(|n| (n as isize, syms[n])).collect();
        let ffe = train_ls(&z, o, &known, 11, 1e-2).unwrap();
        let norm: f64 = ffe.taps.iter().map(|t| t.norm_sqr()).sum::<f64>().sqrt();
        assert!(norm < 3.0, "tap norm {norm:.2}");
        assert!(ffe.residual_mse < 0.05, "residual {}", ffe.residual_mse);
    }

    #[test]
    fn too_few_rows_is_none() {
        let z = vec![Complex64::new(1.0, 0.0); 100];
        let known: Vec<(isize, Complex64)> =
            (5..10).map(|n| (n, Complex64::new(1.0, 0.0))).collect();
        assert!(train_ls(&z, 10, &known, 11, 1e-2).is_none());
        // Symbols whose window leaves z are skipped.
        let edge = [(-10isize, Complex64::new(1.0, 0.0)); 20];
        assert!(train_ls(&z, 10, &edge, 3, 1e-2).is_none());
    }

    /// Decision-aided training: adding confident data decisions to a short
    /// pilot set lowers the output MSE.
    #[test]
    fn decision_aided_pass_improves_short_training() {
        let mut g = Lcg(5);
        let syms: Vec<Complex64> = (0..4000).map(|_| g.qpsk()).collect();
        let (z, o) = channel(&syms, &isi_channel(), 1e-2, &mut g);
        let pilots: Vec<(isize, Complex64)> = (40..3960)
            .filter(|n| n % 64 >= 62)
            .map(|n| (n as isize, syms[n]))
            .collect();
        let a = train_ls(&z, o, &pilots, 25, 1e-4).unwrap();
        let idx: Vec<isize> = (40..3960).collect();
        let y = a.apply(&z, o, &idx);
        let c = qpsk_gray();
        let sigma2 = 2.0 * a.residual_mse;
        let llr = crate::soft_demod::llr_maxlog(&y, &c, sigma2);
        let dec = confident_decisions(&llr, &c, 4.0);
        let mut known = pilots.clone();
        known.extend(idx.iter().zip(&dec).filter_map(|(&n, d)| d.map(|v| (n, v))));
        assert!(known.len() > 10 * pilots.len());
        let b = train_ls(&z, o, &known, 25, 1e-4).unwrap();
        let test: Vec<isize> = (100..3900).collect();
        let (ma, mb) = (mse(&a, &z, o, &syms, &test), mse(&b, &z, o, &syms, &test));
        assert!(mb < ma * 0.9, "pilots {ma:.3e} -> decision-aided {mb:.3e}");
    }

    #[test]
    fn confident_decisions_gate_on_every_bit() {
        let c = apsk16_dvbs2(2.85);
        // Two symbols: first all confident (bits 1,0,1,1), second has one weak bit.
        let llr = [-9.0f32, 9.0, -9.0, -9.0, 9.0, 0.5, 9.0, 9.0];
        let d = confident_decisions(&llr, &c, 3.0);
        assert_eq!(d[0], Some(c.map_bits(&[1, 0, 1, 1])[0]));
        assert_eq!(d[1], None);
    }
}

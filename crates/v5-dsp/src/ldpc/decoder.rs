//! LDPC Layered Normalized Min-Sum (LNMS) decoder.
//!
//! Iterative decoder for the WiMAX IEEE 802.16e codes. LNMS converges about
//! twice as fast as flooding BP and avoids tanh evaluation; normalisation
//! factor alpha = 0.75 (standard for WiMAX codes), ~0.2 dB from full BP.
//!
//! The layered schedule walks the QC base matrix one base row at a time. The
//! `z` expanded rows of a base row touch disjoint variables (each circulant is
//! a permutation), so they run across SIMD lanes: AVX2 on x86_64, NEON on
//! aarch64, scalar elsewhere (runtime dispatch through `pulp`). Every lane
//! replicates the scalar min1/min2/argmin/sign reduction with the same
//! operation order, so the result is bit-identical to a scalar per-row sweep
//! (checked against the scalar reference in the tests).
//!
//! Early termination: success as soon as the syndrome weight reaches 0, and
//! failure once the weight has not decreased for [`FAIL_STAGNATION`]
//! consecutive iterations after a [`FAIL_WARMUP`]-iteration warm-up.

use super::wimax::{self, GroupedH, SparseH};
use crate::profile_types::LdpcRate;
use pulp::{Arch, Simd, WithSimd};

/// LNMS normalization factor.
const ALPHA: f32 = 0.75;

/// LLR clipping to prevent numerical overflow.
const LLR_CLIP: f32 = 25.0;

/// Iterations ignored before the failure stop is armed (min-sum can dip then
/// recover during the first iterations).
pub const FAIL_WARMUP: usize = 5;

/// Consecutive non-improving iterations (past the warm-up) after which a block
/// is declared undecodable.
pub const FAIL_STAGNATION: usize = 3;

pub struct LdpcDecoder {
    h: SparseH,
    grouped: GroupedH,
    k: usize,
    n: usize,
    max_iter: usize,
    fail_warmup: usize,
    fail_stagnation: usize,
}

/// Result of one decode.
#[derive(Clone, Debug)]
pub struct LdpcDecodeOutput {
    /// Hard decisions on the `k` info bits (0/1).
    pub info_bits: Vec<u8>,
    /// Posterior LLR of all `n` coded bits (positive = bit 0 more likely).
    pub posterior: Vec<f32>,
    /// All parity checks satisfied.
    pub converged: bool,
}

impl LdpcDecoder {
    /// Decoder of the N = 2304 code.
    pub fn new(rate: LdpcRate, max_iter: usize) -> Self {
        Self::with_expansion(rate, wimax::Z, max_iter)
    }

    /// Decoder of the code of length 24 `z`, `z` a multiple of 8 (the widest
    /// SIMD lane count).
    pub fn with_expansion(rate: LdpcRate, z: usize, max_iter: usize) -> Self {
        assert_eq!(z % 8, 0, "expansion factor {z}");
        let bm = wimax::base_matrix(rate, z);
        let h = wimax::expand(&bm);
        LdpcDecoder {
            k: h.n_cols - h.n_rows,
            n: h.n_cols,
            h,
            grouped: wimax::group(&bm),
            max_iter,
            fail_warmup: FAIL_WARMUP,
            fail_stagnation: FAIL_STAGNATION,
        }
    }

    /// Decode channel LLRs (length `n`, positive = bit 0 more likely).
    pub fn decode_full(&self, llr_channel: &[f32]) -> LdpcDecodeOutput {
        assert_eq!(llr_channel.len(), self.n);
        let z = self.grouped.z;
        let mut total: Vec<f32> = llr_channel
            .iter()
            .map(|&x| x.clamp(-LLR_CLIP, LLR_CLIP))
            .collect();
        let mut r_msgs = vec![0.0f32; self.grouped.total_edge_lanes];
        let max_deg = self
            .grouped
            .layers
            .iter()
            .map(|e| e.len())
            .max()
            .unwrap_or(0);
        let mut q_buf = vec![0.0f32; max_deg * z];
        let mut rot = vec![0.0f32; z];
        let mut rot_delta = vec![0.0f32; z];

        let converged = Arch::new().dispatch(LayeredKernel {
            dec: self,
            total: &mut total,
            r_msgs: &mut r_msgs,
            q_buf: &mut q_buf,
            rot: &mut rot,
            rot_delta: &mut rot_delta,
        });

        let info_bits = total[..self.k].iter().map(|&l| u8::from(l < 0.0)).collect();
        LdpcDecodeOutput {
            info_bits,
            posterior: total,
            converged,
        }
    }

    /// Decode channel LLRs into info bits. Returns `(info_bits, converged)`.
    pub fn decode(&self, llr_channel: &[f32]) -> (Vec<u8>, bool) {
        let out = self.decode_full(llr_channel);
        (out.info_bits, out.converged)
    }

    /// Decode channel LLRs into info bytes (MSB first). Returns
    /// `(info_bytes, converged)`.
    pub fn decode_to_bytes(&self, llr: &[f32]) -> (Vec<u8>, bool) {
        let (bits, converged) = self.decode(llr);
        (pack_bits_to_bytes(&bits), converged)
    }

    pub fn k(&self) -> usize {
        self.k
    }

    pub fn n(&self) -> usize {
        self.n
    }

    /// Number of unsatisfied parity checks of the hard decisions of `llr`.
    fn syndrome_weight(&self, llr: &[f32]) -> usize {
        self.h
            .row_indices
            .iter()
            .map(|cols| cols.iter().filter(|&&c| llr[c] < 0.0).count() & 1)
            .sum()
    }
}

fn pack_bits_to_bytes(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|chunk| {
            chunk
                .iter()
                .enumerate()
                .fold(0u8, |byte, (i, &b)| byte | ((b & 1) << (7 - i)))
        })
        .collect()
}

/// SIMD kernel backing [`LdpcDecoder::decode_full`]. Runs the whole layered
/// loop inside one pulp dispatch (amortising feature detection).
struct LayeredKernel<'a> {
    dec: &'a LdpcDecoder,
    total: &'a mut [f32],
    r_msgs: &'a mut [f32],
    q_buf: &'a mut [f32],
    rot: &'a mut [f32],
    rot_delta: &'a mut [f32],
}

impl WithSimd for LayeredKernel<'_> {
    type Output = bool;

    #[inline(always)]
    fn with_simd<S: Simd>(self, simd: S) -> bool {
        let LayeredKernel {
            dec,
            total,
            r_msgs,
            q_buf,
            rot,
            rot_delta,
        } = self;
        let g = &dec.grouped;
        let z = g.z;
        let lanes = core::mem::size_of::<S::f32s>() / core::mem::size_of::<f32>();
        debug_assert_eq!(z % lanes, 0, "z must be a multiple of the SIMD lane count");
        let nchunks = z / lanes;

        let inf = simd.splat_f32s(f32::INFINITY);
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let alpha = simd.splat_f32s(ALPHA);
        let lo = simd.splat_f32s(-LLR_CLIP);
        let hi = simd.splat_f32s(LLR_CLIP);

        // Per-lane reduction state, one SIMD register per z-chunk.
        let mut min1 = vec![inf; nchunks];
        let mut min2 = vec![inf; nchunks];
        let mut idxf = vec![zero; nchunks];
        let mut sign = vec![one; nchunks];

        let mut prev_weight = usize::MAX;
        let mut stagnant = 0usize;
        for iter in 0..dec.max_iter {
            for (br, edges) in g.layers.iter().enumerate() {
                let base = g.layer_offsets[br];
                let d = edges.len();

                // PASS A: q = rotate(total_block, s) - r, per edge.
                for (e, &(bc, s)) in edges.iter().enumerate() {
                    let cb = bc * z;
                    rot[..z - s].copy_from_slice(&total[cb + s..cb + z]);
                    rot[z - s..].copy_from_slice(&total[cb..cb + s]);
                    let (rotv, _) = S::as_simd_f32s(&rot[..]);
                    let (rv, _) = S::as_simd_f32s(&r_msgs[base + e * z..base + e * z + z]);
                    let (qv, _) = S::as_mut_simd_f32s(&mut q_buf[e * z..e * z + z]);
                    for k in 0..nchunks {
                        qv[k] = simd.sub_f32s(rotv[k], rv[k]);
                    }
                }

                // PASS B: per-lane min1 / min2 / argmin / sign over the d edges
                // (strict `<`, first-minimum index — the scalar order).
                for k in 0..nchunks {
                    min1[k] = inf;
                    min2[k] = inf;
                    idxf[k] = zero;
                    sign[k] = one;
                }
                for e in 0..d {
                    let ef = simd.splat_f32s(e as f32);
                    let (qv, _) = S::as_simd_f32s(&q_buf[e * z..e * z + z]);
                    for k in 0..nchunks {
                        let q = qv[k];
                        let a = simd.abs_f32s(q);
                        let m1lt = simd.less_than_f32s(a, min1[k]);
                        let m2lt = simd.less_than_f32s(a, min2[k]);
                        // new_min2 = m1lt ? old_min1 : (m2lt ? a : old_min2)
                        let inner = simd.select_f32s_m32s(m2lt, a, min2[k]);
                        min2[k] = simd.select_f32s_m32s(m1lt, min1[k], inner);
                        min1[k] = simd.select_f32s_m32s(m1lt, a, min1[k]);
                        idxf[k] = simd.select_f32s_m32s(m1lt, ef, idxf[k]);
                        let qneg = simd.less_than_f32s(q, zero);
                        sign[k] =
                            simd.select_f32s_m32s(qneg, simd.sub_f32s(zero, sign[k]), sign[k]);
                    }
                }

                // PASS C: new r + scatter delta into total (disjoint per lane).
                for (e, &(bc, s)) in edges.iter().enumerate() {
                    let ef = simd.splat_f32s(e as f32);
                    {
                        let (qv, _) = S::as_simd_f32s(&q_buf[e * z..e * z + z]);
                        let (rv, _) =
                            S::as_mut_simd_f32s(&mut r_msgs[base + e * z..base + e * z + z]);
                        let (rdv, _) = S::as_mut_simd_f32s(&mut rot_delta[..]);
                        for k in 0..nchunks {
                            let q = qv[k];
                            let isarg = simd.equal_f32s(idxf[k], ef);
                            let mag = simd.select_f32s_m32s(isarg, min2[k], min1[k]);
                            let qneg = simd.less_than_f32s(q, zero);
                            let sj =
                                simd.select_f32s_m32s(qneg, simd.sub_f32s(zero, sign[k]), sign[k]);
                            // (ALPHA * sign_j) * mag, then clamp — same order and
                            // strict compares as the scalar `f32::clamp`.
                            let mut nr = simd.mul_f32s(simd.mul_f32s(alpha, sj), mag);
                            let above = simd.greater_than_f32s(nr, hi);
                            nr = simd.select_f32s_m32s(above, hi, nr);
                            let below = simd.less_than_f32s(nr, lo);
                            nr = simd.select_f32s_m32s(below, lo, nr);
                            rdv[k] = simd.sub_f32s(nr, rv[k]);
                            rv[k] = nr;
                        }
                    }
                    let cb = bc * z;
                    for i in 0..z - s {
                        total[cb + s + i] += rot_delta[i];
                    }
                    for j in 0..s {
                        total[cb + j] += rot_delta[z - s + j];
                    }
                }
            }
            let weight = dec.syndrome_weight(total);
            if weight == 0 {
                return true;
            }
            if iter + 1 > dec.fail_warmup {
                if weight >= prev_weight {
                    stagnant += 1;
                    if stagnant >= dec.fail_stagnation {
                        return false;
                    }
                } else {
                    stagnant = 0;
                }
            }
            prev_weight = weight;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ldpc::encoder::LdpcEncoder;

    const ALL_RATES: [LdpcRate; 4] = [
        LdpcRate::R1_2,
        LdpcRate::R2_3,
        LdpcRate::R3_4,
        LdpcRate::R5_6,
    ];

    /// Scalar row-by-row layered min-sum: the reference the SIMD kernel must
    /// match bit for bit. Same early-termination rule as the kernel.
    fn reference_decode(dec: &LdpcDecoder, llr_channel: &[f32]) -> (Vec<f32>, bool) {
        let mut r: Vec<Vec<f32>> = dec
            .h
            .row_indices
            .iter()
            .map(|c| vec![0.0; c.len()])
            .collect();
        let mut total: Vec<f32> = llr_channel
            .iter()
            .map(|&x| x.clamp(-LLR_CLIP, LLR_CLIP))
            .collect();
        let mut prev_weight = usize::MAX;
        let mut stagnant = 0usize;
        for iter in 0..dec.max_iter {
            for (row, cols) in dec.h.row_indices.iter().enumerate() {
                let q: Vec<f32> = cols
                    .iter()
                    .enumerate()
                    .map(|(j, &c)| total[c] - r[row][j])
                    .collect();
                let mut min1 = f32::INFINITY;
                let mut min1_idx = 0usize;
                let mut min2 = f32::INFINITY;
                let mut sign = 1.0f32;
                for (j, &qj) in q.iter().enumerate() {
                    let a = qj.abs();
                    if qj < 0.0 {
                        sign = -sign;
                    }
                    if a < min1 {
                        min2 = min1;
                        min1 = a;
                        min1_idx = j;
                    } else if a < min2 {
                        min2 = a;
                    }
                }
                for (j, &c) in cols.iter().enumerate() {
                    let sj = if q[j] < 0.0 { -sign } else { sign };
                    let mag = if j == min1_idx { min2 } else { min1 };
                    let nr = (ALPHA * sj * mag).clamp(-LLR_CLIP, LLR_CLIP);
                    total[c] += nr - r[row][j];
                    r[row][j] = nr;
                }
            }
            let weight = dec.syndrome_weight(&total);
            if weight == 0 {
                return (total, true);
            }
            if iter + 1 > dec.fail_warmup {
                if weight >= prev_weight {
                    stagnant += 1;
                    if stagnant >= dec.fail_stagnation {
                        return (total, false);
                    }
                } else {
                    stagnant = 0;
                }
            }
            prev_weight = weight;
        }
        (total, false)
    }

    fn encode_decode_test(rate: LdpcRate, noise_scale: f32) {
        let enc = LdpcEncoder::new(rate);
        let dec = LdpcDecoder::new(rate, 50);
        let mut info = vec![0u8; enc.k()];
        let mut state: u32 = 0xDEAD;
        for b in &mut info {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            *b = ((state >> 16) & 1) as u8;
        }
        let cw = enc.encode(&info);
        let llr: Vec<f32> = cw
            .iter()
            .enumerate()
            .map(|(i, &b)| {
                let sign = if b == 0 { 1.0f32 } else { -1.0 };
                let mut s = (i as u32).wrapping_mul(2654435761).wrapping_add(state);
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                let noise = ((s >> 16) as f32 / 32768.0 - 1.0) * noise_scale;
                (sign * 4.0 + noise).clamp(-LLR_CLIP, LLR_CLIP)
            })
            .collect();
        let (decoded, converged) = dec.decode(&llr);
        assert!(converged, "decoder did not converge for rate {rate:?}");
        assert_eq!(decoded, info, "decoded bits mismatch for rate {rate:?}");
    }

    #[test]
    fn encode_decode_all_rates_clean() {
        for rate in ALL_RATES {
            encode_decode_test(rate, 0.0);
        }
    }

    #[test]
    fn encode_decode_r1_2_noisy() {
        encode_decode_test(LdpcRate::R1_2, 0.5);
    }

    #[test]
    fn decode_all_zeros() {
        let dec = LdpcDecoder::new(LdpcRate::R1_2, 50);
        let (decoded, converged) = dec.decode(&[5.0f32; 2304]);
        assert!(converged);
        assert!(decoded.iter().all(|&b| b == 0));
    }

    #[test]
    fn pack_bits_is_msb_first() {
        assert_eq!(
            pack_bits_to_bytes(&[1, 0, 0, 0, 0, 0, 0, 1, 1]),
            vec![0x81, 0x80]
        );
    }

    #[test]
    fn n576_round_trip_and_bit_exact() {
        let enc = LdpcEncoder::with_expansion(LdpcRate::R1_2, 24);
        let dec = LdpcDecoder::with_expansion(LdpcRate::R1_2, 24, 50);
        assert_eq!((dec.k(), dec.n()), (288, 576));
        let info: Vec<u8> = (0..288).map(|i| ((i * i / 7) & 1) as u8).collect();
        let noise = rand_llr(0x5EED, 576, 3.0);
        let llr: Vec<f32> = enc
            .encode(&info)
            .iter()
            .zip(&noise)
            .map(|(&b, n)| if b == 0 { 2.5 + n } else { -2.5 + n })
            .collect();
        assert!(llr
            .iter()
            .zip(enc.encode(&info))
            .any(|(l, b)| (*l < 0.0) != (b == 1)));
        assert_eq!(dec.decode(&llr), (info, true));
        for scale in [6.0, 1.5, 0.3] {
            let ch = rand_llr(0x1234_5678, 576, scale);
            assert_bit_exact(&dec, &ch, &format!("N=576 scale={scale}"));
        }
    }

    fn rand_llr(seed: u32, n: usize, scale: f32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                let u = ((s >> 16) as f32 / 32768.0) - 1.0;
                (u * scale).clamp(-LLR_CLIP, LLR_CLIP)
            })
            .collect()
    }

    fn assert_bit_exact(dec: &LdpcDecoder, ch: &[f32], what: &str) {
        let (ref_total, ref_conv) = reference_decode(dec, ch);
        let out = dec.decode_full(ch);
        assert_eq!(out.converged, ref_conv, "converged differs: {what}");
        for (i, (x, y)) in ref_total.iter().zip(&out.posterior).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "posterior[{i}] differs: {what}");
        }
    }

    /// SIMD kernel vs scalar reference, bit for bit, at strong / marginal /
    /// pure-noise inputs (the last exercises the failure stop), every rate.
    #[test]
    fn simd_is_bit_exact_vs_scalar_reference() {
        for rate in ALL_RATES {
            for &scale in &[6.0f32, 1.5, 0.3] {
                let dec = LdpcDecoder::new(rate, 50);
                let ch = rand_llr(0x1234_5678, dec.n(), scale);
                assert_bit_exact(&dec, &ch, &format!("rate={rate:?} scale={scale}"));
            }
        }
    }

    /// Same check with the failure stop out of reach, so the whole iteration
    /// budget runs on undecodable input.
    #[test]
    fn simd_is_bit_exact_vs_scalar_reference_full_budget() {
        for rate in ALL_RATES {
            let mut dec = LdpcDecoder::new(rate, 30);
            dec.fail_stagnation = usize::MAX;
            let ch = rand_llr(0x9E37_79B9, dec.n(), 0.3);
            assert_bit_exact(&dec, &ch, &format!("full budget rate={rate:?}"));
        }
    }
}

//! LDPC systematic encoder for WiMAX IEEE 802.16e.
//!
//! Uses GF(2) Gaussian elimination on the parity sub-matrix H_p
//! to precompute an encoding matrix. At encode time, a simple
//! matrix-vector multiply in GF(2) produces the parity bits.

use super::wimax::{self, SparseH};
use crate::profile_types::LdpcRate;

pub struct LdpcEncoder {
    rate: LdpcRate,
    h: SparseH,
    k: usize,
    n: usize,
    m: usize,
    /// Precomputed: for each parity bit p[i], which info-syndrome rows to XOR.
    /// parity_from_syndrome[i] = list of check-row indices whose syndromes
    /// are XORed to compute parity bit i.
    parity_from_syndrome: Vec<Vec<usize>>,
}

impl LdpcEncoder {
    /// Encoder of the N = 2304 code.
    pub fn new(rate: LdpcRate) -> Self {
        Self::with_expansion(rate, wimax::Z)
    }

    /// Encoder of the code of length 24 `z`.
    pub fn with_expansion(rate: LdpcRate, z: usize) -> Self {
        let h = wimax::expand(&wimax::base_matrix(rate, z));
        let n = h.n_cols;
        let m = h.n_rows;
        let k = n - m;

        let (parity_from_syndrome, rank) = precompute_encoding(&h, k, m);
        debug_assert_eq!(rank, m, "H_p must have full rank");

        LdpcEncoder {
            rate,
            h,
            k,
            n,
            m,
            parity_from_syndrome,
        }
    }

    /// Encode info bits (length = k) into a codeword (length = n).
    pub fn encode(&self, info: &[u8]) -> Vec<u8> {
        assert_eq!(info.len(), self.k, "info length must be {}", self.k);

        let mut codeword = vec![0u8; self.n];
        codeword[..self.k].copy_from_slice(info);

        // Compute syndrome of info part for each check row
        let mut syndrome = vec![0u8; self.m];
        for i in 0..self.m {
            let mut s = 0u8;
            for &j in &self.h.row_indices[i] {
                if j < self.k {
                    s ^= info[j];
                }
            }
            syndrome[i] = s;
        }

        // Compute parity bits from precomputed mapping
        let parity_start = self.k;
        for i in 0..self.m {
            let mut val = 0u8;
            for &row in &self.parity_from_syndrome[i] {
                val ^= syndrome[row];
            }
            codeword[parity_start + i] = val;
        }

        codeword
    }

    /// Encode arbitrary-length data into LDPC codewords.
    pub fn encode_bytes(&self, data: &[u8]) -> Vec<u8> {
        let k_bytes = self.k / 8;
        let n_blocks = data.len().div_ceil(k_bytes);
        let mut all_codewords = Vec::with_capacity(n_blocks * self.n);

        for block_idx in 0..n_blocks {
            let start = block_idx * k_bytes;
            let end = (start + k_bytes).min(data.len());
            let chunk = &data[start..end];

            let mut info_bits = vec![0u8; self.k];
            for (byte_idx, &byte) in chunk.iter().enumerate() {
                for bit in 0..8 {
                    info_bits[byte_idx * 8 + bit] = (byte >> (7 - bit)) & 1;
                }
            }

            let codeword = self.encode(&info_bits);
            all_codewords.extend_from_slice(&codeword);
        }

        all_codewords
    }

    pub fn k(&self) -> usize {
        self.k
    }
    pub fn n(&self) -> usize {
        self.n
    }
    pub fn m(&self) -> usize {
        self.m
    }
    pub fn rate(&self) -> LdpcRate {
        self.rate
    }
}

/// Precompute encoding via GF(2) inversion of H_p.
///
/// We compute H_p^{-1} (or pseudo-inverse for rank-deficient cases) so that
/// for any syndrome vector s, parity = H_p^{-1} * s gives a valid codeword.
///
/// Returns: for each parity bit i, the list of syndrome rows to XOR.
fn precompute_encoding(h: &SparseH, k: usize, m: usize) -> (Vec<Vec<usize>>, usize) {
    // Build augmented matrix [H_p | I_m] for GF(2) row reduction.
    // H_p is m×m, so augmented is m×2m.
    // After RREF, left part becomes I (for pivot rows) and right part gives H_p^{-1}.

    // Rows packed in 64-bit words: m bits for H_p + m bits for identity
    let words = (2 * m).div_ceil(64);
    let bit = |row: &[u64], c: usize| row[c / 64] >> (c % 64) & 1 == 1;
    let mut matrix: Vec<Vec<u64>> = Vec::with_capacity(m);

    for i in 0..m {
        let mut row = vec![0u64; words];
        // Fill H_p part
        for &j in &h.row_indices[i] {
            if j >= k {
                row[(j - k) / 64] |= 1 << ((j - k) % 64);
            }
        }
        // Fill identity part
        row[(m + i) / 64] |= 1 << ((m + i) % 64);
        matrix.push(row);
    }

    // GF(2) Gaussian elimination with partial pivoting
    let mut pivot_row_for_col = vec![None::<usize>; m];
    let mut current_row = 0;

    for col in 0..m {
        // Find a row with a 1 in this column
        let mut found = None;
        for r in current_row..m {
            if bit(&matrix[r], col) {
                found = Some(r);
                break;
            }
        }

        let pivot_r = match found {
            Some(r) => r,
            None => continue, // Column is all zeros, skip (rank deficient)
        };

        // Swap to current_row
        matrix.swap(current_row, pivot_r);
        pivot_row_for_col[col] = Some(current_row);

        // Eliminate this column from all other rows
        let pivot = matrix[current_row].clone();
        for (i, row) in matrix.iter_mut().enumerate() {
            if i != current_row && bit(row, col) {
                for (a, b) in row.iter_mut().zip(&pivot) {
                    *a ^= b;
                }
            }
        }

        current_row += 1;
    }

    let rank = current_row;

    // Extract the inverse mapping from the right half of the augmented matrix.
    // For pivot column col with pivot at row r:
    //   parity[col] = XOR of syndrome[j] for all j where bit(&matrix[r], m+j)
    let mut parity_from_syndrome = vec![Vec::new(); m];

    for col in 0..m {
        if let Some(r) = pivot_row_for_col[col] {
            let mut rows_to_xor = Vec::new();
            for j in 0..m {
                if bit(&matrix[r], m + j) {
                    rows_to_xor.push(j);
                }
            }
            parity_from_syndrome[col] = rows_to_xor;
        }
        // Non-pivot columns: parity bit stays 0 (free variable)
    }

    (parity_from_syndrome, rank)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_codeword(rate: LdpcRate, info: &[u8]) {
        check_codeword_of(&LdpcEncoder::new(rate), info);
    }

    fn check_codeword_of(enc: &LdpcEncoder, info: &[u8]) {
        let cw = enc.encode(info);
        assert_eq!(cw.len(), enc.n());

        // Info bits preserved (systematic)
        assert_eq!(&cw[..enc.k()], info);

        // Verify all parity checks: H * cw = 0
        for i in 0..enc.m() {
            let mut s = 0u8;
            for &j in &enc.h.row_indices[i] {
                s ^= cw[j];
            }
            assert_eq!(s, 0, "Parity check {i} failed for rate {:?}", enc.rate());
        }
    }

    #[test]
    fn encode_all_zeros_r1_2() {
        check_codeword(LdpcRate::R1_2, &vec![0u8; 1152]);
    }

    #[test]
    fn encode_all_ones_r1_2() {
        check_codeword(LdpcRate::R1_2, &vec![1u8; 1152]);
    }

    #[test]
    fn encode_random_r1_2() {
        let mut info = vec![0u8; 1152];
        let mut state: u32 = 0xDEAD_BEEF;
        for b in &mut info {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            *b = ((state >> 16) & 1) as u8;
        }
        check_codeword(LdpcRate::R1_2, &info);
    }

    #[test]
    fn encode_r2_3() {
        let mut info = vec![0u8; 1536];
        let mut state: u32 = 0xCAFE;
        for b in &mut info {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            *b = ((state >> 16) & 1) as u8;
        }
        check_codeword(LdpcRate::R2_3, &info);
    }

    #[test]
    fn encode_r3_4() {
        let mut info = vec![0u8; 1728];
        let mut state: u32 = 0xBEEF;
        for b in &mut info {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            *b = ((state >> 16) & 1) as u8;
        }
        check_codeword(LdpcRate::R3_4, &info);
    }

    #[test]
    fn systematic_preserved() {
        let enc = LdpcEncoder::new(LdpcRate::R1_2);
        let mut info = vec![0u8; enc.k()];
        info[0] = 1;
        info[100] = 1;
        info[500] = 1;
        let cw = enc.encode(&info);
        assert_eq!(cw[0], 1);
        assert_eq!(cw[100], 1);
        assert_eq!(cw[500], 1);
        assert_eq!(cw[1], 0);
    }

    #[test]
    fn rank_check() {
        // With the correct base matrix, H_p has full rank for every rate.
        for rate in [
            LdpcRate::R1_2,
            LdpcRate::R2_3,
            LdpcRate::R3_4,
            LdpcRate::R5_6,
        ] {
            let h = wimax::expand(&wimax::base_matrix(rate, wimax::Z));
            let (k, m) = (rate.k(), rate.n() - rate.k());
            assert_eq!((h.n_cols - h.n_rows, h.n_rows), (k, m));
            assert_eq!(
                precompute_encoding(&h, k, m).1,
                m,
                "{rate:?} rank should be full (m)"
            );
        }
    }

    #[test]
    fn encode_r1_2_n576() {
        let h = wimax::expand(&wimax::base_matrix(LdpcRate::R1_2, 24));
        assert_eq!(precompute_encoding(&h, 288, 288).1, 288, "full rank");
        let enc = LdpcEncoder::with_expansion(LdpcRate::R1_2, 24);
        assert_eq!((enc.k(), enc.n()), (288, 576));
        let mut state: u32 = 0xF00D;
        let info: Vec<u8> = (0..288)
            .map(|_| {
                state = state.wrapping_mul(1103515245).wrapping_add(12345);
                ((state >> 16) & 1) as u8
            })
            .collect();
        check_codeword_of(&enc, &info);
    }
}

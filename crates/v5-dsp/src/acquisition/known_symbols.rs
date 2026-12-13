//! Correlation of a symbol-rate stream against sparse known symbols, over
//! every lag and a grid of carrier offsets at once.
//!
//! The input is the matched-filter output read once per symbol (complex,
//! one sample per symbol). The known symbols of a template (index in the
//! template, value) are split into `parts` contiguous ranges of equal
//! duration whose correlations are combined non-coherently (`sum |c_p|^2`),
//! and each part into `groups` sub-ranges short enough that the largest
//! carrier offset searched turns the carrier by at most [`GROUP_CYCLES`]
//! across one of them. Per lag, the partial sums of the groups are taken
//! directly on the known symbols only (a sparse template costs its known
//! symbols, not its length), then one small zero-padded FFT per part over
//! its groups gives the correlation at every carrier offset of the grid
//! (partial matched filters followed by an FFT, as in GNSS acquisition).
//! The grid step is at most `0.52 / T_part`: half a step costs <= 1 dB.
//!
//! Output, per offset and lag: `sqrt(sum_p (E / E_p) |c_p|^2 / (E E_w))`,
//! `E` the energy of the known symbols, `E_p` that of part `p`, `E_w` the
//! energy of the stream under the template (0 where it is silent). The
//! caller compares peaks with the statistics of the same output (CLAUDE.md
//! rule 6).
//!
//! Pure DSP: no frame knowledge, no state.

use std::ops::Range;
use std::sync::Arc;

use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

use super::fd_acquire::max_grid_step_hz;

/// Largest carrier turn (cycles) across one group at the largest offset
/// searched: 0.25 costs under 1 dB at the edge of the grid.
pub const GROUP_CYCLES: f64 = 0.25;

/// Most threads one correlation uses (the cores of a Raspberry Pi 4).
const MAX_THREADS: usize = 4;

/// Known symbols of one template, prepared for a symbol rate and an offset
/// range.
pub struct KnownCorrelator {
    /// (template index, conjugated symbol, group).
    known: Vec<(usize, Complex32, usize)>,
    /// Template length (symbols).
    len: usize,
    parts: usize,
    groups: usize,
    /// `E / E_p` per part (0 for a part without known symbols).
    gains: Vec<f32>,
    energy: f64,
    fft: Arc<dyn Fft<f32>>,
    /// Offsets searched: FFT bins `-n_hyp..=n_hyp`.
    n_hyp: usize,
    bin_hz: f64,
}

impl KnownCorrelator {
    /// `known`: (index in a template of `len` symbols, symbol), at
    /// `symbol_rate` Bd; offsets within +-`max_offset_hz` are searched.
    pub fn new(
        known: &[(usize, num_complex::Complex64)],
        len: usize,
        parts: usize,
        symbol_rate: f64,
        max_offset_hz: f64,
    ) -> Self {
        assert!(parts >= 1 && len >= parts, "bad template split");
        assert!(
            known.iter().all(|k| k.0 < len),
            "known symbol outside the template"
        );
        let part_s = len as f64 / parts as f64 / symbol_rate;
        let groups = ((max_offset_hz.abs() * part_s / GROUP_CYCLES).ceil() as usize).max(1);
        // Bin = groups / (n_fft T_part) <= the largest grid step.
        let n_fft = ((groups as f64 / (part_s * max_grid_step_hz(part_s))).ceil() as usize)
            .max(groups)
            .max(2)
            .next_power_of_two();
        // Group duration (s), and the FFT bin over the groups of a part.
        let group_s = part_s / groups as f64;
        let bin_hz = 1.0 / (n_fft as f64 * group_s);
        let n_hyp = ((max_offset_hz.abs() / bin_hz).round() as usize).min(n_fft / 2 - 1);
        let mut energy_p = vec![0.0f64; parts];
        let known: Vec<(usize, Complex32, usize)> = known
            .iter()
            .map(|&(n, s)| {
                let g = n * parts * groups / len;
                energy_p[g / groups] += s.norm_sqr();
                (n, Complex32::new(s.re as f32, -s.im as f32), g)
            })
            .collect();
        let energy: f64 = energy_p.iter().sum();
        let gains = energy_p
            .iter()
            .map(|&e| if e > 0.0 { (energy / e) as f32 } else { 0.0 })
            .collect();
        Self {
            known,
            len,
            parts,
            groups,
            gains,
            energy,
            fft: FftPlanner::new().plan_fft_forward(n_fft),
            n_hyp,
            bin_hz,
        }
    }

    /// Offsets searched each side of 0.
    pub fn n_hyp(&self) -> usize {
        self.n_hyp
    }

    /// Grid step (Hz).
    pub fn step_hz(&self) -> f64 {
        self.bin_hz
    }

    /// Carrier offset (Hz) of hypothesis entry `i` (`0..2 n_hyp + 1`).
    pub fn offset_hz(&self, i: usize) -> f64 {
        (i as f64 - self.n_hyp as f64) * self.bin_hz
    }

    /// Metric (module docs) per hypothesis entry, per lag of `lags`: lag
    /// `l` puts template symbol `n` on `z[l + n]` (0 outside `z`).
    pub fn correlate(&self, z: &[Complex32], lags: Range<isize>) -> Vec<Vec<f32>> {
        let n_lags = lags.len();
        let n_h = 2 * self.n_hyp + 1;
        // Energy of the stream under the template at each lag.
        let mut prefix = Vec::with_capacity(z.len() + 1);
        prefix.push(0.0f64);
        let mut acc = 0.0;
        for v in z {
            acc += v.norm_sqr() as f64;
            prefix.push(acc);
        }
        let mean = acc / z.len().max(1) as f64;
        let floor = 1e-10 * mean * self.len as f64;
        let e_under = |l: isize| {
            let a = l.clamp(0, z.len() as isize) as usize;
            let b = (l + self.len as isize).clamp(0, z.len() as isize) as usize;
            prefix[b] - prefix[a]
        };

        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get().min(MAX_THREADS))
            .min(n_lags.max(1));
        let chunk = n_lags.div_ceil(threads.max(1)).max(1);
        let run = |range: Range<usize>| -> Vec<Vec<f32>> {
            let n_fft = self.fft.len();
            let mut out = vec![vec![0.0f32; range.len()]; n_h];
            let mut sums = vec![Complex32::new(0.0, 0.0); self.parts * self.groups];
            let mut buf = vec![Complex32::new(0.0, 0.0); n_fft];
            let mut scratch = vec![Complex32::new(0.0, 0.0); self.fft.get_inplace_scratch_len()];
            let mut acc = vec![0.0f32; n_h];
            for (o, li) in range.enumerate() {
                let l = lags.start + li as isize;
                let e_w = e_under(l);
                if e_w <= floor {
                    continue;
                }
                sums.fill(Complex32::new(0.0, 0.0));
                for &(n, s, g) in &self.known {
                    let i = l + n as isize;
                    if i >= 0 && (i as usize) < z.len() {
                        sums[g] += z[i as usize] * s;
                    }
                }
                acc.fill(0.0);
                for p in 0..self.parts {
                    if self.gains[p] == 0.0 {
                        continue;
                    }
                    buf[..self.groups]
                        .copy_from_slice(&sums[p * self.groups..(p + 1) * self.groups]);
                    buf[self.groups..].fill(Complex32::new(0.0, 0.0));
                    self.fft.process_with_scratch(&mut buf, &mut scratch);
                    for (h, a) in acc.iter_mut().enumerate() {
                        let k = (h as isize - self.n_hyp as isize).rem_euclid(n_fft as isize);
                        *a += self.gains[p] * buf[k as usize].norm_sqr();
                    }
                }
                let norm = (self.energy * e_w) as f32;
                for (row, &a) in out.iter_mut().zip(&acc) {
                    row[o] = (a / norm).sqrt();
                }
            }
            out
        };
        let pieces: Vec<Vec<Vec<f32>>> = std::thread::scope(|sc| {
            let handles: Vec<_> = (1..threads)
                .map(|t| {
                    let r = (t * chunk).min(n_lags)..((t + 1) * chunk).min(n_lags);
                    sc.spawn(move || run(r))
                })
                .collect();
            let mut v = vec![run(0..chunk.min(n_lags))];
            v.extend(
                handles
                    .into_iter()
                    .map(|h| h.join().expect("correlation thread")),
            );
            v
        });
        let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(n_lags); n_h];
        for piece in pieces {
            for (row, p) in out.iter_mut().zip(piece) {
                row.extend(p);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_complex::Complex64;
    use std::f64::consts::PI;

    /// xorshift64* in [0, 1).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let (u, v) = (self.next().max(1e-300), self.next());
            (-2.0 * u.ln()).sqrt() * (2.0 * PI * v).cos()
        }
        fn qpsk(&mut self) -> Complex64 {
            Complex64::from_polar(1.0, PI / 4.0 + (self.next() * 4.0).floor() * PI / 2.0)
        }
    }

    const RS: f64 = 2000.0;
    const LEN: usize = 7000;

    /// Known symbols: a block of 128 at the start, then 2 every 34.
    fn known(rng: &mut Rng) -> Vec<(usize, Complex64)> {
        (0..LEN)
            .filter(|&n| n < 128 || n % 34 >= 32)
            .map(|n| (n, rng.qpsk()))
            .collect()
    }

    /// Stream of `n` symbols holding the template at `at` (random data
    /// between the known symbols), carrier offset `f` Hz, noise of
    /// standard deviation `sd` per symbol.
    fn stream(
        k: &[(usize, Complex64)],
        n: usize,
        at: usize,
        f: f64,
        sd: f64,
        rng: &mut Rng,
    ) -> Vec<Complex32> {
        let mut x = vec![Complex64::new(0.0, 0.0); n];
        for i in at..(at + LEN).min(n) {
            x[i] = rng.qpsk();
        }
        for &(m, s) in k {
            if at + m < n {
                x[at + m] = s;
            }
        }
        x.iter()
            .enumerate()
            .map(|(i, v)| {
                let r = v * Complex64::from_polar(1.0, 2.0 * PI * f * i as f64 / RS)
                    + Complex64::new(sd * rng.gauss(), sd * rng.gauss());
                Complex32::new(r.re as f32, r.im as f32)
            })
            .collect()
    }

    fn peak(m: &[Vec<f32>]) -> (usize, usize, f32) {
        let mut best = (0, 0, 0.0f32);
        for (h, row) in m.iter().enumerate() {
            for (j, &v) in row.iter().enumerate() {
                if v > best.2 {
                    best = (h, j, v);
                }
            }
        }
        best
    }

    #[test]
    fn finds_lag_and_offset_on_the_grid() {
        let mut rng = Rng(5);
        let k = known(&mut rng);
        for f in [0.0, 7.3, -18.9, 24.6] {
            let z = stream(&k, 20_000, 6_000, f, 1.0, &mut rng);
            let c = KnownCorrelator::new(&k, LEN, 8, RS, 25.0);
            assert!(c.step_hz() <= max_grid_step_hz(LEN as f64 / 8.0 / RS));
            let m = c.correlate(&z, -3_500..16_500);
            let (h, j, v) = peak(&m);
            assert_eq!(j as isize - 3_500, 6_000, "offset {f}");
            assert!(
                (c.offset_hz(h) - f).abs() <= c.step_hz() / 2.0 + 1e-9,
                "offset {f}: {}",
                c.offset_hz(h)
            );
            // Ratio to the median of its own row, Es/N0 = -3 dB: above the
            // QO-100 detection threshold (3.5) with a margin.
            let mut row = m[h].clone();
            row.sort_by(f32::total_cmp);
            let med = row[row.len() / 2];
            assert!(v / med > 4.0, "offset {f}: ratio {}", v / med);
        }
    }

    #[test]
    fn loss_at_the_worst_offset_is_small() {
        let mut rng = Rng(9);
        let k = known(&mut rng);
        let c = KnownCorrelator::new(&k, LEN, 8, RS, 25.0);
        let at = |f: f64, rng: &mut Rng| {
            let z = stream(&k, LEN, 0, f, 0.0, rng);
            let m = c.correlate(&z, 0..1);
            m.iter().map(|r| r[0]).fold(0.0f32, f32::max)
        };
        let best = at(0.0, &mut rng);
        // Edge of the range, half a grid step off.
        let worst = at(25.0 - c.step_hz() / 2.0, &mut rng);
        let loss_db = 20.0 * (best / worst).log10();
        assert!(loss_db < 2.0, "loss {loss_db:.2} dB");
    }

    #[test]
    fn silent_stream_gives_zero() {
        let mut rng = Rng(1);
        let k = known(&mut rng);
        let c = KnownCorrelator::new(&k, LEN, 8, RS, 5.0);
        let m = c.correlate(&vec![Complex32::new(0.0, 0.0); 9_000], 0..100);
        assert_eq!(m.len(), 2 * c.n_hyp() + 1);
        assert!(m
            .iter()
            .all(|r| r.len() == 100 && r.iter().all(|&v| v == 0.0)));
    }
}

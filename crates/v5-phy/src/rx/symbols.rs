//! Symbol receiver of one located frame: from raw samples to equalised
//! symbols and decoded codewords (spec section 8, steps 1-4, 6 and 7 of
//! [`window`](super::window), which describes them). The frame is a run of
//! symbols on one grid, some of them known; which ones, and what the others
//! carry, is the caller's business: a superframe ([`super::window`]) or a
//! short frame ([`super::short`]).

use std::time::{Duration, Instant};

use v5_dsp::constellation::Constellation;
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::interp_complex;
use v5_dsp::ffe::{train_ls, LsFfe};
use v5_dsp::interleaver::{
    apply_permutation_f32, deinterleave_table, interleave_table, padded_cw_bits,
};
use v5_dsp::ldpc::decoder::LdpcDecoder;
use v5_dsp::phase_smoother::{
    group_observation, mpsk_observation, smooth_level, smooth_phase, Observation, Track,
    TrackParams,
};
use v5_dsp::rrc::rrc_taps;
use v5_dsp::scrambler::descramble;
use v5_dsp::soft_demod::llr_maxlog_per_ring;
use v5_dsp::types::Complex64;

use crate::codeword::CwEncoder;
use crate::family::family;
use crate::profile::{constellation_of, Profile, RRC_SPAN_SYM};

/// Relative ridge of the LS equaliser (LS FFE study: 1e-4..1e-3).
pub const FFE_RIDGE_REL: f64 = 3e-4;

/// LDPC iteration cap.
pub const LDPC_MAX_ITER: usize = 50;

/// Longest run of known symbols giving one phase/level observation.
pub const GROUP_MAX: usize = 16;

/// Decision-aided passes at most per frame (each one re-equalises on every
/// codeword decoded so far and retries the others; the loop stops at the
/// first pass that recovers nothing).
pub const DA_PASSES_MAX: usize = 4;

/// Posterior |LLR| above which every coded bit of a symbol of a failed
/// codeword must lie for the symbol to join the decision-aided pass.
pub const RELIABLE_LLR: f32 = 4.0;

/// Level process noise: white level acceleration (1 / s^3, level 1 =
/// the gain fitted on the known symbols).
pub const LEVEL_Q_PER_S3: f64 = 1e-2;

/// Fewest symbols on a ring for its own gain and variance; sparser rings
/// keep gain 1 and the known-symbol variance.
pub const RING_MIN_SYMBOLS: usize = 16;

/// T/2 taps of the equaliser (LS FFE study, results/ls_ffe): 17 for the
/// fast profiles (sps <= 32), 25 for 64APSK (needed on 2 hops), the denser
/// 128/256APSK and the slower profiles.
pub fn ffe_taps(profile: &Profile) -> usize {
    if profile.sps <= 32 && profile.constellation.bits_per_sym() < 6 {
        17
    } else {
        25
    }
}

/// Channel-LLR statistics of one codeword.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LlrStats {
    /// Mean |LLR| over the coded bits fed to the decoder.
    pub mean_abs: f32,
    /// Share of coded bits whose channel hard decision differs from the
    /// decoded codeword (pre-FEC bit error rate).
    pub raw_ber: f32,
}

/// Wall-clock time spent per stage, summed over the frames of a window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StageTimes {
    pub acquire: Duration,
    pub resample: Duration,
    pub ffe: Duration,
    pub phase: Duration,
    pub demod: Duration,
    pub ldpc: Duration,
}

impl StageTimes {
    pub fn total(&self) -> Duration {
        self.acquire + self.resample + self.ffe + self.phase + self.demod + self.ldpc
    }

    /// Adds `o` stage by stage.
    pub fn add(&mut self, o: &StageTimes) {
        self.acquire += o.acquire;
        self.resample += o.resample;
        self.ffe += o.ffe;
        self.phase += o.phase;
        self.demod += o.demod;
        self.ldpc += o.ldpc;
    }
}

/// Decoding resources of one codeword kind.
pub(crate) struct CwRx {
    pub constellation: Constellation,
    pub deint: Vec<usize>,
    pub interleave: Vec<usize>,
    pub ldpc: LdpcDecoder,
    pub encoder: CwEncoder,
}

impl CwRx {
    /// Resources to decode what `encoder` encodes.
    pub fn new(encoder: CwEncoder) -> Self {
        let ct = encoder.constellation_type();
        let n_padded = padded_cw_bits(encoder.n(), ct);
        Self {
            constellation: constellation_of(ct),
            deint: deinterleave_table(n_padded, ct),
            interleave: interleave_table(n_padded, ct),
            ldpc: LdpcDecoder::with_expansion(encoder.rate(), encoder.n() / 24, LDPC_MAX_ITER),
            encoder,
        }
    }

    /// Symbols of a failed codeword whose coded bits are all reliable after
    /// LDPC (posterior |LLR| >= [`RELIABLE_LLR`]; the padding bits are 0).
    fn reliable_symbols(&self, posterior: &[f32]) -> Vec<(usize, Complex64)> {
        let mut llr = posterior.to_vec();
        llr.resize(self.interleave.len(), f32::INFINITY);
        let llr = apply_permutation_f32(&llr, &self.interleave);
        let bps = self.constellation.bits_per_sym;
        llr.chunks_exact(bps)
            .enumerate()
            .filter(|(_, c)| c.iter().all(|l| l.abs() >= RELIABLE_LLR))
            .map(|(k, c)| {
                let bits: Vec<u8> = c.iter().map(|&l| u8::from(l < 0.0)).collect();
                (k, self.constellation.map_bits(&bits)[0])
            })
            .collect()
    }

    /// Soft demod, deinterleave, LDPC, descramble one codeword.
    pub fn decode(&self, model: &RingModel, y: &[Complex64], times: &mut StageTimes) -> CwAttempt {
        let t = Instant::now();
        let llr = llr_maxlog_per_ring(y, &model.constellation, &model.sigma2);
        let llr = apply_permutation_f32(&llr, &self.deint);
        let llr = &llr[..self.ldpc.n()];
        let mean_abs = llr.iter().map(|l| l.abs()).sum::<f32>() / llr.len() as f32;
        times.demod += t.elapsed();
        let t = Instant::now();
        let out = self.ldpc.decode_full(llr);
        times.ldpc += t.elapsed();
        let flips = llr
            .iter()
            .zip(&out.posterior)
            .filter(|(a, b)| (**a < 0.0) != (**b < 0.0))
            .count();
        let reliable = if out.converged {
            Vec::new()
        } else {
            self.reliable_symbols(&out.posterior)
        };
        CwAttempt {
            payload: out
                .converged
                .then(|| descramble(&pack_bits(&out.info_bits))),
            reliable,
            stats: LlrStats {
                mean_abs,
                raw_ber: flips as f32 / llr.len() as f32,
            },
        }
    }
}

/// A frame resampled at T/2: `z[origin + 2 n]` is the centre of symbol `n`.
pub(crate) struct SymbolSamples {
    pub z: Vec<Complex64>,
    pub origin: usize,
}

/// Equaliser, gain, phase and level of one frame.
pub(crate) struct Equalised {
    /// The frame samples derotated by the carrier track.
    pub z: SymbolSamples,
    pub ffe: LsFfe,
    pub gain: Complex64,
    pub phase: Track,
    pub level: Track,
    /// Phase observations the track was smoothed from.
    pub phase_obs: Vec<Observation>,
    /// Noise variance on the known symbols after all corrections.
    pub sigma2: f64,
}

/// Per-ring gain and noise model of one codeword kind in one frame.
pub(crate) struct RingModel {
    /// Constellation with every ring scaled by its gain.
    pub constellation: Constellation,
    pub sigma2: Vec<f64>,
}

impl RingModel {
    /// Hard decisions on `y` against `c`: ring gain `sum Re(y s*) / sum
    /// |s|^2` and residual variance per ring.
    pub fn estimate(c: &Constellation, y: &[Complex64], sigma2_known: f64) -> Self {
        let (radii, ring_of_point) = c.rings();
        let nr = radii.len();
        let idx = c.slice_nearest(y);
        let (mut num, mut den, mut cnt) = (vec![0.0; nr], vec![0.0; nr], vec![0usize; nr]);
        for (yi, &k) in y.iter().zip(&idx) {
            let s = c.points[k];
            let r = ring_of_point[k];
            num[r] += (yi * s.conj()).re;
            den[r] += s.norm_sqr();
            cnt[r] += 1;
        }
        let gain: Vec<f64> = (0..nr)
            .map(|r| {
                if cnt[r] >= RING_MIN_SYMBOLS && num[r] > 0.0 {
                    num[r] / den[r]
                } else {
                    1.0
                }
            })
            .collect();
        let mut se = vec![0.0; nr];
        for (yi, &k) in y.iter().zip(&idx) {
            let r = ring_of_point[k];
            se[r] += (yi - c.points[k] * gain[r]).norm_sqr();
        }
        let sigma2 = (0..nr)
            .map(|r| {
                if cnt[r] >= RING_MIN_SYMBOLS {
                    (se[r] / cnt[r] as f64).max(1e-6)
                } else {
                    sigma2_known.max(1e-6)
                }
            })
            .collect();
        let mut scaled = c.clone();
        for (p, &r) in scaled.points.iter_mut().zip(&ring_of_point) {
            *p *= gain[r];
        }
        Self {
            constellation: scaled,
            sigma2,
        }
    }

    /// MER per ring (dB): ring power over its residual variance.
    pub fn mer_db(&self) -> Vec<f64> {
        let (radii, _) = self.constellation.rings();
        radii
            .iter()
            .zip(&self.sigma2)
            .map(|(r, s2)| 10.0 * (r * r / s2).log10())
            .collect()
    }
}

/// Result of one codeword decode attempt.
pub(crate) struct CwAttempt {
    pub payload: Option<Vec<u8>>,
    /// Failed codeword: (index in the codeword, symbol) of the symbols
    /// whose every coded bit has a posterior |LLR| >= [`RELIABLE_LLR`].
    pub reliable: Vec<(usize, Complex64)>,
    pub stats: LlrStats,
}

pub(crate) fn pack_bits(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| c.iter().fold(0u8, |acc, &b| (acc << 1) | (b & 1)))
        .collect()
}

/// Phase observation (modulo pi / 2) of the unknown QPSK symbols `ys` at
/// positions `pos`.
fn qpsk_observation(pos: &[isize], ys: &[Complex64], sigma2: f64) -> Option<Observation> {
    let tc = pos.iter().map(|&n| n as f64).sum::<f64>() / pos.len().max(1) as f64;
    mpsk_observation(tc, ys, 4, std::f64::consts::FRAC_PI_4, sigma2)
}

/// Runs of consecutive positions of `known` (sorted), chunked to at most
/// [`GROUP_MAX`] symbols.
fn groups(known: &[(isize, Complex64)]) -> Vec<&[(isize, Complex64)]> {
    let mut out = Vec::new();
    let mut a = 0;
    for i in 1..=known.len() {
        if i == known.len() || known[i].0 != known[i - 1].0 + 1 || i - a == GROUP_MAX {
            if i > a {
                out.push(&known[a..i]);
            }
            a = i;
        }
    }
    out
}

impl Equalised {
    pub fn symbol(&self, n: usize) -> Complex64 {
        let t = n as f64;
        let y = self.ffe.output(&self.z.z, self.z.origin, n as isize) / self.gain;
        y * Complex64::from_polar(1.0 / self.level.at(t).max(1e-3), -self.phase.at(t))
    }

    pub fn symbols(&self, positions: &[usize]) -> Vec<Complex64> {
        positions.iter().map(|&n| self.symbol(n)).collect()
    }

    /// RMS of the phase observations around the smoothed track (rad).
    pub fn phase_rms(&self) -> f64 {
        let n = self.phase_obs.len();
        if n == 0 {
            return f64::NAN;
        }
        let ss: f64 = self
            .phase_obs
            .iter()
            .map(|o| o.phase_residual(self.phase.at(o.t)).powi(2))
            .sum();
        (ss / n as f64).sqrt()
    }
}

/// Where a frame lies in the window: symbol `n` is centred at
/// `start + n sps (1 + sfo)`, its carrier at `centre / (1 + sfo) + cfo`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameGrid {
    /// Window sample of the centre of symbol 0.
    pub start: f64,
    pub sfo_ppm: f64,
    pub cfo_hz: f64,
}

/// Front end and equaliser of one waveform: precomputed tables only.
pub(crate) struct SymbolRx {
    pub profile: &'static Profile,
    taps: usize,
    rrc: Vec<f64>,
    phase: TrackParams,
    level: TrackParams,
}

impl SymbolRx {
    pub fn new(profile: &'static Profile) -> Self {
        let rs = profile.symbol_rate();
        // Phase-rate prior and process noise: the family's carrier policy
        // (spec section 8).
        let carrier = family(profile.family).carrier;
        let rate_sd = 2.0 * std::f64::consts::PI * carrier.rate_sd_hz / rs;
        Self {
            profile,
            taps: ffe_taps(profile),
            rrc: rrc_taps(profile.beta, RRC_SPAN_SYM, profile.sps),
            phase: TrackParams {
                q: carrier.phase_q_per_s3() / rs.powi(3),
                q_value: carrier.phase_walk_per_s() / rs,
                var_value0: 1.0,
                var_rate0: rate_sd * rate_sd,
            },
            level: TrackParams {
                q: LEVEL_Q_PER_S3 / rs.powi(3),
                q_value: 0.0,
                var_value0: 0.25,
                var_rate0: (0.1 / rs).powi(2),
            },
        }
    }

    /// Margin (symbols) on each side of the frame: FFE half-span + 2.
    fn margin(&self) -> usize {
        self.taps / 4 + 2
    }

    fn period(&self, at: &FrameGrid) -> f64 {
        self.profile.sps as f64 * (1.0 + at.sfo_ppm * 1e-6)
    }

    /// Samples (first, last) that symbols `0..len` need, FFE and RRC
    /// margins included.
    pub fn span(&self, at: &FrameGrid, len: usize) -> (f64, f64) {
        let t = self.period(at);
        let m = (self.margin() + RRC_SPAN_SYM / 2) as f64;
        (at.start - m * t, at.start + (len as f64 - 1.0 + m) * t)
    }

    /// The samples symbols `0..len` need lie inside the window.
    pub fn fits(&self, samples: &[f32], at: &FrameGrid, len: usize) -> bool {
        let (first, last) = self.span(at, len);
        first >= 0.0 && last.ceil() < samples.len() as f64
    }

    /// Front end: downmix, matched filter, Farrow T/2 sampling of symbols
    /// `-margin .. len + margin`.
    pub fn resample(&self, samples: &[f32], at: &FrameGrid, len: usize) -> SymbolSamples {
        let t = self.period(at);
        let m = self.margin();
        let reach = (m + RRC_SPAN_SYM / 2 + 2) as f64 * t;
        let a = (at.start - reach).floor().max(0.0) as usize;
        let b = ((at.start + len as f64 * t + reach).ceil() as usize).min(samples.len());
        // Received carrier: the clock part and the CFO (spec section 8).
        let fc = self.profile.centre_hz / (1.0 + at.sfo_ppm * 1e-6) + at.cfo_hz;
        let mf = matched_filter(&downmix(&samples[a..b], fc), &self.rrc);
        let pos0 = at.start - m as f64 * t - a as f64;
        let z = (0..2 * (len + 2 * m))
            .map(|i| interp_complex(&mf, pos0 + i as f64 * t / 2.0))
            .collect();
        SymbolSamples { z, origin: 2 * m }
    }

    /// FFE, gain, phase and level from `known` (sorted by position).
    /// `blind`: groups of unknown QPSK symbols that also observe the phase,
    /// modulo pi / 2.
    pub fn equalise(
        &self,
        s: &SymbolSamples,
        known: &[(isize, Complex64)],
        blind: &[Vec<isize>],
        times: &mut StageTimes,
    ) -> Option<Equalised> {
        let t = Instant::now();
        let derot = self.carrier_track(s, known, blind);
        let taps = self.taps;
        let ffe = train_ls(&derot.z, derot.origin, known, taps, FFE_RIDGE_REL)?;
        let idx: Vec<isize> = known.iter().map(|k| k.0).collect();
        let y = ffe.apply(&derot.z, derot.origin, &idx);
        let (mut num, mut den) = (Complex64::new(0.0, 0.0), 0.0);
        for (yi, k) in y.iter().zip(known) {
            num += yi * k.1.conj();
            den += k.1.norm_sqr();
        }
        let gain = num / den;
        if gain.norm() == 0.0 || !gain.is_finite() {
            return None;
        }
        let y: Vec<Complex64> = y.iter().map(|v| v / gain).collect();
        let dof = ffe.n_train.saturating_sub(taps).max(1) as f64;
        let rss: f64 = y.iter().zip(known).map(|(a, k)| (a - k.1).norm_sqr()).sum();
        let sigma2_ffe = (rss / dof).max(1e-9);
        times.ffe += t.elapsed();

        let t = Instant::now();
        let (mut obs_p, mut obs_l) = (Vec::new(), Vec::new());
        let mut i = 0;
        for g in groups(known) {
            let ys = &y[i..i + g.len()];
            i += g.len();
            let ds: Vec<Complex64> = g.iter().map(|k| k.1).collect();
            let tc = g.iter().map(|k| k.0 as f64).sum::<f64>() / g.len() as f64;
            if let Some((ph, lv)) = group_observation(tc, ys, &ds, sigma2_ffe) {
                obs_p.push(ph);
                obs_l.push(lv);
            }
        }
        for g in blind {
            let ys = ffe.apply(&derot.z, derot.origin, g);
            let ys: Vec<Complex64> = ys.iter().map(|v| v / gain).collect();
            obs_p.extend(qpsk_observation(g, &ys, sigma2_ffe));
        }
        obs_p.sort_by(|a, b| a.t.total_cmp(&b.t));
        let phase = smooth_phase(&obs_p, &self.phase);
        let level = smooth_level(&obs_l, &self.level);
        let mut eq = Equalised {
            z: derot,
            ffe,
            gain,
            phase,
            level,
            phase_obs: obs_p,
            sigma2: sigma2_ffe,
        };
        let rss: f64 = known
            .iter()
            .zip(&y)
            .map(|(k, yi)| {
                let t = k.0 as f64;
                let c = yi * Complex64::from_polar(1.0 / eq.level.at(t).max(1e-3), -eq.phase.at(t));
                (c - k.1).norm_sqr()
            })
            .sum();
        eq.sigma2 = (rss / dof).max(1e-9);
        times.phase += t.elapsed();
        Some(eq)
    }

    /// Carrier phase before the equaliser: one phase observation per group
    /// of known symbols, read on the matched-filter output at the symbol
    /// instants, Kalman-RTS smoothed; the T/2 samples derotated by it.
    fn carrier_track(
        &self,
        s: &SymbolSamples,
        known: &[(isize, Complex64)],
        blind: &[Vec<isize>],
    ) -> SymbolSamples {
        let at = |n: isize| {
            let i = s.origin as isize + 2 * n;
            (i >= 0 && (i as usize) < s.z.len()).then(|| s.z[i as usize])
        };
        let mut cs = Vec::new();
        let (mut se, mut dof) = (0.0, 0usize);
        for g in groups(known) {
            let pts: Vec<(Complex64, Complex64)> =
                g.iter().filter_map(|k| at(k.0).map(|y| (y, k.1))).collect();
            if pts.is_empty() {
                continue;
            }
            let c: Complex64 = pts.iter().map(|(y, d)| y * d.conj()).sum();
            let e: f64 = pts.iter().map(|(_, d)| d.norm_sqr()).sum();
            se += pts
                .iter()
                .map(|(y, d)| (y - c / e * d).norm_sqr())
                .sum::<f64>();
            dof += pts.len() - 1;
            let tc = g.iter().map(|k| k.0 as f64).sum::<f64>() / g.len() as f64;
            cs.push((tc, pts));
        }
        let sigma2 = (se / dof.max(1) as f64).max(1e-12);
        let mut obs: Vec<Observation> = cs
            .iter()
            .filter_map(|(tc, pts)| {
                let (y, d): (Vec<Complex64>, Vec<Complex64>) = pts.iter().copied().unzip();
                group_observation(*tc, &y, &d, sigma2).map(|o| o.0)
            })
            .collect();
        for g in blind {
            let ys: Vec<Complex64> = g.iter().filter_map(|&n| at(n)).collect();
            if ys.len() == g.len() {
                obs.extend(qpsk_observation(g, &ys, sigma2));
            }
        }
        obs.sort_by(|a, b| a.t.total_cmp(&b.t));
        let track = smooth_phase(&obs, &self.phase);
        SymbolSamples {
            z: s.z
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let t = (i as f64 - s.origin as f64) / 2.0;
                    v * Complex64::from_polar(1.0, -track.at(t))
                })
                .collect(),
            origin: s.origin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::family::FM_FAMILY;
    use v5_dsp::profile_types::ConstellationType;

    #[test]
    fn groups_split_runs_and_chunks() {
        let c = Complex64::new(1.0, 0.0);
        let known: Vec<(isize, Complex64)> = (0..40)
            .map(|n| (n, c))
            .chain([(50, c), (51, c), (60, c)])
            .collect();
        let g = groups(&known);
        let lens: Vec<usize> = g.iter().map(|x| x.len()).collect();
        assert_eq!(lens, vec![16, 16, 8, 2, 1]);
        assert_eq!(g[3][0].0, 50);
    }

    #[test]
    fn pack_bits_msb_first() {
        assert_eq!(
            pack_bits(&[1, 0, 1, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
            vec![0xA1, 0xFF]
        );
    }

    #[test]
    fn ffe_taps_follow_the_study() {
        assert_eq!(ffe_taps(&FM_FAMILY.profiles[3]), 17);
        assert_eq!(ffe_taps(&FM_FAMILY.profiles[7]), 25);
        assert_eq!(ffe_taps(&FM_FAMILY.profiles[0]), 25);
    }

    #[test]
    fn ring_model_recovers_ring_gains() {
        let c = constellation_of(ConstellationType::Apsk16);
        let (radii, ring_of_point) = c.rings();
        assert_eq!(radii.len(), 2);
        // Inner ring compressed by 0.8, outer untouched, small noise.
        let y: Vec<Complex64> = (0..400)
            .map(|i| {
                let k = (i * 7) % c.points.len();
                let g = if ring_of_point[k] == 0 { 0.8 } else { 1.0 };
                c.points[k] * g + Complex64::new(0.01 * ((i % 5) as f64 - 2.0), 0.0)
            })
            .collect();
        let m = RingModel::estimate(&c, &y, 0.01);
        let (r2, _) = m.constellation.rings();
        assert!((r2[0] / radii[0] - 0.8).abs() < 0.01, "{r2:?}");
        assert!((r2[1] / radii[1] - 1.0).abs() < 0.01);
        assert!(m.sigma2.iter().all(|&s| s < 1e-3));
    }
}

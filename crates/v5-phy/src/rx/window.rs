//! Stateless window decoder (spec sections 4-8): every superframe of a raw
//! 48 kHz window, from acquisition to descrambled codeword payloads.
//!
//! Per SF found by [`Acquirer`]:
//! 1. Front end. The SF span is downmixed at the received carrier
//!    `fc / (1 + e)`, matched-filtered (RRC) and sampled by the Farrow
//!    interpolator at exactly 2 samples per symbol on the SF grid
//!    `start + n T`, `T = sps (1 + e)` from the acquisition timing and SFO.
//! 2. Equaliser. T/2 FFE trained by regularised LS on the known symbols of
//!    the SF (CTRL sync + pilots, `v5-dsp::ffe::train_ls`), then one
//!    complex gain on the same symbols.
//! 3. Phase and level. Every run of consecutive known symbols (chunks of at
//!    most [`GROUP_MAX`]) gives one phase and one level observation; a
//!    Kalman-RTS smoother (`v5-dsp::phase_smoother`) over the SF turns
//!    them into a phase and a level per symbol, removed from every symbol.
//! 4. CTRL. Hard QPSK decisions on the 96 payload symbols, Golay + CRC
//!    (falling back to the acquisition's own CTRL decode). The CTRL sets
//!    the grid (META or not) and the ESIs. Without CTRL the META slot is
//!    tried as a META codeword: if it decodes, the SF carries META. DATA
//!    codewords of an SF without CTRL get `esi = None`; the layer above
//!    keeps them only if a CTRL of the same burst fixes the grid.
//! 5. Codewords. Per ring of the constellation, a gain and a noise variance
//!    from hard decisions on the codeword symbols of the SF; max-log LLRs
//!    with per-ring variances, deinterleave, LDPC, descramble. META is
//!    QPSK + LDPC 1/2.
//! 6. Decision-aided pass. If some codewords fail and at least one
//!    decodes, the decoded ones are re-encoded and join the known symbols
//!    (with the CTRL payload when it decoded); FFE, phase and ring model are
//!    re-estimated and the failed codewords tried once more.
//!
//! An SF whose span (plus the FFE and RRC margins) leaves the window is
//! reported with `partial = true` and no codeword: it is never decoded from
//! zeros.
//!
//! No state survives a call. The optional [`Prior`] (SFO of the previous
//! window) only seeds the acquisition's timing refinement when it agrees
//! with the detection's own coarse SFO; it never skips a check.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use v5_dsp::constellation::Constellation;
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::interp_complex;
use v5_dsp::ffe::{train_ls, LsFfe};
use v5_dsp::interleaver::{apply_permutation_f32, deinterleave_table, padded_cw_bits};
use v5_dsp::ldpc::decoder::LdpcDecoder;
use v5_dsp::phase_smoother::{group_observation, smooth_level, smooth_phase, Track, TrackParams};
use v5_dsp::profile_types::{ConstellationType, LdpcRate};
use v5_dsp::rrc::rrc_taps;
use v5_dsp::scrambler::descramble;
use v5_dsp::soft_demod::llr_maxlog_per_ring;
use v5_dsp::types::Complex64;

use crate::codeword::CwEncoder;
use crate::ctrl::{CtrlPayload, FLAG_EOT, FLAG_META};
use crate::pn::{ctrl_sync, pilot_sequence};
use crate::profile::{
    constellation_of, Profile, CTRL_SYMS, CTRL_SYNC_SYMS, LDPC_N, PROFILES, RRC_SPAN_SYM,
};
use crate::rx::acquire::{Acquirer, Detection};
use crate::superframe::{superframe_map, SymbolKind, SymbolMap};
use v5_dsp::constellation::qpsk_gray;

/// Absolute sample index of a stream (48 kHz).
pub type SampleIndex = u64;

/// Relative ridge of the LS equaliser (LS FFE study: 1e-4..1e-3).
pub const FFE_RIDGE_REL: f64 = 3e-4;

/// LDPC iteration cap.
pub const LDPC_MAX_ITER: usize = 50;

/// Longest run of known symbols giving one phase/level observation.
pub const GROUP_MAX: usize = 16;

/// Phase process noise: white phase acceleration (rad^2 / s^3).
pub const PHASE_Q_PER_S3: f64 = 10.0;

/// Initial phase-rate uncertainty: the FM family's CFO deadband (Hz,
/// spec section 8).
pub const CFO_DEADBAND_HZ: f64 = 1.5;

/// Level process noise: white level acceleration (1 / s^3, level 1 =
/// the gain fitted on the known symbols).
pub const LEVEL_Q_PER_S3: f64 = 1e-2;

/// Fewest symbols on a ring for its own gain and variance; sparser rings
/// keep gain 1 and the known-symbol variance.
pub const RING_MIN_SYMBOLS: usize = 16;

/// T/2 taps of the equaliser (LS FFE study, results/ls_ffe): 17 at
/// 1500 Bd, 25 for 64APSK (needed on 2 hops) and the slower profiles.
pub fn ffe_taps(profile: &Profile) -> usize {
    if profile.symbol_rate == 1500 && profile.constellation != ConstellationType::Apsk64 {
        17
    } else {
        25
    }
}

/// Hint carried from the previous window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prior {
    pub sfo_ppm: f64,
}

/// What a decoded codeword is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CwKind {
    /// DATA codeword `index` of the SF (META excluded); `esi` is known when
    /// the CTRL of the SF decoded.
    Data {
        index: u16,
        esi: Option<u32>,
    },
    Meta,
}

/// Channel-LLR statistics of one codeword.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LlrStats {
    /// Mean |LLR| over the 2304 coded bits fed to the decoder.
    pub mean_abs: f32,
    /// Share of coded bits whose channel hard decision differs from the
    /// decoded codeword (pre-FEC bit error rate).
    pub raw_ber: f32,
}

/// One codeword that passed LDPC.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedCw {
    pub kind: CwKind,
    /// Descrambled payload (k_bytes for DATA, META_BYTES for META).
    pub bytes: Vec<u8>,
    pub llr_stats: LlrStats,
}

/// One superframe of the window.
#[derive(Clone, Debug)]
pub struct SfResult {
    pub profile: &'static Profile,
    /// Absolute sample position of the centre of CTRL sync symbol 0.
    pub start: f64,
    pub sfo_ppm: f64,
    /// The SF span leaves the window: nothing was decoded.
    pub partial: bool,
    pub ctrl: Option<CtrlPayload>,
    /// The SF carries META (from CTRL, or from a META slot that decoded).
    pub has_meta: bool,
    pub cws: Vec<DecodedCw>,
    /// Codewords that did not decode.
    pub failed: Vec<CwKind>,
    /// Es/N0 estimate (dB): data Es over the noise variance measured on the
    /// known symbols after equalisation and phase correction. NaN if partial.
    pub snr_est_db: f64,
    /// EVM of the codeword symbols (dB) against the re-encoded decoded
    /// codewords, or against hard decisions when none decoded. NaN if
    /// partial.
    pub evm_db: f64,
}

/// Wall-clock time spent per stage, summed over the SFs of the window.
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
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowDiagnostics {
    /// Detections returned by the acquisition.
    pub detections: usize,
    /// SFs reported partial.
    pub partial: usize,
    /// SFs that ran the decision-aided pass.
    pub refined: usize,
    /// Codewords that failed the first pass and decoded in the
    /// decision-aided pass.
    pub recovered: usize,
    pub times: StageTimes,
}

#[derive(Clone, Debug, Default)]
pub struct WindowResult {
    pub sfs: Vec<SfResult>,
    pub diagnostics: WindowDiagnostics,
}

/// Decode one window with the shared all-profile decoder.
pub fn decode_window(samples: &[f32], t0: SampleIndex, prior: Option<Prior>) -> WindowResult {
    static DECODER: OnceLock<WindowDecoder> = OnceLock::new();
    DECODER
        .get_or_init(|| WindowDecoder::new(&PROFILES))
        .decode(samples, t0, prior)
}

/// Decoding resources of one codeword kind.
struct CwRx {
    constellation: Constellation,
    deint: Vec<usize>,
    ldpc: LdpcDecoder,
    encoder: CwEncoder,
}

impl CwRx {
    fn new(ct: ConstellationType, rate: LdpcRate, encoder: CwEncoder) -> Self {
        Self {
            constellation: constellation_of(ct),
            deint: deinterleave_table(padded_cw_bits(LDPC_N, ct), ct),
            ldpc: LdpcDecoder::new(rate, LDPC_MAX_ITER),
            encoder,
        }
    }
}

/// Precomputed per-profile data.
struct ProfileRx {
    profile: &'static Profile,
    rrc: Vec<f64>,
    data: CwRx,
    map: SymbolMap,
    map_meta: SymbolMap,
    sync: Vec<Complex64>,
    pilots: Vec<Complex64>,
    phase: TrackParams,
    level: TrackParams,
}

impl ProfileRx {
    fn new(profile: &'static Profile) -> Self {
        let map_meta = superframe_map(profile, true);
        let rs = profile.symbol_rate as f64;
        let rate_sd = 2.0 * std::f64::consts::PI * CFO_DEADBAND_HZ / rs;
        Self {
            profile,
            rrc: rrc_taps(profile.beta, RRC_SPAN_SYM, profile.sps),
            data: CwRx::new(
                profile.constellation,
                profile.ldpc_rate,
                CwEncoder::data(profile),
            ),
            map: superframe_map(profile, false),
            pilots: pilot_sequence(profile, map_meta.n_pilots()),
            map_meta,
            sync: ctrl_sync(profile),
            phase: TrackParams {
                q: PHASE_Q_PER_S3 / rs.powi(3),
                var_value0: 1.0,
                var_rate0: rate_sd * rate_sd,
            },
            level: TrackParams {
                q: LEVEL_Q_PER_S3 / rs.powi(3),
                var_value0: 0.25,
                var_rate0: (0.1 / rs).powi(2),
            },
        }
    }

    /// (position, value) of the CTRL sync and pilot symbols of `map`.
    fn known(&self, map: &SymbolMap) -> Vec<(isize, Complex64)> {
        map.kinds
            .iter()
            .enumerate()
            .filter_map(|(n, k)| match *k {
                SymbolKind::CtrlSync(i) => Some((n as isize, self.sync[i as usize])),
                SymbolKind::Pilot(k) => Some((n as isize, self.pilots[k as usize])),
                _ => None,
            })
            .collect()
    }
}

/// The window decoder: immutable precomputed tables only.
pub struct WindowDecoder {
    acquirer: Acquirer,
    profiles: Vec<ProfileRx>,
    meta: CwRx,
}

/// The SF resampled at T/2: `z[origin + 2 n]` is the centre of symbol `n`.
struct SfSamples {
    z: Vec<Complex64>,
    origin: usize,
}

/// Equaliser, gain, phase and level of one SF.
struct Equalised {
    ffe: LsFfe,
    gain: Complex64,
    phase: Track,
    level: Track,
    /// Noise variance on the known symbols after all corrections.
    sigma2: f64,
}

impl Equalised {
    fn symbol(&self, s: &SfSamples, n: usize) -> Complex64 {
        let t = n as f64;
        let y = self.ffe.output(&s.z, s.origin, n as isize) / self.gain;
        y * Complex64::from_polar(1.0 / self.level.at(t).max(1e-3), -self.phase.at(t))
    }

    fn symbols(&self, s: &SfSamples, positions: &[usize]) -> Vec<Complex64> {
        positions.iter().map(|&n| self.symbol(s, n)).collect()
    }
}

/// Per-ring gain and noise model of one codeword kind in one SF.
struct RingModel {
    /// Constellation with every ring scaled by its gain.
    constellation: Constellation,
    sigma2: Vec<f64>,
}

impl RingModel {
    /// Hard decisions on `y` against `c`: ring gain `sum Re(y s*) / sum
    /// |s|^2` and residual variance per ring.
    fn estimate(c: &Constellation, y: &[Complex64], sigma2_known: f64) -> Self {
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
}

/// Result of one codeword decode attempt.
struct CwAttempt {
    payload: Option<Vec<u8>>,
    stats: LlrStats,
}

fn pack_bits(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| c.iter().fold(0u8, |acc, &b| (acc << 1) | (b & 1)))
        .collect()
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

impl Default for WindowDecoder {
    fn default() -> Self {
        Self::new(&PROFILES)
    }
}

impl WindowDecoder {
    /// Decoder for `profiles` (any subset of [`PROFILES`]).
    pub fn new(profiles: &[Profile]) -> Self {
        Self {
            acquirer: Acquirer::new(profiles),
            profiles: profiles
                .iter()
                .map(|p| ProfileRx::new(Profile::by_index(p.index).expect("profile index")))
                .collect(),
            meta: CwRx::new(ConstellationType::Qpsk, LdpcRate::R1_2, CwEncoder::meta()),
        }
    }

    /// Every superframe of `samples` (window sample 0 = stream sample
    /// `t0`), sorted by start.
    pub fn decode(&self, samples: &[f32], t0: SampleIndex, prior: Option<Prior>) -> WindowResult {
        let mut diag = WindowDiagnostics::default();
        let t = Instant::now();
        let dets = self
            .acquirer
            .acquire_with_prior(samples, prior.map(|p| p.sfo_ppm));
        diag.times.acquire = t.elapsed();
        diag.detections = dets.len();
        let mut sfs = Vec::with_capacity(dets.len());
        for det in &dets {
            if let Some(mut sf) = self.decode_sf(samples, det, &mut diag) {
                sf.start += t0 as f64;
                diag.partial += usize::from(sf.partial);
                sfs.push(sf);
            }
        }
        WindowResult {
            sfs,
            diagnostics: diag,
        }
    }

    fn profile_rx(&self, index: u8) -> Option<&ProfileRx> {
        self.profiles.iter().find(|p| p.profile.index == index)
    }

    /// Margin (symbols) on each side of the SF: FFE half-span + 2.
    fn margin(p: &Profile) -> usize {
        ffe_taps(p) / 4 + 2
    }

    /// The samples SF symbols `0..len` need (FFE and RRC margins included)
    /// lie inside the window.
    fn fits(samples: &[f32], det: &Detection, len: usize) -> bool {
        let p = det.profile();
        let t = det.symbol_period();
        let m = (Self::margin(p) + RRC_SPAN_SYM / 2) as f64;
        let first = det.start - m * t;
        let last = det.start + (len as f64 - 1.0 + m) * t;
        first >= 0.0 && last.ceil() < samples.len() as f64
    }

    /// Front end: downmix, matched filter, Farrow T/2 sampling of symbols
    /// `-margin .. len + margin`.
    fn resample(&self, pr: &ProfileRx, samples: &[f32], det: &Detection, len: usize) -> SfSamples {
        let p = pr.profile;
        let t = det.symbol_period();
        let m = Self::margin(p);
        let reach = (m + RRC_SPAN_SYM / 2 + 2) as f64 * t;
        let a = (det.start - reach).floor().max(0.0) as usize;
        let b = ((det.start + len as f64 * t + reach).ceil() as usize).min(samples.len());
        let fc = p.centre_hz / (1.0 + det.sfo_ppm * 1e-6);
        let mf = matched_filter(&downmix(&samples[a..b], fc), &pr.rrc);
        let pos0 = det.start - m as f64 * t - a as f64;
        let z = (0..2 * (len + 2 * m))
            .map(|i| interp_complex(&mf, pos0 + i as f64 * t / 2.0))
            .collect();
        SfSamples { z, origin: 2 * m }
    }

    /// FFE, gain, phase and level from `known` (sorted by position).
    fn equalise(
        &self,
        pr: &ProfileRx,
        s: &SfSamples,
        known: &[(isize, Complex64)],
        times: &mut StageTimes,
    ) -> Option<Equalised> {
        let t = Instant::now();
        let taps = ffe_taps(pr.profile);
        let ffe = train_ls(&s.z, s.origin, known, taps, FFE_RIDGE_REL)?;
        let idx: Vec<isize> = known.iter().map(|k| k.0).collect();
        let y = ffe.apply(&s.z, s.origin, &idx);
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
        let phase = smooth_phase(&obs_p, &pr.phase);
        let level = smooth_level(&obs_l, &pr.level);
        let mut eq = Equalised {
            ffe,
            gain,
            phase,
            level,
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

    /// Hard-decision CTRL decode on the equalised payload symbols.
    fn decode_ctrl(pr: &ProfileRx, s: &SfSamples, eq: &Equalised) -> Option<CtrlPayload> {
        let r = pr.profile.r_out();
        let y: Vec<Complex64> = (CTRL_SYNC_SYMS..CTRL_SYMS)
            .map(|n| eq.symbol(s, n) / r)
            .collect();
        let q = qpsk_gray();
        CtrlPayload::from_coded_bits(&q.symbols_to_bits(&q.slice_nearest(&y)))
            .ok()
            .map(|(c, _)| c)
    }

    /// Soft demod, deinterleave, LDPC, descramble one codeword.
    fn decode_cw(
        cw: &CwRx,
        model: &RingModel,
        y: &[Complex64],
        times: &mut StageTimes,
    ) -> CwAttempt {
        let t = Instant::now();
        let llr = llr_maxlog_per_ring(y, &model.constellation, &model.sigma2);
        let llr = apply_permutation_f32(&llr, &cw.deint);
        let llr = &llr[..LDPC_N];
        let mean_abs = llr.iter().map(|l| l.abs()).sum::<f32>() / LDPC_N as f32;
        times.demod += t.elapsed();
        let t = Instant::now();
        let out = cw.ldpc.decode_full(llr);
        times.ldpc += t.elapsed();
        let flips = llr
            .iter()
            .zip(&out.posterior)
            .filter(|(a, b)| (**a < 0.0) != (**b < 0.0))
            .count();
        CwAttempt {
            payload: out
                .converged
                .then(|| descramble(&pack_bits(&out.info_bits))),
            stats: LlrStats {
                mean_abs,
                raw_ber: flips as f32 / LDPC_N as f32,
            },
        }
    }

    fn decode_sf(
        &self,
        samples: &[f32],
        det: &Detection,
        diag: &mut WindowDiagnostics,
    ) -> Option<SfResult> {
        let pr = self.profile_rx(det.profile_index)?;
        let p = pr.profile;
        let partial = |ctrl: Option<CtrlPayload>, has_meta: bool| SfResult {
            profile: p,
            start: det.start,
            sfo_ppm: det.sfo_ppm,
            partial: true,
            ctrl,
            has_meta,
            cws: Vec::new(),
            failed: Vec::new(),
            snr_est_db: f64::NAN,
            evm_db: f64::NAN,
        };
        let meta_known = det.ctrl.map(|c| c.has_flag(FLAG_META));
        if !det.template_inside || !Self::fits(samples, det, p.l_sf()) {
            return Some(partial(det.ctrl, meta_known.unwrap_or(false)));
        }
        let t = Instant::now();
        let len = if Self::fits(samples, det, p.l_sf_meta()) {
            p.l_sf_meta()
        } else {
            p.l_sf()
        };
        let s = self.resample(pr, samples, det, len);
        diag.times.resample += t.elapsed();

        // Pass A: known symbols common to both grids.
        let eq_a = self.equalise(pr, &s, &pr.known(&pr.map), &mut diag.times)?;
        let ctrl = Self::decode_ctrl(pr, &s, &eq_a).or(det.ctrl);
        if ctrl.is_some_and(|c| c.profile_index != p.index) {
            return None;
        }
        let mut result = SfResult {
            profile: p,
            start: det.start,
            sfo_ppm: det.sfo_ppm,
            partial: false,
            ctrl,
            has_meta: false,
            cws: Vec::new(),
            failed: Vec::new(),
            snr_est_db: 10.0 * (1.0 / eq_a.sigma2).log10(),
            evm_db: f64::NAN,
        };
        if ctrl.is_some_and(|c| c.has_flag(FLAG_EOT)) {
            return Some(result);
        }

        // Grid: from CTRL, else try the META slot.
        let meta_pos = pr.map_meta.meta_positions();
        let mut meta_first: Option<CwAttempt> = None;
        let has_meta = match ctrl {
            Some(c) => c.has_flag(FLAG_META),
            None if len == p.l_sf_meta() => {
                let y = eq_a.symbols(&s, &meta_pos);
                let model = RingModel::estimate(&self.meta.constellation, &y, eq_a.sigma2);
                let a = Self::decode_cw(&self.meta, &model, &y, &mut diag.times);
                let ok = a.payload.is_some();
                meta_first = ok.then_some(a);
                ok
            }
            None => false,
        };
        result.has_meta = has_meta;
        let map = if has_meta { &pr.map_meta } else { &pr.map };
        if !Self::fits(samples, det, map.len()) {
            return Some(partial(ctrl, has_meta));
        }
        let known = pr.known(map);
        let eq = if has_meta {
            self.equalise(pr, &s, &known, &mut diag.times)?
        } else {
            eq_a
        };
        result.snr_est_db = 10.0 * (1.0 / eq.sigma2).log10();

        // Codeword slots: (kind, positions, resources).
        let mut slots: Vec<(CwKind, Vec<usize>, &CwRx)> = Vec::new();
        if has_meta {
            slots.push((CwKind::Meta, meta_pos, &self.meta));
        }
        for j in 0..p.n_cw() as u16 {
            let esi = ctrl.map(|c| c.base_esi + j as u32);
            slots.push((
                CwKind::Data { index: j, esi },
                map.data_positions(j),
                &pr.data,
            ));
        }

        let mut attempts: Vec<Option<CwAttempt>> = Vec::with_capacity(slots.len());
        let mut ys: Vec<Vec<Complex64>> = Vec::with_capacity(slots.len());
        self.decode_slots(
            &slots,
            &eq,
            &s,
            &mut meta_first,
            &mut attempts,
            &mut ys,
            diag,
        );

        // Decision-aided pass.
        let n_ok = attempts
            .iter()
            .filter(|a| a.as_ref().is_some_and(|a| a.payload.is_some()))
            .count();
        if n_ok > 0 && n_ok < slots.len() {
            let mut known2 = known.clone();
            if let Some(c) = ctrl {
                known2.extend(
                    c.payload_symbols(p)
                        .into_iter()
                        .enumerate()
                        .map(|(i, v)| ((CTRL_SYNC_SYMS + i) as isize, v)),
                );
            }
            for ((_, pos, cw), a) in slots.iter().zip(&attempts) {
                if let Some(bytes) = a.as_ref().and_then(|a| a.payload.as_ref()) {
                    let syms = cw.encoder.encode(bytes);
                    known2.extend(pos.iter().map(|&n| n as isize).zip(syms));
                }
            }
            known2.sort_by_key(|k| k.0);
            if let Some(eq2) = self.equalise(pr, &s, &known2, &mut diag.times) {
                diag.refined += 1;
                let mut retry: Vec<Option<CwAttempt>> = Vec::with_capacity(slots.len());
                let mut ys2 = Vec::with_capacity(slots.len());
                self.decode_slots(&slots, &eq2, &s, &mut None, &mut retry, &mut ys2, diag);
                for (i, r) in retry.into_iter().enumerate() {
                    let first_ok = attempts[i].as_ref().is_some_and(|a| a.payload.is_some());
                    if !first_ok && r.as_ref().is_some_and(|a| a.payload.is_some()) {
                        diag.recovered += 1;
                        attempts[i] = r;
                        ys[i] = std::mem::take(&mut ys2[i]);
                    }
                }
            }
        }

        // Results and EVM.
        let (mut se, mut es) = (0.0, 0.0);
        let any_ok = attempts
            .iter()
            .any(|a| a.as_ref().is_some_and(|a| a.payload.is_some()));
        for (((kind, _, cw), a), y) in slots.iter().zip(attempts).zip(&ys) {
            let a = a.expect("every slot attempted");
            match a.payload {
                Some(bytes) => {
                    let refs = cw.encoder.encode(&bytes);
                    for (yi, s) in y.iter().zip(&refs) {
                        se += (yi - s).norm_sqr();
                        es += s.norm_sqr();
                    }
                    result.cws.push(DecodedCw {
                        kind: *kind,
                        bytes,
                        llr_stats: a.stats,
                    });
                }
                None => {
                    if !any_ok {
                        for yi in y {
                            let s = cw.constellation.hard_decision(*yi);
                            se += (yi - s).norm_sqr();
                            es += s.norm_sqr();
                        }
                    }
                    result.failed.push(*kind);
                }
            }
        }
        result.evm_db = 10.0 * (se / es.max(1e-30)).log10();
        Some(result)
    }

    /// Equalise and decode every slot with `eq`; a META attempt already made
    /// on the same grid (`meta_first`) is reused.
    fn decode_slots(
        &self,
        slots: &[(CwKind, Vec<usize>, &CwRx)],
        eq: &Equalised,
        s: &SfSamples,
        meta_first: &mut Option<CwAttempt>,
        attempts: &mut Vec<Option<CwAttempt>>,
        ys: &mut Vec<Vec<Complex64>>,
        diag: &mut WindowDiagnostics,
    ) {
        let t = Instant::now();
        for (_, pos, _) in slots {
            ys.push(eq.symbols(s, pos));
        }
        diag.times.ffe += t.elapsed();
        let t = Instant::now();
        // One ring model per codeword kind, over all its symbols of the SF.
        let data_y: Vec<Complex64> = slots
            .iter()
            .zip(ys.iter())
            .filter(|(sl, _)| sl.0 != CwKind::Meta)
            .flat_map(|(_, y)| y.iter().copied())
            .collect();
        let data_model = slots
            .iter()
            .find(|sl| sl.0 != CwKind::Meta)
            .map(|sl| RingModel::estimate(&sl.2.constellation, &data_y, eq.sigma2));
        diag.times.demod += t.elapsed();
        for ((kind, _, cw), y) in slots.iter().zip(ys.iter()) {
            let a = if *kind == CwKind::Meta {
                match meta_first.take() {
                    Some(a) => a,
                    None => {
                        let model = RingModel::estimate(&cw.constellation, y, eq.sigma2);
                        Self::decode_cw(cw, &model, y, &mut diag.times)
                    }
                }
            } else {
                let model = data_model.as_ref().expect("data model");
                Self::decode_cw(cw, model, y, &mut diag.times)
            };
            attempts.push(Some(a));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(ffe_taps(&PROFILES[3]), 17);
        assert_eq!(ffe_taps(&PROFILES[7]), 25);
        assert_eq!(ffe_taps(&PROFILES[0]), 25);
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

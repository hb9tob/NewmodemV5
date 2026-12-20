//! Stateless window decoder (spec sections 4-8): every superframe of a raw
//! 48 kHz window, from acquisition to descrambled codeword payloads.
//!
//! Per SF found by [`Acquirer`]:
//! 1. Front end. The SF span is downmixed at the received carrier
//!    `fc / (1 + e) + cfo` (the acquisition's SFO and CFO),
//!    matched-filtered (RRC) and sampled by the Farrow interpolator at
//!    exactly 2 samples per symbol on the SF grid
//!    `start + n T`, `T = sps (1 + e)` from the acquisition timing and SFO.
//! 2. Carrier track. The known symbols read on the matched-filter output
//!    at the symbol instants give one phase observation per group, plus
//!    one per [`BLIND_GROUP`] CTRL payload symbols while the CTRL is not
//!    known (QPSK 4th power, modulo pi/2: the 96 payload symbols carry no
//!    pilot); Kalman-RTS smoothed, the T/2 samples are derotated by it, so
//!    the equaliser is trained on a carrier that does not wander (drift,
//!    phase noise).
//! 3. Equaliser. T/2 FFE trained by regularised LS on the known symbols of
//!    the SF (CTRL sync + pilots, `v5-dsp::ffe::train_ls`), then one
//!    complex gain on the same symbols.
//! 4. Phase and level. Every run of consecutive known symbols (chunks of at
//!    most [`GROUP_MAX`]) gives one phase and one level observation (and
//!    the CTRL payload groups as in step 2); a Kalman-RTS smoother
//!    (`v5-dsp::phase_smoother`, process noise and phase random walk from
//!    the family's carrier policy) over the SF turns them into a phase and
//!    a level per symbol, removed from every symbol.
//! 5. CTRL. Hard QPSK decisions on the 96 payload symbols, Golay + CRC
//!    (falling back to the acquisition's own CTRL decode). The CTRL sets
//!    the grid (META or not) and the ESIs. Without CTRL the META slot is
//!    tried as a META codeword: if it decodes, the SF carries META. DATA
//!    codewords of an SF without CTRL get `esi = None`; the layer above
//!    keeps them only if a CTRL of the same burst fixes the grid.
//! 6. Codewords. Per ring of the constellation, a gain and a noise variance
//!    from hard decisions on the codeword symbols of the SF; max-log LLRs
//!    with per-ring variances, deinterleave, LDPC, descramble. META is
//!    QPSK + LDPC 1/2.
//! 7. Decision-aided passes. While some codewords fail, the decoded ones
//!    (re-encoded), the CTRL payload when it decoded, and the symbols of
//!    the failed ones whose coded bits are all reliable after LDPC
//!    (posterior |LLR| >= [`RELIABLE_LLR`]) join the known symbols; carrier
//!    track, FFE, phase and ring model are re-estimated and the failed
//!    codewords tried again, at most [`DA_PASSES_MAX`] times, until a pass
//!    recovers nothing.
//! 8. Per-SF figures: [`SfResult::cfo_hz`], the phase residual RMS and the
//!    MER per ring of the data constellation, from the last equalisation.
//! 9. Scope. For display, every demodulated SF reports [`SfScope`]: at most
//!    [`SCOPE_SYMBOLS`] of its equalised DATA symbols and its phase
//!    estimate (observations and smoothed track) from the last
//!    equalisation.
//!
//! An SF whose span (plus the FFE and RRC margins) leaves the window is
//! reported with `partial = true` and no codeword: it is never decoded from
//! zeros.
//!
//! [`WindowDecoder::decode_at`] decodes one superframe of a burst the caller
//! follows, at its predicted place ([`SfSearch`]), by the same steps.
//!
//! No state survives a call. The caller may pass hints from earlier
//! windows (CLAUDE.md rule 5), none of them a commitment:
//! - [`Prior`]: an SFO that seeds the acquisition's timing refinement when
//!   it agrees with the detection's own coarse SFO, and SF starts predicted
//!   from decoded CTRLs, near which the acquisition accepts a weaker peak
//!   (the family's `prior_k`, [`CarrierPolicy`](crate::family::CarrierPolicy)),
//!   and the CFO of the last superframe decoded, around which the search
//!   runs first (carrier not tied to the clock); every check still runs.
//! - [`KnownSf`]: codewords of an SF already decoded (the session store's
//!   content). Their LDPC work is not redone: they count as decoded
//!   symbols for the decision-aided pass, are reported in
//!   [`SfResult::skipped`], and an SF whose codewords are all known is not
//!   demodulated at all. An SF matches when the profile agrees and the
//!   starts differ by less than a quarter symbol.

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
use v5_dsp::profile_types::{ConstellationType, LdpcRate};
use v5_dsp::rrc::rrc_taps;
use v5_dsp::scrambler::descramble;
use v5_dsp::soft_demod::llr_maxlog_per_ring;
use v5_dsp::types::Complex64;

use crate::codeword::CwEncoder;
use crate::ctrl::{CtrlPayload, FLAG_EOT, FLAG_META};
use crate::family::family;
use crate::pn::{ctrl_sync, pilot_sequence};
use crate::profile::{constellation_of, Profile, CTRL_SYMS, CTRL_SYNC_SYMS, LDPC_N, RRC_SPAN_SYM};
use crate::rx::acquire::{Acquirer, Detection, ExpectedStart};
use crate::rx::track::SfSearch;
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
/// Decision-aided passes at most per SF (each one re-equalises on every
/// codeword decoded so far and retries the others; the loop stops at the
/// first pass that recovers nothing).
pub const DA_PASSES_MAX: usize = 4;
/// Posterior |LLR| above which every coded bit of a symbol of a failed
/// codeword must lie for the symbol to join the decision-aided pass.
pub const RELIABLE_LLR: f32 = 4.0;
/// CTRL payload symbols per phase observation without references.
pub const BLIND_GROUP: usize = 4;

/// Level process noise: white level acceleration (1 / s^3, level 1 =
/// the gain fitted on the known symbols).
pub const LEVEL_Q_PER_S3: f64 = 1e-2;

/// Fewest symbols on a ring for its own gain and variance; sparser rings
/// keep gain 1 and the known-symbol variance.
pub const RING_MIN_SYMBOLS: usize = 16;

/// Most DATA symbols of an SF in its [`SfScope`] (evenly spread).
pub const SCOPE_SYMBOLS: usize = 512;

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

/// Hints carried from earlier windows (see the module docs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prior {
    /// SFO of recent superframes (ppm).
    pub sfo_ppm: Option<f64>,
    /// CFO of the last superframe decoded (Hz, as [`SfResult::cfo_hz`]).
    pub cfo_hz: Option<f64>,
    /// Search the carrier only near the expected audio centre (the
    /// policy's `cfo_near_hz`), and around `cfo_hz`.
    pub near_only: bool,
    /// Predicted SF starts (absolute sample of the centre of CTRL sync
    /// symbol 0).
    pub expected: Vec<ExpectedSf>,
}

/// A superframe start predicted from a decoded CTRL.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExpectedSf {
    pub profile_index: u8,
    /// Absolute sample position.
    pub start: f64,
}

/// Codeword slot of a superframe, independent of its ESI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CwSlot {
    Meta,
    Data(u16),
}

/// A superframe some codewords of which earlier windows decoded.
#[derive(Clone, Debug, PartialEq)]
pub struct KnownSf {
    pub profile_index: u8,
    /// Absolute sample position of the centre of CTRL sync symbol 0.
    pub start: f64,
    /// Grid of the SF as decoded earlier.
    pub has_meta: bool,
    /// Decoded payloads (descrambled, as in [`DecodedCw::bytes`]).
    pub cws: Vec<(CwSlot, Vec<u8>)>,
}

impl KnownSf {
    fn payload(&self, slot: CwSlot) -> Option<&[u8]> {
        self.cws
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, b)| b.as_slice())
    }

    /// Every codeword slot of the SF is known.
    fn complete(&self, p: &Profile) -> bool {
        let meta_ok = !self.has_meta || self.payload(CwSlot::Meta).is_some();
        meta_ok && (0..p.n_cw() as u16).all(|j| self.payload(CwSlot::Data(j)).is_some())
    }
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

impl CwKind {
    pub fn slot(&self) -> CwSlot {
        match *self {
            CwKind::Data { index, .. } => CwSlot::Data(index),
            CwKind::Meta => CwSlot::Meta,
        }
    }
}

/// Channel-LLR statistics of one codeword.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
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
    /// Carrier offset beyond the clock part (Hz), from the acquisition
    /// (spec section 8): the SF was downmixed at
    /// `centre_hz / (1 + sfo) + cfo_hz`. 0 for a family whose carrier is
    /// tied to the clock (FM).
    pub cfo_hz: f64,
    /// Rate of the carrier (Hz/s); `cfo_hz` is at the SF centre.
    pub drift_hz_per_s: f64,
    /// The SF span leaves the window: nothing was decoded.
    pub partial: bool,
    pub ctrl: Option<CtrlPayload>,
    /// The SF carries META (from CTRL, or from a META slot that decoded).
    pub has_meta: bool,
    pub cws: Vec<DecodedCw>,
    /// Codewords that did not decode.
    pub failed: Vec<CwKind>,
    /// Codewords given as known by the caller: not decoded again.
    pub skipped: Vec<CwKind>,
    /// Es/N0 estimate (dB): data Es over the noise variance measured on the
    /// known symbols after equalisation and phase correction. NaN if partial.
    pub snr_est_db: f64,
    /// EVM of the codeword symbols (dB) against the re-encoded decoded
    /// codewords, or against hard decisions when none decoded. NaN if
    /// partial.
    pub evm_db: f64,
    /// RMS (rad) of the phase observations around the smoothed phase track,
    /// last equalisation. NaN if not demodulated.
    pub phase_rms_rad: f64,
    /// MER per ring of the data constellation (dB, innermost ring first):
    /// ring power over the residual variance of its hard-decided symbols,
    /// last equalisation. Empty if not demodulated.
    pub ring_mer_db: Vec<f64>,
    /// Display data; `None` when the SF was not demodulated (partial, all
    /// codewords known, EOT).
    pub scope: Option<SfScope>,
}

/// Display data of one demodulated SF, from its last equalisation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SfScope {
    /// Equalised DATA symbols (re, im), at most [`SCOPE_SYMBOLS`] evenly
    /// spread over the SF, in constellation units.
    pub symbols: Vec<[f32; 2]>,
    /// Times (symbols from the SF start) of the phase observations.
    pub phase_t: Vec<f32>,
    /// Phase observation of each known-symbol group (rad), unwrapped to
    /// the nearest turn of the smoothed track.
    pub phase_obs: Vec<f32>,
    /// Kalman-RTS smoothed phase at `phase_t` (rad).
    pub phase_smooth: Vec<f32>,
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
    /// SFs whose codewords were all known: not demodulated.
    pub skipped_sfs: usize,
    /// Known codewords not decoded again (skipped SFs included).
    pub skipped_cws: usize,
    pub times: StageTimes,
}

#[derive(Clone, Debug, Default)]
pub struct WindowResult {
    pub sfs: Vec<SfResult>,
    pub diagnostics: WindowDiagnostics,
}

/// Decoding resources of one codeword kind.
struct CwRx {
    constellation: Constellation,
    deint: Vec<usize>,
    interleave: Vec<usize>,
    ldpc: LdpcDecoder,
    encoder: CwEncoder,
}

impl CwRx {
    fn new(ct: ConstellationType, rate: LdpcRate, encoder: CwEncoder) -> Self {
        Self {
            constellation: constellation_of(ct),
            deint: deinterleave_table(padded_cw_bits(LDPC_N, ct), ct),
            interleave: interleave_table(padded_cw_bits(LDPC_N, ct), ct),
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
        let rs = profile.symbol_rate();
        // Phase-rate prior and process noise: the family's carrier policy
        // (spec section 8).
        let carrier = family(profile.family).carrier;
        let rate_sd = 2.0 * std::f64::consts::PI * carrier.rate_sd_hz / rs;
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
    /// The SF samples derotated by the carrier track.
    z: SfSamples,
    ffe: LsFfe,
    gain: Complex64,
    phase: Track,
    level: Track,
    /// Phase observations the track was smoothed from.
    phase_obs: Vec<Observation>,
    /// Noise variance on the known symbols after all corrections.
    sigma2: f64,
}

impl Equalised {
    fn symbol(&self, n: usize) -> Complex64 {
        let t = n as f64;
        let y = self.ffe.output(&self.z.z, self.z.origin, n as isize) / self.gain;
        y * Complex64::from_polar(1.0 / self.level.at(t).max(1e-3), -self.phase.at(t))
    }

    fn symbols(&self, positions: &[usize]) -> Vec<Complex64> {
        positions.iter().map(|&n| self.symbol(n)).collect()
    }

    /// RMS of the phase observations around the smoothed track (rad).
    fn phase_rms(&self) -> f64 {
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

    /// Scope of the SF: `data` = positions of its DATA symbols.
    fn scope(&self, data: &[usize]) -> SfScope {
        let step = data.len().div_ceil(SCOPE_SYMBOLS).max(1);
        let symbols = data
            .iter()
            .step_by(step)
            .map(|&n| {
                let y = self.symbol(n);
                [y.re as f32, y.im as f32]
            })
            .collect();
        let smooth: Vec<f64> = self.phase_obs.iter().map(|o| self.phase.at(o.t)).collect();
        SfScope {
            symbols,
            phase_t: self.phase_obs.iter().map(|o| o.t as f32).collect(),
            phase_obs: self
                .phase_obs
                .iter()
                .zip(&smooth)
                .map(|(o, &m)| (m + o.phase_residual(m)) as f32)
                .collect(),
            phase_smooth: smooth.iter().map(|&m| m as f32).collect(),
        }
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

    /// MER per ring (dB): ring power over its residual variance.
    fn mer_db(&self) -> Vec<f64> {
        let (radii, _) = self.constellation.rings();
        radii
            .iter()
            .zip(&self.sigma2)
            .map(|(r, s2)| 10.0 * (r * r / s2).log10())
            .collect()
    }
}

/// Result of one codeword decode attempt.
struct CwAttempt {
    payload: Option<Vec<u8>>,
    /// Failed codeword: (index in the codeword, symbol) of the symbols
    /// whose every coded bit has a posterior |LLR| >= [`RELIABLE_LLR`].
    reliable: Vec<(usize, Complex64)>,
    stats: LlrStats,
}

fn pack_bits(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| c.iter().fold(0u8, |acc, &b| (acc << 1) | (b & 1)))
        .collect()
}

/// CTRL payload positions absent from `known` (sorted), in groups of
/// [`BLIND_GROUP`]: their QPSK carrier phase is observed without
/// references (spec section 8, phase), so the track crosses the 96 payload
/// symbols, which carry no pilot, before the CTRL is decoded.
fn blind_ctrl_groups(known: &[(isize, Complex64)]) -> Vec<Vec<isize>> {
    let free: Vec<isize> = (CTRL_SYNC_SYMS as isize..CTRL_SYMS as isize)
        .filter(|n| known.binary_search_by_key(n, |k| k.0).is_err())
        .collect();
    free.chunks(BLIND_GROUP).map(|c| c.to_vec()).collect()
}

/// Phase observation (modulo pi / 2) of the CTRL payload symbols `ys` at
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

impl WindowDecoder {
    /// Decoder for `profiles`: any subset of one channel family's table
    /// (see [`Acquirer::new`]); CTRL `profile_index` is resolved in that
    /// family.
    pub fn new(profiles: impl IntoIterator<Item = &'static Profile>) -> Self {
        let profiles: Vec<&'static Profile> = profiles.into_iter().collect();
        Self {
            acquirer: Acquirer::new(profiles.iter().copied()),
            profiles: profiles.into_iter().map(ProfileRx::new).collect(),
            meta: CwRx::new(ConstellationType::Qpsk, LdpcRate::R1_2, CwEncoder::meta()),
        }
    }

    /// The same decoder for a station whose receive audio is shifted by
    /// `shift_hz` (spec section 1, [`Acquirer::with_audio_shift`]). Carrier
    /// offsets ([`SfResult::cfo_hz`], priors) then include the shift.
    pub fn with_audio_shift(mut self, shift_hz: f64) -> Self {
        self.acquirer = self.acquirer.with_audio_shift(shift_hz);
        self
    }

    /// RX audio shift applied (Hz; 0 when the family searches no CFO).
    pub fn audio_shift_hz(&self) -> f64 {
        self.acquirer.audio_shift_hz()
    }

    /// Every superframe of `samples` (window sample 0 = stream sample
    /// `t0`), sorted by start; `prior` and `known` are hints (module docs).
    pub fn decode(
        &self,
        samples: &[f32],
        t0: SampleIndex,
        prior: &Prior,
        known: &[KnownSf],
    ) -> WindowResult {
        let mut diag = WindowDiagnostics::default();
        let t = Instant::now();
        let expected: Vec<ExpectedStart> = prior
            .expected
            .iter()
            .map(|e| ExpectedStart {
                profile_index: e.profile_index,
                start: e.start - t0 as f64,
            })
            .collect();
        let dets = self.acquirer.acquire_with_prior(
            samples,
            prior.sfo_ppm,
            prior.cfo_hz,
            prior.near_only,
            &expected,
        );
        diag.times.acquire = t.elapsed();
        diag.detections = dets.len();
        let mut sfs = Vec::with_capacity(dets.len());
        for det in &dets {
            let tq = det.symbol_period() / 4.0;
            let k = known.iter().find(|k| {
                k.profile_index == det.profile.index
                    && (k.start - (det.start + t0 as f64)).abs() < tq
            });
            if let Some(mut sf) = self.decode_sf(samples, det, k, &mut diag) {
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

    /// The superframe of a followed burst that `search` describes (window
    /// positions), decoded from `samples` (window sample 0 = stream sample
    /// `t0`): at most one result. `known`: its grid and the codewords
    /// already decoded.
    pub fn decode_at(
        &self,
        samples: &[f32],
        t0: SampleIndex,
        profile: &'static Profile,
        search: &SfSearch,
        known: Option<&KnownSf>,
    ) -> WindowResult {
        let mut diag = WindowDiagnostics::default();
        let t = Instant::now();
        let det = self.acquirer.locate(samples, profile.index, search);
        diag.times.acquire = t.elapsed();
        diag.detections = usize::from(det.is_some());
        let sfs: Vec<SfResult> = det
            .and_then(|d| self.decode_sf(samples, &d, known, &mut diag))
            .map(|sf| SfResult {
                start: sf.start + t0 as f64,
                ..sf
            })
            .into_iter()
            .collect();
        diag.partial = sfs.iter().filter(|s| s.partial).count();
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
        // Received carrier: the clock part and the CFO (spec section 8).
        let fc = p.centre_hz / (1.0 + det.sfo_ppm * 1e-6) + det.cfo_hz;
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
        let derot = Self::carrier_track(pr, s, known);
        let taps = ffe_taps(pr.profile);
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
        for g in blind_ctrl_groups(known) {
            let ys = ffe.apply(&derot.z, derot.origin, &g);
            let ys: Vec<Complex64> = ys.iter().map(|v| v / gain).collect();
            obs_p.extend(qpsk_observation(&g, &ys, sigma2_ffe));
        }
        obs_p.sort_by(|a, b| a.t.total_cmp(&b.t));
        let phase = smooth_phase(&obs_p, &pr.phase);
        let level = smooth_level(&obs_l, &pr.level);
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
    fn carrier_track(pr: &ProfileRx, s: &SfSamples, known: &[(isize, Complex64)]) -> SfSamples {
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
        for g in blind_ctrl_groups(known) {
            let ys: Vec<Complex64> = g.iter().filter_map(|&n| at(n)).collect();
            if ys.len() == g.len() {
                obs.extend(qpsk_observation(&g, &ys, sigma2));
            }
        }
        obs.sort_by(|a, b| a.t.total_cmp(&b.t));
        let track = smooth_phase(&obs, &pr.phase);
        SfSamples {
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

    /// Hard-decision CTRL decode on the equalised payload symbols.
    fn decode_ctrl(pr: &ProfileRx, eq: &Equalised) -> Option<CtrlPayload> {
        let r = pr.profile.r_out();
        let y: Vec<Complex64> = (CTRL_SYNC_SYMS..CTRL_SYMS)
            .map(|n| eq.symbol(n) / r)
            .collect();
        let q = qpsk_gray();
        CtrlPayload::from_coded_bits(&q.symbols_to_bits(&q.slice_nearest(&y)))
            .ok()
            .map(|(c, _)| c)
    }

    /// Symbols of a failed codeword whose coded bits are all reliable after
    /// LDPC (posterior |LLR| >= [`RELIABLE_LLR`]; the padding bits are 0).
    fn reliable_symbols(cw: &CwRx, posterior: &[f32]) -> Vec<(usize, Complex64)> {
        let mut llr = posterior.to_vec();
        llr.resize(cw.interleave.len(), f32::INFINITY);
        let llr = apply_permutation_f32(&llr, &cw.interleave);
        let bps = cw.constellation.bits_per_sym;
        llr.chunks_exact(bps)
            .enumerate()
            .filter(|(_, c)| c.iter().all(|l| l.abs() >= RELIABLE_LLR))
            .map(|(k, c)| {
                let bits: Vec<u8> = c.iter().map(|&l| u8::from(l < 0.0)).collect();
                (k, cw.constellation.map_bits(&bits)[0])
            })
            .collect()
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
        let reliable = if out.converged {
            Vec::new()
        } else {
            Self::reliable_symbols(cw, &out.posterior)
        };
        CwAttempt {
            payload: out
                .converged
                .then(|| descramble(&pack_bits(&out.info_bits))),
            reliable,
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
        prev: Option<&KnownSf>,
        diag: &mut WindowDiagnostics,
    ) -> Option<SfResult> {
        let pr = self.profile_rx(det.profile.index)?;
        let p = pr.profile;
        let partial = |ctrl: Option<CtrlPayload>, has_meta: bool| SfResult {
            profile: p,
            start: det.start,
            sfo_ppm: det.sfo_ppm,
            cfo_hz: det.cfo_hz,
            drift_hz_per_s: det.drift_hz_per_s,
            partial: true,
            ctrl,
            has_meta,
            cws: Vec::new(),
            failed: Vec::new(),
            skipped: Vec::new(),
            snr_est_db: f64::NAN,
            evm_db: f64::NAN,
            phase_rms_rad: f64::NAN,
            ring_mer_db: Vec::new(),
            scope: None,
        };
        let meta_known = det
            .ctrl
            .map(|c| c.has_flag(FLAG_META))
            .or(prev.map(|k| k.has_meta));
        if !det.template_inside || !Self::fits(samples, det, p.l_sf()) {
            return Some(partial(det.ctrl, meta_known.unwrap_or(false)));
        }
        // Every codeword already known: nothing to demodulate.
        if let Some(k) = prev.filter(|k| k.complete(p) && meta_known == Some(k.has_meta)) {
            let esi = |j: u16| det.ctrl.map(|c| c.base_esi + j as u32);
            let mut skipped: Vec<CwKind> = Vec::with_capacity(p.n_cw() + 1);
            if k.has_meta {
                skipped.push(CwKind::Meta);
            }
            skipped.extend((0..p.n_cw() as u16).map(|j| CwKind::Data {
                index: j,
                esi: esi(j),
            }));
            diag.skipped_sfs += 1;
            diag.skipped_cws += skipped.len();
            return Some(SfResult {
                partial: false,
                skipped,
                ..partial(det.ctrl, k.has_meta)
            });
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
        let ctrl = Self::decode_ctrl(pr, &eq_a).or(det.ctrl);
        if ctrl.is_some_and(|c| c.profile_index != p.index) {
            return None;
        }
        let mut result = SfResult {
            profile: p,
            start: det.start,
            sfo_ppm: det.sfo_ppm,
            cfo_hz: det.cfo_hz,
            drift_hz_per_s: det.drift_hz_per_s,
            partial: false,
            ctrl,
            has_meta: false,
            cws: Vec::new(),
            failed: Vec::new(),
            skipped: Vec::new(),
            snr_est_db: 10.0 * (1.0 / eq_a.sigma2).log10(),
            evm_db: f64::NAN,
            phase_rms_rad: eq_a.phase_rms(),
            ring_mer_db: Vec::new(),
            scope: None,
        };
        if ctrl.is_some_and(|c| c.has_flag(FLAG_EOT)) {
            return Some(result);
        }

        // Grid: from CTRL, else from an earlier window, else try the META
        // slot.
        let meta_pos = pr.map_meta.meta_positions();
        let mut meta_first: Option<CwAttempt> = None;
        let has_meta = match (ctrl, prev) {
            (Some(c), _) => c.has_flag(FLAG_META),
            (None, Some(k)) => k.has_meta,
            (None, None) if len == p.l_sf_meta() => {
                let y = eq_a.symbols(&meta_pos);
                let model = RingModel::estimate(&self.meta.constellation, &y, eq_a.sigma2);
                let a = Self::decode_cw(&self.meta, &model, &y, &mut diag.times);
                let ok = a.payload.is_some();
                meta_first = ok.then_some(a);
                ok
            }
            (None, None) => false,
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

        // Known codewords and a META attempt already made on this grid are
        // not decoded again.
        let is_known: Vec<bool> = slots
            .iter()
            .map(|sl| prev.is_some_and(|k| k.payload(sl.0.slot()).is_some()))
            .collect();
        let mut attempts: Vec<Option<CwAttempt>> = slots
            .iter()
            .map(|sl| {
                if sl.0 == CwKind::Meta && meta_first.is_some() {
                    return meta_first.take();
                }
                prev.and_then(|k| k.payload(sl.0.slot()))
                    .map(|b| CwAttempt {
                        payload: Some(b.to_vec()),
                        reliable: Vec::new(),
                        stats: LlrStats::default(),
                    })
            })
            .collect();
        let mut ys = self.decode_slots(&slots, &eq, &mut attempts, diag);
        let data_pos: Vec<usize> = slots
            .iter()
            .filter(|sl| sl.0 != CwKind::Meta)
            .flat_map(|sl| sl.1.iter().copied())
            .collect();
        result.scope = Some(eq.scope(&data_pos));
        result.phase_rms_rad = eq.phase_rms();

        // Decision-aided passes, while they recover codewords: the known
        // symbols plus the CTRL payload, every decoded codeword and the
        // reliable symbols of the failed ones (iterative synchronisation).
        let n_ok = |attempts: &[Option<CwAttempt>]| {
            attempts
                .iter()
                .filter(|a| a.as_ref().is_some_and(|a| a.payload.is_some()))
                .count()
        };
        for _ in 0..DA_PASSES_MAX {
            let before = n_ok(&attempts);
            if before == slots.len() {
                break;
            }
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
                let Some(a) = a.as_ref() else { continue };
                match &a.payload {
                    Some(bytes) => {
                        let syms = cw.encoder.encode(bytes);
                        known2.extend(pos.iter().map(|&n| n as isize).zip(syms));
                    }
                    None => known2.extend(a.reliable.iter().map(|&(k, v)| (pos[k] as isize, v))),
                }
            }
            if known2.len() == known.len() {
                break;
            }
            known2.sort_by_key(|k| k.0);
            let Some(eq2) = self.equalise(pr, &s, &known2, &mut diag.times) else {
                break;
            };
            diag.refined += 1;
            result.scope = Some(eq2.scope(&data_pos));
            result.phase_rms_rad = eq2.phase_rms();
            // Only the failed codewords are tried again; their new attempt
            // (decoded or with newer reliable symbols) replaces the old one.
            let mut retry: Vec<Option<CwAttempt>> = attempts
                .iter()
                .map(|a| {
                    a.as_ref()
                        .filter(|a| a.payload.is_some())
                        .map(|_| CwAttempt {
                            payload: None,
                            reliable: Vec::new(),
                            stats: LlrStats::default(),
                        })
                })
                .collect();
            let mut ys2 = self.decode_slots(&slots, &eq2, &mut retry, diag);
            for (i, r) in retry.into_iter().enumerate() {
                if attempts[i].as_ref().is_some_and(|a| a.payload.is_some()) {
                    continue;
                }
                if r.as_ref().is_some_and(|a| a.payload.is_some()) {
                    diag.recovered += 1;
                }
                attempts[i] = r;
                ys[i] = std::mem::take(&mut ys2[i]);
            }
            if n_ok(&attempts) == before {
                break;
            }
        }

        // Results and EVM.
        let (mut se, mut es) = (0.0, 0.0);
        let any_ok = attempts
            .iter()
            .any(|a| a.as_ref().is_some_and(|a| a.payload.is_some()));
        for ((((kind, _, cw), a), y), &k) in slots.iter().zip(attempts).zip(&ys).zip(&is_known) {
            let a = a.expect("every slot attempted");
            match a.payload {
                Some(bytes) => {
                    let refs = cw.encoder.encode(&bytes);
                    for (yi, s) in y.iter().zip(&refs) {
                        se += (yi - s).norm_sqr();
                        es += s.norm_sqr();
                    }
                    if k {
                        diag.skipped_cws += 1;
                        result.skipped.push(*kind);
                        continue;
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
        let data_y: Vec<Complex64> = slots
            .iter()
            .zip(&ys)
            .filter(|(sl, _)| sl.0 != CwKind::Meta)
            .flat_map(|(_, y)| y.iter().copied())
            .collect();
        result.ring_mer_db =
            RingModel::estimate(&pr.data.constellation, &data_y, eq.sigma2).mer_db();
        Some(result)
    }

    /// Equalise every slot with `eq` (the symbols are returned) and decode
    /// the slots whose attempt is still `None`.
    fn decode_slots(
        &self,
        slots: &[(CwKind, Vec<usize>, &CwRx)],
        eq: &Equalised,
        attempts: &mut [Option<CwAttempt>],
        diag: &mut WindowDiagnostics,
    ) -> Vec<Vec<Complex64>> {
        let t = Instant::now();
        let ys: Vec<Vec<Complex64>> = slots.iter().map(|(_, pos, _)| eq.symbols(pos)).collect();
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
        for (((kind, _, cw), y), a) in slots.iter().zip(ys.iter()).zip(attempts.iter_mut()) {
            if a.is_some() {
                continue;
            }
            *a = Some(if *kind == CwKind::Meta {
                let model = RingModel::estimate(&cw.constellation, y, eq.sigma2);
                Self::decode_cw(cw, &model, y, &mut diag.times)
            } else {
                let model = data_model.as_ref().expect("data model");
                Self::decode_cw(cw, model, y, &mut diag.times)
            });
        }
        ys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::family::FM_FAMILY;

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

//! Stateless window decoder (spec sections 4-8): every superframe of a raw
//! 48 kHz window, from acquisition to descrambled codeword payloads.
//!
//! Per SF found by [`Acquirer`] (steps 1-4, 6 and the symbol work of 7 are
//! in [`symbols`](super::symbols), shared with the short frames):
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
//!    most [`GROUP_MAX`](super::symbols::GROUP_MAX)) gives one phase and one level observation (and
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
//!    (posterior |LLR| >= [`RELIABLE_LLR`](super::symbols::RELIABLE_LLR)) join the known symbols; carrier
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
//! [`WindowDecoder::connected`] decodes the superframes of one size of a
//! connected burst ([`connected`](super::connected)) by the same steps. Its
//! CTRL is announced by the S frame ahead of the burst: its 96 payload
//! symbols are known symbols from the first pass.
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

use std::time::Instant;

use v5_dsp::constellation::qpsk_gray;
use v5_dsp::types::Complex64;

use crate::codeword::CwEncoder;
use crate::ctrl::{CtrlPayload, FLAG_EOT, FLAG_META};
use crate::pn::{ctrl_sync, pilot_sequence};
use crate::profile::{Profile, CTRL_SYMS, CTRL_SYNC_SYMS};
use crate::rx::acquire::{expected_tolerance, Acquirer, Detection, ExpectedStart};
use crate::rx::symbols::{
    CwAttempt, CwRx, Equalised, FrameGrid, LlrStats, RingModel, StageTimes, SymbolRx,
    SymbolSamples, DA_PASSES_MAX,
};
use crate::rx::track::SfSearch;
use crate::superframe::{connected_map, superframe_map, SymbolKind, SymbolMap};

/// Absolute sample index of a stream (48 kHz).
pub type SampleIndex = u64;

/// CTRL payload symbols per phase observation without references.
pub const BLIND_GROUP: usize = 4;

/// Most DATA symbols of an SF in its [`SfScope`] (evenly spread).
pub const SCOPE_SYMBOLS: usize = 512;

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

    /// Every codeword slot of the SF, of `n_cw` DATA codewords, is known.
    fn complete(&self, n_cw: u16) -> bool {
        let meta_ok = !self.has_meta || self.payload(CwSlot::Meta).is_some();
        meta_ok && (0..n_cw).all(|j| self.payload(CwSlot::Data(j)).is_some())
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

/// Precomputed per-profile data.
struct ProfileRx {
    profile: &'static Profile,
    rx: SymbolRx,
    data: CwRx,
    /// DATA codewords per superframe.
    n_cw: u16,
    map: SymbolMap,
    /// Grid with META; `None` for the connected superframes.
    map_meta: Option<SymbolMap>,
    sync: Vec<Complex64>,
    pilots: Vec<Complex64>,
}

impl ProfileRx {
    fn broadcast(profile: &'static Profile) -> Self {
        Self::new(
            profile,
            superframe_map(profile, false),
            Some(superframe_map(profile, true)),
        )
    }

    fn new(profile: &'static Profile, map: SymbolMap, map_meta: Option<SymbolMap>) -> Self {
        let n_pilots = map_meta.as_ref().unwrap_or(&map).n_pilots();
        Self {
            profile,
            rx: SymbolRx::new(profile),
            data: CwRx::new(CwEncoder::data(profile)),
            n_cw: map.n_data_cws() as u16,
            map,
            pilots: pilot_sequence(profile, n_pilots),
            map_meta,
            sync: ctrl_sync(profile),
        }
    }

    /// (position, value) of the CTRL sync and pilot symbols of `map`, and
    /// of the CTRL payload symbols when `ctrl` is known beforehand.
    fn known(&self, map: &SymbolMap, ctrl: Option<&CtrlPayload>) -> Vec<(isize, Complex64)> {
        let payload = ctrl.map(|c| c.payload_symbols(self.profile));
        map.kinds
            .iter()
            .enumerate()
            .filter_map(|(n, k)| match *k {
                SymbolKind::CtrlSync(i) => Some((n as isize, self.sync[i as usize])),
                SymbolKind::Pilot(k) => Some((n as isize, self.pilots[k as usize])),
                SymbolKind::CtrlPayload(i) => payload.as_ref().map(|c| (n as isize, c[i as usize])),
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

impl Equalised {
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

impl WindowDecoder {
    /// Decoder for `profiles`: any subset of one channel family's table
    /// (see [`Acquirer::new`]); CTRL `profile_index` is resolved in that
    /// family.
    pub fn new(profiles: impl IntoIterator<Item = &'static Profile>) -> Self {
        let profiles: Vec<&'static Profile> = profiles.into_iter().collect();
        Self {
            acquirer: Acquirer::new(profiles.iter().copied()),
            profiles: profiles.into_iter().map(ProfileRx::broadcast).collect(),
            meta: CwRx::new(CwEncoder::meta()),
        }
    }

    /// Decoder of the connected superframes of `n_cw` codewords of
    /// `profile` ([`decode_announced`](Self::decode_announced)).
    pub fn connected(profile: &'static Profile, n_cw: u8) -> Self {
        Self {
            acquirer: Acquirer::connected(profile, n_cw),
            profiles: vec![ProfileRx::new(
                profile,
                connected_map(profile, n_cw as usize),
                None,
            )],
            meta: CwRx::new(CwEncoder::meta()),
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
            if let Some(mut sf) = self.decode_sf(samples, det, None, k, &mut diag) {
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
            .and_then(|d| self.decode_sf(samples, &d, None, known, &mut diag))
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

    /// Connected decoder: samples from the centre of symbol 0 of a
    /// superframe to the last one its decoding needs.
    pub(super) fn reach_samples(&self, sfo_ppm: f64) -> f64 {
        let pr = &self.profiles[0];
        let at = FrameGrid {
            start: 0.0,
            sfo_ppm,
            cfo_hz: 0.0,
        };
        // `fits` wants the sample after the span; one symbol covers the
        // timing found around the prediction.
        pr.rx.span(&at, pr.map.len()).1 + 2.0 + pr.profile.sps as f64
    }

    /// The superframe whose CTRL is `ctrl`, announced to start at `start`
    /// (window position) with the clock offset `sfo_ppm`. Where the known
    /// symbols are found within [`expected_tolerance`] of there, their own
    /// timing and clock offset are used, else the announced ones: the
    /// parity checks of the codewords decide. `None` when the CTRL read
    /// there is another one.
    pub(super) fn decode_announced(
        &self,
        samples: &[f32],
        start: f64,
        sfo_ppm: f64,
        ctrl: &CtrlPayload,
        known: Option<&KnownSf>,
        diag: &mut WindowDiagnostics,
    ) -> Option<SfResult> {
        let profile = self.profiles[0].profile;
        let t = Instant::now();
        let expected = [ExpectedStart {
            profile_index: ctrl.profile_index,
            start,
        }];
        let found = self
            .acquirer
            .acquire_with_prior(samples, Some(sfo_ppm), None, false, &expected)
            .into_iter()
            .filter(|d| (d.start - start).abs() <= expected_tolerance(profile))
            .min_by(|a, b| (a.start - start).abs().total_cmp(&(b.start - start).abs()));
        diag.detections += usize::from(found.is_some());
        let det = match found {
            Some(d) => d,
            None => self.acquirer.locate(
                samples,
                ctrl.profile_index,
                &SfSearch::Exact {
                    start,
                    sfo_ppm,
                    cfo_hz: 0.0,
                },
            )?,
        };
        diag.times.acquire += t.elapsed();
        if det.ctrl.is_some_and(|c| c != *ctrl) {
            return None;
        }
        let sf = self.decode_sf(samples, &det, Some(*ctrl), known, diag)?;
        diag.partial += usize::from(sf.partial);
        Some(sf)
    }

    fn profile_rx(&self, index: u8) -> Option<&ProfileRx> {
        self.profiles.iter().find(|p| p.profile.index == index)
    }

    /// Equaliser trained on `known`, the CTRL payload symbols absent from it
    /// observing the phase without references.
    fn equalise(
        pr: &ProfileRx,
        s: &SymbolSamples,
        known: &[(isize, Complex64)],
        times: &mut StageTimes,
    ) -> Option<Equalised> {
        pr.rx.equalise(s, known, &blind_ctrl_groups(known), times)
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

    /// Decode the superframe at `det`. `announced`: its CTRL, when known
    /// beforehand.
    fn decode_sf(
        &self,
        samples: &[f32],
        det: &Detection,
        announced: Option<CtrlPayload>,
        prev: Option<&KnownSf>,
        diag: &mut WindowDiagnostics,
    ) -> Option<SfResult> {
        let pr = self.profile_rx(det.profile.index)?;
        let p = pr.profile;
        let read = announced.or(det.ctrl);
        let grid = FrameGrid {
            start: det.start,
            sfo_ppm: det.sfo_ppm,
            cfo_hz: det.cfo_hz,
        };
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
        let meta_known = read
            .map(|c| c.has_flag(FLAG_META))
            .or(prev.map(|k| k.has_meta));
        if !det.template_inside || !pr.rx.fits(samples, &grid, pr.map.len()) {
            return Some(partial(read, meta_known.unwrap_or(false)));
        }
        // Every codeword already known: nothing to demodulate.
        if let Some(k) = prev.filter(|k| k.complete(pr.n_cw) && meta_known == Some(k.has_meta)) {
            let esi = |j: u16| read.map(|c| c.base_esi + j as u32);
            let mut skipped: Vec<CwKind> = Vec::with_capacity(pr.n_cw as usize + 1);
            if k.has_meta {
                skipped.push(CwKind::Meta);
            }
            skipped.extend((0..pr.n_cw).map(|j| CwKind::Data {
                index: j,
                esi: esi(j),
            }));
            diag.skipped_sfs += 1;
            diag.skipped_cws += skipped.len();
            return Some(SfResult {
                partial: false,
                skipped,
                ..partial(read, k.has_meta)
            });
        }
        let t = Instant::now();
        let with_meta = pr
            .map_meta
            .as_ref()
            .filter(|m| pr.rx.fits(samples, &grid, m.len()));
        let len = with_meta.unwrap_or(&pr.map).len();
        let s = pr.rx.resample(samples, &grid, len);
        diag.times.resample += t.elapsed();

        // Pass A: known symbols common to both grids.
        let eq_a = Self::equalise(
            pr,
            &s,
            &pr.known(&pr.map, announced.as_ref()),
            &mut diag.times,
        )?;
        let ctrl = announced
            .or_else(|| Self::decode_ctrl(pr, &eq_a))
            .or(det.ctrl);
        if ctrl.is_some_and(|c| !self.acquirer.accepts(p, &c)) {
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
        let meta_pos = pr
            .map_meta
            .as_ref()
            .map_or_else(Vec::new, SymbolMap::meta_positions);
        let mut meta_first: Option<CwAttempt> = None;
        let has_meta = match (ctrl, prev) {
            (Some(c), _) => c.has_flag(FLAG_META),
            (None, Some(k)) => k.has_meta,
            (None, None) if with_meta.is_some() => {
                let y = eq_a.symbols(&meta_pos);
                let model = RingModel::estimate(&self.meta.constellation, &y, eq_a.sigma2);
                let a = self.meta.decode(&model, &y, &mut diag.times);
                let ok = a.payload.is_some();
                meta_first = ok.then_some(a);
                ok
            }
            (None, None) => false,
        };
        result.has_meta = has_meta;
        let map = match &pr.map_meta {
            Some(m) if has_meta => m,
            _ => &pr.map,
        };
        if !pr.rx.fits(samples, &grid, map.len()) {
            return Some(partial(ctrl, has_meta));
        }
        let known = pr.known(map, announced.as_ref());
        let eq = if has_meta {
            Self::equalise(pr, &s, &known, &mut diag.times)?
        } else {
            eq_a
        };
        result.snr_est_db = 10.0 * (1.0 / eq.sigma2).log10();

        // Codeword slots: (kind, positions, resources).
        let mut slots: Vec<(CwKind, Vec<usize>, &CwRx)> = Vec::new();
        if has_meta {
            slots.push((CwKind::Meta, meta_pos, &self.meta));
        }
        for j in 0..pr.n_cw {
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
            if let Some(c) = ctrl.filter(|_| announced.is_none()) {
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
            let Some(eq2) = Self::equalise(pr, &s, &known2, &mut diag.times) else {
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
                cw.decode(&model, y, &mut diag.times)
            } else {
                let model = data_model.as_ref().expect("data model");
                cw.decode(model, y, &mut diag.times)
            });
        }
        ys
    }
}

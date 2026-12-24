//! Superframe acquisition (spec section 8): every SF start in a raw 48 kHz
//! window, with its profile, sub-sample timing, SFO and quality metrics.
//! Stateless: each window is analysed from scratch, nothing is kept
//! between calls ([`Acquirer`] only holds precomputed templates).
//!
//! 1. Templates. Per profile, the passband waveform of one SF without META
//!    carrying only its CTRL sync and pilot symbols (CTRL payload, data and
//!    padding = 0), shaped and upconverted exactly as the TX does
//!    ([`shape_symbols`]). The same template matches SFs with META: pilots
//!    stay on the d+p grid and pilot `k` is the same PN output (spec
//!    section 5).
//! 2. Carrier hypotheses, from the family's carrier policy
//!    ([`CarrierPolicy`], spec section 8). When the policy searches a CFO
//!    (`cfo_search_hz > 0`), the coarse CFO of each distinct occupied band
//!    of the searched profiles is estimated on the window (`v5-dsp`
//!    `acquisition::cfo`, band-power template over the expected audio
//!    centre +- `cfo_search_hz`, the expected centre being the profile
//!    centre plus the station's RX audio shift, spec section 1,
//!    [`Acquirer::with_audio_shift`]); otherwise the offset is exactly 0
//!    and the shift is not applied. Carrier offsets are counted from the
//!    profile centre, shift included. The frequency
//!    hypotheses of a profile form a grid around that centre: step
//!    `0.52 / T_sub` (half a step costs <= 1 dB, `T_sub` = template length
//!    / `m_det`), span `cfo_grid_span_hz` plus the carrier part of the
//!    clock offset, `fc * SFO_MAX_PPM`. When the carrier is not tied to
//!    the clock (QO-100), the symbol-rate line of each distinct rate
//!    (`v5-dsp` `acquisition::rate_line`, squared envelope of the matched
//!    filter output, band moved by the coarse CFO) selects the profiles to
//!    correlate: those whose line ratio reaches the policy's `line_k`. A
//!    window without a line runs no correlation. The line position is the
//!    SFO of the window.
//!    Given the CFO of the last superframe decoded (carrier not tied to
//!    the clock), the lines and the correlation first run around it, on
//!    +-`cfo_track_max_hz`; the coarse CFO and the full grid are used only
//!    if that finds nothing. The coarse CFO is first searched
//!    +-`cfo_near_hz` around the expected centre (before the last CFO when
//!    that one is further away), then, if nothing is found and the caller
//!    asks for it, over +-`cfo_search_hz`: a stronger station further away
//!    does not hide the one tuned to. A burst under way is not searched at all: see
//!    [`track`](super::track).
//! 3. Correlation bank (`v5-dsp`): one forward FFT per overlap-save block
//!    shared by every profile, per profile, frequency hypothesis and
//!    template part one band-limited product and one small inverse FFT.
//!    The template is split into `m_det` contiguous parts combined
//!    non-coherently (`sum |c_m|^2`); FM has one part, the coherent sum.
//!    Output: metric `|c| / sqrt(E_t E_w)` (one part) on a decimated lag
//!    grid, `E_w` the in-band energy of the window, best over the
//!    hypotheses. When the carrier is tied to the clock (FM), a hypothesis
//!    is the carrier part of a clock offset `e` (`-fc e`, 0.28 Hz at
//!    200 ppm, which over a 3.8 s template would cancel the coherent sum):
//!    it gives the SFO hint. Otherwise (QO-100) it is a CFO, and the SFO
//!    is the symbol-rate line's (step 2).
//! 4. Detection. A candidate is the largest metric within +-L_SF/2 whose
//!    template centre lies inside the window and whose metric exceeds
//!    the policy's `detection_k` times the sidelobe level: the median
//!    metric of the same trace, lags within +-1 SF of the candidate
//!    excluded (`prior_k` instead near a start the caller predicted). At
//!    one position
//!    the profile with the higher peak/sidelobe ratio wins. A template
//!    that sticks out of the window sees zeros there: such an SF is found
//!    only if most of its sub-blocks (step 5) are inside, and is flagged
//!    `template_inside = false` so the caller reports it as partial.
//! 5. Timing and SFO, over +-[`SFO_MAX_PPM`]. The segment around the
//!    candidate is resampled by the SFO hint of the winning hypothesis (or
//!    by the caller's SFO prior when it falls within one bank bin of that
//!    hint: the prior only narrows the starting point); with a carrier not
//!    tied to the clock, it is first moved in frequency by the CFO of the
//!    winning hypothesis and resampled by the line SFO.
//!    The template is split into M sub-blocks (contiguous symbol ranges,
//!    [`sub_block_count`]). Each block is correlated at fractional lags
//!    (exact band-limited interpolation from the segment spectrum) and its
//!    envelope peak refined by a parabola. A weighted least-squares line
//!    through (block energy centroid, peak lag) gives the timing. With the
//!    carrier tied to the clock, each block position is then refined by
//!    the carrier phase of its correlation relative to the common phase
//!    (the envelope peaks are biased by the neighbouring data symbols by
//!    ~0.3 sample, the phase is not), and the line refitted: intercept =
//!    timing, slope = SFO; the phase ambiguity (one carrier period, ~34
//!    samples) is resolved inside the SF by the envelope line. Otherwise
//!    the slope stays the line SFO and only the intercept is fitted
//!    (weighted mean of the block peaks); then the known symbols are read
//!    on that symbol grid after the matched filter, downmixed at the
//!    carrier of the symbols (`fc / (1 + e)`) plus the hypothesis CFO, in
//!    the policy's `cfo_blocks` blocks of equal duration: the weighted
//!    line of their carrier phases, unwrapped within the SF, gives the
//!    rest of the CFO. Nothing is unwrapped across SFs. Blocks whose gain is
//!    far below the strongest block's carry no signal (EOT block, carrier
//!    dropout) and are dropped; a majority of the blocks must remain and
//!    their envelope peaks agree on a line.
//! 6. CTRL check. The CTRL block is derotated by the CFO and sampled on
//!    the fitted symbol grid (matched filter, cubic interpolation), gain and phase taken from the
//!    32 sync symbols, hard QPSK decisions, Golay + CRC. A CTRL that decodes
//!    with another `profile_index` or another format (broadcast, connected)
//!    rejects the detection; a CTRL that does not decode leaves it in place with `ctrl = None` (no equaliser here).
//!
//! [`Acquirer::connected`] runs the same steps for one superframe of the
//! connected mode, its template cut to the superframe when that is shorter.
//!
//! Conventions: window sample `n` is `window[n]`. `start` is the position
//! of the centre of CTRL sync symbol 0; symbol `n` of the SF is centred at
//! `start + n * sps * (1 + sfo_ppm * 1e-6)`. The channel group delay is
//! part of `start`.

use std::cell::OnceCell;
use std::ops::Range;
use std::rc::Rc;
use v5_dsp::acquisition::cfo::{coarse_psd, estimate_coarse_cfo_from_psd, CfoBand};

use v5_dsp::acquisition::fd_acquire::{
    max_grid_step_hz, parabolic_peak, BandTemplate, CorrelationBank, CorrelationTrace,
    FractionalCorrelator, LoadedSegment,
};
use v5_dsp::acquisition::known_symbols::KnownCorrelator;
use v5_dsp::acquisition::rate_line::{RateBand, RateLine, WindowSpectrum};
use v5_dsp::constellation::qpsk_gray;
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::{interp, interp_complex};
use v5_dsp::rrc::rrc_taps;
use v5_dsp::types::{Complex32, Complex64, AUDIO_RATE};

use crate::connected::N_MIN;
use crate::ctrl::{CtrlFormat, CtrlPayload, FLAG_EOT, FLAG_META};
use crate::family::{family, CarrierPolicy};
use crate::modulate::{shape_symbols, symbol0_sample};
use crate::pn::{ctrl_sync, pilot_sequence};
use crate::profile::{Profile, CTRL_SYMS, CTRL_SYNC_SYMS, RRC_SPAN_SYM};
use crate::superframe::{connected_map, superframe_map, SymbolKind, SymbolMap};

/// SFO search range (ppm, each side).
pub const SFO_MAX_PPM: f64 = 200.0;

/// Clock range of the symbol-rate line search, relative to
/// [`SFO_MAX_PPM`] (a line just outside the range is still found, then
/// rejected by the timing fit).
const LINE_SEARCH: f64 = 1.25;

/// Correlation band: centre +- BAND_MARGIN * Rs (1 + beta) / 2.
const BAND_MARGIN: f64 = 1.05;

/// Candidates are pre-selected at this fraction of the threshold against
/// the median of the whole trace, before the exact exclusion median.
const PREFILTER: f64 = 0.5;

/// A sub-block is kept when its gain `|c_m| / E_m` is at least this
/// fraction of the strongest block's.
pub(super) const BLOCK_GAIN_MIN: f64 = 0.25;

/// Largest weighted RMS residual of the envelope timing line, in symbols.
pub(super) const MAX_RESIDUAL_SYM: f64 = 0.25;

/// Carrier line of an SF: groups the known symbols are summed in (60 ms, a
/// multiple of `m_det`), span of its offset each side of the detection peak
/// (Hz: the peak may sit at one end of the line) and grid step (Hz, Hz/s).
const LINE_SUMS: usize = 64;
const LINE_SPAN_HZ: f64 = 7.0;
const LINE_STEP: f64 = 0.25;

/// Fewest trace lags a sidelobe median is taken over. With fewer left once
/// +-1 SF around a candidate is excluded (window under ~2.5 SF), the
/// median of the whole trace is used.
const MIN_SIDELOBE_LAGS: usize = 256;

/// Length (symbols) of the EOT: its CTRL block, sent twice (spec section 3).
const EOT_SYMS: usize = 2 * CTRL_SYMS;

/// Symbols from the start of an SF whose CTRL `c` signals the end of the
/// burst (LAST_SF, EOT) to that end, EOT included.
pub fn symbols_to_end(profile: &Profile, c: &CtrlPayload) -> usize {
    if c.has_flag(FLAG_EOT) {
        EOT_SYMS
    } else if c.has_flag(FLAG_META) {
        profile.l_sf_meta() + EOT_SYMS
    } else {
        profile.l_sf() + EOT_SYMS
    }
}

/// Largest distance (samples) between an expected SF start and a peak for
/// the grid prior to apply: two symbols (prediction over a few SFs at the
/// residual SFO error stays well under one symbol).
pub fn expected_tolerance(profile: &Profile) -> f64 {
    2.0 * profile.sps as f64
}

/// Sub-blocks of the template used for the timing/SFO line fit.
pub fn sub_block_count(profile: &Profile) -> usize {
    // Carrier not tied to the clock: the detection parts (M_det), short
    // enough for a drifting carrier (0.5 Hz/s, spec section 9) to keep
    // every block's gain; only the intercept is fitted.
    let policy = family(profile.family).carrier;
    if !policy.carrier_tied_to_clock {
        return policy.m_det;
    }
    // ULTRA, the slowest profile, has the fewest known symbols per second
    // of signal and runs at the lowest SNR: 8 blocks give the fit more
    // points to reject an outlier block from; 4 elsewhere.
    if profile.sps >= 96 {
        8
    } else {
        4
    }
}

/// Correlation band of a profile (Hz).
pub fn correlation_band(profile: &Profile) -> (f64, f64) {
    let half = BAND_MARGIN * profile.symbol_rate() * (1.0 + profile.beta) / 2.0;
    (profile.centre_hz - half, profile.centre_hz + half)
}

/// Symbols of the detection template: CTRL sync and pilots of one SF
/// without META, every other symbol 0.
pub fn template_symbols(profile: &Profile) -> Vec<Complex64> {
    known_only(profile, &superframe_map(profile, false))
}

/// The CTRL sync and pilots of `map`, every other symbol 0.
fn known_only(profile: &Profile, map: &SymbolMap) -> Vec<Complex64> {
    let sync = ctrl_sync(profile);
    let pilots = pilot_sequence(profile, map.n_pilots());
    map.kinds
        .iter()
        .map(|k| match *k {
            SymbolKind::CtrlSync(i) => sync[i as usize],
            SymbolKind::Pilot(k) => pilots[k as usize],
            _ => Complex64::new(0.0, 0.0),
        })
        .collect()
}

/// A peak of one profile's correlation trace, before timing refinement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    pub profile_index: u8,
    /// Coarse window lag of template sample 0 (parabola on the decimated
    /// trace).
    pub lag: f64,
    /// Normalised correlation at the peak.
    pub rho: f64,
    /// Median sidelobe metric the peak is compared with.
    pub sidelobe: f64,
    /// `rho / sidelobe`.
    pub ratio: f64,
    /// Carrier offset of the frequency hypothesis of the peak (Hz).
    pub offset_hz: f64,
    /// SFO read from that hypothesis when the carrier is tied to the clock
    /// (ppm, resolution one bank bin: about 65 ppm at 1400 Hz); 0
    /// otherwise (the hypothesis is a CFO).
    pub sfo_hint_ppm: f64,
}

/// A superframe start predicted by the caller (window position of the
/// centre of CTRL sync symbol 0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExpectedStart {
    pub profile_index: u8,
    pub start: f64,
}

/// One superframe found in a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detection {
    pub profile: &'static Profile,
    /// Window position (samples) of the centre of CTRL sync symbol 0.
    pub start: f64,
    /// Sampling-frequency offset: the received symbol period is
    /// `sps * (1 + sfo_ppm * 1e-6)` window samples.
    pub sfo_ppm: f64,
    /// Carrier-frequency offset (Hz) beyond the carrier part of the clock
    /// offset: the received carrier is at
    /// `centre_hz / (1 + sfo_ppm * 1e-6) + cfo_hz`. Exactly 0 when the
    /// family's carrier is tied to the clock (FM).
    pub cfo_hz: f64,
    /// Rate of the carrier (Hz/s) over the superframe; `cfo_hz` is the
    /// offset at its centre. 0 when the carrier is tied to the clock.
    pub drift_hz_per_s: f64,
    /// Peak metric over the median sidelobe metric.
    pub ratio: f64,
    /// Normalised correlation at the peak.
    pub rho: f64,
    /// Weighted RMS residual of the phase-refined sub-block timing line
    /// (samples).
    pub fit_residual: f64,
    /// Sub-blocks the line was fitted on.
    pub blocks_used: usize,
    /// CTRL payload when it decodes at the found position.
    pub ctrl: Option<CtrlPayload>,
    /// The whole detection template lies inside the window.
    pub template_inside: bool,
}

impl Detection {
    pub fn profile(&self) -> &'static Profile {
        self.profile
    }

    /// Received symbol period (window samples).
    pub fn symbol_period(&self) -> f64 {
        self.profile().sps as f64 * (1.0 + self.sfo_ppm * 1e-6)
    }

    /// Window position of the centre of SF symbol `n`.
    pub fn symbol_position(&self, n: usize) -> f64 {
        self.start + n as f64 * self.symbol_period()
    }
}

/// Precomputed per-profile acquisition data.
pub(super) struct ProfileAcq {
    pub(super) profile: &'static Profile,
    /// Template length (samples).
    pub(super) len: usize,
    /// Template sample of the centre of CTRL sync symbol 0.
    pub(super) sym0: f64,
    /// Superframe (template) length in samples, without META.
    l_sf: usize,
    blocks: FractionalCorrelator,
    /// Energy centroid of each sub-block (template samples).
    centres: Vec<f64>,
    /// Sub-block search radius around the coarse peak (samples).
    radius: usize,
    pub(super) taps: Vec<f64>,
    sync: Vec<Complex64>,
    /// Known symbols of the template (CTRL sync and pilots): (SF symbol
    /// index, symbol).
    pub(super) known: Vec<(usize, Complex64)>,
}

impl ProfileAcq {
    /// Tables of `profile` for the template symbols `known`.
    fn new(profile: &'static Profile, known: Vec<Complex64>) -> (Self, Vec<f32>) {
        let full = shape_symbols(profile, &known);
        let m = sub_block_count(profile);
        let l = known.len();
        let blocks: Vec<Vec<f32>> = (0..m)
            .map(|b| {
                let range = b * l / m..(b + 1) * l / m;
                let v: Vec<Complex64> = known
                    .iter()
                    .enumerate()
                    .map(|(n, &s)| {
                        if range.contains(&n) {
                            s
                        } else {
                            Complex64::new(0.0, 0.0)
                        }
                    })
                    .collect();
                shape_symbols(profile, &v)
            })
            .collect();
        let centres = blocks
            .iter()
            .map(|t| {
                let (mut num, mut den) = (0.0f64, 0.0f64);
                for (n, &x) in t.iter().enumerate() {
                    let e = x as f64 * x as f64;
                    num += n as f64 * e;
                    den += e;
                }
                num / den
            })
            .collect();
        let radius = (SFO_MAX_PPM * 1e-6 * full.len() as f64).ceil() as usize + profile.sps;
        let (f_lo, f_hi) = correlation_band(profile);
        let refs: Vec<&[f32]> = blocks.iter().map(|b| b.as_slice()).collect();
        let acq = Self {
            profile,
            len: full.len(),
            sym0: symbol0_sample(profile) as f64,
            l_sf: l * profile.sps,
            blocks: FractionalCorrelator::new(&refs, f_lo, f_hi, 2 * radius + 8),
            centres,
            radius,
            taps: rrc_taps(profile.beta, RRC_SPAN_SYM, profile.sps),
            sync: ctrl_sync(profile),
            known: known
                .iter()
                .enumerate()
                .filter(|(_, s)| s.norm_sqr() > 0.0)
                .map(|(n, &s)| (n, s))
                .collect(),
        };
        (acq, full)
    }
}

/// Superframe acquisition over a fixed set of profiles.
pub struct Acquirer {
    pub(super) profiles: Vec<ProfileAcq>,
    bank: CorrelationBank,
    /// Carrier policy of the profiles' family.
    pub(super) policy: CarrierPolicy,
    /// Distinct occupied bands of the profiles (coarse CFO search).
    pub(super) cfo_bands: Vec<CfoBand>,
    /// Index in `cfo_bands` of each profile's band.
    pub(super) band_of: Vec<usize>,
    /// Distinct symbol rates of the profiles (symbol-rate line), nominal
    /// centres.
    rate_bands: Vec<RateBand>,
    /// Index in `rate_bands` of each profile's rate.
    pub(super) rate_of: Vec<usize>,
    /// Station RX audio shift (Hz, spec section 1): a signal sent at audio
    /// frequency f is expected at f + shift. 0 when the policy searches no
    /// CFO.
    audio_shift_hz: f64,
    /// Superframes looked for: another CTRL rejects the detection.
    wanted: Wanted,
}

/// The superframes an [`Acquirer`] looks for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wanted {
    Format(CtrlFormat),
    /// Connected, of any number of codewords.
    Connected,
}

/// Per-window data computed once, on first use: the window spectrum
/// (symbol-rate lines), its analytic signal (frequency moves of the
/// candidates' segments) and its power spectrum (coarse CFO).
struct WindowCache<'a> {
    window: &'a [f32],
    psd: OnceCell<Option<Vec<f64>>>,
    spec: OnceCell<WindowSpectrum>,
    analytic: OnceCell<Vec<Complex64>>,
}

impl<'a> WindowCache<'a> {
    fn new(window: &'a [f32]) -> Self {
        Self {
            window,
            psd: OnceCell::new(),
            spec: OnceCell::new(),
            analytic: OnceCell::new(),
        }
    }

    fn spec(&self) -> &WindowSpectrum {
        self.spec.get_or_init(|| WindowSpectrum::new(self.window))
    }

    fn psd(&self) -> Option<&[f64]> {
        self.psd.get_or_init(|| coarse_psd(self.window)).as_deref()
    }

    fn analytic(&self) -> &[Complex64] {
        self.analytic.get_or_init(|| self.spec().analytic())
    }
}

/// Step 1 of a window: per profile in bank order, the hypothesis grid its
/// template is correlated on, if any, and its SFO hint.
struct Selection {
    coarse: Vec<f64>,
    /// Hypotheses correlated each side of the centre (Hz, at most the
    /// template's own grid); `None`: template not correlated.
    span: Vec<Option<f64>>,
    /// SFO (ppm) the timing fit starts from when the carrier is not tied
    /// to the clock: the symbol-rate line.
    sfo_ppm: Vec<f64>,
    /// Clock phase of the symbol-rate line (s from the window start of a
    /// symbol centre) when the carrier is not tied to the clock.
    clock_s: Vec<f64>,
}

/// A correlation trace and, when it was taken on the symbol grid (carrier
/// not tied to the clock), that grid: the trace lags are then virtual,
/// `l sps` for the SF whose symbol 0 is symbol `l` of the grid.
struct Trace {
    tr: CorrelationTrace,
    grid: Option<SymbolGrid>,
}

/// Matched-filter output of a window around a carrier: `y[i]` is window
/// sample `i fs / rate`, moved down by `centre_hz` (plus the profile
/// centre).
struct Stream {
    /// Index of the rate band.
    band: usize,
    y: Vec<Complex64>,
    rate: f64,
    centre_hz: f64,
    /// `y` read on the symbol grid of the rate line: `z[l]` at window
    /// sample `tau + l t`.
    z: Vec<Complex32>,
    tau: f64,
    t: f64,
}

/// Symbol grid of a window: symbol `l` centred on window sample
/// `tau + l t`.
#[derive(Clone)]
struct SymbolGrid {
    tau: f64,
    t: f64,
    sps: f64,
    /// Template sample of symbol 0 times the clock ratio.
    sym0_t: f64,
    stream: Rc<Stream>,
}

impl SymbolGrid {
    /// Window lag of template sample 0 for the virtual lag `v`.
    fn real_lag(&self, v: f64) -> f64 {
        self.tau + v / self.sps * self.t - self.sym0_t
    }

    /// Virtual lag of the window lag `lag` of template sample 0.
    fn virtual_lag(&self, lag: f64) -> f64 {
        (lag + self.sym0_t - self.tau) / self.t * self.sps
    }
}

/// An empty trace (profile not correlated).
fn empty_trace(decim: usize) -> CorrelationTrace {
    CorrelationTrace {
        first_lag: 0,
        decim,
        metric: Vec::new(),
        offset: Vec::new(),
        centre: 0,
        step: 1,
        bin_hz: 1.0,
        hypotheses: Vec::new(),
    }
}

/// Window sample `n`, 0 outside the window.
fn sample(window: &[f32], n: isize) -> f32 {
    if n >= 0 && (n as usize) < window.len() {
        window[n as usize]
    } else {
        0.0
    }
}

/// Median of the positive values of `v` (0 if fewer than
/// `MIN_SIDELOBE_LAGS`).
pub(super) fn median_positive(v: impl Iterator<Item = f32>) -> (f64, usize) {
    let mut vals: Vec<f32> = v.filter(|&x| x > 0.0).collect();
    let n = vals.len();
    if n < MIN_SIDELOBE_LAGS {
        return (0.0, n);
    }
    let (_, m, _) = vals.select_nth_unstable_by(n / 2, |a, b| a.total_cmp(b));
    (*m as f64, n)
}

/// One detection per position (the highest peak/sidelobe ratio wins),
/// sorted by start.
fn arbitrate(mut dets: Vec<Detection>) -> Vec<Detection> {
    dets.sort_by(|a, b| b.ratio.total_cmp(&a.ratio));
    let mut out: Vec<Detection> = Vec::with_capacity(dets.len());
    for d in dets {
        let l_sf = |x: &Detection| (x.profile().l_sf() * x.profile().sps) as f64;
        if out
            .iter()
            .all(|o| (o.start - d.start).abs() >= 0.5 * l_sf(o).min(l_sf(&d)))
        {
            out.push(d);
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

impl Acquirer {
    /// Precompute templates for `profiles`: any subset of one channel
    /// family's table (spec section 2.1: a receiver searches only the
    /// profiles of its family; `profile_index` is resolved in that family).
    pub fn new(profiles: impl IntoIterator<Item = &'static Profile>) -> Self {
        Self::with_templates(
            profiles.into_iter().map(|p| (p, template_symbols(p))),
            Wanted::Format(CtrlFormat::Broadcast),
        )
    }

    /// Acquirer of the superframes of `n_cw` codewords of the connected
    /// mode (`docs/V5_CONNECTED_SPEC.md` section 5). The template is the
    /// broadcast one, cut to the superframe when that is shorter.
    pub fn connected(profile: &'static Profile, n_cw: u8) -> Self {
        let map = connected_map(profile, profile.n_cw().min(n_cw as usize));
        Self::with_templates(
            [(profile, known_only(profile, &map))],
            Wanted::Format(CtrlFormat::Connected { n_cw }),
        )
    }

    /// Acquirer of the connected superframes of any size, by their first
    /// [`N_MIN`] codewords.
    pub fn connected_starts(profile: &'static Profile) -> Self {
        let map = connected_map(profile, N_MIN);
        Self::with_templates([(profile, known_only(profile, &map))], Wanted::Connected)
    }

    fn with_templates(
        templates: impl IntoIterator<Item = (&'static Profile, Vec<Complex64>)>,
        wanted: Wanted,
    ) -> Self {
        let (profiles, templates): (Vec<ProfileAcq>, Vec<Vec<f32>>) = templates
            .into_iter()
            .map(|(p, known)| ProfileAcq::new(p, known))
            .unzip();
        assert!(!profiles.is_empty(), "no profile");
        assert!(
            profiles
                .iter()
                .all(|pa| pa.profile.family == profiles[0].profile.family),
            "profiles of more than one channel family"
        );
        let policy = family(profiles[0].profile.family).carrier;
        let bands: Vec<BandTemplate> = profiles
            .iter()
            .zip(&templates)
            .map(|(pa, t)| {
                let (f_lo_hz, f_hi_hz) = correlation_band(pa.profile);
                let part_s = t.len() as f64 / AUDIO_RATE as f64 / policy.m_det as f64;
                BandTemplate {
                    samples: t,
                    f_lo_hz,
                    f_hi_hz,
                    parts: policy.m_det,
                    step_hz: max_grid_step_hz(part_s),
                    // The coarse estimator bias plus the carrier part of a
                    // clock offset, fc * eps.
                    max_offset_hz: policy.cfo_grid_span_hz
                        + SFO_MAX_PPM * 1e-6 * pa.profile.centre_hz,
                    // CFO hypotheses are normalised one by one (see
                    // `trace_candidates`).
                    keep_hypotheses: !policy.carrier_tied_to_clock,
                }
            })
            .collect();
        let bank = CorrelationBank::new(&bands);
        let mut cfo_bands: Vec<CfoBand> = Vec::new();
        let band_of = profiles
            .iter()
            .map(|pa| {
                let p = pa.profile;
                let b = CfoBand::new(p.centre_hz, p.symbol_rate(), p.beta, policy.cfo_search_hz);
                let same = |c: &CfoBand| {
                    (c.center_hz, c.symbol_rate, c.beta) == (b.center_hz, b.symbol_rate, b.beta)
                };
                cfo_bands.iter().position(same).unwrap_or_else(|| {
                    cfo_bands.push(b);
                    cfo_bands.len() - 1
                })
            })
            .collect();
        let mut rate_bands: Vec<RateBand> = Vec::new();
        let rate_of = profiles
            .iter()
            .map(|pa| {
                let p = pa.profile;
                let r = RateBand {
                    center_hz: p.centre_hz,
                    symbol_rate: p.symbol_rate(),
                    beta: p.beta,
                };
                rate_bands.iter().position(|b| *b == r).unwrap_or_else(|| {
                    rate_bands.push(r);
                    rate_bands.len() - 1
                })
            })
            .collect();
        Self {
            profiles,
            bank,
            policy,
            cfo_bands,
            band_of,
            rate_bands,
            rate_of,
            audio_shift_hz: 0.0,
            wanted,
        }
    }

    /// The same acquirer for a station whose receive audio is shifted by
    /// `shift_hz` (spec section 1): the CFO is searched around the profile
    /// centre plus the shift. Ignored when the family's carrier policy
    /// searches no CFO (FM).
    pub fn with_audio_shift(mut self, shift_hz: f64) -> Self {
        if self.policy.cfo_search_hz > 0.0 {
            self.audio_shift_hz = shift_hz;
        }
        self
    }

    /// RX audio shift applied (Hz): part of every carrier offset this
    /// acquirer reports, 0 when the policy searches no CFO.
    pub fn audio_shift_hz(&self) -> f64 {
        self.audio_shift_hz
    }

    /// Carrier policy of the searched family.
    pub fn policy(&self) -> &CarrierPolicy {
        &self.policy
    }

    /// Hypothesis grid of the `i`-th profile searched: (step Hz, count).
    pub fn hypothesis_grid(&self, i: usize) -> (f64, usize) {
        (self.bank.step_hz(i), self.bank.hypotheses(i))
    }

    /// Coarse CFO (Hz, from the profile centre, RX audio shift included)
    /// the hypothesis grid of each profile is centred on in `window`, in
    /// bank order: one estimate per distinct occupied band, searched around
    /// the expected centre; exactly 0 when the policy searches no CFO.
    pub fn coarse_cfo(&self, window: &[f32]) -> Vec<f64> {
        self.coarse_within(&WindowCache::new(window), self.policy.cfo_search_hz)
    }

    /// [`coarse_cfo`](Self::coarse_cfo) searched +-`radius_hz` around the
    /// expected centre.
    fn coarse_within(&self, w: &WindowCache, radius_hz: f64) -> Vec<f64> {
        let expected = || vec![self.audio_shift_hz; self.profiles.len()];
        if self.policy.cfo_search_hz <= 0.0 {
            return expected();
        }
        let Some(psd) = w.psd() else {
            return expected();
        };
        let shift = self.audio_shift_hz;
        let est: Vec<f64> = self
            .cfo_bands
            .iter()
            .map(|b| {
                let moved = CfoBand {
                    center_hz: b.center_hz + shift,
                    search_radius_hz: radius_hz,
                    ..*b
                };
                shift + estimate_coarse_cfo_from_psd(psd, &moved)
            })
            .collect();
        self.band_of.iter().map(|&b| est[b]).collect()
    }

    /// Profiles searched, in bank order.
    pub fn profiles(&self) -> impl Iterator<Item = &'static Profile> + '_ {
        self.profiles.iter().map(|pa| pa.profile)
    }

    /// Detection template length (samples) of the `i`-th profile searched.
    pub fn template_len(&self, i: usize) -> usize {
        self.profiles[i].len
    }

    /// Symbol-rate line of each profile's rate in `window`, in bank order,
    /// the band moved by the profile's coarse CFO (`coarse`, as
    /// [`coarse_cfo`](Self::coarse_cfo) returns it). Empty when the carrier
    /// is tied to the clock (no line step).
    pub fn rate_lines(&self, window: &[f32], coarse: &[f64]) -> Vec<RateLine> {
        let every = vec![Some(f64::INFINITY); coarse.len()];
        self.lines_of(&WindowCache::new(window), coarse, &every)
    }

    /// The lines of the profiles with a span in `span`; no line (ratio 0)
    /// for the others.
    fn lines_of(&self, w: &WindowCache, coarse: &[f64], span: &[Option<f64>]) -> Vec<RateLine> {
        if self.policy.carrier_tied_to_clock {
            return Vec::new();
        }
        let mut lines: Vec<Option<RateLine>> = vec![None; self.rate_bands.len()];
        self.rate_of
            .iter()
            .zip(coarse)
            .zip(span)
            .map(|((&r, &c), s)| match s {
                Some(_) => *lines[r].get_or_insert_with(|| self.line_of(w.spec(), r, c)),
                None => RateLine::default(),
            })
            .collect()
    }

    /// Symbol-rate line of rate `r`, its band moved by `cfo_hz`.
    pub(super) fn line_of(&self, spec: &WindowSpectrum, r: usize, cfo_hz: f64) -> RateLine {
        let b = self.rate_bands[r];
        let band = RateBand {
            center_hz: b.center_hz + cfo_hz,
            ..b
        };
        spec.rate_line(&band, LINE_SEARCH * SFO_MAX_PPM * 1e-6)
    }

    /// Step 1 (spec section 8) around the window's coarse CFO, full grid.
    fn select(&self, w: &WindowCache) -> Selection {
        let coarse = self.coarse_within(w, self.policy.cfo_search_hz);
        let every = vec![Some(f64::INFINITY); coarse.len()];
        self.select_around(w, coarse, every)
    }

    /// Step 1 around the carrier offsets `coarse`, templates correlated
    /// +-`span` (Hz) around them, per profile (`None`: profile left out):
    /// every profile when the carrier is tied to the clock, else those whose
    /// rate line is on air, with their SFO.
    fn select_around(
        &self,
        w: &WindowCache,
        coarse: Vec<f64>,
        span: Vec<Option<f64>>,
    ) -> Selection {
        if self.policy.carrier_tied_to_clock {
            let n = self.profiles.len();
            return Selection {
                coarse,
                span,
                sfo_ppm: vec![0.0; n],
                clock_s: vec![0.0; n],
            };
        }
        let lines = self.lines_of(w, &coarse, &span);
        Selection {
            coarse,
            span: lines
                .iter()
                .zip(span)
                .map(|(l, s)| s.filter(|_| l.ratio >= self.policy.line_k))
                .collect(),
            sfo_ppm: lines.iter().map(|l| l.sfo * 1e6).collect(),
            clock_s: lines.iter().map(|l| l.clock_s).collect(),
        }
    }

    /// Step 2 correlation of the selected profiles. Carrier tied to the
    /// clock: the template bank on the raw window. Otherwise: the known
    /// symbols on the symbol grid that the rate line gives (clock phase
    /// and SFO), matched-filter output read once per symbol, every CFO
    /// hypothesis of the grid from one small FFT per part (`v5-dsp`
    /// `acquisition::known_symbols`).
    fn correlate_selection(&self, w: &WindowCache, sel: &Selection) -> Vec<Trace> {
        if self.policy.carrier_tied_to_clock {
            return self
                .bank
                .correlate_selected(w.window, &sel.coarse, &sel.span)
                .into_iter()
                .map(|tr| Trace { tr, grid: None })
                .collect();
        }
        let fs = AUDIO_RATE as f64;
        // Symbol-rate stream per (rate, centre): profiles of one rate share it.
        let mut streams: Vec<Rc<Stream>> = Vec::new();
        self.profiles
            .iter()
            .enumerate()
            .map(|(slot, pa)| {
                let p = pa.profile;
                let Some(span) = sel.span[slot] else {
                    return Trace {
                        tr: empty_trace(p.sps),
                        grid: None,
                    };
                };
                let r = self.rate_of[slot];
                let centre = sel.coarse[slot];
                let eps = sel.sfo_ppm[slot] * 1e-6;
                let i = streams
                    .iter()
                    .position(|s| s.band == r && s.centre_hz == centre)
                    .unwrap_or_else(|| {
                        let b = self.rate_bands[r];
                        let bb = w.spec().baseband(&RateBand {
                            center_hz: b.center_hz + centre,
                            ..b
                        });
                        let t_s = (1.0 + eps) / b.symbol_rate;
                        let tau_s = sel.clock_s[slot];
                        let n = ((bb.y.len() as f64 / bb.rate - tau_s) / t_s)
                            .floor()
                            .max(0.0) as usize;
                        let z: Vec<Complex32> = (0..n)
                            .map(|k| {
                                let v = interp_complex(&bb.y, (tau_s + k as f64 * t_s) * bb.rate);
                                Complex32::new(v.re as f32, v.im as f32)
                            })
                            .collect();
                        streams.push(Rc::new(Stream {
                            band: r,
                            y: bb.y,
                            rate: bb.rate,
                            centre_hz: centre,
                            z,
                            tau: tau_s * fs,
                            t: t_s * fs,
                        }));
                        streams.len() - 1
                    });
                let stream = &streams[i];
                let z = &stream.z;
                let l_sf = p.l_sf();
                let max_offset =
                    span.min(self.policy.cfo_grid_span_hz + SFO_MAX_PPM * 1e-6 * p.centre_hz);
                let corr = KnownCorrelator::new(
                    &pa.known,
                    l_sf,
                    self.policy.m_det,
                    p.symbol_rate() / (1.0 + eps),
                    max_offset,
                );
                let l0 = -((l_sf / 2) as isize);
                let l1 = z.len() as isize - l_sf.div_ceil(2) as isize;
                let hypotheses = corr.correlate(z, l0..(l1 + 1).max(l0));
                let n_hyp = corr.n_hyp() as isize;
                let len = hypotheses.first().map_or(0, Vec::len);
                let (metric, offset): (Vec<f32>, Vec<i8>) = (0..len)
                    .map(|j| {
                        let (h, v) = hypotheses
                            .iter()
                            .enumerate()
                            .map(|(h, row)| (h, row[j]))
                            .max_by(|a, b| a.1.total_cmp(&b.1))
                            .unwrap_or((n_hyp as usize, 0.0));
                        (v, (h as isize - n_hyp) as i8)
                    })
                    .unzip();
                let sps = p.sps;
                Trace {
                    tr: CorrelationTrace {
                        first_lag: l0 * sps as isize,
                        decim: sps,
                        metric,
                        offset,
                        centre: 0,
                        step: 1,
                        bin_hz: corr.step_hz(),
                        hypotheses,
                    },
                    grid: Some(SymbolGrid {
                        tau: stream.tau,
                        t: stream.t,
                        sps: sps as f64,
                        sym0_t: pa.sym0 * (1.0 + eps),
                        stream: Rc::clone(stream),
                    }),
                }
            })
            .collect()
    }

    /// Correlation traces of `window`, one per profile in bank order, each
    /// on its hypothesis grid around [`coarse_cfo`](Self::coarse_cfo); empty
    /// for a profile that step 1 did not select. On the symbol grid
    /// (carrier not tied to the clock), the lags are virtual (see `Trace`).
    pub fn correlate(&self, window: &[f32]) -> Vec<CorrelationTrace> {
        let cache = WindowCache::new(window);
        self.correlate_selection(&cache, &self.select(&cache))
            .into_iter()
            .map(|t| t.tr)
            .collect()
    }

    /// Peaks of the traces whose peak/sidelobe ratio is at least
    /// `min_ratio`, before timing refinement and profile arbitration.
    pub fn candidates(&self, window: &[f32], min_ratio: f64) -> Vec<Candidate> {
        let cache = WindowCache::new(window);
        let sel = self.select(&cache);
        let sel = &sel;
        self.correlate_selection(&cache, sel)
            .iter()
            .enumerate()
            .flat_map(|(slot, t)| {
                self.trace_candidates(&self.profiles[slot], &t.tr, min_ratio, &[])
                    .into_iter()
                    .map(move |c| self.on_window(slot, c, t.grid.as_ref(), sel))
            })
            .collect()
    }

    /// A candidate of profile `slot` in window coordinates, with its SFO
    /// hint. On the symbol grid `grid`: the lag moved to the window and
    /// refined on the matched-filter output (the clock phase of the rate
    /// line is biased by the group delay at the band edges, where the line
    /// comes from: up to a sixth of a symbol on the SSB channel), and the
    /// carrier offset made absolute.
    fn on_window(
        &self,
        slot: usize,
        c: Candidate,
        grid: Option<&SymbolGrid>,
        sel: &Selection,
    ) -> Candidate {
        let mut c = self.with_line_sfo(c, sel, slot);
        if let Some(g) = grid {
            let pa = &self.profiles[slot];
            // One lag away the correlation of a Nyquist pulse is ~0: a
            // parabola on the whole lags fits noise.
            let start = g.real_lag((c.lag / g.sps).round() * g.sps) + g.sym0_t;
            let f = c.offset_hz;
            c.lag = self.symbol_timing(pa, &g.stream, start, g.t, f) - g.sym0_t;
            c.offset_hz += g.stream.centre_hz;
        }
        c
    }

    /// Start of the SF whose symbol 0 is near `start` (window samples,
    /// symbol period `t`), its known symbols read on `s` within half a
    /// symbol, carrier `f_hz` above the stream's centre: the peak of the
    /// non-coherent sum over the `m_det` parts.
    fn symbol_timing(&self, pa: &ProfileAcq, s: &Stream, start: f64, t: f64, f_hz: f64) -> f64 {
        /// Steps per symbol, over +-half a symbol.
        const STEPS: isize = 16;
        let fs = AUDIO_RATE as f64;
        let m = self.policy.m_det;
        let l_sf = pa.profile.l_sf();
        let h = t / STEPS as f64;
        let w = -2.0 * std::f64::consts::PI * f_hz / fs;
        let at = |u: f64| -> f64 {
            let mut parts = vec![Complex64::default(); m];
            for &(n, sym) in &pa.known {
                let pos = start + u + n as f64 * t;
                parts[n * m / l_sf] += sym.conj()
                    * interp_complex(&s.y, pos * s.rate / fs)
                    * Complex64::from_polar(1.0, w * pos);
            }
            parts.iter().map(|c| c.norm_sqr()).sum()
        };
        let vals: Vec<f64> = (-STEPS / 2 - 1..=STEPS / 2 + 1)
            .map(|k| at(k as f64 * h))
            .collect();
        let i = (0..vals.len())
            .max_by(|&a, &b| vals[a].total_cmp(&vals[b]))
            .unwrap_or(0);
        if i == 0 || i + 1 == vals.len() || vals[i] <= 0.0 {
            return start;
        }
        let k = (i as isize - STEPS / 2 - 1) as f64
            + parabolic_peak(vals[i - 1].sqrt(), vals[i].sqrt(), vals[i + 1].sqrt());
        start + k * h
    }

    /// The SFO hint of a candidate whose hypothesis is a CFO: step 1's.
    fn with_line_sfo(&self, mut c: Candidate, sel: &Selection, slot: usize) -> Candidate {
        if !self.policy.carrier_tied_to_clock {
            c.sfo_hint_ppm = sel.sfo_ppm[slot];
        }
        c
    }

    /// Every superframe found in `window`, sorted by start.
    pub fn acquire(&self, window: &[f32]) -> Vec<Detection> {
        self.detect(window, self.policy.detection_k, None, None, false, &[])
    }

    /// [`acquire`](Self::acquire) with hints from earlier windows. With the
    /// carrier tied to the clock: the SFO prior (ppm) is the starting point
    /// of the timing fit when it lies within one bank bin of the candidate's
    /// frequency hypothesis, and near an expected start (same profile,
    /// within [`expected_tolerance`]) a peak needs the policy's `prior_k`
    /// instead of `detection_k`. Otherwise: the CFO prior (Hz) is tried
    /// before the coarse CFO (module docs, step 2), and `near_only` leaves
    /// the search beyond the policy's `cfo_near_hz` out. Every detection
    /// check still runs; peaks elsewhere are untouched.
    pub fn acquire_with_prior(
        &self,
        window: &[f32],
        sfo_prior_ppm: Option<f64>,
        cfo_prior_hz: Option<f64>,
        near_only: bool,
        expected: &[ExpectedStart],
    ) -> Vec<Detection> {
        self.detect(
            window,
            self.policy.detection_k,
            sfo_prior_ppm,
            cfo_prior_hz,
            near_only,
            expected,
        )
    }

    /// [`acquire`](Self::acquire) with another peak/sidelobe threshold
    /// (threshold studies).
    pub fn acquire_with_threshold(&self, window: &[f32], k: f64) -> Vec<Detection> {
        self.detect(window, k, None, None, false, &[])
    }

    fn detect(
        &self,
        window: &[f32],
        k: f64,
        sfo_prior_ppm: Option<f64>,
        cfo_prior_hz: Option<f64>,
        near_only: bool,
        expected: &[ExpectedStart],
    ) -> Vec<Detection> {
        let cache = WindowCache::new(window);
        let find = |sel: &Selection| arbitrate(self.find(&cache, sel, k, sfo_prior_ppm, expected));
        if self.policy.carrier_tied_to_clock {
            return find(&self.select(&cache));
        }
        let n = self.profiles.len();
        let near = self.coarse_within(&cache, self.policy.cfo_near_hz);
        let mut steps = vec![(near.clone(), vec![Some(f64::INFINITY); n])];
        if let Some(cfo) = cfo_prior_hz {
            // The station tuned to comes before the last one heard.
            let far = (cfo - self.audio_shift_hz).abs() > self.policy.cfo_near_hz;
            let last = (vec![cfo; n], vec![Some(self.policy.cfo_track_max_hz); n]);
            steps.insert(usize::from(far), last);
        }
        for (coarse, span) in steps {
            let dets = find(&self.select_around(&cache, coarse, span));
            if !dets.is_empty() {
                return dets;
            }
        }
        if near_only {
            return Vec::new();
        }
        // Beyond: the profiles whose strongest band is not the near one.
        let coarse = self.coarse_within(&cache, self.policy.cfo_search_hz);
        let span = coarse
            .iter()
            .zip(&near)
            .map(|(c, n)| ((c - n).abs() > self.policy.cfo_grid_span_hz).then_some(f64::INFINITY))
            .collect();
        find(&self.select_around(&cache, coarse, span))
    }

    /// Detections of every profile of `sel`, before arbitration.
    fn find(
        &self,
        cache: &WindowCache,
        sel: &Selection,
        k: f64,
        sfo_prior_ppm: Option<f64>,
        expected: &[ExpectedStart],
    ) -> Vec<Detection> {
        self.correlate_selection(cache, sel)
            .into_iter()
            .enumerate()
            .flat_map(|(slot, t)| {
                let pa = &self.profiles[slot];
                // Expected template lags of this profile.
                let lags: Vec<f64> = expected
                    .iter()
                    .filter(|e| e.profile_index == pa.profile.index)
                    .map(|e| e.start - pa.sym0)
                    .map(|l| t.grid.as_ref().map_or(l, |g| g.virtual_lag(l)))
                    .collect();
                self.trace_candidates(pa, &t.tr, k, &lags)
                    .into_iter()
                    .map(move |c| self.on_window(slot, c, t.grid.as_ref(), sel))
                    .filter_map(move |c| self.refine(slot, cache, &c, sfo_prior_ppm))
            })
            .collect()
    }

    /// Peaks of one trace above `min_ratio`, or above the policy's
    /// `prior_k` near one of `expected_lags` (template sample 0, window
    /// samples).
    ///
    /// Hypotheses that are clock offsets (carrier tied to the clock) are a
    /// nuisance of one signal: the trace is the best over them per lag.
    /// Hypotheses that are CFOs are distinct signals: each is normalised by
    /// its own sidelobe median (the best over the hypotheses would raise
    /// the median of every lag), and the peaks of all hypotheses are
    /// merged over +-L_SF/2, highest ratio first.
    fn trace_candidates(
        &self,
        pa: &ProfileAcq,
        tr: &CorrelationTrace,
        min_ratio: f64,
        expected_lags: &[f64],
    ) -> Vec<Candidate> {
        if tr.hypotheses.is_empty() {
            return self.metric_candidates(
                pa,
                tr,
                &tr.metric,
                &|j| tr.offset_hz(j),
                min_ratio,
                expected_lags,
            );
        }
        let mut all: Vec<Candidate> = tr
            .hypotheses
            .iter()
            .enumerate()
            .flat_map(|(i, m)| {
                // Offset refined between the neighbouring hypotheses
                // (parabola on the metric at the peak lag).
                let hyp = &tr.hypotheses;
                let f = tr.hypothesis_hz(tr.hypothesis_of(i));
                let step = tr.hypothesis_hz(1) - tr.hypothesis_hz(0);
                let offset_of = move |j: usize| {
                    if i == 0 || i + 1 == hyp.len() {
                        return f;
                    }
                    let (a, b, c) = (hyp[i - 1][j] as f64, hyp[i][j] as f64, hyp[i + 1][j] as f64);
                    f + step * parabolic_peak(a, b, c)
                };
                self.metric_candidates(pa, tr, m, &offset_of, min_ratio, expected_lags)
            })
            .collect();
        all.sort_by(|a, b| b.ratio.total_cmp(&a.ratio));
        let nms = (pa.l_sf / 2) as f64;
        let mut out: Vec<Candidate> = Vec::new();
        for c in all {
            if out.iter().all(|o| (o.lag - c.lag).abs() > nms) {
                out.push(c);
            }
        }
        out
    }

    /// Peaks of one metric trace `m` (on the lag grid of `tr`, frequency
    /// hypothesis `offset_of(j)` at index `j`) above `min_ratio`, or above
    /// the policy's `prior_k` near one of `expected_lags`.
    fn metric_candidates(
        &self,
        pa: &ProfileAcq,
        tr: &CorrelationTrace,
        m: &[f32],
        offset_of: &dyn Fn(usize) -> f64,
        min_ratio: f64,
        expected_lags: &[f64],
    ) -> Vec<Candidate> {
        let d = tr.decim;
        let (mu_all, _) = median_positive(m.iter().copied());
        if mu_all <= 0.0 {
            return Vec::new();
        }
        let prior_k = self.policy.prior_k;
        let tol = expected_tolerance(pa.profile) + d as f64;
        let threshold = |lag: f64| {
            if expected_lags.iter().any(|&e| (lag - e).abs() <= tol) {
                min_ratio.min(prior_k)
            } else {
                min_ratio
            }
        };
        let floor = if expected_lags.is_empty() {
            min_ratio
        } else {
            min_ratio.min(prior_k)
        };
        // Non-maximum suppression over +-L_SF/2, strongest first.
        let pre = (PREFILTER * floor * mu_all) as f32;
        let mut order: Vec<usize> = (0..m.len())
            .filter(|&j| m[j] > 0.0 && m[j] >= pre)
            .collect();
        order.sort_by(|&a, &b| m[b].total_cmp(&m[a]));
        let nms = pa.l_sf / 2 / d;
        let mut peaks: Vec<usize> = Vec::new();
        for j in order {
            if peaks.iter().all(|&k| k.abs_diff(j) > nms) {
                peaks.push(j);
            }
        }
        let excl = pa.l_sf / d;
        peaks
            .into_iter()
            .filter_map(|j| {
                let lag = tr.lag(j);
                let (mu, n) = median_positive(
                    m.iter()
                        .enumerate()
                        .filter(|(i, _)| i.abs_diff(j) > excl)
                        .map(|(_, &v)| v),
                );
                let sidelobe = if n >= MIN_SIDELOBE_LAGS { mu } else { mu_all };
                let rho = m[j] as f64;
                let ratio = rho / sidelobe;
                if ratio < threshold(lag as f64) {
                    return None;
                }
                let frac = if j > 0 && j + 1 < m.len() {
                    parabolic_peak(m[j - 1] as f64, rho, m[j + 1] as f64)
                } else {
                    0.0
                };
                let offset_hz = offset_of(j);
                Some(Candidate {
                    profile_index: pa.profile.index,
                    lag: lag as f64 + frac * d as f64,
                    rho,
                    sidelobe,
                    ratio,
                    offset_hz,
                    // A clock offset e moves the carrier by -fc e.
                    sfo_hint_ppm: if self.policy.carrier_tied_to_clock {
                        -offset_hz / pa.profile.centre_hz * 1e6
                    } else {
                        0.0
                    },
                })
            })
            .collect()
    }

    /// Sub-block timing/SFO fit and CTRL check of one candidate.
    fn refine(
        &self,
        slot: usize,
        cache: &WindowCache,
        cand: &Candidate,
        sfo_prior_ppm: Option<f64>,
    ) -> Option<Detection> {
        let window = cache.window;
        let pa = &self.profiles[slot];
        let sps = pa.profile.sps as f64;
        let m = pa.centres.len();
        let r = pa.radius as isize;

        // Segment moved by the carrier offset of the hypothesis that the
        // clock does not explain (0 when the carrier is tied to the clock),
        // and resampled by the coarse SFO: z[i] = window(s0 + i (1 + e0)).
        // In z the SF is stretched by the residual (1 + e) / (1 + e0) - 1
        // only, and the carrier is within half a grid step of the template,
        // so a sub-block sees no carrier-phase drift worth the name.
        let tied = self.policy.carrier_tied_to_clock;
        let bin_ppm = self.bank.bin_hz() / pa.profile.centre_hz * 1e6;
        let e0 = if tied {
            match sfo_prior_ppm {
                Some(prior) if (prior - cand.sfo_hint_ppm).abs() <= bin_ppm => prior,
                _ => cand.sfo_hint_ppm,
            }
        } else {
            cand.sfo_hint_ppm
        } * 1e-6;
        let s0 = cand.lag - (r + 4) as f64;
        let n_z = pa.len + 2 * r as usize + 8;
        let a0 = s0.floor() as isize - 2;
        let span = a0..a0 + (n_z as f64 * (1.0 + e0)).ceil() as isize + 6;
        let steady: Vec<f32>;
        let (raw, f0, drift, window): (Vec<f32>, f64, f64, &[f32]) = if tied {
            (span.map(|n| sample(window, n)).collect(), 0.0, 0.0, window)
        } else {
            // A carrier that moves by several Hz within the SF cancels in
            // the blocks: its rate is taken out of the window first.
            let start = cand.lag + pa.sym0 * (1.0 + e0);
            let (f0, drift) = self.carrier_of(pa, window, start, e0, cand.offset_hz);
            let centre = start + self.half_sf(pa, e0);
            steady = without_drift(cache.analytic(), span.clone(), centre, drift);
            // Moved down by f0: real part of the analytic window times
            // exp(-j 2 pi f0 n / fs).
            let an = cache.analytic();
            let w = -2.0 * std::f64::consts::PI * f0 / AUDIO_RATE as f64;
            let raw = span
                .map(|n| {
                    if n >= 0 && (n as usize) < an.len() {
                        let phase = w * n as f64 + drift_phase(n as f64 - centre, drift);
                        (an[n as usize] * Complex64::from_polar(1.0, phase)).re as f32
                    } else {
                        0.0
                    }
                })
                .collect();
            (raw, f0, drift, &steady)
        };
        let z: Vec<f32> = (0..n_z)
            .map(|i| interp(&raw, s0 + i as f64 * (1.0 + e0) - a0 as f64))
            .collect();
        let loaded = pa.blocks.load(&z);
        let u0 = (r + 4) as f64;

        // Envelope peak per block: coarse grid (sps/4), fine grid (sps/16),
        // parabola. Carrier tied to the clock: over the whole SFO range.
        // Otherwise the SFO is the line's and the candidate was timed on
        // the symbol grid: within one symbol, so that a weak block cannot
        // lock on a sidelobe of its envelope.
        let h1 = sps / 4.0;
        let reach = if tied { pa.radius as f64 } else { sps };
        let n1 = (reach / h1).ceil() as isize;
        let coarse: Vec<Vec<Complex64>> = (-n1..=n1)
            .map(|i| loaded.correlate_all(u0 + i as f64 * h1))
            .collect();
        let h2 = sps / 16.0;
        // (centroid, envelope peak lag in z, weight, gain)
        let mut blocks: Vec<(usize, f64, f64, f64)> = Vec::with_capacity(m);
        for b in 0..m {
            let mags: Vec<f64> = coarse.iter().map(|c| c[b].norm()).collect();
            let i = (0..mags.len()).max_by(|&p, &q| mags[p].total_cmp(&mags[q]))?;
            if i == 0 || i + 1 == mags.len() {
                continue;
            }
            let ub = u0 + (i as isize - n1) as f64 * h1;
            let fine: Vec<f64> = (-4..=4)
                .map(|k| loaded.correlate(b, ub + k as f64 * h2).norm())
                .collect();
            let k = (0..fine.len()).max_by(|&p, &q| fine[p].total_cmp(&fine[q]))?;
            if k == 0 || k + 1 == fine.len() {
                continue;
            }
            let u = ub + (k as f64 - 4.0 + parabolic_peak(fine[k - 1], fine[k], fine[k + 1])) * h2;
            let c = loaded.correlate(b, u).norm();
            let e = pa.blocks.energy(b);
            blocks.push((b, u, c * c / e, c / e));
        }
        // Blocks far weaker than the strongest carry no signal.
        let g_max = blocks.iter().map(|b| b.3).fold(0.0, f64::max);
        blocks.retain(|b| b.3 >= BLOCK_GAIN_MIN * g_max);
        if blocks.len() < m / 2 + 1 {
            return None;
        }
        let env: Vec<(f64, f64, f64)> = blocks
            .iter()
            .map(|&(b, u, w, _)| (pa.centres[b], u, w))
            .collect();
        // Not tied: z is resampled by the step-1 SFO, the slope is fixed
        // to 0 there and only the intercept is fitted.
        let (ua, er, env_res) = if tied {
            weighted_line_fit(&env)
        } else {
            weighted_mean_fit(&env)
        };
        if env_res > MAX_RESIDUAL_SYM * sps {
            return None;
        }

        let (ub, eb, residual) = if tied {
            phase_refined_line(pa, &loaded, &blocks, ua, er)
        } else {
            (ua, er, env_res)
        };

        // Back to window coordinates.
        let intercept = s0 + ub * (1.0 + e0);
        let slope = (1.0 + eb) * (1.0 + e0) - 1.0;
        if slope.abs() > 1.25 * SFO_MAX_PPM * 1e-6 {
            return None;
        }
        let start = intercept + pa.sym0 * (1.0 + slope);
        // Step 3: the known symbols read on the fitted symbol grid,
        // downmixed at the carrier of the symbols (centre / (1 + e), the
        // carrier part of the clock offset) plus f0: their phase slope is
        // the rest of the CFO.
        let cfo_hz = if tied {
            0.0
        } else {
            f0 + self.fine_cfo(pa, window, start, slope, f0)?
        };
        let ctrl = self.ctrl_check(pa, window, start, slope, cfo_hz);
        if ctrl.is_some_and(|c| !self.accepts(pa.profile, &c)) {
            return None;
        }
        Some(Detection {
            profile: pa.profile,
            start,
            sfo_ppm: slope * 1e6,
            cfo_hz,
            drift_hz_per_s: drift,
            ratio: cand.ratio,
            rho: cand.rho,
            fit_residual: residual,
            blocks_used: blocks.len(),
            ctrl,
            template_inside: intercept >= 0.0
                && intercept + pa.len as f64 * (1.0 + slope) <= window.len() as f64,
        })
    }

    /// The CTRL is one of the superframes looked for.
    pub(super) fn accepts(&self, profile: &Profile, c: &CtrlPayload) -> bool {
        c.profile_index == profile.index
            && match self.wanted {
                Wanted::Format(f) => c.format == f,
                Wanted::Connected => matches!(c.format, CtrlFormat::Connected { .. }),
            }
    }

    /// Half the length of an SF (samples).
    pub(super) fn half_sf(&self, pa: &ProfileAcq, eps: f64) -> f64 {
        0.5 * (pa.profile.l_sf() * pa.profile.sps) as f64 * (1.0 + eps)
    }

    /// Carrier offset (Hz) at the centre of the SF at `start` in `window`
    /// and its rate (Hz/s), from an offset `f0` within [`LINE_SPAN_HZ`].
    fn carrier_of(
        &self,
        pa: &ProfileAcq,
        window: &[f32],
        start: f64,
        eps: f64,
        f0: f64,
    ) -> (f64, f64) {
        let margin = (pa.taps.len() / 2 + pa.profile.sps) as f64;
        let a = (start - margin).floor() as isize;
        let b = (start + 2.0 * self.half_sf(pa, eps) + margin).ceil() as isize;
        let seg: Vec<f32> = (a..b).map(|n| sample(window, n)).collect();
        let fc = pa.profile.centre_hz / (1.0 + eps) + f0;
        let y = matched_filter(&downmix(&seg, fc), &pa.taps);
        let (f, drift) = self.carrier_line(pa, &y, a as f64, start, eps, 0.0);
        (f0 + f, drift)
    }

    /// Straight line of the carrier over the SF at `start`, on the
    /// matched-filter output `y` (`y[0]` at window position `first`):
    /// (offset at the SF centre, Hz; rate, Hz/s) that maximise the metric
    /// of the detection, `sum_p |c_p|^2` over `m_det` parts. The known
    /// symbols are summed once in [`LINE_SUMS`] short groups, the grid runs
    /// on those sums. `start` may be off by half a symbol, the offset lies
    /// within [`LINE_SPAN_HZ`] of `f`.
    pub(super) fn carrier_line(
        &self,
        pa: &ProfileAcq,
        y: &[Complex64],
        first: f64,
        start: f64,
        eps: f64,
        f: f64,
    ) -> (f64, f64) {
        let l_sf = pa.profile.l_sf();
        let sps = pa.profile.sps as f64;
        let fs = AUDIO_RATE as f64;
        let t = sps * (1.0 + eps);
        let half = self.half_sf(pa, eps);
        let part = LINE_SUMS / self.policy.m_det;
        // `f` is taken out before the sums: the grid is around it.
        let w = -2.0 * std::f64::consts::PI * f / fs;
        // (time from the SF centre, s; correlation) per group.
        let sums = |u: f64| -> Vec<(f64, Complex64)> {
            let mut acc = vec![(0.0f64, 0usize, Complex64::new(0.0, 0.0)); LINE_SUMS];
            for &(n, s) in &pa.known {
                let g = &mut acc[n * LINE_SUMS / l_sf];
                let pos = n as f64 * t;
                g.0 += (pos - half) / fs;
                g.1 += 1;
                let turn = w * (pos - half);
                g.2 += s.conj()
                    * interp_complex(y, start + u + pos - first)
                    * Complex64::from_polar(1.0, turn);
            }
            acc.into_iter()
                .map(|(x, n, c)| (x / n.max(1) as f64, c))
                .collect()
        };
        let power = |c: &[(f64, Complex64)], f: f64, r: f64| -> f64 {
            c.chunks(part)
                .map(|p| {
                    p.iter()
                        .map(|&(x, v)| {
                            let turns = (f + 0.5 * r * x) * x;
                            v * Complex64::from_polar(1.0, -2.0 * std::f64::consts::PI * turns)
                        })
                        .sum::<Complex64>()
                        .norm_sqr()
                })
                .sum()
        };
        // (metric, offset, rate): a coarse grid, then a fine one around it.
        let mut best = (0.0, 0.0, 0.0);
        for q in -2..=2 {
            let c = sums(q as f64 * sps / 4.0);
            let mut top = (0.0, 0.0, 0.0);
            let grids = [
                (LINE_SPAN_HZ, self.policy.cfo_rate_max_hz_per_s, LINE_STEP),
                (LINE_STEP, LINE_STEP, LINE_STEP / 8.0),
            ];
            for (span_f, span_r, step) in grids {
                let (_, f1, r1) = top;
                let (nf, nr) = ((span_f / step) as isize, (span_r / step) as isize);
                for i in -nf..=nf {
                    for j in -nr..=nr {
                        let (x, r) = (f1 + i as f64 * step, r1 + j as f64 * step);
                        let p = power(&c, x, r);
                        if p > top.0 {
                            top = (p, x, r);
                        }
                    }
                }
            }
            if top.0 > best.0 {
                best = top;
            }
        }
        (f + best.1, best.2)
    }

    /// Decode the CTRL payload on the symbol grid `start + n sps (1 + eps)`,
    /// derotated by `cfo_hz`.
    pub(super) fn ctrl_check(
        &self,
        pa: &ProfileAcq,
        window: &[f32],
        start: f64,
        eps: f64,
        cfo_hz: f64,
    ) -> Option<CtrlPayload> {
        let p = pa.profile;
        let t = p.sps as f64 * (1.0 + eps);
        let half = (pa.taps.len() / 2) as isize;
        let a = start.floor() as isize - half - 8;
        let b = (start + CTRL_SYMS as f64 * t).ceil() as isize + half + 8;
        let seg: Vec<f32> = (a..b).map(|n| sample(window, n)).collect();
        let y = matched_filter(&downmix(&seg, p.centre_hz + cfo_hz), &pa.taps);
        let ys: Vec<Complex64> = (0..CTRL_SYMS)
            .map(|n| interp_complex(&y, start + n as f64 * t - a as f64))
            .collect();
        let num: Complex64 = ys[..CTRL_SYNC_SYMS]
            .iter()
            .zip(&pa.sync)
            .map(|(y, s)| y * s.conj())
            .sum();
        let den: f64 = pa.sync.iter().map(|s| s.norm_sqr()).sum();
        let g = num / den;
        if g.norm() == 0.0 {
            return None;
        }
        let r = p.r_out();
        let z: Vec<Complex64> = ys[CTRL_SYNC_SYMS..].iter().map(|y| y / (g * r)).collect();
        let q = qpsk_gray();
        let bits = q.symbols_to_bits(&q.slice_nearest(&z));
        CtrlPayload::from_coded_bits(&bits).ok().map(|(c, _)| c)
    }

    /// Step 3 (spec section 8): carrier offset (Hz) left after downmixing
    /// at `centre / (1 + eps) + f0`.
    fn fine_cfo(
        &self,
        pa: &ProfileAcq,
        window: &[f32],
        start: f64,
        eps: f64,
        f0: f64,
    ) -> Option<f64> {
        let p = pa.profile;
        let t = p.sps as f64 * (1.0 + eps);
        let half = (pa.taps.len() / 2) as isize;
        let a = start.floor() as isize - half - 8;
        let b = (start + p.l_sf() as f64 * t).ceil() as isize + half + 8;
        let seg: Vec<f32> = (a..b).map(|n| sample(window, n)).collect();
        let fc = p.centre_hz / (1.0 + eps) + f0;
        let y = matched_filter(&downmix(&seg, fc), &pa.taps);
        self.fine_cfo_on(pa, &y, a as f64, start, eps, 0.0)
    }

    /// Carrier offset (Hz) left on the matched-filter output `y` (`y[0]` at
    /// window position `first`) once `f` is removed, from the phases of the
    /// known symbols read on the grid `start + n sps (1 + eps)`, in
    /// `cfo_blocks` blocks of equal duration. Blocks far weaker than the
    /// strongest (outside the window, dropout) are left out; `None` when
    /// fewer than half remain.
    pub(super) fn fine_cfo_on(
        &self,
        pa: &ProfileAcq,
        y: &[Complex64],
        first: f64,
        start: f64,
        eps: f64,
        f: f64,
    ) -> Option<f64> {
        let nb = self.policy.cfo_blocks;
        let l_sf = pa.profile.l_sf();
        let t = pa.profile.sps as f64 * (1.0 + eps);
        let w = -2.0 * std::f64::consts::PI * f / AUDIO_RATE as f64;
        // (block, position sum, count, correlation)
        let mut acc = vec![(0.0f64, 0usize, Complex64::new(0.0, 0.0)); nb];
        for &(n, s) in &pa.known {
            let pos = start + n as f64 * t - first;
            let k = (n * nb / l_sf).min(nb - 1);
            acc[k].0 += pos;
            acc[k].1 += 1;
            acc[k].2 += s.conj() * interp_complex(y, pos) * Complex64::from_polar(1.0, w * pos);
        }
        // Gain per known symbol: block 0 also holds the 32 CTRL sync
        // symbols.
        let gain = |b: &(f64, usize, Complex64)| {
            if b.1 > 0 {
                b.2.norm() / b.1 as f64
            } else {
                0.0
            }
        };
        let g_max = acc.iter().map(gain).fold(0.0, f64::max);
        let pts: Vec<(usize, f64, Complex64, f64)> = acc
            .iter()
            .enumerate()
            .filter(|(_, b)| g_max > 0.0 && gain(b) >= BLOCK_GAIN_MIN * g_max)
            .map(|(k, b)| (k, b.0 / b.1 as f64, b.2, b.2.norm_sqr()))
            .collect();
        if pts.len() < nb / 2 {
            return None;
        }
        Some(phase_slope(&pts) * AUDIO_RATE as f64)
    }
}

/// Phase (rad) that takes a carrier rate of `drift` Hz/s out, `n` samples
/// from the instant whose frequency is kept.
pub(super) fn drift_phase(n: f64, drift: f64) -> f64 {
    let t = n / AUDIO_RATE as f64;
    -std::f64::consts::PI * drift * t * t
}

/// The samples `span` of the analytic window `an`, the carrier rate taken
/// out around `centre`, as a real window (0 outside `span`).
fn without_drift(an: &[Complex64], span: Range<isize>, centre: f64, drift: f64) -> Vec<f32> {
    let mut out = vec![0.0f32; an.len()];
    let a = span.start.clamp(0, an.len() as isize) as usize;
    let b = span.end.clamp(0, an.len() as isize) as usize;
    for (n, (o, v)) in (a..b).zip(out[a..b].iter_mut().zip(&an[a..b])) {
        let phase = drift_phase(n as f64 - centre, drift);
        *o = (v * Complex64::from_polar(1.0, phase)).re as f32;
    }
    out
}

/// Carrier-phase refinement of the envelope line `u = ua + er x` (carrier
/// tied to the clock): at lag u, c_m has phase psi + w_c (u - u_m) (u_m:
/// true block position, psi: common channel phase), so each block position
/// is the envelope line corrected by its phase deviation from the common
/// phase. The deviation is resolved inside the SF (|envelope error| << half
/// a carrier period); nothing is unwrapped across SFs. Returns the refitted
/// line and its residual.
fn phase_refined_line(
    pa: &ProfileAcq,
    loaded: &LoadedSegment,
    blocks: &[(usize, f64, f64, f64)],
    ua: f64,
    er: f64,
) -> (f64, f64, f64) {
    let wc = 2.0 * std::f64::consts::PI * pa.profile.centre_hz / AUDIO_RATE as f64;
    let on_line: Vec<(f64, f64, f64, Complex64)> = blocks
        .iter()
        .map(|&(b, _, w, _)| {
            let x = pa.centres[b];
            let u = ua + er * x;
            (x, u, w, loaded.correlate(b, u))
        })
        .collect();
    let psi = on_line
        .iter()
        .map(|&(_, _, w, c)| c / c.norm() * w)
        .sum::<Complex64>()
        .arg();
    let pts: Vec<(f64, f64, f64)> = on_line
        .iter()
        .map(|&(x, u, w, c)| {
            let d = (c * Complex64::from_polar(1.0, -psi)).arg();
            (x, u - d / wc, w)
        })
        .collect();
    weighted_line_fit(&pts)
}

/// Frequency (cycles per sample) of the carrier phases of consecutive
/// blocks `(block index, position, correlation, weight)`: a first
/// estimate from the phase steps between neighbouring blocks
/// (unambiguous for steps under pi), then the phases unwrapped around it
/// and a weighted line fitted. Nothing is unwrapped beyond the points
/// given (one SF).
fn phase_slope(pts: &[(usize, f64, Complex64, f64)]) -> f64 {
    use std::f64::consts::PI;
    // Neighbouring blocks only (a dropped block would double the step).
    let mut acc = Complex64::new(0.0, 0.0);
    let mut dx = 0.0;
    let mut steps = 0usize;
    for w in pts.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if b.0 == a.0 + 1 {
            acc += b.2 * a.2.conj();
            dx += b.1 - a.1;
            steps += 1;
        }
    }
    let f1 = if steps > 0 && dx > 0.0 {
        acc.arg() / (2.0 * PI * dx / steps as f64)
    } else {
        0.0
    };
    let rot: Vec<(f64, Complex64, f64)> = pts
        .iter()
        .map(|&(_, p, c, w)| (p, c * Complex64::from_polar(1.0, -2.0 * PI * f1 * p), w))
        .collect();
    let psi = rot
        .iter()
        .map(|&(_, c, w)| c / c.norm() * w)
        .sum::<Complex64>();
    let line: Vec<(f64, f64, f64)> = rot
        .iter()
        .map(|&(p, c, w)| (p, (c * psi.conj()).arg(), w))
        .collect();
    let (_, s, _) = weighted_line_fit(&line);
    f1 + s / (2.0 * PI)
}

/// Weighted mean of `y` over `(x, y, w)` points, as a line of slope 0:
/// `(mean, 0, weighted RMS residual)`.
pub(super) fn weighted_mean_fit(pts: &[(f64, f64, f64)]) -> (f64, f64, f64) {
    let sw: f64 = pts.iter().map(|p| p.2).sum();
    let a = pts.iter().map(|p| p.2 * p.1).sum::<f64>() / sw;
    let res = (pts.iter().map(|p| p.2 * (p.1 - a).powi(2)).sum::<f64>() / sw).sqrt();
    (a, 0.0, res)
}

/// Weighted least-squares line `y = a + s x` through `(x, y, w)` points:
/// `(a, s, weighted RMS residual)`.
fn weighted_line_fit(pts: &[(f64, f64, f64)]) -> (f64, f64, f64) {
    let sw: f64 = pts.iter().map(|p| p.2).sum();
    let xm = pts.iter().map(|p| p.2 * p.0).sum::<f64>() / sw;
    let ym = pts.iter().map(|p| p.2 * p.1).sum::<f64>() / sw;
    let sxx: f64 = pts.iter().map(|p| p.2 * (p.0 - xm).powi(2)).sum();
    let sxy: f64 = pts.iter().map(|p| p.2 * (p.0 - xm) * (p.1 - ym)).sum();
    let s = sxy / sxx;
    let a = ym - s * xm;
    let res = (pts
        .iter()
        .map(|p| p.2 * (p.1 - a - s * p.0).powi(2))
        .sum::<f64>()
        / sw)
        .sqrt();
    (a, s, res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::family::{FM_FAMILY, QO100_FAMILY};

    #[test]
    fn line_fit_recovers_line() {
        let pts: Vec<(f64, f64, f64)> = [0.0, 1.0, 2.0, 3.0]
            .iter()
            .map(|&x| (x * 1000.0, 5.0 + 2e-4 * x * 1000.0, 1.0 + x))
            .collect();
        let (a, s, r) = weighted_line_fit(&pts);
        assert!((a - 5.0).abs() < 1e-9 && (s - 2e-4).abs() < 1e-12 && r < 1e-9);
    }

    #[test]
    #[should_panic(expected = "more than one channel family")]
    fn families_are_never_mixed() {
        Acquirer::new([&FM_FAMILY.profiles[0], &QO100_FAMILY.profiles[0]]);
    }

    #[test]
    fn template_holds_sync_and_pilots_only() {
        for p in FM_FAMILY.profiles {
            let t = template_symbols(p);
            assert_eq!(t.len(), p.l_sf());
            let n_known = t.iter().filter(|s| s.norm() > 0.0).count();
            assert_eq!(
                n_known,
                CTRL_SYNC_SYMS + superframe_map(p, false).n_pilots()
            );
            assert!(t[CTRL_SYNC_SYMS..CTRL_SYMS].iter().all(|s| s.norm() == 0.0));
        }
    }

    #[test]
    fn bands_fit_the_audio_channel() {
        // 400-2400 Hz at 1500 Bd; at the fastest rate (300-3500 Hz nominal)
        // the margin still keeps the band above 200 Hz and below 3600 Hz.
        for p in FM_FAMILY.profiles {
            let (lo, hi) = correlation_band(p);
            assert!(
                lo > 200.0 && hi < 3600.0,
                "{} at {} Bd: {lo}..{hi}",
                p.name,
                p.symbol_rate()
            );
            if p.sps == 32 {
                assert!(lo > 400.0 && hi < 2400.0, "{}: {lo}..{hi}", p.name);
            }
        }
    }
}

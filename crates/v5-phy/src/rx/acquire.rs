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
//!    `acquisition::cfo`, band-power template over centre +-
//!    `cfo_search_hz`); otherwise the offset is exactly 0. The frequency
//!    hypotheses of a profile form a grid around that centre: step
//!    `0.52 / T_sub` (half a step costs <= 1 dB, `T_sub` = template length
//!    / `m_det`), span `cfo_grid_span_hz` plus the carrier part of the
//!    clock offset, `fc * SFO_MAX_PPM`. When the carrier is not tied to
//!    the clock (QO-100), the symbol-rate line of each distinct rate
//!    (`v5-dsp` `acquisition::rate_line`, squared envelope of the matched
//!    filter output, band moved by the coarse CFO) selects the profiles to
//!    correlate: those whose line ratio reaches the policy's `line_k`, plus
//!    those whose start the caller predicts. A window without a line runs
//!    no correlation. The line position is the SFO of the window.
//!    When the caller is following a burst ([`BurstPrior`], carrier not
//!    tied to the clock), its profile alone is correlated first, on a
//!    grid of +-`cfo_track_span_hz` around the CFO of its last SF. If
//!    every next SF of the burst that the window should show is found
//!    there ([`Acquirer::follows`]), the other profiles of that symbol
//!    rate are not correlated; if one is missing, they all are, on the
//!    full grid, as in a window without prior. Once the burst signals its
//!    end (LAST_SF, EOT), they are selected by the symbol-rate line of
//!    what follows that end only: the line of the burst itself announces
//!    nothing new. The prior is thus checked by the window itself, never
//!    trusted.
//!    A predicted start selects its profile only while it lies in the
//!    window.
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
//!    winning hypothesis and resampled by the line SFO (the caller's SFO
//!    prior for a profile selected only by a predicted start).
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
//!    with another `profile_index` rejects the detection; a CTRL that does
//!    not decode leaves it in place with `ctrl = None` (no equaliser here).
//!
//! Conventions: window sample `n` is `window[n]`. `start` is the position
//! of the centre of CTRL sync symbol 0; symbol `n` of the SF is centred at
//! `start + n * sps * (1 + sfo_ppm * 1e-6)`. The channel group delay is
//! part of `start`.

use std::cell::OnceCell;
use v5_dsp::acquisition::cfo::{coarse_psd, estimate_coarse_cfo_from_psd, CfoBand};

use v5_dsp::acquisition::fd_acquire::{
    max_grid_step_hz, parabolic_peak, BandTemplate, CorrelationBank, CorrelationTrace,
    FractionalCorrelator, LoadedSegment,
};
use v5_dsp::acquisition::rate_line::{RateBand, RateLine, WindowSpectrum};
use v5_dsp::constellation::qpsk_gray;
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::{interp, interp_complex};
use v5_dsp::rrc::rrc_taps;
use v5_dsp::types::{Complex64, AUDIO_RATE};

use crate::ctrl::{CtrlPayload, FLAG_EOT, FLAG_LAST_SF, FLAG_META};
use crate::family::{family, CarrierPolicy};
use crate::modulate::{shape_symbols, symbol0_sample};
use crate::pn::{ctrl_sync, pilot_sequence};
use crate::profile::{Profile, CTRL_SYMS, CTRL_SYNC_SYMS, RRC_SPAN_SYM};
use crate::superframe::{superframe_map, SymbolKind};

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
const BLOCK_GAIN_MIN: f64 = 0.25;

/// Largest weighted RMS residual of the envelope timing line, in symbols.
const MAX_RESIDUAL_SYM: f64 = 0.25;

/// Fewest trace lags a sidelobe median is taken over. With fewer left once
/// +-1 SF around a candidate is excluded (window under ~2.5 SF), the
/// median of the whole trace is used.
const MIN_SIDELOBE_LAGS: usize = 256;

/// Part of the template that must lie inside the window for a followed
/// burst's next SF to be required there ([`Acquirer::follows`]): a majority
/// of the sub-blocks (the timing fit needs it) with a margin of one block.
/// An SF is whole in a later window anyway, where it is required.
const FOLLOW_INSIDE_MIN: f64 = 0.75;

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
    let map = superframe_map(profile, false);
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

/// The burst the caller is following, as its last decoded superframe
/// leaves it: a hint, checked against the window ([`Acquirer::follows`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BurstPrior {
    pub profile_index: u8,
    /// Predicted position of the next SF (centre of CTRL sync symbol 0),
    /// or of the end of the burst once `ended`: window sample in the
    /// acquisition, stream sample in [`Prior`](crate::rx::window::Prior).
    pub next: f64,
    /// The last SF signalled the end of the burst (LAST_SF or EOT).
    pub ended: bool,
    /// SFO of the last SF (ppm).
    pub sfo_ppm: f64,
    /// CFO of the last SF (Hz, as [`Detection::cfo_hz`]).
    pub cfo_hz: f64,
}

/// What [`Acquirer::acquire_with_prior`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Acquisition {
    /// Superframes, sorted by start.
    pub detections: Vec<Detection>,
    /// The burst of the [`BurstPrior`] was found to go on, or to end with
    /// nothing behind it: the other profiles of its symbol rate were not
    /// searched.
    pub followed: bool,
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
struct ProfileAcq {
    profile: &'static Profile,
    /// Template length (samples).
    len: usize,
    /// Template sample of the centre of CTRL sync symbol 0.
    sym0: f64,
    /// L_SF in samples (without META).
    l_sf: usize,
    blocks: FractionalCorrelator,
    /// Energy centroid of each sub-block (template samples).
    centres: Vec<f64>,
    /// Sub-block search radius around the coarse peak (samples).
    radius: usize,
    taps: Vec<f64>,
    sync: Vec<Complex64>,
    /// Known symbols of the template (CTRL sync and pilots): (SF symbol
    /// index, symbol).
    known: Vec<(usize, Complex64)>,
}

impl ProfileAcq {
    fn new(profile: &'static Profile) -> (Self, Vec<f32>) {
        let known = template_symbols(profile);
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
            l_sf: profile.l_sf() * profile.sps,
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
    profiles: Vec<ProfileAcq>,
    bank: CorrelationBank,
    /// Carrier policy of the profiles' family.
    policy: CarrierPolicy,
    /// Distinct occupied bands of the profiles (coarse CFO search).
    cfo_bands: Vec<CfoBand>,
    /// Index in `cfo_bands` of each profile's band.
    band_of: Vec<usize>,
    /// Distinct symbol rates of the profiles (symbol-rate line), nominal
    /// centres.
    rate_bands: Vec<RateBand>,
    /// Index in `rate_bands` of each profile's rate.
    rate_of: Vec<usize>,
}

/// Per-window data computed once, on first use: the window spectrum
/// (symbol-rate lines) and its analytic signal (frequency moves of the
/// candidates' segments).
struct WindowCache<'a> {
    window: &'a [f32],
    spec: OnceCell<WindowSpectrum>,
    analytic: OnceCell<Vec<Complex64>>,
}

impl<'a> WindowCache<'a> {
    fn new(window: &'a [f32]) -> Self {
        Self {
            window,
            spec: OnceCell::new(),
            analytic: OnceCell::new(),
        }
    }

    fn spec(&self) -> &WindowSpectrum {
        self.spec.get_or_init(|| WindowSpectrum::new(self.window))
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
    /// to the clock: the symbol-rate line (or the caller's prior for a
    /// profile selected only by an expected start).
    sfo_ppm: Vec<f64>,
}

/// What a window shows of the followed burst.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Course {
    /// Every SF due in the window is there, the burst is not over.
    GoesOn,
    /// The burst ends at this window position (EOT included).
    Ends(f64),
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
fn median_positive(v: impl Iterator<Item = f32>) -> (f64, usize) {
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
        let (profiles, templates): (Vec<ProfileAcq>, Vec<Vec<f32>>) =
            profiles.into_iter().map(ProfileAcq::new).unzip();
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
        }
    }

    /// Carrier policy of the searched family.
    pub fn policy(&self) -> &CarrierPolicy {
        &self.policy
    }

    /// Hypothesis grid of the `i`-th profile searched: (step Hz, count).
    pub fn hypothesis_grid(&self, i: usize) -> (f64, usize) {
        (self.bank.step_hz(i), self.bank.hypotheses(i))
    }

    /// Coarse CFO (Hz) the hypothesis grid of each profile is centred on in
    /// `window`, in bank order: one estimate per distinct occupied band,
    /// exactly 0 when the policy searches no CFO.
    pub fn coarse_cfo(&self, window: &[f32]) -> Vec<f64> {
        let zeros = || vec![0.0; self.profiles.len()];
        if self.policy.cfo_search_hz <= 0.0 {
            return zeros();
        }
        let Some(psd) = coarse_psd(window) else {
            return zeros();
        };
        let est: Vec<f64> = self
            .cfo_bands
            .iter()
            .map(|b| estimate_coarse_cfo_from_psd(&psd, b))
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
        self.lines_of(&WindowCache::new(window), coarse)
    }

    fn lines_of(&self, w: &WindowCache, coarse: &[f64]) -> Vec<RateLine> {
        if self.policy.carrier_tied_to_clock {
            return Vec::new();
        }
        let mut lines: Vec<Option<RateLine>> = vec![None; self.rate_bands.len()];
        self.rate_of
            .iter()
            .zip(coarse)
            .map(|(&r, &c)| *lines[r].get_or_insert_with(|| self.line_of(w, r, c)))
            .collect()
    }

    /// Symbol-rate line of rate `r`, its band moved by `cfo_hz`.
    fn line_of(&self, w: &WindowCache, r: usize, cfo_hz: f64) -> RateLine {
        let b = self.rate_bands[r];
        let band = RateBand {
            center_hz: b.center_hz + cfo_hz,
            ..b
        };
        w.spec().rate_line(&band, LINE_SEARCH * SFO_MAX_PPM * 1e-6)
    }

    /// Step 1 (spec section 8): coarse CFO, then, when the carrier is not
    /// tied to the clock, the profiles whose rate line is on air or whose
    /// start the caller predicts, with their SFO.
    fn select(
        &self,
        w: &WindowCache,
        sfo_prior_ppm: Option<f64>,
        expected: &[ExpectedStart],
    ) -> Selection {
        let coarse = self.coarse_cfo(w.window);
        let n = self.profiles.len();
        if self.policy.carrier_tied_to_clock {
            return Selection {
                coarse,
                span: vec![Some(f64::INFINITY); n],
                sfo_ppm: vec![0.0; n],
            };
        }
        let prior = sfo_prior_ppm.filter(|p| p.abs() <= SFO_MAX_PPM);
        let lines = self.lines_of(w, &coarse);
        let (span, sfo_ppm) = self
            .profiles
            .iter()
            .zip(&lines)
            .map(|(pa, l)| {
                let on = l.ratio >= self.policy.line_k;
                // An SF that starts before the window is not decoded from it.
                let predicted = expected.iter().any(|e| {
                    e.profile_index == pa.profile.index
                        && (0.0..w.window.len() as f64).contains(&(e.start - pa.sym0))
                });
                let sfo = if on {
                    l.sfo * 1e6
                } else {
                    prior.unwrap_or(l.sfo * 1e6)
                };
                ((on || predicted).then_some(f64::INFINITY), sfo)
            })
            .unzip();
        Selection {
            coarse,
            span,
            sfo_ppm,
        }
    }

    /// The template of the followed burst alone, on the narrow grid around
    /// its last CFO; SFO from the line of its rate, or the burst's when the
    /// line is not on air. Returns its slot and the selection; `None` when
    /// the carrier is tied to the clock (no CFO grid to narrow), the
    /// profile is not searched, or the window is past the burst: the next
    /// SF due starts before it, or the last SF of an ended burst does.
    fn select_burst(&self, w: &WindowCache, b: &BurstPrior) -> Option<(usize, Selection)> {
        if self.policy.carrier_tied_to_clock {
            return None;
        }
        let n = self.profiles.len();
        let slot = self
            .profiles
            .iter()
            .position(|pa| pa.profile.index == b.profile_index)?;
        let pa = &self.profiles[slot];
        let first = if b.ended {
            b.next - (pa.len + EOT_SYMS * pa.profile.sps) as f64
        } else {
            b.next - pa.sym0
        };
        if first < 0.0 {
            return None;
        }
        // The grid is around the profile centre: the CFO plus the carrier
        // part of the clock offset.
        let fc = self.profiles[slot].profile.centre_hz;
        let centre = b.cfo_hz + fc / (1.0 + b.sfo_ppm * 1e-6) - fc;
        let line = self.line_of(w, self.rate_of[slot], centre);
        let sfo = if line.ratio >= self.policy.line_k {
            line.sfo * 1e6
        } else {
            b.sfo_ppm
        };
        let mut sel = Selection {
            coarse: vec![0.0; n],
            span: vec![None; n],
            sfo_ppm: vec![0.0; n],
        };
        sel.coarse[slot] = centre;
        sel.span[slot] = Some(self.policy.cfo_track_span_hz);
        sel.sfo_ppm[slot] = sfo;
        Some((slot, sel))
    }

    /// What the detections `found` of the followed burst's profile (bank
    /// slot `slot`) show of the burst in a window of `len` samples: walking
    /// from the predicted next SF, every SF with [`FOLLOW_INSIDE_MIN`] of
    /// its template inside must be there, on the grid the CTRLs give
    /// (either SF length after an SF whose CTRL did not decode), up to the
    /// end of the window or the SF that signals the end of the burst;
    /// `None` if one is missing. What precedes the predicted SF was in the
    /// windows the burst was decoded from.
    fn follows(
        &self,
        slot: usize,
        len: usize,
        b: &BurstPrior,
        found: &[Detection],
    ) -> Option<Course> {
        if b.ended {
            return Some(Course::Ends(b.next));
        }
        let pa = &self.profiles[slot];
        let tol = expected_tolerance(pa.profile);
        // Shortest possible start first.
        let mut next = vec![b.next];
        loop {
            let first = next[0] - pa.sym0;
            if first + FOLLOW_INSIDE_MIN * pa.len as f64 > len as f64 {
                return Some(Course::GoesOn);
            }
            let d = found
                .iter()
                .find(|d| next.iter().any(|n| (d.start - n).abs() <= tol))?;
            let (plain, meta) = (pa.profile.l_sf(), pa.profile.l_sf_meta());
            let lens = match d.ctrl {
                Some(c) if c.has_flag(FLAG_LAST_SF) || c.has_flag(FLAG_EOT) => {
                    return Some(Course::Ends(
                        d.symbol_position(symbols_to_end(pa.profile, &c)),
                    ));
                }
                Some(c) if c.has_flag(FLAG_META) => vec![meta],
                Some(_) => vec![plain],
                None => vec![plain, meta],
            };
            next = lens.into_iter().map(|l| d.symbol_position(l)).collect();
        }
    }

    /// Step 1 on what follows position `end` of `window`, for the profiles
    /// of rate `rate`; `None` when no SF of that rate has room to show.
    fn select_after(
        &self,
        window: &[f32],
        end: f64,
        rate: usize,
        sfo_prior_ppm: Option<f64>,
        expected: &[ExpectedStart],
    ) -> Option<Selection> {
        let cut = end.max(0.0) as usize;
        let shortest = self
            .profiles
            .iter()
            .zip(&self.rate_of)
            .filter(|(_, r)| **r == rate)
            .map(|(pa, _)| pa.len)
            .min()?;
        if cut as f64 + FOLLOW_INSIDE_MIN * shortest as f64 > window.len() as f64 {
            return None;
        }
        let expected: Vec<ExpectedStart> = expected
            .iter()
            .map(|e| ExpectedStart {
                start: e.start - cut as f64,
                ..*e
            })
            .collect();
        Some(self.select(&WindowCache::new(&window[cut..]), sfo_prior_ppm, &expected))
    }

    fn correlate_selection(&self, window: &[f32], sel: &Selection) -> Vec<CorrelationTrace> {
        self.bank.correlate_selected(window, &sel.coarse, &sel.span)
    }

    /// Correlation traces of `window`, one per profile in bank order, each
    /// on its hypothesis grid around [`coarse_cfo`](Self::coarse_cfo); empty
    /// for a profile that step 1 did not select.
    pub fn correlate(&self, window: &[f32]) -> Vec<CorrelationTrace> {
        self.correlate_selection(window, &self.select(&WindowCache::new(window), None, &[]))
    }

    /// Peaks of the traces whose peak/sidelobe ratio is at least
    /// `min_ratio`, before timing refinement and profile arbitration.
    pub fn candidates(&self, window: &[f32], min_ratio: f64) -> Vec<Candidate> {
        let sel = self.select(&WindowCache::new(window), None, &[]);
        let sel = &sel;
        self.correlate_selection(window, sel)
            .iter()
            .enumerate()
            .flat_map(|(slot, tr)| {
                self.trace_candidates(&self.profiles[slot], tr, min_ratio, &[])
                    .into_iter()
                    .map(move |c| self.with_line_sfo(c, sel, slot))
            })
            .collect()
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
        self.detect(window, self.policy.detection_k, None, None, &[])
            .detections
    }

    /// [`acquire`](Self::acquire) with hints from earlier windows. The SFO
    /// prior (ppm) is the starting point of the timing fit: with the
    /// carrier tied to the clock, only when it lies within one bank bin of
    /// the candidate's frequency hypothesis; otherwise only for a profile
    /// whose rate line is not on air (selected by an expected start), when
    /// it lies within +-[`SFO_MAX_PPM`]. Near an expected start (same profile,
    /// within [`expected_tolerance`]) a peak needs the policy's `prior_k`
    /// instead of `detection_k`. The followed burst, if any, is searched
    /// first (module docs, step 2; carrier not tied to the clock only).
    /// Every detection check still runs; peaks elsewhere are untouched.
    pub fn acquire_with_prior(
        &self,
        window: &[f32],
        sfo_prior_ppm: Option<f64>,
        burst: Option<&BurstPrior>,
        expected: &[ExpectedStart],
    ) -> Acquisition {
        self.detect(
            window,
            self.policy.detection_k,
            sfo_prior_ppm,
            burst,
            expected,
        )
    }

    /// [`acquire`](Self::acquire) with another peak/sidelobe threshold
    /// (threshold studies).
    pub fn acquire_with_threshold(&self, window: &[f32], k: f64) -> Vec<Detection> {
        self.detect(window, k, None, None, &[]).detections
    }

    fn detect(
        &self,
        window: &[f32],
        k: f64,
        sfo_prior_ppm: Option<f64>,
        burst: Option<&BurstPrior>,
        expected: &[ExpectedStart],
    ) -> Acquisition {
        let cache = WindowCache::new(window);
        let find = |sel: &Selection| self.find(&cache, sel, k, sfo_prior_ppm, expected);
        let mut sel = self.select(&cache, sfo_prior_ppm, expected);
        let mut dets = Vec::new();
        let mut followed = false;
        let course = burst.and_then(|b| {
            let (slot, narrow) = self.select_burst(&cache, b)?;
            let found = find(&narrow);
            let course = self.follows(slot, window.len(), b, &found)?;
            Some((slot, course, found))
        });
        if let Some((slot, course, found)) = course {
            let rate = self.rate_of[slot];
            let after = match course {
                Course::GoesOn => None,
                Course::Ends(end) => self.select_after(window, end, rate, sfo_prior_ppm, expected),
            };
            followed = true;
            for i in (0..self.profiles.len()).filter(|&i| self.rate_of[i] == rate) {
                sel.span[i] = None;
                if let Some(a) = &after {
                    sel.coarse[i] = a.coarse[i];
                    sel.span[i] = a.span[i];
                    sel.sfo_ppm[i] = a.sfo_ppm[i];
                }
                followed &= sel.span[i].is_none();
            }
            dets = found;
        }
        dets.extend(find(&sel));
        Acquisition {
            detections: arbitrate(dets),
            followed,
        }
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
        self.correlate_selection(cache.window, sel)
            .iter()
            .enumerate()
            .flat_map(|(slot, tr)| {
                let pa = &self.profiles[slot];
                // Expected template lags of this profile.
                let lags: Vec<f64> = expected
                    .iter()
                    .filter(|e| e.profile_index == pa.profile.index)
                    .map(|e| e.start - pa.sym0)
                    .collect();
                self.trace_candidates(pa, tr, k, &lags)
                    .into_iter()
                    .map(move |c| self.with_line_sfo(c, sel, slot))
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
        let f0 = if tied { 0.0 } else { cand.offset_hz };
        let s0 = cand.lag - (r + 4) as f64;
        let n_z = pa.len + 2 * r as usize + 8;
        let a0 = s0.floor() as isize - 2;
        let span = a0..a0 + (n_z as f64 * (1.0 + e0)).ceil() as isize + 6;
        let raw: Vec<f32> = if tied {
            span.map(|n| sample(window, n)).collect()
        } else {
            // Moved down by f0: real part of the analytic window times
            // exp(-j 2 pi f0 n / fs).
            let an = cache.analytic();
            let w = -2.0 * std::f64::consts::PI * f0 / AUDIO_RATE as f64;
            span.map(|n| {
                if n >= 0 && (n as usize) < an.len() {
                    (an[n as usize] * Complex64::from_polar(1.0, w * n as f64)).re as f32
                } else {
                    0.0
                }
            })
            .collect()
        };
        let z: Vec<f32> = (0..n_z)
            .map(|i| interp(&raw, s0 + i as f64 * (1.0 + e0) - a0 as f64))
            .collect();
        let loaded = pa.blocks.load(&z);
        let u0 = (r + 4) as f64;

        // Envelope peak per block: coarse grid (sps/4), fine grid (sps/16),
        // parabola.
        let h1 = sps / 4.0;
        let n1 = (pa.radius as f64 / h1).ceil() as isize;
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
        if ctrl.is_some_and(|c| c.profile_index != pa.profile.index) {
            return None;
        }
        Some(Detection {
            profile: pa.profile,
            start,
            sfo_ppm: slope * 1e6,
            cfo_hz,
            ratio: cand.ratio,
            rho: cand.rho,
            fit_residual: residual,
            blocks_used: blocks.len(),
            ctrl,
            template_inside: intercept >= 0.0
                && intercept + pa.len as f64 * (1.0 + slope) <= window.len() as f64,
        })
    }

    /// Decode the CTRL payload on the symbol grid `start + n sps (1 + eps)`,
    /// derotated by `cfo_hz`.
    fn ctrl_check(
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
    /// at `centre / (1 + eps) + f0`, from the phases of the known symbols
    /// read on the grid `start + n sps (1 + eps)`, in `cfo_blocks` blocks of
    /// equal duration. Blocks far weaker than the strongest (outside the
    /// window, dropout) are left out; `None` when fewer than half remain.
    fn fine_cfo(
        &self,
        pa: &ProfileAcq,
        window: &[f32],
        start: f64,
        eps: f64,
        f0: f64,
    ) -> Option<f64> {
        let p = pa.profile;
        let nb = self.policy.cfo_blocks;
        let l_sf = p.l_sf();
        let t = p.sps as f64 * (1.0 + eps);
        let half = (pa.taps.len() / 2) as isize;
        let a = start.floor() as isize - half - 8;
        let b = (start + l_sf as f64 * t).ceil() as isize + half + 8;
        let seg: Vec<f32> = (a..b).map(|n| sample(window, n)).collect();
        let fc = p.centre_hz / (1.0 + eps) + f0;
        let y = matched_filter(&downmix(&seg, fc), &pa.taps);
        // (block, position sum, count, correlation)
        let mut acc = vec![(0.0f64, 0usize, Complex64::new(0.0, 0.0)); nb];
        for &(n, s) in &pa.known {
            let pos = start + n as f64 * t - a as f64;
            let k = (n * nb / l_sf).min(nb - 1);
            acc[k].0 += pos;
            acc[k].1 += 1;
            acc[k].2 += s.conj() * interp_complex(&y, pos);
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
fn weighted_mean_fit(pts: &[(f64, f64, f64)]) -> (f64, f64, f64) {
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

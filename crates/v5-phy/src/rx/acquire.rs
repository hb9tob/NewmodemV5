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
//! 2. Correlation bank (`v5-dsp`): one forward FFT per overlap-save block
//!    shared by every profile, one band-limited product and one small
//!    inverse FFT per profile and frequency hypothesis. A clock offset `e`
//!    also moves the carrier by `-fc e` (0.28 Hz at 200 ppm), which over a
//!    3.8 s template would cancel the coherent sum: the hypotheses are
//!    whole-bin shifts of the shared window spectrum (about 65 ppm apart)
//!    and the best is kept. Output: metric `|c| / sqrt(E_t E_w)` on a
//!    decimated lag grid, `E_w` the in-band energy of the window.
//! 3. Detection. A candidate is the largest metric within +-L_SF/2 whose
//!    template centre lies inside the window and whose metric exceeds
//!    [`DETECTION_K`] times the sidelobe level: the median metric of the same
//!    trace, lags within +-1 SF of the candidate excluded ([`PRIOR_K`]
//!    instead near a start the caller predicted). At one position
//!    the profile with the higher peak/sidelobe ratio wins. A template
//!    that sticks out of the window sees zeros there: such an SF is found
//!    only if most of its sub-blocks (step 4) are inside, and is flagged
//!    `template_inside = false` so the caller reports it as partial.
//! 4. Timing and SFO, over +-[`SFO_MAX_PPM`]. The segment around the
//!    candidate is resampled by the SFO of the winning hypothesis (or by
//!    the caller's SFO prior when it falls within one bank bin of that
//!    hypothesis: the prior only narrows the starting point), and the
//!    template is split into M sub-blocks (contiguous symbol ranges,
//!    [`sub_block_count`]). Each block is correlated at fractional lags
//!    (exact band-limited interpolation from the segment spectrum) and its
//!    envelope peak refined by a parabola. A weighted least-squares line
//!    through (block energy centroid, peak lag) gives the timing; each block
//!    position is then refined by the carrier phase of its correlation
//!    relative to the common phase (the envelope peaks are biased by the
//!    neighbouring data symbols by ~0.3 sample, the phase is not), and the
//!    line refitted: intercept = timing, slope = SFO. The phase ambiguity
//!    (one carrier period, ~34 samples) is resolved inside the SF by the
//!    envelope line; nothing is unwrapped across SFs. Blocks whose gain is
//!    far below the strongest block's carry no signal (EOT block, carrier
//!    dropout) and are dropped; a majority of the blocks must remain and
//!    their envelope peaks agree on a line.
//! 5. CTRL check. The CTRL block is sampled on the fitted symbol grid
//!    (matched filter, cubic interpolation), gain and phase taken from the
//!    32 sync symbols, hard QPSK decisions, Golay + CRC. A CTRL that decodes
//!    with another `profile_index` rejects the detection; a CTRL that does
//!    not decode leaves it in place with `ctrl = None` (no equaliser here).
//!
//! Conventions: window sample `n` is `window[n]`. `start` is the position
//! of the centre of CTRL sync symbol 0; symbol `n` of the SF is centred at
//! `start + n * sps * (1 + sfo_ppm * 1e-6)`. The channel group delay is
//! part of `start`.

use v5_dsp::acquisition::fd_acquire::{
    parabolic_peak, BandTemplate, CorrelationBank, CorrelationTrace, FractionalCorrelator,
};
use v5_dsp::constellation::qpsk_gray;
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::{interp, interp_complex};
use v5_dsp::rrc::rrc_taps;
use v5_dsp::types::{Complex64, AUDIO_RATE};

use crate::ctrl::CtrlPayload;
use crate::modulate::{shape_symbols, symbol0_sample};
use crate::pn::{ctrl_sync, pilot_sequence};
use crate::profile::{Profile, CTRL_SYMS, CTRL_SYNC_SYMS, RRC_SPAN_SYM};
use crate::superframe::{superframe_map, SymbolKind};

/// Detection threshold: peak metric over the median sidelobe metric of the
/// same window. Measured through the NBFM simulator
/// (`examples/acquire_study.rs`, results/acquire/): no final detection at
/// K >= 5 in 15 min of open-squelch noise and speech, largest speech
/// candidate 6.04, per-window false alarms extrapolated to ~3e-6 at 6.5;
/// SFs score >= 10.2 down to 10 dB (ULTRA, the lowest).
pub const DETECTION_K: f64 = 6.5;

/// Detection threshold near a superframe start predicted by the caller
/// (grid prior: the next SF of a burst whose CTRL decoded). The prior
/// narrows the search to a few symbols instead of a whole window of lags,
/// so far fewer sidelobe trials compete: the acquisition study saw no
/// final detection at K >= 5 over 15 min of open-squelch noise and speech
/// searched everywhere (results/acquire/). Every other check (sub-block
/// line fit, CTRL profile) still runs.
pub const PRIOR_K: f64 = 5.0;

/// SFO search range (ppm, each side).
pub const SFO_MAX_PPM: f64 = 200.0;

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

/// Largest distance (samples) between an expected SF start and a peak for
/// the grid prior to apply: two symbols (prediction over a few SFs at the
/// residual SFO error stays well under one symbol).
pub fn expected_tolerance(profile: &Profile) -> f64 {
    2.0 * profile.sps as f64
}

/// Sub-blocks of the template used for the timing/SFO line fit.
pub fn sub_block_count(profile: &Profile) -> usize {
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
    /// SFO of the frequency hypothesis of the peak (ppm, resolution one
    /// bank bin: about 65 ppm at 1400 Hz).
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
        };
        (acq, full)
    }
}

/// Superframe acquisition over a fixed set of profiles.
pub struct Acquirer {
    profiles: Vec<ProfileAcq>,
    bank: CorrelationBank,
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
        let bands: Vec<BandTemplate> = profiles
            .iter()
            .zip(&templates)
            .map(|(pa, t)| {
                let (f_lo_hz, f_hi_hz) = correlation_band(pa.profile);
                BandTemplate {
                    samples: t,
                    f_lo_hz,
                    f_hi_hz,
                    // The carrier part of a clock offset: fc * eps.
                    max_offset_hz: SFO_MAX_PPM * 1e-6 * pa.profile.centre_hz,
                }
            })
            .collect();
        let bank = CorrelationBank::new(&bands);
        Self { profiles, bank }
    }

    /// Profiles searched, in bank order.
    pub fn profiles(&self) -> impl Iterator<Item = &'static Profile> + '_ {
        self.profiles.iter().map(|pa| pa.profile)
    }

    /// Detection template length (samples) of the `i`-th profile searched.
    pub fn template_len(&self, i: usize) -> usize {
        self.profiles[i].len
    }

    /// Correlation traces of `window`, one per profile in bank order.
    pub fn correlate(&self, window: &[f32]) -> Vec<CorrelationTrace> {
        self.bank.correlate(window)
    }

    /// Peaks of the traces whose peak/sidelobe ratio is at least
    /// `min_ratio`, before timing refinement and profile arbitration.
    pub fn candidates(&self, window: &[f32], min_ratio: f64) -> Vec<Candidate> {
        self.correlate(window)
            .iter()
            .zip(&self.profiles)
            .flat_map(|(tr, pa)| Self::trace_candidates(pa, tr, min_ratio, &[]))
            .collect()
    }

    /// Every superframe found in `window`, sorted by start.
    pub fn acquire(&self, window: &[f32]) -> Vec<Detection> {
        self.detect(window, DETECTION_K, None, &[])
    }

    /// [`acquire`](Self::acquire) with hints from earlier windows. The SFO
    /// prior (ppm) replaces the coarse SFO of a candidate only when it lies
    /// within one bank bin of the candidate's frequency hypothesis. Near an
    /// expected start (same profile, within [`expected_tolerance`]) a peak
    /// needs [`PRIOR_K`] instead of [`DETECTION_K`]. Every detection check
    /// still runs; peaks elsewhere are untouched.
    pub fn acquire_with_prior(
        &self,
        window: &[f32],
        sfo_prior_ppm: Option<f64>,
        expected: &[ExpectedStart],
    ) -> Vec<Detection> {
        self.detect(window, DETECTION_K, sfo_prior_ppm, expected)
    }

    /// [`acquire`](Self::acquire) with another peak/sidelobe threshold
    /// (threshold studies).
    pub fn acquire_with_threshold(&self, window: &[f32], k: f64) -> Vec<Detection> {
        self.detect(window, k, None, &[])
    }

    fn detect(
        &self,
        window: &[f32],
        k: f64,
        sfo_prior_ppm: Option<f64>,
        expected: &[ExpectedStart],
    ) -> Vec<Detection> {
        let mut dets: Vec<Detection> = self
            .correlate(window)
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
                Self::trace_candidates(pa, tr, k, &lags)
                    .into_iter()
                    .filter_map(move |c| self.refine(slot, window, &c, sfo_prior_ppm))
            })
            .collect();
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

    /// Peaks of one trace above `min_ratio`, or above [`PRIOR_K`] near one
    /// of `expected_lags` (template sample 0, window samples).
    fn trace_candidates(
        pa: &ProfileAcq,
        tr: &CorrelationTrace,
        min_ratio: f64,
        expected_lags: &[f64],
    ) -> Vec<Candidate> {
        let m = &tr.metric;
        let d = tr.decim;
        let (mu_all, _) = median_positive(m.iter().copied());
        if mu_all <= 0.0 {
            return Vec::new();
        }
        let tol = expected_tolerance(pa.profile) + d as f64;
        let threshold = |lag: f64| {
            if expected_lags.iter().any(|&e| (lag - e).abs() <= tol) {
                min_ratio.min(PRIOR_K)
            } else {
                min_ratio
            }
        };
        let floor = if expected_lags.is_empty() {
            min_ratio
        } else {
            min_ratio.min(PRIOR_K)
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
                Some(Candidate {
                    profile_index: pa.profile.index,
                    lag: lag as f64 + frac * d as f64,
                    rho,
                    sidelobe,
                    ratio,
                    // A clock offset e moves the carrier by -fc e.
                    sfo_hint_ppm: -tr.offset_hz(j) / pa.profile.centre_hz * 1e6,
                })
            })
            .collect()
    }

    /// Sub-block timing/SFO fit and CTRL check of one candidate.
    fn refine(
        &self,
        slot: usize,
        window: &[f32],
        cand: &Candidate,
        sfo_prior_ppm: Option<f64>,
    ) -> Option<Detection> {
        let pa = &self.profiles[slot];
        let sps = pa.profile.sps as f64;
        let m = pa.centres.len();
        let r = pa.radius as isize;

        // Segment resampled by the coarse SFO: z[i] = window(s0 + i (1 + e0)).
        // In z the SF is stretched by the residual (1 + e) / (1 + e0) - 1
        // only, so a sub-block sees no carrier-phase drift worth the name.
        let bin_ppm = self.bank.bin_hz() / pa.profile.centre_hz * 1e6;
        let e0 = match sfo_prior_ppm {
            Some(prior) if (prior - cand.sfo_hint_ppm).abs() <= bin_ppm => prior,
            _ => cand.sfo_hint_ppm,
        } * 1e-6;
        let s0 = cand.lag - (r + 4) as f64;
        let n_z = pa.len + 2 * r as usize + 8;
        let a0 = s0.floor() as isize - 2;
        let raw: Vec<f32> = (a0..a0 + (n_z as f64 * (1.0 + e0)).ceil() as isize + 6)
            .map(|n| sample(window, n))
            .collect();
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
        let (ua, er, env_res) = weighted_line_fit(&env);
        if env_res > MAX_RESIDUAL_SYM * sps {
            return None;
        }

        // Carrier-phase refinement. At lag u, c_m has phase
        // psi + w_c (u - u_m) (u_m: true block position, psi: common
        // channel phase), so each block position is the envelope line
        // corrected by its phase deviation from the common phase. The
        // deviation is resolved inside the SF (|envelope error| << half a
        // carrier period); nothing is unwrapped across SFs.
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
        let (ub, eb, residual) = weighted_line_fit(&pts);

        // Back to window coordinates.
        let intercept = s0 + ub * (1.0 + e0);
        let slope = (1.0 + eb) * (1.0 + e0) - 1.0;
        if slope.abs() > 1.25 * SFO_MAX_PPM * 1e-6 {
            return None;
        }
        let start = intercept + pa.sym0 * (1.0 + slope);
        let ctrl = self.ctrl_check(pa, window, start, slope);
        if ctrl.is_some_and(|c| c.profile_index != pa.profile.index) {
            return None;
        }
        Some(Detection {
            profile: pa.profile,
            start,
            sfo_ppm: slope * 1e6,
            ratio: cand.ratio,
            rho: cand.rho,
            fit_residual: residual,
            blocks_used: pts.len(),
            ctrl,
            template_inside: intercept >= 0.0
                && intercept + pa.len as f64 * (1.0 + slope) <= window.len() as f64,
        })
    }

    /// Decode the CTRL payload on the symbol grid `start + n sps (1 + eps)`.
    fn ctrl_check(
        &self,
        pa: &ProfileAcq,
        window: &[f32],
        start: f64,
        eps: f64,
    ) -> Option<CtrlPayload> {
        let p = pa.profile;
        let t = p.sps as f64 * (1.0 + eps);
        let half = (pa.taps.len() / 2) as isize;
        let a = start.floor() as isize - half - 8;
        let b = (start + CTRL_SYMS as f64 * t).ceil() as isize + half + 8;
        let seg: Vec<f32> = (a..b).map(|n| sample(window, n)).collect();
        let y = matched_filter(&downmix(&seg, p.centre_hz), &pa.taps);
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

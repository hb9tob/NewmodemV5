//! FFT matched filtering of real 48 kHz passband audio against known,
//! band-limited real templates. The templates are built by the caller; this
//! module has no frame knowledge.
//!
//! Correlation convention: `c(lag) = sum_n x[n + lag] * conj(t_a[n])`, where
//! `t_a` is the analytic (one-sided) version of the real template restricted
//! to its band `[f_lo, f_hi]`. For `x` = the band-limited template shifted by
//! `lag`, whatever its carrier phase, `|c(lag)| = E_t` (the template energy):
//! the magnitude follows the envelope of the correlation, not its carrier
//! cycles, so its peak is the timing and its phase the carrier phase.
//!
//! Two tools:
//! - [`CorrelationBank`] correlates a whole window against several templates.
//!   Overlap-save blocks; one forward real FFT per block is shared by every
//!   template, which then costs, per frequency hypothesis and template
//!   part, one spectrum product over its band and one small inverse FFT. A
//!   frequency hypothesis is a whole-bin shift of the window spectrum
//!   against the template spectrum (a carrier offset, without a second
//!   template); the hypotheses form a grid around a centre the caller gives
//!   per window (e.g. a coarse carrier-offset estimate). A template is
//!   split into `parts` contiguous sample ranges whose correlations are
//!   combined non-coherently (`sum |c_p|^2`), so a carrier offset a little
//!   off the grid, or a carrier phase that wanders, only costs within each
//!   part; one part is the coherent correlation. Because `c` is
//!   band-limited, its complex envelope is produced directly on a decimated
//!   lag grid (frequency-domain decimation, alias-free as long as the band
//!   fits the decimated rate). The output is a normalised metric (1 for the
//!   template alone, see [`CorrelationTrace::metric`]); detection decisions
//!   are left to the caller, which must compare a peak against the
//!   statistics of the same window (CLAUDE.md rule 6).
//! - [`FractionalCorrelator`] evaluates the same complex correlation at
//!   arbitrary real lags on a short segment (exact band-limited
//!   interpolation), for sub-sample timing.

use std::sync::Arc;

use num_complex::{Complex32, Complex64};
use realfft::{RealFftPlanner, RealToComplex};
use rustfft::{Fft, FftPlanner};

use crate::types::AUDIO_RATE;

/// Sampling rate of the decimated correlation envelope, in multiples of the
/// template bandwidth: enough for a 3-point parabola on the coarse peak.
pub const ENVELOPE_OVERSAMPLING: f64 = 3.0;

/// Largest envelope decimation (a power of two); block starts and the
/// padding are multiples of it so every template's lag grid stays aligned.
const MAX_DECIM: usize = 64;

/// Most threads a correlation block uses (the cores of a Raspberry Pi 4).
const MAX_THREADS: usize = 4;

/// Largest frequency-grid step (Hz) for correlations spanning `part_s`
/// seconds: half a step off the grid costs at most 1 dB of metric,
/// `-20 log10 |sinc(df T)| <= 1` for `df T <= 0.26`.
pub fn max_grid_step_hz(part_s: f64) -> f64 {
    0.52 / part_s
}

/// A real passband template, the band its correlation is restricted to,
/// its non-coherent split and its frequency hypotheses.
#[derive(Clone, Copy, Debug)]
pub struct BandTemplate<'a> {
    pub samples: &'a [f32],
    pub f_lo_hz: f64,
    pub f_hi_hz: f64,
    /// Contiguous, equal sample ranges of `samples` whose correlations are
    /// summed non-coherently (1: coherent correlation).
    pub parts: usize,
    /// Grid step of the frequency hypotheses (Hz), rounded down to whole
    /// FFT bins, at least one bin.
    pub step_hz: f64,
    /// Hypotheses `centre + k * step` for every `k` with
    /// `|k * step| <= max_offset_hz` (rounded to the nearest step), the
    /// centre given per window to [`CorrelationBank::correlate`].
    pub max_offset_hz: f64,
    /// Keep the metric of every hypothesis
    /// ([`CorrelationTrace::hypotheses`]), for a caller that normalises
    /// each hypothesis by its own sidelobe statistics; otherwise only the
    /// best over the hypotheses is kept, per lag.
    pub keep_hypotheses: bool,
}

/// Envelope decimation for a band: the largest power of two (up to 64)
/// keeping the decimated rate at least [`ENVELOPE_OVERSAMPLING`] times the
/// band width.
pub fn envelope_decimation(f_lo_hz: f64, f_hi_hz: f64) -> usize {
    let bw = (f_hi_hz - f_lo_hz).max(1.0);
    let mut d = 1usize;
    while d * 2 <= MAX_DECIM && AUDIO_RATE as f64 / (d * 2) as f64 >= ENVELOPE_OVERSAMPLING * bw {
        d *= 2;
    }
    d
}

/// FFT bins `[k_lo, k_hi)` covering `[f_lo, f_hi]` at FFT size `n`
/// (DC and Nyquist excluded).
fn band_bins(n: usize, f_lo_hz: f64, f_hi_hz: f64) -> (usize, usize) {
    assert!(f_lo_hz < f_hi_hz, "empty band");
    let hz = AUDIO_RATE as f64 / n as f64;
    let k_lo = ((f_lo_hz / hz).floor() as usize).max(1);
    let k_hi = ((f_hi_hz / hz).ceil() as usize + 1).min(n / 2);
    assert!(k_lo < k_hi, "band outside (0, fs/2)");
    (k_lo, k_hi)
}

/// Conjugated analytic band spectrum of `template` at FFT size `n`, scaled
/// so that `c(lag) = sum_r X[k_lo + r] * spec[r] * exp(j 2 pi k lag / n)`
/// with no further normalisation; and the band-limited template energy.
fn band_spectrum(
    fwd: &dyn RealToComplex<f64>,
    template: &[f32],
    k_lo: usize,
    k_hi: usize,
) -> (Vec<Complex64>, f64) {
    let n = fwd.len();
    let mut input = fwd.make_input_vec();
    for (d, &s) in input.iter_mut().zip(template) {
        *d = s as f64;
    }
    let mut spec = fwd.make_output_vec();
    fwd.process(&mut input, &mut spec).expect("FFT sizes");
    let scale = 2.0 / n as f64;
    let band: Vec<Complex64> = spec[k_lo..k_hi].iter().map(|t| t.conj() * scale).collect();
    // Parseval on the real band-limited template: (2/n) * sum |T|^2.
    let energy = spec[k_lo..k_hi].iter().map(|t| t.norm_sqr()).sum::<f64>() * scale;
    (band, energy)
}

/// 3-point parabolic peak refinement: offset in `[-1, 1]` of the vertex
/// from the centre sample, 0 if the three values are not a concave peak.
pub fn parabolic_peak(y_minus: f64, y_0: f64, y_plus: f64) -> f64 {
    let denom = y_minus - 2.0 * y_0 + y_plus;
    if denom < -1e-300 {
        (0.5 * (y_minus - y_plus) / denom).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

struct BankEntry {
    len: usize,
    energy: f64,
    decim: usize,
    k_lo: usize,
    k_hi: usize,
    /// Frequency hypotheses: window bin `k + centre + h * step` against
    /// template bin `k`, `h` in `-n_hyp..=n_hyp`.
    n_hyp: isize,
    step: isize,
    /// Band spectrum of each part.
    parts: Vec<Vec<Complex32>>,
    /// Weight `E_t / E_p` of each part's `|c_p|^2`: the weighted sum is
    /// `E_t^2` for the template alone, as `|c|^2` of one part.
    gains: Vec<f32>,
    inv: Arc<dyn Fft<f32>>,
    keep_hypotheses: bool,
}

impl BankEntry {
    /// Relative cost of one block: inverse FFT points over the hypotheses
    /// `-n_hyp..=n_hyp` and parts.
    fn cost(&self, n_hyp: isize) -> usize {
        (2 * n_hyp as usize + 1) * self.parts.len() * self.inv.len()
    }
}

/// One template's share of a block: its entry, the window-spectrum offset
/// of its hypothesis grid (bins), its hypotheses each side of that centre,
/// the first lag index of its trace and the lag indices `lo..=hi` this
/// block yields.
type Work<'a> = (
    &'a BankEntry,
    isize,
    isize,
    isize,
    isize,
    isize,
    &'a mut CorrelationTrace,
);

/// One overlap-save block shared by the templates' hypotheses.
#[derive(Clone, Copy)]
struct BlockRef<'a> {
    spec: &'a [Complex32],
    n_fft: usize,
    pad: isize,
    s: isize,
}

impl BlockRef<'_> {
    /// Lags `lo..=hi` of each template (`j0`: first lag of its trace): the
    /// largest weighted `sum_p |c_p|^2` over the frequency hypotheses
    /// (pass 2 normalises and takes the root). `s` and `pad` are multiples
    /// of the decimation, so the block lags are contiguous. Template bins
    /// whose shifted window bin falls outside `(0, n/2)` see nothing.
    fn run(&self, work: Vec<Work>) {
        let half = (self.n_fft / 2) as isize;
        let mut z: Vec<Complex32> = Vec::new();
        let mut acc: Vec<f32> = Vec::new();
        for (e, centre, n_hyp, j0, lo, hi, trace) in work {
            let d = e.decim as isize;
            let m = self.n_fft / e.decim;
            let l0 = (lo + (self.pad - self.s) / d) as usize;
            let i0 = (lo - j0) as usize;
            let n_lags = (hi - lo + 1) as usize;
            let width = (e.k_hi - e.k_lo) as isize;
            for h in -n_hyp..=n_hyp {
                let k0 = e.k_lo as isize + centre + h * e.step;
                let r0 = (1 - k0).clamp(0, width) as usize;
                let r1 = (half - k0).clamp(0, width) as usize;
                acc.clear();
                acc.resize(n_lags, 0.0);
                for (spec, &g) in e.parts.iter().zip(&e.gains) {
                    z.clear();
                    z.resize(m, Complex32::new(0.0, 0.0));
                    if r0 < r1 {
                        let x = &self.spec[(k0 + r0 as isize) as usize..];
                        for (zr, (x, t)) in z[r0..r1].iter_mut().zip(x.iter().zip(&spec[r0..r1])) {
                            *zr = x * t;
                        }
                    }
                    e.inv.process(&mut z);
                    for (a, c) in acc.iter_mut().zip(&z[l0..l0 + n_lags]) {
                        *a += g * c.norm_sqr();
                    }
                }
                if let Some(hyp) = trace.hypotheses.get_mut((h + n_hyp) as usize) {
                    hyp[i0..i0 + n_lags].copy_from_slice(&acc);
                }
                let metric = &mut trace.metric[i0..i0 + n_lags];
                let offset = &mut trace.offset[i0..i0 + n_lags];
                for ((&v, m), o) in acc.iter().zip(metric).zip(offset) {
                    if v > *m {
                        *m = v;
                        *o = h as i8;
                    }
                }
            }
        }
    }
}

/// Splits `items` into at most `n` groups of balanced total `cost`
/// (largest first, each to the lightest group).
fn balance<T>(mut items: Vec<T>, n: usize, cost: impl Fn(&T) -> usize) -> Vec<Vec<T>> {
    items.sort_by_key(|t| std::cmp::Reverse(cost(t)));
    let n = n.clamp(1, items.len().max(1));
    let mut groups: Vec<(usize, Vec<T>)> = (0..n).map(|_| (0, Vec::new())).collect();
    for t in items {
        let c = cost(&t);
        let g = groups.iter_mut().min_by_key(|g| g.0).expect("one group");
        g.0 += c;
        g.1.push(t);
    }
    groups
        .into_iter()
        .map(|g| g.1)
        .filter(|g| !g.is_empty())
        .collect()
}

/// A distinct correlation band of one window: window bins `k_lo..k_hi`
/// (the template band moved by its hypothesis centre). The in-band energy
/// of the window, the normaliser of every template using the band, is
/// computed once per band.
struct Band {
    k_lo: usize,
    k_hi: usize,
    decim: usize,
    inv: Arc<dyn Fft<f32>>,
}

/// Normalised correlation metric of one template over a window, on the lag
/// grid `lag(j) = first_lag + j * decim` (window samples; a lag is the
/// window index of template sample 0). The grid covers every lag that keeps
/// the template centre inside the window, `[-len/2, window_len - len/2]`;
/// lags where the template is not fully inside see zeros outside the window.
#[derive(Clone, Debug)]
pub struct CorrelationTrace {
    pub first_lag: isize,
    pub decim: usize,
    /// Best over the frequency hypotheses of
    /// `sqrt(sum_p (E_t / E_p) |c_p(lag)|^2 / (E_t E_w(lag)))` (one part:
    /// `|c(lag)| / sqrt(E_t E_w(lag))`), `E_p` the energy of part `p`,
    /// `E_w` the in-band energy of the window under the template; 0 where
    /// the window is numerically silent in the band.
    pub metric: Vec<f32>,
    /// Frequency hypothesis `h` of `metric`: the window content sits
    /// `(centre + h * step) * bin_hz` above the template.
    pub offset: Vec<i8>,
    /// Hypothesis grid centre and step (bins).
    pub centre: isize,
    pub step: isize,
    pub bin_hz: f64,
    /// With [`BandTemplate::keep_hypotheses`]: the metric of hypothesis
    /// `h` (entry `h + n_hyp`, same normalisation as `metric`), per lag;
    /// empty otherwise.
    pub hypotheses: Vec<Vec<f32>>,
}

impl CorrelationTrace {
    /// Lag of trace index `j`.
    pub fn lag(&self, j: usize) -> isize {
        self.first_lag + (j * self.decim) as isize
    }

    /// Frequency offset (Hz) of the hypothesis retained at index `j`.
    pub fn offset_hz(&self, j: usize) -> f64 {
        self.hypothesis_hz(self.offset[j] as isize)
    }

    /// Frequency offset (Hz) of hypothesis `h` (`-n_hyp..=n_hyp`).
    pub fn hypothesis_hz(&self, h: isize) -> f64 {
        (self.centre + h * self.step) as f64 * self.bin_hz
    }

    /// Hypothesis `h` of entry `i` of [`hypotheses`](Self::hypotheses).
    pub fn hypothesis_of(&self, i: usize) -> isize {
        i as isize - (self.hypotheses.len() / 2) as isize
    }

    /// Trace index of the grid lag nearest to `lag`, if inside the trace.
    pub fn index_of(&self, lag: f64) -> Option<usize> {
        let j = ((lag - self.first_lag as f64) / self.decim as f64).round();
        (j >= 0.0 && (j as usize) < self.metric.len()).then_some(j as usize)
    }
}

/// Correlation of windows against a bank of band-limited templates.
pub struct CorrelationBank {
    n_fft: usize,
    /// Lags produced per overlap-save block (a multiple of `MAX_DECIM`).
    step: usize,
    /// Zeros virtually prepended to the window (a multiple of `MAX_DECIM`).
    pad: usize,
    fwd: Arc<dyn RealToComplex<f32>>,
    entries: Vec<BankEntry>,
    /// Threads the templates of a block are spread over.
    threads: usize,
}

impl CorrelationBank {
    /// Precompute the template spectra. The FFT size is the smallest power of
    /// two holding two of the longest template, so each overlap-save block
    /// yields at least one template length of lags.
    pub fn new(templates: &[BandTemplate]) -> Self {
        assert!(!templates.is_empty(), "empty template bank");
        let max_len = templates.iter().map(|t| t.samples.len()).max().unwrap();
        assert!(max_len > 0, "empty template");
        let n_fft = (2 * max_len).next_power_of_two().max(4 * MAX_DECIM);
        let step = (n_fft - max_len) / MAX_DECIM * MAX_DECIM;
        let pad = (max_len / 2 + 1).div_ceil(MAX_DECIM) * MAX_DECIM;
        let bin_hz = AUDIO_RATE as f64 / n_fft as f64;

        let fwd = RealFftPlanner::<f32>::new().plan_fft_forward(n_fft);
        let fwd64 = RealFftPlanner::<f64>::new().plan_fft_forward(n_fft);
        let mut planner = FftPlanner::<f32>::new();
        let to32 = |v: Vec<Complex64>| -> Vec<Complex32> {
            v.iter()
                .map(|c| Complex32::new(c.re as f32, c.im as f32))
                .collect()
        };
        let entries = templates
            .iter()
            .map(|t| {
                let (k_lo, k_hi) = band_bins(n_fft, t.f_lo_hz, t.f_hi_hz);
                let decim = envelope_decimation(t.f_lo_hz, t.f_hi_hz);
                assert!(
                    k_hi - k_lo <= n_fft / decim,
                    "band wider than the decimated rate"
                );
                assert!(t.parts >= 1, "no template part");
                let step = ((t.step_hz / bin_hz).floor() as isize).max(1);
                let n_hyp = (t.max_offset_hz.abs() / (step as f64 * bin_hz)).round() as isize;
                assert!(n_hyp <= i8::MAX as isize, "offset range too wide");
                let inv = planner.plan_fft_inverse(n_fft / decim);
                let (spec, energy) = band_spectrum(fwd64.as_ref(), t.samples, k_lo, k_hi);
                let energy = energy.max(1e-300);
                let (parts, gains) = if t.parts == 1 {
                    (vec![to32(spec)], vec![1.0f32])
                } else {
                    let l = t.samples.len();
                    (0..t.parts)
                        .map(|p| {
                            let range = p * l / t.parts..(p + 1) * l / t.parts;
                            let v: Vec<f32> = (0..l)
                                .map(|n| {
                                    if range.contains(&n) {
                                        t.samples[n]
                                    } else {
                                        0.0
                                    }
                                })
                                .collect();
                            let (sp, ep) = band_spectrum(fwd64.as_ref(), &v, k_lo, k_hi);
                            (to32(sp), (energy / ep.max(1e-300)) as f32)
                        })
                        .unzip()
                };
                BankEntry {
                    len: t.samples.len(),
                    energy,
                    decim,
                    k_lo,
                    k_hi,
                    n_hyp,
                    step,
                    parts,
                    gains,
                    inv,
                    keep_hypotheses: t.keep_hypotheses,
                }
            })
            .collect();
        Self {
            n_fft,
            step,
            pad,
            fwd,
            entries,
            threads: std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS)),
        }
    }

    /// Number of templates.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Envelope decimation of template `i`.
    pub fn decim(&self, i: usize) -> usize {
        self.entries[i].decim
    }

    /// Band-limited energy of template `i`.
    pub fn energy(&self, i: usize) -> f64 {
        self.entries[i].energy
    }

    /// FFT size of the overlap-save blocks.
    pub fn fft_size(&self) -> usize {
        self.n_fft
    }

    /// Frequency resolution of the hypotheses (Hz).
    pub fn bin_hz(&self) -> f64 {
        AUDIO_RATE as f64 / self.n_fft as f64
    }

    /// Hypothesis grid step of template `i` (Hz).
    pub fn step_hz(&self, i: usize) -> f64 {
        self.entries[i].step as f64 * self.bin_hz()
    }

    /// Number of frequency hypotheses of template `i`.
    pub fn hypotheses(&self, i: usize) -> usize {
        2 * self.entries[i].n_hyp as usize + 1
    }

    /// Correlate `window` against every template, the hypothesis grid of
    /// template `i` centred on `centres_hz[i]` (rounded to the nearest
    /// bin); one trace per template, in bank order.
    ///
    /// Pass 1 runs the overlap-save blocks: per block, the in-band analytic
    /// signal of each band (decimated, from the middle of the block: at half
    /// a template from the block edges the error of the circular band-pass
    /// is ~1 / (pi^2 B T/2), under 1e-4 for templates of seconds) and, per
    /// template, the largest `|c|` over its frequency hypotheses. Pass 2
    /// normalises by the in-band energy under the template.
    pub fn correlate(&self, window: &[f32], centres_hz: &[f64]) -> Vec<CorrelationTrace> {
        self.correlate_selected(
            window,
            centres_hz,
            &vec![Some(f64::INFINITY); self.entries.len()],
        )
    }

    /// [`correlate`](Self::correlate) over a part of the bank: `span_hz[i]`
    /// limits the hypotheses of template `i` to that distance from its
    /// centre (rounded to the nearest step, at most its
    /// [`BandTemplate::max_offset_hz`]). `None` leaves the template out: its
    /// trace is empty and costs nothing.
    pub fn correlate_selected(
        &self,
        window: &[f32],
        centres_hz: &[f64],
        span_hz: &[Option<f64>],
    ) -> Vec<CorrelationTrace> {
        assert_eq!(
            centres_hz.len(),
            self.entries.len(),
            "one centre per template"
        );
        assert_eq!(span_hz.len(), self.entries.len(), "one span per template");
        let n_hyps: Vec<isize> = self
            .entries
            .iter()
            .zip(span_hz)
            .map(|(e, s)| {
                let n = s.unwrap_or(0.0).max(0.0) / (e.step as f64 * self.bin_hz());
                n.round().min(e.n_hyp as f64) as isize
            })
            .collect();
        let w = window.len() as isize;
        let pad = self.pad as isize;
        let n = self.n_fft as isize;
        let half = (self.n_fft / 2) as isize;
        let centres: Vec<isize> = centres_hz
            .iter()
            .map(|&c| (c / self.bin_hz()).round() as isize)
            .collect();
        // Distinct bands of this window: each template band moved by its
        // centre, clipped to (0, n/2).
        let mut bands: Vec<Band> = Vec::new();
        let entry_band: Vec<usize> = self
            .entries
            .iter()
            .zip(&centres)
            .map(|(e, &c)| {
                let k_lo = (e.k_lo as isize + c).clamp(1, half - 1) as usize;
                let k_hi = (e.k_hi as isize + c).clamp(k_lo as isize + 1, half) as usize;
                bands
                    .iter()
                    .position(|b| (b.k_lo, b.k_hi, b.decim) == (k_lo, k_hi, e.decim))
                    .unwrap_or_else(|| {
                        bands.push(Band {
                            k_lo,
                            k_hi,
                            decim: e.decim,
                            inv: e.inv.clone(),
                        });
                        bands.len() - 1
                    })
            })
            .collect();

        // Lag grid j0..=j1 per template (lag = j * decim).
        let grids: Vec<(isize, isize)> = self
            .entries
            .iter()
            .zip(span_hz)
            .map(|(e, span)| {
                if span.is_none() {
                    return (0, -1);
                }
                let d = e.decim as isize;
                let j0 = -((e.len / 2) as isize / d);
                let j1 = (w - e.len.div_ceil(2) as isize).div_euclid(d);
                (j0, j1)
            })
            .collect();
        let mut traces: Vec<CorrelationTrace> = self
            .entries
            .iter()
            .zip(&grids)
            .zip(&centres)
            .zip(&n_hyps)
            .map(|(((e, &(j0, j1)), &centre), &n_hyp)| {
                let len = (j1 - j0 + 1).max(0) as usize;
                CorrelationTrace {
                    first_lag: j0 * e.decim as isize,
                    decim: e.decim,
                    metric: vec![0.0; len],
                    offset: vec![0; len],
                    centre,
                    step: e.step,
                    bin_hz: self.bin_hz(),
                    hypotheses: if e.keep_hypotheses {
                        vec![vec![0.0; len]; 2 * n_hyp as usize + 1]
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect();
        if window.iter().all(|&x| x == 0.0) {
            return traces;
        }
        if grids.iter().all(|&(j0, j1)| j1 < j0) {
            return traces;
        }
        // Next lag index to compute per template. A block holds the lags
        // whose template lies inside it: n_fft - len of them per template
        // (the shorter templates get more), each computed once.
        let mut next: Vec<isize> = grids.iter().map(|&(j0, _)| j0).collect();
        let pending = |next: &[isize]| next.iter().zip(&grids).any(|(&j, &(_, j1))| j <= j1);

        // Per band: in-band power on its decimated grid of the padded window
        // (each value = the energy of `decim` samples).
        let n_padded = w + 2 * pad + n;
        let mut band_pow: Vec<Vec<f64>> = bands
            .iter()
            .map(|b| vec![0.0; (n_padded / b.decim as isize) as usize + 1])
            .collect();
        // Middle part of a block used for the band signal.
        let q = (n - self.step as isize) / 2;

        let mut input = self.fwd.make_input_vec();
        let mut spec = self.fwd.make_output_vec();
        let mut z: Vec<Complex32> = Vec::new();
        let mut s = 0isize;
        while pending(&next) {
            // Block input: padded-window samples [s, s + n_fft).
            for (i, d) in input.iter_mut().enumerate() {
                let t = s + i as isize - pad;
                *d = if (0..w).contains(&t) {
                    window[t as usize]
                } else {
                    0.0
                };
            }
            self.fwd.process(&mut input, &mut spec).expect("FFT sizes");
            // Last lag (window coordinates) whose template fits this block.
            let block_end = |e: &BankEntry| s - pad + n - e.len as isize;
            let last_block = self
                .entries
                .iter()
                .zip(&grids)
                .all(|(e, &(_, j1))| j1 * e.decim as isize <= block_end(e));

            for (b, pow) in bands.iter().zip(&mut band_pow) {
                let m = self.n_fft / b.decim;
                z.clear();
                z.resize(m, Complex32::new(0.0, 0.0));
                z[..b.k_hi - b.k_lo].copy_from_slice(&spec[b.k_lo..b.k_hi]);
                b.inv.process(&mut z);
                // |x_a|^2 = (2/n)^2 |z|^2; real band energy of `decim`
                // samples = decim * |x_a|^2 / 2.
                let scale = 2.0 * b.decim as f64 / (self.n_fft as f64 * self.n_fft as f64);
                let d = b.decim as isize;
                let c0 = if s == 0 { 0 } else { q };
                let c1 = if last_block {
                    n
                } else {
                    q + self.step as isize
                };
                for l in (c0 + d - 1) / d..c1 / d {
                    pow[((s + l * d) / d) as usize] = z[l as usize].norm_sqr() as f64 * scale;
                }
            }

            // Per template: the lags of this block, then its hypotheses,
            // templates spread over the worker threads (each writes only
            // its own trace).
            let mut work: Vec<Work> = Vec::new();
            for (((((e, &(j0, j1)), trace), nx), &centre), &n_hyp) in self
                .entries
                .iter()
                .zip(&grids)
                .zip(&mut traces)
                .zip(&mut next)
                .zip(&centres)
                .zip(&n_hyps)
            {
                let d = e.decim as isize;
                let lo =
                    (*nx).max((s - pad).div_euclid(d) + ((s - pad).rem_euclid(d) != 0) as isize);
                let hi = j1.min(block_end(e).div_euclid(d));
                if hi >= lo {
                    *nx = hi + 1;
                    work.push((e, centre, n_hyp, j0, lo, hi, trace));
                }
            }
            let block = BlockRef {
                spec: &spec,
                n_fft: self.n_fft,
                pad,
                s,
            };
            let groups = balance(work, self.threads, |(e, _, n_hyp, ..)| e.cost(*n_hyp));
            std::thread::scope(|sc| {
                let mut groups = groups.into_iter();
                let own = groups.next();
                for g in groups {
                    sc.spawn(move || block.run(g));
                }
                if let Some(g) = own {
                    block.run(g);
                }
            });
            s += self.step as isize;
        }

        // Pass 2: normalise by the in-band energy under the template.
        let prefixes: Vec<Vec<f64>> = band_pow
            .iter()
            .map(|p| {
                let mut acc = 0.0;
                std::iter::once(0.0)
                    .chain(p.iter().map(|&v| {
                        acc += v;
                        acc
                    }))
                    .collect()
            })
            .collect();
        for (((e, &(j0, _)), trace), &band) in self
            .entries
            .iter()
            .zip(&grids)
            .zip(&mut traces)
            .zip(&entry_band)
        {
            let prefix = &prefixes[band];
            let d = e.decim as isize;
            let span = (e.len as isize + d / 2) / d;
            let mean = prefix[prefix.len() - 1] / w as f64;
            let floor = 1e-10 * mean * e.len as f64;
            let norm = |i: usize, v: f32| -> f32 {
                let a = ((j0 + i as isize) * d + pad) / d;
                let e_w = prefix[(a + span) as usize] - prefix[a as usize];
                if e_w > floor {
                    ((v as f64 / (e.energy * e_w)).sqrt()) as f32
                } else {
                    0.0
                }
            };
            for (i, v) in trace.metric.iter_mut().enumerate() {
                *v = norm(i, *v);
            }
            for hyp in &mut trace.hypotheses {
                for (i, v) in hyp.iter_mut().enumerate() {
                    *v = norm(i, *v);
                }
            }
        }
        traces
    }
}

/// Complex correlation of a short real segment against fixed band-limited
/// templates, at arbitrary real lags.
pub struct FractionalCorrelator {
    n_fft: usize,
    k_lo: usize,
    max_len: usize,
    fwd: Arc<dyn RealToComplex<f64>>,
    specs: Vec<Vec<Complex64>>,
    energies: Vec<f64>,
}

/// A segment loaded into a [`FractionalCorrelator`]: the per-template
/// correlation spectra, ready for evaluation at any lag.
pub struct LoadedSegment {
    n_fft: usize,
    k_lo: usize,
    products: Vec<Vec<Complex64>>,
}

impl FractionalCorrelator {
    /// Templates share the band `[f_lo, f_hi]`. Segments of up to
    /// `max_len + max_lag` samples can be loaded and evaluated at lags
    /// `0..=max_lag` without circular wrap.
    pub fn new(templates: &[&[f32]], f_lo_hz: f64, f_hi_hz: f64, max_lag: usize) -> Self {
        assert!(!templates.is_empty(), "no template");
        let max_len = templates.iter().map(|t| t.len()).max().unwrap();
        let n_fft = (max_len + max_lag + 1).next_power_of_two();
        let fwd = RealFftPlanner::<f64>::new().plan_fft_forward(n_fft);
        let (k_lo, k_hi) = band_bins(n_fft, f_lo_hz, f_hi_hz);
        let (specs, energies) = templates
            .iter()
            .map(|t| band_spectrum(fwd.as_ref(), t, k_lo, k_hi))
            .unzip();
        Self {
            n_fft,
            k_lo,
            max_len,
            fwd,
            specs,
            energies,
        }
    }

    /// Band-limited energy of template `i`.
    pub fn energy(&self, i: usize) -> f64 {
        self.energies[i]
    }

    /// Longest segment [`load`](Self::load) accepts.
    pub fn max_segment(&self) -> usize {
        self.n_fft
    }

    /// Largest lag without circular wrap.
    pub fn max_lag(&self) -> usize {
        self.n_fft - self.max_len
    }

    /// Transform `segment` (zero-padded) and form its correlation spectra.
    pub fn load(&self, segment: &[f32]) -> LoadedSegment {
        assert!(segment.len() <= self.n_fft, "segment longer than the FFT");
        let mut input = self.fwd.make_input_vec();
        for (d, &s) in input.iter_mut().zip(segment) {
            *d = s as f64;
        }
        let mut spec = self.fwd.make_output_vec();
        self.fwd.process(&mut input, &mut spec).expect("FFT sizes");
        let products = self
            .specs
            .iter()
            .map(|t| {
                t.iter()
                    .enumerate()
                    .map(|(r, &c)| spec[self.k_lo + r] * c)
                    .collect()
            })
            .collect();
        LoadedSegment {
            n_fft: self.n_fft,
            k_lo: self.k_lo,
            products,
        }
    }
}

impl LoadedSegment {
    /// `c(lag)` against template `i`, `lag` in segment samples (real).
    pub fn correlate(&self, i: usize, lag: f64) -> Complex64 {
        let w = 2.0 * std::f64::consts::PI * lag / self.n_fft as f64;
        let step = Complex64::from_polar(1.0, w);
        let mut ph = Complex64::from_polar(1.0, w * self.k_lo as f64);
        let mut acc = Complex64::new(0.0, 0.0);
        for &p in &self.products[i] {
            acc += p * ph;
            ph *= step;
        }
        acc
    }

    /// `c(lag)` against every template at once (one phasor sweep).
    pub fn correlate_all(&self, lag: f64) -> Vec<Complex64> {
        let w = 2.0 * std::f64::consts::PI * lag / self.n_fft as f64;
        let step = Complex64::from_polar(1.0, w);
        let mut ph = Complex64::from_polar(1.0, w * self.k_lo as f64);
        let mut acc = vec![Complex64::new(0.0, 0.0); self.products.len()];
        let n_bins = self.products.first().map_or(0, |p| p.len());
        for r in 0..n_bins {
            for (a, p) in acc.iter_mut().zip(&self.products) {
                *a += p[r] * ph;
            }
            ph *= step;
        }
        acc
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    use rustfft::FftPlanner;

    #[test]
    fn balance_spreads_cost_evenly() {
        let groups = balance(vec![7, 7, 7, 7, 7, 7, 3, 3], 4, |&c| c);
        assert_eq!(groups.len(), 4);
        let mut loads: Vec<usize> = groups.iter().map(|g| g.iter().sum()).collect();
        loads.sort();
        assert_eq!(loads, vec![10, 10, 14, 14]);
        assert_eq!(balance(vec![5], 4, |&c| c), vec![vec![5]]);
        assert!(balance(Vec::<usize>::new(), 4, |&c| c).is_empty());
    }

    /// Deterministic uniform noise in [-amp, amp).
    fn noise(n: usize, amp: f32, seed: u64) -> Vec<f32> {
        let mut s = seed | 1;
        (0..n)
            .map(|_| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (((s >> 33) as f32 / (1u64 << 31) as f32) - 1.0) * amp
            })
            .collect()
    }

    /// A band-limited closed-form signal: sum of tones in `[f_lo, f_hi]`
    /// with pseudo-random phases, under a smooth window, evaluated at `t`
    /// (samples, real). Exactly delayable by evaluating at `t - delay`.
    struct Multitone {
        tones: Vec<(f64, f64)>,
        len: f64,
    }

    impl Multitone {
        fn new(f_lo: f64, f_hi: f64, len: usize, seed: u64) -> Self {
            let mut s = seed;
            let tones = (0..60)
                .map(|i| {
                    s = s
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    let ph = (s >> 11) as f64 / (1u64 << 53) as f64 * 2.0 * PI;
                    (f_lo + (f_hi - f_lo) * (i as f64 + 0.5) / 60.0, ph)
                })
                .collect();
            Self {
                tones,
                len: len as f64,
            }
        }

        fn at(&self, t: f64) -> f32 {
            if !(0.0..self.len).contains(&t) {
                return 0.0;
            }
            let win = (PI * t / self.len).sin().powi(2);
            let v: f64 = self
                .tones
                .iter()
                .map(|&(f, ph)| (2.0 * PI * f * t / AUDIO_RATE as f64 + ph).cos())
                .sum();
            (0.1 * win * v) as f32
        }

        fn samples(&self) -> Vec<f32> {
            (0..self.len as usize).map(|n| self.at(n as f64)).collect()
        }
    }

    /// `x` through an ideal band-pass `[f_lo, f_hi]` (zero-padded FFT).
    fn band_limited(x: &[f32], f_lo: f64, f_hi: f64) -> Vec<f64> {
        let n = (4 * x.len()).next_power_of_two();
        let mut planner = FftPlanner::<f64>::new();
        let mut buf: Vec<Complex64> = x.iter().map(|&v| Complex64::new(v as f64, 0.0)).collect();
        buf.resize(n, Complex64::new(0.0, 0.0));
        planner.plan_fft_forward(n).process(&mut buf);
        let (k_lo, k_hi) = band_bins(n, f_lo, f_hi);
        for (k, c) in buf.iter_mut().enumerate() {
            let kk = k.min(n - k);
            if !(k_lo..k_hi).contains(&kk) {
                *c = Complex64::new(0.0, 0.0);
            }
        }
        planner.plan_fft_inverse(n).process(&mut buf);
        buf[..x.len()].iter().map(|c| c.re / n as f64).collect()
    }

    /// Frequency hypotheses: a template shifted up by four bins is found at
    /// offset +4 with a full metric; the same peak without hypotheses is
    /// much weaker (the carrier phase drifts across the template).
    #[test]
    fn bank_frequency_hypotheses() {
        let a = Multitone::new(700.0, 1900.0, 30_000, 21);
        let ta = a.samples();
        let mk = |max_offset_hz| {
            CorrelationBank::new(&[BandTemplate {
                samples: &ta,
                f_lo_hz: 600.0,
                f_hi_hz: 2000.0,
                parts: 1,
                step_hz: 0.0,
                max_offset_hz,
                keep_hypotheses: false,
            }])
        };
        let (with, without) = (mk(10.0), mk(0.0));
        let df = 4.0 * with.bin_hz();
        let shifted = Multitone {
            tones: a.tones.iter().map(|&(f, ph)| (f + df, ph)).collect(),
            len: a.len,
        };
        let mut x = noise(120_000, 0.01, 3);
        for k in 0..ta.len() {
            x[40_000 + k] += shifted.at(k as f64);
        }
        let tr = &with.correlate(&x, &[0.0])[0];
        let j = tr.index_of(40_000.0).unwrap();
        assert!(tr.metric[j] > 0.95, "metric {}", tr.metric[j]);
        assert_eq!(tr.offset[j], 4);
        assert!((tr.offset_hz(j) - df).abs() < 1e-9);
        let tr0 = &without.correlate(&x, &[0.0])[0];
        assert!(
            tr0.metric[j] < 0.5 * tr.metric[j],
            "no-hypothesis metric {}",
            tr0.metric[j]
        );
    }

    /// A template moved 200 Hz up is found with its hypothesis grid centred
    /// there, metric ~ 1 and offset ~ 200 Hz; the grid centred on 0 misses
    /// it. Split into 8 parts, the template alone still scores ~ 1, and an
    /// offset of half a grid step costs at most 1 dB.
    #[test]
    fn grid_centre_and_noncoherent_parts() {
        let a = Multitone::new(700.0, 1900.0, 40_000, 31);
        let ta = a.samples();
        let part_s = ta.len() as f64 / 8.0 / AUDIO_RATE as f64;
        let mk = |parts: usize, step_hz: f64| {
            CorrelationBank::new(&[BandTemplate {
                samples: &ta,
                f_lo_hz: 600.0,
                f_hi_hz: 2000.0,
                parts,
                step_hz,
                max_offset_hz: 3.0,
                keep_hypotheses: false,
            }])
        };
        let bank = mk(8, max_grid_step_hz(part_s));
        let step = bank.step_hz(0);
        assert!(step <= max_grid_step_hz(part_s) && step > 0.5 * max_grid_step_hz(part_s));
        let shifted = |df: f64| {
            let s = Multitone {
                tones: a.tones.iter().map(|&(f, ph)| (f + df, ph)).collect(),
                len: a.len,
            };
            let mut x = noise(120_000, 0.01, 5);
            for k in 0..ta.len() {
                x[30_000 + k] += s.at(k as f64);
            }
            x
        };
        let x = shifted(200.0);
        let tr = &bank.correlate(&x, &[200.0])[0];
        let j = tr.index_of(30_000.0).unwrap();
        assert!(tr.metric[j] > 0.95, "metric {}", tr.metric[j]);
        assert!((tr.offset_hz(j) - 200.0).abs() <= 0.5 * step + bank.bin_hz());
        let tr0 = &bank.correlate(&x, &[0.0])[0];
        assert!(tr0.metric[j] < 0.3, "grid at 0: {}", tr0.metric[j]);
        // Half a step between two hypotheses: <= 1 dB (amplitude 0.891).
        let off = 200.0 + 0.5 * step;
        let tr = &bank.correlate(&shifted(off), &[200.0])[0];
        let m = (j - 2..=j + 2).map(|i| tr.metric[i]).fold(0.0f32, f32::max);
        assert!(m > 0.88, "half-step metric {m}");
        // A coherent template at the same offset loses far more.
        let coh = mk(1, step);
        let tr = &coh.correlate(&shifted(off), &[200.0])[0];
        let mc = (j - 2..=j + 2).map(|i| tr.metric[i]).fold(0.0f32, f32::max);
        assert!(mc < m, "coherent {mc} vs parts {m}");
    }

    /// Kept hypotheses: each holds its own normalised metric, and the best
    /// over them is `metric`, with the retained hypothesis in `offset`.
    #[test]
    fn kept_hypotheses_match_the_best() {
        let a = Multitone::new(700.0, 1900.0, 20_000, 51);
        let ta = a.samples();
        let bank = CorrelationBank::new(&[BandTemplate {
            samples: &ta,
            f_lo_hz: 600.0,
            f_hi_hz: 2000.0,
            parts: 4,
            step_hz: 2.0,
            max_offset_hz: 6.0,
            keep_hypotheses: true,
        }]);
        let s = Multitone {
            tones: a.tones.iter().map(|&(f, ph)| (f + 4.0, ph)).collect(),
            len: a.len,
        };
        let mut x = noise(80_000, 0.01, 9);
        for k in 0..ta.len() {
            x[20_000 + k] += s.at(k as f64);
        }
        let tr = &bank.correlate(&x, &[0.0])[0];
        assert_eq!(tr.hypotheses.len(), bank.hypotheses(0));
        for j in 0..tr.metric.len() {
            let best = tr.hypotheses.iter().map(|h| h[j]).fold(0.0f32, f32::max);
            assert_eq!(best, tr.metric[j]);
            let i = (tr.offset[j] as isize + (tr.hypotheses.len() / 2) as isize) as usize;
            assert_eq!(tr.hypotheses[i][j], tr.metric[j]);
            assert_eq!(tr.hypothesis_of(i), tr.offset[j] as isize);
        }
        let j = tr.index_of(20_000.0).unwrap();
        assert!((tr.offset_hz(j) - 4.0).abs() <= 0.5 * bank.step_hz(0) + bank.bin_hz());
        // A narrower span keeps the hypotheses around the centre, unchanged.
        let narrow = &bank.correlate_selected(&x, &[0.0], &[Some(bank.step_hz(0))])[0];
        let mid = tr.hypotheses.len() / 2;
        assert_eq!(narrow.hypotheses, tr.hypotheses[mid - 1..=mid + 1]);
    }

    /// A grid centre pushing the band below 0 Hz is clipped, not a panic.
    #[test]
    fn grid_centre_clipped_at_dc() {
        let a = Multitone::new(300.0, 900.0, 8_000, 41);
        let ta = a.samples();
        let bank = CorrelationBank::new(&[BandTemplate {
            samples: &ta,
            f_lo_hz: 250.0,
            f_hi_hz: 950.0,
            parts: 4,
            step_hz: 5.0,
            max_offset_hz: 20.0,
            keep_hypotheses: false,
        }]);
        let x = noise(40_000, 0.1, 17);
        let tr = &bank.correlate(&x, &[-400.0])[0];
        assert!(tr.metric.iter().all(|m| m.is_finite()));
    }

    #[test]
    fn decimation_follows_bandwidth() {
        assert_eq!(envelope_decimation(500.0, 2300.0), 8);
        assert_eq!(envelope_decimation(888.0, 1512.0), 16);
        assert_eq!(envelope_decimation(0.0, 24000.0), 1);
    }

    #[test]
    fn parabola_vertex() {
        // y = -(x - 0.3)^2 sampled at -1, 0, 1.
        let f = |x: f64| -(x - 0.3) * (x - 0.3);
        assert!((parabolic_peak(f(-1.0), f(0.0), f(1.0)) - 0.3).abs() < 1e-12);
        assert_eq!(parabolic_peak(1.0, 0.0, 1.0), 0.0);
    }

    /// Two templates in different bands, embedded over several overlap-save
    /// blocks: each trace peaks at its own positions with metric ~ 1, the
    /// other template's band stays low, whatever the carrier phase.
    #[test]
    fn bank_locates_templates_across_blocks() {
        let a = Multitone::new(600.0, 1800.0, 6000, 1);
        let b = Multitone::new(1000.0, 1400.0, 9000, 2);
        let (ta, tb) = (a.samples(), b.samples());
        let bank = CorrelationBank::new(&[
            BandTemplate {
                samples: &ta,
                f_lo_hz: 500.0,
                f_hi_hz: 1900.0,
                parts: 1,
                step_hz: 0.0,
                max_offset_hz: 0.0,
                keep_hypotheses: false,
            },
            BandTemplate {
                samples: &tb,
                f_lo_hz: 950.0,
                f_hi_hz: 1450.0,
                parts: 1,
                step_hz: 0.0,
                max_offset_hz: 0.0,
                keep_hypotheses: false,
            },
        ]);
        let n = 160_000;
        assert!(n > 4 * bank.fft_size(), "test must span several blocks");
        let mut x = noise(n, 0.01, 7);
        let pos_a = [16_384usize, 49_152, 131_072];
        let pos_b = 65_536usize;
        for &p in &pos_a {
            for (k, &t) in ta.iter().enumerate() {
                x[p + k] += t;
            }
        }
        // Template b with a 90 degree carrier phase shift (every tone
        // rotated): the metric magnitude does not depend on it.
        let b90 = Multitone {
            tones: b.tones.iter().map(|&(f, ph)| (f, ph + PI / 2.0)).collect(),
            len: b.len,
        };
        for k in 0..tb.len() {
            x[pos_b + k] += b90.at(k as f64) * 0.7;
        }
        let traces = bank.correlate(&x, &[0.0, 0.0]);
        let peak_near = |tr: &CorrelationTrace, p: usize| {
            let j = tr.index_of(p as f64).unwrap();
            let r = 2;
            (j - r..=j + r).map(|i| tr.metric[i]).fold(0.0f32, f32::max)
        };
        for &p in &pos_a {
            let m = peak_near(&traces[0], p);
            assert!(m > 0.95, "template a at {p}: metric {m}");
            assert!(peak_near(&traces[1], p) < 0.35);
        }
        let m = peak_near(&traces[1], pos_b);
        assert!(m > 0.95, "template b: metric {m}");
        assert!(peak_near(&traces[0], pos_b) < 0.35);
        // Away from the templates the metric is the noise level.
        let j = traces[0].index_of(110_000.0).unwrap();
        assert!(traces[0].metric[j] < 0.1);
        // Only template b selected: a's trace is empty, b's is unchanged.
        let sel = bank.correlate_selected(&x, &[0.0, 0.0], &[None, Some(0.0)]);
        assert!(sel[0].metric.is_empty());
        assert_eq!(sel[1].metric, traces[1].metric);
    }

    /// The bank's decimated, overlap-saved metric equals the direct
    /// evaluation of the same correlation by the fractional correlator.
    #[test]
    fn bank_matches_fractional_correlator() {
        let a = Multitone::new(700.0, 2000.0, 16_000, 3);
        let ta = a.samples();
        let bank = CorrelationBank::new(&[BandTemplate {
            samples: &ta,
            f_lo_hz: 600.0,
            f_hi_hz: 2100.0,
            parts: 1,
            step_hz: 0.0,
            max_offset_hz: 0.0,
            keep_hypotheses: false,
        }]);
        let mut x = noise(120_000, 0.2, 11);
        for (k, &t) in ta.iter().enumerate() {
            x[61_000 + k] += t;
        }
        let tr = &bank.correlate(&x, &[0.0])[0];
        let xb = band_limited(&x, 600.0, 2100.0);
        let fc = FractionalCorrelator::new(&[&ta], 600.0, 2100.0, 104_000);
        let seg = fc.load(&x);
        let e_t = fc.energy(0);
        assert!((e_t - bank.energy(0)).abs() < 1e-4 * e_t);
        for lag in [0usize, 8, 4096, 60_992, 61_000, 90_000, 104_000] {
            let j = tr.index_of(lag as f64).unwrap();
            assert_eq!(tr.lag(j), lag as isize);
            let e_w: f64 = xb[lag..lag + ta.len()].iter().map(|&v| v * v).sum();
            let want = seg.correlate(0, lag as f64).norm() / (e_t * e_w).sqrt();
            let got = tr.metric[j] as f64;
            // Equal up to the edge effects of the two band-pass filters.
            assert!(
                (got - want).abs() < 1e-2 * want,
                "lag {lag}: {got} vs {want}"
            );
        }
    }

    /// Partial-overlap lags at both window edges exist and see zeros.
    #[test]
    fn trace_covers_template_centre_inside_window() {
        let a = Multitone::new(700.0, 2000.0, 4000, 5);
        let ta = a.samples();
        let bank = CorrelationBank::new(&[BandTemplate {
            samples: &ta,
            f_lo_hz: 600.0,
            f_hi_hz: 2100.0,
            parts: 1,
            step_hz: 0.0,
            max_offset_hz: 0.0,
            keep_hypotheses: false,
        }]);
        let x = noise(10_000, 0.2, 13);
        let tr = &bank.correlate(&x, &[0.0])[0];
        let d = tr.decim as isize;
        assert!(tr.first_lag <= -2000 + d && tr.first_lag >= -2000);
        let last = tr.lag(tr.metric.len() - 1);
        assert!(last <= 10_000 - 2000 && last > 10_000 - 2000 - d);
        assert!(tr.metric.iter().all(|m| m.is_finite() && *m < 0.3));
        // A silent window gives a zero metric everywhere.
        let silent = bank.correlate(&vec![0.0; 10_000], &[0.0]);
        assert!(silent[0].metric.iter().all(|&m| m == 0.0));
    }

    /// Sub-sample timing: a fractionally delayed copy is located to well
    /// under 1/50 sample by a parabola on a fine lag grid.
    #[test]
    fn fractional_lag_recovered() {
        let a = Multitone::new(600.0, 2200.0, 3000, 9);
        let ta = a.samples();
        let fc = FractionalCorrelator::new(&[&ta], 500.0, 2300.0, 200);
        for &delay in &[0.0f64, 0.37, -0.42, 0.5, 13.81] {
            let base = 100.0;
            let seg: Vec<f32> = (0..3200).map(|n| a.at(n as f64 - base - delay)).collect();
            let s = fc.load(&seg);
            let h = 0.25;
            let grid: Vec<f64> = (-80..=80)
                .map(|i| base + delay.round() + i as f64 * h)
                .collect();
            let mags: Vec<f64> = grid.iter().map(|&l| s.correlate(0, l).norm()).collect();
            let i = (1..mags.len() - 1)
                .max_by(|&p, &q| mags[p].total_cmp(&mags[q]))
                .unwrap();
            let est = grid[i] + h * parabolic_peak(mags[i - 1], mags[i], mags[i + 1]);
            assert!(
                (est - base - delay).abs() < 0.02,
                "delay {delay}: estimated {}",
                est - base
            );
            // At the peak |c| = E_t (whatever the carrier phase), and the
            // joint evaluation agrees with the single one.
            let e = fc.energy(0);
            let l = base + delay + 0.1;
            assert!((s.correlate_all(l)[0] - s.correlate(0, l)).norm() < 1e-9 * e);
            assert!((s.correlate(0, base + delay).norm() - e).abs() < 1e-3 * e);
        }
    }
}

//! Receiver of the short frames of the connected mode
//! (`docs/V5_CONNECTED_SPEC.md` section 4).
//!
//! [`ShortDecoder::decode`] takes a raw 48 kHz window and returns the
//! frames of one kind that start in a given part of it. No state survives a
//! call. A caller following a stream slides the window by a small hop and
//! asks each time for the starts whose frame has just become complete, so a
//! frame is answered one hop after its last sample.
//!
//! 1. Detection. FFT correlation of the window against the known symbols of
//!    the frame (sync and pilots), coherent over the frame (FM carrier
//!    policy: the offset grid covers the carrier part of a clock offset
//!    only). A candidate is a peak of the normalised metric at least
//!    [`SHORT_DETECTION_K`] times the median metric of the window, the
//!    largest within half a frame. The threshold is loose on purpose: a
//!    false candidate costs one codeword decode, and the LDPC parity checks
//!    with the CRC of the layer above decide.
//! 2. Clock offset, from the slope of the carrier phase along the known
//!    symbols (the FM carrier is tied to the clock).
//! 3. Equaliser, phase, level and codeword decode of
//!    [`symbols`](super::symbols), with its decision-aided passes.

use std::ops::Range;

use v5_dsp::acquisition::fd_acquire::{
    max_grid_step_hz, parabolic_peak, BandTemplate, CorrelationBank,
};
use v5_dsp::types::{Complex64, AUDIO_RATE};

use crate::codeword::CwEncoder;
use crate::modulate::{shape_symbols, symbol0_sample};
use crate::pn::{pn_qpsk, LEAD_IN_TAG};
use crate::rx::acquire::SFO_MAX_PPM;
use crate::rx::symbols::{
    CwAttempt, CwRx, Equalised, FrameGrid, LlrStats, RingModel, StageTimes, SymbolRx,
    SymbolSamples, DA_PASSES_MAX,
};
use crate::rx::window::SampleIndex;
use crate::short::{ShortKind, SHORT_SYNC_SYMS};

/// Detection threshold: peak metric over the median metric of the window.
pub const SHORT_DETECTION_K: f64 = 4.5;

/// Lead-ins are whole numbers of 10 ms, 0.6 s at most (symbols).
const LEAD_IN_STEP_SYMS: usize = 15;
const LEAD_IN_MAX_SYMS: usize = 2250;

/// Step of the clock-offset search (ppm); the peak is interpolated.
const SFO_STEP_PPM: f64 = 20.0;

/// One short frame found in a window.
#[derive(Clone, Debug, PartialEq)]
pub struct ShortFrame {
    pub kind: ShortKind,
    /// Absolute sample position of the centre of sync symbol 0.
    pub start: f64,
    /// Clock offset read on this frame (ppm); coarse on the short S frame.
    pub sfo_ppm: f64,
    /// Peak over median metric of the detection.
    pub score: f64,
    /// The `kind.k_bytes()` bytes of the frame if its codeword decoded.
    /// Their CRC is the caller's to check.
    pub bytes: Option<Vec<u8>>,
    pub llr_stats: LlrStats,
    /// Modulation error ratio (dB) of the data symbols, against the
    /// re-encoded codeword if it decoded, else on the known symbols.
    pub mer_db: f64,
    /// Equalised data symbols (re, im), in constellation units.
    pub symbols: Vec<[f32; 2]>,
}

/// Decoder of one kind of short frame: immutable precomputed tables only.
pub struct ShortDecoder {
    kind: ShortKind,
    bank: CorrelationBank,
    rx: SymbolRx,
    cw: CwRx,
    known: Vec<(isize, Complex64)>,
    data: Vec<usize>,
}

impl ShortDecoder {
    pub fn new(kind: ShortKind) -> Self {
        let w = kind.waveform();
        let known = kind.known();
        let mut syms = vec![Complex64::new(0.0, 0.0); kind.len_syms()];
        for &(n, v) in &known {
            syms[n as usize] = v;
        }
        let half_bw = (1.0 + w.beta) * w.symbol_rate() / 2.0;
        let bank = CorrelationBank::new(&[BandTemplate {
            samples: &shape_symbols(w, &syms),
            f_lo_hz: w.centre_hz - half_bw,
            f_hi_hz: w.centre_hz + half_bw,
            parts: 1,
            step_hz: max_grid_step_hz(kind.duration_s()),
            max_offset_hz: SFO_MAX_PPM * 1e-6 * w.centre_hz,
            keep_hypotheses: false,
        }]);
        Self {
            kind,
            bank,
            rx: SymbolRx::new(w),
            cw: CwRx::new(CwEncoder::short(kind)),
            known,
            data: kind.data_positions(),
        }
    }

    pub fn kind(&self) -> ShortKind {
        self.kind
    }

    /// Samples needed before and after a frame whose sync symbol 0 is at
    /// 0: `(before, after)`, the largest clock offset included.
    pub fn reach(&self) -> (usize, usize) {
        let at = FrameGrid {
            start: 0.0,
            sfo_ppm: SFO_MAX_PPM,
            cfo_hz: 0.0,
        };
        let (a, b) = self.rx.span(&at, self.kind.len_syms());
        ((-a).ceil() as usize + 1, b.ceil() as usize + 2)
    }

    /// The frames of `samples` (window sample 0 = stream sample `t0`) that
    /// start at an absolute position in `starts`, sorted by start. The
    /// whole window serves the detection statistics: it should hold several
    /// hundred milliseconds besides the frame. A frame that is not entirely
    /// inside the window is not reported.
    pub fn decode(&self, samples: &[f32], t0: SampleIndex, starts: Range<f64>) -> Vec<ShortFrame> {
        let mut out: Vec<ShortFrame> = self
            .candidates(samples)
            .into_iter()
            .filter(|&(s, _)| starts.contains(&(s + t0 as f64)))
            .filter_map(|(s, score)| self.decode_at(samples, s, score))
            .collect();
        for f in &mut out {
            f.start += t0 as f64;
        }
        out
    }

    /// Length (s) of the lead-in heard without a break ahead of `frame`, the
    /// first S frame of a transmission; what `samples` do not reach back to
    /// counts as not heard. The lead-in is known but for its length, a whole
    /// number of [`LEAD_IN_STEP_SYMS`].
    pub fn lead_in_heard(&self, samples: &[f32], t0: SampleIndex, frame: &ShortFrame) -> f64 {
        let w = self.rx.profile;
        let step = w.sps as f64 * (1.0 + frame.sfo_ppm * 1e-6);
        let ahead = LEAD_IN_MAX_SYMS + LEAD_IN_STEP_SYMS;
        let grid = FrameGrid {
            start: frame.start - t0 as f64 - ahead as f64 * step,
            sfo_ppm: frame.sfo_ppm,
            cfo_hz: 0.0,
        };
        let s = self.rx.resample(samples, &grid, ahead + SHORT_SYNC_SYMS);
        let y: Vec<Complex64> = (0..ahead + SHORT_SYNC_SYMS)
            .map(|n| s.z[s.origin + 2 * n])
            .collect();
        // Share of the energy of `y` that follows `d`, 0 to 1.
        let likeness = |y: &[Complex64], d: &[Complex64]| -> f64 {
            let c: Complex64 = y.iter().zip(d).map(|(a, b)| a * b.conj()).sum();
            let e: f64 = y.iter().map(|v| v.norm_sqr()).sum();
            c.norm() / (e * d.len() as f64).sqrt().max(f64::MIN_POSITIVE)
        };
        let sync: Vec<Complex64> = self.known[..SHORT_SYNC_SYMS].iter().map(|k| k.1).collect();
        let sync: Vec<f64> = y[ahead..]
            .chunks_exact(LEAD_IN_STEP_SYMS)
            .zip(sync.chunks_exact(LEAD_IN_STEP_SYMS))
            .map(|(y, d)| likeness(y, d))
            .collect();
        let enough = sync.iter().sum::<f64>() / sync.len() as f64 / 2.0;

        // Blocks of a lead-in of `len` symbols, from the frame backwards.
        let pn = pn_qpsk(w, LEAD_IN_TAG, LEAD_IN_MAX_SYMS, 1.0);
        let blocks = |len: usize| -> Vec<f64> {
            pn[..len]
                .chunks_exact(LEAD_IN_STEP_SYMS)
                .zip(y[ahead - len..ahead].chunks_exact(LEAD_IN_STEP_SYMS))
                .rev()
                .map(|(d, y)| likeness(y, d))
                .collect()
        };
        let heard = (1..=LEAD_IN_MAX_SYMS / LEAD_IN_STEP_SYMS)
            .map(|n| {
                let b = blocks(n * LEAD_IN_STEP_SYMS);
                b.iter().take_while(|&&c| c >= enough).count()
            })
            .max()
            .expect("lengths to try");
        (heard * LEAD_IN_STEP_SYMS) as f64 / w.symbol_rate()
    }

    /// (window position of sync symbol 0, score) of the detection peaks,
    /// sorted by position.
    fn candidates(&self, samples: &[f32]) -> Vec<(f64, f64)> {
        let trace = self.bank.correlate(samples, &[0.0]).remove(0);
        let mut sorted: Vec<f32> = trace.metric.iter().copied().filter(|&m| m > 0.0).collect();
        if sorted.is_empty() {
            return Vec::new();
        }
        let mid = sorted.len() / 2;
        let median = *sorted.select_nth_unstable_by(mid, f32::total_cmp).1 as f64;
        let m = &trace.metric;
        let half = self.kind.len_syms() * self.rx.profile.sps / 2 / trace.decim;
        let sym0 = symbol0_sample(self.rx.profile) as f64;
        let mut peaks: Vec<(usize, f64)> = (1..m.len().saturating_sub(1))
            .filter(|&j| m[j] >= m[j - 1] && m[j] > m[j + 1])
            .map(|j| (j, m[j] as f64 / median))
            .filter(|p| p.1 >= SHORT_DETECTION_K)
            .collect();
        peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut kept: Vec<(usize, f64)> = Vec::new();
        for p in peaks {
            if kept.iter().all(|k| k.0.abs_diff(p.0) > half) {
                kept.push(p);
            }
        }
        kept.sort_by_key(|p| p.0);
        kept.into_iter()
            .map(|(j, score)| {
                let d = parabolic_peak(m[j - 1] as f64, m[j] as f64, m[j + 1] as f64);
                let lag = trace.lag(j) as f64 + d * trace.decim as f64;
                (lag + sym0, score)
            })
            .collect()
    }

    /// Decode the frame whose sync symbol 0 is at `start` (window samples);
    /// `None` if it leaves the window or cannot be equalised.
    fn decode_at(&self, samples: &[f32], start: f64, score: f64) -> Option<ShortFrame> {
        let len = self.kind.len_syms();
        let mut grid = FrameGrid {
            start,
            sfo_ppm: 0.0,
            cfo_hz: 0.0,
        };
        if !self.rx.fits(samples, &grid, len) {
            return None;
        }
        let nominal = self.rx.resample(samples, &grid, len);
        grid.sfo_ppm = self.carrier_sfo_ppm(&nominal);
        // The correlation peak is the timing of the middle of the frame.
        let w = self.rx.profile;
        let mid = (len as f64 - 1.0) / 2.0 * w.sps as f64;
        grid.start -= mid * grid.sfo_ppm * 1e-6;
        if !self.rx.fits(samples, &grid, len) {
            return None;
        }
        let s = self.rx.resample(samples, &grid, len);

        let times = &mut StageTimes::default();
        let mut known = self.known.clone();
        let mut eq = self.rx.equalise(&s, &known, &[], times)?;
        let (mut y, mut a) = self.attempt(&eq, times);
        for _ in 0..DA_PASSES_MAX {
            if a.payload.is_some() || a.reliable.is_empty() {
                break;
            }
            known.truncate(0);
            known.extend_from_slice(&self.known);
            known.extend(a.reliable.iter().map(|&(k, v)| (self.data[k] as isize, v)));
            known.sort_by_key(|k| k.0);
            let Some(eq2) = self.rx.equalise(&s, &known, &[], times) else {
                break;
            };
            eq = eq2;
            (y, a) = self.attempt(&eq, times);
        }
        let mer_db = match &a.payload {
            Some(bytes) => {
                let refs = self.cw.encoder.encode(bytes);
                let se: f64 = y.iter().zip(&refs).map(|(y, r)| (y - r).norm_sqr()).sum();
                10.0 * (refs.len() as f64 / se.max(1e-12)).log10()
            }
            None => 10.0 * (1.0 / eq.sigma2).log10(),
        };
        Some(ShortFrame {
            kind: self.kind,
            start: grid.start,
            sfo_ppm: grid.sfo_ppm,
            score,
            bytes: a.payload,
            llr_stats: a.stats,
            mer_db,
            symbols: y.iter().map(|v| [v.re as f32, v.im as f32]).collect(),
        })
    }

    /// Equalised data symbols and one decode attempt on them.
    fn attempt(&self, eq: &Equalised, times: &mut StageTimes) -> (Vec<Complex64>, CwAttempt) {
        let y = eq.symbols(&self.data);
        let model = RingModel::estimate(&self.cw.constellation, &y, eq.sigma2);
        let a = self.cw.decode(&model, &y, times);
        (y, a)
    }

    /// Clock offset (ppm) whose carrier rotation `-centre e` best aligns
    /// the known symbols of `s`, sampled on the nominal grid.
    fn carrier_sfo_ppm(&self, s: &SymbolSamples) -> f64 {
        let w = self.rx.profile;
        let c: Vec<(f64, Complex64)> = self
            .known
            .iter()
            .map(|&(n, d)| {
                let i = (s.origin as isize + 2 * n) as usize;
                (n as f64, s.z[i] * d.conj())
            })
            .collect();
        let rad_per_sym = |e_ppm: f64| {
            -2.0 * std::f64::consts::PI * w.centre_hz * e_ppm * 1e-6 * w.sps as f64
                / AUDIO_RATE as f64
        };
        let fit = |e_ppm: f64| -> f64 {
            let r = rad_per_sym(e_ppm);
            c.iter()
                .map(|(n, v)| v * Complex64::from_polar(1.0, -r * n))
                .sum::<Complex64>()
                .norm()
        };
        let steps = (SFO_MAX_PPM / SFO_STEP_PPM).round() as isize;
        let at = |k: isize| k as f64 * SFO_STEP_PPM;
        let (k, _) = (-steps..=steps)
            .map(|k| (k, fit(at(k))))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("non-empty grid");
        let d = parabolic_peak(fit(at(k - 1)), fit(at(k)), fit(at(k + 1)));
        (at(k) + d * SFO_STEP_PPM).clamp(-SFO_MAX_PPM, SFO_MAX_PPM)
    }
}

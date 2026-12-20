//! One superframe of a followed burst (spec section 8, "Following"), on its
//! own span of audio, when the carrier is not tied to the clock: the caller
//! knows the profile, where the SF starts and about which carrier it has,
//! so the known symbols are correlated on the matched-filter output, at the
//! lags and frequencies around the prediction only. No template bank runs.
//!
//! The span is downmixed at the predicted carrier and matched-filtered
//! once. Over start offsets of +-`track_reach_s` (a transmission gap delays
//! what follows) and a frequency grid, the metric is the one of the bank:
//! `sqrt(sum_p (E / E_p) |c_p|^2)` over `m_det` parts of the SF, and the
//! peak is compared with the median of its own frequency row: `prior_k`
//! within [`expected_tolerance`] of the prediction, `detection_k` beyond.
//! The carrier moves along a line within the SF (an oscillator warming up at
//! the start of a transmission: 1.7 Hz/s seen on air): its predicted rate is
//! taken out first, then what is left of it.
//! Timing (envelope peaks of the parts, slope fixed to the SFO), fine CFO
//! and CTRL check are those of the search.
//!
//! The SFO is read from the symbol-rate line of the followed rate; a line
//! within [`SFO_AGREE_PPM`] of the predicted SFO confirms it, and the
//! prediction (smoothed over several SFs by the caller) is used.

use std::f64::consts::PI;

use v5_dsp::acquisition::cfo::{coarse_psd, estimate_coarse_cfo_from_psd, CfoBand};
use v5_dsp::acquisition::fd_acquire::{max_grid_step_hz, parabolic_peak};
use v5_dsp::acquisition::rate_line::WindowSpectrum;
use v5_dsp::demodulator::{downmix, matched_filter};
use v5_dsp::farrow::interp_complex;
use v5_dsp::types::{Complex64, AUDIO_RATE};

use super::acquire::{
    drift_phase, expected_tolerance, median_positive, weighted_mean_fit, Acquirer, Detection,
    ProfileAcq, BLOCK_GAIN_MIN, MAX_RESIDUAL_SYM, SFO_MAX_PPM,
};

/// Line SFO within this distance of the predicted one: same clock, the
/// prediction is kept (line error at the operating points: spec section 8).
const SFO_AGREE_PPM: f64 = 5.0;

/// Largest carrier phase turn (cycles) across one group of known symbols
/// summed before the frequency grid: 0.25 each side costs under 1 dB.
const GROUP_CYCLES: f64 = 0.25;

/// Lags per symbol of the start search.
const LAGS_PER_SYMBOL: usize = 4;

/// Where an SF of the followed burst is looked for. `start`: window position
/// of the centre of CTRL sync symbol 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SfSearch {
    /// Around the predicted start, +-`span_hz` plus one grid step around
    /// the predicted CFO, at most the policy's `cfo_track_max_hz`.
    /// `cfo_hz`: at the SF centre, moving by `drift_hz_per_s`.
    Near {
        start: f64,
        sfo_ppm: f64,
        cfo_hz: f64,
        drift_hz_per_s: f64,
        span_hz: f64,
    },
    /// Around the predicted start, on the full grid around the coarse CFO
    /// of the span, searched +-the policy's `cfo_near_hz` around the
    /// predicted CFO; SFO from the symbol-rate line.
    Coarse {
        start: f64,
        sfo_ppm: f64,
        cfo_hz: f64,
        drift_hz_per_s: f64,
    },
    /// Exactly there: estimates from the neighbouring SFs, nothing searched.
    Exact {
        start: f64,
        sfo_ppm: f64,
        cfo_hz: f64,
    },
}

/// The matched-filter output of a span: `y[0]` is window sample `first`.
struct Baseband {
    y: Vec<Complex64>,
    first: f64,
}

impl Baseband {
    /// Nearest sample to window position `pos`, 0 outside the span.
    fn near(&self, pos: f64) -> Complex64 {
        let i = (pos - self.first).round();
        if i >= 0.0 {
            self.y.get(i as usize).copied().unwrap_or_default()
        } else {
            Complex64::default()
        }
    }

    /// Takes a carrier rate of `drift` Hz/s out; the carrier keeps its
    /// frequency at window position `centre`.
    fn remove_drift(&mut self, centre: f64, drift: f64) {
        for (n, v) in self.y.iter_mut().enumerate() {
            let at = self.first + n as f64 - centre;
            *v *= Complex64::from_polar(1.0, drift_phase(at, drift));
        }
    }
}

/// A metric peak: start offset (samples), frequency (Hz), metric, ratio to
/// the median of its row.
struct Peak {
    u: f64,
    f: f64,
    metric: f64,
    ratio: f64,
}

impl Acquirer {
    /// The SF of profile `profile_index` that `search` describes, in
    /// `window`; `None` when its known symbols are not there, or when its
    /// CTRL names another profile.
    pub fn locate(
        &self,
        window: &[f32],
        profile_index: u8,
        search: &SfSearch,
    ) -> Option<Detection> {
        let slot = self
            .profiles
            .iter()
            .position(|pa| pa.profile.index == profile_index)?;
        let pa = &self.profiles[slot];
        let fc = pa.profile.centre_hz;
        // Carrier part of a clock offset.
        let clock = |sfo_ppm: f64| fc / (1.0 + sfo_ppm * 1e-6) - fc;
        let (start, sfo_ppm, offset, drift, span_hz, confirm) = match *search {
            SfSearch::Exact {
                start,
                sfo_ppm,
                cfo_hz,
            } => return self.detection_at(pa, window, start, sfo_ppm, cfo_hz, 0.0),
            SfSearch::Near {
                start,
                sfo_ppm,
                cfo_hz,
                drift_hz_per_s,
                span_hz,
            } => (
                start,
                sfo_ppm,
                cfo_hz + clock(sfo_ppm),
                drift_hz_per_s,
                {
                    let part_s = pa.len as f64 / AUDIO_RATE as f64 / self.policy.m_det as f64;
                    (span_hz + max_grid_step_hz(part_s)).min(self.policy.cfo_track_max_hz)
                },
                true,
            ),
            SfSearch::Coarse {
                start,
                sfo_ppm,
                cfo_hz,
                drift_hz_per_s,
            } => {
                let predicted = cfo_hz + clock(sfo_ppm);
                let b = self.cfo_bands[self.band_of[slot]];
                let band = CfoBand {
                    center_hz: b.center_hz + predicted,
                    search_radius_hz: self.policy.cfo_near_hz,
                    ..b
                };
                let offset = predicted + estimate_coarse_cfo_from_psd(&coarse_psd(window)?, &band);
                let span = self.policy.cfo_grid_span_hz + SFO_MAX_PPM * 1e-6 * fc;
                (start, sfo_ppm, offset, drift_hz_per_s, span, false)
            }
        };
        let line = self.line_of(&WindowSpectrum::new(window), self.rate_of[slot], offset);
        let line_ppm = line.sfo * 1e6;
        let on = line.ratio >= self.policy.line_k;
        let sfo_ppm = if on && !(confirm && (line_ppm - sfo_ppm).abs() <= SFO_AGREE_PPM) {
            line_ppm
        } else {
            sfo_ppm
        };
        if sfo_ppm.abs() > 1.25 * SFO_MAX_PPM {
            return None;
        }
        let eps = sfo_ppm * 1e-6;

        let reach = self.policy.track_reach_s * AUDIO_RATE as f64;
        let t = pa.profile.sps as f64 * (1.0 + eps);
        let margin = reach + (pa.taps.len() / 2 + 8) as f64;
        let a = (start - margin).floor().max(0.0) as usize;
        let b = (start + pa.profile.l_sf() as f64 * t + margin)
            .ceil()
            .max(0.0) as usize;
        let b = b.min(window.len());
        if a >= b {
            return None;
        }
        let mut bb = Baseband {
            y: matched_filter(&downmix(&window[a..b], fc + offset), &pa.taps),
            first: a as f64,
        };
        // The predicted rate out of the carrier, then what the SF shows of it.
        let half = self.half_sf(pa, eps);
        bb.remove_drift(start + half, drift);
        let peak = self.known_symbol_peak(pa, &bb, start, eps, span_hz)?;
        let predicted = start;
        let found_at = start + peak.u;
        let (f, rest) = self.carrier_line(pa, &bb.y, bb.first, found_at, eps, peak.f);
        bb.remove_drift(found_at + half, rest);
        let found_drift = drift + rest;
        let (shift, residual, blocks_used) = self.part_timing(pa, &bb, found_at, eps, f)?;
        let start = found_at + shift;
        let rest = self.fine_cfo_on(pa, &bb.y, bb.first, start, eps, f)?;
        // The predicted rate was taken out around the predicted centre.
        let moved = drift * (start - predicted) / AUDIO_RATE as f64;
        let cfo_hz = offset + moved + f + rest - clock(sfo_ppm);
        let found = self.detection_at(pa, window, start, sfo_ppm, cfo_hz, found_drift)?;
        // Correlation normalised by the energy of the span.
        let e_known: f64 = pa.known.iter().map(|k| k.1.norm_sqr()).sum();
        let e_span = bb.y.iter().map(|v| v.norm_sqr()).sum::<f64>() / bb.y.len() as f64;
        Some(Detection {
            ratio: peak.ratio,
            rho: peak.metric / (e_known * e_span * pa.known.len() as f64).sqrt(),
            fit_residual: residual,
            blocks_used,
            ..found
        })
    }

    /// The SF with these estimates, its CTRL read on them.
    fn detection_at(
        &self,
        pa: &ProfileAcq,
        window: &[f32],
        start: f64,
        sfo_ppm: f64,
        cfo_hz: f64,
        drift_hz_per_s: f64,
    ) -> Option<Detection> {
        let eps = sfo_ppm * 1e-6;
        // The CTRL is at the start of the SF, the CFO at its centre.
        let at_start = cfo_hz - drift_hz_per_s * self.half_sf(pa, eps) / AUDIO_RATE as f64;
        let ctrl = self.ctrl_check(pa, window, start, eps, at_start);
        if ctrl.is_some_and(|c| c.profile_index != pa.profile.index) {
            return None;
        }
        let first = start - pa.sym0 * (1.0 + eps);
        Some(Detection {
            profile: pa.profile,
            start,
            sfo_ppm,
            cfo_hz,
            drift_hz_per_s,
            ratio: 0.0,
            rho: 0.0,
            fit_residual: 0.0,
            blocks_used: 0,
            ctrl,
            template_inside: first >= 0.0
                && first + pa.len as f64 * (1.0 + eps) <= window.len() as f64,
        })
    }

    /// The highest peak/median ratio above its threshold, over the start
    /// offsets and the frequency grid.
    fn known_symbol_peak(
        &self,
        pa: &ProfileAcq,
        bb: &Baseband,
        start: f64,
        eps: f64,
        span_hz: f64,
    ) -> Option<Peak> {
        let p = pa.profile;
        let fs = AUDIO_RATE as f64;
        let t = p.sps as f64 * (1.0 + eps);
        let l_sf = p.l_sf();
        let m = self.policy.m_det;
        let part_s = l_sf as f64 * t / fs / m as f64;
        let step = max_grid_step_hz(part_s);
        let n_f = (span_hz / step).round().max(1.0) as isize;
        let g = ((2.0 * n_f as f64 * step * part_s / (2.0 * GROUP_CYCLES)).ceil() as usize).max(1);

        // Known symbols by group: (group, offset from the start, conj s).
        let known: Vec<(usize, f64, Complex64)> = pa
            .known
            .iter()
            .map(|&(n, s)| (n * m * g / l_sf, n as f64 * t, s.conj()))
            .collect();
        let mut centre = vec![(0.0f64, 0usize); m * g];
        let mut energy = vec![0.0f64; m];
        for &(k, pos, s) in &known {
            centre[k].0 += pos;
            centre[k].1 += 1;
            energy[k / g] += s.norm_sqr();
        }
        let e_all: f64 = energy.iter().sum();
        let freqs: Vec<f64> = (-n_f..=n_f).map(|k| k as f64 * step).collect();
        let rot: Vec<Vec<Complex64>> = freqs
            .iter()
            .map(|f| {
                centre
                    .iter()
                    .map(|&(sum, n)| {
                        Complex64::from_polar(1.0, -2.0 * PI * f * sum / n.max(1) as f64 / fs)
                    })
                    .collect()
            })
            .collect();

        let h = (p.sps / LAGS_PER_SYMBOL) as f64;
        let n_u = (self.policy.track_reach_s * fs / h).ceil() as isize;
        let n_lags = 2 * n_u as usize + 1;
        let mut rows = vec![vec![0.0f32; n_lags]; freqs.len()];
        let mut sums = vec![Complex64::default(); m * g];
        for j in 0..n_lags {
            let u = (j as isize - n_u) as f64 * h;
            sums.fill(Complex64::default());
            for &(k, pos, s) in &known {
                sums[k] += s * bb.near(start + u + pos);
            }
            for (row, rot) in rows.iter_mut().zip(&rot) {
                let mut acc = 0.0;
                for (part, e) in energy.iter().enumerate().filter(|(_, e)| **e > 0.0) {
                    let r = part * g..(part + 1) * g;
                    let c: Complex64 = sums[r.clone()]
                        .iter()
                        .zip(&rot[r])
                        .map(|(z, w)| z * w)
                        .sum();
                    acc += e_all / e * c.norm_sqr();
                }
                row[j] = acc.sqrt() as f32;
            }
        }

        let tol = expected_tolerance(p) + h;
        let excl = 2 * LAGS_PER_SYMBOL;
        let mut best: Option<(usize, usize, f64)> = None;
        for (i, row) in rows.iter().enumerate() {
            let top = |near: bool| {
                (0..n_lags)
                    .filter(|&j| (((j as isize - n_u) as f64 * h).abs() <= tol) == near)
                    .max_by(|&a, &b| row[a].total_cmp(&row[b]))
            };
            for (near, k) in [
                (true, self.policy.prior_k),
                (false, self.policy.detection_k),
            ] {
                let Some(j) = top(near) else { continue };
                let (mu, _) = median_positive(
                    row.iter()
                        .enumerate()
                        .filter(|(x, _)| x.abs_diff(j) > excl)
                        .map(|(_, &v)| v),
                );
                if mu <= 0.0 {
                    continue;
                }
                let ratio = row[j] as f64 / mu;
                if ratio >= k && best.is_none_or(|b| ratio > b.2) {
                    best = Some((i, j, ratio));
                }
            }
        }
        let (i, j, ratio) = best?;
        let frac = if i > 0 && i + 1 < rows.len() {
            parabolic_peak(
                rows[i - 1][j] as f64,
                rows[i][j] as f64,
                rows[i + 1][j] as f64,
            )
        } else {
            0.0
        };
        Some(Peak {
            u: (j as isize - n_u) as f64 * h,
            f: freqs[i] + frac * step,
            metric: rows[i][j] as f64,
            ratio,
        })
    }

    /// Timing around `start`: the envelope peak of each part (the carrier
    /// `f` removed), weighted mean over the parts that carry signal.
    /// Returns (correction, RMS residual, parts used).
    fn part_timing(
        &self,
        pa: &ProfileAcq,
        bb: &Baseband,
        start: f64,
        eps: f64,
        f: f64,
    ) -> Option<(f64, f64, usize)> {
        /// Steps per symbol, over +-half a symbol.
        const STEPS: isize = 16;
        let sps = pa.profile.sps as f64;
        let t = sps * (1.0 + eps);
        let m = self.policy.m_det;
        let l_sf = pa.profile.l_sf();
        let h = sps / STEPS as f64;
        let w = -2.0 * PI * f / AUDIO_RATE as f64;
        // (offset, weight, gain)
        let mut parts: Vec<(f64, f64, f64)> = Vec::with_capacity(m);
        for part in 0..m {
            let syms: Vec<(f64, Complex64)> = pa
                .known
                .iter()
                .filter(|k| k.0 * m / l_sf == part)
                .map(|&(n, s)| {
                    let pos = n as f64 * t;
                    (pos, s.conj() * Complex64::from_polar(1.0, w * pos))
                })
                .collect();
            let e: f64 = syms.iter().map(|s| s.1.norm_sqr()).sum();
            let mags: Vec<f64> = (-STEPS / 2 - 1..=STEPS / 2 + 1)
                .map(|k| {
                    let at = start + k as f64 * h - bb.first;
                    syms.iter()
                        .map(|&(pos, s)| s * interp_complex(&bb.y, at + pos))
                        .sum::<Complex64>()
                        .norm()
                })
                .collect();
            let i = (0..mags.len()).max_by(|&a, &b| mags[a].total_cmp(&mags[b]))?;
            if i == 0 || i + 1 == mags.len() || mags[i] <= 0.0 {
                continue;
            }
            let u = (i as isize - STEPS / 2 - 1) as f64
                + parabolic_peak(mags[i - 1], mags[i], mags[i + 1]);
            parts.push((u * h, mags[i] * mags[i] / e, mags[i] / e));
        }
        let g_max = parts.iter().map(|p| p.2).fold(0.0, f64::max);
        parts.retain(|p| p.2 >= BLOCK_GAIN_MIN * g_max);
        if parts.len() < m / 2 + 1 {
            return None;
        }
        let pts: Vec<(f64, f64, f64)> = parts.iter().map(|p| (0.0, p.0, p.1)).collect();
        let (u, _, residual) = weighted_mean_fit(&pts);
        (residual <= MAX_RESIDUAL_SYM * sps).then_some((u, residual, parts.len()))
    }
}

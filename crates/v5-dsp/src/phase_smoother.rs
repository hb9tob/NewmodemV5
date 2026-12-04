//! Kalman filter + Rauch-Tung-Striebel smoother for a slowly varying phase
//! (or level) observed at scattered instants.
//!
//! Model (constant velocity, continuous white acceleration of intensity
//! `q`): state `x = [value, rate]`, between two observations `h` apart
//!
//! ```text
//!   F = [[1, h], [0, 1]],   Q = q [[h^3/3, h^2/2], [h^2/2, h]]
//! ```
//!
//! and each observation sees `value` plus white noise of known variance.
//! The forward filter runs over the observations in time order, the RTS
//! pass back over them, so every estimate uses the whole block. Between two
//! observations the smoothed value is the cubic Hermite interpolant of the
//! smoothed values and rates at both ends, which is the exact smoothed mean
//! of this model (cubic smoothing spline); before the first and after the
//! last observation it extrapolates on the end rate.
//!
//! Phase: innovations are wrapped to (-pi, pi] against the prediction, so
//! the track is unwrapped and follows a frequency offset through any number
//! of turns as long as the phase moves by less than pi between two
//! observations. Level: plain linear innovations.
//!
//! Units: `t` is any time axis (a symbol index for the RX), `q` is in
//! value^2 / t^3, the initial variances in value^2 and (value / t)^2.
//!
//! [`group_observation`] turns a group of received symbols with known
//! references (a pilot group) into one phase and one level observation with
//! their noise variances.

use crate::types::Complex64;
use std::f64::consts::PI;

/// One scalar observation of the tracked value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Observation {
    pub t: f64,
    pub value: f64,
    /// Observation noise variance (> 0).
    pub var: f64,
}

/// Process noise and initial uncertainty of a track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackParams {
    /// Intensity of the white acceleration (value^2 / t^3).
    pub q: f64,
    /// Variance of the initial value (diffuse: much larger than any
    /// observation variance).
    pub var_value0: f64,
    /// Variance of the initial rate ((value / t)^2).
    pub var_rate0: f64,
}

/// A smoothed track: value, rate and value variance at each observation
/// instant.
#[derive(Clone, Debug, Default)]
pub struct Track {
    pub t: Vec<f64>,
    pub value: Vec<f64>,
    pub rate: Vec<f64>,
    pub var: Vec<f64>,
}

impl Track {
    /// Smoothed value at `t` (Hermite between observations, linear on the
    /// end rate outside them). 0 for an empty track.
    pub fn at(&self, t: f64) -> f64 {
        let n = self.t.len();
        if n == 0 {
            return 0.0;
        }
        if t <= self.t[0] {
            return self.value[0] + self.rate[0] * (t - self.t[0]);
        }
        if t >= self.t[n - 1] {
            return self.value[n - 1] + self.rate[n - 1] * (t - self.t[n - 1]);
        }
        // Last observation at or before t.
        let i = self.t.partition_point(|&x| x <= t) - 1;
        let h = self.t[i + 1] - self.t[i];
        if h <= 0.0 {
            return self.value[i];
        }
        let s = (t - self.t[i]) / h;
        let (s2, s3) = (s * s, s * s * s);
        let h00 = 2.0 * s3 - 3.0 * s2 + 1.0;
        let h10 = s3 - 2.0 * s2 + s;
        let h01 = -2.0 * s3 + 3.0 * s2;
        let h11 = s3 - s2;
        h00 * self.value[i]
            + h10 * h * self.rate[i]
            + h01 * self.value[i + 1]
            + h11 * h * self.rate[i + 1]
    }
}

/// Smoothed phase track (rad) from phase observations (wrapped innovations).
pub fn smooth_phase(obs: &[Observation], params: &TrackParams) -> Track {
    smooth(obs, params, wrap_pi)
}

/// Smoothed level track from level observations (linear innovations).
pub fn smooth_level(obs: &[Observation], params: &TrackParams) -> Track {
    smooth(obs, params, |e| e)
}

/// Phase and level observations of a group of received symbols `y` with
/// known references `d`, white noise of variance `sigma2` per complex
/// symbol: `c = sum y d*`, `E = sum |d|^2`, phase `arg c` with variance
/// `sigma2 / (2 E g^2)`, level `g = |c| / E` with variance `sigma2 / (2 E)`.
/// `None` for an empty group or a zero correlation.
pub fn group_observation(
    t: f64,
    y: &[Complex64],
    d: &[Complex64],
    sigma2: f64,
) -> Option<(Observation, Observation)> {
    assert_eq!(y.len(), d.len(), "y and d must have the same length");
    let c: Complex64 = y.iter().zip(d).map(|(a, b)| a * b.conj()).sum();
    let e: f64 = d.iter().map(|b| b.norm_sqr()).sum();
    if e <= 0.0 || c.norm() == 0.0 {
        return None;
    }
    let g = c.norm() / e;
    let var_level = (sigma2 / (2.0 * e)).max(f64::MIN_POSITIVE);
    Some((
        Observation {
            t,
            value: c.arg(),
            var: (var_level / (g * g)).max(f64::MIN_POSITIVE),
        },
        Observation {
            t,
            value: g,
            var: var_level,
        },
    ))
}

/// `e` wrapped to `(-pi, pi]`.
pub fn wrap_pi(e: f64) -> f64 {
    let w = (e + PI).rem_euclid(2.0 * PI) - PI;
    if w == -PI {
        PI
    } else {
        w
    }
}

type M2 = [[f64; 2]; 2];

fn transition(h: f64) -> M2 {
    [[1.0, h], [0.0, 1.0]]
}

fn process_noise(q: f64, h: f64) -> M2 {
    let h2 = h * h;
    [[q * h2 * h / 3.0, q * h2 / 2.0], [q * h2 / 2.0, q * h]]
}

fn mul(a: &M2, b: &M2) -> M2 {
    let mut r = [[0.0; 2]; 2];
    for i in 0..2 {
        for j in 0..2 {
            r[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j];
        }
    }
    r
}

fn transpose(a: &M2) -> M2 {
    [[a[0][0], a[1][0]], [a[0][1], a[1][1]]]
}

fn add(a: &M2, b: &M2) -> M2 {
    [
        [a[0][0] + b[0][0], a[0][1] + b[0][1]],
        [a[1][0] + b[1][0], a[1][1] + b[1][1]],
    ]
}

fn sub(a: &M2, b: &M2) -> M2 {
    [
        [a[0][0] - b[0][0], a[0][1] - b[0][1]],
        [a[1][0] - b[1][0], a[1][1] - b[1][1]],
    ]
}

fn inverse(a: &M2) -> M2 {
    let det = a[0][0] * a[1][1] - a[0][1] * a[1][0];
    [
        [a[1][1] / det, -a[0][1] / det],
        [-a[1][0] / det, a[0][0] / det],
    ]
}

fn mat_vec(a: &M2, x: &[f64; 2]) -> [f64; 2] {
    [
        a[0][0] * x[0] + a[0][1] * x[1],
        a[1][0] * x[0] + a[1][1] * x[1],
    ]
}

/// Forward Kalman filter + RTS smoother; `innovation` maps the raw
/// innovation (observation minus predicted value) to the one used.
fn smooth(obs: &[Observation], params: &TrackParams, innovation: impl Fn(f64) -> f64) -> Track {
    let n = obs.len();
    if n == 0 {
        return Track::default();
    }
    assert!(
        obs.windows(2).all(|w| w[1].t >= w[0].t),
        "observations must be in time order"
    );
    let mut xf = Vec::with_capacity(n);
    let mut pf: Vec<M2> = Vec::with_capacity(n);
    // Prediction of step i from step i - 1 (unused for i = 0).
    let mut xp = Vec::with_capacity(n);
    let mut pp: Vec<M2> = Vec::with_capacity(n);

    let mut x = [obs[0].value, 0.0];
    let mut p: M2 = [[params.var_value0, 0.0], [0.0, params.var_rate0]];
    for (i, o) in obs.iter().enumerate() {
        if i > 0 {
            let h = o.t - obs[i - 1].t;
            let f = transition(h);
            x = mat_vec(&f, &x);
            p = add(
                &mul(&mul(&f, &p), &transpose(&f)),
                &process_noise(params.q, h),
            );
        }
        xp.push(x);
        pp.push(p);
        // Update with H = [1, 0].
        let s = p[0][0] + o.var;
        let k = [p[0][0] / s, p[1][0] / s];
        let e = innovation(o.value - x[0]);
        x = [x[0] + k[0] * e, x[1] + k[1] * e];
        p = [
            [(1.0 - k[0]) * p[0][0], (1.0 - k[0]) * p[0][1]],
            [p[1][0] - k[1] * p[0][0], p[1][1] - k[1] * p[0][1]],
        ];
        xf.push(x);
        pf.push(p);
    }

    let mut xs = xf.clone();
    let mut ps = pf.clone();
    for i in (0..n - 1).rev() {
        let f = transition(obs[i + 1].t - obs[i].t);
        let c = mul(&mul(&pf[i], &transpose(&f)), &inverse(&pp[i + 1]));
        let dx = [xs[i + 1][0] - xp[i + 1][0], xs[i + 1][1] - xp[i + 1][1]];
        let corr = mat_vec(&c, &dx);
        xs[i] = [xf[i][0] + corr[0], xf[i][1] + corr[1]];
        ps[i] = add(
            &pf[i],
            &mul(&mul(&c, &sub(&ps[i + 1], &pp[i + 1])), &transpose(&c)),
        );
    }
    Track {
        t: obs.iter().map(|o| o.t).collect(),
        value: xs.iter().map(|x| x[0]).collect(),
        rate: xs.iter().map(|x| x[1]).collect(),
        var: ps.iter().map(|p| p[0][0]).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic Gaussian noise (LCG + Box-Muller).
    struct Noise(u64);
    impl Noise {
        fn uniform(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let (u, v) = (self.uniform(), self.uniform());
            (-2.0 * u.ln()).sqrt() * (2.0 * PI * v).cos()
        }
    }

    fn params(q: f64) -> TrackParams {
        TrackParams {
            q,
            var_value0: 100.0,
            var_rate0: 1e-2,
        }
    }

    fn observe(
        ts: &[f64],
        truth: impl Fn(f64) -> f64,
        sd: f64,
        seed: u64,
        wrap: bool,
    ) -> Vec<Observation> {
        let mut g = Noise(seed);
        ts.iter()
            .map(|&t| {
                let v = truth(t) + sd * g.gauss();
                Observation {
                    t,
                    value: if wrap { wrap_pi(v) } else { v },
                    var: sd * sd,
                }
            })
            .collect()
    }

    #[test]
    fn wrap_is_in_minus_pi_pi() {
        for k in -20..=20 {
            let e = k as f64 * 0.7;
            let w = wrap_pi(e);
            assert!(w > -PI && w <= PI);
            let turns = (e - w) / (2.0 * PI);
            assert!((turns - turns.round()).abs() < 1e-9, "{e} -> {w}");
        }
        assert_eq!(wrap_pi(PI), PI);
        assert_eq!(wrap_pi(-PI), PI);
    }

    /// With (almost) no process noise and a diffuse prior the smoother is
    /// the weighted least-squares line through the observations.
    #[test]
    fn zero_process_noise_is_the_ls_line() {
        let ts: Vec<f64> = (0..40).map(|i| i as f64 * 17.0 + (i % 3) as f64).collect();
        let mut obs = observe(&ts, |t| 0.3 - 2e-3 * t, 0.05, 7, false);
        for (i, o) in obs.iter_mut().enumerate() {
            o.var *= 1.0 + (i % 4) as f64;
        }
        let tr = smooth_level(
            &obs,
            &TrackParams {
                q: 1e-18,
                var_value0: 1e4,
                var_rate0: 1e4,
            },
        );
        let w: Vec<f64> = obs.iter().map(|o| 1.0 / o.var).collect();
        let sw: f64 = w.iter().sum();
        let tm = obs.iter().zip(&w).map(|(o, w)| w * o.t).sum::<f64>() / sw;
        let ym = obs.iter().zip(&w).map(|(o, w)| w * o.value).sum::<f64>() / sw;
        let sxx: f64 = obs
            .iter()
            .zip(&w)
            .map(|(o, w)| w * (o.t - tm).powi(2))
            .sum();
        let sxy: f64 = obs
            .iter()
            .zip(&w)
            .map(|(o, w)| w * (o.t - tm) * (o.value - ym))
            .sum();
        let slope = sxy / sxx;
        for (i, &t) in tr.t.iter().enumerate() {
            let ls = ym + slope * (t - tm);
            assert!(
                (tr.value[i] - ls).abs() < 1e-5,
                "{i}: {} vs {ls}",
                tr.value[i]
            );
            assert!((tr.rate[i] - slope).abs() < 1e-8);
        }
    }

    /// A frequency offset turns the phase through many cycles; the wrapped
    /// observations are unwrapped by the filter.
    #[test]
    fn phase_ramp_is_unwrapped() {
        let ts: Vec<f64> = (0..300).map(|i| 34.0 * i as f64).collect();
        let slope = 2.0 * PI * 1.0 / 1500.0; // 1 Hz at 1500 Bd, per symbol
        let truth = |t: f64| 0.8 + slope * t;
        let obs = observe(&ts, truth, 0.1, 11, true);
        let tr = smooth_phase(&obs, &params(1e-12));
        let mut worst = 0.0f64;
        for k in 0..ts.len() * 34 {
            let t = k as f64;
            worst = worst.max((tr.at(t) - truth(t)).abs());
        }
        assert!(worst < 0.05, "worst error {worst} rad");
        // 300 x 34 symbols at 1 Hz / 1500 Bd: about 13.6 pi.
        assert!(tr.value.last().unwrap() - tr.value[0] > 13.0 * PI);
    }

    /// The smoothed track beats every single observation and the forward
    /// filter alone at the block start.
    #[test]
    fn smoothing_reduces_the_error() {
        let ts: Vec<f64> = (0..100).map(|i| 34.0 * i as f64).collect();
        let truth = |t: f64| -1.0 + 0.3 * (2.0 * PI * t / 6000.0).sin();
        let sd = 0.2;
        let (mut mse_s, mut mse_o) = (0.0, 0.0);
        for seed in 0..20 {
            let obs = observe(&ts, truth, sd, 100 + seed, true);
            let tr = smooth_phase(&obs, &params(1e-9));
            for (i, o) in obs.iter().enumerate() {
                mse_s += (tr.value[i] - truth(o.t)).powi(2);
                mse_o += wrap_pi(o.value - truth(o.t)).powi(2);
            }
        }
        assert!(mse_s < 0.15 * mse_o, "smoothed {mse_s} vs raw {mse_o}");
    }

    #[test]
    fn smoothed_variance_is_lower_inside_the_block() {
        let ts: Vec<f64> = (0..50).map(|i| i as f64).collect();
        let obs = observe(&ts, |_| 0.0, 0.1, 3, false);
        let tr = smooth_level(&obs, &params(1e-6));
        assert!(tr.var[25] < tr.var[0] && tr.var[25] < tr.var[49]);
        assert!(tr.var.iter().all(|&v| v > 0.0 && v < 0.01));
    }

    #[test]
    fn hermite_interpolation_is_exact_on_a_line() {
        let ts = [0.0, 10.0, 25.0, 40.0];
        let obs = observe(&ts, |t| 1.0 + 0.01 * t, 0.0, 1, false)
            .into_iter()
            .map(|mut o| {
                o.var = 1e-12;
                o
            })
            .collect::<Vec<_>>();
        let tr = smooth_level(&obs, &params(1e-12));
        for t in [-5.0, 3.0, 17.5, 33.0, 50.0] {
            assert!((tr.at(t) - (1.0 + 0.01 * t)).abs() < 1e-6, "t = {t}");
        }
    }

    #[test]
    fn group_observation_of_clean_symbols() {
        let d: Vec<Complex64> = (0..4)
            .map(|k| Complex64::from_polar(1.3, PI / 4.0 + k as f64 * PI / 2.0))
            .collect();
        let rot = Complex64::from_polar(0.7, 0.4);
        let y: Vec<Complex64> = d.iter().map(|s| s * rot).collect();
        let (ph, lv) = group_observation(5.5, &y, &d, 0.01).unwrap();
        assert!((ph.value - 0.4).abs() < 1e-12 && (lv.value - 0.7).abs() < 1e-12);
        assert_eq!(ph.t, 5.5);
        let e = 4.0 * 1.3 * 1.3;
        assert!((lv.var - 0.01 / (2.0 * e)).abs() < 1e-15);
        assert!((ph.var - lv.var / 0.49).abs() < 1e-15);
        assert!(group_observation(0.0, &[], &[], 0.01).is_none());
    }

    #[test]
    fn empty_track() {
        let tr = smooth_phase(&[], &params(1e-6));
        assert_eq!(tr.at(3.0), 0.0);
    }
}

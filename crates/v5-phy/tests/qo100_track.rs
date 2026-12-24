//! TX -> QO-100 link -> one superframe of a followed burst at its predicted
//! place (spec section 8, "Following"): found with its estimates whatever
//! the error of the prediction the tracker allows for, and nothing found
//! where the followed mode is not on air. The CTRL is required on a steady
//! carrier only: under drift the window decoder reads it, after its carrier
//! track.

mod common;

use std::sync::OnceLock;

use common::{qo100_rx_bw_hz, random_burst, speech_like, Gauss, Qo100Link, FS, QO100_SDR_RX_BW_HZ};
use v5_phy::rx::acquire::Acquirer;
use v5_phy::rx::track::SfSearch;
use v5_phy::{Profile, QO100_FAMILY};

fn acquirer() -> &'static Acquirer {
    static A: OnceLock<Acquirer> = OnceLock::new();
    A.get_or_init(|| Acquirer::new(QO100_FAMILY.profiles))
}

fn link(seed: u64, rx_bw_hz: f64) -> Qo100Link {
    Qo100Link {
        snr_db: 14.0,
        cfo_hz: -120.0,
        cfo_rate_hz_s: 0.0,
        linewidth_hz: 0.0,
        drift_ppm: 0.0,
        seed,
        rx_bw_hz,
        rx_shift_hz: 0.0,
    }
}

/// Audio before the predicted start of an SF in its span (s).
const LEAD_S: f64 = 0.2;

#[test]
fn every_profile_at_its_predicted_place() {
    let idx: Vec<usize> = (0..QO100_FAMILY.profiles.len()).collect();
    let fails: Vec<String> = common::parallel(&idx, 4, |&i| {
        let p = &QO100_FAMILY.profiles[i];
        let mut fails = Vec::new();
        // (clock ppm, drift Hz/s, line width Hz)
        for (k, (ppm, rate, lw)) in [
            (-150.0, 0.0, 0.0),
            (150.0, 0.5, 0.0),
            (40.0, 0.3, 1.0),
            // A transmitter warming up (on air, 2026-12-20).
            (20.0, -1.7, 0.0),
        ]
        .into_iter()
        .enumerate()
        {
            let l = Qo100Link {
                drift_ppm: ppm,
                cfo_rate_hz_s: rate,
                linewidth_hz: lw,
                ..link(9000 + (10 * i + k) as u64, qo100_rx_bw_hz(p))
            };
            let cap = l.capture(p, &random_burst(p, 2, l.seed), &vec![0.0; FS as usize / 2]);
            let t1 = cap.sf_starts[1];
            let sf_s = (p.l_sf() * p.sps) as f64 / FS;
            let t_mid = (t1 - 0.5 * FS) / FS + 0.5 * sf_s;
            let cfo = l.expected_cfo_hz(&cap) + rate * t_mid;
            // Rate of the SF before: a drift of 1.7 Hz/s slows down.
            let drift_hz_per_s = if rate < -1.0 { rate - 0.5 } else { 0.0 };
            // Prediction off by up to 100 ms, 2 Hz and 3 ppm.
            for (late_s, off_hz, off_ppm) in [(0.0, 0.0, 0.0), (0.1, -2.0, 3.0), (-0.05, 2.0, -3.0)]
            {
                let start = t1 - late_s * FS;
                let a = (start - LEAD_S * FS) as usize;
                let near = SfSearch::Near {
                    start: start - a as f64,
                    sfo_ppm: cap.sfo_ppm + off_ppm,
                    cfo_hz: cfo + off_hz,
                    drift_hz_per_s,
                    span_hz: 2.0,
                };
                let coarse = SfSearch::Coarse {
                    start: start - a as f64,
                    sfo_ppm: 0.0,
                    cfo_hz: cfo + off_hz,
                    drift_hz_per_s,
                };
                for search in [near, coarse] {
                    let what = format!("{} {ppm} ppm {rate} Hz/s {search:?}", p.name);
                    let Some(d) = acquirer().locate(&cap.audio[a..], p.index, &search) else {
                        fails.push(format!("{what}: not found"));
                        continue;
                    };
                    let e_t = (d.start + a as f64 - t1) / p.sps as f64;
                    let (e_f, e_c) = (d.cfo_hz - cfo, d.sfo_ppm - cap.sfo_ppm);
                    // Under drift the CFO of an SF is its mean; under phase
                    // noise it is only that precise (tests/qo100_acquire.rs).
                    let f_tol = match (lw > 0.0, rate != 0.0) {
                        (true, _) => 0.75,
                        (_, true) => 0.1,
                        _ => 0.05,
                    };
                    if e_t.abs() > 0.125 || e_f.abs() > f_tol || e_c.abs() > 10.0 {
                        fails.push(format!(
                            "{what}: timing {e_t:.3} sym, cfo {e_f:.3} Hz, sfo {e_c:.2} ppm"
                        ));
                    }
                    if lw == 0.0 && (d.drift_hz_per_s - rate).abs() > 0.1 {
                        fails.push(format!("{what}: rate {:.2} Hz/s", d.drift_hz_per_s));
                    }
                    if d.ctrl.is_some_and(|c| c.sf_counter != 1)
                        || (rate == 0.0 && d.ctrl.is_none())
                    {
                        fails.push(format!("{what}: CTRL {:?}", d.ctrl));
                    }
                }
            }
        }
        fails
    })
    .concat();
    assert!(fails.is_empty(), "{fails:#?}");
}

/// A carrier 30 Hz off the prediction is out of the narrow grid; the coarse
/// attempt finds it.
#[test]
fn coarse_attempt_recovers_a_wrong_cfo() {
    let p = QO100_FAMILY.profile_by_name("HIGH").expect("profile");
    recovers_a_wrong_cfo(&link(9500, qo100_rx_bw_hz(p)), None);
}

/// The same at a receiver with an RX audio shift, a station 10 dB stronger
/// 2.7 kHz higher.
#[test]
fn coarse_attempt_on_a_shifted_receiver_with_a_neighbour() {
    let l = Qo100Link {
        rx_shift_hz: 1300.0,
        ..link(9510, 5500.0)
    };
    let other = Qo100Link {
        cfo_hz: l.cfo_hz + 2700.0,
        snr_db: 60.0,
        seed: 9511,
        ..l
    };
    recovers_a_wrong_cfo(&l, Some(&other));
}

fn recovers_a_wrong_cfo(l: &Qo100Link, neighbour: Option<&Qo100Link>) {
    let p = QO100_FAMILY.profile_by_name("HIGH").expect("profile");
    let mut cap = l.capture(p, &random_burst(p, 2, l.seed), &vec![0.0; FS as usize / 2]);
    if let Some(n) = neighbour {
        let other = n.capture(p, &random_burst(p, 2, n.seed), &vec![0.0; FS as usize / 2]);
        for (x, y) in cap.audio.iter_mut().zip(&other.audio) {
            *x += 10f32.powf(0.5) * y;
        }
    }
    let want = l.expected_cfo_hz(&cap);
    let a = (cap.sf_starts[1] - LEAD_S * FS) as usize;
    let start = cap.sf_starts[1] - a as f64;
    let near = SfSearch::Near {
        start,
        sfo_ppm: 0.0,
        cfo_hz: want + 30.0,
        drift_hz_per_s: 0.0,
        span_hz: 2.0,
    };
    let x = &cap.audio[a..];
    assert!(acquirer()
        .locate(x, p.index, &near)
        .is_none_or(|d| d.ctrl.is_none()));
    let coarse = SfSearch::Coarse {
        start,
        sfo_ppm: 0.0,
        cfo_hz: want + 30.0,
        drift_hz_per_s: 0.0,
    };
    let d = acquirer().locate(x, p.index, &coarse).expect("coarse");
    assert!((d.cfo_hz - want).abs() < 0.05, "{}", d.cfo_hz);
}

/// Nothing in noise, in speech, or where another mode of the same symbol
/// rate is on air.
#[test]
fn nothing_where_the_mode_is_not_on_air() {
    let n = (60.0 * FS) as usize;
    let other: &Profile = QO100_FAMILY.profile_by_name("HIGH8").expect("profile");
    let l = link(9600, QO100_SDR_RX_BW_HZ);
    let modem = l.capture(other, &random_burst(other, 8, 1), &[]).audio;
    let audios = [
        ("noise", l.run(&Gauss::new(91).vec(n), &[])),
        ("speech", l.run(&speech_like(n, 92), &[])),
        ("HIGH8", modem),
    ];
    let idx: Vec<usize> = (0..QO100_FAMILY.profiles.len()).collect();
    let found: Vec<String> = common::parallel(&idx, 4, |&i| {
        let p = &QO100_FAMILY.profiles[i];
        let w = ((p.l_sf_meta() * p.sps) as f64 + 2.0 * LEAD_S * FS) as usize;
        let mut found = Vec::new();
        for (name, x) in audios.iter().filter(|(n, _)| *n != p.name) {
            for a in (0..x.len().saturating_sub(w)).step_by(FS as usize) {
                let start = LEAD_S * FS;
                for search in [
                    SfSearch::Near {
                        start,
                        sfo_ppm: 0.0,
                        cfo_hz: -120.0,
                        drift_hz_per_s: 0.0,
                        span_hz: 4.0,
                    },
                    SfSearch::Coarse {
                        start,
                        sfo_ppm: 0.0,
                        cfo_hz: -120.0,
                        drift_hz_per_s: 0.0,
                    },
                ] {
                    if let Some(d) = acquirer().locate(&x[a..a + w], p.index, &search) {
                        found.push(format!("{} in {name} at {a}: ratio {:.2}", p.name, d.ratio));
                    }
                }
            }
        }
        found
    })
    .concat();
    assert!(found.is_empty(), "{found:#?}");
}

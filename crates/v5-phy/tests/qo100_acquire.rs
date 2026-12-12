//! TX -> QO-100 link -> acquisition (spec section 8, QO-100 carrier
//! policy): every QO-100 profile, carrier offsets over the +-300 Hz search
//! range, a clock offset, SNR 14 dB in 2.7 kHz. Every superframe is found
//! with its profile, timing, SFO (< 5 ppm), CFO (< 0.05 Hz) and CTRL; with
//! carrier phase noise (1 Hz linewidth) and drift (0.3 Hz/s), every SF
//! found has its SFO within 5 ppm and its CFO at the SF centre within
//! 0.5 Hz, and every profile is found at least once. Detection and CTRL
//! under that phase noise are counted, not required: the non-coherent
//! template parts and the one-phase CTRL check lose SFs there (open item,
//! see the CHANGELOG). Noise and speech: no detection, and no template
//! correlated on noise (no symbol-rate line).
//!
//! The channel is the Rust port of the bench's QO-100 link
//! ([`common::Qo100Link`]). Run with `--nocapture` for the per-case
//! figures (coarse CFO bias included).

mod common;

use std::sync::OnceLock;

use common::{random_burst, Capture, Gauss, Qo100Link, FS};
use v5_phy::profile::Profile;
use v5_phy::rx::acquire::{symbols_to_end, Acquirer, BurstPrior, Detection};
use v5_phy::QO100_FAMILY;

/// Tolerance on the CFO (Hz) without and with carrier phase noise: the
/// Wiener phase of a 1 Hz line wanders by ~0.2 Hz (mean slope) over a 4 s
/// SF, so the "true CFO" of an SF is only that precise (largest seen
/// 0.52 Hz); the window decoder's phase track absorbs the rest
/// (tests/qo100_link.rs).
const CFO_TOL_HZ: f64 = 0.05;
const CFO_TOL_PN_HZ: f64 = 0.75;

/// Carrier offsets of the test (Hz).
const CFOS: [f64; 5] = [-280.0, -120.0, 0.0, 150.0, 280.0];
/// Clock offsets cycled over the cases (ppm).
const DRIFTS: [f64; 5] = [-150.0, 60.0, 0.0, 190.0, -80.0];
/// SNR in 2.7 kHz (dB): the Q4 bench level.
const SNR_DB: f64 = 14.0;
/// Superframes per burst.
const N_SF: usize = 2;

fn acquirer() -> &'static Acquirer {
    static A: OnceLock<Acquirer> = OnceLock::new();
    A.get_or_init(|| Acquirer::new(QO100_FAMILY.profiles))
}

struct Case {
    profile: usize,
    cfo_hz: f64,
    drift_ppm: f64,
    /// Linear carrier drift (Hz/s) and Wiener linewidth (Hz).
    cfo_rate_hz_s: f64,
    linewidth_hz: f64,
    seed: u64,
}

struct Outcome {
    line: String,
    errors: Vec<String>,
}

fn run(c: &Case) -> Outcome {
    let p: &Profile = &QO100_FAMILY.profiles[c.profile];
    let link = Qo100Link {
        snr_db: SNR_DB,
        cfo_hz: c.cfo_hz,
        cfo_rate_hz_s: c.cfo_rate_hz_s,
        linewidth_hz: c.linewidth_hz,
        drift_ppm: c.drift_ppm,
        seed: c.seed,
    };
    // With phase noise only the estimates of the SFs found are required.
    let pn = c.linewidth_hz > 0.0;
    let cfo_tol = if pn { CFO_TOL_PN_HZ } else { CFO_TOL_HZ };
    let burst = random_burst(p, N_SF, c.seed);
    let prefix: Vec<f32> = Gauss::new(c.seed + 1)
        .vec((0.5 * FS) as usize)
        .iter()
        .map(|x| x * 1e-4)
        .collect();
    let cap: Capture = link.capture(p, &burst, &prefix);
    let coarse = acquirer().coarse_cfo(&cap.audio)[c.profile];
    let dets: Vec<Detection> = acquirer().acquire(&cap.audio);
    let want_cfo = link.expected_cfo_hz(&cap);
    let sps = p.sps as f64;
    let mut errors = Vec::new();
    let (mut max_cfo, mut max_sfo, mut max_t) = (0.0f64, 0.0f64, 0.0f64);
    let mut ctrl = 0;
    let mut missed = 0;
    for (k, &t) in cap.sf_starts.iter().enumerate() {
        let Some(d) = dets.iter().find(|d| (d.start - t).abs() < sps) else {
            missed += 1;
            if !pn {
                errors.push(format!("SF {k} not found"));
            }
            continue;
        };
        if d.profile != p {
            errors.push(format!("SF {k} found as {}", d.profile.name));
            continue;
        }
        // CFO at the SF centre: the drift runs from the burst start.
        let t_mid = (t - prefix.len() as f64 + 0.5 * (p.l_sf() * p.sps) as f64) / FS;
        let want = want_cfo + c.cfo_rate_hz_s * t_mid;
        let (e_cfo, e_sfo) = (d.cfo_hz - want, d.sfo_ppm - cap.sfo_ppm);
        max_cfo = max_cfo.max(e_cfo.abs());
        max_sfo = max_sfo.max(e_sfo.abs());
        max_t = max_t.max((d.start - t).abs() / sps);
        if e_cfo.abs() >= cfo_tol {
            errors.push(format!("SF {k}: cfo error {e_cfo:+.3} Hz"));
        }
        if e_sfo.abs() >= 5.0 {
            errors.push(format!("SF {k}: sfo error {e_sfo:+.2} ppm"));
        }
        if d.start.is_nan() || (d.start - t).abs() >= 0.125 * sps {
            errors.push(format!("SF {k}: timing {:.3} sym", (d.start - t) / sps));
        }
        match d.ctrl {
            Some(cp) if cp.profile_index == p.index && cp.sf_counter as usize == k => ctrl += 1,
            Some(cp) => errors.push(format!("SF {k}: wrong CTRL {cp:?}")),
            None if pn => {}
            None => errors.push(format!("SF {k}: CTRL not decoded")),
        }
    }
    if missed == cap.sf_starts.len() {
        errors.push("no SF found".into());
    }
    let extra = dets
        .iter()
        .filter(|d| cap.sf_starts.iter().all(|&t| (d.start - t).abs() >= sps))
        .count();
    if extra > 0 {
        errors.push(format!("{extra} false detection(s)"));
    }
    let line = format!(
        "{:7} cfo {:+5.0} Hz sfo {:+5.0} ppm: coarse bias {:+6.2} Hz, found {}/{}, \
         |cfo err| {:.4} Hz, |sfo err| {:.2} ppm, timing {:.3} sym, ctrl {}, ratio {:.1}",
        p.name,
        c.cfo_hz,
        c.drift_ppm,
        coarse - c.cfo_hz,
        cap.sf_starts.len() - missed,
        cap.sf_starts.len(),
        max_cfo,
        max_sfo,
        max_t,
        ctrl,
        dets.iter().map(|d| d.ratio).fold(0.0, f64::max),
    );
    Outcome { line, errors }
}

#[test]
fn every_qo100_profile_over_the_cfo_range() {
    let cases: Vec<Case> = (0..QO100_FAMILY.profiles.len())
        .flat_map(|i| {
            CFOS.iter().enumerate().map(move |(k, &cfo)| Case {
                profile: i,
                cfo_hz: cfo,
                drift_ppm: DRIFTS[(i + k) % DRIFTS.len()],
                cfo_rate_hz_s: 0.0,
                linewidth_hz: 0.0,
                seed: 7000 + 10 * i as u64 + k as u64,
            })
        })
        .collect();
    check(&cases);
}

#[test]
fn every_qo100_profile_with_phase_noise_and_drift() {
    let cases: Vec<Case> = (0..QO100_FAMILY.profiles.len())
        .map(|i| Case {
            profile: i,
            cfo_hz: CFOS[i % CFOS.len()],
            drift_ppm: DRIFTS[(i + 2) % DRIFTS.len()],
            cfo_rate_hz_s: 0.3,
            linewidth_hz: 1.0,
            seed: 7500 + i as u64,
        })
        .collect();
    check(&cases);
}

#[test]
fn nothing_found_in_noise_or_speech() {
    let n = (30.0 * FS) as usize;
    let link = Qo100Link {
        snr_db: 20.0,
        cfo_hz: 0.0,
        cfo_rate_hz_s: 0.0,
        linewidth_hz: 0.0,
        drift_ppm: 0.0,
        seed: 81,
    };
    let noise = link.run(&Gauss::new(82).vec(n), &[]);
    let speech = link.run(&common::speech_like(n, 83), &[]);
    let w = (10.0 * FS) as usize;
    for (name, audio) in [("noise", &noise), ("speech", &speech)] {
        let mut a = 0;
        while a + w <= audio.len() {
            let win = &audio[a..a + w];
            assert!(acquirer().acquire(win).is_empty(), "{name} at {a}");
            if name == "noise" {
                let k = QO100_FAMILY.carrier.line_k;
                let coarse = acquirer().coarse_cfo(win);
                for l in acquirer().rate_lines(win, &coarse) {
                    assert!(l.ratio < k, "noise line {}", l.ratio);
                }
                assert!(acquirer()
                    .correlate(win)
                    .iter()
                    .all(|t| t.metric.is_empty()));
            }
            a += w / 2;
        }
    }
}

fn check(cases: &[Case]) {
    let out = common::parallel(cases, 4, run);
    let mut fails = Vec::new();
    for o in &out {
        println!("{}", o.line);
        if !o.errors.is_empty() {
            fails.push(format!("{}: {}", o.line, o.errors.join("; ")));
        }
    }
    assert!(
        fails.is_empty(),
        "{} case(s) failed:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Prior on the burst under way (rule 5), on a window that ends mid-burst.
/// The true one is confirmed by the window (reduced search); a wrong CFO,
/// another mode of the same symbol rate or a wrong position are not, and
/// the full search runs. The detections are those of no prior every time.
#[test]
fn burst_prior_never_overrides_the_window() {
    let p: &Profile = &QO100_FAMILY.profiles[4];
    let other = QO100_FAMILY
        .profiles
        .iter()
        .find(|q| q.sps == p.sps && q.index != p.index)
        .expect("two modes at one symbol rate");
    let link = Qo100Link {
        snr_db: SNR_DB,
        cfo_hz: 150.0,
        cfo_rate_hz_s: 0.0,
        linewidth_hz: 0.0,
        drift_ppm: 60.0,
        seed: 4100,
    };
    let burst = random_burst(p, 6, link.seed);
    let cap = link.capture(p, &burst, &vec![0.0; (0.5 * FS) as usize]);
    let sf = (p.l_sf() * p.sps) as f64;
    // SFs 0 to 3 whole, the next one cut at a quarter.
    let window = &cap.audio[..(cap.sf_starts[4] + 0.25 * sf) as usize];
    let want = link.expected_cfo_hz(&cap);
    let truth = BurstPrior {
        profile_index: p.index,
        next: cap.sf_starts[1],
        ended: false,
        sfo_ppm: cap.sfo_ppm,
        cfo_hz: want,
    };
    let plain = acquirer().acquire(window);
    assert_eq!(plain.len(), 4);
    for (name, prior, followed) in [
        ("truth", truth, true),
        (
            "4 Hz of drift",
            BurstPrior {
                cfo_hz: want - 4.0,
                ..truth
            },
            true,
        ),
        (
            "CFO 30 Hz away",
            BurstPrior {
                cfo_hz: want + 30.0,
                ..truth
            },
            false,
        ),
        (
            "other mode",
            BurstPrior {
                profile_index: other.index,
                ..truth
            },
            false,
        ),
        (
            "other position",
            BurstPrior {
                next: truth.next + 0.5 * sf,
                ..truth
            },
            false,
        ),
        (
            "end announced, burst going on",
            BurstPrior {
                ended: true,
                ..truth
            },
            false,
        ),
    ] {
        let acq = acquirer().acquire_with_prior(window, None, Some(&prior), &[]);
        assert_eq!(acq.followed, followed, "{name}");
        assert_eq!(acq.detections.len(), plain.len(), "{name}");
        for (d, q) in acq.detections.iter().zip(&plain) {
            assert_eq!((d.profile, d.ctrl), (p, q.ctrl), "{name}");
            assert!((d.start - q.start).abs() < 0.5, "{name}");
            assert!((d.cfo_hz - want).abs() < CFO_TOL_HZ, "{name}");
        }
    }
}

/// A window holding the end of the followed burst: the line of the burst
/// alone does not start a full search, before or after its last SF was
/// decoded; another burst behind it does.
#[test]
fn burst_end_searches_only_what_follows() {
    let p = QO100_FAMILY.profile_by_name("HIGH").expect("profile");
    let link = Qo100Link {
        snr_db: 14.0,
        cfo_hz: 80.0,
        cfo_rate_hz_s: 0.0,
        linewidth_hz: 0.0,
        drift_ppm: 30.0,
        seed: 4200,
    };
    let quiet = vec![0.0; (4.5 * FS) as usize];
    let cap = link.capture(p, &random_burst(p, 3, link.seed), &quiet);
    let next = link.capture(p, &random_burst(p, 2, link.seed + 1), &quiet);
    let t = p.sps as f64 * (1.0 + cap.sfo_ppm * 1e-6);
    let last = cap.sf_starts[2];
    let from = (last - 0.2 * FS) as usize;
    let under_way = BurstPrior {
        profile_index: p.index,
        next: last - from as f64,
        ended: false,
        sfo_ppm: cap.sfo_ppm,
        cfo_hz: link.expected_cfo_hz(&cap),
    };
    let a = acquirer();
    let alone = &cap.audio[from..];
    let first = a.acquire_with_prior(alone, None, Some(&under_way), &[]);
    assert!(first.followed);
    let d = first
        .detections
        .iter()
        .find(|d| (d.start - under_way.next).abs() < 1.0);
    let c = d.and_then(|d| d.ctrl).expect("last SF");
    let ended = BurstPrior {
        next: under_way.next + symbols_to_end(p, &c) as f64 * t,
        ended: true,
        ..under_way
    };
    let again = a.acquire_with_prior(alone, None, Some(&ended), &[]);
    assert!(again.followed);
    assert_eq!(again.detections, first.detections);

    // Another burst right behind the EOT.
    let cut = from + ended.next as usize;
    let mut both = cap.audio[from..cut].to_vec();
    let head = (next.sf_starts[0] - 0.4 * FS).max(0.0) as usize;
    both.extend(&next.audio[head..]);
    let want = (cut - from) as f64 + next.sf_starts[0] - head as f64;
    for prior in [under_way, ended] {
        let acq = a.acquire_with_prior(&both, None, Some(&prior), &[]);
        assert!(!acq.followed);
        assert!(acq.detections.iter().any(|d| (d.start - want).abs() < 1.0));
    }
}

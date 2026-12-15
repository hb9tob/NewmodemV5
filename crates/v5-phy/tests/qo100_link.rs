//! TX -> QO-100 link -> window decoder (spec sections 8 and 9): the
//! carrier offset, drift, phase noise and clock offset of the bench's QO-100
//! scenarios, every QO-100 profile, codewords collected over sliding
//! stateless windows as the worker runs them (each window decoded from
//! scratch, codewords deduplicated by superframe and index).
//!
//! - Q3-like: CFO -280 Hz, drift 0.3 Hz/s, 1 Hz linewidth, 40 dB.
//! - Q4-like: Q3 + clock -150 ppm, 14 dB in 2.7 kHz.
//! - Drift: 0.5 Hz/s (spec target) over a 60 s burst.
//! - Q5: Q3 received by an SDR with an RX audio shift of 1300 Hz and a
//!   5.5 kHz filter (spec section 1): the decoder knows the shift and
//!   searches the CFO around the shifted centre.
//!
//! Every codeword decodes for every profile but HIGH+ and TURBO+
//! (32APSK, reported only).
//! Run with `--nocapture` for the per-profile figures.

mod common;

use std::collections::BTreeSet;
use std::sync::OnceLock;

use common::{qo100_rx_bw_hz, random_burst, random_content, Qo100Link, FS, QO100_BW_HZ};
use v5_dsp::profile_types::ConstellationType;
use v5_phy::ctrl::FLAG_META;
use v5_phy::profile::Profile;
use v5_phy::rx::window::{CwKind, Prior, WindowDecoder};
use v5_phy::QO100_FAMILY;

/// Analysis window and hop (s): every SF (<= 4.3 s with META) lies whole
/// in at least one window.
const WINDOW_S: f64 = 10.0;
const HOP_S: f64 = 4.0;
/// Silence before the burst (s) and after it.
const GUARD_S: f64 = 0.5;

fn decoder() -> &'static WindowDecoder {
    static D: OnceLock<WindowDecoder> = OnceLock::new();
    D.get_or_init(|| WindowDecoder::new(QO100_FAMILY.profiles))
}

/// RX audio shift of the Q5 station (Hz) and its SDR filter (Hz).
const Q5_SHIFT_HZ: f64 = 1300.0;
const Q5_RX_BW_HZ: f64 = 5500.0;

fn shifted_decoder() -> &'static WindowDecoder {
    static D: OnceLock<WindowDecoder> = OnceLock::new();
    D.get_or_init(|| WindowDecoder::new(QO100_FAMILY.profiles).with_audio_shift(Q5_SHIFT_HZ))
}

struct Run {
    cw_ok: usize,
    cw_sent: usize,
    wrong: usize,
    /// Largest |CFO error| of the SFs decoded (Hz, against the true CFO at
    /// the SF centre).
    cfo_err: f64,
}

/// Send `n_sf` superframes of `p` through `link`, decode over sliding
/// windows, count the codewords recovered (META and DATA, each once).
fn run(p: &'static Profile, link: &Qo100Link, n_sf: usize) -> Run {
    let burst = random_burst(p, n_sf, link.seed);
    let (packets, meta) = random_content(p, n_sf, link.seed);
    let guard = vec![0.0f32; (GUARD_S * FS) as usize];
    let cap = link.capture(p, &burst, &guard);
    let mut audio = cap.audio.clone();
    audio.extend(std::iter::repeat_n(0.0, (WINDOW_S * FS) as usize));
    let want_cfo = link.expected_cfo_hz(&cap);
    let sps = p.sps as f64;
    let cw_sent: usize = burst
        .superframes
        .iter()
        .map(|sf| p.n_cw() + usize::from(sf.ctrl.has_flag(FLAG_META)))
        .sum();
    let (w, h) = ((WINDOW_S * FS) as usize, (HOP_S * FS) as usize);
    let mut got: BTreeSet<(usize, Option<u16>)> = BTreeSet::new();
    let (mut wrong, mut cfo_err) = (0, 0.0f64);
    let mut a = 0;
    let dec = if link.rx_shift_hz == 0.0 {
        decoder()
    } else {
        assert_eq!(link.rx_shift_hz, Q5_SHIFT_HZ, "one shifted decoder");
        shifted_decoder()
    };
    while a + w <= audio.len() {
        let res = dec.decode(&audio[a..a + w], a as u64, &Prior::default(), &[]);
        for r in res.sfs.iter().filter(|r| r.profile == p) {
            let t = r.start;
            let Some(s) = cap.sf_starts.iter().position(|&x| (t - x).abs() < sps) else {
                continue;
            };
            let t_mid =
                (cap.sf_starts[s] - guard.len() as f64) / FS + 0.5 * (p.l_sf() * p.sps) as f64 / FS;
            if !r.cws.is_empty() {
                cfo_err = cfo_err.max((r.cfo_hz - (want_cfo + link.cfo_rate_hz_s * t_mid)).abs());
            }
            for cw in &r.cws {
                let (key, want): ((usize, Option<u16>), &[u8]) = match cw.kind {
                    CwKind::Meta => ((s, None), &meta),
                    // Without ESI (CTRL lost, grid guessed) the layer above
                    // keeps a codeword only once a CTRL fixes the grid.
                    CwKind::Data { esi: None, .. } => continue,
                    CwKind::Data { index, .. } => {
                        ((s, Some(index)), &packets[s * p.n_cw() + index as usize])
                    }
                };
                if cw.bytes == want {
                    got.insert(key);
                } else {
                    wrong += 1;
                }
            }
        }
        a += h;
    }
    Run {
        cw_ok: got.len(),
        cw_sent,
        wrong,
        cfo_err,
    }
}

/// Every profile through `link`; all but the 32APSK and 64APSK ones (HIGH+,
/// TURBO+, TURBO++: reported only, they need more than the 14 dB of Q4) must
/// decode every codeword. None may decode a wrong codeword.
fn check(name: &str, link: Qo100Link, n_sf: usize) {
    let idx: Vec<usize> = (0..QO100_FAMILY.profiles.len()).collect();
    let out = common::parallel(&idx, 4, |&i| {
        let p = &QO100_FAMILY.profiles[i];
        let l = Qo100Link {
            seed: link.seed + i as u64,
            // The station's filter, never narrower than the profile needs.
            rx_bw_hz: link.rx_bw_hz.max(qo100_rx_bw_hz(p)),
            ..link
        };
        (p, run(p, &l, n_sf))
    });
    let mut fails = Vec::new();
    for (p, r) in &out {
        let line = format!(
            "{name} {:7}: CW {}/{} ({} wrong), max |cfo err| {:.3} Hz",
            p.name, r.cw_ok, r.cw_sent, r.wrong, r.cfo_err
        );
        println!("{line}");
        let reported_only = matches!(
            p.constellation,
            ConstellationType::Apsk32 | ConstellationType::Apsk64
        );
        if r.wrong > 0 || (!reported_only && r.cw_ok < r.cw_sent) {
            fails.push(line);
        }
    }
    assert!(fails.is_empty(), "{fails:#?}");
}

#[test]
fn q3_drift_and_phase_noise() {
    check(
        "Q3",
        Qo100Link {
            snr_db: 40.0,
            cfo_hz: -280.0,
            cfo_rate_hz_s: 0.3,
            linewidth_hz: 1.0,
            drift_ppm: 0.0,
            seed: 3100,
            rx_bw_hz: QO100_BW_HZ,
            rx_shift_hz: 0.0,
        },
        3,
    );
}

#[test]
fn q4_q3_with_clock_offset_at_14_db() {
    check(
        "Q4",
        Qo100Link {
            snr_db: 14.0,
            cfo_hz: -280.0,
            cfo_rate_hz_s: 0.3,
            linewidth_hz: 1.0,
            drift_ppm: -150.0,
            seed: 3200,
            rx_bw_hz: QO100_BW_HZ,
            rx_shift_hz: 0.0,
        },
        3,
    );
}

#[test]
fn q5_q3_through_a_shifted_sdr_receiver() {
    check(
        "Q5",
        Qo100Link {
            snr_db: 40.0,
            cfo_hz: -280.0,
            cfo_rate_hz_s: 0.3,
            linewidth_hz: 1.0,
            drift_ppm: 0.0,
            seed: 3100,
            rx_bw_hz: Q5_RX_BW_HZ,
            rx_shift_hz: Q5_SHIFT_HZ,
        },
        3,
    );
}

/// Spec section 9: CFO drift up to 0.5 Hz/s, here over a 60 s burst (the
/// carrier moves by 30 Hz from the first SF to the last).
#[test]
fn drift_half_hz_per_second_over_60_s() {
    check(
        "drift",
        Qo100Link {
            snr_db: 20.0,
            cfo_hz: -100.0,
            cfo_rate_hz_s: 0.5,
            linewidth_hz: 0.0,
            drift_ppm: 60.0,
            seed: 3300,
            rx_bw_hz: QO100_BW_HZ,
            rx_shift_hz: 0.0,
        },
        15,
    );
}

//! TX -> channel -> window decoder (spec sections 4-8): every profile
//! through the bench scenarios S1 (clean), S4 (speech before, 2 hops),
//! S7 (clock offset +-105 / +-200 ppm) and S9 (speech before, 2 hops,
//! -105 ppm) on the linear `hb9mm` stand-in of `tests/common`; payloads,
//! ESIs, CTRL, META, the SNR estimate against the true Es/N0, and SFs cut
//! by the window edge. The 10-30 dB sweep and the per-stage timing run in
//! `examples/window_study.rs`. Run with `--nocapture` for the figures.

mod common;

use std::sync::OnceLock;

use common::{
    random_burst, random_content, s7, transmit, true_esn0_db, Channel, Run, Scenario,
    BURST_BASE_ESI, BURST_SESSION, FS, S1, S4, S9,
};
use v5_phy::profile::{Profile, PROFILES};
use v5_phy::rx::window::{CwKind, SfResult, WindowDecoder, WindowResult};

fn decoder() -> &'static WindowDecoder {
    static D: OnceLock<WindowDecoder> = OnceLock::new();
    D.get_or_init(WindowDecoder::default)
}

/// Burst SF index of a decoded SF (nearest landmark within one symbol).
fn sf_index(p: &Profile, run: &Run, sf: &SfResult) -> Option<usize> {
    run.cap
        .sf_starts
        .iter()
        .position(|&t| (sf.start - t).abs() < p.sps as f64)
}

#[derive(Default)]
struct Score {
    sf_found: usize,
    ctrl_ok: usize,
    cw_sent: usize,
    cw_ok: usize,
    wrong: usize,
    false_sf: usize,
    snr_err_max: f64,
    evm_db_max: f64,
}

/// Check every decoded payload against the truth.
fn score(p: &Profile, run: &Run, res: &WindowResult, snr_truth: &[f64]) -> Score {
    let mut s = Score {
        evm_db_max: f64::NEG_INFINITY,
        ..Score::default()
    };
    for sf in &run.burst.superframes {
        s.cw_sent += p.n_cw() + usize::from(sf.ctrl.has_flag(v5_phy::ctrl::FLAG_META));
    }
    for r in &res.sfs {
        let Some(i) = sf_index(p, run, r) else {
            s.false_sf += 1;
            continue;
        };
        assert!(!r.partial, "{}: SF {i} partial in a full window", p.name);
        assert_eq!(r.profile.index, p.index);
        s.sf_found += 1;
        let truth_ctrl = run.burst.superframes[i].ctrl;
        if let Some(c) = r.ctrl {
            assert_eq!(c, truth_ctrl, "{}: CTRL of SF {i}", p.name);
            assert_eq!(c.session_id, BURST_SESSION);
            s.ctrl_ok += 1;
        }
        assert_eq!(r.has_meta, truth_ctrl.has_flag(v5_phy::ctrl::FLAG_META));
        for cw in &r.cws {
            let truth: &[u8] = match cw.kind {
                CwKind::Meta => &run.meta,
                CwKind::Data { index, esi } => {
                    let k = i * p.n_cw() + index as usize;
                    if let Some(e) = esi {
                        assert_eq!(e, BURST_BASE_ESI + k as u32, "{}: ESI", p.name);
                    }
                    &run.packets[k]
                }
            };
            if cw.bytes == truth {
                s.cw_ok += 1;
            } else {
                s.wrong += 1;
            }
        }
        s.snr_err_max = s.snr_err_max.max((r.snr_est_db - snr_truth[i]).abs());
        s.evm_db_max = s.evm_db_max.max(r.evm_db);
    }
    s
}

fn run_case(p: &Profile, sc: &Scenario, snr_db: f64, n_sf: usize, seed: u64) -> Score {
    let run = transmit(p, sc, snr_db, n_sf, seed);
    let res = decoder().decode(&run.cap.audio, 0, None);
    let truth: Vec<f64> = (0..n_sf).map(|s| true_esn0_db(p, &run, s)).collect();
    let s = score(p, &run, &res, &truth);
    println!(
        "{:8} {} {:+6.1} ppm {:2} hop {:4.1} dB: SF {}/{} ctrl {} CW {}/{} wrong {} false {} \
         Es/N0 true {:5.1} est {:5.1} (max err {:.2}) EVM {:6.1} dB refined {}",
        p.name,
        sc.name,
        sc.drift_ppm,
        sc.hops,
        snr_db,
        s.sf_found,
        n_sf,
        s.ctrl_ok,
        s.cw_ok,
        s.cw_sent,
        s.wrong,
        s.false_sf,
        truth[0],
        res.sfs.first().map_or(f64::NAN, |r| r.snr_est_db),
        s.snr_err_max,
        s.evm_db_max,
        res.diagnostics.refined,
    );
    s
}

/// Every profile through S1, S4, S7 (one of the four offsets per profile,
/// all four covered) and S9 at 20 dB: every SF, CTRL and codeword decoded,
/// no wrong payload, SNR estimate within 2 dB of the true Es/N0.
#[test]
fn every_profile_every_scenario() {
    let drifts = [105.0, -105.0, 200.0, -200.0];
    let cases: Vec<(usize, Scenario)> = (0..PROFILES.len())
        .flat_map(|i| [S1, S4, s7(drifts[i % 4]), S9].map(|sc| (i, sc)))
        .collect();
    let scores = common::parallel(&cases, 8, |&(i, sc)| {
        run_case(&PROFILES[i], &sc, 20.0, 1, 500 + i as u64)
    });
    for (&(i, sc), s) in cases.iter().zip(scores) {
        let p = &PROFILES[i];
        {
            assert_eq!(s.sf_found, 1, "{} {}", p.name, sc.name);
            assert_eq!(s.false_sf, 0, "{} {}", p.name, sc.name);
            assert_eq!(s.ctrl_ok, 1, "{} {}", p.name, sc.name);
            assert_eq!(s.wrong, 0, "{} {}", p.name, sc.name);
            assert_eq!(s.cw_ok, s.cw_sent, "{} {}", p.name, sc.name);
            assert!(
                s.snr_err_max < 2.0,
                "{} {}: SNR error {}",
                p.name,
                sc.name,
                s.snr_err_max
            );
        }
    }
}

/// Two SFs (the second without META) of the densest profile at the
/// largest clock offset.
#[test]
fn two_superframes_high_pp_200_ppm() {
    let p = &PROFILES[7];
    let s = run_case(p, &s7(-200.0), 22.0, 2, 900);
    assert_eq!((s.sf_found, s.ctrl_ok, s.wrong), (2, 2, 0));
    assert_eq!(s.cw_ok, s.cw_sent);
}

/// SFs cut by the window edges are reported partial and never decoded;
/// the SF fully inside decodes.
#[test]
fn window_edges_give_partial_superframes() {
    let p = &PROFILES[3];
    let run = transmit(p, &S1, 20.0, 2, 77);
    let l_sf = |s: usize| (run.burst.superframes[s].map.len() * p.sps) as f64;
    let (t0, t1) = (run.cap.sf_starts[0], run.cap.sf_starts[1]);

    // End cut: SF 1 is 70 % inside.
    let end = (t1 + 0.7 * l_sf(1)) as usize;
    let res = decoder().decode(&run.cap.audio[..end], 0, None);
    let sf0 = res
        .sfs
        .iter()
        .find(|r| (r.start - t0).abs() < p.sps as f64)
        .expect("SF 0");
    assert!(!sf0.partial && sf0.failed.is_empty() && !sf0.cws.is_empty());
    let sf1 = res
        .sfs
        .iter()
        .find(|r| (r.start - t1).abs() < p.sps as f64)
        .expect("SF 1 reported");
    assert!(sf1.partial && sf1.cws.is_empty() && sf1.failed.is_empty());
    assert!(sf1.snr_est_db.is_nan());

    // Start cut: SF 0 is 70 % inside (CTRL outside), window offset t0.
    let a = (t0 + 0.3 * l_sf(0)) as usize;
    let res = decoder().decode(&run.cap.audio[a..], a as u64, None);
    for r in &res.sfs {
        if (r.start - t0).abs() < p.sps as f64 {
            assert!(r.partial && r.cws.is_empty(), "SF 0 must be partial");
        }
    }
    let sf1 = res
        .sfs
        .iter()
        .find(|r| (r.start - t1).abs() < p.sps as f64)
        .expect("SF 1");
    assert!(!sf1.partial && sf1.failed.is_empty());
    assert_eq!(
        res.diagnostics.partial,
        res.sfs.iter().filter(|r| r.partial).count()
    );

    // A window ending a few symbols after SF 1's last symbol is too short
    // for the FFE margin: partial, not decoded from zeros.
    let tight = (t1 + l_sf(1) - 2.0 * p.sps as f64) as usize;
    let res = decoder().decode(&run.cap.audio[..tight], 0, None);
    if let Some(r) = res.sfs.iter().find(|r| (r.start - t1).abs() < p.sps as f64) {
        assert!(r.partial);
    }
}

/// Noise only: nothing reported.
#[test]
fn noise_gives_nothing() {
    let ch = Channel {
        snr_db: 20.0,
        drift_ppm: 0.0,
        seed: 31,
        hops: 1,
    };
    let audio = ch.run(&common::Gauss::new(30).vec((8.0 * FS) as usize), &[]);
    let res = decoder().decode(&audio, 0, None);
    assert!(res.sfs.is_empty(), "{:?}", res.sfs.len());
}

/// CTRL lost (payload overwritten): the META slot decodes, so the grid is
/// known; DATA codewords come out with their index and no ESI.
#[test]
fn lost_ctrl_meta_found_by_trial() {
    use v5_phy::pn::{qpsk_symbol, Xorshift64Star};
    use v5_phy::profile::{CTRL_SYMS, CTRL_SYNC_SYMS};
    let p = &PROFILES[3];
    let mut burst = random_burst(p, 1, 41);
    let (packets, meta) = random_content(p, 1, 41);
    let sf0 = burst.superframes[0].start;
    let mut g = Xorshift64Star::from_state(0xBAD);
    for n in sf0 + CTRL_SYNC_SYMS..sf0 + CTRL_SYMS {
        burst.symbols[n] = qpsk_symbol(g.next_quarter(), p.r_out());
    }
    let ch = Channel {
        snr_db: 20.0,
        drift_ppm: 50.0,
        seed: 42,
        hops: 1,
    };
    let cap = ch.capture(p, &burst, &vec![0.0; (0.4 * FS) as usize]);
    let res = decoder().decode(&cap.audio, 0, None);
    assert_eq!(res.sfs.len(), 1);
    let r = &res.sfs[0];
    assert!(r.ctrl.is_none(), "corrupted CTRL decoded");
    assert!(r.has_meta && r.failed.is_empty());
    assert_eq!(r.cws.len(), p.n_cw() + 1);
    for cw in &r.cws {
        match cw.kind {
            CwKind::Meta => assert_eq!(cw.bytes, meta),
            CwKind::Data { index, esi } => {
                assert_eq!(esi, None);
                assert_eq!(cw.bytes, packets[index as usize]);
            }
        }
    }
}

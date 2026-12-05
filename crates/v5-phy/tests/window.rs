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
use v5_phy::profile::{default_profiles, Profile, FAST_RATES};
use v5_phy::rx::window::{CwKind, CwSlot, KnownSf, Prior, SfResult, WindowDecoder, WindowResult};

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
    run_case_with(decoder(), p, sc, snr_db, n_sf, seed)
}

fn run_case_with(
    dec: &WindowDecoder,
    p: &Profile,
    sc: &Scenario,
    snr_db: f64,
    n_sf: usize,
    seed: u64,
) -> Score {
    let run = transmit(p, sc, snr_db, n_sf, seed);
    let res = dec.decode(&run.cap.audio, 0, &Prior::default(), &[]);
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
    let cases: Vec<(usize, Scenario)> = (0..default_profiles().len())
        .flat_map(|i| [S1, S4, s7(drifts[i % 4]), S9].map(|sc| (i, sc)))
        .collect();
    let scores = common::parallel(&cases, 8, |&(i, sc)| {
        run_case(&default_profiles()[i], &sc, 20.0, 1, 500 + i as u64)
    });
    for (&(i, sc), s) in cases.iter().zip(scores) {
        let p = &default_profiles()[i];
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

/// HIGH and HIGH++ at every fast rate of spec section 2.1 (clean channel,
/// 20 dB), each received by a decoder built for that rate: every SF,
/// CTRL and codeword decoded. A decoder at another fast rate decodes
/// nothing of it (the rate is not signalled on air).
#[test]
fn every_fast_rate_decodes_at_its_own_rate_only() {
    let cases: Vec<(usize, usize)> = (0..FAST_RATES.len())
        .flat_map(|r| [3, 7].map(|i| (r, i)))
        .collect();
    let scores = common::parallel(&cases, 8, |&(r, i)| {
        let f = &FAST_RATES[r];
        let other = &FAST_RATES[(r + 3) % FAST_RATES.len()];
        let p = &f.profiles()[i];
        let own = run_case_with(
            &WindowDecoder::new(f.profiles()),
            p,
            &S1,
            20.0,
            1,
            700 + i as u64,
        );
        let wrong_rate = run_case_with(
            &WindowDecoder::new(other.profiles()),
            p,
            &S1,
            20.0,
            1,
            700 + i as u64,
        );
        (own, wrong_rate)
    });
    for (&(r, i), (own, wrong_rate)) in cases.iter().zip(scores) {
        let p = &FAST_RATES[r].profiles()[i];
        let at = format!("{} at {:.2} Bd", p.name, p.symbol_rate());
        assert_eq!((own.sf_found, own.ctrl_ok, own.wrong), (1, 1, 0), "{at}");
        assert_eq!(own.cw_ok, own.cw_sent, "{at}");
        assert_eq!(
            (wrong_rate.cw_ok, wrong_rate.wrong),
            (0, 0),
            "{at}, other-rate decoder"
        );
    }
}

/// Two SFs (the second without META) of the densest profile at the
/// largest clock offset.
#[test]
fn two_superframes_high_pp_200_ppm() {
    let p = &default_profiles()[7];
    let s = run_case(p, &s7(-200.0), 22.0, 2, 900);
    assert_eq!((s.sf_found, s.ctrl_ok, s.wrong), (2, 2, 0));
    assert_eq!(s.cw_ok, s.cw_sent);
}

/// SFs cut by the window edges are reported partial and never decoded;
/// the SF fully inside decodes.
#[test]
fn window_edges_give_partial_superframes() {
    let p = &default_profiles()[3];
    let run = transmit(p, &S1, 20.0, 2, 77);
    let l_sf = |s: usize| (run.burst.superframes[s].map.len() * p.sps) as f64;
    let (t0, t1) = (run.cap.sf_starts[0], run.cap.sf_starts[1]);

    // End cut: SF 1 is 70 % inside.
    let end = (t1 + 0.7 * l_sf(1)) as usize;
    let res = decoder().decode(&run.cap.audio[..end], 0, &Prior::default(), &[]);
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
    let res = decoder().decode(&run.cap.audio[a..], a as u64, &Prior::default(), &[]);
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
    let res = decoder().decode(&run.cap.audio[..tight], 0, &Prior::default(), &[]);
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
    let res = decoder().decode(&audio, 0, &Prior::default(), &[]);
    assert!(res.sfs.is_empty(), "{:?}", res.sfs.len());
}

/// CTRL lost (payload overwritten): the META slot decodes, so the grid is
/// known; DATA codewords come out with their index and no ESI.
#[test]
fn lost_ctrl_meta_found_by_trial() {
    use v5_phy::pn::{qpsk_symbol, Xorshift64Star};
    use v5_phy::profile::{CTRL_SYMS, CTRL_SYNC_SYMS};
    let p = &default_profiles()[3];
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
    let res = decoder().decode(&cap.audio, 0, &Prior::default(), &[]);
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

/// `KnownSf` built from a decoded SF, keeping the slots `keep` selects.
fn known_from(sf: &SfResult, keep: impl Fn(CwSlot) -> bool) -> KnownSf {
    KnownSf {
        profile_index: sf.profile.index,
        start: sf.start,
        has_meta: sf.has_meta,
        cws: sf
            .cws
            .iter()
            .filter(|cw| keep(cw.kind.slot()))
            .map(|cw| (cw.kind.slot(), cw.bytes.clone()))
            .collect(),
    }
}

/// Codewords known from an earlier window are not decoded again; an SF
/// whose codewords are all known is not demodulated; the others still
/// decode, with their ESI.
#[test]
fn known_codewords_are_skipped() {
    let p = &default_profiles()[3];
    let run = transmit(p, &S1, 20.0, 1, 91);
    let first = decoder().decode(&run.cap.audio, 0, &Prior::default(), &[]);
    let sf = &first.sfs[0];
    assert!(sf.has_meta && sf.failed.is_empty() && sf.skipped.is_empty());
    let n = sf.cws.len();

    // Everything known: skipped whole.
    let all = known_from(sf, |_| true);
    let res = decoder().decode(&run.cap.audio, 0, &Prior::default(), &[all]);
    let r = &res.sfs[0];
    assert!(!r.partial && r.cws.is_empty() && r.failed.is_empty());
    assert_eq!(r.skipped.len(), n);
    assert_eq!(res.diagnostics.skipped_sfs, 1);
    assert_eq!(res.diagnostics.times.ldpc, std::time::Duration::ZERO);

    // Even data slots known: the rest decodes, nothing reported twice.
    let half = known_from(sf, |s| matches!(s, CwSlot::Data(j) if j % 2 == 0));
    let n_known = half.cws.len();
    let res = decoder().decode(&run.cap.audio, 0, &Prior::default(), &[half]);
    let r = &res.sfs[0];
    assert_eq!(r.skipped.len(), n_known);
    assert_eq!(r.cws.len(), n - n_known);
    assert!(r.failed.is_empty());
    for cw in &r.cws {
        assert!(!matches!(cw.kind.slot(), CwSlot::Data(j) if j % 2 == 0));
        assert_eq!(cw, sf.cws.iter().find(|c| c.kind == cw.kind).unwrap());
    }

    // An SF elsewhere (start off by one symbol) does not match.
    let mut off = known_from(sf, |_| true);
    off.start += p.sps as f64;
    let res = decoder().decode(&run.cap.audio, 0, &Prior::default(), &[off]);
    assert_eq!(res.sfs[0].cws.len(), n);
}

/// CTRL and META both lost: the grid of an earlier window (META, from a
/// `KnownSf` without payload) puts the DATA codewords on the right
/// positions. Without it they are read on the no-META grid; for HIGH
/// (L_CW_META = 2 L_CW) they still decode, two slots late: an index without
/// CTRL is only trustworthy once the grid is confirmed (the worker checks
/// it against the META schedule).
#[test]
fn known_grid_when_ctrl_and_meta_lost() {
    use v5_phy::pn::{qpsk_symbol, Xorshift64Star};
    use v5_phy::profile::{CTRL_SYMS, CTRL_SYNC_SYMS};
    use v5_phy::superframe::SymbolKind;
    let p = &default_profiles()[3];
    let mut burst = random_burst(p, 1, 43);
    let (packets, _) = random_content(p, 1, 43);
    let sf0 = &burst.superframes[0];
    let (start, map) = (sf0.start, sf0.map.clone());
    let mut g = Xorshift64Star::from_state(0xBAD);
    for n in start + CTRL_SYNC_SYMS..start + CTRL_SYMS {
        burst.symbols[n] = qpsk_symbol(g.next_quarter(), p.r_out());
    }
    for (n, k) in map.kinds.iter().enumerate() {
        if matches!(k, SymbolKind::Meta(_)) {
            burst.symbols[start + n] = qpsk_symbol(g.next_quarter(), p.r_out());
        }
    }
    let ch = Channel {
        snr_db: 20.0,
        drift_ppm: 0.0,
        seed: 44,
        hops: 1,
    };
    let cap = ch.capture(p, &burst, &vec![0.0; (0.4 * FS) as usize]);
    let blind = decoder().decode(&cap.audio, 0, &Prior::default(), &[]);
    assert!(blind.sfs[0].ctrl.is_none() && !blind.sfs[0].has_meta);
    assert_eq!(p.l_cw_meta(), 2 * p.l_cw());
    for cw in &blind.sfs[0].cws {
        let CwKind::Data { index, esi: None } = cw.kind else {
            panic!("{:?}", cw.kind)
        };
        assert!(index >= 2);
        assert_eq!(cw.bytes, packets[index as usize - 2], "shifted by META");
    }

    let grid = KnownSf {
        profile_index: p.index,
        start: cap.sf_starts[0],
        has_meta: true,
        cws: Vec::new(),
    };
    let res = decoder().decode(&cap.audio, 0, &Prior::default(), &[grid]);
    let r = &res.sfs[0];
    assert!(r.has_meta);
    assert_eq!(r.failed, vec![CwKind::Meta]);
    assert_eq!(r.cws.len(), p.n_cw());
    for cw in &r.cws {
        let CwKind::Data { index, esi: None } = cw.kind else {
            panic!("{:?}", cw.kind)
        };
        assert_eq!(cw.bytes, packets[index as usize]);
    }
}

/// Grid prior: near a predicted start the acquisition accepts a peak
/// between PRIOR_K and DETECTION_K; elsewhere it does not.
#[test]
fn grid_prior_accepts_a_weaker_peak() {
    use v5_phy::rx::acquire::{Acquirer, ExpectedStart, DETECTION_K, PRIOR_K};
    let p = &default_profiles()[0];
    let acq = Acquirer::new([p]);
    let mut found = false;
    for step in 0..40 {
        let snr = -2.0 - 0.5 * step as f64;
        let run = transmit(p, &S1, snr, 1, 300 + step);
        let x = &run.cap.audio;
        let t = run.cap.sf_starts[0];
        let best = acq
            .candidates(x, 1.0)
            .iter()
            .map(|c| c.ratio)
            .fold(0.0, f64::max);
        if !(PRIOR_K + 0.2..DETECTION_K - 0.2).contains(&best) {
            continue;
        }
        let plain = acq.acquire(x);
        assert!(plain.is_empty(), "ratio {best} detected without prior");
        let near = [ExpectedStart {
            profile_index: p.index,
            start: t,
        }];
        let with = acq.acquire_with_prior(x, None, &near);
        let far = [ExpectedStart {
            profile_index: p.index,
            start: t + 0.5 * (p.l_sf() * p.sps) as f64,
        }];
        let away = acq.acquire_with_prior(x, None, &far);
        println!(
            "{} {snr} dB: ratio {best:.2}, with prior {} (start err {:?}), far prior {}",
            p.name,
            with.len(),
            with.first().map(|d| d.start - t),
            away.len()
        );
        assert!(away.is_empty());
        if let Some(d) = with.first() {
            assert!((d.start - t).abs() < p.sps as f64);
            found = true;
            break;
        }
    }
    assert!(found, "no SNR gave a peak the prior rescued");
}

/// Every demodulated SF reports its scope: at most SCOPE_SYMBOLS unit-energy
/// DATA symbols, phase observations around the smoothed track; partial SFs
/// report none.
#[test]
fn scope_of_a_decoded_superframe() {
    use v5_phy::rx::window::SCOPE_SYMBOLS;
    for (i, drift) in [(3, 105.0), (7, -200.0)] {
        let p = &default_profiles()[i];
        let run = transmit(p, &s7(drift), 25.0, 1, 1200 + i as u64);
        let res = decoder().decode(&run.cap.audio, 0, &Prior::default(), &[]);
        let sf = res.sfs.iter().find(|s| !s.partial).expect("decoded SF");
        let sc = sf.scope.as_ref().expect("scope");
        assert!(!sc.symbols.is_empty() && sc.symbols.len() <= SCOPE_SYMBOLS);
        let es = sc
            .symbols
            .iter()
            .map(|&[re, im]| f64::from(re * re + im * im))
            .sum::<f64>()
            / sc.symbols.len() as f64;
        assert!((es - 1.0).abs() < 0.2, "{}: Es {es}", p.name);
        let n = sc.phase_t.len();
        assert!(n > 2 && sc.phase_obs.len() == n && sc.phase_smooth.len() == n);
        assert!(sc.phase_t.windows(2).all(|w| w[0] < w[1]));
        let rms = (sc
            .phase_obs
            .iter()
            .zip(&sc.phase_smooth)
            .map(|(o, m)| f64::from((o - m) * (o - m)))
            .sum::<f64>()
            / n as f64)
            .sqrt();
        assert!(rms < 0.15, "{}: phase residual {rms} rad", p.name);
        for s in res.sfs.iter().filter(|s| s.partial) {
            assert!(s.scope.is_none());
        }
    }
}

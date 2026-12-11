//! TX -> AWGN -> RX for every QO-100 profile (spec section 2.2): flat
//! channel, white Gaussian noise, CFO 0, no clock offset. The decoder
//! searches all 7 QO-100 profiles, so a profile is also never taken for
//! another one of the family (four of them share 2000 Bd and the centre).
//! The QO-100 carrier policy (CFO search, section 8) is not exercised here.

mod common;

use std::sync::OnceLock;

use common::{random_burst, random_content, Gauss, BURST_BASE_ESI, FS};
use v5_phy::ctrl::FLAG_META;
use v5_phy::modulate::{modulate_symbols, symbol0_sample, TxOptions};
use v5_phy::profile::Profile;
use v5_phy::rx::window::{CwKind, Prior, WindowDecoder};
use v5_phy::QO100_FAMILY;

/// Es/N0 of the test (dB), several dB above the operating point of the
/// densest QO-100 constellation (32APSK 3/4, 14 dB).
const ESN0_DB: f64 = 20.0;
/// Superframes per burst.
const N_SF: usize = 2;
/// Silence before and after the burst (s).
const GUARD_S: f64 = 0.4;

fn decoder() -> &'static WindowDecoder {
    static D: OnceLock<WindowDecoder> = OnceLock::new();
    D.get_or_init(|| WindowDecoder::new(QO100_FAMILY.profiles))
}

/// Burst plus white noise at `ESN0_DB`: for real noise of variance s2 at
/// FS, N0 (one-sided) = 2 s2 / FS and Es = P / Rs, hence
/// s2 = P FS / (2 Rs Es/N0), with `GUARD_S` of silence on each side.
fn awgn_capture(p: &Profile, tx: &[f32], seed: u64) -> Vec<f32> {
    let guard = (GUARD_S * FS) as usize;
    let p_sig = tx.iter().map(|&v| v as f64 * v as f64).sum::<f64>() / tx.len() as f64;
    let s2 = p_sig * FS / (2.0 * p.symbol_rate() * 10f64.powf(ESN0_DB / 10.0));
    let mut x = vec![0.0f32; guard];
    x.extend_from_slice(tx);
    x.extend(std::iter::repeat_n(0.0, guard));
    let noise = Gauss::new(seed).vec(x.len());
    let k = s2.sqrt() as f32;
    x.iter().zip(&noise).map(|(s, n)| s + k * n).collect()
}

#[test]
fn every_qo100_profile_through_awgn() {
    let idx: Vec<usize> = (0..QO100_FAMILY.profiles.len()).collect();
    let fails = common::parallel(&idx, 7, |&i| {
        let p = &QO100_FAMILY.profiles[i];
        let seed = 900 + i as u64;
        let burst = random_burst(p, N_SF, seed);
        let (packets, meta) = random_content(p, N_SF, seed);
        let tx = modulate_symbols(p, &burst.symbols, &TxOptions::default());
        let audio = awgn_capture(p, &tx, seed + 1);
        let guard = (GUARD_S * FS) as usize;
        let starts: Vec<f64> = burst
            .superframes
            .iter()
            .map(|sf| (guard + sf.start * p.sps + symbol0_sample(p)) as f64)
            .collect();
        let res = decoder().decode(&audio, 0, &Prior::default(), &[]);
        let mut errs = Vec::new();
        let mut cw_ok = 0;
        let mut cw_sent = 0;
        let mut found = vec![false; N_SF];
        for sf in &burst.superframes {
            cw_sent += p.n_cw() + usize::from(sf.ctrl.has_flag(FLAG_META));
        }
        for r in &res.sfs {
            if r.profile != p {
                errs.push(format!("decoded as {}", r.profile.name));
                continue;
            }
            let Some(s) = starts
                .iter()
                .position(|&t| (r.start - t).abs() < p.sps as f64)
            else {
                errs.push(format!("false SF at {}", r.start));
                continue;
            };
            found[s] = true;
            let truth = burst.superframes[s].ctrl;
            if r.ctrl != Some(truth) {
                errs.push(format!("SF {s}: CTRL {:?}", r.ctrl));
            }
            for cw in &r.cws {
                let want: &[u8] = match cw.kind {
                    CwKind::Meta => &meta,
                    CwKind::Data { index, esi } => {
                        let k = s * p.n_cw() + index as usize;
                        if esi.is_some_and(|e| e != BURST_BASE_ESI + k as u32) {
                            errs.push(format!("SF {s}: ESI {esi:?} for packet {k}"));
                        }
                        &packets[k]
                    }
                };
                if cw.bytes == want {
                    cw_ok += 1;
                } else {
                    errs.push(format!("SF {s}: wrong payload {:?}", cw.kind));
                }
            }
        }
        if found.iter().any(|f| !f) {
            errs.push(format!("SFs found {found:?}"));
        }
        if cw_ok != cw_sent {
            errs.push(format!("codewords {cw_ok}/{cw_sent}"));
        }
        println!(
            "{:7} {:7.1} Bd beta {:.2}: SF {}/{N_SF} CW {cw_ok}/{cw_sent}",
            p.name,
            p.symbol_rate(),
            p.beta,
            found.iter().filter(|&&f| f).count()
        );
        errs.iter()
            .map(|e| format!("{}: {e}", p.name))
            .collect::<Vec<_>>()
    });
    let fails: Vec<String> = fails.into_iter().flatten().collect();
    assert!(fails.is_empty(), "{fails:#?}");
}

//! Study tool: correlation properties of the per-profile
//! detection template (CTRL sync + pilots of one SF, everything else 0),
//! at symbol level (1 sample/symbol, complex baseband), Monte Carlo over
//! many data and noise realisations (median and 5th percentile = worst 5 %).
//!
//! `cargo run --release -p v5-phy --example template_corr`

use rustfft::num_complex::Complex64 as C;
use rustfft::FftPlanner;
use v5_phy::burst::{build_burst, Burst, BurstContent};
use v5_phy::codeword::META_BYTES;
use v5_phy::ctrl::FLAG_META;
use v5_phy::pn::{qpsk_symbol, Xorshift64Star};
use v5_phy::profile::Profile;
use v5_phy::superframe::{superframe_map, SymbolKind};
use v5_phy::FM_FAMILY;

const GUARD: usize = 2;
const N_SF: usize = 4;
const RUNS: u64 = 40;

fn random_burst(p: &Profile, seed: u64) -> Burst {
    let mut g = Xorshift64Star::from_state(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let packets: Vec<Vec<u8>> = (0..N_SF * p.n_cw())
        .map(|_| (0..p.k_bytes()).map(|_| g.next_u64() as u8).collect())
        .collect();
    let meta: Vec<u8> = (0..META_BYTES).map(|_| g.next_u64() as u8).collect();
    build_burst(
        p,
        &BurstContent {
            session_id: g.next_u64() as u16,
            base_esi: (g.next_u64() & 0xFFFF) as u32,
            meta_payload: &meta,
            packets: &packets,
        },
    )
}

/// Positions of the known symbols (CTRL sync + pilots) of an SF without META.
fn known_positions(p: &Profile) -> Vec<usize> {
    superframe_map(p, false)
        .positions(|k| matches!(k, SymbolKind::CtrlSync(_) | SymbolKind::Pilot(_)))
}

/// Current template: the known symbols as transmitted.
fn template(p: &Profile) -> Vec<C> {
    let b = random_burst(p, 1);
    let sf = b
        .superframes
        .iter()
        .find(|s| !s.ctrl.has_flag(FLAG_META))
        .unwrap();
    let mut t = vec![C::new(0.0, 0.0); p.l_sf()];
    for n in known_positions(p) {
        t[n] = b.symbols[sf.start + n];
    }
    t
}

/// Template whose known symbols come from an arbitrary xorshift64* state.
fn template_from_state(p: &Profile, state: u64) -> Vec<C> {
    let mut g = Xorshift64Star::from_state(state);
    let mut t = vec![C::new(0.0, 0.0); p.l_sf()];
    for n in known_positions(p) {
        t[n] = qpsk_symbol(g.next_quarter(), p.r_out());
    }
    t
}

/// Overwrite the known symbols of every SF of `b` with template `t`.
fn with_template(b: &Burst, p: &Profile, t: &[C]) -> Vec<C> {
    let mut x = b.symbols.clone();
    let known = known_positions(p);
    for sf in &b.superframes {
        for &n in &known {
            x[sf.start + n] = t[n];
        }
    }
    x
}

fn xcorr(planner: &mut FftPlanner<f64>, x: &[C], t: &[C]) -> Vec<f64> {
    let n = (x.len() + t.len()).next_power_of_two();
    let mut a: Vec<C> = x.to_vec();
    a.resize(n, C::new(0.0, 0.0));
    let mut b: Vec<C> = t.to_vec();
    b.resize(n, C::new(0.0, 0.0));
    let f = planner.plan_fft_forward(n);
    f.process(&mut a);
    f.process(&mut b);
    for (u, v) in a.iter_mut().zip(&b) {
        *u *= v.conj();
    }
    planner.plan_fft_inverse(n).process(&mut a);
    let e: f64 = t.iter().map(|s| s.norm_sqr()).sum();
    a[..x.len()]
        .iter()
        .map(|c| c.norm() / (n as f64 * e))
        .collect()
}

fn db(r: f64) -> f64 {
    20.0 * r.log10()
}

/// (PSL dB, lead-in margin dB) of one correlation.
fn psl(c: &[f64], b: &Burst) -> (f64, f64) {
    let starts: Vec<usize> = b.superframes.iter().map(|s| s.start).collect();
    let peak = starts.iter().map(|&s| c[s]).fold(f64::INFINITY, f64::min);
    let side = (0..b.symbols.len())
        .filter(|&tau| starts.iter().all(|&s| tau.abs_diff(s) > GUARD))
        .map(|tau| c[tau])
        .fold(0.0f64, f64::max);
    let lead = c[..b.lead_in_len].iter().fold(0.0f64, |m, &v| m.max(v));
    (db(peak / side), db(peak / lead))
}

fn add_noise(x: &[C], es_n0_db: Option<f64>, seed: u64) -> Vec<C> {
    let Some(snr) = es_n0_db else {
        return x.to_vec();
    };
    let mut g = Xorshift64Star::from_state(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
    let sigma = (10f64.powf(-snr / 10.0) / 2.0).sqrt();
    let mut u = || ((g.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64;
    x.iter()
        .map(|&s| {
            let (r, th) = ((-2.0 * u().ln()).sqrt(), 2.0 * std::f64::consts::PI * u());
            s + C::new(r * th.cos(), r * th.sin()) * sigma
        })
        .collect()
}

/// Median and 5th percentile.
fn med_p5(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (v[v.len() / 2], v[(v.len() as f64 * 0.05) as usize])
}

fn fmt(v: (f64, f64)) -> String {
    format!("{:5.1} / {:5.1}", v.0, v.1)
}

/// Monte Carlo PSL of template `t` (signal built with `t` as known symbols).
fn mc_psl(
    planner: &mut FftPlanner<f64>,
    p: &Profile,
    t: &[C],
    snr: Option<f64>,
) -> ((f64, f64), (f64, f64)) {
    let (mut a, mut l) = (Vec::new(), Vec::new());
    for run in 0..RUNS {
        let b = random_burst(p, 1000 + run);
        let x = add_noise(&with_template(&b, p, t), snr, run);
        let (s, lead) = psl(&xcorr(planner, &x, t), &b);
        a.push(s);
        l.push(lead);
    }
    (med_p5(a), med_p5(l))
}

fn main() {
    let mut planner = FftPlanner::<f64>::new();
    let snrs = [None, Some(10.0), Some(0.0), Some(-5.0)];
    println!(
        "Monte Carlo over {RUNS} data + noise realisations, {N_SF} SFs per burst (SF 0 with META)."
    );
    println!("Cells: median / 5th percentile (dB). PSL = peak / max sidelobe over the burst.");

    println!("\n== 1. Current templates");
    println!("profile  | known | PSL clean     | PSL 10 dB     | PSL 0 dB      | PSL -5 dB     | LEAD margin clean");
    for p in FM_FAMILY.profiles {
        let t = template(p);
        print!("{:8} | {:5} |", p.name, known_positions(p).len());
        let mut lead = (0.0, 0.0);
        for (i, snr) in snrs.iter().enumerate() {
            let (s, l) = mc_psl(&mut planner, p, &t, *snr);
            if i == 0 {
                lead = l;
            }
            print!(" {} |", fmt(s));
        }
        println!(" {}", fmt(lead));
    }

    println!(
        "\n== 2. Seed choice: current vs 8 other plain seeds vs best-of-3000 by template auto PSL"
    );
    println!("profile  | current clean | current 0 dB  | 8 seeds clean medians | best-auto clean | best-auto 0 dB");
    for p in [
        &FM_FAMILY.profiles[0],
        &FM_FAMILY.profiles[1],
        &FM_FAMILY.profiles[2],
        &FM_FAMILY.profiles[5],
        &FM_FAMILY.profiles[7],
    ] {
        let cur = template(p);
        let (c_clean, _) = mc_psl(&mut planner, p, &cur, None);
        let (c_0, _) = mc_psl(&mut planner, p, &cur, Some(0.0));
        let mut worst_med = f64::INFINITY;
        let mut best_med = f64::NEG_INFINITY;
        for s in 1..=8u64 {
            let t = template_from_state(p, s.wrapping_mul(0x1234_5678_9ABC_DEF1));
            let m = mc_psl(&mut planner, p, &t, None).0 .0;
            worst_med = worst_med.min(m);
            best_med = best_med.max(m);
        }
        let auto = |planner: &mut FftPlanner<f64>, t: &[C]| {
            let c = xcorr(planner, t, t);
            c[0] / c[GUARD + 1..].iter().fold(0.0f64, |m, &v| m.max(v))
        };
        let (mut best, mut best_state) = (0.0, 1);
        for s in 1..3000u64 {
            let v = auto(&mut planner, &template_from_state(p, s));
            if v > best {
                best = v;
                best_state = s;
            }
        }
        let tb = template_from_state(p, best_state);
        let (b_clean, _) = mc_psl(&mut planner, p, &tb, None);
        let (b_0, _) = mc_psl(&mut planner, p, &tb, Some(0.0));
        println!(
            "{:8} | {} | {} | {:5.1} .. {:5.1}        | {}   | {}",
            p.name,
            fmt(c_clean),
            fmt(c_0),
            worst_med,
            best_med,
            fmt(b_clean),
            fmt(b_0)
        );
    }

    println!("\n== 3. Cross-profile (1500 Bd): max |corr(template A, burst B)| / own peak, worst of 10 runs (dB)");
    let fast: Vec<&Profile> = FM_FAMILY.profiles.iter().filter(|p| p.sps <= 32).collect();
    print!("tpl \\ sig |");
    for p in &fast {
        print!(" {:>7} |", p.name);
    }
    println!();
    for pa in &fast {
        let t = template(pa);
        print!("{:9} |", pa.name);
        for pb in &fast {
            let mut worst = f64::NEG_INFINITY;
            for run in 0..10 {
                let b = random_burst(pb, 5000 + run);
                let c = xcorr(&mut planner, &b.symbols, &t);
                let starts: Vec<usize> = b.superframes.iter().map(|s| s.start).collect();
                let m = c
                    .iter()
                    .enumerate()
                    .filter(|(tau, _)| {
                        pa.index != pb.index || starts.iter().all(|&s| tau.abs_diff(s) > GUARD)
                    })
                    .fold(0.0f64, |m, (_, &v)| m.max(v));
                // Own peak is 1.0 by normalisation (noiseless, known symbols exact).
                worst = worst.max(db(m));
            }
            print!(" {:7.1} |", worst);
        }
        println!();
    }

    println!("\n== 4. Pilot density sweep (p = 2)");
    println!("profile  |   d | overhead % | net bit/s | known | PSL clean     | PSL 0 dB      | PSL -5 dB");
    for base in [
        &FM_FAMILY.profiles[0],
        &FM_FAMILY.profiles[2],
        &FM_FAMILY.profiles[3],
        &FM_FAMILY.profiles[7],
    ] {
        for d in [16usize, 32, 48, 64, 96] {
            let mut p = *base;
            p.pilot_d = d;
            let t = template(&p);
            let a = mc_psl(&mut planner, &p, &t, None).0;
            let b = mc_psl(&mut planner, &p, &t, Some(0.0)).0;
            let c = mc_psl(&mut planner, &p, &t, Some(-5.0)).0;
            println!(
                "{:8} | {:3} | {:10.2} | {:9.1} | {:5} | {} | {} | {}",
                p.name,
                d,
                100.0 * p.overhead(),
                p.net_bit_rate(),
                known_positions(&p).len(),
                fmt(a),
                fmt(b),
                fmt(c)
            );
        }
    }
}

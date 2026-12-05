//! Properties of the transmitted signal: occupied bandwidth of the profiles
//! at sps <= 32 for every fast rate, and a PAPR report per profile (CTRL blocks vs codeword region).
//!
//! Run `cargo test -p v5-phy --test tx_signal -- --nocapture` to see the
//! PAPR table.

use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;
use v5_dsp::rrc::rrc_taps;
use v5_dsp::types::{Complex64, AUDIO_RATE};
use v5_phy::burst::{build_burst, Burst, BurstContent};
use v5_phy::codeword::META_BYTES;
use v5_phy::modulate::{modulate_symbols, symbol0_sample, TxOptions};
use v5_phy::pn::Xorshift64Star;
use v5_phy::profile::{default_profiles, Profile, CTRL_SYMS, FAST_RATES, RRC_SPAN_SYM};

/// A burst of `n_sf` superframes carrying pseudo-random packets.
fn random_burst(p: &Profile, n_sf: usize) -> Burst {
    let mut g = Xorshift64Star::from_state(0x5EED ^ p.index as u64);
    let packets: Vec<Vec<u8>> = (0..n_sf * p.n_cw())
        .map(|_| (0..p.k_bytes()).map(|_| g.next_u64() as u8).collect())
        .collect();
    let meta: Vec<u8> = (0..META_BYTES).map(|_| g.next_u64() as u8).collect();
    build_burst(
        p,
        &BurstContent {
            session_id: 0x4242,
            base_esi: 0,
            meta_payload: &meta,
            packets: &packets,
        },
    )
}

#[test]
fn spectrum_inside_the_nominal_band_at_every_fast_rate() {
    let mut planner = FftPlanner::<f32>::new();
    // Band of spec section 2.1: centre +- (1 + beta) Rs / 2, i.e. 500-2300 Hz
    // at 1500 Bd and 300-2700 Hz at the 2000 Bd default.
    for p in FAST_RATES
        .iter()
        .flat_map(|f| f.profiles().iter())
        .filter(|p| p.sps <= 32)
    {
        let half = (1.0 + p.beta) * p.symbol_rate() / 2.0;
        let (lo, hi) = (p.centre_hz - half, p.centre_hz + half);
        let samples = modulate_symbols(p, &random_burst(p, 2).symbols, &TxOptions::default());
        let n = samples.len().next_power_of_two();
        let mut buf: Vec<Complex32> = samples.iter().map(|&x| Complex32::new(x, 0.0)).collect();
        buf.resize(n, Complex32::new(0.0, 0.0));
        planner.plan_fft_forward(n).process(&mut buf);
        let hz_per_bin = AUDIO_RATE as f64 / n as f64;
        let (mut total, mut inside) = (0.0f64, 0.0f64);
        for (k, x) in buf[..n / 2].iter().enumerate() {
            let pw = x.norm_sqr() as f64;
            total += pw;
            let f = k as f64 * hz_per_bin;
            if (lo..=hi).contains(&f) {
                inside += pw;
            }
        }
        let frac = inside / total;
        println!(
            "{:8} {:7.2} Bd, power in {lo:.0}-{hi:.0} Hz: {:.4} %",
            p.name,
            p.symbol_rate(),
            100.0 * frac
        );
        assert!(
            frac >= 0.99,
            "{}: only {:.3} % in band",
            p.name,
            100.0 * frac
        );
    }
}

/// Complex baseband envelope (RRC-shaped, before upconversion).
fn baseband(p: &Profile, symbols: &[Complex64]) -> Vec<Complex64> {
    let taps = rrc_taps(p.beta, RRC_SPAN_SYM, p.sps);
    let mut out = vec![Complex64::new(0.0, 0.0); (symbols.len() - 1) * p.sps + taps.len()];
    for (k, &s) in symbols.iter().enumerate() {
        for (t, &h) in taps.iter().enumerate() {
            out[k * p.sps + t] += s * h;
        }
    }
    out
}

fn papr_db(x: &[Complex64]) -> f64 {
    let peak = x.iter().map(|s| s.norm_sqr()).fold(0.0, f64::max);
    let mean = x.iter().map(|s| s.norm_sqr()).sum::<f64>() / x.len() as f64;
    10.0 * (peak / mean).log10()
}

#[test]
fn papr_report() {
    println!();
    println!("PAPR of the complex baseband envelope (dB); real passband adds ~3 dB.");
    println!(
        "profile  | CTRL blocks | codewords | lead-in | burst | pilot/CTRL sym power vs data mean"
    );
    for p in default_profiles() {
        let burst = random_burst(p, 2);
        let bb = baseband(p, &burst.symbols);
        let off = symbol0_sample(p);
        let span = |a: usize, b: usize| &bb[a * p.sps + off..b * p.sps + off];
        let mut ctrl = Vec::new();
        let mut cws = Vec::new();
        for sf in &burst.superframes {
            ctrl.extend_from_slice(span(sf.start, sf.start + CTRL_SYMS));
            cws.extend_from_slice(span(sf.start + CTRL_SYMS, sf.start + sf.map.len()));
        }
        for &s in &burst.eot_starts {
            ctrl.extend_from_slice(span(s, s + CTRL_SYMS));
        }
        let lead = span(0, burst.lead_in_len);
        let rows = [papr_db(&ctrl), papr_db(&cws), papr_db(lead), papr_db(&bb)];
        for v in rows {
            assert!(v.is_finite() && v > 0.0 && v < 15.0, "{}: PAPR {v}", p.name);
        }
        println!(
            "{:8} | {:11.2} | {:9.2} | {:7.2} | {:5.2} | {:+.2} dB",
            p.name,
            rows[0],
            rows[1],
            rows[2],
            rows[3],
            20.0 * p.r_out().log10()
        );
    }
}

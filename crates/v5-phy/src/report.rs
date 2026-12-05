//! Generated documentation: the per-profile geometry table of the spec
//! appendix (`docs/V5_FRAME_SPEC.md`, appendix A). Printed by the
//! `v5-profile-table` binary; a test checks that the spec carries exactly
//! this text.

use std::fmt::Write;

use crate::burst::net_bit_rate_with_meta;
use crate::profile::{Profile, FAST_RATES};

/// Reference net bit rates without META of spec section 9 (bit/s), at the
/// 1500 Bd fast rate.
pub const SPEC_REFERENCE_RATES: [(&str, f64); 5] = [
    ("ULTRA", 404.0),
    ("ROBUST", 909.0),
    ("NORMAL", 2071.0),
    ("HIGH", 4139.0),
    ("HIGH++", 5866.0),
];

/// Maximum relative deviation from the section 9 references.
pub const REFERENCE_TOLERANCE: f64 = 0.02;

/// Section 9 reference rate of a profile, if it has one.
pub fn spec_reference_rate(profile: &Profile) -> Option<f64> {
    SPEC_REFERENCE_RATES
        .iter()
        .find(|(name, _)| *name == profile.name)
        .map(|&(_, r)| r)
}

/// Every row of the appendix: ULTRA, ROBUST and NORMAL once, then the fast
/// profiles once per fast rate.
fn appendix_rows() -> impl Iterator<Item = &'static Profile> {
    let slow = FAST_RATES[0].profiles().iter().filter(|p| p.index < 3);
    let fast = FAST_RATES
        .iter()
        .flat_map(|f| f.profiles().iter().filter(|p| p.index >= 3));
    slow.chain(fast)
}

/// The appendix table, in Markdown.
pub fn profile_table_markdown() -> String {
    let mut s = String::new();
    s.push_str(
        "| profile | Rs (Bd) | L_CW | L_CW_META | N | L_SF (sym) | L_SF (s) | L_SF+META (s) \
         | overhead % | net bit/s, no META | net bit/s, META <= 16 s | sec. 9 ref | deviation |\n",
    );
    s.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    for p in appendix_rows() {
        let rate = p.net_bit_rate();
        let at_1500 = p.sps == FAST_RATES[0].sps || p.index < 3;
        let (reference, deviation) = match spec_reference_rate(p).filter(|_| at_1500) {
            Some(r) => (
                format!("{r:.0}"),
                format!("{:+.2} %", 100.0 * (rate - r) / r),
            ),
            None => ("-".into(), "-".into()),
        };
        writeln!(
            s,
            "| {} | {:.2} | {} | {} | {} | {} | {:.3} | {:.3} | {:.2} | {:.1} | {:.1} | {} | {} |",
            p.name,
            p.symbol_rate(),
            p.l_cw(),
            p.l_cw_meta(),
            p.n_cw(),
            p.l_sf(),
            p.symbols_to_s(p.l_sf()),
            p.symbols_to_s(p.l_sf_meta()),
            100.0 * p.overhead(),
            rate,
            net_bit_rate_with_meta(p),
            reference,
            deviation,
        )
        .unwrap();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_rates_within_two_percent_of_section_9() {
        for (name, r) in SPEC_REFERENCE_RATES {
            let p = FAST_RATES[0]
                .profiles()
                .iter()
                .find(|p| p.name == name)
                .expect(name);
            let dev = (p.net_bit_rate() - r).abs() / r;
            assert!(
                dev <= REFERENCE_TOLERANCE,
                "{name}: {} vs {r}",
                p.net_bit_rate()
            );
        }
    }

    #[test]
    fn spec_appendix_matches_generated_table() {
        let spec = include_str!("../../../docs/V5_FRAME_SPEC.md");
        assert!(
            spec.contains(&profile_table_markdown()),
            "docs/V5_FRAME_SPEC.md appendix A is stale: regenerate it with \
             `cargo run -p v5-phy --bin v5-profile-table`"
        );
    }
}

//! Generated documentation: the per-profile geometry table of a channel
//! family. Appendix A of `docs/V5_FRAME_SPEC.md` is the FM table, printed
//! by the `v5-profile-table` binary; a test checks that the spec carries
//! exactly this text.

use std::fmt::Write;

use crate::burst::net_bit_rate_with_meta;
use crate::family::{ChannelFamily, FamilyId};
use crate::profile::Profile;

/// Reference net bit rates without META of spec section 9 (bit/s), FM
/// family.
pub const SPEC_REFERENCE_RATES: [(&str, f64); 3] =
    [("ULTRA", 404.0), ("ROBUST", 909.0), ("NORMAL", 2071.0)];

/// Maximum relative deviation from the section 9 references.
pub const REFERENCE_TOLERANCE: f64 = 0.02;

/// Section 9 reference rate of a profile, if it has one (FM profiles only).
pub fn spec_reference_rate(profile: &Profile) -> Option<f64> {
    if profile.family != FamilyId::Fm {
        return None;
    }
    SPEC_REFERENCE_RATES
        .iter()
        .find(|(name, _)| *name == profile.name)
        .map(|&(_, r)| r)
}

/// The geometry table of `family`, in Markdown (appendix A for FM).
pub fn profile_table_markdown(family: &ChannelFamily) -> String {
    let mut s = String::new();
    s.push_str(
        "| profile | Rs (Bd) | L_CW | L_CW_META | N | L_SF (sym) | L_SF (s) | L_SF+META (s) \
         | overhead % | net bit/s, no META | net bit/s, META <= 16 s | sec. 9 ref | deviation |\n",
    );
    s.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    for p in family.profiles {
        let rate = p.net_bit_rate();
        let (reference, deviation) = match spec_reference_rate(p) {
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
    use crate::family::{FM_FAMILY, QO100_FAMILY};

    #[test]
    fn net_rates_within_two_percent_of_section_9() {
        for (name, r) in SPEC_REFERENCE_RATES {
            let p = FM_FAMILY.profile_by_name(name).expect(name);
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
            spec.contains(&profile_table_markdown(&FM_FAMILY)),
            "docs/V5_FRAME_SPEC.md appendix A is stale: regenerate it with \
             `cargo run -p v5-phy --bin v5-profile-table`"
        );
    }

    #[test]
    fn qo100_table_has_no_section_9_reference() {
        let t = profile_table_markdown(&QO100_FAMILY);
        assert_eq!(t.lines().count(), 2 + QO100_FAMILY.profiles.len());
        assert!(QO100_FAMILY
            .profiles
            .iter()
            .all(|p| spec_reference_rate(p).is_none()));
    }
}

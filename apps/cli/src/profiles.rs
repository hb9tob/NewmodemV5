//! `v5-modem profiles`: the profile table of a channel family.

use clap::Args;
use v5_phy::ChannelFamily;

use crate::common::FamilyArgs;

#[derive(Args, Debug)]
pub struct ProfilesArgs {
    #[command(flatten)]
    family: FamilyArgs,
}

pub fn run(a: ProfilesArgs) {
    print!("{}", table(a.family.family()));
}

/// Plain-text table, one row per profile of `family`, net rate without
/// META.
pub fn table(family: &ChannelFamily) -> String {
    let mut s = format!(
        "{:<3} {:<8} {:<7} {:<5} {:>7} {:>6} {:>4} {:>7} {:>10}
",
        "idx", "name", "const", "LDPC", "Rs/Bd", "fc/Hz", "N_CW", "L_SF/s", "net bit/s"
    );
    for p in family.profiles {
        s += &format!(
            "{:<3} {:<8} {:<7} {:<5} {:>7.2} {:>6.0} {:>4} {:>7.2} {:>10.0}
",
            p.index,
            p.name,
            format!("{:?}", p.constellation),
            format!("{:?}", p.ldpc_rate)
                .trim_start_matches('R')
                .replace('_', "/"),
            p.symbol_rate(),
            p.centre_hz,
            p.n_cw(),
            p.symbols_to_s(p.l_sf()),
            p.net_bit_rate()
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use v5_phy::{FM_FAMILY, QO100_FAMILY};

    #[test]
    fn one_row_per_profile() {
        let t = super::table(&FM_FAMILY);
        assert_eq!(t.lines().count(), 1 + FM_FAMILY.profiles.len());
        assert!(t.contains("INSANE++") && t.contains("ULTRA"));
        let t = super::table(&QO100_FAMILY);
        assert_eq!(t.lines().count(), 1 + QO100_FAMILY.profiles.len());
        assert!(t.contains("HIGH+") && !t.contains("INSANE"));
    }
}

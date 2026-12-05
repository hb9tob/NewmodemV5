//! `v5-modem profiles`: the profile table of `v5-phy::profile`.

use v5_phy::default_profiles;

pub fn run() {
    print!("{}", table());
}

/// Plain-text table, one row per profile, net rate without META.
pub fn table() -> String {
    let mut s = format!(
        "{:<3} {:<8} {:<7} {:<5} {:>7} {:>6} {:>4} {:>7} {:>10}
",
        "idx", "name", "const", "LDPC", "Rs/Bd", "fc/Hz", "N_CW", "L_SF/s", "net bit/s"
    );
    for p in default_profiles() {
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
    use v5_phy::default_profiles;

    #[test]
    fn one_row_per_profile() {
        let t = super::table();
        assert_eq!(t.lines().count(), 1 + default_profiles().len());
        assert!(t.contains("INSANE++") && t.contains("ULTRA"));
    }
}

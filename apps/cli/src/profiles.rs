//! `v5-modem profiles`: the profile table of `v5-phy::profile` at one fast
//! rate.

use clap::Args;
use v5_phy::FastRate;

use crate::common::RateArgs;

#[derive(Args, Debug)]
pub struct ProfilesArgs {
    #[command(flatten)]
    rate: RateArgs,
}

pub fn run(a: ProfilesArgs) {
    print!("{}", table(a.rate.rate));
}

/// Plain-text table, one row per profile, net rate without META.
pub fn table(rate: &FastRate) -> String {
    let mut s = format!(
        "{:<3} {:<8} {:<7} {:<5} {:>7} {:>6} {:>4} {:>7} {:>10}
",
        "idx", "name", "const", "LDPC", "Rs/Bd", "fc/Hz", "N_CW", "L_SF/s", "net bit/s"
    );
    for p in rate.profiles() {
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
    use v5_phy::FAST_RATES;

    #[test]
    fn one_row_per_profile_at_every_rate() {
        for f in &FAST_RATES {
            let t = super::table(f);
            assert_eq!(t.lines().count(), 1 + f.profiles().len());
            assert!(t.contains("HIGH++") && t.contains("ULTRA"));
        }
    }

    #[test]
    fn rate_option_accepts_the_spec_rates_only() {
        use crate::common::parse_fast_rate;
        assert_eq!(parse_fast_rate("2000").unwrap().sps, 24);
        assert_eq!(parse_fast_rate("1714.29").unwrap().sps, 28);
        assert_eq!(parse_fast_rate("2666.67").unwrap().sps, 18);
        assert_eq!(parse_fast_rate("1500").unwrap().sps, 32);
        assert!(parse_fast_rate("1900").is_err());
        assert!(parse_fast_rate("fast").is_err());
    }
}

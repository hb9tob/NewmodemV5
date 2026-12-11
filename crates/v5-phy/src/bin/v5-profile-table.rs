//! Print the per-profile geometry table of a channel family (Markdown).
//! Without an argument: the FM table of the spec appendix A (the appendix
//! lists the FM profiles only); `qo100` prints the QO-100 table.

use v5_phy::family::{FamilyId, FM_FAMILY};

fn main() {
    let family = match std::env::args().nth(1) {
        Some(name) => match name.parse::<FamilyId>() {
            Ok(id) => id.family(),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        },
        None => &FM_FAMILY,
    };
    print!("{}", v5_phy::report::profile_table_markdown(family));
}

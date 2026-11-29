//! Print the per-profile geometry table of the spec appendix (Markdown).

fn main() {
    print!("{}", v5_phy::report::profile_table_markdown());
}

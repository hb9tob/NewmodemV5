//! Writes the USB analytic band-pass taps of the Pluto SSB chain for the
//! channel simulator (`study/nbfm_channel_sim.py --family qo100
//! --ssb-taps-dir DIR`).
//!
//! Usage: `cargo run -p sdr-dsp --example ssb_taps -- DIR BW_HZ...`
//! writes `DIR/ssb_usb_<BW>.csv`, one tap per line as `re,im`.

use std::path::PathBuf;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("usage: ssb_taps DIR BW_HZ..."));
    std::fs::create_dir_all(&dir)?;
    for bw in args {
        let bw_hz: u32 = bw.parse().expect("bandwidth in whole Hz");
        let path = sdr_dsp::write_ssb_taps_csv(&dir, bw_hz)?;
        eprintln!("{}", path.display());
    }
    Ok(())
}

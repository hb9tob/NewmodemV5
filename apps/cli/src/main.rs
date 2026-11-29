//! NewModem V5 command-line front end (TX a file, RX from a device or a WAV).
//! Subcommands arrive with the worker; for now it only reports its version.

fn main() {
    println!("newmodem-v5 {}", env!("CARGO_PKG_VERSION"));
}

//! Selects the HMAC secret embedded by `include_str!` in `main.rs`.
//!
//! `secret.txt` (gitignored) holds the real value. On a fresh checkout it is
//! absent and the committed placeholder `secret.txt.example` is embedded
//! instead, so the workspace builds; the binary then refuses to start because
//! the placeholder fails the secret length check.

use std::path::Path;

fn main() {
    let real = Path::new("secret.txt");
    let src = if real.exists() {
        real
    } else {
        Path::new("secret.txt.example")
    };
    println!("cargo:rerun-if-changed=secret.txt");
    println!("cargo:rerun-if-changed=secret.txt.example");
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("secret.txt");
    std::fs::copy(src, out).expect("copy HMAC secret");
}

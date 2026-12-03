use std::path::{Path, PathBuf};

fn main() {
    let target = std::env::var("TARGET").expect("TARGET not set");

    // Windows MSVC: delay-load sdrplay_api.dll so the GUI starts without the
    // SDRplay SDK installed; sdr-sdrplay checks the DLL before its first
    // API call and reports an empty device list when it is missing.
    if target.contains("windows-msvc") {
        println!("cargo:rustc-link-arg=/DELAYLOAD:sdrplay_api.dll");
        println!("cargo:rustc-link-lib=delayimp");
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    emit_commit(&manifest_dir);

    // HMAC secret shared with the collector. The file is gitignored; a
    // placeholder lets a fresh clone build, submissions are then refused by
    // the collector until the real secret is installed.
    let secret_path = manifest_dir.join("secret.txt");
    if !secret_path.exists() {
        let _ = std::fs::write(
            &secret_path,
            "0000000000000000000000000000000000000000000000000000000000000000\n",
        );
        println!(
            "cargo:warning=secret.txt missing - placeholder created. Replace it with \
             `openssl rand -hex 32` on both the GUI and collector sides."
        );
    }
    println!("cargo:rerun-if-changed={}", secret_path.display());
    println!("cargo:rerun-if-changed=build.rs");

    tauri_build::build();
}

/// `NEWMODEM_COMMIT` for the journal header; `unknown` outside a checkout.
fn emit_commit(manifest_dir: &Path) {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(manifest_dir)
            .args(args)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let commit = git(&["rev-parse", "--short=9", "HEAD"]).unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=NEWMODEM_COMMIT={commit}");
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        let log = manifest_dir.join(log);
        if log.exists() {
            println!("cargo:rerun-if-changed={}", log.display());
        }
    }
}

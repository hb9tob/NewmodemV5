//! The modem journal of the GUI process: where it lives, what its header
//! says, and the probe of the main thread.
//!
//! The journal may be published (see `journal_exit`): no path, file name,
//! device name or serial number, URL or free-form error text goes in.

use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use tauri::AppHandle;
use v5_worker::journal::{sanitize, store::Limits, Journal};

use crate::settings::{self, Settings};

const MAIN_THREAD_PROBE_EVERY: Duration = Duration::from_secs(1);
/// Below this, a late main thread is not worth a record.
const MAIN_THREAD_LATE: Duration = Duration::from_millis(50);

/// For the panic hook, which has no access to the Tauri state.
static CURRENT: OnceLock<Journal> = OnceLock::new();

pub fn root() -> PathBuf {
    if let Some(root) = settings::portable_root() {
        return root.join("journals");
    }
    // Local rather than roaming: up to 100 MB that only matter on this host.
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(settings::APP_DIR)
        .join("journals")
}

/// Open the journal of this session. A journal that cannot open never
/// prevents the modem from running.
pub fn open(app: &AppHandle, cfg: &Settings) -> Journal {
    let mut about = Map::new();
    about.insert(
        "version".into(),
        app.package_info().version.to_string().into(),
    );
    about.insert("commit".into(), env!("NEWMODEM_COMMIT").into());
    about.insert("debug_build".into(), cfg!(debug_assertions).into());
    about.insert("settings".into(), Value::Object(journal_settings(cfg)));
    let journal = match Journal::open(&root(), about, Limits::default()) {
        Ok(journal) => journal,
        Err(e) => {
            eprintln!("[journal] disabled, cannot open: {e}");
            return Journal::disabled();
        }
    };
    let _ = CURRENT.set(journal.clone());
    spawn_main_thread_probe(app.clone(), journal.clone());
    journal
}

/// The settings that shape what the modem does: the header gives them at
/// launch, `settings` records give later changes.
fn journal_settings(cfg: &Settings) -> Map<String, Value> {
    let Value::Object(map) = serde_json::json!({
        "channel_family": cfg.channel_family.as_str(),
        "rx_profiles": cfg.channel.rx_profiles.iter().map(|p| sanitize::text(p)).collect::<Vec<_>>(),
        "full_duplex": cfg.channel.full_duplex_enabled,
        "audio_backend": sanitize::text(&cfg.audio_backend),
        "tx_mode": sanitize::text(&cfg.channel.tx_mode),
        "tx_repair_pct": cfg.channel.tx_repair_pct,
        "tx_speed": cfg.channel.tx_speed,
        "tx_quality": cfg.channel.tx_quality,
        "tx_level_dbfs": cfg.effective_tx_level_dbfs(),
        "tx_preemphasis": cfg.channel.tx_preemphasis_enabled,
        "tx_save_wav": cfg.channel.tx_save_wav,
        "relay": sanitize::text(&cfg.channel.relay),
    }) else {
        unreachable!("a JSON object literal")
    };
    map
}

/// Record the journal settings that a save changed, as `{key: {from, to}}`.
/// The RX settings apply when RX next starts (its `rx_source` record), the
/// TX settings at the next encode or TX.
pub fn record_settings_change(journal: &Journal, before: &Settings, after: &Settings) {
    let changed = settings_diff(&journal_settings(before), &journal_settings(after));
    if changed.is_empty() {
        return;
    }
    let mut f = Map::new();
    f.insert("changed".into(), Value::Object(changed));
    journal.record("settings", None, f);
}

fn settings_diff(before: &Map<String, Value>, after: &Map<String, Value>) -> Map<String, Value> {
    let mut changed = Map::new();
    for (key, to) in after {
        let from = before.get(key).cloned().unwrap_or(Value::Null);
        if &from != to {
            changed.insert(key.clone(), serde_json::json!({ "from": from, "to": to }));
        }
    }
    changed
}

/// `soundcard` or the SDR backend id, never the device.
pub fn device_kind(device_name: &str) -> String {
    crate::sdr_registry::parse_composite_name(device_name).map_or_else(
        || "soundcard".to_string(),
        |(backend, _)| sanitize::text(backend.id()),
    )
}

/// What feeds the RX worker about to start.
/// `ssb_plan`: RX audio shift and SSB filter (Hz) of an SDR receiving in
/// SSB.
pub fn record_rx_source(
    journal: &Journal,
    source: &str,
    audio_backend: Option<&str>,
    ssb_plan: Option<(f64, f64)>,
) {
    let mut f = Map::new();
    f.insert("source".into(), source.into());
    if let Some(backend) = audio_backend {
        f.insert("audio_backend".into(), sanitize::text(backend).into());
    }
    if let Some((shift_hz, filter_hz)) = ssb_plan {
        f.insert("rx_audio_shift_hz".into(), shift_hz.into());
        f.insert("ssb_bandwidth_hz".into(), filter_hz.into());
    }
    journal.record("rx_source", None, f);
}

/// Where the panic happened, without its message (it may embed a path).
pub fn on_panic(info: &std::panic::PanicHookInfo<'_>) {
    let Some(journal) = CURRENT.get() else { return };
    let mut f = Map::new();
    if let Some(at) = info.location() {
        // Source file name only: the full path shows the builder's home.
        let file = at.file().rsplit(['/', '\\']).next().unwrap_or("?");
        f.insert(
            "reason".into(),
            sanitize::text(&format!("{file}:{}", at.line())).into(),
        );
    }
    journal.record("panic", None, f);
    journal.flush(Duration::from_millis(500));
}

/// Commands that are not `async` run on the main thread and freeze the
/// window, the close button and `restart_capture`: measure for how long.
fn spawn_main_thread_probe(app: AppHandle, journal: Journal) {
    let spawned = std::thread::Builder::new()
        .name("journal-main-thread".into())
        .spawn(move || loop {
            std::thread::sleep(MAIN_THREAD_PROBE_EVERY);
            let (tx, rx) = mpsc::channel();
            let posted = Instant::now();
            let reply = move || {
                let _ = tx.send(());
            };
            if app.run_on_main_thread(reply).is_err() {
                return;
            }
            if rx.recv().is_err() {
                return;
            }
            let late = posted.elapsed();
            if late >= MAIN_THREAD_LATE {
                let mut f = Map::new();
                f.insert(
                    "main_thread_ms".into(),
                    Value::from(late.as_millis() as u64),
                );
                journal.record("main_thread", None, f);
            }
        });
    if let Err(e) = spawned {
        eprintln!("[journal] no main-thread probe: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_diff_keeps_only_changed_keys() {
        let before = Settings::default();
        let mut after = before.clone();
        after.channel.full_duplex_enabled = !before.channel.full_duplex_enabled;
        after.channel.tx_level_dbfs = before.channel.tx_level_dbfs - 3.0;
        after.channel_family = v5_phy::FamilyId::Qo100;
        after.locator = "JN36".into(); // not a journal setting
        let changed = settings_diff(&journal_settings(&before), &journal_settings(&after));
        assert_eq!(changed.len(), 3, "{changed:?}");
        assert_eq!(changed["channel_family"]["from"], Value::from("fm"));
        assert_eq!(changed["channel_family"]["to"], Value::from("qo100"));
        assert_eq!(
            changed["full_duplex"]["from"],
            Value::from(before.channel.full_duplex_enabled)
        );
        assert_eq!(
            changed["full_duplex"]["to"],
            Value::from(after.channel.full_duplex_enabled)
        );
        assert_eq!(
            changed["tx_level_dbfs"]["to"],
            Value::from(after.channel.tx_level_dbfs)
        );
    }

    #[test]
    fn settings_diff_is_empty_when_nothing_journaled_changed() {
        let before = Settings::default();
        let mut after = before.clone();
        after.locator = "JN36".into();
        assert!(settings_diff(&journal_settings(&before), &journal_settings(&after)).is_empty());
    }
}

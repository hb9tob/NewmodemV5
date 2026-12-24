//! GUI-side PTT glue: bridges the user's `Settings` to the
//! `v5_worker_base::ptt` controller.
//!
//! On startup and on every settings save we try to open the port and
//! apply the "RX" polarity. The TX runtime flips the polarity around
//! playback.

use v5_worker_base::ptt::{PttConfig, PttController, PTT_GUARD};

pub use v5_worker_base::ptt::{list_ports, SharedPtt};

use crate::settings::Settings;

/// Build a `PttConfig` from the persisted settings, or `None` when the
/// user has disabled PTT (checkbox off, no port chosen, or no line
/// selected).
pub fn config_from_settings(s: &Settings) -> Option<PttConfig> {
    if !s.channel.ptt_enabled || s.channel.ptt_port.trim().is_empty() {
        return None;
    }
    if !s.channel.ptt_use_rts && !s.channel.ptt_use_dtr {
        return None;
    }
    Some(PttConfig {
        port: s.channel.ptt_port.trim().to_string(),
        use_rts: s.channel.ptt_use_rts,
        use_dtr: s.channel.ptt_use_dtr,
        rts_tx_high: s.channel.ptt_rts_tx_high,
        dtr_tx_high: s.channel.ptt_dtr_tx_high,
        guard: PTT_GUARD,
    })
}

/// (Re)try to open the port from the current settings. Returns a
/// human-readable status string for the UI (in French, since it is shown
/// to the end user).
///
/// - `Ok(Some(msg))` : PTT active (msg = e.g. "PTT prête sur COM3").
/// - `Ok(None)`      : PTT disabled by configuration (checkbox off, ...).
/// - `Err(msg)`      : open failed - `slot` is left at `None`.
pub fn refresh(slot: &SharedPtt, settings: &Settings) -> Result<Option<String>, String> {
    // Close the previous handle first (drop = release the port at the OS level).
    if let Ok(mut g) = slot.lock() {
        *g = None;
    }
    let Some(cfg) = config_from_settings(settings) else {
        return Ok(None);
    };
    let port_name = cfg.port.clone();
    let what = format!(
        "opening PTT port {port_name} (RTS {}, DTR {})",
        cfg.use_rts, cfg.use_dtr
    );
    match crate::app_log::step("ptt", &what, || PttController::open(cfg)) {
        Ok(ctrl) => {
            if let Ok(mut g) = slot.lock() {
                *g = Some(ctrl);
            }
            Ok(Some(format!("PTT prête sur {port_name}")))
        }
        Err(e) => Err(e),
    }
}

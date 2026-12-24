//! What is allowed into the journal.
//!
//! Journals are **published** on the collector. The worker events carry
//! paths, file names and free-form error text meant for the local GUI, so
//! nothing is copied by default: each event lists the fields that may be
//! logged, and an unknown event is not logged at all. A field added to a
//! worker payload later stays private until it is listed here.

use serde_json::{Map, Value};

/// Longest string value kept from an event.
const MAX_STR: usize = 200;
/// Longest callsign kept (`F/HB9TOB/P` is 10).
const MAX_CALLSIGN: usize = 16;

/// Loggable fields per event name (the `RxEvent` variant names and the TX
/// events). An empty list logs the occurrence only, which is what we want
/// for error events whose message may embed a path.
fn allowed_fields(event: &str) -> Option<&'static [&'static str]> {
    Some(match event {
        "SignalDetected" => &["profile", "at_s"],
        "MetaRecovered" => &["session_id", "file_size", "k", "profile_index", "at_s"],
        "Progress" => &["session", "unique_esi", "k", "at_s"],
        "FileComplete" => &["session_id", "callsign", "bytes", "at_s"],
        "BurstEnd" => &["session", "reason", "complete", "unique_esi", "k", "at_s"],
        "SignalLost" => &["session", "profile", "last_end_s", "at_s"],
        "Backlog" => &["dropped_ms", "at_s"],
        "Superframe" => &[
            "profile",
            "start_s",
            "sfo_ppm",
            "cfo_hz",
            "snr_db",
            "phase_rms_rad",
            "ring_mer_db",
            "cw_ok",
            "cw_failed",
            "at_s",
        ],
        "Stats" => &[
            "cpu_duty", "snr", "ppm", "wall_ms", "cw_total", "hop_s", "window_s", "at_s",
        ],
        "tx_plan" => &["duration_s", "total_blocks", "wire_bytes", "mode"],
        "tx_stages" => &["signal_ms", "stages", "stages_ms"],
        "tx_complete" => &["duration_s", "stopped_early"],
        "tx_error" => &[],
        "error" => &[],
        _ => return None,
    })
}

/// Reduce a worker event to what may be published. Returns the record kind
/// and its fields, or `None` when the event is not journalled.
pub fn event_record(name: &str, payload: &Value) -> Option<(String, Map<String, Value>)> {
    let fields = allowed_fields(name)?;
    let mut out = Map::new();
    for &key in fields {
        let Some(value) = payload.get(key) else {
            continue;
        };
        let clean = match value {
            Value::String(s) if key == "callsign" => {
                let call = callsign(s);
                if call.is_empty() {
                    continue;
                }
                Value::from(call)
            }
            Value::String(s) => Value::from(text(s)),
            Value::Number(_) | Value::Bool(_) => value.clone(),
            // Arrays of numbers only (per-ring figures).
            Value::Array(a) if a.iter().all(Value::is_number) => value.clone(),
            // Null adds nothing; objects are never in the lists.
            _ => continue,
        };
        out.insert(key.to_string(), clean);
    }
    Some((name.to_string(), out))
}

/// A callsign received over the air is untrusted input that ends up on a
/// public web page: keep `[A-Z0-9/-]` only.
pub fn callsign(raw: &str) -> String {
    raw.chars()
        .map(|c| c.to_ascii_uppercase())
        .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '/' | '-'))
        .take(MAX_CALLSIGN)
        .collect()
}

/// Printable, single-line, path-free text. Slashes and backslashes are
/// replaced, so no string value can carry a usable path or markup.
pub fn text(raw: &str) -> String {
    raw.chars()
        .take(MAX_STR)
        .map(|c| {
            let ok = c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    ' ' | '+' | '-' | '_' | '.' | ',' | ':' | ';' | '=' | '(' | ')'
                );
            if ok {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{EndReason, RxEvent};
    use serde_json::json;

    #[test]
    fn paths_and_file_names_never_pass() {
        let complete = RxEvent::FileComplete {
            session_id: 7,
            path: "/home/op/rx/holiday.avif".into(),
            filename: "holiday.avif".into(),
            callsign: "F4ABC".into(),
            bytes: 12,
            at_s: 1.0,
        };
        let events = [
            ("FileComplete", serde_json::to_value(&complete).unwrap()),
            (
                "error",
                json!({"message": "save failed: /home/op/holiday.avif"}),
            ),
            ("tx_error", json!({"message": "read /home/op/holiday.avif"})),
            (
                "tx_plan",
                json!({"wav_path": "/home/op/tx.wav", "filename": "holiday.avif"}),
            ),
        ];
        for (name, payload) in events {
            let (_, fields) = event_record(name, &payload).expect(name);
            let line = serde_json::to_string(&fields).unwrap();
            for leak in ["/home", "Users", "holiday", "message", "_path", "path"] {
                assert!(!line.contains(leak), "{name} leaked {leak}: {line}");
            }
        }
    }

    #[test]
    fn every_rx_event_but_cw_decoded_is_journalled() {
        let end = RxEvent::BurstEnd {
            session: 1,
            reason: EndReason::Eot,
            complete: true,
            unique_esi: 3,
            k: Some(3),
            at_s: 2.0,
        };
        let (kind, f) = event_record(end.name(), &serde_json::to_value(&end).unwrap()).unwrap();
        assert_eq!(kind, "BurstEnd");
        assert_eq!(f["reason"], "eot");
        assert!(event_record("CwDecoded", &json!({"esi": 1})).is_none());
    }

    /// Per-SF figures, the per-ring MER array included; an array of
    /// anything but numbers is dropped.
    #[test]
    fn superframe_keeps_numeric_arrays_only() {
        let sf = RxEvent::Superframe {
            profile: "HIGH".into(),
            start_s: 1.5,
            sfo_ppm: -3.0,
            cfo_hz: -280.25,
            snr_db: 15.0,
            phase_rms_rad: 0.05,
            ring_mer_db: vec![12.0, 18.5],
            cw_ok: 11,
            cw_failed: 1,
            at_s: 8.0,
        };
        let (kind, f) = event_record(sf.name(), &serde_json::to_value(&sf).unwrap()).unwrap();
        assert_eq!(kind, "Superframe");
        assert_eq!(f["cfo_hz"], -280.25);
        assert_eq!(f["ring_mer_db"], json!([12.0, 18.5]));
        let (_, f) = event_record("Superframe", &json!({"ring_mer_db": ["/home/x"]})).unwrap();
        assert!(f.get("ring_mer_db").is_none());
    }

    #[test]
    fn unknown_events_are_not_logged() {
        assert!(event_record("radio_spectrum", &json!({"bins": [1, 2]})).is_none());
        assert!(event_record("audio_level", &json!({"rms": 0.1})).is_none());
    }

    #[test]
    fn callsigns_from_the_air_are_reduced() {
        assert_eq!(callsign("f/hb9tob/p"), "F/HB9TOB/P");
        assert_eq!(callsign("<img src=x>"), "IMGSRCX");
        assert_eq!(callsign("../../ETC"), "//ETC");
        assert_eq!(callsign(&"A".repeat(80)).len(), MAX_CALLSIGN);
    }

    #[test]
    fn text_has_no_separator_or_markup() {
        assert_eq!(text("/home/op\n<b>"), "_home_op__b_");
        assert_eq!(text("lost sync: 3 (pred=12)"), "lost sync: 3 (pred=12)");
    }
}

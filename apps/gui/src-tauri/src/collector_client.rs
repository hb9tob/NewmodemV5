//! HTTP client for the collector.
//!
//! Builds the multipart payload of a sounding report from a raw capture
//! (WAV + event-log JSON) and POSTs it (HMAC-signed) to
//! `<base_url>/api/v1/sondage`. Modem journals go gzipped to
//! `<base_url>/api/v1/journal`.
//!
//! The HMAC secret is shared with the collector through two twin
//! `secret.txt` files (gitignored) - the "near-mandatory NewModem"
//! anti-abuse contract. Server: `crates/collector/`.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

const REPORT_TIMEOUT: Duration = Duration::from_secs(120);
/// 20 MiB at 1 Mbit/s up takes 170 s.
const JOURNAL_TIMEOUT: Duration = Duration::from_secs(300);
/// Must not exceed `MAX_JOURNAL_BYTES` of the collector.
const JOURNAL_MAX_GZ: usize = 20 * 1024 * 1024;
/// Keeps the metadata under the collector's 16 KiB.
const JOURNAL_MAX_NOTES: usize = 2000;

const HMAC_SECRET: &str = include_str!("../secret.txt");

/// Server-side reply shape (`{"ok":true,"folder":"...","url":"..."}`).
/// Shared by `submit` (RX captures) and `submit_sounding` (sounder runs).
#[derive(Deserialize)]
struct ServerResponse {
    #[serde(default)]
    folder: String,
    #[serde(default)]
    url: String,
}

/// Hex-encoded HMAC-SHA256 over `callsign | timestamp | sha256(metadata
/// || report)`. Server recomputes the same way (see
/// `newmodem-collector::verify_signature`).
fn compute_signature(
    secret: &str,
    callsign: &str,
    ts: i64,
    metadata_bytes: &[u8],
    body: &[&[u8]],
) -> Result<String, String> {
    let body_hash = {
        let mut h = Sha256::new();
        h.update(metadata_bytes);
        for part in body {
            h.update(part);
        }
        h.finalize()
    };
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| "HMAC init failed".to_string())?;
    mac.update(callsign.as_bytes());
    mac.update(b"|");
    mac.update(ts.to_string().as_bytes());
    mac.update(b"|");
    mac.update(&body_hash);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// Validate the HMAC secret is present and not a placeholder. Both
/// submit paths refuse to run with an unconfigured secret rather than
/// silently shipping an HMAC the server will reject anyway.
fn checked_secret() -> Result<&'static str, String> {
    let secret = HMAC_SECRET.trim();
    if secret.len() < 32 || secret.chars().all(|c| c == '0') {
        return Err("secret HMAC non configuré (placeholder dans secret.txt). \
             Génère via `openssl rand -hex 32` côté GUI ET côté collector."
            .into());
    }
    Ok(secret)
}

/// Args passed from the frontend via the Tauri command `submit_capture`.
#[derive(Debug, Deserialize)]
pub struct SubmitCaptureArgs {
    pub wav_path: String,
    pub callsign: String,
    /// Base URL of the collector, no suffix (e.g. `https://hb9tob-modem.duckdns.org`).
    pub collector_url: String,
    #[serde(default)]
    pub profile: Option<String>,
    /// Repeater or "Simplex"; mandatory (the collector rejects without).
    pub relay: String,
    /// RX rig of this station (the remote TX rig is not known).
    #[serde(default)]
    pub rx_rig: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    /// Event log serialized to JSON by the frontend. Stored as-is on the
    /// server as `report.json` (the server does not parse its contents).
    #[serde(default)]
    pub event_log_json: Option<String>,
}

/// Result returned to JS: relative URL of the report on the collector
/// (concatenate to `collector_url` to open it in a browser).
#[derive(serde::Serialize)]
pub struct SubmitResult {
    pub folder: String,
    pub url: String,
    pub bytes_uploaded: usize,
}

pub async fn submit(args: SubmitCaptureArgs) -> Result<SubmitResult, String> {
    let secret = checked_secret()?;
    let callsign = args.callsign.trim().to_uppercase();
    if callsign.is_empty() {
        return Err("indicatif vide (Paramètres → Indicatif)".into());
    }
    let base = args.collector_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("URL collecteur vide (Paramètres → Collecteur)".into());
    }
    let url = format!("{base}/api/v1/sondage");

    // Minimal metadata.json, matching `ReportMeta` on the server side.
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let relay = args.relay.trim();
    if relay.is_empty() {
        return Err("relais manquant (un relais ou Simplex)".into());
    }
    let metadata = serde_json::json!({
        "callsign": callsign,
        "profile": args.profile,
        "relay": relay,
        "rx_rig": args.rx_rig.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        "notes": args.notes,
        "gui_version": env!("CARGO_PKG_VERSION"),
        "timestamp": ts,
        "source": "rx_capture",
    });
    let metadata_bytes =
        serde_json::to_vec(&metadata).map_err(|e| format!("metadata serialize: {e}"))?;

    // report.json = event log serialized as-is ("[]" if none provided).
    let report_bytes = args
        .event_log_json
        .as_deref()
        .unwrap_or("[]")
        .as_bytes()
        .to_vec();

    let signature = compute_signature(secret, &callsign, ts, &metadata_bytes, &[&report_bytes])?;

    // Read the WAV. tokio::fs so we don't block the runtime on a large
    // file (captures can reach a few MB).
    let wav_bytes = tokio::fs::read(&args.wav_path)
        .await
        .map_err(|e| format!("lecture WAV {} : {}", args.wav_path, e))?;
    let wav_filename = Path::new(&args.wav_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("capture.wav")
        .to_string();
    let bytes_uploaded = metadata_bytes.len() + report_bytes.len() + wav_bytes.len();

    // Multipart. Field order is arbitrary on the server side (it indexes
    // by name), but we keep callsign first for readability in nginx logs
    // if anything goes wrong.
    let form = reqwest::multipart::Form::new()
        .text("callsign", callsign.clone())
        .part(
            "metadata",
            reqwest::multipart::Part::bytes(metadata_bytes)
                .file_name("metadata.json")
                .mime_str("application/json")
                .map_err(|e| e.to_string())?,
        )
        .part(
            "report",
            reqwest::multipart::Part::bytes(report_bytes)
                .file_name("report.json")
                .mime_str("application/json")
                .map_err(|e| e.to_string())?,
        )
        .part(
            "capture_wav",
            reqwest::multipart::Part::bytes(wav_bytes)
                .file_name(wav_filename)
                .mime_str("audio/wav")
                .map_err(|e| e.to_string())?,
        );

    post_signed_multipart(&url, &signature, ts, form, bytes_uploaded, REPORT_TIMEOUT).await
}

/// Args passed from the frontend via the Tauri command `submit_sounding`.
///
/// The frontend already holds the `ChannelSignature` JSON it got back
/// from `sounding_analyze`, so we accept it inline rather than re-read
/// the on-disk file — the on-disk layout differs between TX-rendered
/// soundings (`<id>/signature.json`) and RX-standalone soundings
/// (`<capture-stem>.signature.json` next to the WAV).
///
/// Field names match the server's `ReportMeta` schema verbatim
/// (`rust/newmodem-collector/src/main.rs:132`) so the deserialiser on
/// the other end is happy without an extra translation step.
#[derive(Debug, Deserialize)]
pub struct SubmitSoundingArgs {
    /// Absolute path to the capture WAV (whichever it sits, including
    /// `~/Downloads/capture-<ts>.wav`). Only read when `include_wav`.
    pub wav_path: String,
    pub callsign: String,
    pub collector_url: String,
    /// The full ChannelSignature serialized as JSON — the same payload
    /// the frontend received from `sounding_analyze`. Stored verbatim
    /// as `report.json` on the server.
    pub signature_json: String,
    /// Local-station Maidenhead grid (`JN36ld`, …). Filled from
    /// `Settings.locator`.
    #[serde(default)]
    pub locator: Option<String>,
    /// Sounder family (`fm`).
    #[serde(default)]
    pub profile: Option<String>,
    /// Free-form notes.
    #[serde(default)]
    pub notes: Option<String>,
    /// When `true` the capture WAV (typically 5–30 MiB) is attached to
    /// the multipart so the server can re-run analysis. Capped at the
    /// collector's `--max-upload-mb`.
    #[serde(default)]
    pub include_wav: bool,
}

/// Build and POST a multipart submission for a sounding run. The
/// signature JSON the frontend just analysed becomes `report.json` on
/// the server side; a fresh metadata.json is generated here (callsign,
/// source=`sounding`, rig-chain notes, gui version, timestamp).
pub async fn submit_sounding(args: SubmitSoundingArgs) -> Result<SubmitResult, String> {
    let secret = checked_secret()?;
    let callsign = args.callsign.trim().to_uppercase();
    if callsign.is_empty() {
        return Err("indicatif vide (Paramètres → Indicatif)".into());
    }
    let base = args.collector_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("URL collecteur vide (Paramètres → Collecteur)".into());
    }
    let url = format!("{base}/api/v1/sondage");

    let report_bytes = args.signature_json.as_bytes().to_vec();
    if report_bytes.is_empty() {
        return Err("signature vide (re-lancer l'analyse)".into());
    }

    // The link fields come from the signature itself: what is submitted is
    // what was measured. Each may be unknown (null).
    let signature = v5_worker_base::sounder::ChannelSignature::from_json(&args.signature_json)
        .map_err(|e| format!("signature illisible : {e}"))?;
    let link = &signature.metadata;
    let known = |v: &str| Some(v.trim()).filter(|v| !v.is_empty()).map(str::to_string);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let locator = args
        .locator
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let profile = args
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let notes = args
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // `source` lets the collector tell soundings from RX captures.
    let metadata = serde_json::json!({
        "callsign": callsign,
        "locator": locator,
        "tx_callsign": known(&link.tx_callsign),
        "tx_locator": known(&link.tx_locator),
        "profile": profile,
        "relay": known(&link.relay),
        "tx_rig": known(&link.tx_rig),
        "rx_rig": known(&link.rx_rig),
        "mode": known(&link.mode),
        "notes": notes.or(Some(link.notes.trim())).filter(|s| !s.is_empty()),
        "gui_version": env!("CARGO_PKG_VERSION"),
        "timestamp": ts,
        "source": "sounding",
    });
    let metadata_bytes =
        serde_json::to_vec(&metadata).map_err(|e| format!("metadata serialize: {e}"))?;

    let signature_hmac =
        compute_signature(secret, &callsign, ts, &metadata_bytes, &[&report_bytes])?;

    let mut bytes_uploaded = metadata_bytes.len() + report_bytes.len();
    let mut form = reqwest::multipart::Form::new()
        .text("callsign", callsign.clone())
        .part(
            "metadata",
            reqwest::multipart::Part::bytes(metadata_bytes)
                .file_name("metadata.json")
                .mime_str("application/json")
                .map_err(|e| e.to_string())?,
        )
        .part(
            "report",
            // The server stores the body of this field as `report.json`
            // regardless of the file_name; keeping `signature.json`
            // makes the multipart self-describing in nginx logs.
            reqwest::multipart::Part::bytes(report_bytes)
                .file_name("signature.json")
                .mime_str("application/json")
                .map_err(|e| e.to_string())?,
        );

    if args.include_wav {
        let wav_path = Path::new(&args.wav_path);
        if args.wav_path.trim().is_empty() {
            return Err("WAV demandé mais chemin vide".into());
        }
        let wav_bytes = tokio::fs::read(wav_path)
            .await
            .map_err(|e| format!("lecture {} : {}", wav_path.display(), e))?;
        bytes_uploaded += wav_bytes.len();
        let wav_filename = wav_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("capture.wav")
            .to_string();
        form = form.part(
            "capture_wav",
            reqwest::multipart::Part::bytes(wav_bytes)
                .file_name(wav_filename)
                .mime_str("audio/wav")
                .map_err(|e| e.to_string())?,
        );
    }

    post_signed_multipart(
        &url,
        &signature_hmac,
        ts,
        form,
        bytes_uploaded,
        REPORT_TIMEOUT,
    )
    .await
}

/// A callsign the collector accepts for a journal.
pub fn checked_callsign(callsign: &str) -> Result<String, String> {
    let callsign = callsign.trim().to_uppercase();
    if callsign.is_empty() {
        return Err("indicatif vide (Paramètres → Indicatif)".into());
    }
    if callsign.len() > 16
        || !callsign
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '/')
    {
        return Err("indicatif invalide (16 caractères max : lettres, chiffres, /)".into());
    }
    Ok(callsign)
}

/// Compress a journal session and publish it on the collector, with an
/// audio recording (FLAC) when given.
///
/// `dir` comes from the journal store, never from the frontend: whatever
/// is in it becomes public.
pub async fn submit_journal(
    dir: std::path::PathBuf,
    callsign: &str,
    collector_url: &str,
    notes: &str,
    audio: Option<Vec<u8>>,
) -> Result<SubmitResult, String> {
    let secret = checked_secret()?;
    let callsign = checked_callsign(callsign)?;
    let base = collector_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("URL collecteur vide (Paramètres → Collecteur)".into());
    }
    let url = format!("{base}/api/v1/journal");

    let (bundle, summary) = tokio::task::spawn_blocking(move || {
        v5_worker::journal::store::submission(&dir, JOURNAL_MAX_GZ)
    })
    .await
    .map_err(|e| format!("compression du journal : {e}"))?
    .map_err(|e| format!("lecture du journal : {e}"))?;

    let notes: String = notes
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(JOURNAL_MAX_NOTES)
        .collect();
    let notes = Some(notes.trim()).filter(|s| !s.is_empty());
    let metadata = serde_json::json!({
        "callsign": callsign,
        // The version that wrote the journal, which may have crashed and
        // been upgraded since.
        "gui_version": summary.version.as_deref().unwrap_or(env!("CARGO_PKG_VERSION")),
        "host": summary.host,
        "duration_s": summary.duration_s,
        "queue_max_ms": summary.queue_max_ms,
        "incidents": summary.incidents,
        "crashed": summary.crashed,
        "notes": notes,
    });
    let metadata_bytes =
        serde_json::to_vec(&metadata).map_err(|e| format!("metadata serialize: {e}"))?;

    // Taken after compressing: the collector allows 300 s of skew.
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut body: Vec<&[u8]> = vec![&bundle.gz];
    if let Some(a) = &audio {
        body.push(a);
    }
    let signature = compute_signature(secret, &callsign, ts, &metadata_bytes, &body)?;
    let bytes_uploaded =
        metadata_bytes.len() + bundle.gz.len() + audio.as_ref().map_or(0, Vec::len);
    let mut form = reqwest::multipart::Form::new()
        .text("callsign", callsign.clone())
        .part(
            "metadata",
            reqwest::multipart::Part::bytes(metadata_bytes)
                .file_name("metadata.json")
                .mime_str("application/json")
                .map_err(|e| e.to_string())?,
        )
        .part(
            "journal",
            reqwest::multipart::Part::bytes(bundle.gz)
                .file_name("journal.jsonl.gz")
                .mime_str("application/gzip")
                .map_err(|e| e.to_string())?,
        );
    if let Some(a) = audio {
        form = form.part(
            "audio",
            reqwest::multipart::Part::bytes(a)
                .file_name("audio.flac")
                .mime_str("audio/flac")
                .map_err(|e| e.to_string())?,
        );
    }

    post_signed_multipart(&url, &signature, ts, form, bytes_uploaded, JOURNAL_TIMEOUT).await
}

/// Shared POST path of every submit flavour. Builds a reqwest client
/// with the caller's timeout (multi-MB uploads on asymmetric ADSL),
/// attaches the HMAC signature + timestamp headers, and parses the
/// server's `{ok,folder,url}` reply.
async fn post_signed_multipart(
    url: &str,
    signature: &str,
    ts: i64,
    form: reqwest::multipart::Form,
    bytes_uploaded: usize,
    timeout: Duration,
) -> Result<SubmitResult, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("HTTP client: {e}"))?;
    let resp = client
        .post(url)
        .header("X-Newmodem-Signature", signature)
        .header("X-Newmodem-Timestamp", ts.to_string())
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("POST {url}: {e}"))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("HTTP {status} : {}", body.trim()));
    }
    let parsed: ServerResponse =
        serde_json::from_str(&body).map_err(|e| format!("réponse serveur invalide: {e}"))?;
    Ok(SubmitResult {
        folder: parsed.folder,
        url: parsed.url,
        bytes_uploaded,
    })
}

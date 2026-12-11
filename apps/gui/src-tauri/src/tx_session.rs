//! TX side of the GUI: the payload to send (AVIF or zstd, prepared by
//! `tx_encode`), the TX plan, bursts through `v5_worker::spawn_tx_worker`,
//! the TX history and the continuation of a session.
//!
//! A V5 burst always carries K + repair% packets from its first ESI. A
//! continuation ("Envoyer plus") is another burst whose first ESI is the
//! one after the last ESI already sent, so the RX side only ever gets new
//! fountain symbols. The ESI high-water is kept in the TX history entry.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::Value;
use tauri::{AppHandle, Manager, State};
use v5_framing::app_header::mime;
use v5_link::{BurstSize, LinkTxOptions};
use v5_phy::{ChannelFamily, Profile, TxOptions};
use v5_worker::journal::{Journal, JournalSink};
use v5_worker::{spawn_tx_worker, tx_plan, TxOutput, TxRequest};
use v5_worker_base::{archive_payload, build_tx_wav_path, EventSink};

use crate::tx_encode::{compress_avif, compress_zstd, CompressOpts};
use crate::{modem_journal, settings, AppState, TauriEventSink};

/// Profile `name` in `family` (spec sections 2, 2.2).
pub fn profile_by_name(family: &ChannelFamily, name: &str) -> Result<&'static Profile, String> {
    family
        .profile_by_name(name)
        .ok_or_else(|| format!("profil inconnu : {name}"))
}

/// The station's channel family (settings).
fn station_family() -> &'static ChannelFamily {
    settings::load().channel_family.family()
}

/// MIME tag of a prepared payload, from its extension.
pub fn mime_for(path: &Path) -> u8 {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("avif") => mime::IMAGE_AVIF,
        Some("zst") => mime::ZSTD,
        Some("jpg") | Some("jpeg") => mime::IMAGE_JPEG,
        Some("png") => mime::IMAGE_PNG,
        _ => mime::BINARY,
    }
}

pub fn is_image(mime_type: u8) -> bool {
    mime_type == mime::IMAGE_AVIF || mime_type == mime::IMAGE_JPEG || mime_type == mime::IMAGE_PNG
}

// ------------------------------------------------------------ plan

#[derive(serde::Serialize)]
pub struct TxEstimate {
    /// Airtime of the burst (K + repair, padded to whole superframes).
    duration_s: f64,
    /// Packets sent by the burst.
    total_blocks: u32,
    /// RaptorQ source packets K: what the RX side needs.
    k_source: u32,
    /// Airtime of a burst of K packets only.
    duration_s_k: f64,
    seconds_per_cw: f64,
}

#[tauri::command]
pub fn tx_estimate(
    payload_bytes: usize,
    mode: String,
    callsign: String,
    filename: String,
    repair_pct: u32,
) -> Result<TxEstimate, String> {
    let profile = profile_by_name(station_family(), &mode)?;
    let plan = tx_plan(
        profile,
        payload_bytes,
        &filename,
        callsign.trim(),
        BurstSize::Repair(repair_pct),
    )
    .map_err(|e| e.to_string())?;
    Ok(TxEstimate {
        duration_s: plan.duration_s_initial,
        total_blocks: plan.n_initial,
        k_source: plan.k_source,
        duration_s_k: plan.duration_s_k,
        seconds_per_cw: plan.seconds_per_cw,
    })
}

// ------------------------------------------------------------ bursts

#[derive(serde::Deserialize)]
pub struct TxStartArgs {
    mode: String,
    callsign: String,
    filename: String,
    tx_device: String,
    repair_pct: u32,
    /// Continuation: first ESI of the burst and the history entry it
    /// continues. Absent for a first burst (ESI 0, new history entry).
    #[serde(default)]
    first_esi: Option<u32>,
    /// "TX more": packets of the burst (rounded up to whole superframes)
    /// instead of K + repair. Only with `first_esi`.
    #[serde(default)]
    count: Option<u32>,
}

#[derive(serde::Serialize)]
pub struct TxStarted {
    /// TX history entry of the payload (empty if archiving failed).
    archive_path: String,
    first_esi: u32,
    /// First ESI of the next continuation burst.
    next_esi: u32,
    level_dbfs: f32,
}

#[tauri::command]
pub fn tx_start(
    args: TxStartArgs,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<TxStarted, String> {
    let mut slot = state.tx_handle.lock().map_err(|e| e.to_string())?;
    state.exit.ensure_running()?;
    if !v5_worker_base::tx_slot_free(&mut slot) {
        return Err("TX déjà en cours".into());
    }
    let callsign = args.callsign.trim().to_uppercase();
    if callsign.is_empty() {
        return Err("indicatif vide (Paramètres → Indicatif)".into());
    }
    if args.tx_device.trim().is_empty() {
        return Err("périphérique TX non sélectionné (Paramètres)".into());
    }
    if crate::sdr_registry::parse_composite_name(&args.tx_device).is_some() {
        return Err("TX : choisir une carte son (l'émission SDR n'existe pas en V5)".into());
    }
    let profile = profile_by_name(station_family(), &args.mode)?;
    let payload_path = state
        .tx_payload_path
        .lock()
        .map_err(|e| e.to_string())?
        .clone()
        .ok_or_else(|| "aucun fichier prêt (compresser d'abord)".to_string())?;
    let payload =
        std::fs::read(&payload_path).map_err(|e| format!("{} : {e}", payload_path.display()))?;
    let cfg = settings::load();
    let save_dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    // The ESI never goes back: a payload already sent (same content, name,
    // callsign and profile, so same session) continues from one past its
    // last packet ever sent, whatever the frontend knows.
    let session_id = v5_link::session_id_of(profile, &payload, &args.filename, &callsign)
        .map_err(|e| e.to_string())?;
    let first_esi = args
        .first_esi
        .unwrap_or(0)
        .max(v5_worker_base::next_tx_esi(&save_dir, session_id));
    let size = match args.count {
        Some(_) if first_esi == 0 => {
            return Err("TX more : aucune émission précédente à compléter".into())
        }
        Some(n) => BurstSize::Packets(n.max(1)),
        None => BurstSize::Repair(args.repair_pct),
    };
    let level_dbfs = cfg.effective_tx_level_dbfs();
    let link = LinkTxOptions {
        phy: TxOptions { level_dbfs },
        filename: args.filename.clone(),
        callsign: callsign.clone(),
        mime_type: mime_for(&payload_path),
        size,
        first_esi,
    };
    let plan = tx_plan(profile, payload.len(), &link.filename, &callsign, link.size)
        .map_err(|e| e.to_string())?;

    let ui: Arc<dyn EventSink> = Arc::new(TauriEventSink(app.clone()));
    // A continuation keeps the history entry of the payload it continues;
    // a first burst archives the payload.
    let archive_path = if args.first_esi.is_none() {
        archive_payload(
            &save_dir,
            &payload_path,
            profile.name,
            &args.filename,
            args.repair_pct,
            cfg.tx_history_max,
            ui.as_ref(),
        );
        newest_archive(&save_dir).unwrap_or_default()
    } else {
        state
            .tx_archive
            .lock()
            .map_err(|e| e.to_string())?
            .clone()
            .unwrap_or_default()
    };
    *state.tx_archive.lock().map_err(|e| e.to_string())? = Some(archive_path.clone());

    let wav_path = if cfg.tx_save_wav {
        build_tx_wav_path(&save_dir, &args.filename, first_esi)
    } else {
        String::new()
    };
    let out = TxOutput {
        device: args.tx_device.clone(),
        backend: io_audio::AudioBackend::from_setting(&cfg.audio_backend),
        allow_sound_server: cfg.audio_sound_server_fallback,
        preemphasis: cfg.tx_preemphasis_enabled,
        wav_path,
    };
    let sink = tx_event_sink(
        ui,
        &state.journal,
        &args.tx_device,
        profile.name,
        level_dbfs,
    );
    let req = TxRequest {
        profile: *profile,
        payload,
        link,
    };
    *slot = Some(spawn_tx_worker(req, out, state.ptt.clone(), sink));
    if let Err(e) = v5_worker_base::record_tx_esi(&save_dir, session_id, first_esi + plan.n_initial)
    {
        eprintln!("[tx] {}: {e}", v5_worker_base::TX_ESI_FILE);
    }
    Ok(TxStarted {
        archive_path,
        first_esi,
        next_esi: first_esi + plan.n_initial,
        level_dbfs,
    })
}

/// Sink of a TX worker: the journal keeps the publishable part of its
/// events, the frontend gets them unchanged.
fn tx_event_sink(
    ui: Arc<dyn EventSink>,
    journal: &Journal,
    tx_device: &str,
    mode: &str,
    level_dbfs: f32,
) -> Arc<dyn EventSink> {
    let mut f = serde_json::Map::new();
    f.insert("sink".into(), modem_journal::device_kind(tx_device).into());
    f.insert("mode".into(), mode.into());
    f.insert("level_dbfs".into(), f64::from(level_dbfs).into());
    journal.record("tx_start", None, f);
    Arc::new(JournalSink::new(ui, journal.clone(), None))
}

/// Path of the most recent payload of `tx_history/`.
fn newest_archive(save_dir: &Path) -> Option<String> {
    let dir = save_dir.join("tx_history");
    std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) != Some("json"))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn tx_stop(state: State<'_, AppState>) -> Result<(), String> {
    let handle = state.tx_handle.lock().map_err(|e| e.to_string())?.take();
    if let Some(h) = handle {
        h.stop();
    }
    Ok(())
}

/// Called by the frontend once it has consumed tx_complete / tx_error.
#[tauri::command]
pub fn tx_reset(state: State<'_, AppState>) -> Result<(), String> {
    tx_stop(state)
}

// ------------------------------------------------------------ history

/// `<save_dir>/tx_history/<stem>.json` of an archived payload, refusing
/// any path outside `tx_history/`.
pub fn tx_history_meta_path(save_dir: &Path, archive_path: &str) -> Result<PathBuf, String> {
    let history_dir = save_dir.join("tx_history");
    let p = PathBuf::from(archive_path);
    if !p.starts_with(&history_dir) {
        return Err("chemin hors tx_history/".into());
    }
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "nom d'archive invalide".to_string())?;
    Ok(history_dir.join(format!("{stem}.json")))
}

/// Store the ESI high-water of a TX history entry (after each burst).
#[tauri::command]
pub fn tx_set_next_esi(
    archive_path: String,
    next_esi: u32,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let save_dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    set_next_esi(&save_dir, &archive_path, next_esi)
}

pub fn set_next_esi(save_dir: &Path, archive_path: &str, next_esi: u32) -> Result<(), String> {
    let meta_path = tx_history_meta_path(save_dir, archive_path)?;
    let raw = std::fs::read_to_string(&meta_path)
        .map_err(|e| format!("{} : {e}", meta_path.display()))?;
    let mut v: Value = serde_json::from_str(&raw).map_err(|e| format!("meta : {e}"))?;
    // Never rewind: an older burst finishing late must not lower it.
    let current = v.get("next_esi").and_then(Value::as_u64).unwrap_or(0) as u32;
    v["next_esi"] = serde_json::json!(next_esi.max(current));
    std::fs::write(&meta_path, v.to_string()).map_err(|e| format!("{} : {e}", meta_path.display()))
}

#[derive(serde::Serialize)]
pub struct TxResumeInfo {
    mode: String,
    filename: String,
    mime_type: u8,
    is_image: bool,
    next_esi: u32,
    repair_pct: u32,
    byte_len: u64,
    archive_path: String,
}

/// Make an archived payload the TX payload again (bit-exact, hence the
/// same session_id) and return what the TX tab needs to continue it.
#[tauri::command]
pub fn tx_resume(archive_path: String, state: State<'_, AppState>) -> Result<TxResumeInfo, String> {
    let save_dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    let meta_path = tx_history_meta_path(&save_dir, &archive_path)?;
    let payload = PathBuf::from(&archive_path);
    let bytes = std::fs::read(&payload).map_err(|e| format!("{} : {e}", payload.display()))?;
    let raw = std::fs::read_to_string(&meta_path)
        .map_err(|e| format!("{} : {e}", meta_path.display()))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("meta : {e}"))?;
    let byte_len = bytes.len() as u64;
    {
        let mut source = state.tx_source.lock().map_err(|e| e.to_string())?;
        *source = Some(bytes);
        state.bump_tx_source_gen();
        *state.tx_payload_path.lock().map_err(|e| e.to_string())? = Some(payload);
        *state.tx_archive.lock().map_err(|e| e.to_string())? = Some(archive_path.clone());
    }
    let mime_type = v.get("mime_type").and_then(Value::as_u64).unwrap_or(0) as u8;
    let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Ok(TxResumeInfo {
        mode: text("mode"),
        filename: text("filename"),
        mime_type,
        is_image: is_image(mime_type),
        next_esi: v.get("next_esi").and_then(Value::as_u64).unwrap_or(0) as u32,
        repair_pct: v
            .get("repair_pct")
            .and_then(Value::as_u64)
            .map_or(v5_framing::raptorq_codec::REPAIR_PCT_DEFAULT, |r| r as u32),
        byte_len,
        archive_path,
    })
}

#[derive(serde::Serialize)]
pub struct TxHistoryItem {
    timestamp: i64,
    mode: String,
    mime_type: u8,
    filename: String,
    file_path: String,
    is_image: bool,
    size_bytes: u64,
    next_esi: u32,
}

#[derive(serde::Deserialize)]
struct TxHistoryMeta {
    timestamp: i64,
    mode: String,
    mime_type: u8,
    filename: String,
    #[serde(default)]
    next_esi: u32,
}

pub fn list_tx_history_in(save_dir: &Path) -> Vec<TxHistoryItem> {
    let dir = save_dir.join("tx_history");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    let mut items: Vec<TxHistoryItem> = files
        .iter()
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .filter_map(|json| {
            let meta: TxHistoryMeta =
                serde_json::from_str(&std::fs::read_to_string(json).ok()?).ok()?;
            let stem = json.file_stem()?;
            let payload = files.iter().find(|p| {
                p.file_stem() == Some(stem)
                    && p.extension().and_then(|e| e.to_str()) != Some("json")
            })?;
            Some(TxHistoryItem {
                timestamp: meta.timestamp,
                mode: meta.mode,
                mime_type: meta.mime_type,
                filename: meta.filename,
                file_path: payload.to_string_lossy().into_owned(),
                is_image: is_image(meta.mime_type),
                size_bytes: payload.metadata().map(|m| m.len()).unwrap_or(0),
                next_esi: meta.next_esi,
            })
        })
        .collect();
    items.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    items
}

#[tauri::command]
pub fn list_tx_history(state: State<'_, AppState>) -> Result<Vec<TxHistoryItem>, String> {
    let save_dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    Ok(list_tx_history_in(&save_dir))
}

// ------------------------------------------------------------ source and encoders

#[tauri::command]
pub fn set_tx_source(bytes: Vec<u8>, state: State<'_, AppState>) -> Result<usize, String> {
    let len = bytes.len();
    *state.tx_source.lock().map_err(|e| e.to_string())? = Some(bytes);
    state.bump_tx_source_gen();
    Ok(len)
}

/// Path variant used by drag and drop: passing the bytes through IPC costs
/// about ten times the file size in JSON.
#[tauri::command]
pub fn set_tx_source_from_path(path: String, state: State<'_, AppState>) -> Result<usize, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("{path} : {e}"))?;
    set_tx_source(bytes, state)
}

#[tauri::command]
pub fn clear_tx_source(state: State<'_, AppState>) -> Result<(), String> {
    *state.tx_source.lock().map_err(|e| e.to_string())? = None;
    state.bump_tx_source_gen();
    *state.tx_payload_path.lock().map_err(|e| e.to_string())? = None;
    *state.tx_archive.lock().map_err(|e| e.to_string())? = None;
    Ok(())
}

impl AppState {
    pub fn bump_tx_source_gen(&self) {
        self.tx_source_gen.fetch_add(1, Ordering::SeqCst);
    }

    /// The TX source and its generation, read together under the lock.
    fn tx_source_snapshot(&self) -> Result<(Vec<u8>, u64), String> {
        let slot = self.tx_source.lock().map_err(|e| e.to_string())?;
        let source = slot
            .clone()
            .ok_or_else(|| "aucun fichier source chargé".to_string())?;
        Ok((source, self.tx_source_gen.load(Ordering::SeqCst)))
    }

    /// Publish `path` as the TX payload unless the source it was encoded
    /// from changed meanwhile (checked under the source lock).
    fn publish_tx_payload(&self, path: PathBuf, gen: u64) -> Result<(), String> {
        let _source = self.tx_source.lock().map_err(|e| e.to_string())?;
        if self.tx_source_gen.load(Ordering::SeqCst) != gen {
            return Err("source changée pendant la compression".to_string());
        }
        *self.tx_payload_path.lock().map_err(|e| e.to_string())? = Some(path);
        // A freshly encoded payload starts a new TX session.
        *self.tx_archive.lock().map_err(|e| e.to_string())? = None;
        Ok(())
    }
}

/// Run an encoder off the Tauri main thread (an AVIF encode can take a
/// minute and would freeze the window).
async fn run_encoder<T, F>(app: AppHandle, encode: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&AppState) -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || encode(&app.state::<AppState>()))
        .await
        .map_err(|e| format!("compression interrompue : {e}"))?
}

/// Write `bytes` to `path` atomically (temporary file, fsync, rename).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| format!("{} : {e}", tmp.display()))?;
    f.write_all(bytes)
        .map_err(|e| format!("{} : {e}", tmp.display()))?;
    f.sync_all()
        .map_err(|e| format!("{} : {e}", tmp.display()))?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| format!("{} : {e}", path.display()))
}

#[derive(serde::Serialize)]
pub struct CompressResult {
    preview_path: String,
    source_w: u32,
    source_h: u32,
    actual_w: u32,
    actual_h: u32,
    byte_len: usize,
}

#[tauri::command]
pub async fn compress_image(opts: CompressOpts, app: AppHandle) -> Result<CompressResult, String> {
    run_encoder(app, move |state| compress_image_blocking(opts, state)).await
}

fn compress_image_blocking(opts: CompressOpts, state: &AppState) -> Result<CompressResult, String> {
    // Backstop against a second encode racing the first (two rav1e
    // instances on a large source can exhaust the memory).
    let _busy = state
        .tx_compressing
        .try_lock()
        .map_err(|_| "compression déjà en cours".to_string())?;
    let (source, gen) = state.tx_source_snapshot()?;
    let mut about = serde_json::Map::new();
    about.insert("bytes_in".into(), source.len().into());
    about.insert("speed".into(), opts.speed.unwrap_or(6).into());
    about.insert("quality".into(), f64::from(opts.quality).into());
    about.insert("passthrough".into(), opts.passthrough.into());
    let mut op = state.journal.start_op("avif", about);
    let result = compress_avif(source, &opts, &mut op)?;
    op.set("bytes_out", result.byte_len);
    let dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let avif_path = dir.join("tx_preview.avif");
    write_atomic(&avif_path, &result.avif_bytes)?;
    op.stage("write");
    state.publish_tx_payload(avif_path.clone(), gen)?;
    let out = CompressResult {
        preview_path: avif_path.to_string_lossy().into_owned(),
        source_w: result.source_w,
        source_h: result.source_h,
        actual_w: result.actual_w,
        actual_h: result.actual_h,
        byte_len: result.byte_len,
    };
    drop(result);
    // glibc keeps the large transient buffers of the encode in its arena;
    // give them back to the kernel.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::malloc_trim(0);
    }
    op.succeed();
    Ok(out)
}

#[derive(serde::Serialize)]
pub struct CompressFileResult {
    preview_path: String,
    source_len: usize,
    byte_len: usize,
}

/// Lossless zstd payload for non-image files (`tx_preview.zst`).
#[tauri::command]
pub async fn compress_file_zstd(app: AppHandle) -> Result<CompressFileResult, String> {
    run_encoder(app, compress_file_zstd_blocking).await
}

fn compress_file_zstd_blocking(state: &AppState) -> Result<CompressFileResult, String> {
    let _busy = state
        .tx_compressing
        .try_lock()
        .map_err(|_| "compression déjà en cours".to_string())?;
    let (source, gen) = state.tx_source_snapshot()?;
    let mut about = serde_json::Map::new();
    about.insert("bytes_in".into(), source.len().into());
    let mut op = state.journal.start_op("zstd", about);
    let result = compress_zstd(&source)?;
    op.set("bytes_out", result.byte_len);
    op.stage("encode");
    let dir = state.save_dir.lock().map_err(|e| e.to_string())?.clone();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("tx_preview.zst");
    write_atomic(&path, &result.zst_bytes)?;
    op.stage("write");
    state.publish_tx_payload(path.clone(), gen)?;
    op.succeed();
    Ok(CompressFileResult {
        preview_path: path.to_string_lossy().into_owned(),
        source_len: result.source_len,
        byte_len: result.byte_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_worker_base::NoopSink;

    #[test]
    fn mime_follows_the_extension() {
        assert_eq!(mime_for(Path::new("a/tx_preview.avif")), mime::IMAGE_AVIF);
        assert_eq!(mime_for(Path::new("x.ZST")), mime::ZSTD);
        assert_eq!(mime_for(Path::new("x")), mime::BINARY);
        assert!(is_image(mime::IMAGE_PNG) && !is_image(mime::ZSTD));
    }

    #[test]
    fn estimate_rejects_unknown_profiles() {
        assert!(tx_estimate(1000, "TURBO".into(), "HB9TOB".into(), "a".into(), 30).is_err());
        let e = tx_estimate(1000, "high".into(), "HB9TOB".into(), "a".into(), 30).unwrap();
        assert!(e.k_source >= 1 && e.total_blocks >= e.k_source);
        assert!(e.duration_s_k <= e.duration_s);
    }

    /// Archive, list, raise and never lower the ESI high-water.
    #[test]
    fn history_keeps_the_esi_high_water() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tx_preview.zst");
        std::fs::write(&src, b"abc").unwrap();
        archive_payload(dir.path(), &src, "HIGH", "notes.txt", 30, 10, &NoopSink);
        let archive = newest_archive(dir.path()).unwrap();
        let items = list_tx_history_in(dir.path());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].filename, "notes.txt");
        assert_eq!(items[0].next_esi, 0);

        set_next_esi(dir.path(), &archive, 120).unwrap();
        set_next_esi(dir.path(), &archive, 60).unwrap();
        assert_eq!(list_tx_history_in(dir.path())[0].next_esi, 120);

        assert!(tx_history_meta_path(dir.path(), "/elsewhere/x.avif").is_err());
    }
}

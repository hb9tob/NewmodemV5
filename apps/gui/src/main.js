// NewModem V5 GUI — tabs RX / TX / Radio / Beacon / Sessions / History /
// Channel / Overlays / Settings / Info over the v5-worker backend.

import { initI18n, setLang, getLang, supportedLangs, t, applyI18n } from "./i18n.js";
import { MIME_TYPES, MIME_BINARY, MIME_TEXT, MIME_IMAGE_AVIF, MIME_IMAGE_JPEG, MIME_IMAGE_PNG, MIME_ZSTD, mimeToExt, isImageMime, now, escapeHtml, numOr, fmtSeconds, txFormatBytes, IMAGE_EXTS, isImageFilename, formatTimestamp, formatBytes, fmtNumOrDash } from "./lib/format.js";
import { invoke, listen, convertFileSrc, getCurrentWindow, openExternalUrl } from "./lib/ipc.js";
import { makeRow, makeFieldLabel, rxIsRunning } from "./lib/dom.js";
import { eventLogBuffer, logEvent, appLog } from "./lib/log.js";
import { setupOnAir } from "./lib/onair.js";
import { currentSettings, setSettings, modemProfiles, setModemProfiles } from "./lib/state.js";
import { openLightbox, setupLightbox } from "./lib/lightbox.js";
import { sdrBackends, EIA_CTCSS_TONES_HZ, loadSdrBackends, isBackendEnabled, renderSdrBackendsList, resolveDeviceCaps, prefetchCapsForSelected, getCapsForSelected, ensureBackendConfig, renderSdrPanel, refreshSdrPanels, hasFeatureToggles, buildAgcRow, buildGainRow, buildAntennaRow, buildFeatureRow, buildBackendExtrasRow, onSdrFieldChange, isFreqInputId, backendIdForFreqInput, freqFavoritesArray, pushFreqMru } from "./lib/sdr.js";
import { on as onBus } from "./lib/bus.js";
import { setupSelectPicker, setupVirtKeyboard } from "./lib/kiosk.js";
import { startCapture, tryAutoStartCapture, startCaptureFromWav, stopCapture } from "./lib/capture.js";
import { upsertSession, renderSessionsTable, tagOf } from "./tabs/sessions.js";
import { setupChannelTab } from "./tabs/channel.js";
import { setupSounderTab, onSounderTxDone } from "./tabs/sounder.js";
import { ensureRadioSettings, noteBeacon, noteLnbCorrected, radioState, refreshRadioTabVisibility, updateRadioTuneDisplay, rememberRadioLo, tuneRadioTo, setupRadioTab, setupRadioSdrModal, startRadioRender, stopRadioRender } from "./tabs/radio.js";
import { setupMemories } from "./tabs/memories.js";
import { setupVoice } from "./tabs/voice.js";
import { notePointing, notePointingLock, setupPointing } from "./tabs/pointing.js";
import { noteBeaconMessage, noteBeaconStatus, refreshBeaconTabVisibility, setupBeaconTab } from "./tabs/beacon.js";
import { refreshSettingsRxWarn, loadDevices, loadModemProfiles, applyChannelFamilyToUI, applyRxProfilesToUI, applyChannelSettingsToUI, loadSerialPorts, renderPttStatus, persistSettings, setupSettingsTab, loadSaveDir } from "./tabs/settings.js";
import { makeDefaultOverlays, ensureOverlaySlots, getActiveOverlayPayload, setupOverlaysTab, applyOverlaysToUI } from "./tabs/overlays.js";
import { renderPlutoPanel, setupPlutoPanel } from "./tabs/plutos.js";
import { setupHistoryTab, refreshHistory } from "./tabs/history.js";
import { showCurrentFile, revealReceivedFile, refreshRxDeviceLabel, refreshStartButtonFromRx, refreshRawRecordingState, toggleRawRecording, submitPendingCapture, dismissCapturePrompt, updateLevel, noteRxStats, noteRxBacklog, noteRxRealtimeReset, noteSignalDetected, noteBurstEnd, setRxState, resetRxVisuals, noteCwDecoded, noteSessionRestored, noteMetaRecovered, noteProgress, noteFileComplete, noteScope, redrawAll } from "./tabs/rx.js";
import { setupRxAudio, noteRxAudioSpectrum, noteTxMode, drawRxAudio } from "./tabs/rx_audio.js";
import { setupJournal, applyJournalSettingsToUI, offerCrashedJournal } from "./tabs/journal.js";
import { setupLoss } from "./tabs/loss.js";
import { txState, txSpeedLabel, scheduleTxCompress, refreshTxEstimate, refreshTxLevel, setupTxTab, txStop, refreshDuplexTxBar, refreshTxRxWarn, onTxProgress, onTxComplete, onTxError, relayHistoryItem, resumeTxFromHistory } from "./tabs/tx.js";

// ─────────────────────────────────────────────────────── Diagnostics
// Every uncaught error goes to the backend log (newmodem.log) and to a
// banner, so a failure is seen instead of leaving a half-built window.
let diagLogPath = "";

function tr(key, params, fallback) {
  try {
    const s = t(key, params);
    if (s && s !== key) return s;
  } catch (_) {}
  return fallback;
}

function showErrorBanner(message) {
  let banner = document.getElementById("error-banner");
  if (!banner) {
    banner = document.createElement("div");
    banner.id = "error-banner";
    banner.className = "error-banner";
    banner.setAttribute("role", "alert");
    const close = document.createElement("button");
    close.textContent = tr("error.banner_close", null, "Fermer");
    close.addEventListener("click", () => banner.remove());
    const title = document.createElement("strong");
    title.textContent = tr("error.banner_title", null, "Erreur inattendue");
    const body = document.createElement("div");
    body.className = "error-banner-body";
    const hint = document.createElement("div");
    hint.className = "error-banner-hint";
    banner.append(close, title, body, hint);
    document.body.appendChild(banner);
  }
  const body = banner.querySelector(".error-banner-body");
  // Keep the first errors: the later ones are usually consequences.
  if (body.childElementCount < 3) {
    const line = document.createElement("div");
    line.textContent = message;
    body.appendChild(line);
  }
  banner.querySelector(".error-banner-hint").textContent = diagLogPath
    ? tr("error.banner_hint", { path: diagLogPath }, `Détails dans le journal : ${diagLogPath}`)
    : "";
}

function reportError(where, err) {
  const text = err && err.stack ? err.stack : String(err);
  console.error(where, err);
  appLog("error", `${where}: ${text}`);
  try {
    showErrorBanner(`${where}: ${err && err.message ? err.message : String(err)}`);
  } catch (_) {}
}

window.addEventListener("error", (ev) => reportError("error", ev.error || ev.message));
window.addEventListener("unhandledrejection", (ev) => reportError("promise", ev.reason));

// One init step, logged before and after: a launch that dies inside it
// leaves the first line only. A synchronous step stays synchronous.
function step(name, fn) {
  appLog("init", `${name} ...`);
  const ok = (r) => { appLog("init", `${name}: ok`); return r; };
  const fail = (err) => {
    appLog("init", `${name}: FAILED: ${err && err.stack ? err.stack : err}`);
    throw err;
  };
  let r;
  try { r = fn(); } catch (err) { fail(err); }
  return r && typeof r.then === "function" ? r.then(ok, fail) : ok(r);
}

// ────────────────────────────────────────────────────────── Language
// The <select id="lang-select"> in the Settings panel persists across
// reloads (i18n.js localStorage). On change we let i18n.js rewalk
// the DOM via applyI18n + fire `langchange`; everything dynamic
// (sessions table, history list, status chips, etc.) re-renders
// itself by listening on that event.
function setupLangSelect() {
  const sel = document.getElementById("lang-select");
  if (!sel) return;
  // Pre-select the active language and seed the visible options
  // from supportedLangs() so adding a 3rd language is a JSON drop.
  sel.innerHTML = "";
  for (const lang of supportedLangs()) {
    const opt = document.createElement("option");
    opt.value = lang;
    opt.setAttribute("data-i18n", `lang.${lang}`);
    opt.textContent = t(`lang.${lang}`) || lang.toUpperCase();
    sel.appendChild(opt);
  }
  sel.value = getLang();
  sel.addEventListener("change", async () => {
    try { await setLang(sel.value); } catch (err) { console.error("setLang", err); }
  });
  document.addEventListener("langchange", () => {
    // Keep the visible value in sync if setLang was invoked programmatically.
    sel.value = getLang();
    // Re-render every list/table that builds its own DOM and would
    // otherwise still show the previous language. Wrapped because
    // some renderers run before their backing state has loaded.
    try { renderSessionsTable(); } catch (_) {}
    try { refreshHistory(); } catch (_) {}
    try { renderSdrBackendsList(); } catch (_) {}
  });
}

// ────────────────────────────────────────────────────────────── Tabs
function setupTabs() {
  const tabs = document.querySelectorAll(".tab-bar .tab");
  const panels = document.querySelectorAll(".tab-panel");
  for (const btn of tabs) {
    btn.addEventListener("click", () => {
      const target = btn.dataset.tab;
      for (const b of tabs) b.classList.toggle("active", b === btn);
      for (const p of panels) p.classList.toggle("active", p.id === `tab-${target}`);
      if (target === "rx") {
        redrawAll();
        tryAutoStartCapture().catch((err) => console.error("auto-start RX", err));
      }
      if (target === "sessions") renderSessionsTable();
      if (target === "history") refreshHistory();
      if (target === "channel") stopTxForChannelTab();
      if (target === "settings") refreshSettingsRxWarn();
      btn.scrollIntoView({ block: "nearest", inline: "nearest" });
      if (target === "radio") startRadioRender();
      else stopRadioRender();
    });
  }
}

// Channel tab: a running TX would interfere with sounding, it is stopped on
// entry. RX keeps listening: the sounder pauses it only while it uses the
// audio device (probe TX in half-duplex, sound-card capture), see sounder.js.
async function stopTxForChannelTab() {
  const txStopBtn = document.getElementById("tx-btn-stop");
  if (txStopBtn && !txStopBtn.disabled) {
    try { await txStop(); } catch (err) {
      logEvent("channel_tab_stop_tx_error", { message: String(err) });
    }
  }
}

async function loadSettings() {
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  try {
    setSettings(await invoke("get_settings"));
  } catch (err) {
    console.error("get_settings", err);
    setSettings({
      callsign: "", locator: "", rx_device: "", tx_device: "",
      ptt_enabled: false, ptt_port: "",
      ptt_use_rts: true, ptt_use_dtr: false,
      ptt_rts_tx_high: true, ptt_dtr_tx_high: true,
      tx_level_dbfs: -8, tx_rig: "", rx_rig: "", relay: "", repeaters: ["HB9MM"], station_levels: [],
      tx_preemphasis_enabled: false, tx_save_wav: false, audio_backend: "alsa", audio_sound_server_fallback: false,
      collector_url: "", journal_prompt_on_exit: true,
      tx_quality: 30, tx_repair_pct: 10,
      tx_mode: "INSANE8", tx_resize: "1920x1080",
      tx_free_w: 800, tx_free_h: 600,
      tx_speed: 4, tx_history_max: 100, tx_image_max_min: 5, channel_family: "fm", rx_profiles: [],
      overlays: makeDefaultOverlays(), active_overlay: 0,
    });
  }
  ensureOverlaySlots();
  ensureRadioSettings();
  const call = document.getElementById("callsign-input");
  if (call) call.value = currentSettings.callsign || "";
  // Fetch the profile table BEFORE any code that touches the tx-mode select
  // or the RX profile checkboxes (they're empty in index.html).
  await loadModemProfiles();
  applyChannelFamilyToUI();
  applyRxProfilesToUI();
  applyChannelSettingsToUI();
  const colUrl = document.getElementById("collector-url");
  if (colUrl) colUrl.value = currentSettings.collector_url || "";
  applyJournalSettingsToUI();
  const histMax = document.getElementById("tx-history-max-input");
  if (histMax) histMax.value = String(currentSettings.tx_history_max ?? 100);
  const alsaBackend = document.getElementById("audio-backend-alsa");
  if (alsaBackend) alsaBackend.checked = (currentSettings.audio_backend || "alsa") !== "cpal";
  const soundServerFallback = document.getElementById("audio-sound-server-fallback");
  if (soundServerFallback) {
    soundServerFallback.checked = !!currentSettings.audio_sound_server_fallback;
    // Only meaningful while ALSA direct is on (cpal accepts the aliases anyway).
    soundServerFallback.disabled = !!alsaBackend && !alsaBackend.checked;
  }
  const beaconMessages = document.getElementById("beacon-messages-enabled");
  if (beaconMessages) beaconMessages.checked = !!currentSettings.beacon_messages;

  // SDR controls are built on demand by `renderSdrPanel` (called
  // from `loadDevices` once the dropdown selection is known). The
  // per-family config of each backend is kept in
  // `currentSettings.sdr_settings.backends[id].configs[family]`
  // and surfaced through `data-sdr-field` inputs — no per-backend
  // load block here.
  applyTxSettingsToUI();
}

// Sync all persisted TX settings into txState and the UI. Called after
// loadSettings, so setupTxTab has already attached its listeners - we just
// update the values - and when the channel family changes.
function applyTxSettingsToUI() {
  const intOr = (v, def) => Number.isFinite(v) ? v : def;
  const q = intOr(currentSettings.tx_quality, 30);
  const r = intOr(currentSettings.tx_repair_pct, 10);
  const sp = intOr(currentSettings.tx_speed, 4);
  const fw = intOr(currentSettings.tx_free_w, 800);
  const fh = intOr(currentSettings.tx_free_h, 600);
  const mode = currentSettings.tx_mode || "INSANE8";
  const resize = currentSettings.tx_resize || "1920x1080";

  txState.quality = q;
  txState.repairPct = r;
  txState.speed = sp;
  txState.freeW = fw;
  txState.freeH = fh;
  txState.mode = mode;
  txState.resize = resize;

  const setVal = (id, v) => {
    const el = document.getElementById(id);
    if (el) el.value = String(v);
  };
  const setText = (id, v) => {
    const el = document.getElementById(id);
    if (el) el.textContent = String(v);
  };

  setVal("tx-quality", q);
  setText("tx-quality-val", q);
  setVal("tx-speed", sp);
  setText("tx-speed-val", sp);
  setText("tx-speed-hint", txSpeedLabel(sp));
  setVal("tx-repair-pct", r);
  setVal("tx-free-w", fw);
  setVal("tx-free-h", fh);

  const modeSel = document.getElementById("tx-mode");
  if (modeSel) {
    modeSel.value = mode;
    // The saved profile is no longer searched in RX (not offered): the
    // first offered one.
    if (modeSel.value !== mode && modeSel.options.length > 0) {
      modeSel.value = modeSel.options[0].value;
      txState.mode = modeSel.value;
      currentSettings.tx_mode = txState.mode;
    }
  }

  for (const radio of document.querySelectorAll('input[name="tx-resize"]')) {
    radio.checked = radio.value === resize;
  }
  const freeWrap = document.getElementById("tx-resize-free");
  if (freeWrap) freeWrap.hidden = resize !== "free";

  refreshTxLevel();
}

// ─── WAV-file replay (offline RX from a recorded capture) ─────────
//
// `start_capture_from_wav` feeds the WAV in real time (100 ms chunks)
// through the same capture pump and RX worker as a live sound card.
function setupWavPlayback() {
  const btn = document.getElementById("btn-play-wav");
  const input = document.getElementById("rx-wav-input");
  if (!btn || !input) return;
  btn.addEventListener("click", () => {
    // Reset value so re-picking the same file still fires `change`.
    input.value = "";
    input.click();
  });
  input.addEventListener("change", () => {
    const file = input.files && input.files[0];
    input.value = "";
    if (file) startCaptureFromWav(file);
  });
  // The replay ended: the worker keeps running until Stop, so the
  // sessions still in flight are flushed then.
  if (window.__TAURI__ && window.__TAURI__.event) {
    listen("wav_playback_done", () => {
      logEvent("wav_playback_done", null);
    });
  }
}

function setupCaptureSubmitPanel() {
  const submit = document.getElementById("csp-submit");
  const dismiss = document.getElementById("csp-dismiss");
  if (submit) submit.addEventListener("click", submitPendingCapture);
  if (dismiss) dismiss.addEventListener("click", dismissCapturePrompt);
}

function wireEvents() {
  onBus("family:changed", applyTxSettingsToUI);
  // ── RX worker (v5-worker RxEvent, event name = variant name).
  listen("SignalDetected", (event) => {
    const p = event.payload;
    noteSignalDetected(p.profile);
    logEvent("SignalDetected", p);
  });
  listen("CwDecoded", (event) => {
    noteCwDecoded(event.payload);
  });
  listen("SessionRestored", (event) => {
    noteSessionRestored(event.payload);
  });
  listen("MetaRecovered", (event) => {
    const p = event.payload;
    const profile = (modemProfiles.find((m) => m.index === p.profile_index) || {}).name;
    noteMetaRecovered(p);
    upsertSession(tagOf(p.session_id), {
      session_id: p.session_id,
      k: p.k,
      file_size: p.file_size,
      profile,
    });
    logEvent("MetaRecovered", p);
  });
  listen("Progress", (event) => {
    const p = event.payload;
    noteProgress(p);
    upsertSession(p.session, { unique_esi: p.unique_esi, ...(p.k != null ? { k: p.k } : {}) });
  });
  listen("FileComplete", (event) => {
    const p = event.payload;
    noteFileComplete(p);
    upsertSession(tagOf(p.session_id), {
      session_id: p.session_id,
      decoded: true,
      filename: p.filename,
      callsign: p.callsign,
    });
    logEvent("FileComplete", p);
    showCurrentFile(p);
    // Images are previewed; an HTML page opens in the browser; any other
    // file is revealed in its folder.
    if (/\.html?$/i.test(p.path || "")) {
      invoke("open_received_html", { path: p.path })
        .catch((err) => { console.error("open_received_html", err); revealReceivedFile(p.path); });
    } else if (!isImageFilename(p.path)) {
      revealReceivedFile(p.path);
    }
    refreshHistory().catch(() => {});
  });
  listen("BurstEnd", (event) => {
    const p = event.payload;
    upsertSession(p.session, {
      unique_esi: p.unique_esi,
      ...(p.k != null ? { k: p.k } : {}),
      ...(p.complete ? {} : { ended: p.reason }),
    });
    noteBurstEnd(p);
    logEvent("BurstEnd", p);
  });
  listen("Backlog", (event) => {
    noteRxBacklog(event.payload);
    logEvent("Backlog", event.payload);
  });
  listen("Scope", (event) => {
    noteScope(event.payload);
  });
  listen("Stats", (event) => {
    noteRxStats(event.payload);
  });
  // Probe playback of the sounder (same TX runtime, "sounder_" prefix).
  listen("sounder_tx_complete", (event) => onSounderTxDone(true, event.payload));
  listen("sounder_tx_error", (event) => onSounderTxDone(false, event.payload));
  listen("audio_level", (event) => {
    const p = event.payload;
    updateLevel(p.rms, p.peak);
  });

  listen("tx_plan", (ev) => {
    logEvent("tx_plan", ev.payload);
    noteTxMode(ev.payload.mode);
  });
  listen("rx_audio_spectrum", (ev) => noteRxAudioSpectrum(ev.payload));
  listen("tx_progress", (ev) => {
    onTxProgress(ev.payload);
  });
  listen("tx_complete", (ev) => {
    noteTxMode(null);
    onTxComplete(ev.payload);
  });
  listen("tx_error", (ev) => {
    noteTxMode(null);
    onTxError(ev.payload);
  });
  listen("ptt_status", (ev) => {
    renderPttStatus(ev.payload);
    logEvent("ptt_status", ev.payload);
  });
  listen("tx_archived", () => {
    // Emitted by archive_payload at the start of every first burst.
    refreshHistory().catch(() => {});
  });

  // ── Radio tab telemetry (SDR sources only). The capture thread emits
  // these via the worker's radio session; we cache the latest frame and
  // the RAF loop (only running while the Radio tab is active) paints.
  listen("radio_spectrum", (event) => {
    radioState.rf = event.payload;
  });
  listen("radio_audio_spectrum", (event) => {
    radioState.audio = event.payload;
  });
  listen("radio_smeter", (event) => {
    const p = event.payload || {};
    // EMA-smooth so the needle doesn't jitter.
    const v = p.channel_power_dbfs;
    if (typeof v === "number" && isFinite(v)) {
      radioState.smeterDb =
        radioState.smeterDb === null ? v : radioState.smeterDb * 0.7 + v * 0.3;
    }
  });
  listen("radio_tune_state", (event) => {
    radioState.tune = event.payload;
    updateRadioTuneDisplay();
    rememberRadioLo(event.payload);
  });
  listen("radio_beacon", (event) => {
    noteBeacon(event.payload);
    noteBeaconStatus(event.payload);
    notePointingLock();
  });
  listen("radio_beacon_message", (event) => noteBeaconMessage(event.payload));
  listen("radio_pointing", (event) => notePointing(event.payload));
  listen("radio_lnb_corrected", (event) => {
    logEvent("radio_lnb_corrected", event.payload);
    noteLnbCorrected(event.payload).catch((e) => console.error("[radio] lnb", e));
  });
  listen("radio_fm_excursion", (event) => {
    // Latest FM-excursion frame; the Radio-tab RAF loop folds it into the
    // scrolling over-modulation graph (drawFmExcursion).
    radioState.excursion = event.payload;
  });
  listen("radio_audio_level", (event) => {
    // Latest SSB level frame; folded into the scrolling level graph
    // (drawSsbLevel) when the chain is in SSB-USB mode.
    radioState.audioLevel = event.payload;
  });
}

// Kiosk mode (small touchscreen, e.g. Pi 7" 800x480) — the Rust setup
// hook auto-engages fullscreen and emits `kiosk_mode` so the frontend
// can switch its CSS layout and reveal the on-screen exit button.
function setupKioskMode() {
  // Add the body class based on viewport size — independent of any
  // Rust-side event. The Rust setup hook emits `kiosk_mode` *before*
  // the webview is loaded so the listener-driven path always loses
  // the race; we still register the listener for completeness (e.g.
  // when an event fires later from runtime), but the viewport check
  // is what actually drives the class on a fresh open.
  if (window.innerWidth <= 900 || window.innerHeight <= 600) {
    document.body.classList.add("kiosk-mode");
  }
  if (window.__TAURI__ && window.__TAURI__.event) {
    listen("kiosk_mode", () => {
      document.body.classList.add("kiosk-mode");
    });
  }
  const exitBtn = document.getElementById("kiosk-exit");
  if (exitBtn && window.__TAURI__ && window.__TAURI__.window) {
    exitBtn.addEventListener("click", async () => {
      try {
        await getCurrentWindow().close();
      } catch (e) {
        console.error("kiosk close", e);
      }
    });
  }
  // Escape toggles fullscreen on/off (kiosk mode only). The image
  // lightbox owns its own Escape handler and we yield to it when open.
  window.addEventListener("keydown", async (ev) => {
    if (ev.key !== "Escape") return;
    if (!document.body.classList.contains("kiosk-mode")) return;
    const lb = document.getElementById("image-lightbox");
    if (lb && !lb.hidden) return;
    if (!window.__TAURI__ || !window.__TAURI__.window) return;
    try {
      const win = getCurrentWindow();
      const isFs = await win.isFullscreen();
      await win.setFullscreen(!isFs);
    } catch (e) {
      console.error("kiosk toggle", e);
    }
  });
}

// Resolve the running app version from the Tauri backend (which reads it
// from tauri.conf.json — same string that ends up in the .deb) and paint
// it into the right-pinned chip in the tab bar. Fire-and-forget; on
// failure we fall back to the literal "?" so it's obvious the chip is
// live and just couldn't talk to the backend.
async function setupAppVersionChip() {
  const el = document.getElementById("app-version");
  if (!el) return;
  try {
    const v = await invoke("get_app_version");
    el.textContent = `v${v}`;
    el.title = `Version de l'application : ${v}`;
  } catch (e) {
    console.error("get_app_version", e);
    el.textContent = "v?";
  }
}

// Bridge the SDR subsystem's upward effects to the functions that still live
// here. lib/sdr.js emits on the bus (so it never imports a tab); the targets
// (persistSettings / loadDevices / the Radio renderers) are wired back here.
// Bus handlers for the RX/TX effects that still live in main.js (duplex bar,
// start button, realtime chip, raw-record state). The SDR/Settings halves
// (persist, reload devices, RX-warn) moved to tabs/settings.js and the Radio
// renderers to tabs/radio.js — they subscribe to the same events themselves.
function setupSdrBusHandlers() {
  onBus("tx:refresh-duplex-bar", () => { refreshDuplexTxBar(); });
  onBus("tx:recompress", () => { if (txState.sourceFile && !txState.fileMode) scheduleTxCompress(50); });
  onBus("tx:relay", (p) => { relayHistoryItem(p); });
  onBus("tx:resume", (p) => { resumeTxFromHistory(p); });
  onBus("tx:refresh-estimate", () => { refreshTxEstimate(); refreshTxLevel(); });
  onBus("rx:refresh-controls", () => { refreshRxDeviceLabel(); refreshStartButtonFromRx(); });
  onBus("capture:started", () => {
    refreshRadioTabVisibility();
    refreshBeaconTabVisibility();
    refreshDuplexTxBar();
    refreshTxRxWarn();
  });
  onBus("capture:stopped", () => {
    refreshStartButtonFromRx();
    refreshDuplexTxBar();
    refreshTxRxWarn();
    noteRxRealtimeReset();
    refreshRawRecordingState();
  });
}

async function init() {
  appLog("init", `interface loaded (${navigator.userAgent})`);
  // Load translations first so every subsequent setup* that reads
  // a `t(...)` (or HTML data-i18n) gets the right language out of
  // the gate — avoids a visible FR→EN flicker on EN-first launches.
  try { await initI18n(); } catch (err) { console.error("i18n", err); appLog("init", `i18n: ${err}`); }
  // Before any await that can hang: closing asks this module.
  step("setupJournal", setupJournal);
  step("setupLoss", setupLoss);
  step("setupSdrBusHandlers", setupSdrBusHandlers);
  step("setupLangSelect", setupLangSelect);
  step("setupKioskMode", setupKioskMode);
  step("setupSelectPicker", setupSelectPicker);
  step("setupVirtKeyboard", setupVirtKeyboard);
  step("setupTabs", setupTabs);
  step("setupAppVersionChip", setupAppVersionChip);
  step("setupLightbox", setupLightbox);
  step("setupOnAir", setupOnAir);
  step("setupTxTab", setupTxTab);
  step("setupSettingsTab", setupSettingsTab);
  step("setupPlutoPanel", setupPlutoPanel);
  step("setupOverlaysTab", setupOverlaysTab);
  step("setupCaptureSubmitPanel", setupCaptureSubmitPanel);
  step("setupHistoryTab", setupHistoryTab);
  // The previous launch crashed or was killed: no RX auto-start, the
  // settings open instead.
  let boot = null;
  try {
    boot = await invoke("startup_status");
    diagLogPath = boot.log_path || "";
  } catch (err) {
    appLog("init", `startup_status: FAILED: ${err}`);
  }
  await step("loadSettings", loadSettings);
  offerCrashedJournal();
  await step("loadSdrBackends", loadSdrBackends);
  await step("renderSdrBackendsList (SDR libraries)", renderSdrBackendsList);
  step("renderPlutoPanel", renderPlutoPanel);
  step("applyOverlaysToUI", applyOverlaysToUI);
  step("setupChannelTab", setupChannelTab);
  step("setupSounderTab", setupSounderTab);
  await step("loadDevices (audio and SDR enumeration)", loadDevices);
  step("setupRadioTab", setupRadioTab);
  step("setupRadioSdrModal", setupRadioSdrModal);
  step("setupMemories", setupMemories);
  step("setupVoice", setupVoice);
  step("setupRxAudio", setupRxAudio);
  step("refreshRadioTabVisibility", refreshRadioTabVisibility);
  step("setupBeaconTab", setupBeaconTab);
  step("setupPointing", setupPointing);
  step("refreshBeaconTabVisibility", refreshBeaconTabVisibility);
  await step("loadSerialPorts", loadSerialPorts);
  await step("loadSaveDir", loadSaveDir);
  // Display the initial PTT state (computed by the backend at setup).
  try {
    const st = await invoke("ptt_status");
    renderPttStatus(st);
  } catch (err) {
    console.error("ptt_status", err);
  }
  step("wireEvents", wireEvents);
  document.getElementById("btn-start").addEventListener("click", startCapture);
  // Stopping the RX makes the station deaf: confirmed, and meant only for
  // changing a parameter.
  document.getElementById("btn-stop").addEventListener("click", () => {
    if (confirm(t("rx.stop_confirm"))) stopCapture("button");
  });
  document.getElementById("btn-raw").addEventListener("click", toggleRawRecording);
  step("setupWavPlayback", setupWavPlayback);
  window.addEventListener("resize", () => {
    redrawAll();
    drawRxAudio();
  });
  await step("refreshRawRecordingState", refreshRawRecordingState);
  renderSessionsTable();
  resetRxVisuals();
  setRxState("idle");
  if (boot && boot.previous_crashed) {
    appLog("init", "previous launch crashed: RX not started, settings tab opened");
    document.querySelector('.tab-bar .tab[data-tab="settings"]')?.click();
    const status = document.getElementById("status");
    status.textContent = t("status.previous_crash", { path: diagLogPath });
    status.style.color = "#ffb74d";
  } else {
    // Auto-start RX capture if a device is configured.
    await step("auto-start RX", tryAutoStartCapture);
  }
  appLog("init", "interface ready");
}

function start() {
  init().catch((err) => reportError("init", err));
}

if (document.readyState === "loading") {
  window.addEventListener("DOMContentLoaded", start);
} else {
  start();
}

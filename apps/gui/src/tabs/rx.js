// RX tab — received-file panel, audio-level meter, receiver state chip,
// RaptorQ progress bitmap and fountain status, realtime chip, raw-WAV
// recording and the collector capture-submit prompt. Everything is driven
// by the V5 worker events (SignalDetected, CwDecoded, MetaRecovered,
// Progress, FileComplete, BurstEnd, Backlog, Scope, Stats) and
// `audio_level`. Scope feeds the constellation and the phase-estimator
// plots (latest decoded SF; kept until the next transmission).
// TX half-duplex repaints the bitmap through setProgressBitmap.
import { invoke, convertFileSrc } from "../lib/ipc.js";
import { t } from "../i18n.js";
import { currentSettings, modemProfiles } from "../lib/state.js";
import { logEvent, eventLogBuffer } from "../lib/log.js";
import { formatBytes, isImageFilename, escapeHtml } from "../lib/format.js";
import { mountPanorama, unmountPanorama, openImage } from "../lib/pano.js";

// Session (16-bit CTRL tag) of the file shown in the received-file panel:
// its Es/N0 follows the transmission's metrics while that session is the
// one on the RX tab (surplus CWs after the decode included), then stays.
let fileTag = null;

// FileComplete payload: { session_id, path, filename, callsign, bytes, at_s }.
export function showCurrentFile(payload) {
  const info = document.getElementById("current-info");
  const wrap = document.getElementById("current-image-wrap");
  info.innerHTML =
    `<strong>De :</strong> ${escapeHtml(payload.callsign || "?")} · ` +
    `<strong>Nom :</strong> ${escapeHtml(payload.filename)} · ` +
    `<strong>Taille :</strong> ${formatBytes(payload.bytes)} · ` +
    `<strong>Es/N0 :</strong> <span id="current-snr">—</span> · ` +
    `<code>${escapeHtml(payload.path)}</code>`;
  fileTag = payload.session_id & 0xffff;
  renderFileSnr();
  unmountPanorama();
  wrap.innerHTML = "";
  if (isImageFilename(payload.path)) {
    const src = convertFileSrc(payload.path);
    const img = document.createElement("img");
    img.src = src;
    img.alt = payload.filename;
    img.dataset.src = src;
    img.addEventListener("dblclick", () => openImage(payload.path, payload.filename));
    wrap.appendChild(img);
    // A 2:1 photo is a 360-degree one: turn the panel into a live view.
    showPanorama(wrap, img, payload.path, payload.filename);
  }
}

async function showPanorama(wrap, img, path, filename) {
  if (!(await mountPanorama(wrap, path)) || !img.isConnected) return;
  img.remove();
  const badge = document.createElement("button");
  badge.type = "button";
  badge.className = "pano-badge";
  badge.textContent = t("pano.badge");
  badge.title = t("pano.fullscreen");
  badge.addEventListener("click", () => openImage(path, filename));
  wrap.appendChild(badge);
  const info = document.getElementById("current-info");
  if (info) info.insertAdjacentHTML("beforeend", ` · <strong>${escapeHtml(t("pano.badge"))}</strong>`);
}

export async function revealReceivedFile(savedPath) {
  if (!savedPath) return;
  try {
    const opener = window.__TAURI__ && window.__TAURI__.opener;
    if (opener && typeof opener.revealItemInDir === "function") {
      await opener.revealItemInDir(savedPath);
    } else if (window.__TAURI__ && window.__TAURI__.core) {
      // Fallback through direct invoke if the plugin's global surface is
      // not exposed by withGlobalTauri on this Tauri version.
      await invoke("plugin:opener|reveal_item_in_dir", {
        path: savedPath,
      });
    }
  } catch (err) {
    console.error("revealItemInDir", err);
  }
}

export function refreshRxDeviceLabel() {
  const label = document.getElementById("rx-device-label");
  const select = document.getElementById("rx-device-select");
  if (!label || !select) return;
  const opt = select.options[select.selectedIndex];
  label.textContent = opt && opt.value ? opt.textContent : "— aucune carte RX";
}

export function refreshStartButtonFromRx() {
  const select = document.getElementById("rx-device-select");
  const btn = document.getElementById("btn-start");
  if (!select || !btn) return;
  const opt = select.options[select.selectedIndex];
  const ok = !!(opt && opt.value && opt.dataset.supports48k === "1");
  // Don't touch btn-start if capture is running (disabled via startCapture).
  if (!document.getElementById("btn-stop").disabled) return;
  btn.disabled = !ok;
}

export let rawRecordingActive = false;

export function setRawButtonState(recording) {
  rawRecordingActive = recording;
  const btn = document.getElementById("btn-raw");
  if (recording) {
    btn.classList.add("recording");
    btn.textContent = t("status.stop_capture_btn");
  } else {
    btn.classList.remove("recording");
    btn.textContent = t("rx.raw");
  }
}

export async function refreshRawRecordingState() {
  try {
    const active = await invoke("is_raw_recording");
    setRawButtonState(!!active);
  } catch (err) {
    console.error("is_raw_recording", err);
  }
}

export async function toggleRawRecording() {
  try {
    if (rawRecordingActive) {
      const info = await invoke("stop_raw_recording");
      setRawButtonState(false);
      logEvent("raw_recording_stopped", info);
      maybeOfferCaptureSubmit(info);
    } else {
      const path = await invoke("start_raw_recording");
      setRawButtonState(true);
      logEvent("raw_recording_started", { path });
    }
  } catch (err) {
    logEvent("raw_recording_error", { message: String(err) });
  }
}

export let pendingCapture = null;

export function maybeOfferCaptureSubmit(captureInfo) {
  const url = (currentSettings.collector_url || "").trim();
  const panel = document.getElementById("capture-submit-prompt");
  if (!panel) return;
  if (!url) {
    panel.hidden = true;
    pendingCapture = null;
    return;
  }
  pendingCapture = captureInfo;
  panel.hidden = false;
  panel.classList.remove("busy", "success", "error");
  const meta = document.getElementById("csp-meta");
  if (meta) {
    const sizeMb = (captureInfo.samples * 4 / (1024 * 1024)).toFixed(1);
    meta.textContent = `${captureInfo.duration_sec.toFixed(1)} s · ~${sizeMb} MB · ${captureInfo.path}`;
  }
  const status = document.getElementById("csp-status");
  if (status) status.textContent = t("status.ready_to_submit", { url });
  const submit = document.getElementById("csp-submit");
  const dismiss = document.getElementById("csp-dismiss");
  if (submit) submit.disabled = false;
  if (dismiss) dismiss.disabled = false;
  const notes = document.getElementById("csp-notes");
  if (notes) notes.value = "";
}

export async function submitPendingCapture() {
  if (!pendingCapture) return;
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  if (!(currentSettings.relay || "").trim()) {
    const st = document.getElementById("csp-status");
    if (st) st.textContent = t("rx.relay_required");
    return;
  }
  const panel = document.getElementById("capture-submit-prompt");
  const status = document.getElementById("csp-status");
  const submit = document.getElementById("csp-submit");
  const dismiss = document.getElementById("csp-dismiss");
  const notesEl = document.getElementById("csp-notes");
  const notes = (notesEl && notesEl.value || "").trim() || null;
  if (panel) panel.classList.add("busy");
  if (submit) submit.disabled = true;
  if (dismiss) dismiss.disabled = true;
  if (status) status.textContent = t("status.submitting");
  try {
    const result = await invoke("submit_capture", {
      args: {
        wav_path: pendingCapture.path,
        callsign: currentSettings.callsign || "",
        collector_url: (currentSettings.collector_url || "").trim(),
        profile: currentProfile || null,
        relay: (currentSettings.relay || "").trim(),
        rx_rig: (currentSettings.rx_rig || "").trim() || null,
        notes,
        event_log_json: JSON.stringify(eventLogBuffer),
      },
    });
    panel.classList.remove("busy");
    panel.classList.add("success");
    const base = (currentSettings.collector_url || "").replace(/\/+$/, "");
    const fullUrl = base + (result.url || "");
    if (status) {
      status.innerHTML = t("status.send_collector_done", { url: escapeHtml(fullUrl), folder: escapeHtml(result.folder) })
        + `(${(result.bytes_uploaded / (1024 * 1024)).toFixed(1)} MB)`;
    }
    if (dismiss) {
      dismiss.disabled = false;
      dismiss.textContent = t("status.close");
    }
    logEvent("capture_submit_ok", { folder: result.folder, bytes: result.bytes_uploaded });
    pendingCapture = null;
  } catch (err) {
    panel.classList.remove("busy");
    panel.classList.add("error");
    if (status) status.textContent = t("status.error_prefix", { err });
    if (submit) submit.disabled = false;
    if (dismiss) dismiss.disabled = false;
    logEvent("capture_submit_error", { message: String(err) });
  }
}

export function dismissCapturePrompt() {
  const panel = document.getElementById("capture-submit-prompt");
  if (panel) {
    panel.hidden = true;
    panel.classList.remove("busy", "success", "error");
  }
  const dismiss = document.getElementById("csp-dismiss");
  if (dismiss) dismiss.textContent = t("rx.dismiss");
  pendingCapture = null;
}

export function updateLevel(rms, peak) {
  const fill = document.getElementById("level-fill");
  const text = document.getElementById("level-text");
  const db = rms > 1e-6 ? 20 * Math.log10(rms) : -120;
  const pct = Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
  fill.style.width = `${pct}%`;
  const dbStr = db.toFixed(1).padStart(6, " ");
  const peakStr = peak.toFixed(2).padStart(4, " ");
  text.textContent = `${dbStr} dB · peak ${peakStr}`;
}

// ── Realtime chip, from the worker's Stats (cpu_duty = wall time of a
// window over its hop) and Backlog (audio lost, never silent).
export const RX_RT_DROP_HOLD_MS = 6000;
let lastStats = null;
let lastBacklogMs = 0;
let backlogTotalMs = 0;

export function refreshRxRealtimeChip() {
  const chip = document.getElementById("rt-chip");
  if (!chip) return;
  chip.classList.remove("rt-off", "rt-ok", "rt-warn", "rt-err");
  if (!lastStats) {
    chip.classList.add("rt-off");
    chip.title = t("rt.inactive");
    return;
  }
  const recentDrop = (Date.now() - lastBacklogMs) < RX_RT_DROP_HOLD_MS;
  const duty = lastStats.cpu_duty;
  const state = recentDrop || duty > 1.0 ? "err" : duty > 0.7 ? "warn" : "ok";
  chip.classList.add(`rt-${state}`);
  chip.title = [
    t("rt.active", { state: state.toUpperCase() }),
    t("rt.duty", { pct: (duty * 100).toFixed(0) }),
    t("rt.window", { win: lastStats.window_s.toFixed(1), hop: lastStats.hop_s.toFixed(1) }),
    t("rt.dropped_ms", { ms: backlogTotalMs.toFixed(0) }),
  ].join("\n");
}

export function noteRxStats(p) {
  lastStats = p;
  refreshRxRealtimeChip();
  renderRxMetrics();
}

// ── Metrics of the current transmission (top bar): Es/N0 of the last
// codeword, its mean over the transmission and the codewords decoded. They
// stay after the transmission ends, for the debrief, and are cleared when
// the next one starts (first CW / META).
let txMetrics = { cw: 0, snrLast: null, snrSum: 0, snrN: 0 };
// Latest worker `Scope` payload (constellation and phase plots).
let lastScope = null;

function startTransmission() {
  txMetrics = { cw: 0, snrLast: null, snrSum: 0, snrN: 0 };
  renderRxMetrics();
  lastScope = null;
  drawConstellation();
  drawPhaseScope();
}

const fmtDb = (v) => (Number.isFinite(v) ? `${v.toFixed(1)} dB` : "—");
const snrMean = () => (txMetrics.snrN > 0 ? txMetrics.snrSum / txMetrics.snrN : null);

function renderRxMetrics() {
  renderFileSnr();
  const mini = document.getElementById("v2-progress-text");
  if (!mini) return;
  const ppm = lastStats && Number.isFinite(lastStats.ppm) ? `${lastStats.ppm.toFixed(1)} ppm` : "—";
  mini.textContent = t("topbar.rx_metrics", {
    last: fmtDb(txMetrics.snrLast),
    mean: fmtDb(snrMean()),
    ppm,
    cw: txMetrics.cw,
  });
}

// Es/N0 of the received file: mean over its transmission, last CW and
// CW count; frozen once another session takes over the RX tab.
function renderFileSnr() {
  const el = document.getElementById("current-snr");
  if (!el || fileTag === null || fileTag !== shownTag || txMetrics.snrN === 0) return;
  el.textContent = t("rx.file_snr", {
    mean: fmtDb(snrMean()),
    last: fmtDb(txMetrics.snrLast),
    cw: txMetrics.cw,
  });
}

// ── Signal hold. A detection (possibly a false one on noise) shows the
// profile; the first CW or META after it starts a new transmission. With no
// CW / META for SIGNAL_HOLD_SF superframes of that profile plus
// SIGNAL_HOLD_MARGIN_S, the signal is considered gone: back to idle.
const SIGNAL_HOLD_SF = 2;
const SIGNAL_HOLD_MARGIN_S = 2;
let signalTimer = null;
// A detection not yet confirmed by a CW / META.
let pendingTransmission = false;

function signalHoldMs() {
  const sfs = modemProfiles.map((p) => p.superframe_s);
  const own = modemProfiles.find((p) => p.name === currentProfile);
  const sf = own ? own.superframe_s : Math.max(0, ...sfs);
  return (SIGNAL_HOLD_SF * sf + SIGNAL_HOLD_MARGIN_S) * 1000;
}

function stopSignalHold() {
  if (signalTimer !== null) clearTimeout(signalTimer);
  signalTimer = null;
}

function armSignalHold() {
  stopSignalHold();
  signalTimer = setTimeout(onSignalLost, signalHoldMs());
}

function onSignalLost() {
  signalTimer = null;
  setRxState("idle");
  pendingTransmission = false;
}

// A CW or META of the transmission: confirms a detection, re-arms the hold
// (and shows the signal again if the hold had run out during a fade).
function noteActivity() {
  if (pendingTransmission) {
    pendingTransmission = false;
    startTransmission();
  }
  if (signalTimer === null) setRxState("signal", currentProfile);
  armSignalHold();
}

// A superframe of `profile` appeared after silence.
export function noteSignalDetected(profile) {
  setRxState("signal", profile);
  pendingTransmission = true;
  armSignalHold();
}

// End of the transmission shown on the RX tab: its metrics stay until the
// next transmission.
export function noteBurstEnd(p) {
  if (p.session !== shownTag) return;
  stopSignalHold();
  pendingTransmission = false;
  setRxState("idle");
}

export function noteRxBacklog(p) {
  lastBacklogMs = Date.now();
  backlogTotalMs += p.dropped_ms || 0;
  refreshRxRealtimeChip();
}

export function noteRxRealtimeReset() {
  lastStats = null;
  stopSignalHold();
  pendingTransmission = false;
  lastBacklogMs = 0;
  backlogTotalMs = 0;
  refreshRxRealtimeChip();
  setRxState("idle");
}

// ── State chip: "veille" until a superframe is seen, then the profile
// until the burst ends.
// Last profile seen on the air (sent with a capture submission).
let currentProfile = null;

export function setRxState(state, profile) {
  if (profile) currentProfile = profile;
  const chip = document.getElementById("v2-state-chip");
  if (!chip) return;
  chip.className = `state-chip state-${state === "idle" ? "idle" : "streaming"}`;
  chip.textContent = state === "idle" ? t("rx.state_idle") : t("rx.state_signal", { profile: profile || "?" });
}

// ── Progress bitmap: one slot per source ESI (0..K-1). ESIs above K
// (repair, continuation bursts) fill the remaining holes: RaptorQ needs K
// symbols, not these exact ones. Blocks beyond K (surplus, also after the
// file is decoded) get extra slots of their own colour.
export let lastProgress = { bitmap: null, expected: 0, converged: 0 };

// TX half-duplex repaints the bitmap; ESM bindings are read-only in tx.js.
export function setProgressBitmap(p) {
  lastProgress = p;
}

// Session shown on the RX tab (16-bit CTRL tag) and its ESIs.
let shownTag = null;
let shownEsis = new Set();
let shownK = 0;

export function resetRxVisuals() {
  shownTag = null;
  shownEsis = new Set();
  shownK = 0;
  lastProgress = { bitmap: null, expected: 0, converged: 0 };
  hideFountainStatus();
  drawProgressBlocks();
}

function rebuildBitmap() {
  const k = shownK;
  const bitmap = new Uint8Array(Math.ceil(k / 8));
  for (const esi of shownEsis) {
    if (esi < k) bitmap[esi >> 3] |= 1 << (esi & 7);
  }
  lastProgress = { bitmap, expected: k, converged: shownEsis.size };
  drawProgressBlocks();
}

// A new session takes over the RX tab when its tag differs; it starts a
// new transmission.
function followSession(tag) {
  if (shownTag === tag) return;
  resetRxVisuals();
  startTransmission();
  shownTag = tag;
}

export function noteCwDecoded(p) {
  followSession(p.session);
  noteActivity();
  shownEsis.add(p.esi);
  txMetrics.cw++;
  if (Number.isFinite(p.snr_db)) {
    txMetrics.snrLast = p.snr_db;
    txMetrics.snrSum += p.snr_db;
    txMetrics.snrN++;
  }
  renderRxMetrics();
  if (shownK > 0) rebuildBitmap();
}

// A session met again (session store on disk): the blocks received before
// fill the grid at once.
export function noteSessionRestored(p) {
  followSession(p.session);
  for (const esi of p.esis) shownEsis.add(esi);
  if (shownK > 0) rebuildBitmap();
}

export function noteMetaRecovered(p) {
  const tag = p.session_id & 0xffff;
  followSession(tag);
  noteActivity();
  shownK = p.k;
  rebuildBitmap();
  updateFountainStatus({ sessionId: p.session_id, needed: p.k });
}

export function noteProgress(p) {
  if (p.session !== shownTag) return;
  if (p.k != null) shownK = p.k;
  updateFountainStatus({ received: p.unique_esi, needed: p.k });
}

export function noteFileComplete(p) {
  if ((p.session_id & 0xffff) === shownTag) {
    updateFountainStatus({ sessionId: p.session_id, decoded: true });
  }
}

export function hideFountainStatus() {
  fountainState = { sessionId: null, received: 0, needed: 0, decoded: false };
  const el = document.getElementById("rx-fountain-status");
  if (el) el.hidden = true;
}

export let fountainState = { sessionId: null, received: 0, needed: 0, decoded: false };

export function updateFountainStatus(partial) {
  // null/undefined fields keep the previous value.
  const next = { ...fountainState };
  for (const [k, v] of Object.entries(partial)) {
    if (v !== null && v !== undefined) next[k] = v;
  }
  fountainState = next;
  const el = document.getElementById("rx-fountain-status");
  const counter = document.getElementById("rx-fountain-counter");
  const pct = document.getElementById("rx-fountain-pct");
  const sess = document.getElementById("rx-fountain-session");
  if (!el || !counter || !pct || !sess) return;
  el.hidden = false;
  const k = next.needed || 0;
  const r = next.received || 0;
  const missing = Math.max(0, k - r);
  const missingTail = next.decoded
    ? k > 0 && r > k
      ? t("fountain.surplus_n", { n: r - k })
      : ""
    : k === 0
    ? ""
    : missing > 0
    ? t("fountain.missing_n", { n: missing })
    : t("fountain.missing_zero");
  counter.textContent = t("fountain.received_blocks", { r, k: k || "?", tail: missingTail });
  const pctVal = k > 0 ? Math.min(100, Math.round((r * 100) / k)) : 0;
  pct.textContent = next.decoded ? t("fountain.decoded_ok") : `${pctVal} %`;
  if (next.sessionId != null) {
    sess.textContent = t("fountain.session", { id: (next.sessionId >>> 0).toString(16).padStart(8, "0") });
  }
  el.dataset.decoded = next.decoded ? "true" : "false";
}

export function redrawAll() {
  drawProgressBlocks();
  drawConstellation();
  drawPhaseScope();
}

// ── Scope: equalised DATA symbols and phase estimate of the latest decoded
// SF (worker `Scope` event); `lastScope` is declared with the metrics.

export function noteScope(p) {
  lastScope = p;
  drawConstellation();
  drawPhaseScope();
}

// Match the canvas pixel size to its CSS size; returns the device ratio.
export function fitCanvas(canvas) {
  const rect = canvas.getBoundingClientRect();
  const dpr = window.devicePixelRatio || 1;
  const w = Math.round(rect.width * dpr);
  const h = Math.round(rect.height * dpr);
  if (w > 0 && h > 0 && (canvas.width !== w || canvas.height !== h)) {
    canvas.width = w;
    canvas.height = h;
  }
  return dpr;
}

export function drawConstellation() {
  const canvas = document.getElementById("constellation-canvas");
  if (!canvas) return;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const dpr = fitCanvas(canvas);
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  ctx.strokeStyle = "#2a2a2a";
  ctx.lineWidth = 1;
  for (let i = 1; i < 4; i++) {
    ctx.beginPath();
    ctx.moveTo((i * w) / 4, 0);
    ctx.lineTo((i * w) / 4, h);
    ctx.moveTo(0, (i * h) / 4);
    ctx.lineTo(w, (i * h) / 4);
    ctx.stroke();
  }
  ctx.strokeStyle = "#4a4a4a";
  ctx.beginPath();
  ctx.moveTo(w / 2, 0);
  ctx.lineTo(w / 2, h);
  ctx.moveTo(0, h / 2);
  ctx.lineTo(w, h / 2);
  ctx.stroke();
  const pts = lastScope ? lastScope.symbols : [];
  if (!pts.length) return;
  // Scale on the outer ring: 98th percentile of |y|, 25 % margin.
  const mags = pts.map((p) => Math.hypot(p[0], p[1])).sort((a, b) => a - b);
  const rMax = Math.max(1.2, 1.25 * mags[Math.floor(0.98 * (mags.length - 1))]);
  const scale = Math.min(w, h) / 2 / rMax;
  ctx.fillStyle = "rgba(129, 212, 250, 0.85)";
  const r = 1.6 * dpr;
  for (const p of pts) {
    ctx.beginPath();
    ctx.arc(w / 2 + p[0] * scale, h / 2 - p[1] * scale, r, 0, 2 * Math.PI);
    ctx.fill();
  }
  ctx.fillStyle = "#888";
  ctx.font = `${10 * dpr}px monospace`;
  ctx.textAlign = "left";
  ctx.textBaseline = "top";
  ctx.fillText(lastScope.profile, 4 * dpr, 4 * dpr);
}

// Phase estimator of the SF: pilot-group observations (dots) and the
// Kalman-RTS track (line), both minus the track's straight-line fit (the
// residual CFO, shown in Hz), in mrad against the symbol index.
export function drawPhaseScope() {
  const canvas = document.getElementById("pilot-phase-canvas");
  if (!canvas) return;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const dpr = fitCanvas(canvas);
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  const sc = lastScope;
  const n = sc ? sc.phase_t.length : 0;
  if (n < 2) {
    ctx.fillStyle = "#888";
    ctx.font = `bold ${12 * dpr}px monospace`;
    ctx.textAlign = "left";
    ctx.textBaseline = "top";
    ctx.fillText(t("rx.phase_waiting"), 8 * dpr, 8 * dpr);
    return;
  }
  // Least-squares line through the smoothed track.
  const ts = sc.phase_t;
  const tm = ts.reduce((a, v) => a + v, 0) / n;
  const pm = sc.phase_smooth.reduce((a, v) => a + v, 0) / n;
  let num = 0;
  let den = 0;
  for (let i = 0; i < n; i++) {
    num += (ts[i] - tm) * (sc.phase_smooth[i] - pm);
    den += (ts[i] - tm) ** 2;
  }
  const slope = den > 0 ? num / den : 0; // rad / symbol
  const line = (i) => pm + slope * (ts[i] - tm);
  const smooth = sc.phase_smooth.map((v, i) => (v - line(i)) * 1000);
  const obs = sc.phase_obs.map((v, i) => (v - line(i)) * 1000);
  // Y range over both series, at least +-50 mrad.
  let ymin = Math.min(...smooth, ...obs);
  let ymax = Math.max(...smooth, ...obs);
  const half = Math.max(50, ((ymax - ymin) / 2) * 1.15);
  const mid = (ymax + ymin) / 2;
  ymin = mid - half;
  ymax = mid + half;
  const gutter = 52 * dpr;
  const plotW = w - gutter;
  const x = (tv) => gutter + ((tv - ts[0]) / Math.max(1e-9, ts[n - 1] - ts[0])) * plotW;
  const y = (v) => h - ((v - ymin) / (ymax - ymin)) * h;
  // Grid and mrad labels.
  ctx.strokeStyle = "#2a2a2a";
  ctx.fillStyle = "#aaa";
  ctx.lineWidth = 1 * dpr;
  ctx.font = `${10 * dpr}px monospace`;
  ctx.textAlign = "right";
  ctx.textBaseline = "middle";
  for (let i = 0; i <= 4; i++) {
    const v = ymin + (i / 4) * (ymax - ymin);
    const yy = y(v);
    ctx.beginPath();
    ctx.moveTo(gutter, yy);
    ctx.lineTo(w, yy);
    ctx.stroke();
    ctx.fillText(Math.abs(v) < 10 ? v.toFixed(1) : v.toFixed(0), gutter - 4 * dpr, Math.min(h - 6 * dpr, Math.max(6 * dpr, yy)));
  }
  ctx.save();
  ctx.translate(10 * dpr, h / 2);
  ctx.rotate(-Math.PI / 2);
  ctx.textAlign = "center";
  ctx.fillStyle = "#888";
  ctx.fillText(t("rx.phase_axis"), 0, 0);
  ctx.restore();
  // Observations, then the smoothed track over them.
  ctx.fillStyle = "rgba(255, 183, 77, 0.8)";
  for (let i = 0; i < n; i++) {
    ctx.beginPath();
    ctx.arc(x(ts[i]), y(obs[i]), 1.8 * dpr, 0, 2 * Math.PI);
    ctx.fill();
  }
  ctx.strokeStyle = "rgba(129, 212, 250, 0.95)";
  ctx.lineWidth = 2 * dpr;
  ctx.beginPath();
  for (let i = 0; i < n; i++) {
    if (i === 0) ctx.moveTo(x(ts[i]), y(smooth[i]));
    else ctx.lineTo(x(ts[i]), y(smooth[i]));
  }
  ctx.stroke();
  // Legend: CFO and rate of the SF carrier, and the residual CFO left in
  // the track (Hz = rad/symbol * Rs / 2 pi).
  const prof = modemProfiles.find((p) => p.name === sc.profile);
  const residual = prof ? ((slope * prof.symbol_rate) / (2 * Math.PI)).toFixed(2) : "?";
  const cfo = Number.isFinite(sc.cfo_hz) ? sc.cfo_hz.toFixed(2) : "?";
  const drift = Number.isFinite(sc.drift_hz_per_s) ? sc.drift_hz_per_s.toFixed(2) : "?";
  ctx.fillStyle = "#888";
  ctx.textAlign = "left";
  ctx.textBaseline = "top";
  ctx.fillText(`${sc.profile} · ${t("rx.phase_legend", { cfo, drift, residual })}`, gutter + 6 * dpr, 4 * dpr);
}

export function drawProgressBlocks() {
  const canvas = document.getElementById("progress-blocks");
  if (!canvas) return;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  // Match canvas pixel size to CSS size for crisp lines.
  const rect = canvas.getBoundingClientRect();
  const dpr = window.devicePixelRatio || 1;
  if (
    canvas.width !== Math.round(rect.width * dpr) ||
    canvas.height !== Math.round(rect.height * dpr)
  ) {
    canvas.width = Math.round(rect.width * dpr);
    canvas.height = Math.round(rect.height * dpr);
  }
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  const { bitmap, expected, converged } = lastProgress;
  if (!expected || expected <= 0) {
    ctx.fillStyle = "#3a1a1a";
    ctx.fillRect(0, 0, w, h);
    return;
  }
  // "Fountain fill" strategy: the RaptorQ code doesn't need to recover
  // the missing ESIs exactly - K total blocks is enough. So we display
  // the actual bitmap (ESI positions effectively received), then we
  // "plug the holes" as soon as `converged` exceeds the number of bits
  // set in [0..expected): ESIs > expected (coming from More or repair)
  // are not lost, they repaint the first red hole.
  const extra = Math.max(0, (converged || 0) - expected);
  const bw = w / (expected + extra);
  const slotConverged = new Array(expected).fill(false);
  let filled = 0;
  if (bitmap) {
    for (let i = 0; i < expected; i++) {
      const byte = bitmap[i >> 3] || 0;
      if (((byte >> (i & 7)) & 1) !== 0) {
        slotConverged[i] = true;
        filled++;
      }
    }
  }
  // Surplus = blocks received beyond what the local bitmap can show.
  // Fills the holes from left to right.
  let surplus = Math.max(0, (converged || 0) - filled);
  if (surplus > 0) {
    for (let i = 0; i < expected && surplus > 0; i++) {
      if (!slotConverged[i]) {
        slotConverged[i] = true;
        surplus--;
      }
    }
  }
  for (let i = 0; i < expected + extra; i++) {
    ctx.fillStyle = i >= expected ? "#42a5f5" : slotConverged[i] ? "#9ccc65" : "#c62828";
    ctx.fillRect(Math.floor(i * bw), 0, Math.max(1, Math.ceil(bw) - 1), h);
  }
}

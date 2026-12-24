// RX tab, right half of the bottom strip: spectrum of the audio the decoder
// hears, with the place of each searched mode (one band per symbol rate)
// as coloured zones, and the RIT / XIT of an SDR station on its left.

import { invoke } from "../lib/ipc.js";
import { t } from "../i18n.js";
import { currentSettings } from "../lib/state.js";
import { getSelectedBackendId, rxIsRunning } from "../lib/dom.js";
import { ensureBackendConfig } from "../lib/sdr.js";
import { emit, on } from "../lib/bus.js";
import { fitCanvas } from "./rx.js";
import { invokeRadio } from "./radio.js";

/// RIT / XIT range, Hz.
const OFFSET_MAX_HZ = 3000;
/// Smoothing of the power per bin, per frame (10 frames/s): about 0.5 s.
const SMOOTH = 0.2;
/// Smoothing of the level window, per frame: about 2 s.
const WINDOW_SMOOTH = 0.05;
/// Shown dB span above the noise floor: at least (weak signals stand out),
/// at most (a strong one does not flatten the noise).
const SPAN_MIN_DB = 20;
const SPAN_MAX_DB = 50;
/// Mode bands are read again at most this often (ms).
const BANDS_REFRESH_MS = 3000;

const BAND_COLOURS = [
  "rgba(129, 212, 250, 0.18)",
  "rgba(165, 214, 167, 0.18)",
  "rgba(255, 204, 128, 0.18)",
  "rgba(206, 147, 216, 0.18)",
  "rgba(239, 154, 154, 0.18)",
  "rgba(255, 245, 157, 0.18)",
];

const state = {
  power: null, // smoothed linear power per bin
  hzPerBin: 0,
  floorDb: null,
  topDb: null,
  bands: [],
  audioTopHz: null, // top of the SDR receiver's SSB filter, null otherwise
  bandsAt: 0,
  txMode: null, // profile on the air (tx_plan), null when not transmitting
};

/// Backend id of the TX device when it is an SDR that transmits (Pluto).
function txSdrBackend() {
  const b = getSelectedBackendId("tx-device-select");
  return b === "pluto" ? b : null;
}

function clampHz(v) {
  const n = Math.round(Number(v));
  return Number.isFinite(n) ? Math.max(-OFFSET_MAX_HZ, Math.min(OFFSET_MAX_HZ, n)) : 0;
}

/// Show the RIT box for an SDR receiver, the XIT box for an SDR
/// transmitter, with their saved values.
export function refreshRxOffsets() {
  const rxBackend = getSelectedBackendId("rx-device-select");
  const txBackend = txSdrBackend();
  const rit = document.getElementById("rx-rit");
  const xit = document.getElementById("rx-xit");
  const ritWrap = document.getElementById("rx-rit-wrap");
  const xitWrap = document.getElementById("rx-xit-wrap");
  if (ritWrap) ritWrap.hidden = !rxBackend;
  if (xitWrap) xitWrap.hidden = !txBackend;
  if (rit && rxBackend) rit.value = String(clampHz(ensureBackendConfig(rxBackend).rit_hz || 0));
  if (xit && txBackend) {
    const hz = clampHz(ensureBackendConfig(txBackend).xit_hz || 0);
    xit.value = String(hz);
    // The XIT in force is the one shown.
    invoke("set_xit", { hz }).catch((err) => console.warn("[rx] set_xit", err));
  }
  state.bandsAt = 0;
}

export function setupRxAudio() {
  document.getElementById("rx-rit")?.addEventListener("input", (e) => {
    const backend = getSelectedBackendId("rx-device-select");
    if (!backend) return;
    const hz = clampHz(e.target.value);
    ensureBackendConfig(backend).rit_hz = hz;
    invokeRadio("set_rit", { hz });
    emit("settings:persist");
  });
  document.getElementById("rx-xit")?.addEventListener("input", (e) => {
    const backend = txSdrBackend();
    if (!backend) return;
    const hz = clampHz(e.target.value);
    ensureBackendConfig(backend).xit_hz = hz;
    invoke("set_xit", { hz }).catch((err) => console.warn("[rx] set_xit", err));
    emit("settings:persist");
  });
  document.getElementById("tx-device-select")?.addEventListener("change", refreshRxOffsets);
  on("rx-device:changed", refreshRxOffsets);
  on("family:changed", refreshRxOffsets);
  refreshRxOffsets();
}

/// The profile on the air (`tx_plan`), or null once the TX is over.
export function noteTxMode(mode) {
  state.txMode = mode || null;
}

async function refreshBands() {
  const now = Date.now();
  if (now - state.bandsAt < BANDS_REFRESH_MS) return;
  state.bandsAt = now;
  try {
    const view = await invoke("rx_mode_bands");
    state.bands = view.bands;
    state.audioTopHz = view.audio_top_hz ?? null;
  } catch (err) {
    console.warn("[rx] rx_mode_bands", err);
  }
}

/// One `rx_audio_spectrum` frame: smooth it and draw.
export function noteRxAudioSpectrum(frame) {
  const db = frame.bins_db || [];
  if (!state.power || state.power.length !== db.length) {
    state.power = db.map((v) => 10 ** (v / 10));
  } else {
    for (let i = 0; i < db.length; i++) {
      state.power[i] += SMOOTH * (10 ** (db[i] / 10) - state.power[i]);
    }
  }
  state.hzPerBin = frame.hz_per_bin;
  refreshBands();
  drawRxAudio();
}

/// Bands drawn: every searched mode, or only the one on the air while the
/// station receives during its own transmission.
function shownBands() {
  const duplex = !!currentSettings.full_duplex_enabled && rxIsRunning() && state.txMode;
  if (!duplex) return state.bands;
  return state.bands.filter((b) => b.profiles.includes(state.txMode));
}

/// Shown span (Hz): the bands with a margin, at least 3 kHz, and the whole
/// filter of an SDR receiver in SSB (the searched range goes up to it).
function spanHz(maxHz) {
  const top = Math.max(3000, state.audioTopHz ?? 0, ...state.bands.map((b) => b.hi_hz + 300));
  return Math.min(maxHz, Math.ceil(top / 500) * 500);
}

export function drawRxAudio() {
  const canvas = document.getElementById("rx-audio-canvas");
  if (!canvas) return;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const dpr = fitCanvas(canvas);
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  const p = state.power;
  if (!p || !p.length || !state.hzPerBin) {
    ctx.fillStyle = "#888";
    ctx.font = `bold ${12 * dpr}px monospace`;
    ctx.textAlign = "left";
    ctx.textBaseline = "top";
    ctx.fillText(t("rx.audio_waiting"), 8 * dpr, 8 * dpr);
    return;
  }
  const span = spanHz(p.length * state.hzPerBin);
  const n = Math.min(p.length, Math.floor(span / state.hzPerBin));
  const db = Array.from(p.slice(0, n), (v) => 10 * Math.log10(Math.max(v, 1e-14)));
  // Level window: the noise floor (20th percentile) near the bottom, the
  // span between SPAN_MIN_DB and SPAN_MAX_DB, both moving slowly.
  const sorted = db.slice(1).sort((a, b) => a - b);
  const floor = sorted[Math.floor(sorted.length * 0.2)] ?? -100;
  const peak = sorted[sorted.length - 1] ?? floor;
  const top = floor + Math.max(SPAN_MIN_DB, Math.min(SPAN_MAX_DB, peak - floor + 3));
  state.floorDb = state.floorDb == null ? floor : state.floorDb + WINDOW_SMOOTH * (floor - state.floorDb);
  state.topDb = state.topDb == null ? top : state.topDb + WINDOW_SMOOTH * (top - state.topDb);
  const lo = state.floorDb - 0.1 * (state.topDb - state.floorDb);
  const range = Math.max(1, state.topDb - lo);
  const x = (hz) => (hz / span) * w;
  const y = (v) => h - Math.max(0, Math.min(1, (v - lo) / range)) * h;

  // Mode bands, then the kHz grid, then the spectrum over them.
  ctx.font = `${10 * dpr}px monospace`;
  ctx.textBaseline = "top";
  ctx.textAlign = "left";
  // Labels at the left edge of their band, each on the first row where it
  // clears the labels already there (nested bands share their centre).
  const rowEnds = [];
  shownBands().forEach((b, i) => {
    const x0 = x(Math.max(0, b.lo_hz));
    const x1 = x(Math.min(span, b.hi_hz));
    if (x1 <= x0) return;
    ctx.fillStyle = BAND_COLOURS[i % BAND_COLOURS.length];
    ctx.fillRect(x0, 0, x1 - x0, h);
    const tw = ctx.measureText(b.label).width;
    const xs = Math.max(0, Math.min(w - tw, x0 + 2 * dpr));
    let row = rowEnds.findIndex((end) => end + 6 * dpr <= xs);
    if (row < 0) {
      row = rowEnds.length;
      rowEnds.push(0);
    }
    rowEnds[row] = xs + tw;
    ctx.fillStyle = BAND_COLOURS[i % BAND_COLOURS.length].replace("0.18", "0.9");
    ctx.fillText(b.label, xs, 2 * dpr + row * 11 * dpr);
  });
  ctx.textAlign = "center";
  ctx.strokeStyle = "#2a2a2a";
  ctx.fillStyle = "#777";
  ctx.lineWidth = 1 * dpr;
  ctx.textBaseline = "bottom";
  for (let k = 1000; k < span; k += 1000) {
    ctx.beginPath();
    ctx.moveTo(x(k), 0);
    ctx.lineTo(x(k), h);
    ctx.stroke();
    ctx.fillText(`${k / 1000}k`, x(k), h - 1 * dpr);
  }
  ctx.strokeStyle = "rgba(41, 182, 246, 0.95)";
  ctx.lineWidth = 1.5 * dpr;
  ctx.beginPath();
  for (let i = 0; i < n; i++) {
    const xx = x(i * state.hzPerBin);
    if (i === 0) ctx.moveTo(xx, y(db[i]));
    else ctx.lineTo(xx, y(db[i]));
  }
  ctx.stroke();
}

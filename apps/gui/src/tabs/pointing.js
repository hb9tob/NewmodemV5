// Dish pointing — full-screen SNR of the QO-100 lower beacon (radio_pointing),
// black on white to be read in the sun, with an optional tone that rises with
// it on the monitor output. Needs the beacon lock: QO-100 with an SDR receiver
// behind an LNB, RX running.
import { invoke, getCurrentWindow } from "../lib/ipc.js";
import { on } from "../lib/bus.js";
import { showToast } from "../lib/dom.js";
import { t } from "../i18n.js";
import { radioState } from "./radio.js";
import { setWindowFullscreen } from "../lib/lightbox.js";

const SNR_MIN_DB = -12; // span of the bar, as the tone (sdr-dsp pointing.rs)
const SNR_MAX_DB = 28;
const STALE_MS = 1500; // no level for that long: the receiver is moving or stopped

const pointing = {
  open: false,
  running: false, // RX running
  tone: false,
  snrDb: null,
  bestDb: null,
  staleTimer: null,
  wasFullscreen: false,
  wakeLock: null,
};

const el = (id) => document.getElementById(id);
const db = (v) => `${v < 0 ? "−" : ""}${Math.abs(v).toFixed(1)}`;

/// A level of the lower beacon: {snr_db}, null when it is not heard.
export function notePointing(level) {
  if (!pointing.open) return;
  pointing.snrDb = level.snr_db;
  if (level.snr_db !== null) {
    pointing.bestDb = Math.max(pointing.bestDb ?? level.snr_db, level.snr_db);
  }
  clearTimeout(pointing.staleTimer);
  pointing.staleTimer = setTimeout(() => {
    pointing.snrDb = null;
    render();
  }, STALE_MS);
  render();
}

/// The beacon lock changed (radio_beacon, null without one): the button is
/// there with the lock only.
export function notePointingLock() {
  el("radio-pointing").hidden = !radioState.beacon;
  if (pointing.open) render();
}

function render() {
  const { snrDb, bestDb } = pointing;
  el("pointing-snr").textContent = snrDb === null ? "– –" : db(snrDb);
  el("pointing-best").textContent = bestDb === null ? "" : t("pointing.best", { db: db(bestDb) });
  const pct = (v) => (100 * (Math.min(SNR_MAX_DB, Math.max(SNR_MIN_DB, v)) - SNR_MIN_DB))
    / (SNR_MAX_DB - SNR_MIN_DB);
  el("pointing-fill").style.width = snrDb === null ? "0" : `${pct(snrDb)}%`;
  el("pointing-mark").hidden = bestDb === null;
  if (bestDb !== null) el("pointing-mark").style.left = `${pct(bestDb)}%`;
  const locked = radioState.beacon?.state === "locked";
  let state = "pointing.searching";
  if (!pointing.running) state = "pointing.stopped";
  else if (snrDb !== null) state = locked ? "pointing.locked" : "pointing.unsure";
  el("pointing-state").textContent = t(state);
  el("pointing-tone").classList.toggle("on", pointing.tone);
  el("pointing-tone").setAttribute("aria-pressed", String(pointing.tone));
}

function send(command, on) {
  return invoke(command, { on }).catch((err) => console.warn(`[pointing] ${command}`, err));
}

async function startOnReceiver() {
  await send("set_pointing", true);
  if (pointing.tone) await send("set_pointing_tone", true);
}

/// The tone comes out of the monitor output: this select mirrors the one of
/// the Radio tab, which does the work and is saved.
function fillOutputs() {
  const monitor = el("radio-monitor-out");
  const out = el("pointing-out");
  out.replaceChildren(...[...monitor.options].map((o) => new Option(o.textContent, o.value)));
  out.value = monitor.value;
}

function chooseOutput(value) {
  const monitor = el("radio-monitor-out");
  monitor.value = value;
  monitor.dispatchEvent(new Event("change"));
  el("pointing-out").value = value;
}

function setTone(on) {
  if (on && !el("pointing-out").value) {
    const first = [...el("pointing-out").options].find((o) => o.value);
    if (!first) {
      showToast(t("pointing.no_output"));
      return;
    }
    chooseOutput(first.value);
  }
  pointing.tone = on;
  send("set_pointing_tone", on);
  render();
}

async function open() {
  if (pointing.open) return;
  Object.assign(pointing, { open: true, running: true, tone: false, snrDb: null, bestDb: null });
  fillOutputs();
  el("pointing").hidden = false;
  el("pointing").focus();
  render();
  await startOnReceiver();
  // The screen must stay on while the operator holds the dish.
  try {
    pointing.wakeLock = await navigator.wakeLock?.request("screen");
  } catch (err) {
    console.warn("[pointing] wake lock", err);
  }
  try {
    pointing.wasFullscreen = await getCurrentWindow().isFullscreen();
    if (!pointing.wasFullscreen) await setWindowFullscreen(true);
  } catch (err) {
    console.error("[pointing] fullscreen", err);
  }
  if (!pointing.open) release(); // closed meanwhile
}

function release() {
  pointing.wakeLock?.release().catch(() => {});
  pointing.wakeLock = null;
  if (!pointing.wasFullscreen) setWindowFullscreen(false);
}

function close() {
  if (!pointing.open) return;
  pointing.open = false;
  clearTimeout(pointing.staleTimer);
  el("pointing").hidden = true;
  send("set_pointing", false); // the tone ends with it
  release();
}

export function setupPointing() {
  el("radio-pointing").addEventListener("click", open);
  el("pointing-close").addEventListener("click", close);
  el("pointing-tone").addEventListener("click", () => setTone(!pointing.tone));
  el("pointing-out").addEventListener("change", (e) => {
    chooseOutput(e.target.value);
    if (!e.target.value && pointing.tone) setTone(false);
  });
  el("pointing-reset").addEventListener("click", () => {
    pointing.bestDb = pointing.snrDb;
    render();
  });
  // Before the Escape of the kiosk mode, which leaves the full screen.
  window.addEventListener("keydown", (ev) => {
    if (!pointing.open || ev.key !== "Escape") return;
    ev.stopImmediatePropagation();
    close();
  }, true);
  // A restarted receiver knows nothing of the pointing under way.
  on("capture:started", () => {
    if (!pointing.open) return;
    pointing.running = true;
    startOnReceiver();
    render();
  });
  on("capture:stopped", () => {
    pointing.running = false;
    pointing.snrDb = null;
    notePointingLock();
  });
  document.addEventListener("langchange", () => { if (pointing.open) render(); });
}

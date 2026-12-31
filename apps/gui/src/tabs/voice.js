// SSB phone row of the Radio tab (QO-100): microphone and its level,
// compressor, noise reduction of the listening, and the PTT. The button
// toggles, the space bar talks while held. Settings live in
// currentSettings.radio.voice (one set per channel family).
import { invoke, listen } from "../lib/ipc.js";
import { t } from "../i18n.js";
import { currentSettings, txBand, voiceTx } from "../lib/state.js";
import { showToast } from "../lib/dom.js";
import { logEvent } from "../lib/log.js";
import { on, emit } from "../lib/bus.js";
import { levelConfig, limitTxAttenuationDb, txPowerMaxDb, txPowerSdr } from "../lib/sdr.js";
import { ensureRadioSettings, invokeRadio, isCapturing, isQo100, saveSettingsNow } from "./radio.js";

const VU_FLOOR_DB = -60;
const VU_FALL_DB = 3; // per level event
const POWER_BACKOFF_DB = 6; // under the modem until set, as in sdr-pluto

let wanted = false; // the operator holds the PTT
let starting = false; // voice_start not answered yet
let open = 0; // transmissions started whose end was not reported yet
let spaceHeld = false;
let vuDb = VU_FLOOR_DB;
let lastPowerSend = 0;

const el = (id) => document.getElementById(id);

function voiceSettings() {
  const r = ensureRadioSettings();
  const v = r.voice || (r.voice = {});
  if (v.mic_device === undefined) v.mic_device = null;
  if (!Number.isFinite(v.mic_gain_db)) v.mic_gain_db = 0;
  if (typeof v.compressor !== "boolean") v.compressor = true;
  if (!Number.isFinite(v.compression_db)) v.compression_db = 12;
  if (typeof v.noise_reduction !== "boolean") v.noise_reduction = false;
  if (!Number.isFinite(v.noise_reduction_pct)) v.noise_reduction_pct = 50;
  if (typeof v.listen_return !== "boolean") v.listen_return = false;
  return v;
}

/// Backend errors are {key, detail}.
function errorText(err) {
  return err && err.key ? t(err.key, { detail: err.detail }) : String(err);
}

function report(err) {
  const text = errorText(err);
  showToast(text);
  logEvent("voice_error", { message: text });
}

// ---------------------------------------------------------------- controls

const signed = (db) => `${db > 0 ? "+" : ""}${db} dB`;

function showLabels() {
  el("voice-gain-label").textContent = signed(Number(el("voice-gain").value));
  el("voice-comp-label").textContent = `${el("voice-comp").value} dB`;
  el("voice-nr-label").textContent = `${el("voice-nr").value} %`;
}

function restore() {
  const v = voiceSettings();
  const mic = el("voice-mic");
  mic.value = v.mic_device || "";
  if (mic.selectedIndex < 0) mic.value = "";
  el("voice-gain").value = String(v.mic_gain_db);
  el("voice-comp-on").checked = v.compressor;
  el("voice-comp").value = String(v.compression_db);
  el("voice-nr-on").checked = v.noise_reduction;
  el("voice-nr").value = String(v.noise_reduction_pct);
  el("voice-return").checked = v.listen_return;
  showLabels();
  refresh();
}

function pushProcessing() {
  const v = voiceSettings();
  invoke("set_voice_processing", {
    micGainDb: v.mic_gain_db,
    compressionDb: v.compressor ? v.compression_db : null,
  }).catch(report);
}

function pushNoiseReduction() {
  const v = voiceSettings();
  invokeRadio("set_noise_reduction", {
    strength: v.noise_reduction ? v.noise_reduction_pct / 100 : null,
  });
}

/// The microphone is open while the receiver runs, in QO-100.
function pushMic() {
  const device = isQo100() && isCapturing() ? voiceSettings().mic_device : null;
  if (!device) showLevel(null);
  invoke("set_voice_mic", { device }).catch(report);
}

function pushLive() {
  pushProcessing();
  pushNoiseReduction();
  pushMic();
  refresh();
}

function readControls() {
  const v = voiceSettings();
  v.mic_gain_db = Number(el("voice-gain").value);
  v.compressor = el("voice-comp-on").checked;
  v.compression_db = Number(el("voice-comp").value);
  v.noise_reduction = el("voice-nr-on").checked;
  v.noise_reduction_pct = Number(el("voice-nr").value);
  v.listen_return = el("voice-return").checked;
  showLabels();
}

/// Attenuation (dB) of the Pluto for voice, within the power limit.
function voiceAttenuation() {
  const cfg = levelConfig(txPowerSdr());
  const ex = cfg?.backend_extras || {};
  const modem = Number.isFinite(ex.tx_attenuation_db) ? ex.tx_attenuation_db : 30;
  const own = ex.voice_tx_attenuation_db;
  return limitTxAttenuationDb(cfg, Number.isFinite(own) ? own : modem + POWER_BACKOFF_DB);
}

function showPower(attenDb) {
  const slider = el("voice-tx-att");
  slider.min = String(-txPowerMaxDb(levelConfig(txPowerSdr())));
  slider.value = String(attenDb);
  el("voice-tx-att-label").textContent = `${attenDb > 0 ? "-" : ""}${attenDb} dB`;
}

/// Power of the voice, live while talking; `commit` saves it.
function setPower(attenDb, commit) {
  const deviceName = txPowerSdr();
  const cfg = levelConfig(deviceName);
  const v = limitTxAttenuationDb(cfg, attenDb);
  showPower(v);
  const now = performance.now();
  // Each call opens a connection to the Pluto: throttled while dragging.
  if (voiceTx.active && (commit || now - lastPowerSend >= 120)) {
    lastPowerSend = now;
    invoke("set_tx_power", { deviceName, attenDb: v }).catch(report);
  }
  if (commit && cfg) {
    cfg.backend_extras = cfg.backend_extras || {};
    cfg.backend_extras.voice_tx_attenuation_db = v;
    emit("settings:persist");
  }
}

/// Microphone level (dBFS) after the gain; null empties the meter.
function showLevel(db) {
  vuDb = db === null ? VU_FLOOR_DB : Math.max(db, vuDb - VU_FALL_DB, VU_FLOOR_DB);
  const bar = el("voice-vu-bar");
  bar.style.width = `${Math.min(100, (1 - vuDb / VU_FLOOR_DB) * 100)}%`;
  bar.classList.toggle("hot", vuDb > -3);
}

// --------------------------------------------------------------------- PTT

function txIsPluto() {
  return (currentSettings.tx_device || "").startsWith("pluto:");
}

function refresh() {
  el("voice-row").hidden = !isQo100();
  showPower(voiceAttenuation());
  const btn = el("voice-ptt");
  btn.disabled = !voiceTx.active && !txIsPluto();
  btn.classList.toggle("tx-on", voiceTx.active);
  btn.textContent = t(voiceTx.active ? "voice.ptt_on" : "voice.ptt");
  btn.title = !txIsPluto() ? t("voice.err_no_tx") : txBand.voice || t("voice.ptt_tip");
}

function setActive(active) {
  if (voiceTx.active === active) return;
  voiceTx.active = active;
  emit("onair", "voice", active);
  emit("voice:changed");
  refresh();
}

async function talk() {
  if (txBand.voice) {
    showToast(txBand.voice);
    return;
  }
  wanted = true;
  if (starting) return;
  starting = true;
  setActive(true);
  // The backend reads the dial and the power from the settings file.
  await saveSettingsNow();
  if (wanted) {
    open += 1;
    try {
      await invoke("voice_start", { listen: voiceSettings().listen_return });
    } catch (err) {
      open -= 1;
      wanted = false;
      report(err);
    }
  }
  starting = false;
  if (!wanted) release();
  if (open === 0) setActive(false);
}

function release() {
  wanted = false;
  spaceHeld = false;
  if (!starting && open > 0) invoke("voice_stop").catch(report);
}

function onEnded({ reason, message }) {
  open = Math.max(0, open - 1);
  logEvent("voice_ended", { reason, message });
  if (reason !== "released") {
    wanted = false;
    showToast(t(`voice.ended_${reason}`, { detail: message }));
  }
  if (open === 0 && !starting) {
    wanted = false;
    spaceHeld = false;
    setActive(false);
  }
}

/// The space bar is the PTT: Radio tab shown, nothing else over it, and no
/// field that takes the key.
function spaceTalks(ev) {
  if (ev.code !== "Space" || ev.ctrlKey || ev.altKey || ev.metaKey) return false;
  if (!el("tab-radio").classList.contains("active")) return false;
  if (el("voice-row").hidden || el("voice-ptt").disabled) return false;
  if (document.querySelector("#radio-sdr-modal:not([hidden]), #image-lightbox:not([hidden]), #pointing:not([hidden])")) {
    return false;
  }
  const f = ev.target;
  if (f instanceof HTMLSelectElement || f instanceof HTMLTextAreaElement) return false;
  return !(f instanceof HTMLInputElement) || f.type === "checkbox" || f.type === "range";
}

function setupPtt() {
  el("voice-ptt").addEventListener("click", () => {
    if (wanted) release();
    else talk();
  });
  // Capture phase and preventDefault: a focused button must not be pressed
  // by the same key.
  window.addEventListener("keydown", (ev) => {
    if (!spaceTalks(ev)) return;
    ev.preventDefault();
    ev.stopPropagation();
    if (ev.repeat || wanted) return;
    spaceHeld = true;
    talk();
  }, true);
  window.addEventListener("keyup", (ev) => {
    if (ev.code !== "Space") return;
    if (spaceHeld) {
      ev.preventDefault();
      ev.stopPropagation();
      release();
    } else if (spaceTalks(ev)) {
      ev.preventDefault();
    }
  }, true);
  // The release of the key would go unseen.
  const letGo = () => { if (spaceHeld) release(); };
  window.addEventListener("blur", letGo);
  for (const tab of document.querySelectorAll(".tab-bar .tab")) tab.addEventListener("click", letGo);
}

export async function setupVoice() {
  setupPtt();
  on("voice:stop", release);
  on("tx:band-changed", refresh);
  on("radio:controls-restored", restore);
  on("radio:push-live", pushLive);
  on("capture:stopped", () => showLevel(null));
  document.addEventListener("langchange", refresh);
  listen("voice_level", (ev) => showLevel(ev.payload.peak_dbfs));
  listen("voice_ended", (ev) => onEnded(ev.payload));

  const live = {
    "voice-gain": pushProcessing,
    "voice-comp-on": pushProcessing,
    "voice-comp": pushProcessing,
    "voice-nr-on": pushNoiseReduction,
    "voice-nr": pushNoiseReduction,
    "voice-return": () => {
      if (voiceTx.active) {
        invoke("set_voice_return", { listen: voiceSettings().listen_return }).catch(report);
      }
    },
  };
  for (const [id, push] of Object.entries(live)) {
    el(id).addEventListener("input", () => { readControls(); push(); });
    el(id).addEventListener("change", () => emit("settings:persist"));
  }
  const power = el("voice-tx-att");
  power.addEventListener("input", () => setPower(Number(power.value), false));
  power.addEventListener("change", () => setPower(Number(power.value), true));
  for (const b of document.querySelectorAll("[data-voice-pwr-step]")) {
    b.addEventListener("click", () => {
      setPower(Number(power.value) - Number(b.dataset.voicePwrStep), true);
    });
  }
  // A lowered limit stays in force for the voice when it is raised again.
  on("sdr:tx-power-limit", () => setPower(voiceAttenuation(), true));
  const mic = el("voice-mic");
  mic.addEventListener("change", () => {
    voiceSettings().mic_device = mic.value || null;
    mic.blur(); // the space bar talks again
    pushMic();
    emit("settings:persist");
  });
  try {
    for (const d of (await invoke("list_audio_devices")) || []) {
      const o = document.createElement("option");
      o.value = d.name;
      o.textContent = d.name;
      mic.appendChild(o);
    }
  } catch (err) {
    console.warn("[voice] list_audio_devices", err);
  }
  restore();
}

// Settings tab — device selects, PTT form, serial ports, save dir, profile
// combo and RX profile set, station (rigs, relay, repeaters, TX level), the
// settings-form save. loadSettings
// and setupLangSelect stay in main.js (cross-tab orchestration). Subscribes to
// settings:persist / sdr:reload-devices / capture:* on the bus; emits
// rx-device:changed and tx-device:changed for the Radio tab.
import { invoke } from "../lib/ipc.js";
import { t } from "../i18n.js";
import { currentSettings, modemProfiles, setModemProfiles, setSettings } from "../lib/state.js";
import { logEvent, appLog } from "../lib/log.js";
import { on, emit } from "../lib/bus.js";
import { sdrBackends, isBackendEnabled, refreshSdrPanels, prefetchCapsForSelected } from "../lib/sdr.js";
import { now } from "../lib/format.js";
import { startCapture, stopCapture } from "../lib/capture.js";
import { rxIsRunning, showToast } from "../lib/dom.js";

export function refreshSettingsRxWarn() {
  const stopBtn = document.getElementById("btn-stop");
  const warn = document.getElementById("settings-rx-warn");
  const stopRxBtn = document.getElementById("settings-stop-rx-btn");
  const rxSel = document.getElementById("rx-device-select");
  if (!warn) return;
  const rxRunning = !!(stopBtn && !stopBtn.disabled);
  warn.hidden = !rxRunning;
  if (stopRxBtn) stopRxBtn.disabled = !rxRunning;
  if (rxSel) rxSel.disabled = rxRunning;
  // The RX profile set is read when the reception starts.
  for (const cb of document.querySelectorAll("#rx-profiles-list input")) cb.disabled = rxRunning;
}

export function populateDeviceSelect(selectId, devices, savedName, backendDevices, direction) {
  const select = document.getElementById(selectId);
  if (!select) return null;
  select.innerHTML = "";
  const audio = devices || [];
  const sdrCount = (() => {
    let n = 0;
    for (const [, devs] of backendDevices || []) n += (devs || []).length;
    return n;
  })();
  if (audio.length === 0 && sdrCount === 0) {
    const opt = document.createElement("option");
    opt.textContent = t("status.no_device");
    opt.value = "";
    select.appendChild(opt);
    return null;
  }
  let preferred = null;
  for (const dev of audio) {
    const opt = document.createElement("option");
    opt.value = dev.name;
    const range = dev.max_sample_rate > 0
      ? `${dev.min_sample_rate}–${dev.max_sample_rate} Hz`
      : "?";
    const tag48 = dev.supports_48k ? " ✓48k" : "";
    const tagDef = dev.is_default ? " [default]" : "";
    const tagErr = dev.error ? ` [${dev.error}]` : "";
    opt.textContent = `${dev.friendly_name} — ${range}${tag48}${tagDef}${tagErr}`;
    opt.dataset.supports48k = dev.supports_48k ? "1" : "0";
    opt.dataset.backend = "audio";
    select.appendChild(opt);
    if (preferred === null && dev.supports_48k) preferred = dev;
    if (dev.is_default && dev.supports_48k) preferred = dev;
  }
  for (const [backendId, devs] of backendDevices || []) {
    const info = sdrBackends.get(backendId);
    if (!info) continue;
    const supported = direction === "rx" ? info.capabilities.rx_supported : info.capabilities.tx_supported;
    if (!supported) continue;
    for (const dev of devs) {
      const opt = document.createElement("option");
      opt.value = dev.composite_name;
      opt.textContent = `${dev.friendly_name} ✓48k [SDR]`;
      opt.dataset.supports48k = "1";
      opt.dataset.backend = backendId;
      select.appendChild(opt);
    }
  }
  // Priority: saved value if still in the list, otherwise the preferred cpal entry.
  let savedFound = false;
  if (savedName) {
    for (let i = 0; i < select.options.length; i++) {
      if (select.options[i].value === savedName) { savedFound = true; break; }
    }
  }
  if (savedFound) {
    select.value = savedName;
  } else if (preferred) {
    select.value = preferred.name;
  }
  return select.value || null;
}

export async function loadDevices() {
  const status = document.getElementById("status");
  if (!window.__TAURI__ || !window.__TAURI__.core) {
    status.textContent = "API Tauri indisponible";
    status.style.color = "#ef5350";
    return;
  }
  try {
    // cpal soundcard lists in parallel; per-backend SDR device lists
    // come next (one Tauri call per registered backend, fanned out).
    const [rxDevices, txDevices] = await Promise.all([
      invoke("list_audio_devices"),
      invoke("list_output_audio_devices"),
    ]);
    const backendDevices = new Map();
    const backendTags = [];
    // Only enumerate backends the operator opted into via the
    // Paramètres checkboxes — keeps the GUI from triggering vendor-
    // library dlopens at startup on hosts that don't have the
    // hardware. The Tauri-side `list_sdr_devices` enforces the same
    // gate as defence-in-depth.
    await Promise.all(
      Array.from(sdrBackends.keys())
        .filter((id) => isBackendEnabled(id))
        .map(async (id) => {
          try {
            const list = await invoke("list_sdr_devices", { backendId: id });
            backendDevices.set(id, list);
            if (list.length > 0) {
              const info = sdrBackends.get(id);
              backendTags.push(` · ${list.length} ${info ? info.display_name : id}`);
            }
          } catch (err) {
            console.warn(`list_sdr_devices(${id}):`, err);
            backendDevices.set(id, []);
          }
        })
    );
    populateDeviceSelect(
      "rx-device-select", rxDevices, currentSettings.rx_device, backendDevices, "rx",
    );
    populateDeviceSelect(
      "tx-device-select", txDevices, currentSettings.tx_device, backendDevices, "tx",
    );
    const n48 = rxDevices.filter(d => d.supports_48k).length;
    status.textContent =
      `${rxDevices.length} RX (${n48} @48k) · ${txDevices.length} TX${backendTags.join("")}`;
    emit("rx:refresh-controls");
    // The selection may now be an SDR that was missing before (backend
    // enabled or device plugged in after start-up): show the Radio tab.
    emit("rx-device:changed");
    // First render uses family caps (cache is empty); fetch the
    // per-device caps for whatever the persisted RX/TX devices are
    // and re-render once they land. Cheap when the selection is a
    // cpal soundcard — `prefetchCapsForSelected` no-ops for those.
    await Promise.all([
      prefetchCapsForSelected("rx-device-select"),
      prefetchCapsForSelected("tx-device-select"),
    ]);
    refreshSdrPanels();
    refreshTxHwVolume();
  } catch (err) {
    status.textContent = `erreur : ${err}`;
    status.style.color = "#ef5350";
  }
}

export async function loadModemProfiles() {
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  try {
    // The table of the station's channel family, as saved in the settings.
    setModemProfiles(await invoke("list_modem_profiles"));
  } catch (err) {
    console.error("list_modem_profiles", err);
    setModemProfiles([]);
  }
  populateProfileSelects();
}

// Profiles searched by the receiver: the list of the settings, or the
// family's default set (every profile but LDPC 5/6, 128APSK and 256APSK)
// when it is empty.
export function searchedProfiles() {
  const chosen = (currentSettings.rx_profiles || []).map((n) => n.toUpperCase());
  return chosen.length === 0
    ? modemProfiles.filter((p) => p.default_rx)
    : modemProfiles.filter((p) => chosen.includes(p.name.toUpperCase()));
}

// TX profile combo: "NAME — net bit/s", only the profiles the station
// searches in reception. When the selected one leaves the list, the first
// remaining one is selected and the TX tab told (change event).
export function populateProfileSelects() {
  const sel = document.getElementById("tx-mode");
  if (!sel) return;
  const prev = currentSettings.tx_mode;
  sel.innerHTML = "";
  for (const p of searchedProfiles()) {
    const opt = document.createElement("option");
    opt.value = p.name;
    opt.textContent = t("tx.profile_label", { name: p.name, rate: Math.round(p.net_bit_rate) });
    sel.appendChild(opt);
  }
  if (prev && sel.querySelector(`option[value="${CSS.escape(prev)}"]`)) {
    sel.value = prev;
  } else if (sel.options.length > 0) {
    sel.value = sel.options[0].value;
    if (prev) sel.dispatchEvent(new Event("change"));
  }
}

// Channel family (spec section 2.1): a station setting that selects the
// profile table of TX and RX; it is never sent on air.
export function applyChannelFamilyToUI() {
  const sel = document.getElementById("channel-family-select");
  if (sel) sel.value = currentSettings.channel_family || "fm";
}

// Another family: the backend keeps the settings of the one left and gives
// back those of the new one (see Settings::switch_family). The whole form
// follows before anything is saved again, and a running reception restarts
// (its decoder and acquirer are built for one family at RX start, the SDR
// opens with the family's config).
async function onChannelFamilyChange(ev) {
  const sel = ev.target;
  const family = sel.value;
  if (family === (currentSettings.channel_family || "fm")) return;
  sel.disabled = true;
  try {
    await persistSettings();
    setSettings(await invoke("set_channel_family", { family }));
    await showChannelFamily(family);
  } catch (err) {
    applyChannelFamilyToUI();
    showToast(t(err === "transmitting" ? "settings.family_transmitting" : "status.error_prefix", { err }));
  } finally {
    sel.disabled = false;
  }
}

async function showChannelFamily(family) {
  applyChannelSettingsToUI();
  selectSaved("rx-device-select", currentSettings.rx_device);
  selectSaved("tx-device-select", currentSettings.tx_device);
  selectSaved("ptt-port-select", currentSettings.ptt_port);
  await loadModemProfiles();
  applyRxProfilesToUI();
  await Promise.all([
    prefetchCapsForSelected("rx-device-select"),
    prefetchCapsForSelected("tx-device-select"),
  ]);
  refreshSdrPanels();
  emit("rx:refresh-controls");
  emit("rx-device:changed");
  emit("family:changed");
  emit("tx:refresh-duplex-bar");
  refreshTxHwVolume();
  logEvent("channel_family", { family });
  // The TX tab takes the (possibly new) profile of the new table and
  // starts a new session.
  document.getElementById("tx-mode")?.dispatchEvent(new Event("change"));
  if (rxIsRunning()) {
    await stopCapture("settings");
    await new Promise((r) => setTimeout(r, 300));
    await startCapture();
  }
}

// Select a saved device or port; one that is not listed (unplugged) is added
// as missing, so that the next save keeps it.
function selectSaved(id, value) {
  const sel = document.getElementById(id);
  if (!sel || !value) return;
  if (!Array.from(sel.options).some((o) => o.value === value)) {
    const opt = document.createElement("option");
    opt.value = value;
    opt.textContent = t("status.port_missing", { name: value });
    sel.appendChild(opt);
  }
  sel.value = value;
}

// Form fields of the settings each channel family keeps (ChannelSettings on
// the Rust side); the devices, the profiles and the TX tab have their own.
export function applyChannelSettingsToUI() {
  applyPttSettingsToUI();
  applyStationSettingsToUI();
  const imgMax = document.getElementById("tx-image-max-input");
  if (imgMax) imgMax.value = String(currentSettings.tx_image_max_min ?? 5);
  for (const [id, on] of [
    ["tx-preemphasis-enabled", currentSettings.tx_preemphasis_enabled],
    ["tx-save-wav-enabled", currentSettings.tx_save_wav],
    ["full-duplex-enabled", currentSettings.full_duplex_enabled],
  ]) {
    const el = document.getElementById(id);
    if (el) el.checked = !!on;
  }
}

// RX profile set: one checkbox per profile. The default set (every profile
// but LDPC 5/6) is stored as an empty list, so it follows the table.
export function applyRxProfilesToUI() {
  const list = document.getElementById("rx-profiles-list");
  if (!list) return;
  const searched = searchedProfiles();
  list.innerHTML = "";
  for (const p of modemProfiles) {
    const label = document.createElement("label");
    label.className = "rx-profile-item";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.value = p.name;
    cb.checked = searched.includes(p);
    cb.addEventListener("change", onRxProfilesChange);
    label.appendChild(cb);
    label.appendChild(document.createTextNode(` ${p.name}`));
    list.appendChild(label);
  }
}

function onRxProfilesChange(ev) {
  const boxes = Array.from(document.querySelectorAll("#rx-profiles-list input"));
  const checked = boxes.filter((b) => b.checked).map((b) => b.value);
  if (checked.length === 0) {
    // At least one profile must be searched.
    ev.target.checked = true;
    return;
  }
  const defaults = modemProfiles.filter((p) => p.default_rx).map((p) => p.name);
  const isDefault = checked.length === defaults.length && defaults.every((n) => checked.includes(n));
  currentSettings.rx_profiles = isDefault ? [] : checked;
  persistSettings();
  // The TX selector offers only the searched profiles.
  populateProfileSelects();
}

// Repeaters typed one per line or comma-separated, upper-cased, no
// duplicates; "Simplex" is always offered separately.
export function parseRepeaters(text) {
  const out = [];
  for (const raw of (text || "").split(/[\n,;]+/)) {
    const r = raw.trim().toUpperCase();
    if (r && r !== "SIMPLEX" && !out.includes(r)) out.push(r);
  }
  return out;
}

/// Relay of the QO-100 family: the transponder, never chosen (same rule as
/// the backend, settings::fixed_relay).
const QO100_RELAY = "QO100";

function fixedRelay() {
  return currentSettings.channel_family === "qo100" ? QO100_RELAY : null;
}

export function relayChoices() {
  const fixed = fixedRelay();
  if (fixed) return [fixed];
  const repeaters = (currentSettings.repeaters || []).filter((r) => r !== QO100_RELAY);
  return [...repeaters, "Simplex"];
}

// Fill the relay <select> of the settings with the repeaters then
// Simplex, an empty "choose" entry first so the choice is never implicit.
// A family with its own relay (QO-100) shows only that one, locked.
export function fillRelaySelect(sel, value) {
  if (!sel) return;
  sel.innerHTML = "";
  const fixed = fixedRelay();
  sel.disabled = !!fixed;
  if (fixed) value = fixed;
  const none = document.createElement("option");
  none.value = "";
  none.textContent = t("settings.relay_choose");
  if (!fixed) sel.appendChild(none);
  for (const r of relayChoices()) {
    const opt = document.createElement("option");
    opt.value = r;
    opt.textContent = r;
    sel.appendChild(opt);
  }
  sel.value = relayChoices().includes(value) ? value : "";
}

// Calibrated level of this station (callsign, TX rig, relay), if any.
export function stationLevel() {
  const call = (currentSettings.callsign || "").toUpperCase();
  const rig = (currentSettings.tx_rig || "").toUpperCase();
  const relay = (currentSettings.relay || "").toUpperCase();
  return (currentSettings.station_levels || []).find((s) =>
    s.callsign.toUpperCase() === call && s.tx_rig.toUpperCase() === rig && s.relay.toUpperCase() === relay);
}

// TX level the next burst uses (same rule as the backend).
export function effectiveTxLevel() {
  const s = stationLevel();
  return s ? s.tx_level_dbfs : Number(currentSettings.tx_level_dbfs);
}

export function applyStationSettingsToUI() {
  const setVal = (id, v) => { const el = document.getElementById(id); if (el) el.value = v; };
  setVal("station-tx-rig", currentSettings.tx_rig || "");
  setVal("station-rx-rig", currentSettings.rx_rig || "");
  setVal("station-repeaters", (currentSettings.repeaters || []).join("\n"));
  setVal("tx-level-default", String(currentSettings.tx_level_dbfs ?? -8));
  fillRelaySelect(document.getElementById("station-relay"), currentSettings.relay || "");
  renderStationLevels();
}

function escAttr(v) {
  return String(v).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
}

export function renderStationLevels() {
  const tbody = document.getElementById("station-levels-tbody");
  const eff = document.getElementById("tx-level-effective");
  if (eff) {
    const s = stationLevel();
    eff.textContent = s
      ? t("settings.tx_level_calibrated", { db: s.tx_level_dbfs.toFixed(1) })
      : t("settings.tx_level_default_used", { db: Number(currentSettings.tx_level_dbfs).toFixed(1) });
  }
  if (!tbody) return;
  const rows = currentSettings.station_levels || [];
  if (rows.length === 0) {
    tbody.innerHTML = `<tr><td colspan="5" class="cascade-empty">${escAttr(t("settings.station_levels_empty"))}</td></tr>`;
    return;
  }
  tbody.innerHTML = rows.map((s, i) => {
    const sweet = s.sweet_spot_dbfs != null ? s.sweet_spot_dbfs.toFixed(1) : "—";
    return `<tr><td>${escAttr(s.callsign)}</td><td>${escAttr(s.tx_rig)}</td><td>${escAttr(s.relay)}</td>` +
      `<td>${s.tx_level_dbfs.toFixed(1)} <span class="tx-hint">(${sweet})</span></td>` +
      `<td><button class="cascade-row-del" data-idx="${i}" title="${escAttr(t("settings.station_level_delete"))}">✕</button></td></tr>`;
  }).join("");
  for (const btn of tbody.querySelectorAll(".cascade-row-del")) {
    btn.addEventListener("click", (ev) => {
      const idx = Number(ev.currentTarget.dataset.idx);
      if (!Number.isFinite(idx)) return;
      currentSettings.station_levels.splice(idx, 1);
      renderStationLevels();
      persistSettings();
    });
  }
}

export function applyPttSettingsToUI() {
  const en = document.getElementById("ptt-enabled");
  const cfg = document.getElementById("ptt-config");
  const rts = document.getElementById("ptt-use-rts");
  const dtr = document.getElementById("ptt-use-dtr");
  if (en) en.checked = !!currentSettings.ptt_enabled;
  if (cfg) cfg.hidden = !currentSettings.ptt_enabled;
  if (rts) rts.checked = !!currentSettings.ptt_use_rts;
  if (dtr) dtr.checked = !!currentSettings.ptt_use_dtr;
  const rtsPol = currentSettings.ptt_rts_tx_high ? "high" : "low";
  const dtrPol = currentSettings.ptt_dtr_tx_high ? "high" : "low";
  document.querySelectorAll('input[name="ptt-rts-pol"]').forEach(r => {
    r.checked = (r.value === rtsPol);
  });
  document.querySelectorAll('input[name="ptt-dtr-pol"]').forEach(r => {
    r.checked = (r.value === dtrPol);
  });
}

export async function loadSerialPorts() {
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  const sel = document.getElementById("ptt-port-select");
  if (!sel) return;
  let ports = [];
  try {
    ports = await invoke("list_serial_ports");
  } catch (err) {
    console.error("list_serial_ports", err);
  }
  const saved = currentSettings.ptt_port || "";
  sel.innerHTML = "";
  if (ports.length === 0) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = t("status.no_port_detected");
    sel.appendChild(opt);
  } else {
    if (saved && !ports.includes(saved)) {
      // Keep the saved value even when absent, to make it visible.
      const opt = document.createElement("option");
      opt.value = saved;
      opt.textContent = t("status.port_missing", { name: saved });
      sel.appendChild(opt);
    }
    for (const name of ports) {
      const opt = document.createElement("option");
      opt.value = name;
      opt.textContent = name;
      sel.appendChild(opt);
    }
    sel.value = saved || ports[0];
  }
}

export function readPttFormIntoSettings() {
  const en = document.getElementById("ptt-enabled");
  const port = document.getElementById("ptt-port-select");
  const rts = document.getElementById("ptt-use-rts");
  const dtr = document.getElementById("ptt-use-dtr");
  const rtsHigh = document.querySelector('input[name="ptt-rts-pol"]:checked');
  const dtrHigh = document.querySelector('input[name="ptt-dtr-pol"]:checked');
  currentSettings.ptt_enabled = !!(en && en.checked);
  currentSettings.ptt_port = port ? (port.value || "") : "";
  currentSettings.ptt_use_rts = !!(rts && rts.checked);
  currentSettings.ptt_use_dtr = !!(dtr && dtr.checked);
  currentSettings.ptt_rts_tx_high = !rtsHigh || rtsHigh.value === "high";
  currentSettings.ptt_dtr_tx_high = !dtrHigh || dtrHigh.value === "high";
}

export function renderPttStatus(payload) {
  const el = document.getElementById("ptt-status");
  if (!el) return;
  const state = (payload && payload.state) || "off";
  const msg = (payload && payload.message) || "—";
  el.classList.remove("ok", "error", "off");
  el.classList.add(state);
  el.textContent = msg;
}

// The last settings write, so that a reader of settings.json (the exit
// dialog) can wait for the form to reach the disk.
let lastSave = Promise.resolve();

export function settingsWritten() {
  return lastSave;
}

export async function persistSettings() {
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  const call = document.getElementById("callsign-input");
  const rxSel = document.getElementById("rx-device-select");
  const txSel = document.getElementById("tx-device-select");
  readPttFormIntoSettings();
  const colUrl = document.getElementById("collector-url");
  const histMax = document.getElementById("tx-history-max-input");
  currentSettings.callsign = (call && call.value || "").trim().toUpperCase();
  currentSettings.rx_device = rxSel ? rxSel.value || "" : "";
  currentSettings.tx_device = txSel ? txSel.value || "" : "";
  if (colUrl) currentSettings.collector_url = (colUrl.value || "").trim();
  if (histMax) {
    const v = parseInt(histMax.value, 10);
    if (Number.isFinite(v) && v >= 10) currentSettings.tx_history_max = v;
  }
  const imgMax = document.getElementById("tx-image-max-input");
  if (imgMax) {
    const v = parseInt(imgMax.value, 10);
    if (Number.isFinite(v) && v >= 1 && v <= 60) currentSettings.tx_image_max_min = v;
  }
  const preemph = document.getElementById("tx-preemphasis-enabled");
  if (preemph) currentSettings.tx_preemphasis_enabled = !!preemph.checked;
  const saveWav = document.getElementById("tx-save-wav-enabled");
  if (saveWav) currentSettings.tx_save_wav = !!saveWav.checked;
  const txRig = document.getElementById("station-tx-rig");
  if (txRig) currentSettings.tx_rig = (txRig.value || "").trim();
  const rxRig = document.getElementById("station-rx-rig");
  if (rxRig) currentSettings.rx_rig = (rxRig.value || "").trim();
  const reps = document.getElementById("station-repeaters");
  if (reps) currentSettings.repeaters = parseRepeaters(reps.value);
  const relay = document.getElementById("station-relay");
  if (relay) currentSettings.relay = relay.value || "";
  const lvl = document.getElementById("tx-level-default");
  if (lvl) {
    const v = Number(lvl.value);
    if (Number.isFinite(v) && v <= 0 && v >= -40) currentSettings.tx_level_dbfs = v;
  }
  const alsaBackend = document.getElementById("audio-backend-alsa");
  if (alsaBackend) currentSettings.audio_backend = alsaBackend.checked ? "alsa" : "cpal";
  const soundServerFallback = document.getElementById("audio-sound-server-fallback");
  if (soundServerFallback) {
    currentSettings.audio_sound_server_fallback = !!soundServerFallback.checked;
    soundServerFallback.disabled = !!alsaBackend && !alsaBackend.checked;
  }

  // SDR-specific config is mutated directly on
  // `currentSettings.sdr_settings.backends[id].configs[family]` by the
  // `data-sdr-field` listeners (`onSdrFieldChange`) before
  // `persistSettings` runs — no per-backend reading block here.
  const statusEl = document.getElementById("settings-status");
  try {
    const save = invoke("save_settings", { settings: currentSettings });
    lastSave = save.catch(() => {});
    await save;
    if (statusEl) statusEl.textContent = t("status.saved_at", { time: now() });
    renderStationLevels();
    emit("tx:refresh-estimate");
  } catch (err) {
    if (statusEl) statusEl.textContent = t("status.error_prefix", { err });
    appLog("settings", `save failed: ${err}`);
  }
}

export async function refreshTxHwVolume() {
  const row = document.getElementById("tx-hwvol-row");
  if (!row) return;
  if (!window.__TAURI__ || !window.__TAURI__.core) { row.hidden = true; return; }
  const dev = ((currentSettings && currentSettings.tx_device) || "").trim();
  if (!dev) { row.hidden = true; return; }
  try {
    const hasMixer = await invoke("tx_device_has_mixer", { deviceName: dev });
    if (!hasMixer) { row.hidden = true; return; }
    const pct = await invoke("get_tx_volume", { deviceName: dev });
    if (pct == null) { row.hidden = true; return; }
    const slider = document.getElementById("tx-hwvol");
    const label = document.getElementById("tx-hwvol-val");
    if (slider) slider.value = String(pct);
    if (label) label.textContent = `${pct}%`;
    row.hidden = false;
  } catch (err) {
    console.warn("refreshTxHwVolume failed:", err);
    row.hidden = true;
  }
}

export function setupSettingsTab() {
  // Own the settings reactions to shared-bus events: lib/sdr.js asks for a
  // form save / device reload, and lib/capture.js signals RX up/down (the
  // RX-running warn-bar). Keeps these off main.js.
  on("settings:persist", () => persistSettings());
  on("sdr:reload-devices", () => loadDevices());
  on("capture:started", () => refreshSettingsRxWarn());
  on("capture:stopped", () => refreshSettingsRxWarn());
  const call = document.getElementById("callsign-input");
  const rxSel = document.getElementById("rx-device-select");
  const txSel = document.getElementById("tx-device-select");
  if (call) {
    const onCallsignChange = async () => {
      await persistSettings();
      emit("tx:refresh-estimate");
    };
    call.addEventListener("change", onCallsignChange);
    call.addEventListener("blur", onCallsignChange);
  }
  if (rxSel) {
    rxSel.addEventListener("change", async () => {
      emit("rx:refresh-controls");
      emit("rx-device:changed");
      // Re-render once with the (possibly stale) cached caps so the
      // panel updates immediately, then again once the per-device
      // caps come back over IPC. Backends without device-aware caps
      // get a single round-trip that returns family caps — same
      // visual result, slightly more invokes (acceptable: tens of µs).
      refreshSdrPanels();
      await prefetchCapsForSelected("rx-device-select");
      refreshSdrPanels();
      persistSettings();
    });
  }
  if (txSel) {
    txSel.addEventListener("change", async () => {
      emit("tx-device:changed");
      refreshSdrPanels();
      await prefetchCapsForSelected("tx-device-select");
      refreshSdrPanels();
      persistSettings();
      refreshTxHwVolume();
    });
  }
  // Hardware playback-volume slider (Pi/ALSA only). Shown when the
  // selected TX device exposes a controllable mixer; drives the codec's
  // "Speaker" attenuator live (no settings round-trip — it's a hardware
  // mixer value, not a persisted app setting).
  const hwvol = document.getElementById("tx-hwvol");
  if (hwvol) {
    const label = document.getElementById("tx-hwvol-val");
    const paint = () => { if (label) label.textContent = `${hwvol.value}%`; };
    hwvol.addEventListener("input", paint);
    hwvol.addEventListener("change", async () => {
      paint();
      const dev = ((currentSettings && currentSettings.tx_device) || "").trim();
      if (!dev) return;
      try {
        await invoke("set_tx_volume", { deviceName: dev, pct: Number(hwvol.value) });
      } catch (err) {
        console.warn("set_tx_volume failed:", err);
      }
    });
  }
  // SDR-specific inputs are wired up at row-build time inside
  // `renderSdrPanel` (each `data-sdr-field` input gets an
  // `onSdrFieldChange` listener that mutates the per-backend config
  // and calls `persistSettings`). Nothing to register here.
  const preemph = document.getElementById("tx-preemphasis-enabled");
  if (preemph) preemph.addEventListener("change", persistSettings);
  const saveWav = document.getElementById("tx-save-wav-enabled");
  if (saveWav) saveWav.addEventListener("change", persistSettings);
  const alsaCb = document.getElementById("audio-backend-alsa");
  if (alsaCb) alsaCb.addEventListener("change", persistSettings);
  const soundServerCb = document.getElementById("audio-sound-server-fallback");
  if (soundServerCb) {
    soundServerCb.addEventListener("change", () => {
      // Enabling routes the modem through the sound server: make the
      // operator acknowledge the risk; a refusal reverts the checkbox.
      if (soundServerCb.checked && !confirm(t("settings.audio_sound_server_fallback_confirm"))) {
        soundServerCb.checked = false;
        return;
      }
      persistSettings();
    });
  }
  const stopRxBtn = document.getElementById("settings-stop-rx-btn");
  if (stopRxBtn) {
    stopRxBtn.addEventListener("click", async () => {
      stopRxBtn.disabled = true;
      try {
        await stopCapture("settings");
      } catch (err) {
        logEvent("settings_stop_rx_error", { message: String(err) });
      }
      // stopCapture re-calls refreshSettingsRxWarn, so the UI state will
      // be re-synced (banner hidden, RX select re-enabled).
    });
  }
  // PTT widgets : enable/disable + persist.
  const pttEn = document.getElementById("ptt-enabled");
  const pttCfg = document.getElementById("ptt-config");
  if (pttEn) {
    pttEn.addEventListener("change", () => {
      if (pttCfg) pttCfg.hidden = !pttEn.checked;
      persistSettings();
    });
  }
  const pttRefresh = document.getElementById("ptt-port-refresh");
  if (pttRefresh) pttRefresh.addEventListener("click", loadSerialPorts);
  const pttPort = document.getElementById("ptt-port-select");
  if (pttPort) pttPort.addEventListener("change", persistSettings);
  ["ptt-use-rts", "ptt-use-dtr"].forEach(id => {
    const el = document.getElementById(id);
    if (el) el.addEventListener("change", persistSettings);
  });
  document.querySelectorAll('input[name="ptt-rts-pol"], input[name="ptt-dtr-pol"]')
    .forEach(r => r.addEventListener("change", persistSettings));

  // Station: rigs and relay key the calibrated TX level; the repeater list
  // feeds the relay dropdowns.
  for (const id of ["station-tx-rig", "station-rx-rig", "tx-level-default"]) {
    const el = document.getElementById(id);
    if (el) el.addEventListener("change", persistSettings);
  }
  const relaySel = document.getElementById("station-relay");
  if (relaySel) relaySel.addEventListener("change", persistSettings);
  const reps = document.getElementById("station-repeaters");
  if (reps) {
    reps.addEventListener("change", async () => {
      await persistSettings();
      fillRelaySelect(document.getElementById("station-relay"), currentSettings.relay || "");
      emit("relays:changed");
    });
  }
  const colUrl = document.getElementById("collector-url");
  if (colUrl) {
    colUrl.addEventListener("change", persistSettings);
    colUrl.addEventListener("blur", persistSettings);
  }
  const histMax = document.getElementById("tx-history-max-input");
  if (histMax) {
    histMax.addEventListener("change", persistSettings);
    histMax.addEventListener("blur", persistSettings);
  }
  const imgMax = document.getElementById("tx-image-max-input");
  if (imgMax) {
    imgMax.addEventListener("change", async () => {
      await persistSettings();
      emit("tx:refresh-estimate");
    });
  }
  document.getElementById("channel-family-select")?.addEventListener("change", onChannelFamilyChange);
  const beaconMessages = document.getElementById("beacon-messages-enabled");
  beaconMessages?.addEventListener("change", () => {
    currentSettings.beacon_messages = beaconMessages.checked;
    persistSettings();
    emit("beacon-messages:changed");
  });
  const fdxEnabled = document.getElementById("full-duplex-enabled");
  if (fdxEnabled) {
    fdxEnabled.addEventListener("change", () => {
      currentSettings.full_duplex_enabled = fdxEnabled.checked;
      // Re-evaluate the duplex bar visibility right away: turning the
      // toggle off mid-TX should hide the bar even before the next
      // tx_progress event arrives.
      emit("tx:refresh-duplex-bar");
      persistSettings();
    });
  }
}

export async function loadSaveDir() {
  try {
    const dir = await invoke("get_save_dir");
    document.getElementById("save-dir-label").textContent = `→ ${dir}`;
    document.getElementById("save-dir-label").title = dir;
  } catch (err) {
    console.error("get_save_dir", err);
  }
}

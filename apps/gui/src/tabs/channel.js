// Channel tab — the TX level panel (default level, calibrated station
// levels), the voice reports of the RX stations (their median becomes the
// calibrated level of this station: no file, no internet) and the RX side
// of the sounder: what the RX operator knows of the
// sounded link. The TX station does not know its receivers and sends the
// probe with no link data; the receiver does not necessarily know the
// sender, so every field here is optional. The sounder itself lives in
// sounder.js; the level table and the default-level input are rendered and
// saved by settings.js.
import { currentSettings, setSettings } from "../lib/state.js";
import { emit, on } from "../lib/bus.js";
import { invoke } from "../lib/ipc.js";
import { t } from "../i18n.js";
import { relayChoices, renderStationLevels } from "./settings.js";

const val = (id) => (document.getElementById(id)?.value || "").trim();

// Generic channel kinds offered next to the repeaters of the settings.
const RELAY_KINDS = ["CTCSS", "DCS", "1750 Hz", "DMR", "C4FM", "D-STAR", "Echolink"];

// What the RX operator entered (SoundingMetadata). The RX callsign is this
// station's; ts_unix 0 = stamped by the backend.
export function readLinkMetadata() {
  return {
    tx_callsign: val("sounder-rx-tx-call").toUpperCase(),
    rx_callsign: (currentSettings.callsign || "").trim().toUpperCase(),
    relay: val("sounder-rx-relay"),
    tx_rig: val("sounder-rx-tx-model"),
    rx_rig: val("sounder-rx-rx-model"),
    tx_locator: val("sounder-rx-tx-locator"),
    mode: val("sounder-rx-mode"),
    notes: val("sounder-rx-notes"),
    ts_unix: 0,
  };
}

// The link fields the collector requires for a sounding, as i18n keys of
// their labels, for the ones left empty. The signature freezes them at
// analysis time, so they are checked before analysing.
export function missingLinkFields(m) {
  return [
    ["relay", "channel.sounder_relay"],
    ["tx_rig", "channel.sounder_tx_model"],
    ["rx_rig", "channel.sounder_rx_model"],
  ].filter(([k]) => !(m[k] || "").trim()).map(([, label]) => label);
}

// Offer the repeaters of the settings and Simplex, then the generic kinds.
function fillRelayList() {
  const list = document.getElementById("sounder-relay-list");
  if (!list) return;
  list.innerHTML = "";
  for (const r of [...relayChoices(), ...RELAY_KINDS]) {
    const opt = document.createElement("option");
    opt.value = r;
    list.appendChild(opt);
  }
}

// Fill the empty fields of this station (RX rig, relay) from the settings;
// never overwrite what the operator typed for this sounding.
export function fillLinkForm() {
  const setIfEmpty = (id, v) => {
    const el = document.getElementById(id);
    if (el && !el.value && v) el.value = v;
  };
  setIfEmpty("sounder-rx-rx-model", currentSettings.rx_rig || "");
  setIfEmpty("sounder-rx-relay", currentSettings.relay || "");
  fillRelayList();
  const lvl = document.getElementById("tx-level-default");
  if (lvl) lvl.value = String(currentSettings.tx_level_dbfs ?? -8);
  renderStationLevels();
}

// Voice reports: { call, db } as read out by the RX stations, this session.
let reports = [];

function median(vals) {
  if (vals.length === 0) return null;
  const v = [...vals].sort((a, b) => a - b);
  const mid = Math.floor(v.length / 2);
  return v.length % 2 ? v[mid] : (v[mid - 1] + v[mid]) / 2;
}

function setReportStatus(text, level) {
  const el = document.getElementById("report-status");
  if (!el) return;
  el.textContent = text;
  el.classList.remove("ok", "err");
  if (level) el.classList.add(level);
}

function renderReports() {
  const tbody = document.getElementById("report-tbody");
  if (!tbody) return;
  tbody.innerHTML = "";
  if (reports.length === 0) {
    const tr = tbody.insertRow();
    const td = tr.insertCell();
    td.colSpan = 3;
    td.className = "cascade-empty";
    td.textContent = t("channel.reports_empty");
  }
  reports.forEach((r, i) => {
    const tr = tbody.insertRow();
    tr.insertCell().textContent = r.call;
    tr.insertCell().textContent = r.db.toFixed(1);
    const del = document.createElement("button");
    del.className = "cascade-row-del";
    del.textContent = "✕";
    del.addEventListener("click", () => {
      reports.splice(i, 1);
      renderReports();
    });
    tr.insertCell().appendChild(del);
  });
  const vals = reports.map((r) => r.db);
  const med = median(vals);
  const mean = vals.length ? vals.reduce((a, b) => a + b, 0) / vals.length : null;
  document.getElementById("report-median").textContent = med != null ? med.toFixed(1) : "—";
  document.getElementById("report-mean").textContent = mean != null ? mean.toFixed(1) : "—";
  document.getElementById("report-apply").disabled = med == null;
}

function addReport() {
  const callEl = document.getElementById("report-call");
  const dbEl = document.getElementById("report-db");
  const db = Number(dbEl.value);
  if (dbEl.value.trim() === "" || !Number.isFinite(db) || db < -40 || db > 0) {
    setReportStatus(t("channel.reports_bad_db"), "err");
    return;
  }
  reports.push({ call: callEl.value.trim().toUpperCase() || "?", db });
  callEl.value = "";
  dbEl.value = "";
  setReportStatus("");
  renderReports();
  callEl.focus();
}

async function applyMedian() {
  const med = median(reports.map((r) => r.db));
  if (med == null) return;
  try {
    const saved = await invoke("store_tx_level", { txLevelDbfs: med, sweetSpotDbfs: null });
    setSettings(saved);
    renderStationLevels();
    emit("tx:refresh-estimate");
    setReportStatus(t("sounder.level_stored", { db: med.toFixed(1) }), "ok");
  } catch (err) {
    setReportStatus(t("status.error_prefix", { err }), "err");
  }
}

function setupReports() {
  document.getElementById("report-add")?.addEventListener("click", addReport);
  document.getElementById("report-db")?.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") addReport();
  });
  document.getElementById("report-apply")?.addEventListener("click", applyMedian);
  document.getElementById("report-clear")?.addEventListener("click", () => {
    reports = [];
    setReportStatus("");
    renderReports();
  });
  renderReports();
}

export function setupChannelTab() {
  setupReports();
  fillLinkForm();
  on("relays:changed", () => fillLinkForm());
  document.querySelector('.tab-bar .tab[data-tab="channel"]')
    ?.addEventListener("click", () => fillLinkForm());
}

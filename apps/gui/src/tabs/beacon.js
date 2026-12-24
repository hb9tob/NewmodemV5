// Beacon tab — text messages of the QO-100 BPSK beacon, read by the receiver
// while it is locked on it. Optional (Settings), and shown only in the QO-100
// family with an SDR receiver: nothing else can lock on the beacon.
import { currentSettings } from "../lib/state.js";
import { getSelectedBackendId } from "../lib/dom.js";
import { on } from "../lib/bus.js";
import { t } from "../i18n.js";

const HISTORY_MAX = 50;

const beaconTab = {
  status: null, // last radio_beacon status, null without a lock running
  messages: [], // newest first: {text, at: Date of the last reception}
};

export function refreshBeaconTabVisibility() {
  const btn = document.getElementById("tab-btn-beacon");
  if (!btn) return;
  btn.hidden = !(
    currentSettings.beacon_messages
    && currentSettings.channel_family === "qo100"
    && getSelectedBackendId("rx-device-select") !== null
  );
  if (btn.hidden && btn.classList.contains("active")) {
    document.querySelector('.tab-bar .tab[data-tab="rx"]')?.click();
  }
}

export function noteBeaconStatus(status) {
  beaconTab.status = status;
  renderStatus();
}

/// A text block of the beacon, its CRC checked (radio_beacon_message). The
/// beacon repeats its blocks: the same text again only moves to the top.
export function noteBeaconMessage(message) {
  const text = message.lines.join("\n").trimEnd();
  beaconTab.messages = [
    { text, at: new Date() },
    ...beaconTab.messages.filter((m) => m.text !== text),
  ].slice(0, HISTORY_MAX);
  renderStatus();
  renderMessages();
}

function renderStatus() {
  const el = document.getElementById("beacon-status");
  if (!el) return;
  const s = beaconTab.status;
  if (!s) {
    el.textContent = t("beacon.no_lock");
  } else {
    const rit = `${s.rit_hz >= 0 ? "+" : "−"}${Math.abs(s.rit_hz).toFixed(0)}`;
    el.textContent = t(`radio.beacon_${s.state}`, { rit });
  }
  el.classList.toggle("locked", s?.state === "locked");
  const empty = document.getElementById("beacon-empty");
  if (empty) empty.hidden = beaconTab.messages.length > 0;
}

function renderMessages() {
  const list = document.getElementById("beacon-messages");
  if (!list) return;
  list.replaceChildren(...beaconTab.messages.map((m) => {
    const item = document.createElement("article");
    item.className = "beacon-message";
    const time = document.createElement("time");
    time.textContent = t("beacon.received_at", { time: m.at.toLocaleTimeString() });
    const text = document.createElement("pre");
    text.textContent = m.text;
    item.append(time, text);
    return item;
  }));
}

export function setupBeaconTab() {
  on("rx-device:changed", refreshBeaconTabVisibility);
  on("family:changed", refreshBeaconTabVisibility);
  on("beacon-messages:changed", refreshBeaconTabVisibility);
  on("capture:stopped", () => noteBeaconStatus(null));
  document.addEventListener("langchange", () => {
    renderStatus();
    renderMessages();
  });
  renderStatus();
}

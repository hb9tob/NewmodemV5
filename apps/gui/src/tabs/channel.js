// Channel tab — the TX level panel (default level, calibrated station
// levels) and the RX side of the sounder: what the RX operator knows of the
// sounded link. The TX station does not know its receivers and sends the
// probe with no link data; the receiver does not necessarily know the
// sender, so every field here is optional. The sounder itself lives in
// sounder.js; the level table and the default-level input are rendered and
// saved by settings.js.
import { currentSettings } from "../lib/state.js";
import { on } from "../lib/bus.js";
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

export function setupChannelTab() {
  fillLinkForm();
  on("relays:changed", () => fillLinkForm());
  document.querySelector('.tab-bar .tab[data-tab="channel"]')
    ?.addEventListener("click", () => fillLinkForm());
}

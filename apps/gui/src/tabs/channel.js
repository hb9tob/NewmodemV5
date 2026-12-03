// Channel tab — the sounded-link form (relay, rigs, callsigns) shared by the
// sounder TX and RX sides, and the TX level panel (default level, calibrated
// station levels). The sounder itself lives in sounder.js; the level table and
// the default-level input are rendered and saved by settings.js.
import { currentSettings } from "../lib/state.js";
import { on } from "../lib/bus.js";
import { fillRelaySelect, renderStationLevels } from "./settings.js";

const val = (id) => (document.getElementById(id)?.value || "").trim();

// Metadata of the sounded link as the backend expects it (SoundingMetadata).
// ts_unix 0 = stamped by the backend.
export function readLinkMetadata() {
  return {
    tx_callsign: val("sounder-tx-call").toUpperCase(),
    rx_callsign: val("sounder-rx-call").toUpperCase(),
    relay: val("sounder-relay"),
    tx_rig: val("sounder-tx-rig"),
    rx_rig: val("sounder-rx-rig"),
    notes: val("sounder-notes"),
    ts_unix: 0,
  };
}

// Fill the empty fields from the station settings; never overwrite what the
// operator typed for this sounding.
export function fillLinkForm() {
  const setIfEmpty = (id, v) => {
    const el = document.getElementById(id);
    if (el && !el.value && v) el.value = v;
  };
  setIfEmpty("sounder-tx-call", currentSettings.callsign || "");
  setIfEmpty("sounder-tx-rig", currentSettings.tx_rig || "");
  setIfEmpty("sounder-rx-rig", currentSettings.rx_rig || "");
  const relay = document.getElementById("sounder-relay");
  if (relay) fillRelaySelect(relay, relay.value || currentSettings.relay || "");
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

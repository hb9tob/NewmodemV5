// On-air indicator: a red "TX" chip in the top bar, seen from every tab,
// while anything transmits: a TX burst, the Pluto Tune carrier, the sounder
// probe. Each owner reports its state with emit("onair", source, active).
import { on } from "./bus.js";
import { t } from "../i18n.js";
import { currentSettings } from "./state.js";

const active = new Set();

function render() {
  const chip = document.getElementById("onair-chip");
  const on = active.size > 0;
  document.querySelector(".top-bar")?.classList.toggle("on-air", on);
  if (!chip) return;
  chip.hidden = !on;
  if (!on) return;
  // The Tune carrier is always the Pluto; a burst or probe uses the TX device.
  const pluto = active.has("tune") ||
    (currentSettings.tx_device || "").startsWith("pluto:");
  chip.textContent = pluto ? t("topbar.onair_pluto") : t("topbar.onair");
}

export function setupOnAir() {
  on("onair", (source, isOn) => {
    if (isOn) active.add(source);
    else active.delete(source);
    render();
  });
}

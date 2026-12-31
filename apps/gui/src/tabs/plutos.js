// Settings tab — the Plutos of the station: addresses typed by the operator
// or found by a search, each with a name of its own. Kept in
// `currentSettings.sdr_settings.plutos` (settings.rs, PlutoList).
import { invoke } from "../lib/ipc.js";
import { t } from "../i18n.js";
import { currentSettings } from "../lib/state.js";
import { isBackendEnabled } from "../lib/sdr.js";
import { on, emit } from "../lib/bus.js";

function plutoList() {
  if (!currentSettings.sdr_settings) currentSettings.sdr_settings = { backends: {} };
  const sdr = currentSettings.sdr_settings;
  if (!sdr.plutos) sdr.plutos = { auto_discovery: true, devices: [] };
  return sdr.plutos;
}

/// URIs of the Plutos selected for RX or TX, in every channel family.
function plutosInUse() {
  const channels = [currentSettings, ...Object.values(currentSettings.other_channels || {})];
  const uris = channels
    .flatMap((c) => [c.rx_device, c.tx_device])
    .filter((d) => (d || "").startsWith("pluto:"))
    .map((d) => d.slice("pluto:".length));
  return [...new Set(uris)];
}

function addPlutos(uris, name = "") {
  const { devices } = plutoList();
  const added = uris.filter((uri) => !devices.some((d) => d.uri === uri));
  for (const uri of added) devices.push({ uri, name });
  return added.length;
}

function showStatus(text, warn = false) {
  const el = document.getElementById("pluto-status");
  if (!el) return;
  el.textContent = text;
  el.classList.toggle("warn", warn);
}

/// Save, then show the change here and in the device lists.
async function commit() {
  renderPlutoPanel();
  try {
    await invoke("save_settings", { settings: currentSettings });
  } catch (err) {
    showStatus(t("status.error_prefix", { err }), true);
    return;
  }
  emit("sdr:reload-devices");
}

function plutoRow(entry) {
  const row = document.createElement("div");
  row.className = "pluto-list-row";
  const name = document.createElement("input");
  name.type = "text";
  name.maxLength = 40;
  name.value = entry.name || "";
  name.placeholder = t("settings.pluto_name");
  name.setAttribute("aria-label", t("settings.pluto_name"));
  name.addEventListener("change", () => {
    entry.name = name.value.trim();
    showStatus("");
    commit();
  });
  const address = document.createElement("span");
  address.className = "pluto-list-address";
  address.textContent = entry.uri.replace(/^ip:/, "");
  const del = document.createElement("button");
  del.type = "button";
  del.className = "cascade-row-del";
  del.textContent = "✕";
  del.title = t("settings.pluto_remove");
  del.addEventListener("click", () => {
    if (plutosInUse().includes(entry.uri) && !confirm(t("settings.pluto_remove_in_use"))) return;
    const list = plutoList();
    list.devices = list.devices.filter((d) => d.uri !== entry.uri);
    showStatus("");
    commit();
  });
  row.append(name, address, del);
  return row;
}

export function renderPlutoPanel() {
  const panel = document.getElementById("pluto-panel");
  if (!panel) return;
  panel.hidden = !isBackendEnabled("pluto");
  if (panel.hidden) return;
  const list = plutoList();
  document.getElementById("pluto-auto-discovery").checked = list.auto_discovery;
  const host = document.getElementById("pluto-list");
  host.innerHTML = "";
  if (list.devices.length === 0) {
    const empty = document.createElement("span");
    empty.className = "tx-hint";
    empty.textContent = t("settings.pluto_list_empty");
    host.appendChild(empty);
  }
  for (const entry of list.devices) host.appendChild(plutoRow(entry));
}

async function addTyped() {
  const address = document.getElementById("pluto-add-address");
  const name = document.getElementById("pluto-add-name");
  let uri;
  try {
    uri = await invoke("pluto_uri", { address: address.value });
  } catch (_) {
    showStatus(t("settings.pluto_bad_address"), true);
    return;
  }
  if (addPlutos([uri], name.value.trim()) === 0) {
    showStatus(t("settings.pluto_already_listed"), true);
    return;
  }
  address.value = "";
  name.value = "";
  showStatus("");
  await commit();
}

async function discover(ev) {
  const btn = ev.currentTarget;
  btn.disabled = true;
  showStatus(t("settings.pluto_searching"));
  try {
    const known = plutoList().devices.map((d) => d.uri);
    const added = addPlutos(await invoke("discover_plutos", { known }));
    showStatus(added > 0
      ? t("settings.pluto_added", { count: added })
      : t("settings.pluto_none_missing"));
    if (added > 0) await commit();
  } catch (err) {
    showStatus(t("status.error_prefix", { err }), true);
  } finally {
    btn.disabled = false;
  }
}

export function setupPlutoPanel() {
  // The Pluto backend was enabled or disabled, or the list changed.
  on("sdr:reload-devices", renderPlutoPanel);
  document.addEventListener("langchange", renderPlutoPanel);
  document.getElementById("pluto-auto-discovery").addEventListener("change", (ev) => {
    plutoList().auto_discovery = ev.target.checked;
    // Without the search, a Pluto in use would leave the device lists.
    if (!ev.target.checked) addPlutos(plutosInUse());
    showStatus("");
    commit();
  });
  document.getElementById("pluto-add-btn").addEventListener("click", addTyped);
  for (const id of ["pluto-add-address", "pluto-add-name"]) {
    document.getElementById(id).addEventListener("keydown", (ev) => {
      if (ev.key === "Enter") addTyped();
    });
  }
  document.getElementById("pluto-discover-btn").addEventListener("click", discover);
}

// Radio tab, QO-100: frequency memories, one button each. The first is fixed
// (the calling frequency); the others are the operator's, kept in
// `currentSettings.qo100_memories` as sky frequencies.
import { t } from "../i18n.js";
import { currentSettings } from "../lib/state.js";
import { on, emit } from "../lib/bus.js";
import { showToast } from "../lib/dom.js";
import { QO100_CALL_HZ } from "../lib/sdr.js";
import { currentRadioHz, tuneRadioTo, QO100_BEACON_LOWER_HZ, QO100_BEACON_UPPER_HZ } from "./radio.js";

const CALL_NAME = "NM CQ";

let editing = false; // the next press on a memory changes it
let edited = null; // memory in the form, null for a new one

const el = (id) => document.getElementById(id);
const mhz = (hz) => (hz / 1e6).toFixed(6);

function memories() {
  if (!Array.isArray(currentSettings.qo100_memories)) currentSettings.qo100_memories = [];
  return currentSettings.qo100_memories;
}

function memoryButton(name, hz, onPress) {
  const b = document.createElement("button");
  b.type = "button";
  b.className = "radio-memory";
  b.textContent = name;
  b.title = `${mhz(hz)} MHz`;
  b.addEventListener("click", onPress);
  return b;
}

function render() {
  const host = el("radio-memory-list");
  host.innerHTML = "";
  const call = memoryButton(CALL_NAME, QO100_CALL_HZ, () => tuneRadioTo(QO100_CALL_HZ));
  call.classList.add("fixed");
  call.disabled = editing;
  host.appendChild(call);
  for (const m of memories()) {
    host.appendChild(memoryButton(m.name, m.freq_hz, () => {
      if (editing) openForm(m);
      else tuneRadioTo(m.freq_hz);
    }));
  }
  const edit = el("radio-memory-edit");
  edit.hidden = memories().length === 0;
  edit.classList.toggle("active", editing);
  el("radio-memories").classList.toggle("editing", editing);
}

function openForm(memory) {
  edited = memory;
  el("radio-memory-name").value = memory ? memory.name : "";
  el("radio-memory-freq").value = mhz(memory ? memory.freq_hz : currentRadioHz());
  el("radio-memory-delete").hidden = !memory;
  el("radio-memories").hidden = true;
  el("radio-memory-form").hidden = false;
  el("radio-memory-name").focus();
}

function closeForm() {
  edited = null;
  editing = false;
  el("radio-memory-form").hidden = true;
  el("radio-memories").hidden = false;
  render();
}

function store() {
  const hz = Math.round(parseFloat(el("radio-memory-freq").value) * 1e6);
  if (!(hz >= QO100_BEACON_LOWER_HZ && hz <= QO100_BEACON_UPPER_HZ)) {
    showToast(t("radio.memory_bad_freq"));
    return;
  }
  const name = el("radio-memory-name").value.trim() || (hz / 1e6).toFixed(3);
  if (edited) Object.assign(edited, { name, freq_hz: hz });
  else memories().push({ name, freq_hz: hz });
  closeForm();
  emit("settings:persist");
}

export function setupMemories() {
  el("radio-memory-add").addEventListener("click", () => openForm(null));
  el("radio-memory-edit").addEventListener("click", () => {
    editing = !editing;
    render();
  });
  el("radio-memory-save").addEventListener("click", store);
  el("radio-memory-cancel").addEventListener("click", closeForm);
  el("radio-memory-delete").addEventListener("click", () => {
    currentSettings.qo100_memories = memories().filter((m) => m !== edited);
    closeForm();
    emit("settings:persist");
  });
  for (const id of ["radio-memory-name", "radio-memory-freq"]) {
    el(id).addEventListener("keydown", (ev) => {
      if (ev.key === "Enter") store();
      else if (ev.key === "Escape") closeForm();
    });
  }
  // The settings object is a new one after a change of family.
  on("family:changed", closeForm);
  closeForm();
}

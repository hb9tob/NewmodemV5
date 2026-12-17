// Shared layer — generic DOM helpers. No app state, no Tauri, imports
// nothing. Leaf of the module graph.

export function getSelectedBackendId(selectId) {
  const sel = document.getElementById(selectId);
  if (!sel) return null;
  const opt = sel.options[sel.selectedIndex];
  if (!opt || !opt.dataset) return null;
  const b = opt.dataset.backend;
  return (b && b !== "audio") ? b : null;
}

export function makeRow() {
  const r = document.createElement("div");
  r.className = "pluto-row";
  return r;
}

export function makeFieldLabel(text) {
  const s = document.createElement("span");
  s.className = "pluto-field-label";
  s.textContent = text;
  return s;
}

export function rxIsRunning() {
  const stopBtn = document.getElementById("btn-stop");
  return !!(stopBtn && !stopBtn.disabled);
}

let toastTimer = null;

/// Short message over the page, gone after `durationMs`.
export function showToast(text, durationMs = 5000) {
  if (!text) return;
  let el = document.getElementById("toast");
  if (!el) {
    el = document.createElement("div");
    el.id = "toast";
    el.className = "toast";
    document.body.appendChild(el);
  }
  el.textContent = text;
  // Force reflow so the fade-in transition runs again on rapid
  // re-show (e.g. user taps TX twice in a row).
  void el.offsetWidth;
  el.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("show"), durationMs);
}

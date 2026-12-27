import { savedLang, setLang, t } from "./i18n.js";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

const LOG_LINES = 400;
const CLIPPING = 0.99;
const CLIPPING_SHOWN_MS = 10_000;
const SCOPE_SHOWN_MS = 3000;

let station = null; // from `load`
let running = false;
let status = null;
let ended = null;
let error = null;
let progress = null;
let scope = null;
let scopeTimer = 0;
let busy = false; // something is being received
let clippedAt = -Infinity;

// ---- State ----

const db = (v) => (v > 0 ? "+" : "") + v.toFixed(1);

function phase() {
  if (!running) return null;
  if (!status || !status.peer) return "idle";
  if (status.closing) return "closing";
  return status.up ? "up" : "calling";
}

function light(group, step) {
  for (const el of $(group).children) el.classList.toggle("on", el.dataset.step === step);
}

function headline(p) {
  if (!p) return t("head.stopped");
  const key = p === "calling" && !status.caller ? "called" : p;
  return t(`head.${key}`, { peer: status?.peer });
}

function detail() {
  if (status?.peer) {
    if (status.tries > 0) {
      return t("detail.tries", { n: status.tries, max: status.tries_max });
    }
    if (!status.up && status.round > 0) return t("detail.round", { n: status.round });
    return "";
  }
  return ended ? t(`ended.${ended}`) : "";
}

function mode(id, m) {
  $(id).textContent = !m ? "-" : m.name === "slices" ? t("mode.slices") : m.name;
  $(`${id}-mer`).textContent = m && m.mer_db !== null ? `MER ${m.mer_db.toFixed(1)} dB` : "";
}

function warnings() {
  const list = [];
  if (error) list.push([error, true]);
  if (ended === "too_loud" || ended === "peer_too_loud") list.push([t(`warn.${ended}`), true]);
  else if (running && status && status.level_dbfs <= station.level_warning) {
    list.push([t("warn.low", { level: db(status.level_dbfs) }), false]);
  }
  if (performance.now() - clippedAt < CLIPPING_SHOWN_MS) list.push([t("warn.clipping"), false]);
  const text = JSON.stringify(list);
  if ($("warnings").dataset.shown === text) return;
  $("warnings").dataset.shown = text;
  $("warnings").replaceChildren(
    ...list.map(([line, bad]) => {
      const el = document.createElement("div");
      el.textContent = line;
      el.classList.toggle("bad", bad);
      return el;
    }),
  );
}

function render() {
  const p = phase();
  const doing = p && p !== "idle" ? status.doing : p && "quiet";
  $("btn-run").textContent = t(running ? "btn.stop" : "btn.start");
  $("btn-abort").disabled = !p || p === "idle";
  $("btn-settings").disabled = Boolean(p) && p !== "idle";
  $("headline").textContent = headline(p);
  $("detail").textContent = detail();
  light("phases", p);
  light("turns", doing);
  $("lamp-ptt").classList.toggle("on", doing === "sending");
  mode("receives", running ? status?.receives : null);
  mode("sends", running ? status?.sends : null);
  const level = running ? status?.level_dbfs : undefined;
  $("level").textContent = level === undefined ? "-" : `${db(level)} dBFS`;
  const bar = $("level-bar");
  bar.style.width = `${level === undefined ? 0 : 100 * (1 - level / station.level_min)}%`;
  bar.classList.toggle("warn", level <= station?.level_warning);
  warnings();
}

function transfer() {
  const p = progress;
  const share = (id, n, all) => {
    $(id).style.width = `${all ? (100 * n) / all : 0}%`;
  };
  share("confirmed-bar", p?.confirmed, p?.to_send);
  share("sent-bar", p?.sent - p?.confirmed, p?.to_send);
  share("received-bar", p?.received, p?.to_receive);
  $("send-count").textContent = p?.to_send
    ? t("cw.sent", { n: p.sent, all: p.to_send, left: p.to_send - p.sent, ok: p.confirmed })
    : "-";
  let received = "-";
  if (p?.to_receive) {
    const left = p.to_receive - p.received;
    received = t("cw.received", { n: p.received, all: p.to_receive, left });
  } else if (p?.received) received = t("cw.received_unknown", { n: p.received });
  $("receive-count").textContent = received + (p?.more ? t("cw.more") : "");
}

function peak(v) {
  const level = 20 * Math.log10(Math.max(v, 1e-5));
  $("peak").textContent = level < -90 ? t("set.none") : `${db(level)} dBFS`;
  const bar = $("peak-bar");
  bar.style.width = `${Math.max(0, Math.min(100, 100 + (100 * level) / 60))}%`;
  bar.classList.toggle("bad", v >= CLIPPING);
  if (v >= CLIPPING) clippedAt = performance.now();
  warnings();
}

function log(line) {
  const el = $("log");
  const end = el.scrollTop + el.clientHeight > el.scrollHeight - 20;
  el.append(`${line}\n`);
  while (el.childNodes.length > LOG_LINES) el.firstChild.remove();
  if (end) el.scrollTop = el.scrollHeight;
}

// ---- Constellation ----

// Erased after a while without anything received.
function expire() {
  clearTimeout(scopeTimer);
  if (!scope || busy) return;
  scopeTimer = setTimeout(() => {
    scope = null;
    draw();
  }, SCOPE_SHOWN_MS);
}

function draw() {
  const canvas = $("constellation");
  const ratio = window.devicePixelRatio || 1;
  const box = canvas.getBoundingClientRect();
  const [w, h] = [Math.round(box.width * ratio), Math.round(box.height * ratio)];
  if (canvas.width !== w || canvas.height !== h) [canvas.width, canvas.height] = [w, h];
  const ctx = canvas.getContext("2d");
  ctx.clearRect(0, 0, w, h);
  ctx.strokeStyle = "#3a3a3a";
  ctx.beginPath();
  ctx.moveTo(w / 2, 0);
  ctx.lineTo(w / 2, h);
  ctx.moveTo(0, h / 2);
  ctx.lineTo(w, h / 2);
  ctx.stroke();
  $("scope-label").textContent = scope
    ? `${scope.profile ?? t("scope.short")}, ${scope.mer_db.toFixed(1)} dB`
    : "";
  if (!scope?.symbols.length) return;
  // Scale on the outer ring, a few stray points aside.
  const radii = scope.symbols.map(([x, y]) => Math.hypot(x, y)).sort((a, b) => a - b);
  const outer = Math.max(1, radii[Math.floor(0.98 * (radii.length - 1))]);
  const scale = Math.min(w, h) / 2 / (1.25 * outer);
  ctx.fillStyle = "rgba(129, 212, 250, 0.85)";
  for (const [x, y] of scope.symbols) {
    ctx.beginPath();
    ctx.arc(w / 2 + x * scale, h / 2 - y * scale, 1.6 * ratio, 0, 2 * Math.PI);
    ctx.fill();
  }
}

// ---- Settings ----

// `items`: [{ name, label }]; a chosen name no longer listed is kept, marked absent.
function options(id, items, chosen, none) {
  const all = items.some((d) => d.name === chosen) || !chosen
    ? items
    : [...items, { name: chosen, label: t("set.absent", { name: chosen }) }];
  $(id).replaceChildren(new Option(none, ""), ...all.map((d) => new Option(d.label, d.name)));
  $(id).value = chosen;
}

async function lists(input, output, port) {
  const d = await invoke("list_devices");
  options("input", d.inputs, input, t("set.choose"));
  options("output", d.outputs, output, t("set.choose"));
  options("ptt-port", d.ports.map((p) => ({ name: p, label: p })), port, t("set.none"));
}

function formError(e) {
  $("form-error").textContent = e ? t(String(e)) : "";
}

async function openSettings() {
  const s = station.settings;
  formError(null);
  $("path").textContent = station.path;
  $("ptt-line").value = s.ptt?.line ?? "rts";
  $("ptt-low").checked = s.ptt?.active_low ?? false;
  $("ptt-guard").value = s.ptt?.guard_ms ?? 50;
  $("level-start").value = s.level_dbfs;
  $("preemphasis").checked = s.preemphasis;
  $("keydown").value = s.max_keydown_s;
  $("opening").value = s.opening_s;
  $("port").value = s.port;
  if (!$("settings").open) $("settings").showModal();
  await lists(s.input, s.output, s.ptt?.port ?? "").catch(formError);
}

function edited() {
  const port = $("ptt-port").value;
  return {
    ...station.settings,
    input: $("input").value,
    output: $("output").value,
    level_dbfs: $("level-start").valueAsNumber,
    preemphasis: $("preemphasis").checked,
    max_keydown_s: $("keydown").valueAsNumber,
    opening_s: $("opening").valueAsNumber,
    port: $("port").valueAsNumber,
    ptt: port
      ? {
          port,
          line: $("ptt-line").value,
          active_low: $("ptt-low").checked,
          guard_ms: $("ptt-guard").valueAsNumber,
        }
      : null,
  };
}

async function save(event) {
  event.preventDefault();
  formError(null);
  const settings = edited();
  try {
    await begin("save", { settings });
    station.settings = settings;
    $("settings").close();
  } catch (e) {
    formError(e);
  }
}

async function testPtt() {
  formError(null);
  if (!$("form").reportValidity()) return;
  $("btn-ptt").disabled = true;
  await invoke("test_ptt", { settings: edited() }).catch(formError);
  $("btn-ptt").disabled = false;
}

// ---- Running ----

// `running` follows the events: `ready` and `stopped`.
async function begin(command, args) {
  error = ended = null;
  await invoke(command, args);
}

async function run() {
  try {
    if (running) await invoke("stop");
    else await begin("start");
  } catch (e) {
    error = t(String(e));
  }
  render();
}

function update({ payload: u }) {
  switch (u.kind) {
    case "ready":
      running = true;
      break;
    case "stopped":
      running = false;
      status = progress = null;
      busy = false;
      expire();
      transfer();
      $("lamp-host").classList.remove("on");
      if (u.error) error = t("err.stopped", { why: u.error });
      break;
    case "status":
      if (u.peer && !status?.peer) ended = null;
      status = u;
      break;
    case "ended":
      ended = u.why;
      break;
    case "host":
      $("lamp-host").classList.toggle("on", u.on);
      return;
    case "log":
      return log(u.line);
    case "peak":
      return peak(u.peak);
    case "progress":
      progress = u;
      return transfer();
    case "busy":
      busy = u.on;
      return expire();
    case "scope":
      scope = u;
      expire();
      return draw();
  }
  render();
}

async function main() {
  $("lang").value = savedLang();
  await setLang(savedLang());
  $("lang").onchange = async () => {
    await setLang($("lang").value);
    render();
    transfer();
    draw();
  };
  $("btn-run").onclick = run;
  $("btn-abort").onclick = () => invoke("abort");
  $("btn-settings").onclick = openSettings;
  $("btn-cancel").onclick = () => $("settings").close();
  $("btn-refresh").onclick = () =>
    lists($("input").value, $("output").value, $("ptt-port").value).catch(formError);
  $("btn-ptt").onclick = testPtt;
  $("form").onsubmit = save;
  window.addEventListener("resize", draw);
  await listen("update", update);
  try {
    station = await invoke("load");
  } catch (e) {
    $("headline").textContent = String(e);
    for (const b of document.querySelectorAll("header button")) b.disabled = true;
    return;
  }
  $("name").textContent = station.name;
  ({ running, status } = station);
  render();
  transfer();
  draw();
  if (!station.settings.input || !station.settings.output) openSettings();
  else if (!running) run();
}

main();

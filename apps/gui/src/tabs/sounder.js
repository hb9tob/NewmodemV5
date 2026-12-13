// Sounder (Channel tab) — emit the standard probe, capture and analyse the RX
// side, plot the response (SVG), propose the TX level (sweet spot − 2 dB) and
// store it for this station, POST the signature to the collector. The TX
// side sends the probe with no link data (it does not know its receivers);
// the RX side adds what its operator knows of the link (channel.js): the
// relay and both rigs are required before analysing, the rest is optional.
import { invoke, openExternalUrl } from "../lib/ipc.js";
import { t } from "../i18n.js";
import { currentSettings, setSettings } from "../lib/state.js";
import { getSelectedBackendId } from "../lib/dom.js";
import { now, fmtNumOrDash } from "../lib/format.js";
import { emit } from "../lib/bus.js";
import { pauseRx, resumeRx } from "../lib/capture.js";
import { readLinkMetadata, missingLinkFields } from "./channel.js";
import { renderStationLevels } from "./settings.js";

export function setSounderStatus(id, text, level) {
  const el = document.getElementById(id);
  if (!el) return;
  el.textContent = text;
  el.classList.remove("ok", "err");
  if (level === "ok") el.classList.add("ok");
  else if (level === "err") el.classList.add("err");
}

// Last analysis or loaded signature: { report, wavPath }.
export let lastSounderResult = null;

// RX paused for the probe TX (half-duplex), restarted when it ends.
let rxPausedForProbe = false;

async function resumeRxAfterProbe() {
  const paused = rxPausedForProbe;
  rxPausedForProbe = false;
  await resumeRx(paused);
}

export async function runSounderTxEmit() {
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  const txDevice = ((currentSettings && currentSettings.tx_device) || "").trim();
  if (!txDevice) {
    setSounderStatus("sounder-tx-status", t("sounder.tx_pick_in_settings"), "err");
    return;
  }
  const btn = document.getElementById("sounder-tx-emit");
  if (btn) {
    btn.disabled = true;
    btn.textContent = t("sounder.tx_emitting");
  }
  setSounderStatus("sounder-tx-status", t("sounder.preparing"));
  if (!currentSettings.full_duplex_enabled) rxPausedForProbe = await pauseRx();
  try {
    const res = await invoke("sounding_tx_emit", { txDevice });
    emit("onair", "probe", true);
    setSounderStatus("sounder-tx-status", t("sounder.emitting_s", { s: res.duration_s.toFixed(0) }));
  } catch (err) {
    restoreEmitButton();
    setSounderStatus("sounder-tx-status", t("status.error_prefix", { err }), "err");
    await resumeRxAfterProbe();
  }
}

function restoreEmitButton() {
  const btn = document.getElementById("sounder-tx-emit");
  if (!btn) return;
  btn.disabled = false;
  btn.textContent = t("channel.sounder_tx_emit");
}

// Probe playback events (sounder_ prefix, see sounder_cmd.rs).
export function onSounderTxDone(ok, payload) {
  emit("onair", "probe", false);
  restoreEmitButton();
  resumeRxAfterProbe();
  if (ok) {
    setSounderStatus("sounder-tx-status", t("sounder.done_at", { time: now() }), "ok");
  } else {
    const err = payload && payload.message ? payload.message : String(payload);
    setSounderStatus("sounder-tx-status", t("status.error_prefix", { err }), "err");
  }
}

export async function runSounderAnalyze() {
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  const capture = (document.getElementById("sounder-an-capture")?.value || "").trim();
  if (!capture) {
    setSounderStatus("sounder-an-status", t("sounder.no_capture"), "err");
    return;
  }
  const metadata = readLinkMetadata();
  const missing = missingLinkFields(metadata);
  if (missing.length) {
    const fields = missing.map((k) => t(k)).join(", ");
    setSounderStatus("sounder-an-status", t("sounder.link_missing", { fields }), "err");
    return;
  }
  setSounderStatus("sounder-an-status", t("sounder.analyzing"));
  try {
    const report = await invoke("sounding_analyze", {
      captureWav: capture,
      metadata,
    });
    showReport(report, capture);
    setSounderStatus("sounder-an-status", `OK ${now()}`, "ok");
  } catch (err) {
    setSounderStatus("sounder-an-status", t("status.error_prefix", { err }), "err");
  }
}

function showReport(report, wavPath) {
  const sig = report.signature;
  lastSounderResult = { report, wavPath };
  const d = sig.derived || {};
  const set = (id, text) => {
    const el = document.getElementById(id);
    if (el) el.textContent = text;
  };
  set("sd-snr", fmtNumOrDash(d.snr_est_db, 2));
  set("sd-ip3", fmtNumOrDash(d.ip3_dbfs, 2));
  set("sd-p1db", fmtNumOrDash(d.p1db_dbfs, 2));
  set("sd-sweet", fmtNumOrDash(d.sweet_spot_dbfs, 2));
  set("sd-bw", d.bw_3db_hz && d.bw_3db_hz[1] > 0
    ? `${Math.round(d.bw_3db_hz[0])}–${Math.round(d.bw_3db_hz[1])}`
    : "—");
  set("sd-gd", fmtNumOrDash(d.group_delay_peak_us, 0));
  set("sd-noise", fmtNumOrDash(d.noise_floor_dbfs, 2));
  set("sd-d50", fmtNumOrDash(d.delay_spread_50_us, 0));
  set("sd-d90", fmtNumOrDash(d.delay_spread_90_us, 0));
  set("sd-mp50", fmtNumOrDash(d.multipath_delay_50_us, 0));
  set("sd-mp90", fmtNumOrDash(d.multipath_delay_90_us, 0));
  set("sd-smear", fmtNumOrDash(d.ota_smear_us, 0));
  set("sd-echo", fmtNumOrDash(d.strongest_echo_dbc, 1));
  set("sd-anchor", sig.capture_anchor_sample != null ? String(sig.capture_anchor_sample) : "—");
  set("sounder-an-signature-path", t("sounder.signature_written_path", {
    n: sig.measurements?.length ?? 0,
    path: report.signature_path,
  }));
  const v = sig.verdict || {};
  const vEl = document.getElementById("sd-verdict");
  if (vEl) {
    vEl.textContent = v.message || "—";
    vEl.classList.remove("ok", "warn");
    if ((v.message || "").includes("OK")) vEl.classList.add("ok");
    else if ((v.message || "").includes("⚠")) vEl.classList.add("warn");
  }
  // Proposed TX level for the TX station of this sounding.
  const m = sig.metadata || {};
  const proposed = report.proposed_tx_level_dbfs;
  set("sd-reco-station", t("sounder.reco_station", {
    call: m.tx_callsign || "?", rig: m.tx_rig || "?", relay: m.relay || "?",
  }));
  set("sd-reco-level", proposed != null ? proposed.toFixed(1) : "—");
  set("sd-reco-hint", proposed != null
    ? t("sounder.reco_hint", { sweet: fmtNumOrDash(v.sweet_spot_dbfs ?? d.sweet_spot_dbfs, 1), margin: report.margin_db })
    : t("sounder.reco_none"));
  const store = document.getElementById("sd-reco-store");
  if (store) store.disabled = proposed == null;
  const sendBtn = document.getElementById("sd-collector-send");
  if (sendBtn) sendBtn.disabled = false;
  setSounderStatus("sd-collector-status", "");
  const res = document.getElementById("sounder-an-results");
  if (res) res.hidden = false;
  try {
    renderSounderPlots(sig);
  } catch (plotErr) {
    console.error("renderSounderPlots", plotErr);
  }
}

export async function runSounderStoreLevel() {
  if (!lastSounderResult) return;
  const { report } = lastSounderResult;
  const sig = report.signature;
  if (report.proposed_tx_level_dbfs == null) return;
  const sweet = sig.verdict && Number.isFinite(sig.verdict.sweet_spot_dbfs)
    ? sig.verdict.sweet_spot_dbfs
    : (sig.derived ? sig.derived.sweet_spot_dbfs : null);
  try {
    const saved = await invoke("store_tx_level", {
      txLevelDbfs: report.proposed_tx_level_dbfs,
      sweetSpotDbfs: Number.isFinite(sweet) ? sweet : null,
    });
    setSettings(saved);
    renderStationLevels();
    emit("tx:refresh-estimate");
    setSounderStatus("sounder-an-status", t("sounder.level_stored", {
      db: report.proposed_tx_level_dbfs.toFixed(1),
    }), "ok");
  } catch (err) {
    setSounderStatus("sounder-an-status", t("status.error_prefix", { err }), "err");
  }
}

export async function runSounderCollectorSend() {
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  if (!lastSounderResult) return;
  const btn = document.getElementById("sd-collector-send");
  const wavChk = document.getElementById("sd-collector-with-wav");
  const setStatus = (msg, kind) => setSounderStatus("sd-collector-status", msg, kind);
  const callsign = (currentSettings && currentSettings.callsign || "").trim();
  if (!callsign) {
    setStatus(t("status.callsign_empty"), "err");
    return;
  }
  const collectorUrl = (currentSettings && currentSettings.collector_url || "").trim();
  if (!collectorUrl) {
    setStatus(t("status.collector_url_empty"), "err");
    return;
  }
  const withWav = !!(wavChk && wavChk.checked);
  if (btn) btn.disabled = true;
  setStatus(t("sounder.sending"));
  try {
    const locator = (currentSettings && currentSettings.locator || "").trim();
    // Relay and rigs travel inside the signature (validated at analysis).
    const res = await invoke("submit_sounding", {
      args: {
        wav_path: lastSounderResult.wavPath || "",
        callsign,
        collector_url: collectorUrl,
        signature_json: JSON.stringify(lastSounderResult.report.signature),
        locator: locator || null,
        profile: "fm",
        include_wav: withWav,
      },
    });
    const link = `${collectorUrl.replace(/\/+$/, "")}${res.url || ""}`;
    setStatus(`OK ${(res.bytes_uploaded / 1024).toFixed(0)} KiB — ${link}`, "ok");
    try {
      await openExternalUrl(link);
    } catch (_) {
      /* the URL is shown in the status line anyway */
    }
  } catch (err) {
    setStatus(t("status.error_prefix", { err }), "err");
  } finally {
    if (btn) btn.disabled = false;
  }
}

export let sounderRxRecording = false;

export let sounderRxLiveTap = false;

// RX paused for a sound-card capture, restarted when the capture stops.
let rxPausedForCapture = false;

export async function runSounderRxCaptureToggle() {
  if (!window.__TAURI__ || !window.__TAURI__.core) return;
  const btn = document.getElementById("sounder-rx-capture-toggle");
  const analyseBtn = document.getElementById("sounder-an-run");
  if (!sounderRxRecording) {
    const deviceName = document.getElementById("rx-device-select")?.value || "";
    // An SDR receiver already running is exclusive: tap its live audio via
    // the raw-capture tee instead of opening the device a second time.
    const rxStopBtn = document.getElementById("btn-stop");
    const rxRunning = rxStopBtn && !rxStopBtn.disabled;
    const tapLive = rxRunning && getSelectedBackendId("rx-device-select") !== null;
    if (!tapLive && !deviceName) {
      setSounderStatus("sounder-an-status", t("sounder.pick_rx_card"), "err");
      return;
    }
    // A sound-card capture needs the device: the RX is paused meanwhile.
    if (!tapLive) rxPausedForCapture = await pauseRx();
    try {
      const path = tapLive
        ? await invoke("start_raw_recording")
        : await invoke("sounding_rx_start_capture", { deviceName });
      sounderRxLiveTap = tapLive;
      sounderRxRecording = true;
      const captureInput = document.getElementById("sounder-an-capture");
      if (captureInput) captureInput.value = path;
      if (btn) {
        btn.textContent = t("channel.sounder_capture_stop");
        btn.classList.add("recording");
      }
      if (analyseBtn) analyseBtn.disabled = true;
      setSounderStatus("sounder-an-status", t("sounder.capture_in_progress"));
    } catch (err) {
      setSounderStatus("sounder-an-status", t("status.error_prefix", { err }), "err");
      await resumeRx(rxPausedForCapture);
      rxPausedForCapture = false;
    }
  } else {
    try {
      const info = sounderRxLiveTap
        ? await invoke("stop_raw_recording")
        : await invoke("sounding_rx_stop_capture");
      sounderRxRecording = false;
      const captureInput = document.getElementById("sounder-an-capture");
      if (captureInput) captureInput.value = info.path;
      if (btn) {
        btn.textContent = t("channel.sounder_capture_start");
        btn.classList.remove("recording");
      }
      if (analyseBtn) analyseBtn.disabled = false;
      setSounderStatus("sounder-an-status", t("sounder.capture_analyzing", { s: info.duration_sec.toFixed(0) }));
      const paused = rxPausedForCapture;
      rxPausedForCapture = false;
      await resumeRx(paused);
      await runSounderAnalyze();
    } catch (err) {
      setSounderStatus("sounder-an-status", t("status.error_prefix", { err }), "err");
    }
  }
}

export function svgXY(svgId, points, opts) {
  const svg = document.getElementById(svgId);
  if (!svg) return;
  while (svg.firstChild) svg.removeChild(svg.firstChild);
  if (!points || points.length === 0) return;
  const o = Object.assign(
    {
      w: 360,
      h: 220,
      padL: 38,
      padR: 12,
      padT: 12,
      padB: 28,
      xMin: null,
      xMax: null,
      yMin: null,
      yMax: null,
      xLabel: "",
      yLabel: "",
      diagonal: false,
      sweet: null,
      secondary: null, // [[x, y], …]
    },
    opts,
  );
  let xMin = o.xMin,
    xMax = o.xMax,
    yMin = o.yMin,
    yMax = o.yMax;
  if (xMin === null) xMin = Math.min(...points.map((p) => p[0]));
  if (xMax === null) xMax = Math.max(...points.map((p) => p[0]));
  if (yMin === null) yMin = Math.min(...points.map((p) => p[1]));
  if (yMax === null) yMax = Math.max(...points.map((p) => p[1]));
  if (o.secondary && o.secondary.length) {
    yMin = Math.min(yMin, ...o.secondary.map((p) => p[1]));
    yMax = Math.max(yMax, ...o.secondary.map((p) => p[1]));
  }
  if (xMin === xMax) xMax = xMin + 1;
  if (yMin === yMax) yMax = yMin + 1;
  // Add 5% margin so traces don't kiss the axes.
  const dy = yMax - yMin;
  yMin -= dy * 0.05;
  yMax += dy * 0.05;

  const plotW = o.w - o.padL - o.padR;
  const plotH = o.h - o.padT - o.padB;
  const sx = (x) => o.padL + ((x - xMin) / (xMax - xMin)) * plotW;
  const sy = (y) => o.padT + (1 - (y - yMin) / (yMax - yMin)) * plotH;

  const NS = "http://www.w3.org/2000/svg";
  const mk = (tag, attrs, text) => {
    const el = document.createElementNS(NS, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    if (text != null) el.textContent = text;
    return el;
  };

  // Grid + axes (5 vertical, 4 horizontal ticks).
  for (let i = 0; i <= 5; i++) {
    const x = sx(xMin + (i / 5) * (xMax - xMin));
    svg.appendChild(
      mk("line", { class: "grid", x1: x, y1: o.padT, x2: x, y2: o.padT + plotH }),
    );
    svg.appendChild(
      mk(
        "text",
        { class: "label", x: x, y: o.padT + plotH + 12, "text-anchor": "middle" },
        (xMin + (i / 5) * (xMax - xMin)).toFixed(
          Math.abs(xMax - xMin) > 50 ? 0 : 1,
        ),
      ),
    );
  }
  for (let i = 0; i <= 4; i++) {
    const y = sy(yMin + (i / 4) * (yMax - yMin));
    svg.appendChild(
      mk("line", { class: "grid", x1: o.padL, y1: y, x2: o.padL + plotW, y2: y }),
    );
    svg.appendChild(
      mk(
        "text",
        { class: "label", x: o.padL - 4, y: y + 3, "text-anchor": "end" },
        (yMin + (i / 4) * (yMax - yMin)).toFixed(
          Math.abs(yMax - yMin) > 50 ? 0 : 1,
        ),
      ),
    );
  }
  svg.appendChild(
    mk("line", {
      class: "axis",
      x1: o.padL,
      y1: o.padT,
      x2: o.padL,
      y2: o.padT + plotH,
    }),
  );
  svg.appendChild(
    mk("line", {
      class: "axis",
      x1: o.padL,
      y1: o.padT + plotH,
      x2: o.padL + plotW,
      y2: o.padT + plotH,
    }),
  );
  if (o.xLabel)
    svg.appendChild(
      mk(
        "text",
        {
          class: "axis-title",
          x: o.padL + plotW / 2,
          y: o.h - 4,
          "text-anchor": "middle",
        },
        o.xLabel,
      ),
    );
  if (o.yLabel)
    svg.appendChild(
      mk(
        "text",
        {
          class: "axis-title",
          x: 9,
          y: o.padT + plotH / 2,
          "text-anchor": "middle",
          transform: `rotate(-90 9 ${o.padT + plotH / 2})`,
        },
        o.yLabel,
      ),
    );

  if (o.diagonal) {
    // y=x reference (only meaningful when both axes have the same units).
    const xa = Math.max(xMin, yMin);
    const xb = Math.min(xMax, yMax);
    if (xb > xa) {
      svg.appendChild(
        mk("line", {
          class: "ref",
          x1: sx(xa),
          y1: sy(xa),
          x2: sx(xb),
          y2: sy(xb),
        }),
      );
    }
  }

  if (o.sweet != null && isFinite(o.sweet) && o.sweet >= xMin && o.sweet <= xMax) {
    const xs = sx(o.sweet);
    svg.appendChild(
      mk("line", {
        class: "sweet",
        x1: xs,
        y1: o.padT,
        x2: xs,
        y2: o.padT + plotH,
      }),
    );
    svg.appendChild(
      mk(
        "text",
        {
          class: "sweet-label",
          x: xs + 3,
          y: o.padT + 10,
          "text-anchor": "start",
        },
        "sweet",
      ),
    );
  }

  // Secondary trace first so it sits BEHIND the main trace.
  if (o.secondary && o.secondary.length > 1) {
    const d = o.secondary
      .map((p, i) => `${i === 0 ? "M" : "L"} ${sx(p[0])} ${sy(p[1])}`)
      .join(" ");
    svg.appendChild(mk("path", { class: "trace-secondary", d }));
  }
  const d = points
    .map((p, i) => `${i === 0 ? "M" : "L"} ${sx(p[0])} ${sy(p[1])}`)
    .join(" ");
  svg.appendChild(mk("path", { class: "trace", d }));
  // Add small dots so sparse data is visible.
  if (points.length <= 32) {
    for (const p of points) {
      svg.appendChild(
        mk("circle", { class: "point", cx: sx(p[0]), cy: sy(p[1]), r: 2 }),
      );
    }
  }
}

export function renderSounderPlots(sig) {
  const meas = sig.measurements || [];
  const d = sig.derived || {};
  const sweet = d.sweet_spot_dbfs;

  // (1) AM-AM — from the unique LevelSweep entry.
  const sweep = meas.find((m) => m.kind === "level_sweep");
  if (sweep && sweep.result && sweep.result.am_am_curve) {
    svgXY("sd-plot-amam", sweep.result.am_am_curve, {
      xLabel: t("channel.axis_input_dbfs"),
      yLabel: t("channel.axis_output_dbfs"),
      diagonal: true,
      sweet,
    });
    // (1bis) AM-PM curve overlay onto the AM-PM panel.
    if (sweep.result.am_pm_curve) {
      svgXY("sd-plot-ampm", sweep.result.am_pm_curve, {
        xLabel: t("channel.axis_input_dbfs"),
        yLabel: t("channel.axis_phase_rad"),
        sweet,
      });
    }
  }

  // (2) IMD3 vs level — group all two-tone measurements with their
  //     parent ProbeSegment's level_db (from the schedule, which the
  //     analyse pass doesn't echo back, so we reverse-engineer from
  //     amp_each: level = 20·log10(amp_each / 0.5)).
  //
  //     We don't have the schedule here, but we have measurements with
  //     amp inside each spec's result. The two-tone measurements
  //     return a1_dbfs / a2_dbfs (output level), and we can map
  //     measurement index back to its input level if the schedule was
  //     standard. As a pragmatic shortcut, use a1_dbfs as the x-axis
  //     proxy (output level at the receiver — what actually matters
  //     for IMD3 anyway).
  const tts = meas
    .filter((m) => m.kind === "two_tone")
    .map((m) => [m.result.a1_dbfs, 0.5 * (m.result.imd3_low_dbc + m.result.imd3_high_dbc)])
    .sort((a, b) => a[0] - b[0]);
  if (tts.length > 0) {
    svgXY("sd-plot-imd3", tts, {
      xLabel: t("channel.axis_out_f1_dbfs"),
      yLabel: t("channel.axis_imd3_dbc"),
    });
  }

  // (3) Frequency response — from the multitone at sweet-spot.
  let mtPick = null;
  let mtBestDist = Infinity;
  for (const m of meas) {
    if (m.kind !== "multitone") continue;
    // We don't carry level_db on the measurement, so we approximate
    // "sweet-spot multitone" as the one whose strongest bin is closest
    // to sweet_spot in dBFS. The peak bin amp is the multitone result's
    // ref level (gain_db_per_freq is normalised to peak).
    // Practical fallback: pick the highest output level (= highest
    // measured raw multitone peak amp ≈ middle-of-band tone amplitude).
    // We just look at the first gain entry which is normalised to 0 dB
    // at peak, so all multitones look similar shape-wise. Pick the
    // last one (highest TX level) for the curve display.
    mtPick = m;
  }
  if (mtPick && mtPick.result && mtPick.result.gain_db_per_freq) {
    svgXY("sd-plot-freq", mtPick.result.gain_db_per_freq, {
      xLabel: t("channel.axis_freq_hz"),
      yLabel: t("channel.axis_gain_db"),
    });
  }

  // (4) Group delay — from chirp at sweet-spot. Take the last chirp
  //     (highest level, best SNR for the IF estimator).
  let chPick = null;
  for (const m of meas) {
    if (m.kind === "chirp") chPick = m;
  }
  if (chPick && chPick.result && chPick.result.group_delay_per_freq) {
    svgXY("sd-plot-gd", chPick.result.group_delay_per_freq, {
      xLabel: t("channel.axis_freq_hz"),
      yLabel: t("channel.axis_delta_gd_us"),
    });
  }

  // (5) Impulse response — pick the Golay with the highest peak amp
  //     (same heuristic as the derived numbers).
  let irPick = null;
  let irBest = -Infinity;
  for (const m of meas) {
    if (m.kind !== "golay_pair") continue;
    if (m.result && m.result.peak_amplitude > irBest) {
      irBest = m.result.peak_amplitude;
      irPick = m;
    }
  }
  if (irPick && irPick.result && irPick.result.impulse_response) {
    const ir = irPick.result.impulse_response;
    const peak = irPick.result.peak_amplitude || 1;
    // Show in dBc relative to peak. Sample down to ~120 points so
    // SVG stays light.
    const stride = Math.max(1, Math.floor(ir.length / 120));
    const pts = [];
    for (let i = 0; i < ir.length; i += stride) {
      const v = ir[i];
      const dbc = 20 * Math.log10(Math.max(v / peak, 1e-6));
      pts.push([(i / 48), dbc]); // x in ms (48k -> 48 samples per ms)
    }
    svgXY("sd-plot-ir", pts, {
      xLabel: t("channel.axis_delay_ms"),
      yLabel: t("channel.axis_abs_h_dbc"),
      yMin: -40,
      yMax: 3,
    });
  }
}

export function setupSounderTab() {
  const click = (id, fn) => document.getElementById(id)?.addEventListener("click", fn);
  click("sounder-tx-emit", runSounderTxEmit);
  click("sounder-rx-capture-toggle", runSounderRxCaptureToggle);
  click("sounder-an-run", runSounderAnalyze);
  click("sd-reco-store", runSounderStoreLevel);
  click("sd-collector-send", runSounderCollectorSend);
}

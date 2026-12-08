// Loss of signal during a reception (worker `SignalLost`): the Rust side
// recorded the audio around it and asks, through `loss_recorded`, whether
// to send it with the journal of this session. OK sends, Annuler deletes.
//
// Server answers are untrusted: textContent only.
import { invoke, listen } from "../lib/ipc.js";
import { t } from "../i18n.js";
import { logEvent } from "../lib/log.js";

const $ = (id) => document.getElementById(id);
let busy = false;

function show(status, isError) {
  $("loss-status").textContent = status;
  $("loss-status").classList.toggle("error", !!isError);
}

function open() {
  busy = false;
  show("", false);
  $("loss-ok").disabled = false;
  $("loss-ok").hidden = false;
  $("loss-cancel").textContent = t("loss.cancel");
  $("loss-modal").hidden = false;
  // Never OK: Enter must not publish.
  $("loss-cancel").focus();
}

function close() {
  $("loss-modal").hidden = true;
}

async function send() {
  if (busy) return;
  busy = true;
  $("loss-ok").disabled = true;
  show(t("loss.sending"), false);
  try {
    const res = await invoke("loss_report", { send: true });
    show(t("loss.sent", { url: res ? res.url : "" }), false);
    $("loss-ok").hidden = true;
    $("loss-cancel").textContent = t("loss.close");
  } catch (err) {
    show(t("loss.failed", { err: String(err) }), true);
    $("loss-ok").disabled = false;
  }
  busy = false;
}

async function cancel() {
  if (busy) return;
  if (!$("loss-ok").hidden) {
    try {
      await invoke("loss_report", { send: false });
    } catch (err) {
      logEvent("loss_report_error", { message: String(err) });
    }
  }
  close();
}

export function setupLoss() {
  $("loss-ok").addEventListener("click", send);
  $("loss-cancel").addEventListener("click", cancel);
  listen("loss_recorded", () => {
    logEvent("loss_recorded", {});
    open();
  });
}

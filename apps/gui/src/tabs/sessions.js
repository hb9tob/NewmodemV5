// Sessions tab — the RaptorQ sessions of the running reception, built from
// the V5 worker events (MetaRecovered, Progress, FileComplete, BurstEnd).
// The table covers the current run of the application; the session store
// itself is on disk (<save dir>/sessions/), so a session met again shows
// every block received before.
import { t } from "../i18n.js";
import { escapeHtml } from "../lib/format.js";

// Keyed by the 16-bit CTRL tag (`session`), which every event carries;
// MetaRecovered and FileComplete give the 32-bit session_id (low 16 bits =
// the tag).
export const sessionRegistry = new Map();

export function tagOf(sessionId) {
  return sessionId & 0xffff;
}

export function upsertSession(tag, partial) {
  const prev = sessionRegistry.get(tag) || { tag, created_at: Math.floor(Date.now() / 1000) };
  sessionRegistry.set(tag, { ...prev, ...partial });
  renderSessionsTable();
}

export function renderSessionsTable() {
  const tbody = document.getElementById("sessions-tbody");
  const countEl = document.getElementById("sessions-count");
  if (!tbody) return;
  const entries = Array.from(sessionRegistry.values()).sort(
    (a, b) => (b.created_at || 0) - (a.created_at || 0)
  );
  if (countEl) {
    countEl.textContent =
      entries.length === 0
        ? t("sessions.count_zero")
        : entries.length === 1
          ? t("sessions.count_one")
          : t("sessions.count_many", { n: entries.length });
  }
  if (entries.length === 0) {
    tbody.innerHTML = `<tr><td colspan="7" class="sessions-empty">${escapeHtml(t("sessions.empty"))}</td></tr>`;
    return;
  }
  tbody.innerHTML = entries.map(renderSessionRow).join("");
}

export function renderSessionRow(s) {
  const idHex = s.session_id != null
    ? (s.session_id >>> 0).toString(16).padStart(8, "0")
    : `…${s.tag.toString(16).padStart(4, "0")}`;
  const k = s.k || 0;
  const received = s.unique_esi || 0;
  const pct = k > 0 ? Math.min(100, Math.round((received * 100) / k)) : 0;
  let fillClass = "";
  let statusClass = "waiting";
  let statusText = t("sessions.status_waiting");
  if (s.decoded) {
    fillClass = " done";
    statusClass = "done";
    statusText = t("sessions.status_decoded");
  } else if (s.ended) {
    statusClass = "cap-reached";
    statusText = t("sessions.status_ended", { reason: s.ended });
  }
  const widthPct = k > 0 ? Math.min(100, (received * 100) / k) : 0;
  return `
    <tr>
      <td class="session-id">${idHex}</td>
      <td>${escapeHtml(s.callsign || "—")}</td>
      <td>${escapeHtml(s.filename || "—")}</td>
      <td>${escapeHtml(s.profile || "—")}</td>
      <td>${received} / ${k || "?"}</td>
      <td class="progress-cell">
        <span class="progress-bar-bg"><span class="progress-bar-fill${fillClass}" style="width:${widthPct}%"></span></span>
        <span style="margin-left:8px;color:#888">${pct}%</span>
      </td>
      <td><span class="status-chip ${statusClass}">${escapeHtml(statusText)}</span></td>
    </tr>`;
}

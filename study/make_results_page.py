#!/usr/bin/env python3
"""Build docs/results.html, the V5 RX results page, from the committed reports.

Inputs (all in the repository):
  docs/V5_FRAME_SPEC.md            appendix A (net bit rates per profile)
  results/window/report.md         window decoder study (linear channel)
  results/bench/<run>/results.csv  V5 bench run (GNU Radio simulator)
  results/bench/baseline/results.csv  oracle baseline (same scenarios)

Usage:
  python study/make_results_page.py --bench results/bench/v5-2026-11-30 \
      [--out docs/results.html]
"""

import argparse
import csv
import html
import io
import re
from collections import defaultdict

SNRS = [10, 15, 20, 25, 30]


def md_rows(text, first_cell_re):
    """Rows (lists of stripped cells) of the Markdown tables whose first
    cell matches first_cell_re."""
    out = []
    for line in text.splitlines():
        if not line.startswith("|"):
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if cells and re.fullmatch(first_cell_re, cells[0]):
            out.append(cells)
    return out


def spec_rates(spec):
    a = spec.index("<!-- BEGIN generated: v5-profile-table -->")
    b = spec.index("<!-- END generated -->")
    rates = {}
    for c in md_rows(spec[a:b], r"[A-Z+0-9]+"):
        if c[0] == "profile":
            continue
        rates[c[0]] = (float(c[8]), float(c[9]))
    return rates


def window_study(text):
    """Per profile: {scenario: {snr: (cw_ok, cw_sent, evm, true, err_mean, err_max, recovered)}}."""
    data = defaultdict(lambda: defaultdict(dict))
    for c in md_rows(text, r"[A-Z+0-9]+"):
        if len(c) != 12 or not c[2].isdigit():
            continue
        ok, sent = map(int, c[5].split("/"))
        em, ex = [float(v) for v in c[9].split("/")]
        data[c[0]][c[1]][int(c[2])] = (
            ok, sent, float(c[7]), float(c[8]), em, ex, int(c[11]))
    timing = {}
    t = text[text.index("## Timing"):]
    for c in md_rows(t, r"[A-Za-z*]+"):
        if c[0] in ("stage",):
            continue
        timing[c[0].strip("*")] = float(c[1].strip("*"))
    rt = re.search(r"Realtime factor: ([0-9.]+)", t).group(1)
    head = t.splitlines()[0].lstrip("# ").strip()
    return data, timing, rt, head


def read_csv(path):
    with io.open(path, encoding="utf-8", newline="") as f:
        return [r for r in csv.DictReader(f) if r["pacing"] == "fast"]


CASE_ORDER = ["S1", "S2", "S3", "S4", "S5", "S6-150", "S6-300", "S6-600",
              "S7+20", "S7+50", "S7+105", "S7-105", "S7+200",
              "S8-0.5", "S8-1", "S8-2", "S9"]

CASE_TITLE = {
    "S1": "clean", "S2": "20 s noise before", "S3": "20 s speech before",
    "S4": "speech + repeater (2 hops)", "S5": "RX joins 6 s late",
    "S6-150": "head cut 150 ms", "S6-300": "head cut 300 ms",
    "S6-600": "head cut 600 ms", "S7+20": "+20 ppm", "S7+50": "+50 ppm",
    "S7+105": "+105 ppm", "S7-105": "-105 ppm", "S7+200": "+200 ppm",
    "S8-0.5": "dropout 0.5 s", "S8-1": "dropout 1 s", "S8-2": "dropout 2 s",
    "S9": "repeater, -105 ppm",
}


def esc(s):
    return html.escape(str(s))


def status(r):
    if r is None:
        return "na", "–"
    if r["file_ok"] == "1":
        return "ok", "✓"
    if int(r["cw_ok"]) > 0:
        return "part", "E"
    return "fail", "✗"


CSS = """
:root {
  --bg: #f7f7f5; --card: #ffffff; --ink: #1d1f23; --muted: #6b6f76;
  --line: #e3e3df; --accent: #2d5bd7;
  --ok: #1f8a4c; --ok-bg: #e2f4ea; --part: #a15c00; --part-bg: #fdf0dc;
  --fail: #b42318; --fail-bg: #fde7e5; --na-bg: #f0f0ee;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #15171a; --card: #1e2126; --ink: #e8e9eb; --muted: #9aa0a8;
    --line: #2f343b; --accent: #7aa2ff;
    --ok: #5fd08f; --ok-bg: #173826; --part: #f0b35a; --part-bg: #3b2c14;
    --fail: #ff8a80; --fail-bg: #43201d; --na-bg: #262a30;
  }
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--bg); color: var(--ink);
  font: 15px/1.55 system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; }
main { max-width: 1180px; margin: 0 auto; padding: 40px 24px 80px; }
header h1 { font-size: 28px; margin: 0 0 6px; letter-spacing: -0.01em; }
header p { margin: 0; color: var(--muted); }
section { background: var(--card); border: 1px solid var(--line);
  border-radius: 12px; padding: 22px 24px; margin-top: 28px; }
h2 { font-size: 19px; margin: 0 0 4px; }
h3 { font-size: 15px; margin: 22px 0 8px; }
.sub { color: var(--muted); margin: 0 0 16px; font-size: 14px; }
.kpis { display: grid; grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
  gap: 14px; margin-top: 22px; }
.kpi { background: var(--card); border: 1px solid var(--line); border-radius: 12px;
  padding: 14px 16px; }
.kpi b { display: block; font-size: 24px; font-variant-numeric: tabular-nums; }
.kpi span { color: var(--muted); font-size: 13px; }
.scroll { overflow-x: auto; }
table { border-collapse: collapse; width: 100%; font-variant-numeric: tabular-nums;
  font-size: 14px; }
th, td { padding: 7px 10px; border-bottom: 1px solid var(--line); text-align: right;
  white-space: nowrap; }
th { color: var(--muted); font-weight: 600; font-size: 12.5px;
  text-transform: uppercase; letter-spacing: 0.03em; }
th.l, td.l { text-align: left; }
tbody tr:hover td { background: color-mix(in srgb, var(--accent) 5%, transparent); }
td.grp { border-left: 1px solid var(--line); }
.pill { display: inline-block; min-width: 46px; padding: 2px 7px; border-radius: 999px;
  font-weight: 600; font-size: 12.5px; text-align: center; }
.ok { color: var(--ok); background: var(--ok-bg); }
.part { color: var(--part); background: var(--part-bg); }
.fail { color: var(--fail); background: var(--fail-bg); }
.na { color: var(--muted); background: var(--na-bg); }
.cells { display: flex; gap: 3px; justify-content: flex-end; }
.cell { width: 26px; height: 22px; border-radius: 5px; font-size: 12px; font-weight: 700;
  display: inline-flex; align-items: center; justify-content: center; }
.legend { display: flex; flex-wrap: wrap; gap: 16px; color: var(--muted); font-size: 13px;
  margin: 10px 0 0; }
.legend .cell { width: auto; padding: 0 6px; margin-right: 4px; }
.note { color: var(--muted); font-size: 13px; margin-top: 12px; }
code { font-size: 13px; background: var(--na-bg); padding: 1px 5px; border-radius: 4px; }
.small { color: var(--muted); font-size: 12px; font-weight: 400; }
"""


def build(spec, window_md, v5_rows, oracle_rows, bench_dir):
    rates = spec_rates(spec)
    wdata, timing, rt, timing_head = window_study(window_md)
    profiles = list(wdata.keys())

    # ---- window study summary per profile
    def thr(p):
        for snr in SNRS:
            if all(wdata[p][sc][snr][0] == wdata[p][sc][snr][1] for sc in wdata[p]):
                return snr
        return None

    def pct(p, snr):
        ok = sum(wdata[p][sc][snr][0] for sc in wdata[p])
        sent = sum(wdata[p][sc][snr][1] for sc in wdata[p])
        return 100.0 * ok / sent

    def gap(p):
        # EVM vs -Es/N0 where every CW decoded.
        g = [wdata[p][sc][s][2] + wdata[p][sc][s][3]
             for sc in wdata[p] for s in SNRS
             if wdata[p][sc][s][0] == wdata[p][sc][s][1]]
        return max(g)

    def snr_err(p):
        return max(abs(wdata[p][sc][s][4]) for sc in wdata[p] for s in SNRS), \
            max(wdata[p][sc][s][5] for sc in wdata[p] for s in SNRS)

    w_rows = []
    for p in profiles:
        t = thr(p)
        cells = []
        for snr in SNRS:
            v = pct(p, snr)
            cls = "ok" if v >= 99.95 else ("part" if v >= 50 else "fail")
            cells.append(f'<td><span class="pill {cls}">{v:.0f} %</span></td>')
        em, ex = snr_err(p)
        w_rows.append(
            f'<tr><td class="l"><b>{esc(p)}</b></td>'
            f'<td>{rates[p][0]:.0f}</td><td>{rates[p][1]:.0f}</td>'
            + "".join(cells)
            + f'<td class="grp"><b>{t} dB</b></td><td>{gap(p):+.1f} dB</td>'
            f'<td>{em:.2f} / {ex:.2f} dB</td></tr>')

    t_rows = "".join(
        f'<tr><td class="l">{esc(k)}</td><td>{v:.1f}</td></tr>'
        for k, v in timing.items() if k != "total")

    # ---- bench
    modems = []
    for r in v5_rows:
        if r["modem"] not in modems:
            modems.append(r["modem"])
    order = {"v5-HIGH": 0, "v5-HIGH+": 1, "v5-HIGH++": 2}
    modems.sort(key=lambda m: order.get(m, 9))
    idx = {}
    for r in v5_rows + oracle_rows:
        idx[(r["case"], int(float(r["snr_db"])), r["modem"])] = r
    cols = modems + ["oracle"]
    label = {m: m.replace("v5-", "V5 ") for m in modems}
    label["oracle"] = "Oracle HIGH+"
    short = {"v5-HIGH": "H", "v5-HIGH+": "H+", "v5-HIGH++": "H++", "oracle": "O"}
    cases = [c for c in CASE_ORDER if any((c, 20, m) in idx for m in cols)]

    # Files recovered per modem x SNR.
    f_rows = []
    for m in cols:
        cells = []
        for snr in SNRS:
            n = sum(1 for c in cases if idx.get((c, snr, m), {}).get("file_ok") == "1")
            cls = "ok" if n == len(cases) else ("part" if n >= len(cases) / 2 else "fail")
            cells.append(f'<td><span class="pill {cls}">{n}/{len(cases)}</span></td>')
        sent = next((idx[k]["cw_sent"] for k in idx if k[2] == m), "")
        lat = sorted(float(idx[(c, 20, m)]["entry_latency_s"]) for c in cases
                     if (c, 20, m) in idx and idx[(c, 20, m)]["entry_latency_s"])
        med = f"{lat[len(lat) // 2]:.1f} s" if lat else "–"
        f_rows.append(f'<tr><td class="l"><b>{esc(label[m])}</b></td><td>{sent}</td>'
                      + "".join(cells) + f'<td class="grp">{med}</td></tr>')

    # Per case matrix.
    m_rows = []
    for c in cases:
        tds = []
        for snr in SNRS:
            parts = []
            for m in cols:
                r = idx.get((c, snr, m))
                cls, sym = status(r)
                tip = (f"{label[m]} {c} {snr} dB: CW {r['cw_ok']}/{r['cw_sent']}"
                       + (f", latency {float(r['entry_latency_s']):.1f} s"
                          if r and r["entry_latency_s"] else "")) if r else f"{label[m]}: not run"
                parts.append(f'<span class="cell {cls}" title="{esc(tip)}">{sym}</span>')
            tds.append(f'<td class="grp"><div class="cells">{"".join(parts)}</div></td>')
        m_rows.append(f'<tr><td class="l"><b>{esc(c)}</b> '
                      f'<span class="small">{esc(CASE_TITLE.get(c, ""))}</span></td>'
                      + "".join(tds) + "</tr>")

    # CW ok / sent per case at 15 and 20 dB.
    c_rows = []
    for c in cases:
        tds = []
        for snr in (15, 20):
            for m in cols:
                r = idx.get((c, snr, m))
                if r is None:
                    tds.append('<td>–</td>')
                    continue
                cls, _ = status(r)
                first = ' class="grp"' if m == cols[0] else ""
                tds.append(f'<td{first}><span class="pill {cls}">'
                           f'{r["cw_ok"]}/{r["cw_sent"]}</span></td>')
        c_rows.append(f'<tr><td class="l"><b>{esc(c)}</b></td>{"".join(tds)}</tr>')

    at15 = {m: sum(1 for c in cases if idx.get((c, 15, m), {}).get("file_ok") == "1")
              for m in cols}
    kpis = [
        (f"{thr('HIGH++')} dB", "HIGH++: every codeword decodes, linear channel"),
        (f"{rt}×", "realtime factor, one HIGH++ SF (dev box)"),
        (f"{at15.get('v5-HIGH+', 0)}/{len(cases)}",
         "HIGH+ files recovered at 15 dB (GNU Radio sim)"),
        (f"{at15.get('oracle', 0)}/{len(cases)}",
         "oracle (previous modem) at 15 dB, same scenarios"),
    ]
    kpi_html = "".join(f'<div class="kpi"><b>{esc(a)}</b><span>{esc(b)}</span></div>'
                       for a, b in kpis)

    head_snr = "".join(f"<th>{s} dB</th>" for s in SNRS)
    head_snr_grp = "".join(f'<th class="grp">{s} dB</th>' for s in SNRS)
    legend_cols = " · ".join(f"{short[m]} = {esc(label[m])}" for m in cols)
    c_head = "".join(f'<th{" class=grp" if m == cols[0] else ""}>{short[m]}</th>'
                     for _ in (15, 20) for m in cols)
    c_head_top = "".join(f'<th colspan="{len(cols)}" class="grp">{s} dB</th>'
                         for s in (15, 20))

    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>NewModem V5 — RX results</title>
<style>{CSS}</style>
</head>
<body>
<main>
<header>
  <h1>NewModem V5 — receiver results</h1>
  <p>Stateless window decoder (LS T/2 FFE, Kalman-RTS phase, LDPC, decision-aided pass).
  Generated by <code>study/make_results_page.py</code> from
  <code>results/window/report.md</code> and <code>{esc(bench_dir)}</code>.</p>
</header>

<div class="kpis">{kpi_html}</div>

<section>
  <h2>1. Summary per profile — window decoder</h2>
  <p class="sub">Linear <code>hb9mm</code> stand-in (one-hop response, 1 or 2 hops, shaped noise,
  clock offset). Codeword success averaged over S1, S4, S7 ±105/±200 ppm and S9,
  3 superframes per point. No wrong payload anywhere.</p>
  <div class="scroll"><table>
    <thead><tr><th class="l">Profile</th><th>Net bit/s</th><th>with META</th>{head_snr}
      <th class="grp">100 % from</th><th>EVM + Es/N0</th><th>SNR est. err mean / max</th></tr></thead>
    <tbody>{"".join(w_rows)}</tbody>
  </table></div>
  <p class="note">EVM + Es/N0: worst gap between the measured EVM and minus the true Es/N0 where
  every codeword decodes (0 dB = equaliser and phase add no impairment).
  SNR estimate error = estimated minus true Es/N0.</p>

  <h3>Per-stage timing</h3>
  <p class="sub">{esc(timing_head)}</p>
  <div class="scroll" style="max-width:360px"><table>
    <thead><tr><th class="l">Stage</th><th>ms</th></tr></thead>
    <tbody>{t_rows}<tr><td class="l"><b>total</b></td><td><b>{timing.get("total", 0):.1f}</b></td></tr></tbody>
  </table></div>
  <p class="note">Realtime factor {rt} on the dev box. The Raspberry Pi 4 budget (≤ 0.5×,
  <code>--profile release-fast</code>) is still to be measured.</p>
</section>

<section>
  <h2>2. File transfer — 30 kB, RaptorQ repair 10 %</h2>
  <p class="sub">Bench scenarios through the calibrated GNU Radio NBFM simulator
  (<code>study/nbfm_channel_sim.py</code>, preset hb9mm), fast pacing.
  V5 at HIGH, HIGH+ and HIGH++; oracle = previous modem at HIGH+ (committed baseline, same
  scenarios and seeds). File = recovered bit-exact at the end of the capture.</p>

  <h3>Files recovered (out of {len(cases)} scenarios)</h3>
  <div class="scroll"><table>
    <thead><tr><th class="l">Modem</th><th>CW sent</th>{head_snr}<th class="grp">median latency 20 dB</th></tr></thead>
    <tbody>{"".join(f_rows)}</tbody>
  </table></div>

  <h3>Per scenario</h3>
  <div class="scroll"><table>
    <thead><tr><th class="l">Scenario</th>{head_snr_grp}</tr></thead>
    <tbody>{"".join(m_rows)}</tbody>
  </table></div>
  <div class="legend">
    <span><span class="cell ok">✓</span>file recovered</span>
    <span><span class="cell part">E</span>codewords, no file</span>
    <span><span class="cell fail">✗</span>nothing</span>
    <span>cells in order: {legend_cols} (hover for CW counts)</span>
  </div>
  <p class="note">S5 (the RX starts 6 s into a ~67 s burst) cannot be recovered by any modem
  with 10 % repair: the codewords of the first 6 s are about 10 % of the burst, so fewer than K
  packets remain. It needs more repair (or a second burst), not a better receiver.</p>

  <h3>Codewords decoded / sent at 15 and 20 dB</h3>
  <div class="scroll"><table>
    <thead><tr><th class="l"></th>{c_head_top}</tr>
      <tr><th class="l">Scenario</th>{c_head}</tr></thead>
    <tbody>{"".join(c_rows)}</tbody>
  </table></div>
  <p class="note">CW sent counts every codeword of the burst (DATA and META for V5, every LDPC
  block for the oracle). Latency = signal start to first decoded codeword: a V5 codeword needs a
  whole superframe (~4 s) in the window, the oracle's frames are shorter.</p>
</section>
</main>
</body>
</html>
"""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bench", required=True, help="V5 bench result directory")
    ap.add_argument("--baseline", default="results/bench/baseline")
    ap.add_argument("--window", default="results/window/report.md")
    ap.add_argument("--spec", default="docs/V5_FRAME_SPEC.md")
    ap.add_argument("--out", default="docs/results.html")
    a = ap.parse_args()
    rd = lambda p: io.open(p, encoding="utf-8").read()
    v5 = [r for r in read_csv(f"{a.bench}/results.csv") if r["modem"].startswith("v5-")]
    oracle = [r for r in read_csv(f"{a.baseline}/results.csv") if r["modem"] == "oracle"]
    page = build(rd(a.spec), rd(a.window), v5, oracle, a.bench.replace("\\", "/"))
    with io.open(a.out, "w", encoding="utf-8", newline="") as f:
        f.write(page)
    print(f"wrote {a.out}")


if __name__ == "__main__":
    main()

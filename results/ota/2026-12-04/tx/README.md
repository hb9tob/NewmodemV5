# 2026-12-04 — sender journals (Windows GUI, HB9TOB)

Local journals of the sending GUI (Ryzen, cpal). Their `tx_plan` records give the codewords
sent per burst (`total_blocks`), the reference for the lost counts of the RX sessions.

| Folder | GUI commit | Sessions | tx_plan (mode, codewords) |
|---|---|---|---|
| `2140/` | `ee9eb48` | reference at 1500 Bd (21:38 RX session) | HIGH++ 143, HIGH+56 99, HIGH+ 77, HIGH56 63, HIGH 72, NORMAL 49, ROBUST 48, ULTRA 14 |
| `2235/` | `816e731` | trial 1714.29 | HIGH++ 375, HIGH+ 312, HIGH+56 286 |
| `2251/` | `ad5f1c6` | trial 1846.15 | HIGH++ 384, HIGH+56 224, HIGH+ 252 |
| `2304/` | `61cbe37` | trial 2000, HB9MM then La Praz | HIGH++ 288, HIGH+56 270, HIGH+ 300, HIGH+ 210, HIGH++ 216, HIGH+56 195, HIGH++ 360 |

`2304/` was copied while the GUI was still running (snapshot after the 23:19 burst).
Files: `header.json`, `seg-*.jsonl.gz`.

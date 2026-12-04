# 2026-12-04 23:07 — RX trial at 2000 Bd (GUI `61cbe37`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `2000` (`61cbe37`): HIGH and faster at
2000 Bd. Sender: HB9TOB (Windows GUI, same branch), RaptorQ repair 10 %.
Collector folder `HB9TOB_221146_3b0b72b8`.

| Profile | K | Sent | Unique ESI | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|
| HIGH++ | 262 | 288 | 288 | 56 327 | 10.4 | 68.3 | 22.5 / 18.6 |
| HIGH+56 | 235 | 270 | 270 | 56 327 | 86.3 | 147.7 | 22.9 / 21.9 |
| HIGH+ | 262 | 300 | 300 | 56 327 | 168.9 | 238.2 | 22.7 / 19.5 |

Every file complete, no codeword lost (sent = K + floor(K/10) rounded up to whole
superframes, equal to the unique ESI count). Summary of all trials:
`docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

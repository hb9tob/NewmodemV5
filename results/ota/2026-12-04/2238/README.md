# 2026-12-04 22:38 — RX trial at 1714.29 Bd (GUI `816e731`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `1714.29` (`816e731`): HIGH and faster at
1714.29 Bd. Sender: HB9TOB (Windows GUI, same branch), RaptorQ repair 10 %.
Collector folder `HB9TOB_214007_d205799c`.

| Profile | K | Sent | Unique ESI | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|
| HIGH++ | 333 | 375 | 375 | 71 673 | 11.1 | 101.2 | 23.1 / 19.3 |

Every file complete, no codeword lost (sent = K + floor(K/10) rounded up to whole
superframes, equal to the unique ESI count). Summary of all trials:
`docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

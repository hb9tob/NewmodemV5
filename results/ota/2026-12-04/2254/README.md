# 2026-12-04 22:54 — RX trial at 1846.15 Bd (GUI `ad5f1c6`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `1846.15` (`ad5f1c6`): HIGH and faster at
1846.15 Bd. Sender: HB9TOB (Windows GUI, same branch), RaptorQ repair 10 %.
Collector folder `HB9TOB_215909_83172b97`.

| Profile | K | Sent | Unique ESI | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|
| HIGH++ | 339 | 384 | 384 | 73 106 | 12.9 | 96.5 | 22.8 / 19.4 |
| HIGH+56 | 201 | 224 | 224 | 48 149 | 131.9 | 189.8 | 23.3 / 22.5 |
| HIGH+ | 224 | 252 | 252 | 48 149 | 215.5 | 277.9 | 23.3 / 19.7 |

Every file complete, no codeword lost (sent = K + floor(K/10) rounded up to whole
superframes, equal to the unique ESI count). Summary of all trials:
`docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

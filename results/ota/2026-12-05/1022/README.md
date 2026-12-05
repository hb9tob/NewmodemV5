# 2026-12-05 10:22 — RX trial at 2086.96 Bd (GUI `c172008`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `2086.96` (`c172008`): HIGH and faster at sps 23
(2086.96 Bd), centre 1550 Hz, band 298..2802 Hz. Sender: HB9TOB (Windows GUI, same build,
journal in `../tx/1022/`), RaptorQ repair 10 %. Collector folder `HB9TOB_092625_ad4fb50d`.

| Profile | K | Sent | Unique ESI | Lost | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|---|
| HIGH++ | 284 | 323 | 323 | 0 | 61 219 | 47.8 | 106.3 | 21.9 / 18.6 |
| HIGH+56 | 256 | 288 | 288 | 0 | 61 219 | 154.4 | 216.9 | 22.5 / 21.2 |

Every file complete, no codeword lost.
Summary of all trials: `docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

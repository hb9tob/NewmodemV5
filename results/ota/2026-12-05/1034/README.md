# 2026-12-05 10:34 — RX trial at 2181.82 Bd (GUI `c8b4439`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `2181.82` (`c8b4439`): HIGH and faster at sps 22
(2181.82 Bd), centre 1610 Hz, band 301..2919 Hz. Sender: HB9TOB (Windows GUI, same build,
journal in `../tx/1032/`), RaptorQ repair 10 %. Collector folder `HB9TOB_093743_2c229176`.

| Profile | K | Sent | Unique ESI | Lost | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|---|
| HIGH++ | 313 | 361 | 361 | 0 | 67 435 | 35.8 | 99.3 | 20.7 / 19.0 |
| HIGH+56 | 282 | 320 | 320 | 0 | 67 435 | 126.9 | 193.8 | 21.3 / 20.6 |

Every file complete, no codeword lost.
Summary of all trials: `docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

# 2026-12-05 10:54 — RX trial at 2400 Bd (GUI `923bd6c`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `2400` (`923bd6c`): HIGH and faster at sps 20
(2400 Bd), centre 1740 Hz, band 300..3180 Hz. Sender: HB9TOB (Windows GUI, same build,
journal in `../tx/1053/`), RaptorQ repair 10 %. Collector folder `HB9TOB_095852_a7b1071a`.

| Profile | K | Sent | Unique ESI | Lost | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|---|
| HIGH+56 | 362 | 414 | 414 | 0 | 86 711 | 17.8 | 98.4 | 21.1 / 19.4 |
| HIGH++ | 402 | 462 | 462 | 0 | 86 711 | 135.2 | 210.2 | 21.8 / 20.6 |

Every file complete, no codeword lost.
Summary of all trials: `docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

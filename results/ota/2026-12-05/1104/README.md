# 2026-12-05 11:04 — RX trial at 2526.32 Bd (GUI `3e72258`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `2526.32` (`3e72258`): HIGH and faster at sps 19
(2526.32 Bd), centre 1815 Hz, band 299..3331 Hz. Sender: HB9TOB (Windows GUI, same build,
journal in `../tx/1103/`), RaptorQ repair 10 %. Collector folder `HB9TOB_100633_e866617f`.

| Profile | K | Sent | Unique ESI | Lost | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|---|
| HIGH+56 | 144 | 171 | 171 | 0 | 34 413 | 10.7 | 38.9 | 20.5 / 18.1 |
| HIGH++ | 160 | 184 | 184 | 0 | 34 413 | 59.6 | 84.5 | 21.9 / 20.1 |

Every file complete, no codeword lost.
Summary of all trials: `docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

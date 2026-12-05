# 2026-12-05 10:45 — RX trial at 2285.71 Bd (GUI `10bde1b`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `2285.71` (`10bde1b`): HIGH and faster at sps 21
(2285.71 Bd), centre 1670 Hz, band 299..3041 Hz. Sender: HB9TOB (Windows GUI, same build,
journal in `../tx/1045/`), RaptorQ repair 10 %. Collector folder `HB9TOB_094935_be83ada6`.

| Profile | K | Sent | Unique ESI | Lost | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|---|
| HIGH+56 | 362 | 408 | 408 | 0 | 86 711 | 15.9 | 99.5 | 22.2 / 18.8 |
| HIGH++ | 402 | 460 | 460 | 0 | 86 711 | 125.9 | 205.5 | 21.4 / 20.8 |

Every file complete, no codeword lost.
Summary of all trials: `docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

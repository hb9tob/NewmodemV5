# 2026-12-05 11:11 — RX trial at 2666.67 Bd (GUI `e211c8e`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched,
relay HB9MM, built from trial branch `2666.67` (`e211c8e`): HIGH and faster at sps 18
(2666.67 Bd), centre 1900 Hz, band 300..3500 Hz. Sender: HB9TOB (Windows GUI, same build,
journal in `../tx/1110/`), RaptorQ repair 10 %. Collector folder `HB9TOB_101638_87ed9a50`.

| Profile | K | Sent | Unique ESI | Lost | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|---|
| HIGH+56 | 282 | 320 | 320 | 0 | 67 435 | 10.6 | 66.2 | 20.1 / 17.8 |
| HIGH++ | 313 | 360 | 359 | 1 | 67 435 | 237.2 | 290.3 | 20.1 / 19.3 |

Every file complete, one HIGH++ codeword lost, in the second superframe (23 of 24 received); every other superframe complete.
Summary of all trials: `docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

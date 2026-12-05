# 2026-12-04 23:15 — RX trial at 2000 Bd through La Praz (GUI `61cbe37`)

Modem journal of the Linux GUI on the Surface (i5-1035G4), ALSA, all profiles searched, built from
trial branch `2000` (`61cbe37`). Path: the La Praz relay (MMDVM: audio sampled at 8 kHz, slow
squelch opening), average reception, no suitable RX antenna. The header's `relay: HB9MM` is a GUI
setting, not the path. Sender: HB9TOB (Windows GUI, same build, journal in `../tx/2304/`).
Collector folder `HB9TOB_222110_ec63f383`.

| Profile | K | Sent | Unique ESI | Lost | File (bytes) | Signal at (s) | Complete at (s) | SNR med / min (dB) |
|---|---|---|---|---|---|---|---|---|
| HIGH+ | 188 | 210 | 210 | 0 | 40 493 | 18.8 | 67.9 | 20.0 / 6.6 |
| HIGH++ | 188 | 216 | 209 | 7 | 40 493 | 103.9 | 145.4 | 19.8 / 15.6 |
| HIGH+56 | 169 | 195 | 195 | 0 | 40 493 | 161.2 | 205.9 | 19.8 / 18.8 |
| HIGH++ | 315 | 360 | 354 | 6 | 67 963 | 231.8 | 302.2 | 19.7 / 16.2 |

Every file complete. Both HIGH++ bursts lose codewords in their first superframe only
(11 and 12 of 18 received), every later superframe is complete: likely the slow squelch opening.
Summary: `docs/symbol_rate_trials.html`.

File: `journal.jsonl.gz` (collector export: header, then records).

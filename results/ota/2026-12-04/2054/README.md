# 2026-12-04 20:54 — first GUI session, RX (sound card)

Modem journal of the GUI (`v5-modem-gui`, commit `73caed2`, native icelake
build) on the Surface (i5-1035G4), RX through the USB sound card
(`hw:CARD=Device`, ALSA direct), all profiles searched. Sender: HB9TOB.

| Profile | K | File (bytes) | Signal at (s) | Complete at (s) | Result |
|---|---|---|---|---|---|
| HIGH | 116 | 24 939 | 73.9 | 121.5 | complete, 116 unique ESI |
| HIGH+ | 212 | 45 667 | 218.8 | 296.4 | complete, 212 unique ESI |
| HIGH++ | 282 | 60 736 | 371.1 | 457.5 | complete, 282 unique ESI |

All three bursts end on the last SF (`last_sf`); no lost journal records,
0 ALSA overruns.

Files: `header.json` (host, settings), `seg-00000.jsonl.gz` (records:
Stats, Progress, buffer, idle, decoder events).

# 2026-12-04 21:38 — RX, all eight profiles (GUI `ee9eb48`)

Modem journal of the GUI (`v5-modem-gui`, commit `ee9eb48`, native icelake
build) on the Surface (i5-1035G4), RX through the USB sound card
(`hw:CARD=Device`, ALSA direct), all profiles searched, relay HB9MM.
Sender: HB9TOB, one file per profile, from the fastest to the slowest.

| Profile | K | Unique ESI | File (bytes) | Signal at (s) | Complete at (s) |
|---|---|---|---|---|---|
| HIGH++ | 122 | 143 | 26 110 | 165.8 | 202.8 |
| HIGH+56 | 89 | 99 | 21 146 | 251.8 | 284.1 |
| HIGH+ | 66 | 77 | 14 008 | 316.6 | 336.6 |
| HIGH56 | 57 | 63 | 13 571 | 366.8 | 390.1 |
| HIGH | 60 | 72 | 12 833 | 414.8 | 438.2 |
| NORMAL | 44 | 49 | 6 182 | 465.4 | 490.4 |
| ROBUST | 44 | 48 | 6 182 | 512.3 | 570.4 |
| ULTRA | 13 | 14 | 1 810 | 610.9 | 652.9 |

All eight files complete. Every burst ends on its last SF except NORMAL,
closed by `session_change` when the ROBUST burst was detected (already
complete then). No lost journal records, 0 ALSA overruns.

Start-up `buffer` records (queue 0.8 -> 6.8 s over t = 2-8 s) are not a
backlog: `queue_ms` is the audio written but not yet covered by an analysed
window, and the first window (6.94 s: longest SF+META, hop 1 s, margin
0.5 s) can only run once that much audio is in. It is decoded at t = 8.2 s,
then the queue stays at 0.06-1.06 s (median 0.36 s, the hop). CPU duty
2.3 % typical, 4.4 % peak, hop never raised by the CPU guard.

To look at:
- The tracker `session` number of the ROBUST BurstEnd records equals the
  NORMAL one (38851) although the sessions differ.

Files: `header.json` (host, settings), `seg-00000.jsonl.gz` (records).

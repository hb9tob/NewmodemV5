# 2026-12-05 — sender journals (Windows GUI, HB9TOB)

Journals of the sending GUI (Ryzen, cpal), as uploaded to the collector. Their `tx_plan` records
give the codewords sent per burst (`total_blocks`), the reference for the lost counts of the RX sessions.

| Folder | GUI commit | Trial | tx_plan (mode, codewords) | Collector folder |
|---|---|---|---|---|
| `1022/` | `c172008` | 2086.96 | HIGH++ 323, HIGH+56 288 | `HB9TOB_092629_cf4d9025` |
| `1032/` | `c8b4439` | 2181.82 | HIGH++ 361, HIGH+56 320 | `HB9TOB_093733_590df092` |
| `1045/` | `10bde1b` | 2285.71 | HIGH+56 408, HIGH++ 460 | `HB9TOB_094926_25d3a3d9` |
| `1053/` | `923bd6c` | 2400 | HIGH+56 414, HIGH++ 462 | `HB9TOB_095845_e60797b9` |
| `1103/` | `3e72258` | 2526.32 | HIGH+56 171, HIGH++ 184 | `HB9TOB_100627_274b911d` |
| `1110/` | `e211c8e` | 2666.67 | HIGH+56 320, HIGH++ 360 | `HB9TOB_101631_325f9d17` |

`1032/`: a first HIGH++ burst was stopped after 11 s (the RX was not on the right frequency); its
`tx_plan` (361) is left out above. Files: `journal.jsonl.gz` (collector export: header, then records).

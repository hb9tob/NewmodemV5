# TURBO4 below the threshold (QO-100, 2026-12-22 22:11)

On-air capture by HB9TOB with the TX level lowered on purpose to make the
reception fail. 1 dB more at TX and the file goes through: nothing was changed
in the receiver. Kept for a later study of the low-SNR receiver.

- `capture.flac`: 65.9 s, mono 48 kHz 16 bit, the audio the decoder hears
  (lossless, 1.7 MB instead of 6.3 MB as WAV). QO-100 SSB band 5.5 kHz, RX
  audio shift 1300 Hz (audio band 200-5900 Hz).
- Decode: `ffmpeg -i capture.flac capture.wav`, then `v5-modem rx --in
  capture.wav --out OUT --family qo100 --rx-audio-shift-hz 1300 --json`
  (5.8.2).

## Result

One TURBO4 burst (QPSK 3/4, 2400 Bd), file 20 533 B, k = 96. Detection and
sync are fine: 15 SF from 5.6 s to 58.4 s, none missed, META from the first
SF, CFO about +1 Hz throughout. Decoding sits on the threshold: 58 CW of 109
(53 %), 54 unique ESIs of 96, no file.

Per SF (best attempt): MER >= 5.1 dB gives 5-7 CW of 7, MER <= 4.9 dB gives
0-3. The failed SFs (24-31 s, 58 s) follow dips of about 1 dB in the received
level.

| start s | CW ok | SNR dB | MER dB |
|---|---|---|---|
| 5.6 | 1/8 | 5.40 | 5.06 |
| 9.8 | 6/7 | 5.56 | 5.18 |
| 13.4 | 7/7 | 5.81 | 5.07 |
| 17.0 | 5/7 | 5.28 | 5.30 |
| 20.6 | 3/8 | 5.12 | 4.93 |
| 24.8 | 0/7 | 4.79 | 4.70 |
| 28.4 | 0/7 | 5.32 | 4.63 |
| 32.0 | 4/7 | 5.97 | 5.09 |
| 35.6 | 7/8 | 5.70 | 5.13 |
| 39.8 | 5/7 | 5.21 | 5.15 |
| 43.4 | 6/7 | 5.65 | 5.21 |
| 47.0 | 7/7 | 6.31 | 5.22 |
| 50.6 | 5/8 | 4.80 | 4.75 |
| 54.8 | 2/7 | 5.52 | 4.94 |
| 58.4 | 0/7 | 4.30 | 4.27 |

## Same profile through the simulator

TURBO4, 15 SF, `Qo100Link` (AWGN, TX SSB filter 2.7 kHz, linewidth 0.5 Hz,
CFO 37 Hz, drift 3 ppm, RX band 5700 Hz, RX shift 1300 Hz), two seeds per
link SNR, decoded by the same CLI:

| link SNR (2.7 kHz) | reported SNR | MER | CW ok |
|---|---|---|---|
| 3 dB | 4.9 | 4.7 | 4 % |
| 4 dB | 5.9 | 5.05 | 76-83 % |
| 5 dB | 6.8 | 5.5 | 100 % |

The capture (MER 5.07 dB, 53 %) lies on the simulated curve: no loss of
its own on air. The cliff is steep, about 0.4 dB of MER from 4 % to 80 %.

The WAVs came from a temporary example (`crates/v5-phy/examples/`, using
`tests/common`): `random_burst(p, 15, seed)` after 3 s of silence,
`Qo100Link { snr_db, cfo_hz: 37.0, cfo_rate_hz_s: 0.0, linewidth_hz: 0.5,
drift_ppm: 3.0, seed, rx_bw_hz: 5700.0, rx_shift_hz: 1300.0 }.capture(..)`,
4 s of noise appended, `write_wav`.

## Ideas, not pursued (estimates, not measured)

The receiver already runs 50 LDPC iterations and a decision-aided pass
(decoded CWs re-estimate carrier, FFE and phase for the failed ones).
Re-decoding an SF in the next window gave 0 more CW (same samples).

1. FFE at low SNR: 17-25 T/2 taps trained by LS on the pilots only; more
   ridge or fewer taps below some SNR. Maybe 0.1-0.3 dB.
2. LDPC: layered normalised min-sum (alpha 0.75) is about 0.2 dB from full
   BP; closing it costs CPU (Pi budget).
3. Together at best about 0.5 dB, more likely 0.2-0.4 dB. Because of the
   steep cliff even 0.2 dB moves this capture from about 53 % to 75 % CW.
4. To measure 1 and 2 first: genie runs in the simulator (true phase and
   taps, then full BP) and see how far the cliff moves.
5. The large margins are on the TX side: repair (with 53 % CW, about 180
   blocks instead of 105), or a more robust profile (QPSK 1/2 at the same
   rate about +2.5 dB; ROBUST 1000 Bd adds about +3.8 dB of power density),
   e.g. chosen by the Winlink ARQ.
6. The reported SNR (on the known symbols after corrections) reads 0.4-0.9 dB
   above the MER; it may be optimistic because the FFE is fitted on those
   same symbols.

# Modem bench

A reproducible bench: every modem runs the same channel scenarios and is
measured with the same RX metrics. The reference result is committed in
`results/bench/baseline/` (`report.md`, `results.csv`).

## Running it

```
cargo run --release -p v5-bench -- \
    --python <python with GNU Radio + scipy> \
    [--oracle-bin <path to nbfm-modem> | --reference-csv results/bench/baseline/results.csv] \
    [--v5-profiles HIGH,HIGH+,HIGH++]
```

Modems: one V5 modem per profile of `[modem.v5] profiles` (or
`--v5-profiles`), names in the table of `[modem.v5] family` (`"fm"` for
the NBFM channels of the bench), ids `v5-<PROFILE>`, plus the oracle when `--oracle-bin`
is given. `--reference-csv` takes the oracle rows of an earlier run's CSV
(same scenarios and seeds) instead of running the oracle. Options: `--cases S1,S4`, `--snr 20`, `--pacing fast`, `--jobs N`,
`--out DIR` (default `results/bench/<UTC date>/`, not tracked by git),
`--work DIR` (generated audio, default `target/bench-work`),
`--sim-only` (stop after the channel simulations). A capture is reused
when the same simulator command already ran on the same TX audio and
assets (key in `<capture>.key`); a simulation that does not exit within
10 min is restarted, up to 3 times. A full run takes about 25 minutes
with 8 jobs (16 jobs ran a simulation out of memory).

## Pieces

| Piece | Role |
|---|---|
| `study/nbfm_channel_sim.py` | NBFM channel simulator (GNU Radio IF chain + scipy audio stages) |
| `study/nbfm_preset_check.py` | Measures a simulator preset against its calibration targets |
| `bench/scenarios.toml` | Scenarios as data: simulator flags + seed + payload per case |
| `apps/bench` (`v5-bench`) | Runner: TX, simulation, RX in two pacing modes, report |

### Channel simulator

One hop = a transceiver TX followed by a transceiver RX: CTCSS high-pass
300 Hz -> PM pre-emphasis 6 dB/oct (750 us, unit gain at 1 kHz) -> TX
hard limiter (clip level = +-2.5 kHz peak deviation) -> splatter low-pass
-> FM modulator, carrier gate, IF noise, 12.5 kHz channel filter,
discriminator (GNU Radio, 96 kHz) -> exact de-emphasis -> minimum-phase
RX response. A repeater is `--hops 2`; clock drift is end to end, applied
once after the last hop.

The chain constants are a preset (data). `hb9mm`, the default,
reproduces the envelope measured through the HB9MM repeater, for one hop:

| Target | Measured |
|---|---|
| -3 dB band ~560-2200 Hz | 580-2180 Hz |
| -5 dB slope 900 -> 2400 Hz | -5.0 dB at 2400 Hz |
| TX clipping at the two top sweep levels, two-tone IMD3 -15 dBc | -15.0 dBc (0 dB), -19.9 (-2 dB), -32.6 (-4 dB), clean below |

Flags: `--snr-db` (end-to-end demodulated-audio SNR over all hops,
calibrated on the burst), `--prefix-wav`, `--hops N`,
`--truncate-head MS`, `--gap S@T` (S seconds of carrier loss at T s from
the burst start), `--multipath D:G[:F]` (RF echo on the first hop, user
TX -> repeater RX: delay D us, level G dB vs the direct path, Doppler F Hz
rotating its phase; repeatable), `--burst-gain-db` (station TX level, hence
deviation below the limiter), `--drift-ppm`, `--start-delay`, `--info-json`
(landmarks for the bench). Since a preset reproduces one hop, two hops
are harsher than the measured link.

### Scenarios

Default setup = the on-air reference: profile HIGH+, RaptorQ repair
10 %, 30000-byte payload. TX audio is re-levelled to -8 dBFS peak for
every modem. Each case is swept over 10, 15, 20, 25, 30 dB.

| Case | Channel |
|---|---|
| S1 | clean |
| S2 | 20 s of open-squelch noise before (carrier off) |
| S3 | 20 s of speech before (`study/gen_speech_like.py`) |
| S4 | S3 over 2 hops (repeater) |
| S5 | the RX starts listening 6 s after the burst start |
| S6 | head of the burst truncated by 150 / 300 / 600 ms |
| S7 | clock offset +20 / +50 / +105 / -105 / +200 ppm |
| S8 | carrier dropout of 0.5 / 1 / 2 s at 10 s into the burst |
| S9 | S4 at -105 ppm |
| S10 | repeater (2 hops): no echo (reference); RF echo on the uplink, Doppler 0.3 Hz: 10 / 20 / 40 us at -3 dB, 20 us at -1 dB, 20 us at -3 dB with TX level -6 dB |
| S11 | repeater (2 hops), station TX overdriven by +3 / +6 / +9 / +12 / +15 dB |
| S12 | S11 +3 / +6 / +9 dB combined with an uplink echo of 20 us at -3 or -1 dB (Doppler 0.3 Hz) |

### Runner and metrics

A modem implements `Modem` (`apps/bench/src/modem.rs`): `transmit`
(payload -> WAV, returns the number of codewords emitted) and a batch
`decode` (WAV -> decoded codewords, file, applied ppm). Pacing modes are
built on top (a modem with its own streaming RX, V5, overrides both
through `Modem::stream`, see below):

- **fast**: one full decode; the entry latency is the shortest capture
  prefix that yields a codeword (bisection, 0.1 s, audio time).
- **realtime**: 20 ms chunks every 20 ms of wall time; the batch decoder
  is re-run on everything received every 1 s of new audio.

Metrics per case x SNR x modem x pacing: entry ok, entry latency (signal
start -> first codeword), CW ok / sent (codewords decoded / codewords
emitted in the burst, not K), unique ESI / K (distinct RaptorQ ESIs
collected over K; the oracle does not report ESIs, its converged blocks
are shown as an upper bound "≤"), lost sessions (file not recovered
bit-exact), CPU duty (decode wall / audio), max lag, applied vs true ppm.
The report has one table per scenario, cells `<v5 modems> / oracle`,
each V5 value flagged when worse than the oracle's.

### V5

`Modem` impl `V5` (`apps/bench/src/modem.rs`): TX through `v5-link`
(envelope, AppHeader, RaptorQ at `repair_pct`), RX = the streaming
worker `v5-worker` (all profiles searched), driven by
`apps/bench/src/stream.rs`:

- fast: the capture is pushed in 20 ms chunks and the engine stepped
  after each, as fast as the CPU goes; latency = stream time of the
  window that decoded the first DATA codeword - signal start; CPU duty =
  wall time of every window / audio duration.
- realtime: sound-card emulation at full speed (no throttling). 20 ms
  chunk `k` arrives at virtual time `(k + 1) x 20 ms`; the worker clock
  advances by the measured wall time of each engine step, and before
  each step every chunk arrived by that clock is pushed, so a worker
  that falls behind finds the audio piled up in the ring (backlog, CPU
  guard) as it would live. Latency and lag are on that clock (lag = a
  window's result out - arrival of its last sample). Other modems keep
  the wall-clock realtime pacing.

CW ok = codeword slots decoded (each SF slot once, META included, from
the worker's `Stats`); unique ESI from `Progress`; file from
`FileComplete`. CW sent = DATA packets + META codewords of the burst.

### Oracle

The previous modem's `nbfm-modem` binary is used only as an external
oracle: WAV in, decoded file + stderr log out, no code link. Its log
counts every LDPC block (DATA and header alike); its emitted count is
measured by decoding the clean TX audio (169 blocks for the default
payload: K = 139, 152 packets).

## Baseline (oracle, HIGH+ / 10 % / 30 kB, 2026-11-29)

File recovered (✓), codewords but no file (E), nothing (✗), at 10 / 15 /
20 / 25 / 30 dB:

| Case | File | CW ok / 169 | Entry latency fast (s) |
|---|---|---|---|
| S1 | ✗ ✓ ✓ ✓ ✓ | 0 157 169 169 169 | – 1.9 1.1 1.1 1.1 |
| S2 | ✗ ✓ ✓ ✓ ✓ | 0 161 169 169 169 | – 1.1 1.1 1.1 1.1 |
| S3 | ✗ ✓ ✓ ✓ ✓ | 0 156 169 169 169 | – 1.9 1.1 1.1 1.1 |
| S4 | ✗ E ✓ ✓ ✓ | 0 107 169 169 169 | – 1.1 1.1 1.1 1.1 |
| S5 | ✗ E E E E | 0 138 147 147 147 | – 4.5 3.7 3.7 3.7 |
| S6 150 ms | ✗ ✓ ✓ ✓ ✓ | 0 160 169 169 169 | – 1.0 1.0 1.0 1.0 |
| S6 300 ms | ✗ ✓ ✓ ✓ ✓ | 0 156 169 169 169 | – 0.9 0.9 0.9 0.9 |
| S6 600 ms | ✗ ✓ ✓ ✓ ✓ | 0 151 158 158 158 | – 5.5 4.8 4.8 4.8 |
| S7 +20 ppm | ✗ ✓ ✓ ✓ ✓ | 0 159 169 169 169 | – 1.1 1.1 1.1 1.1 |
| S7 +50 ppm | ✗ ✓ ✓ ✓ ✓ | 0 159 169 169 169 | – 1.1 1.1 1.1 1.1 |
| S7 +105 ppm | ✗ ✓ ✓ ✓ ✓ | 0 154 167 168 169 | – 2.0 1.1 1.1 1.1 |
| S7 -105 ppm | ✗ ✓ ✓ ✓ ✓ | 0 156 167 168 168 | – 2.0 1.1 1.1 1.1 |
| S7 +200 ppm | ✗ E E E E | 0 71 46 38 25 | – 4.2 13.6 13.6 13.6 |
| S8 0.5 s | ✗ E ✓ ✓ ✓ | 0 144 159 159 159 | – 1.1 1.1 1.1 1.1 |
| S8 1 s | ✗ E ✓ ✓ ✓ | 0 144 159 159 159 | – 1.1 1.1 1.1 1.1 |
| S8 2 s | ✗ E ✓ ✓ ✓ | 0 144 159 159 159 | – 1.1 1.1 1.1 1.1 |
| S9 | ✗ E ✓ ✓ ✓ | 0 94 166 167 167 | – 2.6 1.1 1.1 1.1 |

Findings:
- Threshold between 10 and 15 dB in simple cases; the repeater (S4, S9)
  and carrier dropouts (S8) need 20 dB.
- The oracle never recovers S5 (joining mid-burst: 147/169, more blocks
  than K but the file does not come back) nor +200 ppm (fewer codewords
  as the SNR rises, unexplained).
- Losing 600 ms of head moves the entry from ~1 s to ~5 s and costs
  11 codewords.
- Applied ppm is within ~1 ppm up to +-105 ppm on one hop; over the
  repeater (S9) it reads -85 to -97 for -105.

## Known limits

- Realtime pacing saturates on 70-90 s captures (CPU duty ~0.93-1.06,
  max lag up to 30 s): a batch decoder re-run every second costs more
  than real time. Those two columns measure the wrapper, not the
  oracle's own streaming RX; a longer re-decode period would make them
  meaningful.
- The fast-mode latency search assumes decoding is monotonic in the
  capture length.
- One payload. The oracle runs at one profile (HIGH+).
- V5 entry latency is bounded below by the lead-in plus the first
  superframe (with META, 4.6-5.4 s): a codeword is decoded only once its
  whole SF is in a window (the worker decodes an extra window 0.1 s after
  the predicted end of a new SF, so the hop adds nothing).

# NewModem V5 — rules for coding agents

Context: NewModem V5 is a broadcast point-to-multipoint data modem for analog
NBFM voice repeaters (90 % of use goes through a repeater). Single-carrier APSK,
WiMAX LDPC 2304, RaptorQ fountain. 48 kHz audio. This repository is a clean
restart: it shares DSP building blocks with the legacy NewModem repository but
NO frame format, NO wire compatibility and NO legacy code paths.

The frame format is specified in docs/V5_FRAME_SPEC.md. That file is the single
source of truth. If code and spec disagree, stop and ask; do not improvise.

## Hard rules
1. No legacy remnants. Never port code, names, constants or comments tied to the
   legacy frame (preamble families, Golay markers, V3/V4 headers, turbo gate,
   rx_v2, fmt_version < 5). If a reused DSP file mentions them, delete the mention.
2. No switches. No feature flags, no env-var toggles (e.g. TURBO_GATED), no
   `legacy`/`v3`/`v4` branches, no "experimental" modes kept alive behind a bool,
   no dead code kept "for reference". One implementation per job. Parameters
   that belong to the physics (profile, channel family) are data, not switches.
3. Layered architecture, no cycles:
   v5-dsp (generic DSP, no frame knowledge)
     <- v5-phy (frame format: TX builder, RX window decoder)
     <- v5-framing (payload envelope, AppHeader, RaptorQ)  [frame-agnostic]
     <- v5-worker (streaming orchestration, session store, events)
     <- cli / gui.  IO crates (audio, SDR) are leaves used by the worker.
   A lower crate never imports a higher one.
4. Reuse DSP, don't rewrite it: RRC, Farrow/polyphase resampler, FFE, LDPC,
   interleaver, constellations, soft demod, scrambler, Kalman-RTS, FFT
   correlation. Improve in place if needed; never fork a second copy.
5. Stateless RX windows: each analysis window is decoded from scratch;
   cross-window state is limited to the session store (decoded CWs by ESI) and
   a SFO/CFO prior used as a hint, never as a hard commitment.
6. Thresholds are relative (peak vs. sidelobe/median statistics), never absolute
   energy fractions.
7. English for code, comments, identifiers, commits. French only for strings
   shown to end users in the GUI.
8. Every DSP module ships unit tests; every PHY feature ships a test that runs
   TX -> channel simulator -> RX. `cargo test --workspace` and
   `cargo clippy --workspace -- -D warnings` must pass before you finish.
9. Performance budget: RX must run at <= 0.5x realtime on a Raspberry Pi 4
   (aarch64, release-fast profile) for the most expensive profile.
10. Small commits, one concern each. Update docs/V5_FRAME_SPEC.md only when
    asked, and docs/CHANGELOG-dev.md at each step.
Spécification V5 figée
Ce texte devient docs/V5_FRAME_SPEC.md en P0. Il fixe les décisions prises : pas de préambule ni de marqueurs, pilotes PN qui portent toute la synchronisation, un seul CTRL par supertrame, centre à 1 400 Hz pour les profils à 1 500 Bd. FAST et MEGA disparaissent.
# V5 frame specification (fmt_version = 5)

## 1. Channel and audio
- Audio 48 kHz mono. Channel family: FM only in this phase (NBFM via repeater).
- Measured end-to-end envelope via HB9MM (4 stations): -3 dB band ~560-2200 Hz,
  SNR 15-30 dB, TX sweet spot -6 to -9 dBFS. Design for that envelope.

## 2. Profiles (data, not switches)
| name    | const   | LDPC | Rs (Bd) | sps | beta | pilots d/p | centre Hz |
| ULTRA   | QPSK    | 1/2  | 500     | 96  | 0.25 | 16/2       | 1200      |
| ROBUST  | QPSK    | 1/2  | 1000    | 48  | 0.25 | 32/2       | 1300      |
| NORMAL  | 8PSK    | 1/2  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH    | 16APSK  | 3/4  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH56  | 16APSK  | 5/6  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH+   | 32APSK  | 3/4  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH+56 | 32APSK  | 5/6  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH++  | 64APSK  | 3/4  | 1500    | 32  | 0.20 | 16/2       | 1400      |
APSK radii as in the legacy profiles (DVB-S2/S2X tables). profile_index 0..7
in this table order. LDPC: WiMAX N=2304 (Z=96).

## 3. Burst structure
[LEAD-IN][SF 0][SF 1]...[SF n-1][EOT]
- LEAD-IN: LEAD_IN_MS = 400 ms of random QPSK symbols at the profile's Rs
  (fixed seed). Only purpose: open the repeater, settle squelch/AGC.
  Never used for synchronisation.
- EOT: one CTRL block with flag EOT, sent twice back to back, no codewords.

## 4. Superframe (SF)
[CTRL (128 sym)][CW 0][CW 1]...[CW N-1]
- N = max(1, floor((SF_TARGET_S * Rs - 128) / L_CW)), SF_TARGET_S = 4.0.
- L_CW = codeword length in symbols including its pilots:
  data symbols ceil(2304 / bps), then after every d data symbols p pilot
  symbols (last group padded to d with data padding).
- L_SF = 128 + N * L_CW. Constant per profile: the RX knows the exact grid.
- If the SF carries META (flag in CTRL), CW 0 is the META codeword and the SF
  carries N+1 codewords (it is longer by one L_CW_META). META is sent in SF 0
  of every burst and then at least every META_EVERY_S = 16 s.

## 5. Pilots (the synchronisation carrier)
- Pilot symbols are QPSK exp(j*(pi/4 + q*pi/2)), q from a PN generator
  (xorshift64*, documented) seeded by (profile_index) and indexed by the
  pilot's absolute index k inside the SF (k = 0 at the first pilot after
  CTRL). The sequence restarts at every SF: the pilot pattern of one SF is a
  fixed template per profile.
- Pilot and CTRL symbols are emitted at the outer-ring radius of the data
  constellation (same rule as the legacy training amplitude).
- No periodic pattern anywhere (no n mod 4 pilots).

## 6. CTRL block (128 QPSK symbols)
- 32 sync symbols: PN QPSK seeded by (profile_index, 0xC781). Part of the
  detection template.
- 96 payload symbols: 12 bytes, Golay(24,12) x 8 -> 192 bits -> 96 QPSK.
  Layout (big-endian):
    fmt_version 1 B (= 5) | profile_index 1 B | flags 1 B |
    session_id 2 B | base_esi 3 B | sf_counter 2 B | reserved 1 B | crc8 1 B
  flags: bit0 META (CW 0 is META), bit1 LAST_SF, bit2 EOT.
- base_esi = RaptorQ ESI of the first DATA codeword of this SF.

## 7. Codewords
- DATA CW: one RaptorQ encoding packet of k_bytes = K_LDPC/8 bytes, scrambled
  (existing G3RUH scrambler), LDPC encoded, interleaved, mapped with the
  profile constellation. ESI(CW j of SF) = base_esi + j (META excluded).
- META CW: AppHeader, always QPSK + LDPC 1/2 regardless of profile, so any
  receiver able to decode data can decode META.

## 8. Receiver contract (normative behaviour)
- Detection = FFT cross-correlation of the raw passband against one template
  per profile (CTRL sync + all pilots of one SF, data = 0). Threshold relative
  to the correlation sidelobe statistics of the same window.
- Timing and SFO: correlate >= 4 sub-blocks of the template, fit a line to
  the sub-sample peak positions: intercept = timing, slope = SFO. Search
  range +-200 ppm. No phase unwrapping across SFs.
- Equaliser: T/2 fractionally spaced FFE, coefficients by regularised least
  squares on all known symbols (pilots + CTRL sync) of the SF; no LMS warm-up.
- Phase: per pilot-group phase observations, Kalman-RTS smoothing over the SF.
- Windows are stateless (see CLAUDE.md rule 5). Decoded CWs are deduplicated
  by ESI in the session store.
- CFO: FM family assumes 0 Hz (deadband 1.5 Hz). QO-100/HF out of scope.

## 9. Targets (acceptance)
- Net bit rates within 2 % of the values computed from this spec
  (P1 deliverable). Reference without META, from the design study:
  ULTRA 404, ROBUST 909, NORMAL 2071, HIGH 4139, HIGH++ 5866 bit/s.
- On bench scenarios S1-S4: decode success >= legacy on every scenario.
- SFO: correct lock over -200..+200 ppm, including -105 ppm (measured OTA).
- CPU: RX <= 0.5x realtime on Raspberry Pi 4 for HIGH++.
# V5 frame specification (fmt_version = 5)

Frozen decisions: no preamble and no sync words; PN pilots carry all of the
synchronisation; one CTRL block per superframe; centre 1400 Hz for the
1500 Bd profiles; the FAST and MEGA profiles are dropped.

## 1. Channel and audio
- Audio 48 kHz mono. Channel family: FM only in this phase (NBFM via repeater).
- Measured end-to-end envelope via HB9MM (4 stations): -3 dB band ~560-2200 Hz,
  SNR 15-30 dB, TX sweet spot -6 to -9 dBFS. Design for that envelope.

## 2. Profiles (data, not switches)
| name    | const   | LDPC | Rs (Bd) | sps | beta | pilots d/p | centre Hz |
|---------|---------|------|---------|-----|------|------------|-----------|
| ULTRA   | QPSK    | 1/2  | 500     | 96  | 0.25 | 16/2       | 1200      |
| ROBUST  | QPSK    | 1/2  | 1000    | 48  | 0.25 | 32/2       | 1300      |
| NORMAL  | 8PSK    | 1/2  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH    | 16APSK  | 3/4  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH56  | 16APSK  | 5/6  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH+   | 32APSK  | 3/4  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH+56 | 32APSK  | 5/6  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| HIGH++  | 64APSK  | 3/4  | 1500    | 32  | 0.20 | 16/2       | 1400      |
profile_index 0..7 in this table order. LDPC: WiMAX N=2304 (Z=96).

APSK ring ratios (DVB-S2 EN 302 307-1 / DVB-S2X EN 302 307-2 layouts, every
constellation normalised to Es = 1):
| const  | rings        | gamma (R2/R1, R3/R1, R4/R1) |
|--------|--------------|-----------------------------|
| 16APSK | 4+12         | 2.85                        |
| 32APSK | 4+12+16      | 2.84, 5.27                  |
| 64APSK | 4+12+20+28   | 2.4, 4.3, 7.0               |
The same ratios apply to the 3/4 and 5/6 variants of a constellation.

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
- Pilot and CTRL symbols are emitted at the outer-ring radius R_out of the
  data constellation. Every constellation has outer-ring points at the four
  QPSK angles, so pilots coincide with data points:
    QPSK, 8PSK: R_out = 1
    16APSK:     R_out = sqrt(4 / (1/g^2 + 3))
    32APSK:     R_out = g2 * sqrt(8 / (1 + 3 g1^2 + 4 g2^2))
    64APSK:     R_out = g3 * sqrt(16 / (1 + 3 g1^2 + 5 g2^2 + 7 g3^2))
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
- session_id (CTRL) = AppHeader.session_id & 0xFFFF. The full 32-bit
  session_id (FNV-1a over the content, mixed with the profile) is carried
  only by the META AppHeader and is the session key of the session store;
  the 16-bit CTRL value tags every SF so the RX can attribute codewords to a
  session and detect a session change without waiting for META.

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
- On bench scenarios S1-S4: decode success >= the previous NewModem release
  on every scenario.
- SFO: correct lock over -200..+200 ppm, including -105 ppm (measured OTA).
- CPU: RX <= 0.5x realtime on Raspberry Pi 4 for HIGH++.
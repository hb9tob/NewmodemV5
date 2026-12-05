# V5 frame specification (fmt_version = 5)

Frozen decisions: no preamble and no sync words; PN pilots carry all of the
synchronisation; one CTRL block per superframe; centre 1400 Hz for the
1500 Bd profiles; the FAST and MEGA profiles are dropped. HIGH and the
faster profiles run at an operator-selected symbol rate (section 2.1).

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
| HIGH    | 16APSK  | 3/4  | fast    | fast| 0.20 | 32/2       | fast      |
| HIGH56  | 16APSK  | 5/6  | fast    | fast| 0.20 | 32/2       | fast      |
| HIGH+   | 32APSK  | 3/4  | fast    | fast| 0.20 | 32/2       | fast      |
| HIGH+56 | 32APSK  | 5/6  | fast    | fast| 0.20 | 32/2       | fast      |
| HIGH++  | 64APSK  | 3/4  | fast    | fast| 0.20 | 16/2       | fast      |
profile_index 0..7 in this table order. LDPC: WiMAX N=2304 (Z=96).
"fast" = the fast rate of section 2.1 (Rs, sps and centre of one row).

### 2.1 Fast rate (operator setting)
HIGH, HIGH56, HIGH+, HIGH+56 and HIGH++ share one symbol rate, the fast
rate, chosen by the operator from this table. Rs = 48000 / sps. Default:
2000 Bd. ULTRA, ROBUST and NORMAL do not depend on it.
| sps | Rs (Bd) | centre Hz | occupied band Hz (centre +- 0.6 Rs) |
|-----|---------|-----------|-------------------------------------|
| 32  | 1500    | 1400      | 500-2300                            |
| 28  | 1714.29 | 1400      | 371-2429                            |
| 26  | 1846.15 | 1450      | 342-2558                            |
| 24  | 2000    | 1500      | 300-2700 (default)                  |
| 22  | 2181.82 | 1610      | 301-2919                            |
| 20  | 2400    | 1740      | 300-3180                            |
| 18  | 2666.67 | 1900      | 300-3500                            |
- The fast rate is NOT signalled on air (CTRL carries profile_index only).
  TX and RX must be set to the same fast rate; a receiver searches and
  decodes only the fast profiles of its own fast rate (plus ULTRA, ROBUST
  and NORMAL). Frame sequences (section 5) do not depend on the rate.
- Every quantity derived from Rs (N, L_SF, lead-in length, net rates) uses
  the Rs of the selected fast rate.
- Rationale: on-air trials through HB9MM (2026-12-04/05, see
  docs/symbol_rate_trials.html) lost 1 codeword in 6762 from 1714 to 2667 Bd;
  the choice is left to the operator until community trials settle it.
  Above 2000 Bd the band exceeds the envelope of section 1.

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
  (fixed seed), at unit radius (the mean power of the Es = 1 data
  constellations). Its content is informative: the RX never uses it; it
  must not correlate with the detection template (the reference TX uses
  the PN sequence of tag 0x1EAD, section 5). Only purpose: open the repeater, settle squelch/AGC.
  Never used for synchronisation.
- EOT: one CTRL block with flag EOT, sent twice back to back, no codewords.
  Its base_esi is the next unsent ESI (base_esi of the last SF + N) and its
  sf_counter the number of SFs of the burst.

## 4. Superframe (SF)
[CTRL (128 sym)][CW 0][CW 1]...[CW N-1]
- N = max(1, floor((SF_TARGET_S * Rs - 128) / L_CW)), SF_TARGET_S = 4.0.
- L_CW = codeword length in symbols including its pilots:
  data symbols ceil(2304 / bps), then after every d data symbols p pilot
  symbols (last group padded to d with padding symbols). Padding symbols
  carry PN bits (bps bits per symbol, MSB first) mapped with the
  constellation of their codeword; the padding PN sequence (section 5,
  tag 0xFA11) restarts at
  every SF and is indexed by the padding symbol's index k inside the SF
  (META included). Only 32APSK has padding (461 data symbols in 15 groups
  of 32: 19 padding symbols per codeword).
- L_SF = 128 + N * L_CW. Constant per profile: the RX knows the exact grid.
- If the SF carries META (flag in CTRL), CW 0 is the META codeword and the SF
  carries N+1 codewords (it is longer by one L_CW_META). L_CW_META is the
  L_CW formula applied to a QPSK codeword (1152 data symbols) with the
  profile's d/p pilot pattern.
- META placement: SF 0 of every burst carries META; a later SF carries META
  when, without it, the next SF would start more than META_EVERY_S = 16 s
  after the start of the last SF that carried META. The interval between two
  META SFs therefore never exceeds 16 s, and META is not sent more often.

## 5. Pilots (the synchronisation carrier)
- PN generator: xorshift64* (state update x ^= x >> 12; x ^= x << 25;
  x ^= x >> 27; output x * 0x2545F4914F6CDD1D mod 2^64). Each output i gives
  q_i = output_i >> 62 (two most significant bits) and the QPSK symbol
  R * exp(j*(pi/4 + q_i*pi/2)).
- Seeding: the sequence named (profile_index, tag) starts from the state
  splitmix64((tag << 8) | profile_index), with splitmix64(v):
  z = v + 0x9E3779B97F4A7C15; z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9;
  z = (z ^ (z >> 27)) * 0x94D049BB133111EB; result z ^ (z >> 31)
  (all mod 2^64). Tags: frame sequence 0, group padding 0xFA11 (section 4;
  one bit per output, the most significant), lead-in 0x1EAD (informative).
- Frame sequence (tag 0): outputs 0..31 are the CTRL sync symbols
  (section 6); pilot k of the SF is output 32 + k (k = 0 at the first pilot
  after CTRL; k runs across all codewords of the SF, META included). The
  sequence restarts at every CTRL block: the CTRL sync + pilot pattern of
  one SF is a fixed template per profile, and the group padding keeps every
  pilot on the d+p grid so the same template matches SFs with META. No seed
  optimisation: Monte Carlo measurements show the template sidelobes are
  set by the unknown data, not by the seed.
- Pilot and CTRL symbols are emitted at the outer-ring radius R_out of the
  data constellation. Every constellation has outer-ring points at the four
  QPSK angles, so pilots coincide with data points:
    QPSK, 8PSK: R_out = 1
    16APSK:     R_out = sqrt(4 / (1/g^2 + 3))
    32APSK:     R_out = g2 * sqrt(8 / (1 + 3 g1^2 + 4 g2^2))
    64APSK:     R_out = g3 * sqrt(16 / (1 + 3 g1^2 + 5 g2^2 + 7 g3^2))
- No periodic pattern anywhere (no n mod 4 pilots).

## 6. CTRL block (128 QPSK symbols)
- 32 sync symbols: outputs 0..31 of the profile's frame sequence
  (section 5), at R_out. Part of the detection template.
- 96 payload symbols: 12 bytes, Golay(24,12) x 8 -> 192 bits -> 96 QPSK.
  Layout (big-endian):
    fmt_version 1 B (= 5) | profile_index 1 B | flags 1 B |
    session_id 2 B | base_esi 3 B | sf_counter 2 B | reserved 1 B | crc8 1 B
  flags: bit0 META (CW 0 is META), bit1 LAST_SF, bit2 EOT.
  reserved = 0. crc8: CRC-8, polynomial 0x07, init 0xFF, no reflection,
  over the 11 preceding bytes.
- sf_counter = index of the SF in its burst, starting at 0.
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
  receiver able to decode data can decode META. AppHeader.mode_code =
  profile_index; AppHeader.hash_short = low 16 bits of the CRC-32 (IEEE) of
  the payload envelope bytes.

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
- Future improvement (noted 2026-12-03, NOT implemented; the rules above
  apply): backward decoding of an SF cut at the start of the reception
  (RX joining a burst in progress, head truncated). Its CTRL is lost, but
  the next SF fixes its grid: start = start(next) - L_SF (or L_SF+META,
  from the META schedule), base_esi = base_esi(next) - N. The equaliser
  and phase of the next SF, trained there on all its known symbols, are
  rewound onto the cut SF instead of training on its partial pilots; only
  codewords received in full are decoded. Expected gain on bench S5 (RX
  6 s into the burst): HIGH 6 and HIGH++ 10 more codewords, enough for
  the file (135 -> 141 and 130 -> 140 unique ESIs for K = 139).

## 9. Targets (acceptance)
- Net bit rates within 2 % of the values computed from this spec
  (P1 deliverable). Reference without META, from the design study, with
  the 1500 Bd fast rate: ULTRA 404, ROBUST 909, NORMAL 2071, HIGH 4139,
  HIGH++ 5866 bit/s.
- On bench scenarios S1-S4: decode success >= the previous NewModem release
  on every scenario.
- SFO: correct lock over -200..+200 ppm, including -105 ppm (measured OTA).
- CPU: RX <= 0.5x realtime on Raspberry Pi 4 for HIGH++ at the fastest
  fast rate.

## Appendix A. Derived geometry per profile and fast rate (informative, generated)
Generated by `cargo run -p v5-phy --bin v5-profile-table`; do not edit by
hand (a v5-phy test fails when this table and the code disagree).
L_CW_META = META codeword (QPSK, LDPC 1/2) with the profile pilot pattern.
Overhead = share of the symbols of a superframe without META that carry no
codeword data (CTRL, pilots, group padding). ULTRA, ROBUST and NORMAL are
listed once; the fast profiles once per fast rate. "META <= 16 s" = long-run rate
with META in SF 0 and then whenever the next SF would otherwise start more
than 16 s after the last META SF (lead-in and EOT excluded).

<!-- BEGIN generated: v5-profile-table -->
| profile | Rs (Bd) | L_CW | L_CW_META | N | L_SF (sym) | L_SF (s) | L_SF+META (s) | overhead % | net bit/s, no META | net bit/s, META <= 16 s | sec. 9 ref | deviation |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| ULTRA | 500.00 | 1296 | 1296 | 1 | 1424 | 2.848 | 5.440 | 19.10 | 404.5 | 329.4 | 404 | +0.12 % |
| ROBUST | 1000.00 | 1224 | 1224 | 3 | 3800 | 3.800 | 5.024 | 9.05 | 909.5 | 821.3 | 909 | +0.05 % |
| NORMAL | 1500.00 | 816 | 1224 | 7 | 5840 | 3.893 | 4.709 | 7.95 | 2071.2 | 1935.7 | 2071 | +0.01 % |
| HIGH | 1500.00 | 612 | 1224 | 9 | 5636 | 3.757 | 4.573 | 8.02 | 4139.1 | 3925.7 | 4139 | +0.00 % |
| HIGH56 | 1500.00 | 612 | 1224 | 9 | 5636 | 3.757 | 4.573 | 8.02 | 4599.0 | 4361.9 | - | - |
| HIGH+ | 1500.00 | 510 | 1224 | 11 | 5738 | 3.825 | 4.641 | 11.62 | 4969.0 | 4639.1 | - | - |
| HIGH+56 | 1500.00 | 510 | 1224 | 11 | 5738 | 3.825 | 4.641 | 11.62 | 5521.1 | 5154.6 | - | - |
| HIGH++ | 1500.00 | 432 | 1296 | 13 | 5744 | 3.829 | 4.693 | 13.09 | 5866.3 | 5455.6 | 5866 | +0.01 % |
| HIGH | 1714.29 | 612 | 1224 | 10 | 6248 | 3.645 | 4.359 | 7.81 | 4741.2 | 4519.8 | - | - |
| HIGH56 | 1714.29 | 612 | 1224 | 10 | 6248 | 3.645 | 4.359 | 7.81 | 5268.0 | 5022.0 | - | - |
| HIGH+ | 1714.29 | 510 | 1224 | 13 | 6758 | 3.942 | 4.656 | 11.32 | 5698.4 | 5373.6 | - | - |
| HIGH+56 | 1714.29 | 510 | 1224 | 13 | 6758 | 3.942 | 4.656 | 11.32 | 6331.5 | 5970.7 | - | - |
| HIGH++ | 1714.29 | 432 | 1296 | 15 | 6608 | 3.855 | 4.611 | 12.83 | 6724.3 | 6310.9 | - | - |
| HIGH | 1846.15 | 612 | 1224 | 11 | 6860 | 3.716 | 4.379 | 7.64 | 5115.4 | 4896.3 | - | - |
| HIGH56 | 1846.15 | 612 | 1224 | 11 | 6860 | 3.716 | 4.379 | 7.64 | 5683.8 | 5440.4 | - | - |
| HIGH+ | 1846.15 | 510 | 1224 | 14 | 7268 | 3.937 | 4.600 | 11.20 | 6145.0 | 5818.4 | - | - |
| HIGH+56 | 1846.15 | 510 | 1224 | 14 | 7268 | 3.937 | 4.600 | 11.20 | 6827.8 | 6464.9 | - | - |
| HIGH++ | 1846.15 | 432 | 1296 | 16 | 7040 | 3.813 | 4.515 | 12.73 | 7250.3 | 6930.4 | - | - |
| HIGH | 2000.00 | 612 | 1224 | 12 | 7472 | 3.736 | 4.348 | 7.49 | 5550.3 | 5332.0 | - | - |
| HIGH56 | 2000.00 | 612 | 1224 | 12 | 7472 | 3.736 | 4.348 | 7.49 | 6167.0 | 5924.4 | - | - |
| HIGH+ | 2000.00 | 510 | 1224 | 15 | 7778 | 3.889 | 4.501 | 11.10 | 6665.0 | 6332.4 | - | - |
| HIGH+56 | 2000.00 | 510 | 1224 | 15 | 7778 | 3.889 | 4.501 | 11.10 | 7405.5 | 7036.0 | - | - |
| HIGH++ | 2000.00 | 432 | 1296 | 18 | 7904 | 3.952 | 4.600 | 12.55 | 7870.4 | 7462.1 | - | - |
| HIGH | 2181.82 | 612 | 1224 | 14 | 8696 | 3.986 | 4.547 | 7.27 | 6069.7 | 5797.2 | - | - |
| HIGH56 | 2181.82 | 612 | 1224 | 14 | 8696 | 3.986 | 4.547 | 7.27 | 6744.2 | 6441.3 | - | - |
| HIGH+ | 2181.82 | 510 | 1224 | 16 | 8288 | 3.799 | 4.360 | 11.00 | 7278.3 | 7019.2 | - | - |
| HIGH+56 | 2181.82 | 510 | 1224 | 16 | 8288 | 3.799 | 4.360 | 11.00 | 8087.0 | 7799.1 | - | - |
| HIGH++ | 2181.82 | 432 | 1296 | 19 | 8336 | 3.821 | 4.415 | 12.48 | 8593.3 | 8271.4 | - | - |
| HIGH | 2400.00 | 612 | 1224 | 15 | 9308 | 3.878 | 4.388 | 7.18 | 6683.3 | 6402.3 | - | - |
| HIGH56 | 2400.00 | 612 | 1224 | 15 | 9308 | 3.878 | 4.388 | 7.18 | 7425.9 | 7113.7 | - | - |
| HIGH+ | 2400.00 | 510 | 1224 | 18 | 9308 | 3.878 | 4.388 | 10.85 | 8019.9 | 7682.8 | - | - |
| HIGH+56 | 2400.00 | 510 | 1224 | 18 | 9308 | 3.878 | 4.388 | 10.85 | 8911.0 | 8536.5 | - | - |
| HIGH++ | 2400.00 | 432 | 1296 | 21 | 9200 | 3.833 | 4.373 | 12.35 | 9466.4 | 9144.4 | - | - |
| HIGH | 2666.67 | 612 | 1224 | 17 | 10532 | 3.950 | 4.409 | 7.03 | 7437.9 | 7160.5 | - | - |
| HIGH56 | 2666.67 | 612 | 1224 | 17 | 10532 | 3.950 | 4.409 | 7.03 | 8264.3 | 7956.1 | - | - |
| HIGH+ | 2666.67 | 510 | 1224 | 20 | 10328 | 3.873 | 4.332 | 10.73 | 8923.3 | 8666.0 | - | - |
| HIGH+56 | 2666.67 | 510 | 1224 | 20 | 10328 | 3.873 | 4.332 | 10.73 | 9914.8 | 9628.9 | - | - |
| HIGH++ | 2666.67 | 432 | 1296 | 24 | 10496 | 3.936 | 4.422 | 12.20 | 10536.6 | 10120.1 | - | - |
<!-- END generated -->

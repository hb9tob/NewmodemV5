# V5 frame specification (fmt_version = 5)

Frozen decisions: no preamble and no sync words; PN pilots carry all of the
synchronisation; one CTRL block per superframe; centre 1400 Hz for the
FM 1500 Bd profiles; the FAST and MEGA profiles are dropped. Each channel family
has its own profile table (section 2.1); every profile has a fixed symbol rate.

## 1. Channel and audio
- Audio 48 kHz mono, real passband, for every channel family. Channel
  families:
  - FM: NBFM via repeater.
  - QO-100: linear SSB (USB) through the QO-100 narrowband transponder,
    occupied band at most 2.7 kHz up to 2000 Bd. The 2400 Bd profiles
    (section 2.2) assume a receiving station with an SDR receiver of
    3.8 kHz audio bandwidth, so that the received band stays inside the
    receiver when it is tuned to within 300 Hz. The whole CFO range of
    section 8 takes an SDR receiver with an RX audio shift of 2200 Hz and
    an audio band up to 7.2 kHz; a narrower receiver finds the stations
    that its filter passes. Impairments: carrier
    offset (uplink frequency error of the other stations, LNB drift), LNB
    phase noise, SFO of the sound card / SDR clock, AWGN. No Doppler worth modelling.
  HF gets its own profile table later (section 2.1); out of scope here.
- QO-100 RX audio shift: a station setting (Hz, default 0), the known
  offset of the station's receive audio relative to the transmitted audio
  (e.g. a known LNB offset not corrected in the tuning). A signal sent at
  audio frequency f is expected at f + shift; the remaining unknown offset
  is the CFO of section 8.
- FM: measured end-to-end envelope via HB9MM (4 stations): -3 dB band ~560-2200 Hz,
  SNR 15-30 dB, TX sweet spot -6 to -9 dBFS. Design for that envelope.

## 2. Profiles of the FM family (data, not switches)
| idx | name     | const   | LDPC | Rs (Bd) | sps | beta | pilots d/p | centre Hz |
|-----|----------|---------|------|---------|-----|------|------------|-----------|
| 0   | ULTRA    | QPSK    | 1/2  | 500     | 96  | 0.25 | 16/2       | 1200      |
| 1   | ROBUST   | QPSK    | 1/2  | 1000    | 48  | 0.25 | 32/2       | 1300      |
| 2   | NORMAL   | 8PSK    | 1/2  | 1500    | 32  | 0.20 | 32/2       | 1400      |
| 3   | HIGH     | 16APSK  | 3/4  | 2000    | 24  | 0.20 | 32/2       | 1500      |
| 4   | HIGH56   | 16APSK  | 5/6  | 2000    | 24  | 0.20 | 32/2       | 1500      |
| 5   | HIGH+    | 32APSK  | 3/4  | 2000    | 24  | 0.20 | 32/2       | 1500      |
| 6   | HIGH+56  | 32APSK  | 5/6  | 2000    | 24  | 0.20 | 32/2       | 1500      |
| 7   | HIGH++   | 64APSK  | 3/4  | 2000    | 24  | 0.20 | 16/2       | 1500      |
| 8   | TURBO+   | 32APSK  | 3/4  | 2400    | 20  | 0.20 | 32/2       | 1740      |
| 9   | TURBO++  | 64APSK  | 3/4  | 2400    | 20  | 0.20 | 16/2       | 1740      |
| 10  | INSANE+  | 32APSK  | 3/4  | 2666.67 | 18  | 0.20 | 32/2       | 1900      |
| 11  | INSANE++ | 64APSK  | 3/4  | 2666.67 | 18  | 0.20 | 16/2       | 1900      |
| 12  | HIGH8    | 8PSK    | 3/4  | 2000    | 24  | 0.20 | 32/2       | 1500      |
| 13  | TURBO8   | 8PSK    | 3/4  | 2400    | 20  | 0.20 | 32/2       | 1740      |
| 14  | INSANE8  | 8PSK    | 3/4  | 2666.67 | 18  | 0.20 | 32/2       | 1900      |
| 15  | HIGH128  | 128APSK | 3/4  | 2000    | 24  | 0.20 | 16/2       | 1500      |
| 16  | HIGH256  | 256APSK | 3/4  | 2000    | 24  | 0.20 | 16/2       | 1500      |
| 17  | TURBO128 | 128APSK | 3/4  | 2400    | 20  | 0.20 | 16/2       | 1740      |
| 18  | TURBO256 | 256APSK | 3/4  | 2400    | 20  | 0.20 | 16/2       | 1740      |
| 19  | INSANE128| 128APSK | 3/4  | 2666.67 | 18  | 0.20 | 16/2       | 1900      |
| 20  | INSANE256| 256APSK | 3/4  | 2666.67 | 18  | 0.20 | 16/2       | 1900      |
| 21  | HIGH4    | QPSK    | 3/4  | 2000    | 24  | 0.20 | 32/2       | 1500      |
| 22  | TURBO4   | QPSK    | 3/4  | 2400    | 20  | 0.20 | 32/2       | 1740      |
| 23  | INSANE4  | QPSK    | 3/4  | 2666.67 | 18  | 0.20 | 32/2       | 1900      |
profile_index = idx (CTRL, 1 byte). LDPC: WiMAX N=2304 (Z=96). Rs = 48000 / sps.
Occupied band (centre +- 0.6 Rs): ULTRA 900-1500 Hz, ROBUST 700-1900 Hz,
NORMAL 500-2300 Hz, HIGH family (HIGH4, HIGH8, HIGH128, HIGH256 included) 300-2700 Hz, TURBO
(TURBO4, TURBO8, TURBO128, TURBO256 included) 300-3180 Hz, INSANE (INSANE4, INSANE8,
INSANE128, INSANE256 included) 300-3500 Hz.

### 2.1 Channel families
- The channel family (FM, QO-100; later HF) is a station setting. Each
  family has its own profile table and its own profile_index numbering.
  Each family also defines its carrier-offset policy (section 8).
- The family is NOT signalled on air: TX and RX must be set to the same
  family. A receiver searches and decodes only the profiles of its family
  (the operator may search a subset of them).
- The FM table (section 2) and the QO-100 table (section 2.2) are defined
  in this phase; HF later.
- Rationale for the rates: on-air trials through HB9MM (2026-12-04/05, see
  docs/symbol_rate_trials.html and docs/session_2026-12-05.html) lost 1
  codeword in 6762 from 1714 to 2667 Bd, and HIGH++ at 2666.67 Bd worked
  well through HB9MM. Above 2000 Bd the band exceeds the envelope of
  section 1.
- Rationale for the 8PSK 3/4 profiles (HIGH8, TURBO8, INSANE8): on the
  bench of 2026-12-09 (repeater, 2 hops, 30 kB, repair 10 %, SNR 15-30
  dB), a station TX overdriven by up to +15 dB and an RF echo on the
  uplink (20-40 us, -3 / -1 dB, Doppler 0.3 Hz), alone or combined, cost
  HIGH8 at most 2 codewords in 158 and TURBO8 at most 13, file always
  decoded, while HIGH+ failed at every SNR from +12 dB and kept 16-25
  codewords lost at 30 dB with the -1 dB echo. INSANE8 fails at 15 dB
  even on the clean link.
- The 128APSK / 256APSK 3/4 profiles (HIGH, TURBO and INSANE rates)
  are in the table to be evaluated on air, on the best links only: DVB-S2X lists their ideal
  AWGN threshold at Es/N0 17.7 / 19.6 dB (64APSK 11/15: 14.8 dB). The
  digit is the constellation order, as for HIGH8. The operator may
  exclude them from the searched subset (section 2.1).

APSK ring ratios (DVB-S2 EN 302 307-1 / DVB-S2X EN 302 307-2 layouts, every
constellation normalised to Es = 1):
| const  | rings        | gamma (R2/R1, R3/R1, R4/R1) |
|--------|--------------|-----------------------------|
| 16APSK | 4+12         | 2.85                        |
| 32APSK | 4+12+16      | 2.84, 5.27                  |
| 64APSK | 4+12+20+28   | 2.4, 4.3, 7.0               |
| 128APSK | 16+16+16+16+16+48 | 1.715, 2.118, 2.681, 2.75, 3.819 |
| 256APSK | 8 rings of 32 | 1.794, 2.409, 2.986, 3.579, 4.045, 4.5, 5.2 |
The same ratios apply to the 3/4 and 5/6 variants of a constellation.
128APSK and 256APSK are the DVB-S2X constellations of EN 302 307-2
V1.4.1 sections 5.4.6 and 5.4.7 (labels: Tables 14b and 15b/15c), with
the radius ratios of LDPC identifier 135/180 (= 3/4, Tables 14a and 15a).

### 2.2 Profiles of the QO-100 family (data, not switches)
| idx | name   | const   | LDPC | Rs (Bd) | sps | beta | pilots d/p | centre Hz |
|-----|--------|---------|------|---------|-----|------|------------|-----------|
| 0   | ULTRA  | QPSK    | 1/2  | 500     | 96  | 0.20 | 16/2       | 1450      |
| 1   | ROBUST | QPSK    | 1/2  | 1000    | 48  | 0.20 | 32/2       | 1450      |
| 2   | NORMAL | 8PSK    | 1/2  | 1500    | 32  | 0.20 | 32/2       | 1450      |
| 3   | HIGH8  | 8PSK    | 3/4  | 2000    | 24  | 0.15 | 32/2       | 1450      |
| 4   | HIGH   | 16APSK  | 3/4  | 2000    | 24  | 0.15 | 32/2       | 1450      |
| 6   | HIGH+  | 32APSK  | 3/4  | 2000    | 24  | 0.15 | 32/2       | 1450      |
| 7   | HIGH4  | QPSK    | 3/4  | 2000    | 24  | 0.15 | 32/2       | 1450      |
| 8   | TURBO4 | QPSK    | 3/4  | 2400    | 20  | 0.15 | 32/2       | 1500      |
| 9   | TURBO8 | 8PSK    | 3/4  | 2400    | 20  | 0.15 | 32/2       | 1500      |
| 10  | TURBO  | 16APSK  | 3/4  | 2400    | 20  | 0.15 | 32/2       | 1500      |
| 11  | TURBO+ | 32APSK  | 3/4  | 2400    | 20  | 0.15 | 32/2       | 1500      |
| 12  | TURBO++| 64APSK  | 3/4  | 2400    | 20  | 0.15 | 16/2       | 1500      |
profile_index = idx (CTRL, 1 byte), numbered within the QO-100 family.
Index 5 is not assigned (former HIGH56, 16APSK 5/6, removed: too fragile
on air) and is never reused. LDPC: WiMAX N=2304 (Z=96). Rs = 48000 / sps.
Sections 3 to 7 apply unchanged.
Occupied band (centre +- Rs(1+beta)/2): ULTRA 1150-1750 Hz, ROBUST
850-2050 Hz, NORMAL 550-2350 Hz, 2000 Bd profiles 300-2600 Hz, all inside
the 2.7 kHz of section 1. 2400 Bd profiles 120-2880 Hz: wider than the
2.7 kHz: the TX SSB filter (2.7 kHz) cuts the upper roll-off edge, which
the equaliser (section 8) absorbs, and the receiver is the 3.8 kHz SDR of
section 1.
- HIGH4 and TURBO4 (QPSK 3/4) follow the naming of HIGH8 / TURBO8: the
  digit is the constellation order.
- HIGH+, the TURBO profiles and their 2400 Bd band are in the table to be
  evaluated on air (TURBO++: 64APSK with the 16/2 pilot pattern of the FM
  64APSK profiles); the operator may exclude them from the searched subset
  (section 2.1).
- Rationale for beta 0.15 at 2000 Bd: AWGN waterfalls identical to beta
  0.20 within 0.5 dB, 100 Hz less band, +0.35..+0.49 dB passband PAPR
  (docs/beta_qo100_comparison.html, results/beta_span/).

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
  (META included). Only 32APSK and 128APSK have padding (32APSK: 461
  data symbols in 15 groups of 32, 19 padding symbols per codeword;
  128APSK: 330 data symbols in 21 groups of 16, 6 padding symbols per
  codeword).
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
  data constellation. Up to 64APSK every constellation has outer-ring
  points at the four QPSK angles, so pilots coincide with data points; the
  DVB-S2X 128APSK and 256APSK outer rings have none, and their pilots lie
  on the outer ring between data points:
    QPSK, 8PSK: R_out = 1
    16APSK:     R_out = sqrt(4 / (1/g^2 + 3))
    32APSK:     R_out = g2 * sqrt(8 / (1 + 3 g1^2 + 4 g2^2))
    64APSK:     R_out = g3 * sqrt(16 / (1 + 3 g1^2 + 5 g2^2 + 7 g3^2))
    128APSK:    R_out = g5 * sqrt(8 / (1 + g1^2 + g2^2 + g3^2 + g4^2 + 3 g5^2))
    256APSK:    R_out = g7 * sqrt(8 / (1 + g1^2 + g2^2 + ... + g7^2))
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
  session_id (FNV-1a over the content, mixed with T = k_bytes, the RaptorQ
  symbol size of section 7) is carried only by the META AppHeader and is
  the session key of the session store; the 16-bit CTRL value tags every SF
  so the RX can attribute codewords to a session and detect a session change
  without waiting for META.
- Profiles with the same T carry the same bytes at the same ESI for a given
  content: a session may continue in another profile of the same LDPC rate
  (e.g. a later burst in a more robust profile) and its codewords add up.
  Profiles of different T give different sessions, never merged.

## 7. Codewords
- DATA CW: one RaptorQ encoding packet of k_bytes = K_LDPC/8 bytes, scrambled
  (existing G3RUH scrambler), LDPC encoded, interleaved, mapped with the
  profile constellation. When 2304 is not a multiple of bps, zero bits
  are appended after LDPC encoding up to the next multiple (32APSK: 1,
  128APSK: 6) and enter the interleaver; the RX discards them. The bit
  interleaver read-out patterns of 128APSK and 256APSK are those of
  EN 302 307-2 Table 9a for 135/180 (4250316 and 50743612). ESI(CW j of SF) = base_esi + j (META excluded).
- META CW: AppHeader, always QPSK + LDPC 1/2 regardless of profile, so any
  receiver able to decode data can decode META. AppHeader.mode_code =
  profile_index; AppHeader.hash_short = low 16 bits of the CRC-32 (IEEE) of
  the payload envelope bytes.

## 8. Receiver contract (normative behaviour)
- Detection = FFT cross-correlation of the raw passband against one template
  per profile (CTRL sync + all pilots of one SF, data = 0). Threshold relative
  to the correlation sidelobe statistics of the same window. The carrier
  hypotheses at which the correlation is evaluated are set by the family's
  carrier policy (below).
- Timing and SFO: correlate >= 4 sub-blocks of the template and fit a line
  to the sub-sample peak positions: intercept = timing, slope = SFO, unless
  the family's carrier policy gives the SFO another way (QO-100: symbol-rate
  line, below), in which case the slope is fixed to that SFO and only the
  intercept is fitted. Search range +-200 ppm. No phase unwrapping across
  SFs.
- Equaliser: T/2 fractionally spaced FFE, coefficients by regularised least
  squares on all known symbols (pilots + CTRL sync) of the SF; no LMS warm-up.
- Phase: per pilot-group phase observations, Kalman-RTS smoothing over the SF.
- Windows are stateless (see CLAUDE.md rule 5). Decoded CWs are deduplicated
  by ESI in the session store.
- Carrier policy, per channel family (section 2.1):
  - FM: CFO = 0 (deadband 1.5 Hz). The carrier offset is tied to the
    clock (fc * eps, fc = profile centre, eps = SFO); the carrier phase of
    the sub-blocks refines the timing.
  - QO-100: CFO unknown within +-CFO_SEARCH_HZ = 2000 Hz around the
    expected audio centre (centre_hz + the station's RX audio shift,
    section 1). The carrier is NOT tied to the clock: the carrier phase is
    never used for timing or SFO. The receiver is either searching or
    following a burst (below). A search runs three steps per window:
    1. Symbol-rate line (pre-selection and SFO). Coarse CFO from the
       occupied-band power template (v5-dsp acquisition::cfo), per distinct
       occupied band. Then, per distinct symbol rate Rs of the searched
       profiles: downmix at the band centre + coarse CFO, RRC matched
       filter, squared magnitude |y|^2 at 4 samples per symbol, mean
       removed; its spectrum is evaluated around Rs over the SFO search
       range. Line ratio = peak power / median power of reference cells
       2..10 % away from Rs on either side (relative threshold, rule 6).
       The rate is on air when the ratio >= K_LINE = 40; the received
       rate Rs' at the peak gives SFO = Rs / Rs' - 1. |y|^2 removes the
       carrier, so the line and its SFO do not depend on the CFO or the
       carrier phase noise. Only the profiles whose rate is on air go to
       step 2, plus the profile of every superframe start predicted by the
       caller (grid prior). A window with no line runs no template
       correlation.
    2. Detection: the template correlation, on the selected profiles,
       evaluated non-coherently over M_det sub-blocks (sum of |c_m|^2) on a
       frequency grid around the coarse estimate. M_det and the grid step
       are chosen so that a residual offset of half a grid step costs
       <= 1 dB of metric: for a sub-block spanning T_sub seconds the loss is
       -20 log10 |sinc(df * T_sub)|, hence grid step <= 0.52 / T_sub. FM is
       the case M_det = 1, grid = the current clock hypotheses.
       Carrier line (QO-100): the carrier may move within the SF (a
       transmitter warming up: 1.7 Hz/s seen on air, 5 Hz over one SF,
       enough to cancel the later sub-blocks). Before the timing, the known
       symbols are summed in 64 groups of equal duration; the offset at the
       SF centre (within +-7 Hz of the detection peak) and the rate (within
       +-CFO_RATE_MAX = 3 Hz/s) are those that maximise the metric above
       over the M_det sub-blocks. The rate is then taken out of the window
       (quadratic phase around the SF centre). The CFO of the SF is the
       offset at its centre; its CTRL is read at the offset of its own time.
       Timing: the sub-block envelope peaks, line slope fixed to the step-1
       SFO.
    3. Fine CFO: the known symbols of the SF (CTRL sync + pilots) are read
       on the symbol grid of steps 1-2 and split into N_CFO = 32 blocks of
       equal duration; per block, the correlation with the known symbols
       gives a carrier phase. Phases unwrapped block to block within the SF
       only, line fitted by least squares weighted by |z_b|^2: fine CFO =
       slope (in Hz) minus fc * sfo, read with the rate of step 2 taken
       out. The window decoder derotates the window by that CFO.
    K_LINE and N_CFO are family data, measured in
    results/acquire/2026-12-12-stages: true lines >= 150 at the decoding
    limit of every profile (>= 17 at -8 dB in 2.7 kHz), largest false line
    21.8 on 10 min of noise and 93 on 10 min of speech (a false line only
    costs the step-2 CPU, never a detection); SFO error <= 5 ppm at the
    operating points; fine-CFO error 0.1..0.3 Hz under 1 Hz linewidth +
    0.3 Hz/s drift (4 blocks: 1.5..2.5 Hz).
    Limitation: two stations on the same rate in one window give one line;
    the weaker one is then detected with the stronger one's SFO.
    Searching (no burst under way, end of a burst, timeout). The carriers
    are tried in turn, each one only if those before found nothing:
    (a) a narrow grid around the CFO of the last superframe decoded, when
    there is one, kept from one burst to the next (after (b) when it is
    further than CFO_NEAR_HZ from the expected centre); (b) the coarse CFO
    within +-CFO_NEAR_HZ = 300 Hz of the expected centre, full grid, so
    that a stronger station further away does not hide the one tuned to;
    (c) in one search window out of FAR_EVERY = 3, the coarse CFO over
    +-CFO_SEARCH_HZ, full grid. Limitation: (c) keeps one carrier per
    occupied band, the strongest signal; another station, or speech, can
    hide a weaker one there. The first CTRL that
    decodes, even of a superframe still cut by the window end, gives the
    profile, the grid and the carrier: the receiver then follows the burst.
    Following. No other profile and no other symbol rate is searched.
    - Each superframe is analysed once it is complete, at the place the
      META schedule (section 4) predicts, on its own span of audio. The
      known symbols of the followed profile are correlated around the
      predicted start, the rate of the last superframe taken out, on a
      frequency grid around the predicted carrier: the last fine CFO plus
      that rate times the time between both SF centres; grid
      +-(CFO_DRIFT = 0.5 Hz/s, the error allowed on that prediction, times
      the time elapsed, plus one grid step), at most +-5 Hz. SFO: the line
      of the followed rate, else the SFO of the last superframe. Step 2
      (threshold, carrier line: what is left of the rate, timing) and step
      3 apply.
    - A superframe not found, or with codewords that failed, gets at most
      RETRY_MAX = 2 further attempts, on its missing codewords only:
      (1) at once, from the coarse CFO within +-CFO_NEAR_HZ of the
      predicted carrier and its full grid, same rate taken out, for the
      followed profile alone; (2) once the next superframe is decoded, with the CFO,
      SFO and start interpolated between its two neighbours (the start
      from the one before when a transmission gap separates them).
    - A superframe not found by attempt (1) counts as missed; the profile
      and the carrier are kept for the next one.
    - LAST_SF or EOT ends the burst: the search resumes on what follows the
      end of the burst only.
    - Timeout: after LOST_SFS = 2 consecutive superframes missed, the search
      resumes from the end of the last superframe found, so that a signal
      that started meanwhile is received.
    The inherited profile, CFO, SFO and start are hints (rule 5): each
    superframe must confirm them through its own known symbols.
    Limitation: while a burst is followed, another station is not searched.
  - The Kalman-RTS initial rate uncertainty and rate process noise are
    family data.
- A CFO hint may cross windows (rule 5): a hint only, never a commitment.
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
  (P1 deliverable). Reference without META, from the design study:
  ULTRA 404, ROBUST 909, NORMAL 2071 bit/s.
- On bench scenarios S1-S4: decode success >= the previous NewModem release
  on every scenario.
- SFO: correct lock over -200..+200 ppm, including -105 ppm (measured OTA).
- CPU: RX <= 0.5x realtime on Raspberry Pi 5 with every FM profile
  searched, while receiving INSANE++.
- QO-100: correct lock with CFO in [-2000, +2000] Hz around the expected
  audio centre (SDR receiver of section 1), CFO drift up to 0.5 Hz/s from one superframe to the
  next and up to 3 Hz/s within one (1.7 Hz/s seen on air at the start of a
  transmission), phase noise from the QO-100
  model of the bench, SFO -200..+200 ppm.
- QO-100 CPU: RX <= 0.5x realtime on Raspberry Pi 5 with every QO-100
  profile searched, while receiving TURBO+.

## Appendix A. Derived geometry per profile (informative, generated)
Generated by `cargo run -p v5-phy --bin v5-profile-table`; do not edit by
hand (a v5-phy test fails when this table and the code disagree).
L_CW_META = META codeword (QPSK, LDPC 1/2) with the profile pilot pattern.
Overhead = share of the symbols of a superframe without META that carry no
codeword data (CTRL, pilots, group padding). One row per FM profile.
"META <= 16 s" = long-run rate
with META in SF 0 and then whenever the next SF would otherwise start more
than 16 s after the last META SF (lead-in and EOT excluded).

<!-- BEGIN generated: v5-profile-table -->
| profile | Rs (Bd) | L_CW | L_CW_META | N | L_SF (sym) | L_SF (s) | L_SF+META (s) | overhead % | net bit/s, no META | net bit/s, META <= 16 s | sec. 9 ref | deviation |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| ULTRA | 500.00 | 1296 | 1296 | 1 | 1424 | 2.848 | 5.440 | 19.10 | 404.5 | 329.4 | 404 | +0.12 % |
| ROBUST | 1000.00 | 1224 | 1224 | 3 | 3800 | 3.800 | 5.024 | 9.05 | 909.5 | 821.3 | 909 | +0.05 % |
| NORMAL | 1500.00 | 816 | 1224 | 7 | 5840 | 3.893 | 4.709 | 7.95 | 2071.2 | 1935.7 | 2071 | +0.01 % |
| HIGH | 2000.00 | 612 | 1224 | 12 | 7472 | 3.736 | 4.348 | 7.49 | 5550.3 | 5332.0 | - | - |
| HIGH56 | 2000.00 | 612 | 1224 | 12 | 7472 | 3.736 | 4.348 | 7.49 | 6167.0 | 5924.4 | - | - |
| HIGH+ | 2000.00 | 510 | 1224 | 15 | 7778 | 3.889 | 4.501 | 11.10 | 6665.0 | 6332.4 | - | - |
| HIGH+56 | 2000.00 | 510 | 1224 | 15 | 7778 | 3.889 | 4.501 | 11.10 | 7405.5 | 7036.0 | - | - |
| HIGH++ | 2000.00 | 432 | 1296 | 18 | 7904 | 3.952 | 4.600 | 12.55 | 7870.4 | 7462.1 | - | - |
| TURBO+ | 2400.00 | 510 | 1224 | 18 | 9308 | 3.878 | 4.388 | 10.85 | 8019.9 | 7682.8 | - | - |
| TURBO++ | 2400.00 | 432 | 1296 | 21 | 9200 | 3.833 | 4.373 | 12.35 | 9466.4 | 9144.4 | - | - |
| INSANE+ | 2666.67 | 510 | 1224 | 20 | 10328 | 3.873 | 4.332 | 10.73 | 8923.3 | 8666.0 | - | - |
| INSANE++ | 2666.67 | 432 | 1296 | 24 | 10496 | 3.936 | 4.422 | 12.20 | 10536.6 | 10120.1 | - | - |
| HIGH8 | 2000.00 | 816 | 1224 | 9 | 7472 | 3.736 | 4.348 | 7.49 | 4162.7 | 3999.0 | - | - |
| TURBO8 | 2400.00 | 816 | 1224 | 11 | 9104 | 3.793 | 4.303 | 7.21 | 5010.9 | 4847.6 | - | - |
| INSANE8 | 2666.67 | 816 | 1224 | 12 | 9920 | 3.720 | 4.179 | 7.10 | 5574.2 | 5407.4 | - | - |
| HIGH128 | 2000.00 | 378 | 1296 | 20 | 7688 | 3.844 | 4.492 | 14.15 | 8990.6 | 8511.3 | - | - |
| HIGH256 | 2000.00 | 324 | 1296 | 24 | 7904 | 3.952 | 4.600 | 12.55 | 10493.9 | 9949.5 | - | - |
| TURBO128 | 2400.00 | 378 | 1296 | 25 | 9578 | 3.991 | 4.531 | 13.87 | 10824.8 | 10357.6 | - | - |
| TURBO256 | 2400.00 | 324 | 1296 | 29 | 9524 | 3.968 | 4.508 | 12.31 | 12628.0 | 12079.5 | - | - |
| INSANE128 | 2666.67 | 378 | 1296 | 27 | 10334 | 3.875 | 4.361 | 13.78 | 12039.5 | 11672.3 | - | - |
| INSANE256 | 2666.67 | 324 | 1296 | 32 | 10496 | 3.936 | 4.422 | 12.20 | 14048.8 | 13493.4 | - | - |
| HIGH4 | 2000.00 | 1224 | 1224 | 6 | 7472 | 3.736 | 4.348 | 7.49 | 2775.2 | 2666.0 | - | - |
| TURBO4 | 2400.00 | 1224 | 1224 | 7 | 8696 | 3.623 | 4.133 | 7.27 | 3338.4 | 3224.7 | - | - |
| INSANE4 | 2666.67 | 1224 | 1224 | 8 | 9920 | 3.720 | 4.179 | 7.10 | 3716.1 | 3604.9 | - | - |
<!-- END generated -->

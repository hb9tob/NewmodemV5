# Development changelog

## P0 — workspace bootstrap (2026-11-29)

### Imported (with history, `git filter-repo --path`)
| From the previous repository | Here |
|---|---|
| `rust/modem-core-base` | `crates/v5-dsp` |
| `rust/modem-framing` | `crates/v5-framing` |
| `rust/modem-io` | `crates/io-audio` |
| `rust/modem-sdr` | `crates/sdr-core` |
| `rust/modem-sdr-dsp` | `crates/sdr-dsp` |
| `rust/modem-sdr-radio` | `crates/sdr-radio` |
| `rust/modem-pluto` | `crates/sdr-pluto` |
| `rust/modem-rtlsdr` | `crates/sdr-rtlsdr` |
| `rust/modem-sdrplay` | `crates/sdr-sdrplay` |
| `rust/modem-worker-base` | `crates/v5-worker-base` |
| `rust/newmodem-collector` | `crates/collector` |
| `study/` | `study/` |

Copied without history from `rust/modem-core`: `fd_acquire.rs` and `cfo.rs`
into `crates/v5-dsp/src/acquisition/`.

### Removed: frame-specific code
- `v5-dsp/sync.rs`: legacy preamble search (`find_preamble`,
  `find_all_preambles`, preamble correlation). The generic FSE decimation
  helpers moved to `ffe.rs`.
- `v5-dsp/traits.rs`: frame-level `Modem` trait, `EncodeRequest` (VOX
  preamble, header fields), `ProfileDescriptor` with its `experimental` flag.
- `v5-dsp/rx_estimator.rs`: carrier loop of the previous RX session
  (`RxEstimator::new(enabled)`).
- `v5-dsp/equalizer.rs`: LMS FSE + DFE, duplicate of `ffe.rs`.
- `v5-dsp/types.rs`: `DATA_CENTER_HZ`, `D_SYMS`, `P_SYMS`, `N_PREAMBLE`,
  `PREAMBLE_SEED`.
- `v5-dsp/profile_types.rs`: header `code()` / `from_code()` encodings of
  `ConstellationType` and `LdpcRate`, "experimental / gate" notes.
- `acquisition/fd_acquire.rs`: `MF_ACQ_THRESHOLD` (absolute threshold,
  rule 6); preamble naming (`PreambleMatchedFilter` is now
  `TemplateMatchedFilter`, `PreambleMatch` is now `TemplateMatch`).
- `acquisition/cfo.rs`: `ModemConfig` dependency (`CfoBand::from_config`
  replaced by `CfoBand::new`), `BAND_SIGNAL_RATIO_MIN` (absolute energy
  fraction), the unused data-aided `estimate_fine_cfo`.
- `v5-framing`: `PayloadEnvelope::decode_or_fallback` (accepted payloads
  without an envelope; no wire compatibility to keep).
- `study/`: 42 scripts and data files tied to the previous frame (OTA test
  WAV generators and analysers, acquisition campaign, BER benches of old
  pilot layouts, journal analysers, profile constellation dumps, link
  budget tables). Kept: NBFM channel simulator, channel response tools,
  level sweep / phase analysis, speech-like generator, WiMAX matrix
  extractor, journal fetcher, logo generator.

### Removed: switches and duplicate implementations (rule 2)
- LDPC: three decoders (scalar `decode`, `decode_soft`, grouped) replaced
  by the single SIMD layered kernel; env vars `V3_NO_LDPC_FAIL_STOP`,
  `V3_LDPC_FAIL_WARMUP`, `V3_LDPC_FAIL_STAG` replaced by constants
  `FAIL_WARMUP = 5`, `FAIL_STAGNATION = 3`. The extrinsic / a-priori
  interface (iterative equalisation) is gone; `decode_full` returns the
  posterior LLRs.
- `streaming_ffe.rs`: env vars `STREAMING_FFE_NO_FORWARD`, `V3_FFE_DBG`,
  `V3_FFE_PURE_REFINE`, `V3_FFE_FBF`, `V3_NO_CODE_AIDED_EST`, with their
  non-default branches (defaults kept).
- `sync.rs`: `MODEM_PERF` env var (deleted with the file).
- `sdr-pluto/tx.rs`: `PLUTO_SSB_TXQUAD=legacy` (old per-burst tx_quad
  calibration sequence) and `PLUTO_SSB_DIGITAL_BACKOFF_DB` (bench back-off,
  default 0 dB).
- Dead code: `probe_analyze::fft_xcorr`, `LdpcEncoder::rank` field (now a
  debug assertion), unused locals.

### Renamed (wording only)
- Sounder "sync marker" is now "sync chirp" (`probe::sync_chirp`,
  `probe_analyze::find_sync_chirp`, `ProbeSchedule::sync_chirp_*`).
  The schedule JSON field names change accordingly.
- Comments in kept files no longer reference the previous frame, its RX
  session, its decoder loop or its crates.

### Added
- Workspace `Cargo.toml` with the `release` and `release-fast` profiles,
  workspace lint table (`needless_range_loop`, `too_many_arguments`
  allowed), `.gitattributes` (LF).
- Skeleton crates `v5-phy`, `v5-worker`, `apps/cli` (doc comments only).
- `scripts/check.sh`: fmt, clippy `-D warnings`, tests, forbidden-terms grep.
- `docs/ARCHITECTURE.md`.
- `collector/build.rs`: embeds `secret.txt.example` when the gitignored
  `secret.txt` is absent; the binary refuses to start on a non-hex secret.

### Open points
- Phase smoothing: see P0.3 (the previous RX's bidirectional smoother is
  used for now; spec section 8 asks for Kalman-RTS).

## P0.1 — spec correction, removal of the iterative RX remnants (2026-11-29)

### Spec (`docs/V5_FRAME_SPEC.md`, on request)
- Removed the duplicated copy of the agent rules and the French preface
  that preceded the spec heading; the preface's frozen decisions are kept
  as an English summary under the heading.
- APSK ring ratios (16APSK 2.85; 32APSK 2.84 / 5.27; 64APSK 2.4 / 4.3 /
  7.0) and the pilot/CTRL outer-ring radius formulas are now stated in the
  spec instead of referring to the previous profiles.
- The spec now passes the forbidden-term grep; `scripts/check.sh` no
  longer exempts it (only CLAUDE.md, which names the terms to forbid them).

### Removed from `v5-dsp`
- `streaming_ffe.rs`: stateful LMS-refined streaming equaliser of the
  previous iterative RX (anchor refine, best-of-two, joint span
  re-equalisation with code-aided estimation). Its ridge regularisation is
  kept, moved into `ffe::train_ffe_ls` (see below).
- `timing_tracker.rs`, `timing_loop.rs`: closed-loop Gardner timing
  tracking that drove the streaming resampler rate, with its open-loop and
  TED-log diagnostic modes. The spec's RX estimates timing/SFO by a line
  fit over template sub-blocks.
- `streaming_dsp.rs`: the `timing_enable(bool)` accumulator rate model
  (`timing_seed`, `resample_step`, `set_resample_step`, `resample_pos`)
  and the phase-continuous CFO ramp (`advance_cfo_ramp`, `cfo_freq_now`,
  `cfo_rate_hz_s`, `cfo_anchor_abs`). One rate model remains: output `n`
  at `n·d_fse·(1 + drift_ppm·1e-6)`, plus a static `set_cfo_hz`.
- `soft_demod.rs`: posterior soft symbols (`SoftSymbol`,
  `soft_symbols_from_posterior_llr`), per-symbol-per-ring LLR
  (`llr_maxlog_per_sym_per_ring`) and the deprecated scalar-per-symbol LLR
  (`llr_maxlog_per_symbol`), all used only by the iterative EM loop. Kept:
  `llr_maxlog`, `llr_maxlog_per_ring`, `sigma2_from_residuals`.
- `ffe.rs`: `apply_ffe_lms` and `apply_ffe_lms_with_training` (the spec's
  equaliser is LS on known symbols, no LMS).

### Changed
- `ffe::train_ffe_ls` is now ridge-regularised (diagonal loading
  `FFE_RIDGE_REL = 1e-2` times the mean Gram diagonal, relative to signal
  energy) as the spec requires, and skips rather than stops at training
  positions whose window does not fit. New test on a noiseless T/2 stream.

## P0.2 — CLAUDE.md (2026-11-29)
- CLAUDE.md reduced to the hard rules, as requested: the title, the context
  paragraph and the "spec is the single source of truth" paragraph are gone.
- Rule 11 added back: docs/V5_FRAME_SPEC.md is the single source of truth;
  on a code/spec disagreement, stop and ask.

## P0.3 — phase smoother (2026-11-29)
- Decision: until further notice the phase smoother is the one of the
  previous iterative RX, not a true Kalman-RTS (spec section 8 wording is
  unchanged; this is a deliberate, recorded deviation).
- New `v5-dsp::phase_smoother::smooth_phase`: two reset 2nd-order DD-PLL
  passes (forward, time-reversed), gated on anchors (`weights > 0`) passing
  `|d - y_rot|^2 < |d|^2`, averaged 0.5/0.5. Ported bit-exact (test against
  the original recursion), decoupled from the deleted streaming FFE.
- Limitation documented: both passes start at theta = 0 and the gate rejects
  anchors more than 60 degrees off, so the caller removes the coarse phase
  first.
- `DdPll` split into `derotate`, `update` and the free `phase_error`, so the
  smoother reuses the single loop implementation (rule 4).

## P0.4 — session_id in CTRL (2026-11-29, spec change on request)
- Spec section 6: CTRL `session_id` = `AppHeader.session_id & 0xFFFF`; the
  full 32-bit value stays in the META AppHeader and keys the session store
  (same two-level scheme as the previous modem, 16 bits instead of 8 in the
  frequent block). Closes the 4-byte vs 2-byte open point.

## P1 — V5 transmitter (2026-11-29)

### Decision: layering
- `v5-phy` does only the physical layer and never imports `v5-framing`
  (rule 3). A new layer crate `v5-link` (depends on `v5-phy` and
  `v5-framing`) turns a payload into a burst: `PayloadEnvelope`,
  `AppHeader`, RaptorQ packets, then the PHY burst builder.

### v5-dsp
- `modulator::modulate` takes the output peak level as a parameter
  (linear full-scale fraction) instead of the fixed `PEAK_NORMALIZE = 0.9`,
  which is removed: the TX level is a PHY option (default -8 dBFS).

### v5-phy: profile table
- `profile::PROFILES`: the eight profiles of spec section 2 (the only
  profile list of the workspace) with derived bps, k_bytes, L_CW,
  L_CW_META, N, L_SF, overhead and net bit rate; APSK ring ratios and the
  outer-ring radius R_out (tested against the spec formulas).

### v5-phy: PN sequences
- `pn`: xorshift64* generator, state seeded by the splitmix64 finaliser of
  `(tag << 8) | profile_index`; QPSK quarter = two MSBs of each output.
  Tags: pilots 0, CTRL sync 0xC781, lead-in 0x1EAD, group padding 0xFA11.
  Golden-vector tests (raw outputs and quarters). Replaces the `pilots`
  skeleton module. The seeding and bit-extraction rule is not written in
  the spec yet (proposed addition, spec unchanged).

### v5-phy: CTRL block
- `ctrl`: `CtrlPayload` <-> 12 bytes (spec layout, reserved = 0), CRC-8
  (poly 0x07, init 0xFF), Golay(24,12) x 8 with MSB-first bit order, Gray
  QPSK at R_out; full 128-symbol block = PN sync + payload. Tests: round
  trips, 3 errors per Golay word corrected, 4 errors rejected.
- `v5-framing::crc::crc8` removed: it had no caller, and the CTRL CRC lives
  in `v5-phy` (which never imports `v5-framing`), so one copy remains.

### v5-phy: codewords and superframe grid
- `codeword::CwEncoder`: payload -> G3RUH (fresh per codeword) -> LDPC ->
  zero pad to a multiple of bps -> BICM interleaver -> mapping; DATA (the
  profile's constellation/rate) and META (QPSK, 1/2). Hard-decision round
  trip tested for every profile.
- `superframe`: `superframe_map(profile, has_meta)` is the single grid
  description (`SymbolKind` per position: CTRL sync/payload, pilot k, DATA
  cw/i, META i, padding k); `build_superframe` fills it. Pilot and padding
  indices run across the whole superframe, META included. Group padding
  (only 32APSK: 19 symbols per codeword) carries PN bits mapped with the
  codeword's constellation, so no symbol is a constant filler. The spec
  says only "data padding": proposed precision, spec unchanged.

### v5-phy: burst builder and modulation
- `burst`: `BurstContent` (CTRL session_id, base ESI, META payload, packets
  in a multiple of N), `build_burst` -> lead-in + superframes + EOT x 2
  with per-SF `SfLayout` (start, CTRL, SymbolMap). base_esi = first ESI +
  i*N; LAST_SF on the last SF; EOT carries the next unsent ESI and the SF
  count. META rule: SF 0, then whenever the next SF would otherwise start
  more than 16 s after the last META SF start (interval <= 16 s, tested
  minimal). `net_bit_rate_with_meta` = long-run average of that schedule.
- `modulate`: RRC (profile beta, sps, span 12) + upconversion to the
  profile centre via `v5-dsp::modulator`, peak at `TxOptions.level_dbfs`
  (default -8 dBFS).
- `encode_burst_to_samples(profile, content, opts)` in `lib.rs`. The `tx`
  skeleton module is replaced by `burst` + `modulate`.

### v5-link (new crate)
- `prepare_burst` / `encode_to_samples(profile, payload, opts)`: payload ->
  `PayloadEnvelope` -> RaptorQ packets of T = k_bytes (K + repair, rounded
  up to whole superframes) + `AppHeader` META payload -> `v5-phy` burst.
  `AppHeader.mode_code` = profile_index, `hash_short` = low 16 bits of the
  envelope CRC-32 (no producer existed before).
- `tests/loopback.rs`: for all 8 profiles, burst symbols -> SymbolMap
  strip -> hard demap -> LDPC -> RaptorQ -> envelope == payload; CTRL and
  EOT decoded from the symbols.
- `v5-worker` now depends on `v5-link`; ARCHITECTURE.md updated.

### v5-phy: TX signal tests
- `tests/tx_signal.rs`: every 1500 Bd profile keeps >= 99 % of its power
  in 500-2300 Hz (measured 99.99 %); PAPR report of the baseband envelope
  per profile (CTRL blocks 3.5-4.6 dB, codeword region 4.7-6.9 dB, lead-in
  4.2-5.1 dB; pilots/CTRL at R_out are +0 to +2.4 dB above the data mean
  symbol power).

### Spec appendix A (on request)
- `v5-phy::report::profile_table_markdown` + binary `v5-profile-table`
  generate the per-profile table (L_CW, L_CW_META, N, L_SF in symbols and
  seconds, overhead, net bit rate without META and with META <= 16 s);
  appended to docs/V5_FRAME_SPEC.md as appendix A. A test fails if the
  spec table is stale, another checks the section 9 references within 2 %:
  ULTRA +0.12 %, ROBUST +0.05 %, NORMAL +0.01 %, HIGH +0.00 %,
  HIGH++ +0.01 %.
- With META at most every 16 s the long-run rate drops by 5-7 % for the
  1500 Bd profiles, 9.7 % for ROBUST and 18.6 % for ULTRA (one META
  codeword is as long as ULTRA's single DATA codeword).

### CLAUDE.md rule 3 (on request)
- The layer list now has `v5-link` between `v5-framing`/`v5-phy` and
  `v5-worker`; `v5-phy` is the physical layer only and `v5-phy` and
  `v5-framing` never import each other.

### Spec precisions (on request, points validated 2026-11-29)
- Section 3: lead-in at unit radius; EOT base_esi = next unsent ESI,
  sf_counter = number of SFs.
- Section 4: group padding = PN bits mapped with the codeword's
  constellation, indexed across the SF; L_CW_META definition; exact META
  placement rule.
- Section 5: pilot index k runs across all codewords, META included.
- Section 6: reserved = 0, CRC-8 parameters, sf_counter from 0 per burst.
- Section 7: AppHeader.mode_code = profile_index, hash_short = low 16 bits
  of the envelope CRC-32.
- Still open: PN seeding and bit extraction (section 5), under discussion.

### PN sequences (decided 2026-11-29, spec on request)
- Monte Carlo study (40 data/noise realisations, symbol level): template
  sidelobes are set by the unknown data; the best of 3000 seeds gains
  +-0.3 dB, i.e. nothing. No seed optimisation; detection margin scales
  with the known-symbol energy (count x R_out^2).
- One frame sequence per profile (tag 0): outputs 0..31 = CTRL sync,
  pilot k = output 32 + k. The CTRL sync tag 0xC781 is gone.
- Spec section 5 now defines the generator, the splitmix64 seeding, the
  q = two-MSB rule and the tags (frame 0, padding 0xFA11, lead-in 0x1EAD);
  section 6 takes the CTRL sync from the frame sequence; the lead-in
  content is informative.
- Group padding kept: it keeps every pilot on the d+p grid, so one
  template matches SFs with and without META (the previous modem did not
  pad and its RX skipped the pilots of a short last group).
- Lead-in kept; whether to repeat it per SF is to be decided later.

### Study tool and pilot density (2026-11-29)
- `v5-phy/examples/template_corr.rs`: Monte Carlo correlation study of the
  detection templates (PSL vs noise, seed choice, cross-profile, pilot
  density sweep). `cargo run --release -p v5-phy --example template_corr`
  (~20 min: each realisation rebuilds the LDPC encoder).
- Pilot patterns stay as in spec section 2 (field experience); a lower
  density may be revisited once the RX exists.

## Bench

### Channel simulator calibrated to amateur NBFM (2026-11-29)
- `study/nbfm_channel_sim.py` rebuilt around one hop = CTCSS HPF 300 Hz
  (6th order) -> PM pre-emphasis 6 dB/oct (tau 750 us, unit gain at
  1 kHz) -> TX hard limiter (clip level = +-2.5 kHz peak deviation) ->
  splatter LPF -> GNU Radio FM modulator / carrier gate / IF noise /
  12.5 kHz channel filter / discriminator at 96 kHz -> exact de-emphasis
  -> minimum-phase RX response FIR.
- The chain constants are data: preset `hb9mm` (default) reproduces the
  measured envelope for one hop. `study/nbfm_preset_check.py` measures
  it: -3 dB band 580-2180 Hz, -5.0 dB at 2400 Hz vs 900 Hz; two-tone
  IMD3 (1300 + 1500 Hz) -15.0 dBc at the 0 dB sweep level, -19.9 at
  -2 dB, -32.6 at -4 dB, clean below (clip fitted with `--fit-clip`).
- Flags: `--snr-db` (end-to-end output SNR over all hops, bisection on
  the IF noise using a 4 s burst segment, clean-vs-noisy difference),
  `--prefix-wav`, `--hops N`, `--truncate-head MS`, `--gap S@T`
  (T from the burst start, may be negative), `--info-json` (landmarks
  before and after drift). Default static drift is now 0 ppm.
- Dropped: IF multipath, post-demod audio noise, carrier offset
  injector (not part of the FM-only channel family).

### Bench runner and scenarios (2026-11-29)
- `bench/scenarios.toml`: the cases as data (simulator flags + seed +
  payload), SNR sweep 10/15/20/25/30 dB: S1 clean, S2 20 s open-squelch
  noise before (carrier off), S3 20 s speech before
  (`study/gen_speech_like.py`), S4 S3 over 2 hops, S5 RX joins 6 s into
  the burst, S6 head truncated 150/300/600 ms, S7 clock offset
  +20/+50/+105/-105/+200 ppm, S8 carrier dropout 0.5/1/2 s at 10 s,
  S9 S4 at -105 ppm. Payload 4000 pseudo-random bytes.
- `apps/bench` (`v5-bench`): each modem's TX audio is re-levelled to
  -8 dBFS peak, simulated per case x SNR, then decoded in two pacing
  modes. fast: one full decode (CPU duty) + bisection on the capture
  prefix for the entry latency (0.1 s). realtime: 20 ms chunks every
  20 ms of wall time, batch re-decode every 1 s of new audio; wall-clock
  entry latency, max lag and CPU duty.
- Metrics: entry ok, entry latency, CW ok / K, lost sessions (not
  recovered bit-exact), CPU duty, max lag, applied vs true ppm.
  `report.md` (one table per group, `v5 / oracle`, V5 flagged when
  worse) and `results.csv`.
- The previous modem's `nbfm-modem` binary is an external oracle only
  (`--oracle-bin`, command line in, stderr log parsed); no code link.
  The V5 column stays empty until the V5 RX exists.

### Bench baseline (2026-11-29)
- `results/bench/baseline/`: first full run, oracle only (85 captures x
  2 pacings). Oracle recovers the file in every case except S5 (RX joins
  6 s in: 29 blocks but no file, all SNRs) and S7 +200 ppm (16-23 / 28,
  no file). Entry latency ~1.4 s fast, ~2 s realtime. It already decodes
  at 10 dB everywhere, so the sweep has no floor for it yet.
- Realtime CPU duty (up to 0.90) and max lag (up to 7 s, S2) measure the
  batch oracle re-decoding the whole capture every second, not the
  oracle's own streaming RX.

### Bench: CW ok over CW sent, HIGH+ default (2026-11-29, on request)
- "CW ok / sent": the denominator is the number of codewords the modem
  emitted in the burst, not the RaptorQ K (K stays in the CSV). The
  `Modem::transmit` call returns it; for the oracle it is counted by
  decoding the clean TX audio, which must decode every block.
- Default bench setup = the on-air reference: HIGH+, RaptorQ repair
  10 %, 30000-byte payload (oracle: K = 139, 152 packets, 169 LDPC
  blocks, 67 s burst).
- New baseline (replaces the NORMAL / 4 kB one): the oracle decodes
  nothing at 10 dB in any case; file recovered from 15 dB in S1-S3, S6,
  S7 +-20..105 ppm; from 20 dB in S4, S8, S9; never in S5 (147/169) and
  S7 +200 ppm (25-71/169). S6 600 ms: entry ~4.8 s instead of ~1 s.
- Realtime pacing saturates on 70-90 s captures (CPU duty ~0.93-1.06,
  max lag up to 30 s): the batch re-decode every second costs more than
  real time; those two columns measure the wrapper, not the oracle.

### Bench summary doc (2026-11-29)
- `docs/BENCH.md`: how to run the bench, simulator chain and preset
  calibration, scenarios, metrics, oracle, baseline table and findings,
  known limits.

## P1 RX — superframe acquisition (2026-11-29)

### v5-dsp: modulator
- `modulator::shape_passband`: RRC shaping + upconversion without level
  normalisation (linear in the symbols); `modulate` is now that waveform
  peak-normalised (TX output unchanged). RX templates are built through
  exactly the TX chain with it.

### v5-dsp: acquisition (replaces `TemplateMatchedFilter`)
- `TemplateMatchedFilter` (one real template, real-valued correlation, CFO
  grid, time-domain refinement) had no user in V5; it is replaced, not
  kept beside the new code (rule 4). `cfo.rs` is unchanged.
- `CorrelationBank`: several band-limited templates over one window.
  Overlap-save blocks (FFT = next power of two >= 2 x the longest
  template: 2^19 for the V5 templates); one forward real FFT per block
  shared by every template; per template and frequency hypothesis, one
  band product and one inverse FFT at a decimated size (frequency-domain
  decimation, rate >= 3 x the band width: /8 at 1500 Bd, /16 for ULTRA).
  Complex (analytic) correlation: the metric follows the envelope
  whatever the carrier phase. Frequency hypotheses = whole-bin shifts of
  the shared window spectrum (the shared-FFT pattern of the former CFO
  grid). Metric `|c| / sqrt(E_t E_w)`, `E_w` = in-band energy of the
  window under the template (one inverse FFT per distinct band, taken
  from the middle of each block). Lags: template centre inside the window.
- `FractionalCorrelator`: the same correlation at arbitrary real lags on
  a segment (exact band-limited interpolation from the segment spectrum),
  all templates in one phasor sweep (`correlate_all`).
- `parabolic_peak`, `envelope_decimation`; `realfft` dependency.
- Unit tests: templates found across blocks with the carrier phase
  rotated, bank = direct evaluation (decimated, overlap-saved, in-band
  normalised), partial lags and silence, frequency hypotheses, fractional
  lag to < 0.02 sample.

### v5-phy: `rx::acquire`
- `modulate::shape_symbols` (the TX chain without normalisation).
- `Acquirer` holds the precomputed templates only; `acquire(&window)` is
  stateless (rule 5) and returns every SF of a raw 48 kHz window:
  profile, `start` (centre of CTRL sync symbol 0, channel delay
  included), `sfo_ppm`, peak/sidelobe `ratio`, `rho`, `fit_residual`,
  `blocks_used`, decoded `ctrl`.
- Template per profile: CTRL sync + pilots of one SF without META, data
  = 0, through the TX chain; band = centre +- 1.05 Rs (1 + beta) / 2.
- Detection: largest metric within +-L_SF/2, template fully inside the
  window, metric > `DETECTION_K` x the median metric of the same trace
  with +-1 SF around the candidate excluded (whole trace when that would
  leave fewer than 256 lags); across profiles, the higher ratio wins.
- CTRL check: CTRL sampled on the fitted grid (matched filter, cubic
  interpolation), gain/phase from the 32 sync symbols, hard QPSK, Golay +
  CRC; a CTRL of another profile rejects the detection, an undecodable
  one leaves it with `ctrl = None`.
- EOT blocks and partial SFs are not reported: sub-blocks under 1/4 of
  the strongest block's gain are dropped, and a majority of the blocks
  (3 of 4, 5 of 8) must remain with envelope peaks on a line (RMS
  residual <= 1/4 symbol).
- `tests/acquire.rs` (TX -> channel -> acquire, sliding 10 s windows
  every 5 s): all 8 profiles at 15 dB with clock offsets, every SF
  found, timing < 1/8 symbol, SFO < 2 ppm (1500 Bd) / 5 ppm, CTRL
  decoded, no false alarm (lead-in, META, EOT present); SFO sweep
  -200..+200 ppm for HIGH; nothing found in noise or speech-like input.
  `tests/common`: linear stand-in for one `hb9mm` hop (measured magnitude
  as a linear-phase FIR, shaped noise at an output SNR, clock offset with
  the simulator's convention), burst and speech-like generators.

### Design deviations from the P1 RX plan (measured, not improvised)
1. **SFO in the detection stage.** In passband a clock offset e also
   moves the carrier by -fc e (0.28 Hz at 200 ppm): over a 3.8 s template
   the carrier phase turns by +-3.3 rad and the coherent correlation of
   the full template collapses (HIGH at -200 ppm: rho 0.056 instead of
   ~0.25, not detected). The bank searches whole-bin frequency hypotheses
   (0.092 Hz, ~65 ppm at 1400 Hz; +-3 bins = 7 per profile) and the
   candidate carries the SFO of the winning one.
2. **Envelope peaks alone are not precise enough for the slope.**
   Measured at 60 dB: per-block envelope peaks scatter by 0.2-0.3 sample
   (the neighbouring data symbols bias the peak through the slope of the
   pulse at the symbol instants), ~2 ppm on the slope with no noise, and
   a -5 % slope bias at 200 ppm (carrier-phase drift inside a block).
   Implemented: (a) the segment is resampled by the coarse SFO of the
   winning hypothesis (Farrow cubic); (b) envelope peak per block
   (parabola), first line; (c) each block position refined by the carrier
   phase of its correlation against the common phase, the ambiguity (one
   carrier period, ~34 samples) resolved inside the SF by the envelope
   line (error ~0.3 sample); (d) weighted LS line again: intercept =
   timing (absolute level from the envelope, i.e. the group delay), slope
   = SFO. Nothing is unwrapped across SFs. Same 60 dB case: 0.1 ppm.
3. **In-band normalisation.** With the full-band window energy as the
   normaliser, speech (energy moving in and out of the template band)
   reached a peak/median ratio of 5.8 on the narrow ULTRA band; with the
   in-band energy, 3.5 (noise: 3.3).

### Acquisition study through the NBFM simulator
- `examples/acquire_study.rs` drives `study/nbfm_channel_sim.py` (preset
  hb9mm, GNU Radio) and runs `acquire` on stateless 10 s windows every
  5 s. Report: `results/acquire/2026-11-29/report.md`
  (+ `detections.csv`). 8 profiles x S1-S4 x 10..30 dB (4 SFs per
  burst), SFO sweep at 15 dB, 300 s of open-squelch noise and of speech
  (`gen_speech_like.py`, 1 and 2 hops). About 6 min with 12 jobs.
- Detection: 640/640 SFs found, 0 false alarms (S2 noise and S3/S4
  speech before the burst included), CTRL decoded at every detection,
  timing error <= 0.049 symbol (vs the median channel delay: 61-62
  samples per hop). Peak/sidelobe ratio >= 10.2 (ULTRA), 11.2 (ROBUST),
  13.1-23.3 (1500 Bd) down to 10 dB: the sidelobes come from the data,
  so the ratio barely depends on the SNR there.
- `DETECTION_K = 6.5`. No modem signal (438 windows): final detections
  at k = 3 / 4 / 5: 27 / 0 / 0 (noise), 71 / 4 / 0 and 68 / 5 / 0
  (speech, 1 / 2 hops), so the sub-block fit alone does not reject
  everything. Largest candidate ratio 3.7 (noise), 5.6 (speech, 300 s)
  and 6.04 (an earlier 60 s speech file). Per-lag exceedance on speech
  P(r > 3, 4, 5) = 1.8e-4, 7e-6, 1.6e-7: extrapolated, ~2e-5 final false
  alarms per window at 6.0 and ~3e-6 at 6.5 (target 1e-4); 6.5 also
  keeps the worst speech candidate seen under the threshold, with >= 1.57x
  margin on every SF at 10 dB.
- SFO at 15 dB, -200..+200 ppm (7 values x 8 profiles): every SF found;
  max |error| < 2 ppm in 54 of 56 cells; 1500 Bd worst 2.23 ppm (HIGH+,
  -105 ppm) and 2.03 ppm (HIGH+, +50 ppm); ULTRA worst 2.15. Timing max
  0.057 symbol. The linear stand-in of the cargo tests stays under
  1.2 ppm.
- CPU (one 10 s window, 8 profiles, this x86-64 dev box): 49 ms
  (correlation bank 41 ms), 54 ms with `--profile release-fast`; 90 ms
  per window on average across the study (12 jobs in parallel). Pi 4 not
  measured here (no Pi 4 at hand): run `cargo run --profile release-fast
  -p v5-phy --example acquire_study -- --part cpu` on it.
- Real-time load on a continuous 48 kHz stream (`--part cpu`, 10 s
  windows every 5 s, 1 thread, release-fast, Ryzen 9 5900HX): 1.07 % of
  one core with traffic (8 profiles, 2 SF each, speech gaps; 54 ms mean,
  60 ms max per window), 0.98 % on noise only. The load is the cost of
  one window divided by the hop.

### Effect of the residual SFO on decoding (estimate, decoder not built yet)
For a 2 ppm error over the longest SF (3.8 s, 182 k samples):
- Timing drift 0.36 sample: 0.011 symbol at 1500 Bd (sps 32), 0.004 symbol
  for ULTRA (sps 96). ISI from it about -45 dB (RRC 0.2) even uncorrected,
  far below the ~25 dB SNR HIGH++ needs.
- Carrier residual fc*d_eps = 2.8 mHz at 1400 Hz: 3.8 deg over the whole SF
  (3.2 deg ULTRA), 0.02 deg between two pilot pairs. Too much to leave
  uncorrected on 64APSK (about +-6 deg outer-ring margin), trivial for the
  bidirectional phase smoother.
- No accumulation: every SF gets its own estimate, every window starts
  from scratch. One SFO for a whole 10 s window would still give only
  0.03 symbol / ~10 deg; resampling per SF is preferred.
- The ~1 ppm per-profile bias is inside the 2 ppm and has the same effect.
- The SF start error (up to 0.05 symbol) matters more: about -21 dB ISI
  uncorrected, which counts for HIGH++. The pilot-trained FFE removes it
  (constant fractional delay); check this first in the equaliser.
- CTRL (QPSK) decoded at 100 % of the detections without equalisation.
- To do in the window-decoder test: inject a deliberate residual SFO
  (+-5 ppm) and timing offset (+-0.1 symbol), measure the EVM/BER loss.

### Open points
- SFO bias per profile on the simulated channel (HIGH+ about -1.2 ppm,
  HIGH56 about +0.8 ppm, constant across clock offsets and seeds): with
  a dispersive channel, the ISI between the two pilots of a pair adds a
  term `sum a_k* a_k+1 h(+-1)` per block that is fixed by the PN pattern,
  hence the same in every SF. Building the sub-blocks from pilots only
  (CTRL sync excluded) made it worse. Removing it needs a channel estimate
  (the LS equaliser of section 8); at 2 ppm the timing drift over an SF
  is 0.37 sample, well inside what the T/2 FFE and the phase smoother
  absorb.
- `cargo test -p v5-phy --test acquire` takes ~90 s in debug (FFT-heavy
  windows); `[profile.dev.package.rustfft] opt-level = 3` would cut it,
  not done (workspace build settings).

## P1 RX — LS T/2 equaliser on sparse known symbols (2026-11-29)

### v5-dsp: `ffe` reworked in place (no second FFE module, rule 4)
- `train_ls(z, origin, known, n_taps, ridge_rel)`: T/2 FFE from
  (symbol index, value) pairs, sparse or contiguous; `z[origin + 2n]` is
  the centre of symbol n. Normal equations `(R^H R + lambda I) w = R^H d`
  with `lambda = ridge_rel * mean(diag(R^H R))` (relative, rule 6),
  solved by an in-crate complex Cholesky (no linear-algebra dependency:
  L <= 33 taps). Returns `LsFfe { taps, residual_mse, n_train }`;
  `LsFfe::output/apply` evaluate it at symbol indices.
- `confident_decisions(llr, constellation, threshold)`: hard decisions of
  the symbols whose bits all have |LLR| >= threshold, for a decision-aided
  second training pass.
- Removed the unused sample-indexed `train_ffe_ls` / `apply_ffe` /
  `decimate_for_fse` / Gauss-Jordan solver and the fixed `FFE_RIDGE_REL`
  (the ridge is now a parameter; the PHY will fix it from the study).
  `fse_decim_factor` stays (used by `streaming_dsp`).
- Tests: Cholesky vs a known solution and on a singular matrix; contiguous
  training on an ISI channel; sparse pilot pairs vs a contiguous block of
  as many symbols (< 0.5 dB); residual vs output MSE; ridge-bounded
  noiseless solution; decision-aided pass gain; LLR gating per bit.

### v5-phy examples: shared study helpers
- `write_wav`, `read_wav`, `run_python`, `parallel`, `civil_from_days`
  moved from `examples/acquire_study.rs` to `tests/common` so every study
  example drives the GNU Radio simulator the same way.

### v5-phy: `examples/ls_ffe_study.rs`
- Sparse-pilot LS training vs a contiguous block through the GNU Radio
  simulator (hb9mm, 1/2 hops, 0/-105 ppm undone with the true SFO, genie
  timing = truth + delay measured by `rx::acquire`). Training sets A (CTRL
  sync + pilots of 1 SF), B (2 SF), C (A + decision-aided pass), D
  (test-only 256-symbol contiguous block before the SF), E_M (A + M
  contiguous symbols glued to CTRL, M = 32/64/128). Sweeps L (5..33 T/2
  taps), ridge (1e-4..1e-1), DA threshold; MSE on every DATA symbol,
  post-LDPC BER, required SNR for BER < 1e-5 by 0.25 dB bisection over
  >= 2e5 bits. The D block exists only in the test stream.

### LS FFE study results (results/ls_ffe, verdict GO)
- Output MSE, A minus D: -0.11..+0.12 dB over every profile, channel and
  SNR 10..30 dB (worst +0.12 dB, ULTRA); C is 0.15..0.40 dB better than D;
  B 0.05..0.2 dB better than A. MSE follows the channel SNR about 1:1:
  the equaliser is noise-limited on this channel.
- Required SNR for BER < 1e-5, A minus D: -0.25..+0.25 dB on every
  channel (the bisection step, Monte Carlo level). HIGH++ 15.5-16.5 dB,
  HIGH 9.75-11 dB; ROBUST/ULTRA decode at negative simulator SNR.
- Best settings: L = 17 T/2 taps at 1500 Bd (25 on 2 hops for HIGH++),
  L = 25 for ROBUST/ULTRA, ridge 1e-4..1e-3 relative; the decision-aided
  pass helps MSE but not consistently the required SNR (C +0.5 dB on one
  HIGH channel, -0.5 dB on another: codeword-count noise).
- Verdict GO: no contiguous training block needed in CTRL; spec section 8
  (LS on pilots + CTRL sync) stands as written. Spec untouched.

## P1 RX — window decoder (2026-11-30)

### v5-dsp: Kalman-RTS phase smoother (replaces the DD-PLL smoother)
- User decision: the RX phase estimator is the Kalman-RTS of spec
  section 8, not the bidirectional DD-PLL smoother kept since P0.3.
  `phase_smoother` rewritten in place: constant-velocity model (state
  value + rate, white acceleration of intensity `q`), forward Kalman
  filter over scattered observations, RTS pass back; cubic Hermite
  interpolation between observations (the exact smoothed mean of the
  model), linear extrapolation on the end rate outside.
  `smooth_phase` wraps the innovations (unwrapped track through any
  number of turns), `smooth_level` is linear; `group_observation` turns a
  pilot group into a phase and a level observation with variances
  `sigma2 / (2 E g^2)` and `sigma2 / (2 E)`.
- Removed `pll.rs` (`DdPll`, `phase_error`): its only user was the old
  smoother (rule 2).
- Tests: q -> 0 equals the weighted LS line; a 1 Hz ramp over ~14 pi is
  unwrapped (< 0.05 rad); smoothing beats raw observations (< 15 % MSE);
  smoothed variance lower inside the block; Hermite exact on a line;
  clean group observation.

### v5-phy: acquisition reports SFs straddling the window edge, SFO prior
- Candidates are no longer restricted to templates fully inside the
  window: the trace already covers every lag with the template centre
  inside, and the sub-block majority rule decides (blocks outside the
  window carry no gain and are dropped). `Detection::template_inside`
  says whether the whole template is in the window; the window decoder
  reports the others as partial and never decodes them. The acquisition
  test and studies keep only `template_inside` detections for their
  timing/SFO scores; the noise/speech test checks every detection.
- `Acquirer::acquire_with_prior(window, sfo_prior_ppm)`: the prior
  replaces the coarse SFO of a candidate (bank hypothesis, ~65 ppm
  resolution) as the starting point of the timing refinement only when it
  lies within one bank bin of that hypothesis. It narrows the starting
  point and skips no check (rule 5).

### Test support: repeater hops, split signal/noise, optimised DSP in dev
- `tests/common::Channel` gains `hops` (the one-hop `hb9mm` response
  applied once per hop, noise shaped once) and `parts()` / `drift()` to
  get signal and noise apart (true Es/N0 of a capture).
  `random_content` exposes the packets and META of `random_burst`;
  scenario helpers S1, S4, S7(ppm), S9, `transmit`, `true_esn0_db` are
  shared by the window test and study.
- Workspace `Cargo.toml`: `opt-level = 3` in dev/test builds for v5-dsp,
  v5-phy, rustfft, realfft (debug assertions stay on). The window test
  went from 7 min to 6 s in `cargo test`.

### v5-phy: `rx::window`, the stateless window decoder
- `decode_window(samples, t0, prior) -> WindowResult { sfs, diagnostics }`
  (shared all-profile `WindowDecoder` in a `OnceLock`; `WindowDecoder`
  holds immutable tables only). `SfResult { profile, start (absolute),
  sfo_ppm, partial, ctrl, has_meta, cws, failed, snr_est_db, evm_db }`,
  `DecodedCw { kind: Data { index, esi: Option } | Meta, bytes,
  llr_stats { mean_abs, raw_ber } }`, `WindowDiagnostics { detections,
  partial, refined, recovered, times per stage }`.
- Per SF: downmix at `fc / (1 + e)`, RRC matched filter, Farrow T/2
  sampling on the SF grid; LS FFE (17 taps at 1500 Bd, 25 for 64APSK
  and the slower profiles, ridge 3e-4) + complex gain on CTRL sync +
  pilots; Kalman-RTS phase and level over per-group observations (runs of
  known symbols, <= 16 symbols each; q = 10 rad^2/s^3, initial rate from
  the 1.5 Hz CFO deadband); CTRL hard QPSK + Golay + CRC (falls back to
  the acquisition's CTRL); per-ring gain/variance from hard decisions,
  `llr_maxlog_per_ring`, deinterleave, LDPC (50 it.), descramble.
- Without CTRL the META slot is tried as a META codeword; if it decodes
  the SF carries META. DATA CWs then have `esi = None` (the grid fix is
  P6, above the PHY).
- Decision-aided pass (the "refinement" of the task, named after what it
  does): when some CWs fail and one decodes, decoded CWs are re-encoded
  and join the known symbols with the CTRL payload; FFE, phase and ring
  model re-estimated, failed CWs tried once more.
- Partial: an SF whose span plus FFE/RRC margins leaves the window (or
  whose template does) is reported `partial` with no codeword.
- `Prior { sfo_ppm }` only seeds the acquisition refinement (see above);
  no profile prior: restricting the profile search would skip a check.
- Tests (tests/window.rs, linear stand-in): every profile x S1, S4, S7
  (+-105, +-200 ppm across profiles), S9 at 20 dB: all SFs, CTRL and CWs
  decoded, payloads and ESIs exact, SNR estimate within 2 dB of the true
  Es/N0 (measured max 0.8 dB); 2 SFs HIGH++ at -200 ppm; window edges
  (70 % inside at either end -> partial, SF inside decodes); CTRL lost ->
  META found by trial, ESI None; noise -> nothing.

### v5-phy: `examples/window_study.rs` (results/window/report.md)
- Sweep, linear stand-in, 3 SFs per point, 10-30 dB, every profile x
  S1/S4/S7 +-105/+-200/S9: no wrong payload anywhere; 100 % CWs from
  10 dB for ULTRA/ROBUST/NORMAL, from 15 dB for HIGH..HIGH+56, from
  20 dB for HIGH++ (15 dB: 38-45 % on 1 hop, 10-12 % on 2 hops; Es/N0
  15.4 dB, at the 64APSK 3/4 threshold). EVM within 0.3 dB of -Es/N0
  where CWs decode: FFE and phase are not the limit on this channel.
  SNR estimate: mean error -0.2..+0.8 dB, max 1.3 dB (ULTRA/ROBUST and
  >= 25 dB: slight over-estimate where noise is small vs. the LS fit). The
  decision-aided pass recovers 1-7 CWs per point at threshold (HIGH
  10 dB, HIGH++ 15 dB).
- Timing, one HIGH++ SF in a 4.43 s window, all 8 profiles searched,
  Ryzen dev box: 38 ms (release) / 44 ms (release-fast), realtime factor
  0.01; acquire 26-30 ms, resample 9 ms, demod 3 ms, FFE 0.6 ms, phase
  0.1 ms, LDPC 0.3 ms at 20 dB. Not measured on a Pi 4 (none available):
  rule 9 (<= 0.5x) still to be confirmed there with
  `--profile release-fast -- --part timing`.
- Not yet run through the calibrated GNU Radio simulator (limiter, FM
  discriminator) nor plugged into the bench as the V5 `Modem`.

### Bench: V5 modem
- `apps/bench`: `Modem` impl `V5`, one bench modem per profile
  (`[modem.v5] profiles`, `--v5-profiles HIGH,HIGH+,HIGH++`, ids
  `v5-<PROFILE>`). TX through `v5-link`; RX = `decode_window` over 10 s
  windows / 5 s hop, codewords deduplicated per SF and by ESI, META
  AppHeader, RaptorQ, envelope (the window loop stands in for the
  streaming worker). `--oracle-bin` is now optional; `Modem::id` returns
  `&str`; the report shows every modem side by side, each V5 value
  flagged when worse than the oracle's. docs/BENCH.md updated.
- Smoke run S1 20 dB HIGH+: file recovered, 159/159 CW, entry latency
  5.1 s (one SF + lead-in), applied -1.1 ppm for 0.

### Bench run V5 HIGH / HIGH+ / HIGH++, 30 kB, RaptorQ 10 % (results/bench/v5-2026-11-30, local, gitignored)
- GNU Radio simulator, 17 cases x 10..30 dB, fast pacing; oracle from
  the committed baseline (same seeds). Files recovered out of 17 at
  10/15/20/25/30 dB: V5 HIGH 14/16/16/16/16, V5 HIGH+ 0/16/16/16/16,
  V5 HIGH++ 0/0/16/16/16, oracle HIGH+ 0/10/15/15/15.
- V5 HIGH+ recovers S4, S8, S9 and +200 ppm at 15 dB where the oracle
  does not; S5 (RX joins 6 s late) fails for every modem at 10 % repair
  (fewer than K packets left). V5 entry latency ~5.1 s (one SF + lead-in)
  vs 1.1 s for the oracle; applied ppm on S9 -105..-107 for -105 (oracle
  -96); CPU duty 0.06 (batch re-decode of 10 s windows, 5 s hop).
- `study/make_results_page.py` builds `docs/results.html` (window study
  summary + bench tables) from the committed reports.

## Streaming RX worker (2026-11-30)

### v5-phy: window hints (grid prior, known codewords)
- `Prior` is now `{ sfo_ppm: Option<f64>, expected: Vec<ExpectedSf> }`:
  SF starts predicted by the caller from decoded CTRLs. Near an expected
  start (same profile, +-2 symbols) the acquisition accepts a peak at
  `PRIOR_K = 5.0` instead of `DETECTION_K = 6.5` (the acquisition study
  saw no final detection at K >= 5 over 15 min of noise and speech
  searched everywhere; the prior searches a few symbols). Sub-block fit
  and CTRL check unchanged; peaks elsewhere untouched.
- `decode_window(samples, t0, &prior, &known)`: `KnownSf { profile,
  start, has_meta, cws: [(CwSlot, payload)] }` = codewords already in the
  session store. Matched when the start differs by < 1/4 symbol. Known
  codewords are not LDPC-decoded again, count as decided symbols for the
  decision-aided pass and come back in `SfResult::skipped`; an SF whose
  codewords are all known is not demodulated (`skipped_sfs`). Its
  `has_meta` also fixes the grid when the CTRL fails.
- The decision-aided pass now retries only the failed codewords (it
  re-decoded every slot before).
- Found by the new test: on HIGH (L_CW_META = 2 L_CW) an SF without CTRL
  whose META slot fails is read on the no-META grid and its DATA
  codewords still decode, two indices late. An index without CTRL needs
  its grid confirmed before it yields an ESI (done in the worker).
- Tests (tests/window.rs): known codewords skipped (all / half / start
  off by one symbol), known grid with CTRL and META lost, grid prior
  rescues an ULTRA SF at ratio 5.3 (-8 dB) and a prior elsewhere does not.

### v5-worker: audio ring
- `ring::AudioRing`: bounded single-producer ring of `f32` in `AtomicU32`
  cells, absolute sample indices. `push` never blocks and overwrites the
  oldest audio; `read(from, out)` returns `Ok`, `NotYet` or
  `Overwritten { oldest }` (seqlock: the producer announces the range it
  is about to write, the reader checks it after copying). Tests include a
  concurrent producer (no wrong sample ever returned as `Ok`).

### v5-worker: streaming RX (engine, tracker, session store, events)
- `RxEngine` (synchronous, steppable) and `spawn_rx_worker` (thread +
  `WorkerHandle`, events to the `EventSink`). Window W = L_max + H +
  0.5 s, L_max = longest SF with META of the enabled profiles (ULTRA:
  5.44 s), H = 1 s: W = L_max + 1.5 s as specified; W follows H so every
  SF stays inside one window when the CPU guard lengthens the hop. Ring
  capacity = W(H = 2 s) + 10 s; when overwritten the engine resumes at
  the oldest sample and emits `Backlog { dropped_ms }`.
- Extra window (latency): a new SF cut by a window end schedules one
  window ending 0.1 s after its predicted end; windows are decoded in
  order of their end, an extra one is dropped once a later window was
  decoded. HIGH entry latency in the test: 5.94 s -> 5.09 s (lead-in
  0.4 + L_SF+META 4.57 + 0.1).
- `tracker`: SF identity = profile + start within 1/4 symbol; grid from
  CTRL or decoded META, codewords read on a grid later proved wrong are
  dropped; grid assist up to 4 SFs from a neighbour with CTRL (fixed
  L_SF / L_SF+META from `meta_schedule`, landing within 1/2 symbol, the
  schedule's META flag must match the grid read); hints for the next
  window: predicted starts of the next 2 SFs, known codewords of every SF
  with a confirmed grid. Tracks kept 30 s of stream time.
- `session_store`: codewords by ESI per CTRL tag, 32-bit session_id from
  META (another session_id on the same tag = `SessionChange`); RaptorQ
  as soon as K unique ESIs are in, retried on each new ESI and at EOT /
  LAST_SF; envelope -> file in `out_dir` (sanitised name, never
  overwrites); 60 s timeout; at most 16 sessions and 65536 ESIs each.
- Events (`RxEvent`, name = variant, JSON tagged `event`): SignalDetected,
  CwDecoded, MetaRecovered, Progress, FileComplete, BurstEnd (eot /
  last_sf / timeout / session_change / stream_end), Backlog, Stats
  (cpu_duty, snr, ppm, hop, window, window_end). `at_s` = stream time.
- CPU guard: duty = window wall time / hop, smoothed (0.3); > 0.8 grows
  the hop by 0.25 s up to 2 s, < 0.4 shrinks it back; reported in Stats.
- Tests: ring, events, store (reassembly, duplicates, session change,
  timeout), tracker (dedup, assist, wrong grid, predictions), engine
  (window geometry, backlog) and tests/stream.rs (TX v5-link -> linear
  NBFM stand-in -> 20 ms chunks -> worker): HIGH 4 kB -105 ppm file
  exact, no ESI twice, one SignalDetected, one BurstEnd (LAST_SF), ppm
  within 2; HIGH++ with the CTRL of SF 1 and 2 lost: all their ESIs
  assigned by the assist; the worker thread at 5x realtime, no backlog.

### Bench: simulation cache, sound-card emulation without throttling
- Channel simulations: a capture is reused when the same command already
  ran on the same TX audio and assets (key `<capture>.key` next to it);
  each run is limited to 10 min and restarted up to 3 times (a GNU Radio
  flowgraph hung at start-up when 16 were launched together and blocked
  the first full campaign for a night); output in `<capture>.log`.
  `--sim-only` stops after the simulations. 16 jobs ran one simulation
  out of memory: 8 are enough.
- V5 realtime pacing no longer sleeps: 20 ms chunk `k` arrives at virtual
  time `(k + 1) x 20 ms`, the worker clock advances by the measured wall
  time of each engine step and the chunks arrived by that clock are
  pushed before it, so a slow worker finds the audio piled up in the ring
  (backlog, CPU guard) as live. Latency and lag on that clock. A run
  takes its CPU time instead of the capture duration (ULTRA: 13.5 min ->
  seconds).

### Acquisition speed (correlation bank)
Profile of the worker over bench captures (`v5-worker` example
`stream_profile`, per-stage times summed by the engine): acquisition
86-91 % of the RX time, of which the correlation bank (8 profiles x 7
frequency hypotheses, 64k-point inverse FFTs) about 3/4.
- One overlap-save block per window: each template uses the lags whose
  template fits the block (n_fft - len, the criterion the longest template
  already had) and each lag is computed once; a 6.94 s window needed a
  second block for the shorter ULTRA template.
- The maximum over the hypotheses compares `|c|^2`; one square root per
  lag in the normalisation instead of one per lag and hypothesis.
- The templates of a block are spread over up to 4 threads (the cores of
  a Pi 4), each writing its own trace: same result.
- Correlation per 6.94 s window (Ryzen, release): 28.5 -> 10.9 ms;
  acquisition 39 -> 21 ms. Worker duty over S1 HIGH++: 20 dB
  0.048 -> 0.028, 10 dB 0.056 -> 0.041.

### Acceptance run (results/bench/2026-11-30/)
S1-S9 x 10/15/20/25/30 dB x HIGH++/HIGH/ROBUST/ULTRA (30 kB, RaptorQ
10 %), fast and realtime (virtual clock), 4 jobs on the Ryzen; oracle
rows from results/bench/baseline/results.csv (HIGH+, same seeds).
- Files (fast, per SNR 10/15/20/25/30, out of 17): oracle 0/10/15/15/15;
  HIGH 14/16/16/16/16; HIGH++ 0/0/16/16/16; ROBUST and ULTRA 17 everywhere.
  V5 recovers the file in 172 runs where the oracle does not; entry is
  never worse. Worse than the oracle: HIGH++ at 15 dB only (10 cases):
  a PHY limit of HIGH++ (68 % of the codewords, 66 % with the former
  window loop; a file needs about 91 % at 10 % repair), not a worker loss.
- Worker vs the former window loop (results/bench/v5-2026-11-30/): same
  files, codewords equal or better for every profile and SNR.
- S5 (RX joins 6 s into the burst): the SF in progress is cut and the
  codewords before the join are gone (HIGH 135, HIGH++ 130 unique ESIs
  for K = 139): no file at HIGH/HIGH++, the oracle fails S5 too.
- Entry latency (from the signal start, lead-in included): median HIGH
  5.08 s, HIGH++ 5.20 s, ROBUST 5.53 s, within L_SF + 2 s. ULTRA 5.95 s >
  L_SF + 2 = 4.85 s: its first SF carries META (L_SF+META 5.44 s) and an
  SF is decoded whole (spec section 8), so the bound is read as
  L_SF+META + lead-in; not changed without a spec decision. Structural
  outliers: S5 6.9-7.1 s and S6-600 8.2-8.7 s (the first SF is cut, the
  next one is the first decodable), HIGH++ S9 15 dB 29.9 s (first SFs
  lost to noise).
- Realtime: max lag 0.144 s (< 1 s). Backlog and hop are not in the CSV:
  with a lag far below the 10 s ring slack no audio can be dropped, and a
  duty under 0.07 keeps the guard (0.8 per hop) from raising the hop.
- CPU duty (wall time of the windows / audio, Ryzen, up to 4 threads in
  the correlation bank): max 0.069 HIGH++, 0.057 HIGH, 0.051 ROBUST,
  0.053 ULTRA. Pi 4 not measured (none available).
- "unique ESI / K" of the oracle is an upper bound (converged LDPC blocks,
  repair included, can exceed 1): it is not compared run by run.

### Decision: entry latency bound for ULTRA and ROBUST (user, 2026-12-03)
The entry latency bound L_SF + 2 s is read, for ULTRA and ROBUST, as
lead-in + L_SF+META + 2 s (their first SF carries META and is decoded
whole), leaving enough margin: ULTRA 7.84 s (measured median 5.95 s),
ROBUST 7.42 s (5.53 s). HIGH and HIGH++ keep L_SF + 2 s (met with
margin 0.6 s). No code change.

### Spec section 8: backward decoding noted as a future improvement (user, 2026-12-03)
Evaluation of the S5 losses (RX joins 6 s into the burst): SF 0 is gone
and SF 1 is cut (HIGH 27 %, HIGH++ 24 %), which accounts exactly for the
missing ESIs (HIGH 135, HIGH++ 130 for K = 139). Codewords are contiguous
and interleaved within themselves (section 4), so the CWs received in
full could be decoded with the grid of the next SF (start, base_esi - N,
META schedule): HIGH D3-D8, HIGH++ D3-D12, enough for the file. On the
user's request this is written in section 8 as a future improvement,
not implemented: the next SF's equaliser and phase are rewound onto the
cut SF (no training on its partial pilots); only full CWs decoded.

## Front ends: CLI (2026-12-03)

### v5-worker: TX worker, capture pump
- `tx_worker`: `render` (v5-link `prepare_burst` + PHY modulation, one
  burst), `tx_plan` (K, codewords, durations by arithmetic only; test:
  equal to the rendered burst for ULTRA, HIGH, HIGH++), `spawn_tx_worker`
  (render on a thread, `run_playback` with PTT, `tx_*` events). The burst
  lead-in opens the repeater and the VOX; no extra tone.
- `tx_runtime`: the attenuation cascade is gone (the TX level is
  `TxOptions::level_dbfs`), so is the VOX constant (the lead-in does it).
  `apply_preemphasis` scales the result back to the input peak, so the
  level holds with the shelf.
- `capture::spawn_capture_pump`: live chunks into the ring, optional WAV
  tee (the shared `SharedWavSink` slot).

### Sounder metadata and TX level proposal
- `SoundingMetadata`: `relay` (repeater or `SIMPLEX`), `tx_rig`, `rx_rig`
  replace the free `equipment` string; `validate` requires all three.
- `standard_request`: the standard NBFM sounding (level sweep, then six
  families x 11 levels), moved from the GUI JavaScript so CLI and GUI send
  the same probe. Measured: the 8-tone multitone peaks at 2.0 at the
  0 dBFS step (1.0 at -6 dBFS): its top two levels clip at the sound card.
  Unchanged (same schedule as the deployed GUI); to be decided.
- `proposed_tx_level_dbfs`: sweet spot - 2 dB, at most 0 dBFS.

### Collector
- Sounding submissions without `relay`, `tx_rig` or `rx_rig` in
  metadata.json are rejected (400). `tx_model` replaced by both rigs in
  the index and detail pages.

### apps/cli: `v5-modem`
- `tx --profile P --level-dbfs X --in FILE (--out WAV | --device DEV)`,
  callsign, filename, mime, repair, first ESI, pre-emphasis, PTT
  (port, RTS/DTR/both, active low), backend, `--save-wav`.
- `rx (--in WAV | --device DEV) --out DIR [--profiles L] [--realtime]`,
  `--capture WAV` and `--duration S` for a device, `--json`; every event
  appended to `<out>/events.jsonl` with a wall-clock stamp.
- `profiles` (table from `v5-phy::profile`, net bit rate), `devices`
  (sound cards, serial ports), `sound tx` (probe.wav, schedule.json,
  play with PTT) and `sound rx` (WAV or device, relay/rigs mandatory,
  signature.json, proposed TX level).
- Checked: HIGH and ROBUST 6 kB through WAV (fast and realtime) and HIGH
  live through a virtual audio cable: files exact. Parser tests (one TX
  destination, realtime only for WAV, relay mandatory).

## Front ends: GUI (2026-12-03)

### v5-worker-base: signatures with NaN measurements
- `ChannelSignature::from_json`: a measurement that is NaN is written as
  `null`, which plain serde refused to read back. Nulls in number
  position are now read as NaN (test: round trip keeps NaN). Used by the
  GUI (load a signature) and by the collector client.

### apps/gui: Tauri 2 backend over v5-worker (`v5-modem-gui`)
- RX: sound card, SDR (Radio tab live) or WAV replayed in real time,
  through the capture pump and the streaming RX worker; RX history in
  `<save_dir>/rx_history.jsonl`; level meter (`audio_level`).
- TX: `tx_start` sends K + repair packets from `first_esi`; a
  continuation burst ("TX +") starts at the session's next ESI and keeps
  its history entry. An exact block count ("TX more N blocks") is gone:
  V5 bursts are whole.
- TX level: the calibrated level of the station (callsign, TX rig,
  relay) or the default level; `store_tx_level` saves the proposal of a
  sounding.
- Sounder: `sounding_tx_emit` plays the standard probe (events prefixed
  `sounder_`), `sounding_rx_start/stop_capture`, `sounding_analyze`,
  `sounding_load_signature`; metadata checked (relay, TX rig, RX rig).
- Dropped with no V5 backing: SDR TX (Pluto uplink, TX power, CW tune),
  turbo toggle, power mode (legacy grid), forced / experimental profiles,
  scrambler toggle, RX de-emphasis toggle, ATT cascade, persisted partial
  sessions (the Sessions tab is live only), `restart_capture`.

### apps/gui: frontend
- Ported from the previous GUI; every control maps to a V5 command or
  event. Settings: RX profile set, station (rigs, relay, repeater list,
  HB9MM by default, Simplex always offered). Channel tab: sounded-link
  form with mandatory relay and rigs, TX level panel, proposed level
  (sweet spot - 2 dB) stored per station. User strings in French (and
  English), legacy keys and CSS removed.
- Not checked yet: the GUI on hardware (no JS test runner here; syntax,
  named imports and i18n keys checked by script). The OTA acceptance
  (HB9MM, two stations, HIGH and ROBUST, results/ota/<date>/) is to run.

## Build fix: io-audio ALSA capture import (2026-12-04)
- `io-audio/alsa_capture.rs`: restore `use std::sync::mpsc::{self, Receiver}`;
  the rustfmt/clippy pass had dropped `self`, so the Linux-only `imp` module
  (`mpsc::channel`, `mpsc::Sender`) no longer compiled in release builds.
- `.gitignore`: `/dist/` (local native builds, e.g. `dist/native-icelake-<commit>/`).
- Follow-up: `use std::sync::mpsc` moved into the Linux-only `imp` module, so
  clippy `-D warnings` passes on Windows too (the `self` import was unused
  there, which is why the earlier pass dropped it).

## GUI fix: exit dialog reads a callsign still being typed (2026-12-04)
- Symptom (first GUI session): on exit, "Envoyer et quitter" was disabled
  although the callsign was set. The callsign field saves on change/blur;
  closing with the cursor still in it made the backend read settings.json
  before the write (journal_exit_ack), so `callsign_ok` was false. The
  dialog then took the focus, the field saved, too late.
- `tabs/journal.js`: on the exit prompt, blur the focused field and await
  the settings write (`settingsWritten()` in `tabs/settings.js`) before
  acknowledging.

## GUI RX tab: transmission metrics, surplus RaptorQ blocks (2026-12-04)
First on-air tests: HIGH, HIGH+ and HIGH++ decoded through the HB9MM VHF
repeater. The RX tab could not be read during a transmission; fixed here.
- `v5-worker`: `CwDecoded` carries `snr_db`, the Es/N0 of the SF that
  carried the codeword (latest decode of that SF). The session store keeps
  counting ESIs after the file is complete (`CwDecoded` + `Progress`; the
  codeword bytes are dropped, only the ESI stays), so `unique_esi` now
  includes the surplus beyond what RaptorQ needed (also in bench outcomes).
- GUI top bar: Es/N0 of the last codeword and its mean over the
  transmission (cleared at `BurstEnd` of the session shown), clock drift,
  codewords decoded in the transmission (cleared when a new transmission
  starts: `SignalDetected` or a new session tag). The per-window `Stats`
  SNR (absent from windows without a complete SF, hence the flicker) and
  the stream-wide `cw_total` are no longer shown.
- GUI RaptorQ bar: blocks beyond K get their own slots (blue), also after
  decoding; the fountain counter shows `+n excédentaires` once decoded.
- GUI state chip: a detection (false ones on white noise included: the
  worker reports every full acquisition hit, CTRL or not) goes back to idle
  when no CW / META follows within 2 superframes of the detected profile
  + 2 s; each CW / META re-arms the hold and shows the signal again after a
  fade. Only the first CW / META after a detection starts a new
  transmission, so a false detection no longer clears the CW count. A
  `BurstEnd` of another session than the one shown no longer sets idle.

## RX scope: constellation and phase estimator (2026-12-04)
- `v5-phy::rx::window`: every demodulated SF reports `SfScope` (step 7 of
  the module doc): at most `SCOPE_SYMBOLS` = 512 equalised DATA symbols
  evenly spread, and the phase estimate of its last equalisation (pilot
  group observations unwrapped to the track, Kalman-RTS track at the same
  times). `None` for partial, all-known and EOT SFs. `v5-dsp::phase_smoother::wrap_pi`
  made public for it. Test: `tests/window.rs::scope_of_a_decoded_superframe`.
- `v5-worker`: `Scope` event, at most one per window, from the latest SF of
  the window with CTRL or a decoded codeword. Not journalled (not in the
  sanitize list); the CLI drops it.
- GUI RX tab: constellation (auto-scaled on the outer ring, profile
  name) and phase-estimator plots back as overlays, as in the previous
  GUI. The phase plot shows the pilot observations (dots) and the
  Kalman-RTS track (line) minus the track's straight-line fit, in mrad,
  with that slope as the residual CFO in Hz. Both keep the latest SF until
  the next transmission starts.

## session_id: the CTRL tag depends on the profile (2026-12-04)
- Found in the 20:49 OTA journal: the same file sent in NORMAL then ROBUST
  gave session_ids 0x958A97C3 and 0x968997C3, i.e. the same CTRL tag
  0x97C3. `compute_session_id` XORed the profile into bits 16-31 only, so
  the low 16 bits (CTRL) depended on the content alone. The RX coped (the
  ROBUST META ended the NORMAL session), but with that META lost the
  ROBUST codewords (other `t_bytes`) would have joined the NORMAL session.
- `v5-framing::compute_session_id(content, profile_index)`: FNV-1a over the
  profile byte then the content, so every bit depends on the profile. The
  redundant `mode_code` argument (always = profile_index, spec section 7)
  is gone. Same (content, profile) still gives the same id (retransmissions
  merge). Still "FNV-1a over the content, mixed with the profile" (spec
  section 6); spec unchanged. Test: the eight profiles give eight CTRL tags
  for one content.

## TX more: a given number of further blocks (2026-12-04)
- The GUI port had replaced "TX more N blocs" of the previous GUI by
  "TX +", a whole K + repair burst. Restored.
- `v5-link::BurstSize`: `Repair(pct)` (K + pct % of K) or `Packets(n)` (a
  "more" burst), replacing `LinkTxOptions.repair_pct`; both rounded up to
  whole superframes. `tx_plan` takes a `BurstSize`. Tests:
  `packets_size_gives_whole_superframes`, `plan_matches_render` (more burst).
- GUI: `tx_start` takes `count` (only with `first_esi`, else an error);
  "TX more" button + "blocs" field (presets 1/2/5/10/20/50, default 5)
  send that many packets from the session's next ESI; the next ESI then
  moves by the padded count.

## Version 5.0.1 (2026-12-04)
- `v5-modem-gui` (tauri.conf.json, Cargo.toml) and `v5-modem` CLI at
  5.0.1; the library crates stay at 0.1.0. Release build (profile
  `release`, fat LTO) of the Windows installer.

## Build: AppImage display-stack fix (2026-12-04)
- `scripts/fix_appimage_egl.sh`, taken unchanged from the previous repository
  (author: Serphentas, NewModem `cbb5de6`; licence clarified). Removes the
  Wayland, xkbcommon and xcb/X11 helper libraries that linuxdeploy bundles
  while leaving EGL/Mesa to the host (WebKitGTK aborts with
  EGL_BAD_PARAMETER on rolling distributions, tauri-apps/tauri#15976), then
  repacks with the original runtime. Needs `mksquashfs` (squashfs-tools).
- Linux release: `cargo tauri build --bundles deb,appimage` in
  `apps/gui/src-tauri`, then
  `scripts/fix_appimage_egl.sh target/release/bundle/appimage/<name>.AppImage dist/<ver>/<name>.AppImage`.
  5.0.1: 9 libraries removed, the repacked AppImage replaces the first upload.

## Licence and README (2026-12-05)
- `LICENSE` (GPL-3.0 text), `NOTICE` and `CONTRIBUTING.md`, same terms as
  NewModem: GPL-3.0-or-later, the collector AGPL-3.0-or-later, GPLv3 section 7
  permission for the SDRplay API, DCO. Paths updated to this workspace; the
  pending-consent section of the previous NOTICE is not carried over (licence
  of the AppImage script clarified).
- `README.md`, French and English: V5 replaces NewModem, profiles, changes
  from NewModem 0.x, the Windows 48 kHz sound-card setting, Linux and Windows
  builds (SDRplay headers needed for the GUI, AppImage fix, collector secret),
  licence.

## Fast rate: profile table per symbol rate (2026-12-05)
- Spec section 2.1 (new): HIGH and the faster profiles run at an
  operator-selected fast rate, sps 32/28/26/24/22/20/18 (1500 to 2666.67
  Bd, centres 1400 to 1900 Hz), default sps 24 (2000 Bd). Not signalled on
  air: TX and RX must be set alike. Appendix A lists every rate.
- `v5-phy::profile`: `FastRate`, `FAST_RATES`, `DEFAULT_FAST_SPS`; one
  static profile table per fast rate (`FastRate::profiles`,
  `default_profiles()`), `FastRate::profile_by_name`. `PROFILES` and
  `Profile::by_index` are gone; `Profile::symbol_rate()` = 48000 / sps
  (from trial branch `1714.29`).
- RX: `Acquirer::new` / `WindowDecoder::new` take `&'static Profile`s of one
  rate; `Detection.profile` replaces `profile_index`; `RxConfig.profiles` is
  `Vec<&'static Profile>`.
- Tests: band tests per fast rate (nominal band, correlation band 200..3600
  Hz, 400..2400 Hz at 1500 Bd); new TX -> channel -> RX test
  `every_fast_rate_decodes_at_its_own_rate_only` (HIGH and HIGH++ at each
  rate decoded; a decoder at another rate decodes nothing).
- CLI and GUI use the default rate (2000 Bd) until their setting lands.
- CLI: `--rate <Bd>` on `tx`, `rx` and `profiles` (default 2000; one of the
  spec 2.1 rates within 0.5 Bd, else an error listing them). `rx` prints
  the fast rate it listens at. Checked: a 2400 Bd HIGH++ WAV decodes with
  `--rate 2400` and gives no file at the default rate.
- GUI: setting `fast_sps` (default 24 = 2000 Bd), select "Vitesse des
  profils rapides" in Settings (rate and band per option; locked while RX
  runs, read at RX start and at each TX). The top bar shows the rate on
  every tab; any rate but 2000 Bd turns the background red. RX/TX, the
  profile table (`list_modem_profiles`) and the new `list_fast_rates` use
  the setting. The journal header and `settings` records carry `fast_sps`
  and `fast_rate_bd`, so collected journals tell which rate was used.
- Symbol rate trials report (`docs/symbol_rate_trials.html`) and the on-air
  journals of 2026-12-04 and 05 (`results/ota/`) brought over from the
  trial branches (`2000`, `2666.67`), as spec section 2.1 cites them.
- README (FR/EN): profile table at the 2000 Bd default, fast rate paragraph
  (rates, not sent on air, red background, trials report), `profiles --rate`.

## Version 5.0.2 (2026-12-05)
- `v5-modem-gui` and `v5-modem` CLI at 5.0.2: fast rate of spec section 2.1
  (HIGH and faster at 1500..2666.67 Bd, default 2000 Bd, selectable, red
  GUI background off default). Not on-air compatible with 5.0.1 for HIGH
  and faster unless both run 1500 Bd. Release build (fat LTO) of the
  Windows installer.

## Sounder: NewModem logic (2026-12-05)
- The TX station does not know its receivers: "Emit" sends the standard
  probe with no link data (no form, no check). The shared "Liaison sondée"
  form is gone.
- The RX column carries the link as far as its operator knows it, laid out
  as in NewModem: TX callsign, TX locator, TX and RX equipment, relay (free
  text, repeaters of the settings offered), mode, notes. Every field is
  optional (`SoundingMetadata` gains `tx_locator` and `mode`, loses
  `validate`); the collector gets null for an unknown field.
- "Store for my station" stores the proposed level for this station's
  callsign, TX rig and relay (settings), no longer for the signature's.
- CLI `sound rx`: link arguments optional, `--tx-locator` and `--mode` added.
- TX level calibration by voice, no internet needed: the "Signature reçue /
  Charger" file path is gone; a "Rapports reçus (oral)" panel (as in
  NewModem) takes the callsign and the dBFS level each RX station reads out,
  shows median and mean, and stores the median for this station.
- Sounder frequency analysis up to 5 kHz: chirp 200-5000 Hz, multitone
  every 300 Hz from 300 to 4800 Hz plus 5000 Hz (17 tones at 0.2 each, was
  8 tones at 0.3 up to 2400 Hz). The -3 dB band takes the upper quartile of
  the chirp envelope as reference (a large part of the sweep is now in the
  stop band) and a centred smoothing window (no edge shift). Both stations
  need this version: the probe changed, its timing did not.
- Fix: after a sounder probe, every TX (probe or file) was refused with
  "TX déjà en cours": nothing cleared the TX slot, as the sounder events
  are prefixed and the TX tab's reset never ran. A TX whose thread has
  ended now frees the slot by itself (`tx_slot_free`), whoever started it.

## RTL-SDR on Raspberry Pi: USB buffer margin (2026-12-05)
- First Pi 5 install of the GUI (`.deb` built with `cargo tauri build
  --bundles deb`), done the same way `nbfm-modem-gui` was packaged for
  NewModem: binary at `/usr/bin/v5-modem-gui`, `.desktop` entry in the menu
  and on the Desktop.
- `apps/gui/src-tauri/secret.txt` was missing on this machine, so the
  collector HMAC secret compiled in was `build.rs`'s all-zero placeholder —
  sounder uploads were rejected. Fixed by copying the real secret (kept at
  `~/secret.txt`, identical to NewModem's) into place before rebuilding.
  `secret.txt` is gitignored; every fresh machine needs this step once.
- RTL-SDR RX on the Pi 5 dropped some frames outright (strong SNR ~30 dB on
  the ones that did decode) while the same signal, same dongle, decoded
  fine from a Surface. Journal metrics (`cpu_duty` ~30%, hop never widened
  by the CPU guard, zero ring `Backlog` events) ruled out the DSP chain and
  the RX worker — `crates/sdr-dsp::FreqXlatingFir`'s decimation-only FIR
  evaluation is documented as well under 1% of one Pi 5 core even at
  2.304 MS/s. The loss is upstream of all of that: `sdr-rtlsdr`'s USB
  callback thread runs the whole chain (u8→Complex32, NbfmRxChain, Radio-tab
  telemetry FFT + Tauri IPC emit) synchronously, with only
  `READ_ASYNC_BUF_NUM=8` libusb transfer buffers (~28 ms of slack at
  2.304 MS/s) between a scheduling hiccup and a dropped USB transfer. A Pi 5
  under GUI/compositor load hits that margin; a Surface doesn't.
- Two fixes, applied on this machine and still **TODO for the Pi
  installer/release process** (see below):
  - `usbcore.usbfs_memory_mb` raised from the Debian default (16) to 1000 —
    standard RTL-SDR-on-Linux advice, applied live and via a new
    `usbfs-memory-mb.service` (systemd oneshot, `sysinit.target`).
  - `crates/sdr-rtlsdr/src/device.rs`: `READ_ASYNC_BUF_NUM` 8 → 32 (~28 ms
    → ~114 ms of slack). Trades a bigger one-off catch-up delay for anyone
    live-monitoring NBFM audio on the Radio tab after a stall against
    outright dropping a modem frame, which costs more.
- **Follow-up needed before the next Pi-targeted release**: neither fix is
  packaged. `usbfs-memory-mb.service` was installed by hand on this Pi; the
  `.deb` built from `configs/tauri.pi.conf.json` doesn't ship or enable it.
  Tauri 2's `bundle.linux.deb` config has no postinst-script hook as of
  this writing, so shipping the unit file alone (via `bundle.resources` or
  `linux.deb.files`) won't get it enabled on install — needs either a
  packaging-time workaround or systemd's `udev`-triggered path unit
  instead of a plain oneshot. Note it here so it isn't lost before the
  next Pi release; the Pi overlay's own `configs/README.md` is the right
  place to document the final mechanism once chosen.
- Core pinning on Linux: the RTL-SDR USB capture thread pins itself to
  core 0 (`sdr-rtlsdr::rx::pin_to_core`) and the `v5-rx` decode thread
  drops core 0 from its affinity mask (`v5-worker::rx_worker::avoid_core`),
  so a long decode burst can never delay the capture callback. Best-effort:
  a failed affinity call leaves both threads floating as before.
- `tx_runtime::purge_history`: `sort_by_key` with `Reverse` (clippy
  `unnecessary_sort_by`).

## Persistent sessions, RX and TX (2026-12-05)
- RX: the session store is persistent, as in NewModem
  (`v5-worker::session_disk`): `<out_dir>/sessions/<session_id>.session/`
  holds `meta.json` (AppHeader, complete flag, file written) and
  `packets.blob` (ESI + codeword records). A session met again, by its META
  or by its CTRL tag when exactly one session on disk carries it, takes
  back every block received before, however long ago and across restarts;
  a complete session gives its file again. The 60 s timeout now only frees
  memory. The 256 most recently used sessions are kept on disk.
- TX: the next ESI of every session sent is kept in `<save_dir>/tx_esi.json`
  (`next_tx_esi` / `record_tx_esi`, keyed by session_id via
  `v5_link::session_id_of`). Sending the same payload again (same content,
  name, callsign and profile) continues from one past its last packet sent,
  never from 0, also after reloading the file or restarting the GUI.
- RX: a session taken back from disk sends `SessionRestored` (its ESIs) so
  the block grid of the RX tab shows the blocks received before, not only
  the RaptorQ counter. Emitted between `MetaRecovered` and `Progress`.

## Version 5.0.3 (2026-12-05)
- `v5-modem-gui` and `v5-modem` CLI at 5.0.3: sounder per NewModem
  (optional link fields, voice-report calibration, analysis up to 5 kHz),
  TX slot freed after a sounder probe, persistent RX sessions and TX ESI
  continuation, RTL-SDR capture fixes from the Pi. Release build (fat
  LTO) of the Windows installer.

## Version 5.0.4 (2026-12-05)
- Same content as 5.0.3, released as 5.0.4: the `5.0.3` tag points at a
  commit whose version numbers still read 5.0.2, so no 5.0.3 is released.

## On-air session report, 2026-12-05 (HB9MBP, HB9HFJ, HB3YNJ, HB9TOB)
- `docs/session_2026-12-05.html` (French, for the operators): built from
  the six journals on the collector. HB3YNJ reaches every receiver at
  ~12 dB while the others reach 20-26 dB; lowering its TX level by 7 dB
  raises the received SNR by ~3.5 dB, then the SNR swings at a fixed level:
  a distorting, self-adjusting audio path on its PC (Windows audio
  enhancements suspected). HB9HFJ receives 3-9 dB lower than the others.
  A common fade on the relay at 18:06 was closed by a 24-packet top-up
  (persistent RX sessions and TX ESI continuation of 5.0.4 at work).

## Collector: session reports on the front page (2026-12-05)
- New `--sessions-dir` (default: `sessions` next to `--reports-dir`, i.e.
  `/var/lib/newmodem-collector/sessions`, already inside the unit's
  `ReadWritePaths`). Its `.html` files are served under `/sessions/` and
  listed on `/` under "Session reports", newest file name first, labelled
  by their `<title>`. Publishing a report is a file copy, no rebuild.
- Deploy: rebuild and install the collector on the VPS, then copy
  `docs/session_2026-12-05.html` into the sessions dir.

## GUI: Es/N0 kept after the transmission (2026-12-05)
- The top-bar Es/N0 (last CW and mean) is no longer cleared at BurstEnd or
  when the signal hold runs out: it stays until the next transmission starts
  (first CW / META), for the debrief after the transmission.
- The received-file panel shows the Es/N0 of the file's transmission (mean,
  last CW, CW count). It follows the surplus CWs while that session is on
  the RX tab, then stays with the file.

## GUI: the Channel tab no longer stops RX (2026-12-05)
- Entering the Channel tab used to stop a sound-card RX, which came back
  only when the RX tab was clicked again; TXs and image preparation done
  meanwhile from the TX tab left the station deaf (HB3YNJ, 2026-12-05,
  17:20-17:25 and 17:39-17:50). The tab now stops only a running TX.
- The sounder pauses RX only while it uses the audio device: around the
  probe TX (half-duplex) and around a sound-card capture, then restarts it
  (`pauseRx` / `resumeRx` in `lib/capture.js`).

## GUI: the station keeps listening (2026-12-05)
- The journal's `run_stop` carries a `reason`: `button`, `settings`, `tx`,
  `sounder`, `radio` or `exit` (`StopReason` in `rx_session.rs`, passed by
  `stop_capture`; `Journal::worker_stopped` takes it).
- The RX tab's stop button asks for confirmation: the RX should be stopped
  only to change a parameter, the station hears nothing meanwhile.
- After every TX the RX restarts, also when it was not running before the
  TX (it used to stay off until the RX tab was clicked).
- The TX tab shows a red warning with a restart button while the RX is
  stopped and no TX runs.
- Stopping the RX no longer clears the last transmission's Es/N0, scope
  and phase plots: they stay until the next transmission.

## FM profile table with fixed rates (branch feat/fm-fixed-rates, 2026-12-05)
- Spec sections 2 and 2.1 (user decision): the operator fast rate is gone.
  HIGH, HIGH56, HIGH+, HIGH+56, HIGH++ at 2000 Bd; new TURBO+ / TURBO++ at
  2400 Bd (centre 1740 Hz) and INSANE+ / INSANE++ at 2666.67 Bd (centre
  1900 Hz), profile_index 8..11. Each channel family has its own table,
  not signalled on air; only FM is defined. CPU target on the Pi 5.
- v5-phy: one table of 12 profiles (`default_profiles`, `profile_by_name`)
  replaces `FastRate` / `FAST_RATES`; appendix A regenerated.
- CLI: `--rate` removed. GUI: fast-rate setting, top-bar rate chip and red
  background removed; the journal no longer records `fast_sps`.
- Not compatible with 5.0.x above 2000 Bd: a 5.0.x station at 2666.67 Bd
  sends HIGH++ with index 7, read here as HIGH++ at 2000 Bd.
- Test channel: the repeater model of `v5-phy/tests/common` was the old
  `hb9mm` preset (end-to-end -3 dB band 560-2200 Hz) applied once per hop,
  i.e. counted twice: -9 dB at 2400 Hz and -43 dB at 3000 Hz over two hops.
  Replaced by the sounder measurement through HB9MM (2026-12-05 13:05,
  11 multitone probes, 300-5000 Hz: -2.3 dB at 2400 Hz, -6.1 dB at
  3000 Hz, -12.3 dB at 3600 Hz), half per hop. On it every profile,
  TURBO and INSANE included, decodes every codeword on S1, S4, S7, S9 at
  20 dB. The Python simulator preset (`study/nbfm_channel_sim.py`, used by
  the bench) still has the old response.
- CPU (Ryzen, idle, 60 s of noise): acquisition 19.7 ms per window with
  8 profiles, 32.1 ms with 12; one core 36.8 vs 65.4 ms. Pi 5 projection
  from its journals (8 profiles at 2666.67 Bd: 248 ms idle, 359 ms
  receiving per 1 s hop): 12 profiles ~0.35 idle, ~0.46 receiving (sound
  card), ~0.55 with RTL-SDR (3 cores). Not measured on the Pi 5 yet.

## GUI touch-ups (2026-12-06)
- TX: the 100 KB image limit is gone; an image is limited by its estimated
  duration instead, 5 min by default, set in Settings ("Limite
  d'émission", 1-60 min, `tx_image_max_min`). Files keep 10 min.
- Radio tab: shown again when an SDR appears after start-up (backend
  enabled or device plugged in); the device reload and every RX start
  refresh it.
- Radio tab: a frequency entered on the kiosk keypad tunes at once (the
  field's change event tunes; no need to press Tune).

## RX: zstd files saved decompressed (2026-12-06)
- A non-image file is sent zstd-compressed (mime ZSTD) but the receiver
  saved the compressed bytes under the original name. The session store now
  decompresses it (at most 256 MiB) and saves it without a `.zst` suffix; a
  payload that does not decompress is saved as received with `.zst` added.

## RX: received HTML pages open in the browser (2026-12-06)
- A received `.html` / `.htm` file opens in the default browser (new
  command `open_received_html`, limited to files under the save
  directory); other non-image files are still revealed in their folder.

## RX: 360-degree photos (2026-12-06)
- A received 2:1 image (equirectangular) is shown as a 360-degree view in
  the RX panel: drag to look around, wheel or pinch to zoom; the "360°"
  button opens it full screen (also from History). WebGL viewer in
  `lib/pano.js`, no library, same on Windows, Linux and the Pi; without
  WebGL the flat image stays. The bytes come through the new command
  `read_saved_file` (files under the save directory, at most 64 MiB),
  since WebGL refuses an asset-protocol image.
- 360-degree view: turns slowly (one turn a minute, 25 frames/s at most)
  until the first drag, zoom or key; keeps its last frame and redraws when
  shown again (was black after the "360°" button or a tab switch until
  moved). The TX preview gets a "360°" button that opens the compressed
  image, as it will be received.

## Version 5.1.0 (2026-12-06)
- `v5-modem-gui` and `v5-modem` CLI at 5.1.0: FM profile table with fixed
  rates (12 profiles, TURBO and INSANE), station kept listening, Es/N0 kept
  after the transmission, image limit by duration, zstd files saved
  decompressed, Radio tab and keypad fixes on the Pi, and the GUI
  additions of 2026-12-06. Not compatible with 5.0.x above 2000 Bd.

## Session report 2026-12-06 (simplex HB9HIT -> HB9TOB)
- `docs/session_2026-12-06.html`: 20:38-21:12, only the span where both
  stations were active. 4/4 files decoded on the Ryzen at 21-26 dB;
  INSANE++ with 10 % repair at 7.8 kbit/s useful; the sounder puts the
  sweet spot at -9 dBFS (data sent at -10). The Linux receiver sits ~7 dB
  below the Ryzen at -10 dBFS (poor antenna). One direction only.
- Deploy: copy it into `/var/lib/newmodem-collector/sessions/` on the VPS.

## GUI: sounder link fields checked before analysis (2026-12-06)
- The collector rejects a sounding without relay, TX rig or RX rig
  (`check_link_fields`), and the signature freezes them at analysis: a
  missing rig was only reported at upload (400 `'tx_rig' missing`), after
  which filling the field did not help without re-analysing.
- `runSounderAnalyze` now refuses to analyse while one of the three is
  empty and names the missing fields (`sounder.link_missing`).

## Version 5.1.1 (2026-12-06)
- `v5-modem-gui` and `v5-modem` CLI at 5.1.1: the sounder checks the link
  fields (relay, TX rig, RX rig) before the analysis.

## GUI: 360-degree view and zoom on the Pi (2026-12-06)
- The 360-degree view stayed blank on the Pi 5: WebKitGTK 2.52 asks for an
  OpenGL ES 3.2 context for WebGL, Mesa's V3D (25.0.7) reports 3.1 and
  refuses it (`EGL_BAD_MATCH`); the page still gets a WebGL context that
  draws nothing (a red clear reads back 0,0,0,0). Chromium on the same Pi
  and Mesa's software GL draw it. The GUI now sets
  `MESA_GLES_VERSION_OVERRIDE=3.2` on Linux aarch64 when unset (process
  setting of the web view, like `WEBKIT_DISABLE_DMABUF_RENDERER`); WebGL
  uses only ES 3.0 features. Checked: textures 1024-4096 px draw correctly.
- The Pi's touch screen gives no wheel, keyboard or pinch: the 360-degree
  view and the image lightbox get on-screen + / − buttons; the lightbox
  also gets a ✕ (a zoomed image covering the screen left no background to
  tap). The buttons swallow mousedown and dblclick so they neither drag
  nor close the lightbox.

## Portable Windows zip (2026-12-07)
- `scripts/make-portable.ps1`: builds the GUI (`cargo tauri build
  --no-bundle`) and the CLI, then stages `dist/portable/newmodem-v5-portable-
  <version>.zip` with `v5-modem-gui.exe`, `v5-modem.exe`, `rtlsdr.dll`, the
  `portable.txt` marker and `apps/gui/portable/README-portable.txt`. The
  version defaults to `tauri.conf.json`. With the marker, settings, received
  files, journals and overlays stay under `<exe_dir>/data/`.

## Beginner install guide (2026-12-07)
- `INSTALL.md` (French, for end users): download page, Windows installer
  (browser warning, SmartScreen "Exécuter quand même"), portable zip
  (unblock before extracting), troubleshooting (Smart App Control,
  antivirus, WebView2), 48 kHz sound card, Linux `.deb` / AppImage,
  Raspberry Pi arm64 `.deb`, updates. Linked from the top of README.md,
  whose latest-release line now reads 5.1.1.

## Session report 2026-12-07 (HB9MBP <-> HB9HFJ via HB9MM)
- `docs/session_2026-12-07.html`: 14:00-14:28, 5.1.1 at both stations,
  -8 dBFS. HB9HFJ -> HB9MBP: HIGH and HIGH+ complete at 14-15 dB, no
  packet lost (30 % repair is too much). HB9MBP -> HB9HFJ: only NORMAL
  passes (12 dB); HIGH+ fails at 8-9 dB. Same profile, the HB9MBP ->
  HB9HFJ path is 6 dB below the reverse and unstable: HB9MBP enters the
  relay very well, HB9HFJ's reception is the weak link (operators). The
  25 dB HB9HFJ hears from itself in full duplex is likely direct coupling,
  not a reference. No sounding this session.
- Deploy: copy it into `/var/lib/newmodem-collector/sessions/` on the VPS.

## Session report 2026-12-07 evening (HB9MM, 7 stations)
- `docs/session_2026-12-07-soir.html`: 21:00-22:11, 5.1.1 everywhere;
  journals of HB9MBP, HB9SHF, HB9TVS and three HB9TOB receivers (Ryzen,
  Linux laptop, Pi 5 + RTL-SDR). INSANE++ 200 kB complete in 160 s at four
  receivers (10.1 kbit/s useful). HB9SHF loses the signal twice ~60 s into
  a long burst with its RX running (no stop logged); repair top-ups saved
  it. HB3YNJ arrives at ~10 dB at all six receivers: 1 file in 5 tries,
  decoded by 2. Nothing decoded from HB9DBB. HB9SHF's first four TX had the
  PTT box unchecked. Pi 5 at 33 % realtime median with all 12 profiles.

## Design note: forwarding through the repeater (2026-12-07)
- `docs/DESIGN_via_relay.md`: idea only, not scheduled. A station hearing
  the originator directly forwards the same session (same profile, fresh
  ESIs) through the repeater; receivers merge both sources. Open points:
  ESI range, identification of the forwarder (voice/CW vs a spec change),
  manual before automatic.

## RX: `SignalLost` event (2026-12-08)
- Context: HB9SHF lost the relay twice mid-burst on 2026-12-07 evening,
  each time at a 2-3 dB dip every other receiver saw at the same second,
  and got nothing back until the next transmission. To catch the audio of
  the next occurrence the worker must say when it happens.
- `Tracker::overdue`: per (profile, tag), the latest SF with a placement;
  when it is neither LAST_SF nor EOT and the SF after it ended more than
  `LOST_MARGIN_S` (longest hop + 1 s) before the window end, the burst is
  overdue. `RxEngine` emits `SignalLost { session, profile, last_end_s,
  at_s }` once per last-decoded SF; journalled with all four fields; the
  CLI prints it.
- Test `signal_cut_mid_burst_is_reported` (HIGH++, 25 dB, audio silenced
  in the middle of SF 2): one event naming the end of SF 1, raised 7 s
  after it; `file_through_the_worker` asserts none on a whole burst.

## Collector: audio recording with a journal (2026-12-08)
- `POST /api/v1/journal` takes an optional `audio` field (FLAC, magic
  `fLaC`, at most 16 MB), inside the signature: body hash = sha256(metadata
  || journal || audio). Without it the hash is unchanged, so released
  clients keep working. Stored as `audio.flac` next to the journal, counted
  in the quota, served at `/journals/<date>/<folder>/audio.flac`
  (`audio/flac`, attachment), listed as `audio_url`/`audio_bytes` in
  `/api/v1/journals` and as a column of the journals page.
- Needs a redeploy of the VPS before a client sends audio.

## GUI: audio of a loss of signal, sent with the journal (2026-12-08)
- `loss_capture.rs`: for the callsigns of `STATIONS` (HB9SHF only, at the
  user's request, to be widened if others meet the problem), a thread
  between the level meter and the pump keeps 60 s of capture as 16-bit.
  On `SignalLost` it cuts `[last_end - 15 s, last_end + 30 s)` (45 s),
  encodes it to FLAC (`flacenc`, 48 kHz mono, lossless), writes
  `loss-<unix>.flac` in the journal directory, journals `loss_audio
  {start_s, end_s, bytes}` (stream times, to align with `Stats`) and emits
  `loss_recorded`. One recording waits for an answer at a time, at most 3
  per application session.
- Dialog `loss-modal` ("Événement inattendu, merci d'envoyer les données
  pour analyse", OK / Annuler): OK sends the current journal with the FLAC
  (`submit_journal(.., audio)`, signature over metadata || journal ||
  audio), Annuler deletes the file. A failed send keeps it for OK again.
- Requires the collector of the previous step: an older collector rejects
  the signature of a journal sent with audio.

## Bench: RF multipath on the uplink hop (2026-12-09)
- On-air report of 2026-12-09 morning: HB9HFJ, out of line of sight of
  HB9MM, lost the same superframes at every receiver (its own return
  included) while its direct signal decoded fully; through the repeater
  its audio sounds metallic, the squelch does not drop.
- `study/nbfm_channel_sim.py`: `--multipath D:G[:F]` adds echoes of the FM
  signal on the first hop (user TX -> repeater RX), between modulator and
  IF noise: delay D us (fractional, frequency domain), level G dB vs the
  direct path, Doppler F Hz rotating the echo phase (random start phase
  from the seed). The SNR calibration runs the same echoes in its clean
  and noisy runs, so the echo distortion is not counted as noise.
  `--burst-gain-db` scales the burst at the station TX input.
  Check (1 kHz tone, one hop, worst over echo phases): SINAD 48.7 dB
  without echo, 43.0 / 32.5 / 22.5 dB with 10 / 20 / 40 us at -3 dB,
  27.6 dB at 20 us -1 dB; TX level -6 dB: 46.4 / 38.0 / 27.1 / 35.1 dB.
- `bench/scenarios.toml`: group S10 (2 hops, echo on the uplink, Doppler
  0.3 Hz).
- Group S10 gains `S10-none` (2 hops, no echo, reference); group S11:
  station TX overdriven by +3 / +6 / +9 dB (2 hops).
- Results (30 kB, repair 10 %, SNR 15 / 20 / 25 / 30 dB, fast pacing,
  results/bench/2026-12-09-echo*, -overdrive): NORMAL decodes every case
  242/242. HIGH+ keeps a floor at 30 dB with strong echoes (40 us -3 dB
  164/169, 20 us -1 dB 153/169) and fails at +9 dB below 25 dB (4 and
  109/169), clean from 25 dB. HIGH++ fails every SNR at +9 dB (3/165) and
  at 15 dB even without echo (3/165) while 10 us -3 dB gives 106/165 at
  15 dB (open). The on-air loss of 2026-12-09 (HB9HFJ, whole superframes
  lost also on a local receiver at very high SNR) is not reproduced by
  the limiter model: HIGH+ +9 dB loses nothing at 25-30 dB.
- Group S12: TX overdriven +3 / +6 / +9 dB with an uplink echo of 20 us
  at -3 or -1 dB; S11 extended to +12 / +15 dB. Results
  (results/bench/2026-12-09-overdrive-echo, blocks lost at 15/20/25/30 dB):
  NORMAL loses at most 1 block. HIGH+ +9 dB + 20 us -3 dB: 40/32/22/16
  (overdrive alone 165/60/0/0, echo alone 37/7/0/0); +9 dB + 20 us -1 dB:
  30/28/25/25 (echo alone 19/17/17/16). HIGH++ +9 dB fails at every SNR,
  with or without echo.
- S11 +12 / +15 dB (results/bench/2026-12-09-overdrive-high): NORMAL
  loses nothing at any SNR; HIGH+ fails at every SNR (165/169 lost), as
  HIGH++ already does from +9 dB (162/165).

## Profiles HIGH8, TURBO8, INSANE8: 8PSK 3/4 (2026-12-09)
- Spec section 2 (user request): FM profiles 12 HIGH8 (2000 Bd, centre
  1500 Hz), 13 TURBO8 (2400 Bd, 1740 Hz), 14 INSANE8 (2666.67 Bd, 1900 Hz),
  8PSK Gray, LDPC 3/4, pilots 32/2, beta 0.20; rationale from the bench of
  2026-12-09 (overdrive and uplink echo, trial branch trial/8psk-34).
  Appendix A regenerated: net 4163 / 5011 / 5574 bit/s without META.
- `v5-phy::profile`: three rows, table of 15; geometry and symbol-rate
  tests extended (the geometry test now checks its length against the
  table). README tables updated. The GUI lists profiles from the table.
- Receivers searching every profile now search 15 instead of 12
  (acquisition cost per profile, see the per-profile acquisition note).
  Releases before this one do not know profile_index 12-14.

## Version 5.2.0 (2026-12-09)
- `v5-modem-gui` and `v5-modem` CLI at 5.2.0: FM profiles HIGH8, TURBO8,
  INSANE8 (8PSK 3/4); audio of a loss of signal sent with the journal
  (HB9SHF); `SignalLost` event. Earlier releases do not decode the new
  profiles. Needs the collector with audio support (redeployed first).

## Session report 2026-12-09 (HB9HFJ morning and evening)
- `docs/session_2026-12-09.html`: morning (5.1.1, HB9MBP / HB9TVS /
  HB9HFJ, whole superframes lost by HB9HFJ also on its local receiver) and
  evening (5.2.0, HB9HFJ / HB9TOB x2, first on-air HIGH8 / TURBO8 / INSANE8:
  11 journaled receptions of 7 8PSK transmissions all complete; INSANE+
  scattered losses 15-55 blocks; no loss on HB9HFJ's local receiver).

## Design note: fewer profiles searched during a confirmed burst (2026-12-09)
- `docs/DESIGN_profile_focus.md`: possible evolution, not scheduled. Lock
  on the confirmed profile, or search the others every N-th window, to cut
  the Pi 5 RX load during bursts (0.46-0.55 measured with 15 profiles and
  RTL-SDR). Needs a spec / rule 5 decision first.

## Study: RRC beta 0.15 vs span, 2000 Bd QO-100 candidates (2026-12-11)
- `crates/v5-phy/examples/beta_span_study.rs`, results in
  `results/beta_span/` (CSV + README). sps 24, centre 1450 Hz, 8PSK /
  16APSK / 32APSK 3/4, beta 0.20 / 0.15, span 12 / 16 / 20: EVM floor
  (MF and MF + LS T/2 FFE, with the ISI / image split), CER at Es/N0
  12-21 dB plus a 0.5 dB waterfall sweep (span 12 vs 20, paired, 1000+
  codewords per point), CPU of front end + FFE per span.
- Span 12 at beta 0.15: EVM floor -37 dB (truncation ISI), 23 dB below
  the 32APSK 3/4 operating point (14.0 dB); no CER difference vs span 20
  (exact McNemar p >= 0.14 on every waterfall point). No production code or
  spec change; RRC_SPAN_SYM unchanged.
- Beta 0.20 vs 0.15 (span 12, same study): AWGN waterfalls identical within
  the 0.5 dB step (OP 9.0 / 11.0-11.5 / 14.0 dB for 8PSK / 16APSK / 32APSK);
  passband PAPR +0.35..+0.49 dB at beta 0.15, i.e. that much less average
  power at the same peak-normalised TX level; band 300-2600 Hz instead of
  250-2650 Hz at centre 1450 Hz.
- `docs/beta_qo100_comparison.html`: beta 0.20 vs 0.15 comparison page
  (waterfalls, power budget at fixed peak, TX spectrum, EVM floor vs span,
  unknowns, recommendation).

## Spec: QO-100 channel family (2026-12-11)
- `docs/V5_FRAME_SPEC.md` (on request): section 1 lists the FM and QO-100
  families (QO-100 = linear USB through the NB transponder, <= 2.7 kHz,
  impairments CFO / LNB phase noise / SFO / AWGN) and defines the QO-100
  RX audio shift station setting; section 2.1 adds the per-family carrier
  policy; new section 2.2 with the 7 QO-100 profiles (centre 1450 Hz, beta
  0.20 up to 1500 Bd and 0.15 at 2000 Bd, HIGH+ to be evaluated on air);
  section 8 replaces the CFO bullet by a per-family carrier policy (FM
  unchanged; QO-100 CFO search +-300 Hz, non-coherent detection over
  M_det sub-blocks, envelope-only timing, fine CFO from the carrier-phase
  slope minus fc * sfo); section 9 adds the QO-100 lock and Pi 5 CPU
  targets. RRC span unchanged (span 12 sufficient at beta 0.15, previous
  study). No code change yet.

## Channel family as a data type (2026-12-11)
- `v5-phy::family`: `FamilyId` (`fm`, `qo100`; serde, `FromStr`),
  `CarrierPolicy` (spec section 8: `cfo_search_hz`, `carrier_tied_to_clock`,
  `m_det`, Kalman-RTS `rate_sd_hz` and `rate_noise_hz2_per_s`),
  `ChannelFamily { id, profiles, carrier }`, statics `FM_FAMILY` and
  `QO100_FAMILY`, `family(id)`, `ChannelFamily::profile_by_name` and
  `profile(index)`. `Profile` carries its `family`.
- QO-100 table of spec section 2.2 (7 profiles, centre 1450 Hz).
- Removed: `default_profiles()`, `profile_by_name()` (global FM table),
  `Acquirer::default`, `WindowDecoder::default`, `decode_window` (shared
  all-FM decoder, unused), `RxConfig::default` (replaced by
  `RxConfig::new(family)`), window constants `PHASE_Q_PER_S3` and
  `CFO_DEADBAND_HZ` (now `CarrierPolicy` data, same FM values: the FM RX
  is unchanged).
- `Acquirer::new` / `WindowDecoder::new` refuse profiles of more than one
  family; CTRL `profile_index` resolves in the receiver's family.
- The family is chosen at the top: CLI `--family fm|qo100` (default fm) on
  `tx`, `rx`, `profiles`; bench `[modem.v5] family` (required, `"fm"`);
  GUI station setting `channel_family`.
- Not yet consumed: `cfo_search_hz`, `carrier_tied_to_clock`, `m_det`
  (QO-100 acquisition, later step). QO-100 runs the current receiver with
  CFO = 0; its `m_det` (8) and Kalman values (FM values) are provisional.
- `v5-profile-table [qo100]`: prints the table of a family; appendix A of
  the spec stays the FM table (not regenerated).
- Tests: FM TX fingerprint (symbol and sample hashes of one burst per FM
  profile, taken before the change, unchanged after; the f32 samples were
  also bit-identical on this machine); per-family geometry, band and name
  tests (QO-100 (L_CW, N, L_SF) by hand); `tests/qo100_loopback.rs`:
  TX -> AWGN 20 dB (CFO 0) -> RX for the 7 QO-100 profiles, all 7
  searched, every SF and codeword decoded.

## GUI: channel family setting (2026-12-11)
- Settings tab, "Famille de canal" (FM / QO-100), persisted as
  `channel_family`, journaled like `full_duplex`. A change reloads the
  profile table, resets the RX profile set to all, re-selects the TX
  profile and restarts a running RX (new decoder and acquirer). The RX
  profile selector and the TX profile list show the family's profiles.

## Bench: QO-100 channel (2026-12-11)
- `study/nbfm_channel_sim.py` extended (no second simulator):
  `--family qo100` runs a linear SSB link instead of the FM hops, on the
  48 kHz real TX audio: Pluto TX analytic band-pass (2700 Hz) -> carrier
  offset `--cfo-hz` + linear drift `--cfo-rate-hz-s` (from the burst
  start) and phase noise (Wiener `--linewidth-hz`, PSD-shaped
  `--pn-csv offset_hz,dBc/Hz`) as `exp(j phi)` on the analytic signal ->
  `--rx-shift-hz` -> complex AWGN -> RX analytic band-pass `--rx-bw-hz`
  (default 2700), real part -> SFO (`--drift-ppm`). Noise: `--snr-db` =
  SNR in 2.7 kHz, or `--esn0-db` with `--symbol-rate`. FM-only flags are
  refused with `--family qo100`, QO-100 flags without it.
- Taps from Rust, not redesigned in Python: `sdr_dsp::write_ssb_taps_csv`
  (`ssb_usb_<bw>.csv`, `re,im`), example `ssb_taps`; the simulator reads
  them from `--ssb-taps-dir`.
- `study/test_nbfm_channel_sim.py`: one unit test per impairment (filter,
  measured offset and drift, no mirror, RX shift and bandwidth, measured
  linewidth, shaped PSD within 1 dB of the CSV, SNR in 2.7 kHz, Es/N0,
  SFO).
- `v5-bench`: per-case `sim.family` (must match `[modem.v5] family`),
  per-case `snr_db` sweep, taps written to `<work>/ssb-taps` and hashed
  into the capture cache key, no oracle with QO-100, report header per
  family. New `bench/qo100.toml` (HIGH8, 10 %, 30 kB): Q1 clean, Q2
  +-120 Hz, Q3 -280 Hz + 0.3 Hz/s + 1 Hz linewidth, Q4 = Q3 + -150 ppm +
  SNR 14 dB.

## QO-100 acquisition: carrier policy and three steps (2026-12-11/12)
- Spec section 8 (commit ed4f927): QO-100 acquisition in three steps.
  1. Symbol-rate line: squared envelope of the matched filter output, per
     distinct rate. It selects the profiles to correlate (K_LINE = 40)
     and gives the SFO.
  2. Template correlation on the selected profiles; timing with the line
     slope fixed to that SFO.
  3. Fine CFO from the phases of N_CFO = 32 blocks of the known symbols.
- `v5-dsp`:
  - `acquisition::rate_line` (new): `WindowSpectrum`, one FFT per window
    shared by every rate and by the analytic signal; `rate_line` gives
    the line ratio (peak / median of reference cells 2..10 % of Rs away)
    and the clock offset.
  - `CorrelationBank::correlate_selected`: only the selected templates
    cost anything.
- `CarrierPolicy` gains these fields:

  | field | FM | QO-100 |
  |---|---:|---:|
  | `cfo_grid_span_hz` | 0 | 5 |
  | `detection_k` | 6.5 | 3.5 |
  | `prior_k` | 5.0 | 3.0 |
  | `line_k` | unused | 40 |
  | `cfo_blocks` | unused | 32 |

  The FM values are unchanged; the old `DETECTION_K` / `PRIOR_K`
  constants are gone.
- `rx::acquire`, QO-100 path:
  - coarse CFO per band;
  - non-coherent detection metric over m_det parts;
  - one trace and one sidelobe median per CFO hypothesis, then the
    peaks of all hypotheses merged over +-L_SF/2;
  - line selection and line SFO;
  - intercept-only envelope fit;
  - fine CFO;
  - CTRL derotated by the CFO.

  The FM path is bit-identical (FM acquisition fingerprint unchanged).
  `rx::window` downmixes at `fc / (1 + e) + cfo`.
- Studies:
  - `results/acquire/2026-12-11-qo100*`: per-hypothesis normalisation
    and thresholds. 0 final detections at 3.5 on 10 min of noise and
    10 min of speech; ULTRA 9/10 from Es/N0 3.3 dB.
  - `results/acquire/2026-12-12-stages` (`examples/stages_study.rs`):
    - true lines >= 150 at every profile's decoding limit;
    - false lines <= 21.8 on noise and <= 93 on speech;
    - line SFO <= 5 ppm at the operating points;
    - data-aided pilot timing: 5..30 ppm floor (data self-noise), not
      kept.
- Tests:
  - `tests/qo100_acquire.rs`, 7 profiles x CFO -280..+280 Hz x clock
    -150..+190 ppm at 14 dB: 35/35 found with CTRL, SFO error <= 0.7 ppm
    (envelope-only fit before: up to 70 ppm), CFO error <= 0.0024 Hz.
  - With 1 Hz linewidth + 0.3 Hz/s: SFO <= 2.3 ppm and CFO <= 0.35 Hz on
    the SFs found.
  - Noise/speech: no detection; no template correlated on noise.
  - `v5-dsp` unit tests for the line (every rate, CFO independence,
    noise, other rates) and the analytic signal.
  - The QO-100 link port in `tests/common` (shared by the worker tests,
    hence the `sdr-dsp` dev-dependency of `v5-worker`).
- Bench `bench/qo100.toml` (`results/bench/qo100-2026-12-12`):
  - Q1 and Q2 +-120 Hz: 158/158, file OK, latency 4.85 s (Q2: 0 CW
    before).
  - Q3 and Q4: 8/158 and 5/158, file lost.
- CPU, Ryzen, worker windows of 6.94 s:
  - idle: 19 ms per window (about 200 ms before the line step);
  - receiving HIGH8: 193 ms, of which ~130 ms is the correlation of the
    four 2000 Bd profiles (11 hypotheses x 8 parts).

  Pi 5 projection (x ~11 per 1 s hop, from the 12-profile FM figures):
  ~0.2 idle, ~2 receiving, against 0.5. `examples/stream_profile` takes
  the family as an argument.
- Open items:
  - CPU while receiving, which needs a decision (CFO hint across windows
    to narrow the grid, profile focus, longer hop).
  - Detection and CTRL under carrier phase noise (Q3/Q4: the
    non-coherent parts and the one-phase CTRL check lose SFs).
  - `frequency_shift` (`v5-dsp` cfo) is no longer used by the receiver.

## QO-100 carrier tracking, CFO hint, per-SF figures (2026-12-12)
- `v5-dsp` phase smoother:
  - phase random walk `q_value` in the process noise (Lorentzian line
    width, `2 pi lw` rad^2/s);
  - observations known modulo a period (`Observation::period`, innovation
    wrapped to half a period);
  - `mpsk_observation`: m-PSK group without references (m-th power).
- `v5-phy` window decoder:
  - carrier track before the equaliser: known-symbol groups on the
    matched-filter output, Kalman-RTS, T/2 samples derotated, then the LS
    FFE. Under 0.5 Hz/s drift the FFE was trained on a rotating carrier
    (SNR estimate 4 dB at 20 dB, only META SFs decoded);
  - CTRL payload (96 symbols, no pilot) observed blind in groups of 4
    (QPSK 4th power) while the CTRL is unknown: CTRL lost at 18..29 dB
    under a 1 Hz line before;
  - decision-aided passes iterated (at most 4, until one recovers
    nothing), with the symbols of failed codewords whose coded bits all
    have posterior |LLR| >= 4;
  - `SfResult`: `cfo_hz`, `phase_rms_rad`, `ring_mer_db`;
  - `Prior::cfo_hz`: CFO hint, centres a profile's hypothesis grid when
    within one grid step of the window's coarse CFO.
- Carrier policy: `phase_noise_hz` (FM 0, QO-100 1.0). FM path unchanged.
- Acquisition, carrier not tied to the clock: `m_det` sub-blocks for the
  timing fit (4 before): ROBUST SFs lost under 0.5 Hz/s drift (end blocks
  below the gain floor).
- Worker: last decoded CFO passed as hint; `RxEvent::Superframe` per
  demodulated SF (profile, start, SFO, CFO, SNR, phase RMS, MER per
  ring, CW ok/failed), journalled (numeric arrays now allowed).
- Tests:
  - `tests/qo100_link.rs`, TX -> QO-100 link -> sliding stateless windows,
    7 profiles: Q3-like (-280 Hz, 0.3 Hz/s, 1 Hz line, 40 dB), Q4-like
    (+ -150 ppm, 14 dB), drift 0.5 Hz/s over a 60 s burst. Every codeword
    but HIGH+ (reported: Q4 38/46). Before: Q3 0..5/37, drift HIGH 52/184.
  - CFO hint at the truth and 30 Hz away: same detections.
  - Smoother: Wiener phase, QPSK groups without references.
- Bench:
  - `bench/qo100-profiles.toml` (10 kB), `results/bench/qo100-2026-12-12-profiles`:
    file received in all 35 cases; CW loss Q3 ULTRA 2.1 %, Q4 ROBUST
    4.6 %, HIGH56 2.0 %, HIGH+ 21 %, 0 elsewhere.
  - FM S1-S4 (HIGH+), A/B on the same captures:
    `results/bench/2026-12-12-fm-base` vs `2026-12-12-fm-phase`: identical.
- Open: spec section 8 does not describe the blind CTRL phase nor the line
  width in the policy; ULTRA without CTRL can take data CW 0 for META
  (same QPSK 1/2 coding, pre-existing).

## QO-100 burst following: reduced grid, mode handed from SF to SF (2026-12-12)
- `cfo_grid_span_hz` of QO-100 5 -> 25 Hz: on the real band the coarse CFO
  is biased by +15..+21 Hz (asymmetric band edges) and nothing was
  detected at 5. Stop-gap until the coarse estimator is improved; the full
  grid is 37..51 hypotheses per profile.
- The receiver hands the mode and CFO of the last SF to the search of the
  next (`Tracker::burst` -> `Prior::burst` -> `BurstPrior`):
  - its profile alone is correlated first, on +-5 Hz around its CFO
    (`cfo_track_span_hz`: 0.5 Hz/s over 10 s), 11 hypotheses;
  - the window must confirm it: every next SF of the burst with 3/4 of its
    template inside the window is found at its place, none carries
    LAST_SF / EOT. Otherwise the full search (every profile of the rate,
    full grid) runs on the same window;
  - profiles of other symbol rates are searched as before (line test);
  - FM is untouched (no CFO grid).
- Replaces `Prior::cfo_hz`, which had no effect when the coarse CFO is
  biased by more than one grid step.
- `CorrelationBank::correlate_selected` takes a hypothesis span per
  template instead of a flag.
- On-air captures of 2026-12-12 (Ryzen, same 25 Hz grid before/after):

  | capture | duty before | duty after | windows followed |
  |---|---:|---:|---:|
  | 1797101592 (HIGH8) | 0.52 | 0.22 | 27/45 |
  | 1797103062 (HIGH) | 0.75 | 0.29 | 62/79 |
  | 1797104259 (ROBUST) | 0.14 | 0.11 | 38/61 |

  2000 Bd window: 600..720 ms -> ~140 ms once followed. Codewords over the
  7 captures: 259 -> 263 (one capture 26 -> 25).
- Tests: burst prior true / wrong CFO / wrong mode / wrong position
  (`qo100_acquire`); mode change between bursts and after an interrupted
  burst, through the engine (`v5-worker/tests/qo100_stream.rs`).
- Open: spec section 8 does not describe the reduced search; the first
  windows of a burst still cost the full grid (coarse CFO bias); while a
  burst is followed, another station on the same symbol rate is not
  searched; Pi 5 target (0.5) not met by projection (x ~11).

## Audio-seam diagnostic (2026-12-12)
- `v5-phy/examples/pilot_error_fold`: error of the known symbols of a
  QO-100 capture folded over an audio block period (10 ms by default).
- On air, HIGH8, TX -3 dBFS, VAC + SDR Console:
  - capture 1797101592: 13..42 % of the pilots destroyed in 1.5 ms of
    every 10 ms, none elsewhere; SNR 10..11 dB (mean), codewords lost in
    5 of 7 superframes;
  - capture 1797108779, after restarting SDR Console: no 10 ms pattern,
    SNR 17..19 dB, 13 of 14 superframes complete, one isolated defect at
    46.5 s (2 codewords). TX audio code and level unchanged.
- `v5-modem tx` to a virtual cable without SDR Console: played and
  recorded samples identical, except the last 21 ms of the burst, cut
  when the stream is closed (open).

## QO-100 end of burst, end of playback (2026-12-12)
- `v5-phy` acquisition: once the followed burst signals its end (LAST_SF or
  EOT), the profiles of its symbol rate are selected by the rate line of
  what follows that end only (`BurstPrior::ended`). Before, the line of the
  burst itself started the full search as long as it was in the window.
- A predicted start selects its profile only while it lies in the window,
  and the tracker predicts nothing past the last SF of a burst: the phantom
  SF kept one profile on the full grid for 30 s after each burst.
- On the ten on-air captures: same files, processing time down by up to
  half (1797108779: 23.2 -> 19.4 s; 1797102993: 19.7 -> 9.7 s).
- `io-audio` cpal sink: the playback is done once 150 ms of silence has
  followed the last sample into the device buffer. The stream was closed as
  soon as the last sample was written, which cut the end of the burst
  (21 ms measured on a virtual cable). The PTT is held that much longer.

## Spec: QO-100 receiver, searching and following (2026-12-12)
- `docs/V5_FRAME_SPEC.md` section 8 (on request, CPU load): the receiver
  searches or follows a burst.
  - Searching: the last CFO is tried before the coarse CFO; the first CTRL
    that decodes locks the profile.
  - Following: one analysis per superframe at its predicted place, narrow
    grid around the last fine CFO, no other profile searched, at most two
    further attempts when it does not decode.
  - Back to the search at LAST_SF / EOT, or after two superframes missed in
    a row, from the end of the last superframe found.

## QO-100: a burst followed superframe by superframe (2026-12-12)
- `v5-phy` `rx::track`, `Acquirer::locate` / `WindowDecoder::decode_at`: one
  superframe at its predicted place. The known symbols are correlated on
  the matched-filter output over +-150 ms and a few Hz; no template bank.
  Same threshold statistics, timing, fine CFO and CTRL check as the search.
- `v5-worker` `follow`: the first CTRL decoded, also of a superframe cut by
  the window end, stops the windows. Each superframe is then analysed once,
  0.1 s after its predicted end. Up to two further attempts on the missing
  codewords: coarse CFO and full grid for that mode; then, after the next
  superframe, estimates from the neighbours. Two superframes missed in a
  row: the search resumes from the last one received (audio still in the
  ring). After LAST_SF / EOT the windows hold only what follows.
- Search: the CFO of the last superframe is tried before the coarse CFO.
- Policy data: `cfo_drift_hz_per_s`, `cfo_track_max_hz`, `track_reach_s`,
  `lost_sfs`, `retry_max`. Removed: `BurstPrior`, `Acquirer::follows` and
  the per-window following.
- FM: unchanged (fingerprint test).
- Twelve on-air captures, Ryzen (`results/window/2026-12-12-follow`):
  - processing time 131 -> 38 s for 689 s of audio (duty 0.19 -> 0.055);
  - codewords 671 -> 680, no capture lower, same files; the further
    attempts recovered 3 + 7 codewords.
- Bench `qo100-profiles` (`results/bench/qo100-2026-12-12-follow`), against
  the run of the same day: 34 of 35 cases equal or better; HIGH+ at Q4
  43/62 codewords instead of 49, file lost. Over 24 noise draws of HIGH+ at
  14..16 dB, code before / after on the same audio: 1381 / 1382 codewords,
  24 / 24 files: that case is at the limit of the mode, not a trend.
- Open: the first windows of a burst (full grid, every mode of the symbol
  rate) still take 0.7..1.7 s each on the Ryzen and are more than half of
  the processing time left; not measured on a Raspberry Pi 5.

## QO-100 search: known symbols correlated at the symbol rate (2026-12-13)
- `v5-dsp` `acquisition::rate_line`: `WindowSpectrum::baseband` (matched-
  filter output of a band at >= 4 samples per symbol, split out of
  `rate_line`); `RateLine::clock_s`, the clock phase read from the line
  (symbol centre within 3 % of a symbol, test at 3 dB and +-150 ppm).
- `v5-dsp` `acquisition::known_symbols` (new): `KnownCorrelator`, the
  correlation of a symbol-rate stream against sparse known symbols over
  every lag and every carrier offset of a grid: partial sums over groups
  short enough for the largest offset (0.25 cycle), then one small
  zero-padded FFT per part (step <= 0.52 / T_part, same <= 1 dB rule as the
  bank). A template costs its known symbols (464 in HIGH), not its length.
- `v5-phy` `rx::acquire`, carrier not tied to the clock (QO-100), step 2:
  the template bank on the raw 48 kHz window (88..3000 inverse FFTs of
  131k points) is replaced by the known symbols read on the symbol grid of
  the rate line (one point per symbol, clock phase and SFO of the line),
  per rate and centre once, shared by the profiles of that rate. Each
  candidate is then timed on the matched-filter output (+-half a symbol,
  1/16 steps): on the SSB channel the line phase is off by up to a sixth
  of a symbol. With the candidate that close and the SFO known, the
  sub-block timing searches +-1 symbol instead of the whole SFO range: a
  weak block of ROBUST at 14 dB locked on a sidelobe 72 samples away
  (`qo100_link` Q4). FM: template bank unchanged.
- Twelve on-air captures, Ryzen, every profile searched: longest analysis
  1201 -> 186 ms, processing time 31.0 -> 16.7 s for 690 s of audio (duty
  0.045 -> 0.024), same 6 files, codewords 680 -> 675: capture 9 (test3,
  audio-seam defects, no file either way) -5 on one HIGH+ SF decoded at
  15 dB, same SFs found; capture 3 -1, capture 1 +1.
- Bench `qo100-profiles` (`results/bench/qo100-2026-12-13-symrate`), fast
  pacing, against `qo100-2026-12-12-follow`: 34 cases identical, HIGH+ Q4
  48 codewords instead of 43 (file still lost); 34/35 files.
- `stream_profile` example: optional comma list of profiles (as the
  station's RX profiles). Single profile measured on the captures before
  this change: duty 0.029, longest 344 ms, 670 codewords; a wrong profile
  of the same rate costs 5..7 times all profiles (the line is there, the
  search never locks).
- Spec section 8 step 2 still describes the template correlation; the code
  evaluates the same correlation on the symbol grid. Not edited (rule 10).

## QO-100 profiles: HIGH4, TURBO4, TURBO8, TURBO, TURBO+; HIGH56 removed (2026-12-13)
- On-air check of test6 (symbol-rate search): OK on every mode tried.
- Spec section 2.2 (user request): QPSK 3/4 at 2000 Bd (HIGH4, index 7),
  and at 2400 Bd, beta 0.15, centre 1500 Hz: TURBO4 (QPSK), TURBO8 (8PSK),
  TURBO (16APSK), TURBO+ (32APSK), all 3/4, indices 8-11. HIGH56 removed
  (5/6 too fragile on air); index 5 stays unassigned. Section 1: the
  2400 Bd band (120-2880 Hz) assumes a 3.8 kHz SDR receiver. Section 9:
  CPU target while receiving TURBO+.
- `v5-phy`: `ChannelFamily::profile(index)` looks the index up instead of
  using it as a table position (the QO-100 table has a gap).
- Tests: `Qo100Link` has the station's RX bandwidth (`rx_bw_hz`): 2.7 kHz
  up to 2000 Bd, 3.8 kHz above, 3.8 kHz for the noise / speech false
  alarm cases. With the 2.7 kHz receiver the 2400 Bd profiles were not
  found from CFO +150 Hz: the band's top edge is cut, the coarse CFO is
  biased by -30 Hz (+150) to -90 Hz (+280), outside the 25 Hz grid.
- Results (cargo test): every new profile found over the CFO range
  (-280..+280 Hz, +-190 ppm) and with phase noise and drift; Q3 and the
  60 s drift link: every codeword. Q4 at 14 dB: HIGH4 19/19, TURBO4 22/22,
  TURBO8 34/34, TURBO 46/46, TURBO+ 22/55: TURBO+ is reported only, as
  HIGH+ (32APSK below its decoding limit).
- Bench `qo100-profiles.toml`: the new list of profiles. Its cases still
  use the 2.7 kHz RX filter (`sim.rx-bw-hz` is per case, not per
  profile); not run.

## QO-100 CPU with 11 profiles, forced profile, Pi 5 projection (2026-12-13)
- `stream_profile` prints the profiles of the superframes decoded and the
  median analysis time.
- Ryzen, 12 on-air captures (690 s): 11 profiles duty 0.027, longest
  187 ms, 6 files, 675 codewords; the capture's own profile only (forced
  by the operator) duty 0.020, longest 191 ms, 6 files, 670 codewords.
  180 s of noise: 0.027 vs 0.015 (median 26.4 vs 14.3 ms per 1 s hop).
- On air, test7 journal (15 min, 11 profiles): duty 0.030, idle median
  44 ms per hop (other stations on the segment trigger searches), longest
  198 ms.
- Pi 5 projection (x ~11, from the FM journals): 11 profiles 0.33 for the
  session, 0.48 idle on air (the worst case, at the 0.5 target), forced
  profile ~0.27 idle on air (derived from the noise ratio), 0.22
  receiving. The longest analysis (~2.2 s on the Pi 5) is one superframe
  decode, the same with a forced profile; the 10 s ring absorbs it. Not
  measured on a Pi 5.

## Version 5.3.0 (2026-12-13)
- `v5-modem-gui` and `v5-modem` CLI at 5.3.0: QO-100 channel family
  (station setting FM / QO-100) with 11 profiles (spec section 2.2):
  carrier offset search, symbol-rate line, burst followed superframe by
  superframe, carrier tracking. Validated on air (test1-test7, HB9TOB).
  FM waveform and FM acquisition unchanged (fingerprint tests): FM is
  interoperable with 5.2.0 both ways. The QO-100 test builds (test1-test7)
  used earlier QO-100 tables; only 5.3.0 matches the spec.

## Pluto TX as in NewModem (2026-12-13)
- TX on an SDR again: `TxOutput` carries the resolved `SampleSink`;
  the GUI resolves the TX device as NewModem did (`resolve_tx_sink`: a
  composite SDR name opens the device and takes its `tx_sink()`, any other
  name is a sound card). File TX, TX more and the sounder probe use it; the
  Pluto plays FM or, in SSB-USB demod mode, the QO-100 SSB uplink.
- GUI commands `start_tune` / `stop_tune` / `set_tune_power` (Pluto CW
  tune carrier, 30 s max, power ridden live) and `set_tx_power` (AD9361
  TX gain written live during a TX).
- GUI front, back to NewModem: Radio tab derived TX frequency (sky RX +
  TX shift, QO-100 preset sets the -8089.5 MHz shift), TX shift field in
  the SDR popover, Pluto TX power slider (live) and CW Tune button;
  Settings TX device SDR panel (attenuation, deviation, CTCSS, extras).
  `radio.js` and `lib/sdr.js` are the NewModem files with the two V5
  edits kept (frequency entry tunes on `change`, `stopCapture("radio")`).
- Test `estimate_rejects_unknown_profiles`: an unknown name in every
  family ("TURBO" is a QO-100 profile since 5.3.0, the test failed on a
  QO-100 station).
- Radio tab: canvases get `contain: size`. The render loop sets each
  bitmap to clientSize x devicePixelRatio; at a display scaling above
  100 % (laptop at 150 %) the bitmap height fed back into the content-sized
  top strip and grew it every frame, pushing the spectrum off screen and
  freezing the GUI. NewModem has the same loop (fine at 100 %).
- Radio tab: audio spectrum and FM excursion / SSB zoom panels removed
  (operator request: at 150 % scaling they kept growing; `contain: size`
  did not stop it in WebView2, so it is dropped). The beacon-calibration
  button moves into the monitoring card. The S-meter canvas gets
  `height: 0` + flex-grow so its bitmap never sets the top-strip height.
- Radio tab: audio spectrum back (alone in the right card, `height: 0` +
  flex-grow like the S-meter). Confirmed on air: with the panels removed
  the tab no longer grows at 150 % scaling.
- Radio tab: FM excursion / SSB zoom panel back as in NewModem, its
  canvas with `height: 0` + flex-grow like the S-meter and the audio
  spectrum.
- Settings: the TX device list offers the SDRs whose backend can transmit
  (Pluto), as in NewModem; it listed sound cards only.
- Pluto RX: 32768-sample refills (57 ms) and 8 kernel buffers (~455 ms
  of slack, was ~4 x 14 ms). On air, full-duplex Pluto TX over ethernet:
  every other HIGH8 superframe damaged by sample slips with no level
  gap, the signature of silent RX DMA overflow.
- Pluto RX: a reader thread does nothing but READBUF and hands the raw
  blocks to the capture thread (conversion, Radio-tab FFT, DSP chain), so
  the DMA is drained at the network pace whatever the processing costs.
  The tick line reports the blocks waiting for the DSP.
- Pluto TX: 1024-sample audio chunks (21 ms, 49 KB per WRITEBUF, was
  85 ms / 196 KB) and 16 kernel buffers: the same ~340 ms queued ahead of
  the DAC, but an RX READBUF no longer waits behind a 196 KB write.
- Pluto TX (FM and SSB): the PA stays keyed until the burst has left the
  DAC. WRITEBUF returns when the Pluto accepts a block, with up to ~2 s
  still queued (iiod + kernel) over ethernet; the burst was un-keyed then,
  so the last 4 codewords of every HIGH8 burst never went out. Silence
  (zeros in SSB, the unmodulated carrier in FM) is fed until first push +
  data duration + 300 ms; `pos` reaches the end only then. An operator
  stop still cuts at once.

## Radio tab: restart, TX from the Radio tab, TX power limit (2026-12-13)

- Restart on the frequency left, LO kept: the Radio tab saves the hardware
  LO it reports (`backend_extras.rx_lo_hz`); a capture reopens on that LO
  and tunes the saved channel (`rx_freq_hz`) digitally, so the QO-100
  beacon stays at the spectrum centre. It reopened with the LO on the
  channel. The QO-100 preset recentres the LO on the BPSK beacon.
- TX power limit: Settings, SDR TX panel, "Puissance TX max" (dB below
  the Pluto full output, default -20 dB, `backend_extras.tx_power_max_db`).
  The Pluto backend never opens a TX with less attenuation than its
  opposite (`min_tx_attenuation_db`); the tune carrier and the live power
  command clamp to it too, and the Radio-tab slider stops there. The slider
  label now reads power below full output (-30 dB).
- Radio tab: ▼/▲ buttons beside the TX power slider, 1 dB per press,
  applied live (Tune or TX in progress) and saved; ▲ stops at the limit.
- On-air indicator: while anything transmits (TX burst, Pluto Tune,
  sounder probe) the top bar turns red with a pulsing "● TX Pluto" chip
  ("● TX" for a sound card), seen from every tab (`lib/onair.js`, bus
  event `onair`).
- Radio tab: TX / TX more / Stop of the TX tab, mirrored (state, label,
  duration) through the bus (`tx:buttons`, `tx:start`, `tx:more`,
  `tx:stop`), to watch the QO-100 downlink while transmitting. Stop there
  also ends a Tune.

## QO-100 RX audio shift and wide SDR SSB filter (2026-12-13)

- v5-phy: the station RX audio shift of spec section 1 is implemented
  (`Acquirer::with_audio_shift`, `WindowDecoder::with_audio_shift`): the
  coarse CFO is searched +-300 Hz around the profile centre plus the
  shift; carrier offsets (detections, priors, `SfResult::cfo_hz`) count
  from the profile centre, shift included. Ignored by a family that
  searches no CFO (FM). Test link `Qo100Link::rx_shift_hz`; new test Q5 =
  Q3 through an SDR shifted by 1300 Hz with a 5.5 kHz filter: every
  codeword of the 11 profiles, CFO error <= 0.6 Hz.
- v5-worker: `RxConfig::audio_shift_hz` (station data, 0 for a
  transceiver's audio) reaches the window decoder; the `Superframe` event
  reports the CFO proper, the shift taken out. Test: HIGH8 at -280 Hz
  through an SDR shifted by 1300 Hz, 5.5 kHz filter, followed to the end,
  every superframe within 10 Hz of -280. CLI: `rx --rx-audio-shift-hz`.
- SDR SSB receiver: `SdrConfig::rx_audio_shift_hz` (default 0). The SSB
  chain's NCO sits that much below the tuned carrier ("RX LO tuned
  lower"), so a signal f above the dial comes out at audio f + shift; the
  displayed frequency and the TX tuning are unchanged. Plumbed through
  Pluto, RTL-SDR and SDRplay and the Radio-tab runtime (kept across live
  SSB rebuilds). SSB filter presets 2200 / 2400 / 2700 / 3600 / 5500 Hz,
  at most 6000 (`SSB_BANDWIDTH_MAX_HZ`, clamped). The Pluto SSB TX filter
  followed the RX bandwidth: now capped at 2700 Hz
  (`TX_SSB_BANDWIDTH_MAX_HZ`) so a wide receiver never widens the uplink.
  Tests: a USB tone 1500 Hz above the carrier lands at 2800 Hz with a
  1300 Hz shift, a tone 300 Hz below it at 1000 Hz; a 5 kHz tone passes
  5.5 kHz, not 2.7 kHz.
- GUI Radio tab (SSB): "Décal. RX" field (Hz, persisted in the backend
  config, a change restarts the RX), filter presets 3.6 / 5.5 kHz, zoom
  passband drawn shifted. The RX worker gets the shift of an SDR in SSB
  (0 for a sound card) and the journal's `rx_source` records shift and
  filter. A French warning (⚠, `rx_plan_warnings`) when centre + shift
  +- (Rs (1 + beta) / 2 + CFO search) of a searched profile leaves the
  300 Hz .. filter passband, or when a shift is set outside QO-100. The
  QO-100 button sets shift 1300 Hz, filter 5.5 kHz.
- Bench: `sim.rx-shift-hz` reaches the V5 receiver as station data
  (`RxInput::rx_audio_shift_hz`, `Case::rx_shift_hz`); scenario Q5 = Q3
  with rx-shift-hz 1300 and rx-bw-hz 5500 in bench/qo100.toml and
  bench/qo100-profiles.toml.

## GUI start-up diagnostics and crash handling (2026-12-14)

Operators report that a freshly installed version closes without a word
on its first launches. To see where:

- `app_log` (GUI): local log `newmodem.log` next to the received files
  (`Downloads/newmodem-v5`, or `<exe>/data/rx` when portable), rotated to
  `newmodem.log.1` past 2 MiB. One unbuffered line per event (UTC time,
  thread, tag), so the last line survives a process that dies. It names
  devices, ports and paths and is never published (the modem journal
  stays the publishable record). `step()` logs an action before and after
  with its duration: a launch that dies inside it leaves only the first
  line.
- Logged: process start (version, commit, exe, args, portable), each
  start-up stage (overlay seed, Tauri build, setup, settings, PTT open,
  journal), audio input/output and SDR enumeration with the device
  lists, SDR library loads, serial port enumeration, the PTT port open,
  every sound-card and SDR open (RX, TX, sounder), window close and exit;
  and from the frontend each init step and every uncaught JS error.
- Fatal errors: a panic (release aborts) logs message, location and
  backtrace and shows a Windows error dialog with the log path; a native
  exception (access violation in a driver or vendor DLL) does the same
  with its code and module (`SetUnhandledExceptionFilter`); a Tauri/WebView
  build failure is a dialog instead of a bare `expect`. `panic.log` is
  folded into `newmodem.log`. Linux: stderr and the log only.
- Frontend: uncaught errors and rejections show a red banner (French
  text, log path) instead of a silently half-built window.
- Crash marker `running.marker` in the application's local data: written
  at start, removed on an orderly exit. Found at start-up, the previous
  launch crashed or was killed: RX does not auto-start and the settings
  tab opens with a status message (`startup_status` command).
- Checked on Windows: a killed launch is detected by the next one (RX
  not started, settings open), a window close removes the marker.

## Version 5.3.1 (2026-12-14)
- `v5-modem-gui` and `v5-modem` CLI at 5.3.1. Since 5.3.0: TX on a Pluto
  SDR again (Radio-tab TX panel, tune carrier, live TX power, default
  -20 dB, 1 dB arrows), Pluto RX/TX buffering fixes, SDR reopened on the
  LO left, QO-100 RX audio shift and SSB filter up to 6 kHz, start-up
  diagnostics (`newmodem.log`, fatal-error dialog, no RX auto-start after
  a crashed launch). Waveforms unchanged: interoperable with 5.3.0.

## Fix: Radio-tab TX power arrows not saved (2026-12-14)
- The ▼/▲ TX power arrows (and the level Auto button) share the
  `.radio-step` class of the frequency step buttons, so they also got the
  frequency-step handler: `tuneRadioTo(f + Number(undefined))` set
  `rx_freq_hz` / `tx_freq_hz` of the Pluto config to NaN. NaN is sent as
  null, `save_settings` rejects it (u64), and every later save of the
  session failed silently: power, frequency, everything since was lost at
  the next start (on 2026-12-13 the last write was at 22:48, the session
  ran to 23:00). The step handler now binds only `.radio-step[data-step]`,
  `tuneRadioTo` ignores a non-finite frequency, and a failed settings save
  goes to `newmodem.log`.

## Version 5.3.2 (2026-12-14)
- `v5-modem-gui` and `v5-modem` CLI at 5.3.2: Radio-tab TX power arrows
  (and level Auto button) no longer break every later settings save.
  Waveforms unchanged: interoperable with 5.3.x.

## TX default repair rate 10 % (2026-12-14)
- `REPAIR_PCT_DEFAULT` goes from 30 % to 10 % (CLI `--repair-pct`, link
  default, GUI settings, TX-tab field and its fallback). On-air sessions
  of 2026-12-06/07 showed 30 % wasted a quarter of the burst at the usual
  SNR; 10 % sufficed. Saved settings keep their value.
- The RaptorQ loss tests in `raptorq_codec` keep an explicit 30 % margin
  (`TEST_REPAIR_PCT`): they test recovery, not the default.

## SDR config per channel family (2026-12-14)
- Each SDR backend keeps one config per channel family
  (`BackendSettings.configs`, keyed `fm` / `qo100`): frequencies,
  demodulator, filters, RX audio shift, LNB / uplink shift and TX power
  are remembered separately for FM and QO-100. `sdr_config_for` and the
  GUI's `ensureBackendConfig` return the config of the station's family;
  the demodulator follows the family (NBFM / SSB USB).
- A family's first config is its default: FM as before; QO-100 on the
  middle beacon, LNB 9750 MHz, shift -8089.5 MHz, SSB 5.5 kHz, RX audio
  shift 1300 Hz, Pluto RF filter 540 kHz.
- A settings file with the single `config` of each backend is moved to the
  station's current family on load.
- Changing the family re-renders the SDR panels and the Radio tab from the
  new family's config.

## Radio tab follows the channel family (2026-12-14)
- The demodulator is no longer a choice: NBFM in the FM family, SSB USB in
  QO-100 (the "Mode" select and the `set_demod_mode` command are removed).
- FM shows the 2 m / 70 cm / 23 cm presets and the deviation; QO-100 shows
  the SSB filter, the RX audio shift and the band-plan overlay (always on
  in QO-100). The "QO-100" button is removed: its setup is the QO-100
  family's default SDR config.

## QO-100: TX only in the digimodes and mixed segments (2026-12-14)
- New `qo100_band` module (GUI backend): the AMSAT-DL NB band plan of
  December 2020, with the broadcast / emergency frequencies (10489.850-.865)
  and the multimedia HSmodem beacon (10489.990-.995) taken out of the mixed
  segment. A QO-100 TX is allowed only when its whole channel (dial to
  dial + 3 kHz, USB) lies in digimodes 10489.580-.650 or mixed
  10489.865-.990: never near a beacon, on the HSmodem beacon, on
  broadcast / emergency, or in the SSB (voice) segments.
- Checked by the backend before any QO-100 transmission (`resolve_tx_sink`:
  TX, TX more, sounder; `start_tune`). The downlink frequency is the uplink
  of an SDR TX minus the shift, else the dial of an SDR RX; with sound
  cards only it is unknown and not checked.
- The Radio tab asks `qo100_tx_refusal` at each dial change: the reason is
  shown under the TX frequency, TX / TX more / Tune are disabled with it as
  tooltip (TX tab too). The band-plan overlay draws the backend's plan
  (`qo100_band_plan`), open segments in green.

## Version 5.4.0 (2026-12-14)
- `v5-modem-gui` and `v5-modem` CLI at 5.4.0. Since 5.3.2: SDR config per
  channel family (FM and QO-100 remembered separately), Radio tab driven by
  the family (NBFM / SSB USB forced, QO-100 button and demod select gone),
  QO-100 TX only in the digimodes and mixed segments of the AMSAT-DL band
  plan, default RaptorQ repair 10 %. Waveforms unchanged: interoperable
  with 5.3.x.

## QO-100: TURBO++ profile (2026-12-15)
- QO-100 profile index 12, TURBO++ (64APSK
  3/4, 2400 Bd, sps 20, beta 0.15, pilots 16/2 like the FM 64APSK
  profiles, centre 1500 Hz, band 120-2880 Hz like the other TURBO
  profiles). Geometry L_CW 432, N 21, L_SF 9200; 216 bytes per codeword.
  Spec section 2.2 gets the row. First on-air test: decodes at 16.7 dB.
  On main, not released yet.

## Session continued in another profile of the same LDPC rate (2026-12-17)
- Spec section 6: the session_id is mixed with T = k_bytes (the RaptorQ
  symbol size: 144 B at LDPC 1/2, 216 B at 3/4, 240 B at 5/6) instead of
  the profile index. Profiles of the same T carry the same bytes at the
  same ESI, so a "more" burst may use another profile of the same rate
  (e.g. HIGH+ then HIGH8) and its codewords add up at the RX. Different T
  stay different sessions.
- `v5-framing::compute_session_id(content, t_bytes)` hashes T instead of
  the profile index; `v5-link` passes `k_bytes`. Test: HIGH+ and HIGH8
  give the same session_id and the same packet at the same ESI, NORMAL
  another CTRL tag. Interoperable with 5.4.x: the RX never recomputes the
  session_id, so the initial burst and its "more" bursts from one TX merge
  at any RX, 5.4.x or newer, in both directions. Only a file sent under
  both versions gets two sessions: started by a 5.4.x TX and continued
  after the update (the new TX restarts at ESI 0 under the new id), or
  sent by two stations of different versions (relay). Each burst still
  decodes on its own.
- Session store: a DATA codeword whose length is not the AppHeader's T is
  ignored (and those collected by tag before META are dropped once META
  gives T), so a 16-bit tag shared by two sessions never feeds RaptorQ
  symbols of the wrong size.
- Worker test `more_burst_in_another_profile_of_the_same_rate`: HIGH+ burst
  of one superframe (< K), then a HIGH8 "more" burst (< K) continuing its
  ESIs, through the NBFM channel at 25 dB / +40 ppm: one session, the file
  decodes from the union only.
- GUI, TX more: `list_modem_profiles` gives `k_bytes`. Changing the TX
  profile no longer forgets the last transmission: TX more stays enabled
  in any profile of the same codeword size (the session and its ESIs
  continue) and greys out in a profile of another size, with a tooltip
  (`tx.more_incompatible`, fr + en) naming the profile and block size of
  the last transmission; it is enabled again when a compatible profile is
  selected. A plain TX in an incompatible profile starts its own session.
  A channel-family change forgets the last transmission.
- GUI, RX profiles: the default set (empty list in the settings) is every
  profile but LDPC 5/6 (FM HIGH56, HIGH+56), which the operator may still
  check by hand (`rx_session::default_rx`, `default_rx` in
  `list_modem_profiles`). Existing "all" settings move to the new default.
- GUI, TX profile selector: offers only the profiles searched in
  reception, refreshed when the checkboxes change; a saved or archived
  profile no longer offered falls back to the first offered one. Hint
  `settings.rx_profiles_hint` updated in fr + en.

## 2026-12-17: connected mode, draft specification (branch feat/winlink-tnc)

- `docs/V5_CONNECTED_SPEC.md`: acknowledged half-duplex link over FM for a
  Winlink host. Short QPSK 1/2 frames (36 and 144 bytes), superframe bursts
  without META and with a last superframe of variable length, LDPC 3/4
  profiles only, profile and level chosen by the receiver. Draft under
  review, no code yet.
- `study/session_time.py`: airtime model of a transfer and of a whole
  session, against VARA FM Narrow. It checks its profile geometry against
  the net rates of the frame specification.
- The model changed the burst rule: 1 to 3 codewords left over join the last
  full superframe. Filling them up to a superframe of 4 cost 1.8 s on a 1 kB
  message in HIGH4.
- CLAUDE.md rules 3 and 11 and ARCHITECTURE.md place the planned crates
  `v5-arq`, `v5-host` and `apps/tnc`.

## 2026-12-17: connected mode, short frames (branch feat/winlink-tnc)

- `v5-dsp::ldpc`: encoder and decoder take the 802.16e expansion factor
  (`with_expansion`); N = 2304 is unchanged, N = 576 is new. Measured loss
  of N = 576 against N = 2304, QPSK 1/2, AWGN: 0.5 dB at 1 % frame errors.
- `v5-phy::rx::symbols`: front end, equaliser, phase tracking and codeword
  decode of one located frame, moved out of `rx::window` so that the short
  frames use the same code. `ffe_taps`, `StageTimes`, `LlrStats` and the
  equaliser constants moved with it. Decoded output bit identical on the 15
  FM and 6 QO-100 profiles checked.
- `v5-phy::short` and `rx::short`: S and L frames of V5_CONNECTED section 4,
  transmitter and sliding receiver (`ShortDecoder`). The physical layer
  carries raw bytes; the CRC and the frame types come with the ARQ.
- Tests `tests/short.rs`: repeater channel, +-200 ppm, noise, speech,
  silence, cut frame.
- Example `short_study`, report `results/short/2026-12-17/report.md`, NBFM
  simulator, 0 to 10 dB. S1 and S11: 99 to 100 %, like ROBUST. S4: equal
  from 2 dB; at 0 dB 88 % (S) and 70 % (L) where ROBUST gives 100 %. Echo
  (S10, S12): both lose frames in the fades below 10 dB, the short frames up
  to 18 points under or over ROBUST (20 to 80 frames per point); 100 % at
  10 dB.
- 15 min of noise and 15 min of speech: no codeword decoded. Speech gives
  about one false candidate per second, each costing a decode attempt.
- On the PC: about 0.5 ms per 50 ms hop and per frame kind; 3 ms (S) and
  12 ms (L) to decode a frame. Not measured on a Raspberry Pi.

## 2026-12-17: FM profiles HIGH4, TURBO4, INSANE4 (branch feat/winlink-tnc)

- FM profile indices 15 to 17: QPSK 3/4 at 2000, 2400 and 2666.67 Bd, pilots
  32/2, beta 0.20, centre of their family. Geometry L_CW 1224, N 6 / 7 / 8,
  216 bytes per codeword. Frame specification section 2 and appendix A,
  README tables.
- Like every FM profile they are searched by default in broadcast reception.
  TX and acquisition fingerprints of the 15 earlier profiles unchanged with
  the three new ones in the bank.

## 2026-12-17: connected mode, superframe burst (branch feat/winlink-tnc)

- `v5-phy::ctrl`: `CtrlPayload.format` tells the broadcast superframes
  (fmt_version 5) from the connected ones (fmt_version 6, number of
  codewords in the reserved byte). Each receiver rejects the superframes of
  the other.
- `v5-phy::connected`: `BurstPlan`, the geometry of a burst (superframes of N
  codewords, the last one with what is left, fewer than N_MIN joining the
  last full one), and the transmitter `[LEAD-IN][S][GAP][burst]`.
- `v5-phy::rx::connected`: `BurstDecoder`. The S frame gives the plan and the
  place of the first superframe, each superframe predicts the next one. The
  CTRL of every superframe is known from the plan, so its 96 payload symbols
  train the equaliser from the first pass. Same decoder and acquisition code
  as broadcast, with the template cut to the superframe.
- Tests `tests/connected.rs`: the 13 transfer profiles with a last superframe
  of 4 codewords at -105 and +200 ppm, HIGH4 superframes of 4 to 9 codewords
  through 2 hops, decoding as soon as a superframe is complete, broadcast and
  connected superframes ignored by the other receiver.

## 2026-12-17: connected mode, objects (branch feat/winlink-tnc)

- `v5-link::object`: RaptorQ packets of a connected object (T = 216, no
  envelope, no AppHeader) and `ObjectReceiver`, which collects them from any
  burst in any profile, says how many are missing and checks size and CRC-32
  before it hands the object over. A wrong CRC drops every packet.
- Test `tests/object.rs`: a 5000-byte object loses part of its HIGH+ burst to
  a dropout and is completed by a HIGH4 burst of the missing packets plus two,
  through 2 hops at -105 ppm.

## 2026-12-17: LDPC encoder tables built ten times faster

- `v5-dsp::ldpc::encoder`: the Gaussian elimination works on 64-bit words.
  Same tables, same codewords (TX fingerprints unchanged). The decoder of a
  connected superframe size takes 9 to 30 ms to build instead of 130 to 150
  (PC); it is built while the burst is being received.

## 2026-12-17: connected mode, burst study (branch feat/winlink-tnc)

- `examples/connected_study.rs`: thresholds of the transfer profiles, loss
  against the superframe size, processing time, through the bench channel.
- First run in `results/connected/2026-12-17`. Its channel (`hb9mm` preset,
  -22 dB at 3000 Hz per hop) is far narrower than the measured repeater
  (-6 dB end to end): thresholds not usable, N_MIN = 4 stays provisional.
  To be run again once the simulator is redone from a new measurement session.
- Processing time (PC, one thread): a full superframe decodes in 22 to 32 ms,
  under 1 % of real time. Raspberry Pi not measured.

## 2026-12-17: lock on the QO-100 BPSK beacon (branch feat/beacon-lock)

- `sdr-dsp::beacon`: measurement of the middle QO-100 beacon (400 Bd
  Manchester BPSK) on raw I/Q. `BeaconFinder` searches +-200 kHz in a 0.9 s
  block: spectrum shape (two balanced lobes, dip at the carrier, quiet
  guard band), then the squared line at twice the carrier over its median.
  `beacon_ddc` + `SquaredLine` measure the residual in a 4.8 kHz baseband
  for tracking. Tests: within 2 Hz at 45 and 38 dBHz, 10 Hz/s drift, DC
  spike on the beacon, no detection on noise, carrier, CW, BPSK, QPSK.
- `sdr-radio`, every SDR backend: RIT (`SetRit`) added to the channel NCO
  and to a second NCO placed on the beacon (`SetBeaconTap`), phase
  continuous, kept across a chain rebuild and an LO change. The dial leaves
  it out and the RF spectrum is labelled LO - RIT, so signals read (and
  click-tune) at the corrected frequency.
- `v5-worker-base::beacon`: the lock logic, counted in samples. Search of
  at most 30 s: two agreeing blocks (~1.9 s) set the RIT at once up to
  5 kHz, else correct the LNB LO and ask for an RX restart; nothing found
  keeps the last session's values. Tracking: second-order filter (10 s),
  the RIT follows the LNB slope and catches the remaining error up at
  0.2 Hz/s under a burst (5 Hz/s idle), never a jump; measured residual
  drift under 0.25 Hz/s at 0..2 Hz/s of LNB drift (the decoder follows
  0.5 Hz/s). RIT past 20 kHz: moved to the LNB LO once the station neither
  receives a burst nor transmits. Beacon lost: RIT held, search +-5 kHz.
- `v5-worker-base::radio`: the session runs the lock in its own thread and
  carries out its actions (`BeaconSetup`). The receiver LO follows the LNB
  LO so that the beacon keeps its place in the capture: on it, or 75 kHz
  under the LO for tuners that cannot receive on DC. `RadioTuner::pin_lo`
  keeps that LO for every channel. Events `radio_beacon` (state, RIT,
  quality) and `radio_lnb_corrected` (settings to keep); commands
  `CalibrateBeacon` (ignored while locked) and `SetLnb`.
- GUI backend: in QO-100 behind an LNB, the RX opens with the LO placed on
  the beacon for the saved LNB LO (RTL-SDR and SDRplay: 75 kHz over it),
  starts from the saved RIT (`rx_rit_hz`) and runs the lock. The station is
  busy while a file, a probe or a tune carrier is on the air, or a burst is
  received (`BurstWatch`, from the RX worker's events). Tauri commands
  `calibrate_beacon` and `set_lnb_lo`.
- Test `v5-worker/tests/qo100_beacon.rs`: transponder I/Q (beacon 45 dBHz,
  burst, noise) with a 2 kHz LNB error through the runtime, the SSB chain
  and the RX engine, the lock closing the loop. HIGH (14 dB) and TURBO++
  64APSK (22 dB), at 0 and 0.3 Hz/s of LNB drift: as many codewords
  following the beacon as with the RIT held. HIGH at 4 Hz/s decodes.
- GUI, Radio tab: state line of the beacon lock under the spectrum zoom
  (searching, locked + RIT, lost, not found). A correction of the LNB LO is
  saved with the receiver frequencies, and restarts the RX when it comes
  from the search (two in a row at most); the RIT is saved at the lock,
  then every 10 s when it moved. "Caler sur balise" hands the tuned point
  to the lock and is greyed while locked. An LNB LO typed in QO-100 keeps
  the dial and moves the receiver. "Recentrer OL" puts the LO back on the
  beacon's place. A restart waits for the end of a transmission.

## 2026-12-17: beacon far from its place (branch feat/beacon-lock)

- On air with the Pluto the lock works; a beacon more than 200 kHz off was
  hard to bring back. While it is not locked, "Caler sur balise" is now
  offered at any tuned point (it was hidden beyond 10 kHz from 10489.750) and
  "Recentrer OL" puts the LO on the dial (it went back to the computed place
  of the beacon). Locked, both are as before. The automatic search still
  covers +-200 kHz.

## 2026-12-17: no more lock on FT8 (branch feat/beacon-lock)

- On air the lock took FT8 contacts for the beacon: two narrow signals 300 to
  1300 Hz apart have its two lobes and its squared line. `has_beacon_bits`
  now demodulates the 400 Bd Manchester bits: the phase must flip in the
  middle of the bits far more than between them. Beacon 0.55 (34 dBHz) to
  0.78, groups of 2 to 20 FT8, FT4 or CW signals 0.15 at most, threshold
  0.35. Asked by the search and by the tracking, so a wrong lock does not
  last.

## 2026-12-17: messages of the QO-100 beacon (branch feat/beacon-lock)

- `sdr-dsp::beacon_message`: the uncoded text blocks of the middle beacon
  (8 lines of 64 characters, AO-40 format: differential Manchester BPSK at
  400 Bd, sync word 0x3915ED30, CRC-16), read from the tracking I/Q. Only
  blocks with a right CRC come out. The blocks with error correction sent
  between them are not decoded.
- `v5-worker-base`: read whenever the beacon is locked, event
  `radio_beacon_message`.
- GUI: Beacon tab with the lock state and the last 50 different messages, in
  QO-100 with an SDR receiver, when asked in the settings
  (`beacon_messages`, off by default). The tab bar scrolls sideways when the
  tabs do not fit; at 800x480 they all do.

## 2026-12-17: QO-100 tuning and TX refusal in the GUI (branch feat/beacon-lock)

- Frequency buttons of 10, 100 and 1000 Hz in QO-100 (1, 12.5 and 25 kHz in
  FM). A click on the spectrum or the waterfall tunes to the kHz, a click on
  the zoom to 100 Hz, both on the sky frequency.
- The warning on profiles out of the SSB filter assumes a signal on
  frequency: centre +- Rs/2, no longer the whole roll-off plus the +-300 Hz
  of the CFO search.
- A TX refused by the QO-100 band plan no longer writes in the Radio tab: TX,
  TX more and Tune stay live and a press shows the reason for 5 s.

## 2026-12-17: SSB receiver filters as true widths (branch feat/beacon-lock)

- `SsbRxChain`: the bandwidth is the width of the received audio band, from
  200 Hz up (2.7 kHz = 200-2900 Hz), as on a transceiver. It was the upper
  edge, with a 300 Hz high-pass (300-2700 Hz). FM and the TX filter are
  unchanged.
- The warning on profiles out of the filter and the green band of the zoom
  use the same edges; the line at the upper edge now follows the RX audio
  shift.

## 2026-12-17: settings per channel family, new defaults (branch feat/beacon-lock)

- Defaults in FM and on QO-100: RaptorQ repair 10 %, AVIF quality 30, speed
  4, 1920x1080 (replaces the 1920x1024 choice); TX profile INSANE8 in FM,
  TURBO8 on QO-100.
- `ChannelSettings`: devices, PTT, rigs, relay, TX level, pre-emphasis, image
  encoding, profiles, full duplex and Radio tab monitoring belong to the
  family, like the SDR config already did. `set_channel_family` exchanges
  them as a whole; a family used for the first time starts on the equipment
  in use with its own profile and encoding defaults. Refused while
  transmitting.
- `settings.json` keeps its flat form for the family in use; the other one is
  under `other_channels`.

## 2026-12-17: Pluto latency, kept address (branch feat/pluto-latency)

- `sdr-pluto`: the address behind a Pluto name is resolved once and kept for
  the life of the program. `pluto.local` takes 2.7 s to resolve on Windows
  and the OS forgets it within seconds, so every TX paid it at the start and
  again before the PA was released. The name is resolved again only when the
  address stops answering.

## 2026-12-17: Pluto latency, TX ready at the click (branch feat/pluto-latency)

- `sdr_dsp::filter_burst`: the analytic SSB filter of a whole burst by FFT
  overlap-save, the same samples as `ComplexFir` (test); 8.5 ms for a 32 s
  burst against about 1.3 s.
- Pluto TX: the chip is read back (1 ms per attribute) and the sample rate,
  the FIR and the RF bandwidths are rewritten only when they differ: no more
  0.2 s of reprogramming per TX, nor the jump it caused in a running RX. The
  TX LO is written only when it moved; a TX never writes the RX gain.
- The TX LO follows the dial while this program receives from the Pluto, on
  each settings save, once the dial is still for 100 ms, never under a
  transmission; it stays powered down. The RIT, the LNB LO and the RX LO do
  not move it.
- One lifecycle for FM and SSB bursts, with the guard that frees the buffer
  and releases the PA on every way out (FM had none). The PA keys at the end
  of the PTT guard time, the opening being done meanwhile, then
  `tx_chain_delay_ms` of silence (Pluto `backend_extras`, default 100 ms)
  before the burst. Only one transmission takes a Pluto at a time; at rest
  its TX side has the full attenuation.
- The progress of a Pluto TX follows the DAC clock, not the blocks the Pluto
  accepted, and its end is reported once the PA is released. A failure after
  the start of the thread (OPEN, keying) is now a `tx_error`, it left the
  progress hanging.
- `SampleSink::play_buffer` takes the end of the PTT guard time: the sound
  cards open during it. Journal: `tx_stages`, time from the order to the
  first sample of the burst and the steps of the sink.

## Version 5.5.0 (2026-12-17)
- `v5-modem-gui` and `v5-modem` CLI at 5.5.0. Since 5.4.0: QO-100 TURBO++
  profile; session_id keyed by the codeword size, so TX more may switch to
  another profile of the same LDPC rate; LDPC 5/6 out of the default RX
  set; lock on the QO-100 beacon with its messages; QO-100 tuning steps,
  SSB filters as true widths, settings per channel family; Pluto TX starts
  in ~0.4 s instead of ~5 s. Interoperable with 5.4.x (see the session_id
  entry); TURBO++ needs 5.5.0 at both ends.

## Flatpak package (2026-12-19)
- `packaging/flatpak/org.hb9tob.newmodem-v5.yml` and
  `scripts/build_flatpak.sh <deb> <out.flatpak>`: repackages the release
  binary of the amd64 .deb on `org.gnome.Platform//50` (WebKitGTK 4.1) and
  builds librtlsdr (RTL-SDR Blog fork v1.3.6, V4 support) into `/app/lib`.
  Sandbox: X11 socket (the GUI forces `GDK_BACKEND=x11`), PulseAudio,
  `--device=all` (SDR USB, PTT), network (Pluto), home folder (save dir).
  Build needs `flatpak-builder` and the GNOME 50 Platform + Sdk in the user
  installation; work files under `target/flatpak`.

## Flatpak: GPU rendering of the web view (2026-12-19)
- The GUI sets `WEBKIT_DISABLE_DMABUF_RENDERER=1` only when the variable is
  not already set (as for `GDK_BACKEND`). The WebKitGTK of the GNOME 50
  runtime falls back to software rendering without the DMA-BUF renderer:
  the web process ran at 100 % CPU and the Radio-tab spectrum crawled. The
  Flatpak manifest sets the variable to 0: Mesa (gallium) is loaded, ~20 %
  CPU. deb, AppImage and Pi keep the previous behaviour.
- The 5.5.0 Flatpak on the release was rebuilt with this binary.

## Collector secret made public (2026-12-19)
- `apps/gui/src-tauri/secret.txt` is committed: a from-source build (Flathub)
  must sign collector uploads, and the secret ships in every binary anyway.
  It will be replaced if the collector gets flooded. `build.rs` no longer
  writes a placeholder; the placeholder check of `collector_client` is gone.

## Flatpak built from source, for Flathub (2026-12-19)
- App id `io.github.hb9tob.NewModemV5` (was `org.hb9tob.newmodem-v5`).
  `packaging/flatpak/` holds the manifest, `cargo-sources.json` (crates
  vendored for the offline build, regenerated with flatpak-cargo-generator
  after a Cargo.lock change), the desktop file and the AppStream metainfo
  with the screenshot `docs/rx.png`. `scripts/build_flatpak.sh <out>` builds
  the local checkout; it no longer repackages the .deb.
- GUI cargo feature `sdrplay` (default on): the Flatpak builds with
  `--no-default-features`, the closed SDRplay SDK headers cannot be in its
  build. The SDRplay backend then is not registered. This is the single
  feature exception written into CLAUDE.md rule 2.
- Runtime GNOME 51 (freedesktop 26.08, rust-stable//26.08); `--device=dri`
  dropped (covered by `--device=all`). Built with org.flatpak.Builder: the
  manifest passes flatpak-builder-lint; the repo check only reports the
  screenshot not yet mirrored, which the Flathub build does.
- `docs/FLATPAK.md`: the Flatpak procedure (setup, cargo-sources.json,
  build, test, lint, release upload, Flathub submission, pitfalls).

## 2026-12-19: SSB phone on QO-100 (branch feat/qo100-voice)

- Listening in SSB goes through `sdr_dsp::SsbListening`: the RX audio shift
  is taken out, so speech is heard at its natural frequency, through a voice
  filter of at most 2.7 kHz and a gain control. The audio of the decoder is
  unchanged. The gain control comes out of `SsbRxChain` (`audio_agc`), where
  it was never used.
- Noise reduction of the SSB listening (`sdr_dsp::noise_reduction`, spectral
  over-subtraction of gr-anr as tuned in Langstone-V3, at 8 kHz), strength
  set by `set_noise_reduction`. The noise is tracked on a smoothed power:
  11 dB of noise removed at the usual setting instead of 3.
- `sdr_dsp::SpeechProcessor`: microphone to analytic SSB signal, gain,
  high-pass, equaliser of Langstone-V3, compressor on the envelope, look-ahead
  peak limiter.
- Live SSB phone on the Pluto: `sdr_core::VoiceSink`, given by
  `SdrDevice::voice_sink`. Keying, power, chain delay and release are those
  of a burst; the DAC is kept 120 ms ahead, and 150 ms of voice ride out the
  deliveries of the sound card and the drift of its clock. Every cut of the
  voice is faded (5 ms).
- Voice in the application: `v5_worker_base::voice` (microphone open with the
  radio session, level events, one transmission of 5 min at most, listening
  cut meanwhile unless asked for), commands `set_voice_mic`,
  `set_voice_processing`, `set_voice_return`, `voice_start`, `voice_stop`,
  settings `radio.voice` per channel family. It shares the TX slot, so it
  excludes file TX, sounder and Tune.
- QO-100 band plan by use: the modem as before, voice in the SSB and mixed
  segments, Tune wherever one of the two may go.
- Phone row in the Radio tab (QO-100): microphone, gain with its level,
  compressor, noise reduction, downlink return (off by default), PTT by
  button or space bar held. The receiver keeps running.
- Speech compressor: looks 8 ms ahead instead of following the envelope, and
  holds the level with the compression off too. The first word after a pause
  went out 2-3 dB too loud and at -37 dB outside the channel, now as the rest
  and at -74 dB.
- Voice has its own TX power (`voice_tx_attenuation_db` of the Pluto, 6 dB
  under the modem until set, same limit), with a slider in the phone row.
- Voice TX band 300-2700 Hz with edges of 120 Hz instead of 300: 200 Hz was
  only 9 dB down.
- Speech compressor like the one of a mixing console: RMS detector, curve that
  flattens through a 12 dB knee to 20:1, attack 3 ms, release 30 ms, make-up
  gain, in three bands, after a phase rotator. A whistle goes out 6 dB lower
  for the same mean level of the voice; nothing is clipped.
- Voice: 1 dB more mean level, 1.3 dB more bass in the balance.

## Beacon: calibration right after a change of the LNB LO (2026-12-19)
- The session kept the old RIT until the lock thread answered: a second
  calibration within that time was off by it. Seen as a test that failed now
  and then since 5.5.0.

## Release 5.6.0 (2026-12-19)
- SSB phone on QO-100 with the Pluto, Flatpak built from source. The modem is
  unchanged: interoperable with 5.5.0.
- README rewritten: English first, QO-100 mode and how to switch to it,
  nothing left about earlier versions. INSTALL: switching to QO-100.

## FM: HIGH128 and HIGH256, DVB-S2X 128APSK / 256APSK (2026-12-20)
- v5-dsp: `apsk128_dvbs2x` (16+16+16+16+16+48) and `apsk256_dvbs2x`
  (8 rings of 32), EN 302 307-2 V1.4.1 Tables 14a-b / 15a-c with the
  135/180 (= 3/4) radius ratios; the 128APSK label table is transcribed by
  script from the standard and its mirrored columns checked. Bit
  interleaver: Table 9a read-out orders 4250316 / 50743612. 128APSK pads
  the codeword with 6 zero bits (2310), as 32APSK pads 1.
- Spec: FM profiles 15 HIGH128 and 16 HIGH256 (3/4, 2000 Bd, pilots 16/2,
  1500 Hz), for on-air trials on the best links. Their outer rings have
  no point at the QPSK angles: pilots stay QPSK at R_out, between data
  points (section 5). The codeword zero-bit padding and the S2X
  interleaver patterns are now written in section 7.
- Net rate without META: HIGH128 8991 bit/s, HIGH256 10494 bit/s
  (HIGH++ 7870). In the default RX search set (every profile but 5/6).
- RX equaliser: 25 taps for 64APSK and denser.
- Not done (later): channel study and comparison with QAM / ATSC 3.0
  non-uniform constellations at equal peak power, FM and QO-100. The
  simulator is known to be pessimistic; the study needs a new channel
  measurement and a faster machine.

## FM: TURBO / INSANE 128 and 256 (2026-12-20)
- Profiles 17 TURBO128, 18 TURBO256 (2400 Bd, 1740 Hz), 19 INSANE128,
  20 INSANE256 (2666.67 Bd, 1900 Hz): 3/4, pilots 16/2, for on-air trials.
  Net rate without META: 10825 / 12628 / 12040 / 14049 bit/s.
- The 15 older FM profiles are bit-identical in TX. Acquisition: same
  detections; the TURBO128 template is the longest and enlarges the
  correlation FFT, which moves the last digits (fingerprint retaken).
- `every_profile_every_scenario` runs the 256APSK profiles at 25 dB: at
  20 dB TURBO256 / INSANE256 sit at Es/N0 20.1-20.5 dB, the 256APSK 3/4
  threshold (TURBO256 23-26 of 30 CWs, INSANE256 15-30 of 33, no wrong
  payload); at 25 dB every CW decodes.
- Acquisition cost grows ~3.4 ms per searched profile per 4.43 s window
  (Surface, release): 15 / 17 / 21 FM profiles 53 / 58 / 72 ms.
- `worker_thread_delivers_events` waits for the file (30 s at most)
  instead of a fixed 300 ms: the debug build with 21 profiles ran behind
  the 5x realtime feed when the other tests ran in parallel (no backlog).

## QO-100: further attempt at a missed superframe (2026-12-20)
- The coarse attempt searched +-300 Hz around the profile centre, without the
  RX audio shift: on the default 1300 Hz shift it could not find the signal.
  It now searches +-`cfo_retry_hz` (300 Hz) around the CFO of the last
  superframe decoded.
- Test with a 1300 Hz shift and a neighbour 10 dB stronger 2.7 kHz higher
  (fails with the old centre).

## QO-100 search over +-2 kHz (2026-12-20)
- Coarse CFO: the band template slides over the spectrum by FFT, so the cost
  hardly depends on the range searched. Same values as the direct sum (unit
  test). Centres under Rs / 2 are left out; a silent window gives 0.
- The carrier is searched +-2 kHz (`cfo_search_hz`) instead of +-300 Hz: every
  profile found from -2000 to +2000 Hz with a 2200 Hz shift and a 7 kHz filter,
  same tolerances. Coarse CFO as reliable as over +-300 Hz down to -9 dB.
- Keeping only the strongest signal of the range hid the station tuned to: a
  modem 3 dB stronger, or speech of the same level, on the next channel (2.7
  or 3 kHz) was enough for HIGH. So +-300 Hz (`cfo_near_hz`) comes first, and
  one search window in three (`far_every`) goes on to +-2 kHz when nothing is
  found. The last CFO heard comes after the near range when it is outside it.
- CPU, Ryzen: 180 s of noise, duty 0.023 -> 0.026; 13 on-air captures (690 s)
  16.8 -> 17.1 s, same 6 files and 675 codewords. Searched beyond at every
  window, the noise costs 0.036.
- SDR receiver: 7 kHz SSB filter (new widest preset) and 2200 Hz RX audio
  shift by default, so that the band of every profile stays in the filter over
  the whole range. Saved settings are kept: an older 5.5 kHz / 1300 Hz setting
  works over a shorter range (about -1.4 / +1.7 kHz at 2400 Bd).
- Spec sections 1, 8 and 9 (user request).
- Bench `qo100.toml` (HIGH8), plus two cases at +1900 and -1900 Hz on a
  2200 Hz / 7 kHz receiver: 158/158 codewords and the file everywhere.

## QO-100: carrier that moves within a superframe (2026-12-20)
- On-air recording: a Pluto warming up moved by 1.7 Hz/s at the start of its
  burst, 5 Hz within a superframe. The first superframe was detected, then
  rejected (the blocks of the timing fit cancel); 7 Hz from one superframe to
  the next was beyond the +-5 Hz of the following.
- The carrier of a superframe is now a line: offset at its centre and rate, up
  to +-3 Hz/s (`cfo_rate_max_hz_per_s`), both fitted on the known symbols and
  taken out before the timing. Following predicts the next carrier with that
  rate; `cfo_drift_hz_per_s` is the error allowed on the prediction.
- That recording: 349 codewords instead of 330, no superframe missed or tried
  twice. Simulated at 14 dB, -2.5 to +1.7 Hz/s: no superframe missed while
  following, 11 profiles (TURBO++ needs more than 14 dB even without drift).
  The slow profiles may still lose the first superframe of the burst.
- The 12 captures of 2026-12-12: same files, 672 codewords instead of 675.
  CPU, Ryzen: noise unchanged (duty 0.026), up to +0.007 on a capture.
- Receiver only: nothing changes on the air.

## Pluto TX: a lost link ends the burst with an error (2026-12-20)
- A block the Pluto did not take was only counted: after the 5 s iiod
  timeout every further block failed at once, the end of the burst raced
  through, and the GUI showed a normal end (HB9TOB, 2026-12-20: progress
  frozen, then "done" at 67 of 84 s). The burst now stops at the first
  failed block, the PA is released and `tx_error` says how far it went
  ("Pluto link lost N s into the burst"); no `tx_complete`.
- A block the Pluto takes in several parts is sent whole.
- `PlaybackHandle::failure`: a backend tells why it stopped short. Test with
  a sink that fails mid-burst.

## Spec: carrier line within a superframe (2026-12-20)
- Section 8: the carrier line of step 2 (offset at the SF centre, rate up to
  +-3 Hz/s, taken out before the timing), following around the predicted
  carrier with the last rate taken out, CFO_DRIFT as the error allowed on
  that prediction. Section 9: drift targets. User request.

## GUI: 128APSK and 256APSK not searched by default (2026-12-20)
- In full duplex on a repeater the station's own 145.000 carrier gets into
  its receiver: the six 128/256APSK FM profiles leave the default RX set (as
  the LDPC 5/6 ones), so the TX tab does not offer them either until ticked.
  Settings hint (fr/en) and README updated, README tables list them.

## Release 5.7.0 (2026-12-20)
- QO-100: carrier search over +-2 kHz, carrier drift followed within and
  across superframes, retry of a missed superframe with the RX shift; Pluto
  TX link loss reported; FM 128APSK / 256APSK profiles (not searched by
  default). Every profile of 5.6.0 sends the same signal: interoperable.

## Pluto TX: each block sent once (2026-12-21)
- 5.7.0 sent again the "residue" of a block when iiod answered a count
  shorter than the block. iiod has read the whole payload off the socket
  whatever it answers, so the second WRITEBUF desynced the stream and file
  TX failed at once (HB9TOB, 2026-12-21; voice, which never did this, was
  fine). Each block goes out once again; only a transport or server error
  ends the burst.

## RX audio shift set by the SSB band (2026-12-21)
- The RX shift is no longer typed: `sdr_core::rx_audio_shift_for` gives it
  from the SSB channel width (7 kHz: 2200 Hz, 5.5 kHz: 1300 Hz, up to
  3.6 kHz: none), `SdrConfig::rx_audio_shift_hz()` applies it in SSB only.
  The stored field is gone; an old saved value is ignored.
- Radio tab: the shift is shown next to the band. A band that changes the
  shift saves and restarts the RX (NCO and decoder take it at start);
  otherwise the band is applied live. Command `rx_audio_plan` returns the
  shift with the plan warnings. INSTALL and README updated.

## CLAUDE.md: full test and clippy runs at release time (2026-12-21)
- `cargo test --workspace` and clippy are now required before a release
  only; between releases the touched crates are built and their own tests
  run, a full run on request (user decision).

## Pluto TX: operator XIT, live (2026-12-21)
- `sdr_dsp::nco::FreqShifter`: phase-continuous complex mixer, frequency
  changeable between blocks.
- `sdr_pluto::xit`: the TX I/Q (files FM and SSB, voice) is shifted by the
  XIT read again at every 21 ms block, so a change moves the running
  transmission without a gap. TX LO and dial unchanged. Test: an SSB tone
  moves by the XIT from the next block on.

## SDR RX: operator RIT, summed with the beacon correction (2026-12-21)
- `RadioCommand::SetOperatorRit`: added to the channel NCO on top of the
  beacon RIT (LNB error); the beacon NCO and the dial do not move, so the
  beacon lock does not undo it. Phase continuous, no restart.
- `SdrConfig::rit_hz` / `xit_hz` (saved, default 0).

## RX tab: received audio spectrum, mode bands, RIT and XIT (2026-12-21)
- The bottom strip is split: phase estimate on the left, spectrum of the
  audio the decoder hears on the right (sound card or SDR, shifted with a
  wide SDR band). `rx_audio_spectrum` events (4096-point FFT, 0-8 kHz,
  10/s) from the level meter thread; the page smooths the power (~0.5 s)
  and puts the noise floor near the bottom with a 20-50 dB span, so a weak
  signal stands well out of the noise.
- Mode bands (`rx_mode_bands`): one coloured zone per symbol rate of the
  searched profiles, centre + RX shift +- Rs(1+beta)/2. Receiving during
  its own transmission (full duplex), the station sees only the band of
  the profile on the air.
- RIT box (SDR receiver, `set_rit`) and XIT box (Pluto transmitter,
  `set_xit`) left of the spectrum, +-3000 Hz, saved per SDR config; the
  saved XIT is applied at start and at every settings save.
- rx_plan: the warning about a shift outside QO-100 is gone (the shift
  follows the SSB band, so it cannot happen).
- Band labels at the left edge of their band, stacked on as many rows as
  needed: with every band shown they no longer overlap.

## RX tab: CFO and carrier rate in the phase legend (2026-12-21)
- `RxEvent::Scope` carries the `cfo_hz` and `drift_hz_per_s` of its SF; the
  phase legend shows them next to the residual CFO.
- XIT: the saved value is applied at start-up and when the box shows, not
  at every settings save: one save per keystroke, finishing out of order,
  could leave -80 or -8 Hz in force for a typed -800.
- The phase legend showed the CFO with the RX audio shift in it (1300 Hz
  on frequency with the 5.5 kHz band): `Scope.cfo_hz` now leaves the
  shift out, as `Superframe` does. The shifted-receiver tests check both.

## RX tab: progress bar of K slots, holes filled from the right (2026-12-21)
- The bar always has K slots: a block of ESI < K lights its own slot, so
  blocks missing at the start stay red there; each block of ESI >= K turns
  one red slot green from the right end, until K are in. Blocks beyond K
  still get extra blue slots.

## Release 5.8.0 (2026-12-21)
- RX tab: received audio spectrum with the mode bands, SDR RIT (summed with
  the beacon correction) and Pluto XIT (live during a TX), CFO and carrier
  rate in the phase legend, progress bar holes filled from the right.
  QO-100 RX shift set by the SSB band. Pluto file TX fixed (5.7.0 failed at
  once). Nothing changes on the air: interoperable with 5.7.0.

## RX tab: the audio spectrum reaches the top of the SSB filter (2026-12-21)
- The span stopped at the mode bands + 300 Hz (5.5 kHz with the 2400 Bd
  band), so the upper part of the searched range (up to 5.7 / 7.2 kHz with
  the 5.5 / 7 kHz filters) was not shown. `rx_mode_bands` now also gives
  the top of the SDR receiver's SSB filter, and the span goes up to it.
  Display only: the RX was already searching the whole range.

## Release 5.8.1 (2026-12-21)
- RX tab: the audio spectrum reaches the top of the SDR receiver's SSB
  filter (5.7 / 7.2 kHz with the 5.5 / 7 kHz bands). Display only: nothing
  changes on the air, interoperable with 5.8.0.

## GUI tests: rustfmt (2026-12-22)
- Two test asserts in `rx_plan.rs` and `rx_session.rs` reformatted;
  `cargo fmt --check` is clean again.

## Settings: the relay follows the channel family (2026-12-22)
- QO-100 has one relay, the transponder `QO100` (`settings::fixed_relay`):
  the relay list shows only it, locked; a new QO-100 family starts on it and
  `load()` puts it back. FM never offers `QO100` and a FM relay left on it
  becomes the default repeater. Devices, rigs and relay were already kept
  per family (`switch_family`); the family hint now says so.
- Settings tab: the channel family comes right after the callsign.

## Collector: new address hb9tob.ch (2026-12-22)
- `DEFAULT_COLLECTOR_URL` = `https://hb9tob.ch`. At load, a saved URL on a
  former collector host (`hb9tob.duckdns.org`, `hb9tob-modem.duckdns.org`,
  any scheme, case or trailing slash) moves to it, so installing the new
  version takes every station to the new address. An empty URL (no
  submission) or any other URL stays.
- Settings placeholder, `collector_client` doc, `setup-nginx.sh` default
  domain and the collector deploy notes use hb9tob.ch. The VPS serves both
  names (one nginx site and one Let's Encrypt certificate each, renewed by
  certbot.timer).

## Release 5.8.2 (2026-12-22)
- Collector at https://hb9tob.ch, saved former URLs move to it at start-up.
- Settings tab: channel family right after the callsign; the relay follows
  the family (QO-100: QO100, locked; FM never offers it).
- Nothing changes on the air: interoperable with 5.8.1.

## 2026-12-24: main (5.8.2) merged into feat/winlink-tnc

- FM HIGH4, TURBO4 and INSANE4 move from profile_index 15..17 to 21..23:
  HIGH128 ... INSANE256 were released with 15..20. The connected burst uses
  the same table. Both specifications updated.

## 2026-12-24: connected mode, link frames (branch feat/winlink-tnc)

- New crate `v5-arq` (pure logic of the connected mode). `frame`: content of
  the S and L frames of V5_CONNECTED sections 4.1 to 4.4, with CRC-16,
  callsign field, REPORT and DESCRIPTOR.

## 2026-12-24: connected mode, probe (branch feat/winlink-tnc)

- `v5-dsp::coherence`: SNR per frequency of a signal whose transmitted
  version is known; what a linear channel does not explain is noise.
- `v5-phy::probe` and `rx::probe`: probe of V5_CONNECTED section 8 (5
  segments of 400 symbols, -9 to +3 dB, one PN sequence through all of
  them) and the MER it gives per segment in the band of each symbol rate.
- Tests `tests/probe.rs` on the repeater channel: the 0 dB segment predicts
  the MER of a 8PSK burst within 0.5 dB at the three symbol rates, 1 and 2
  hops; with a transmitter that clips, the best segment is the last one
  before the clipping.
- `connected::head_to_burst_samples` is now `head_to_element_samples`: the
  probe follows the S frame like a burst.

## 2026-12-24: connected mode, profile and level (branch feat/winlink-tnc)

- `v5-arq::adapt`: the receiver's choice of profile and level (V5_CONNECTED
  section 8). The probe is split into the noise of the path and the
  distortion of the transmitter; each burst corrects the first, and the best
  level and profile follow. Without a probe, only the 2000 Bd profiles.
- The MER thresholds (one per constellation) and the margins are provisional:
  they come from the 2026-12-17 study on a channel found too narrow.

## 2026-12-24: connected mode, objects sent and received (branch feat/winlink-tnc)

- `v5-arq::outgoing`: form of an object (inline, texts, coded), the shortest
  on the air; repair 5 or 10 %, at least 2 packets; cut at the airtime left;
  bursts and slices share one ESI count, so none is sent twice.
- `v5-arq::incoming`: objects handed over once, in order, only when exact;
  what to report of the object announced last. The number of TEXT frames of a
  descriptor is the number that follow: the receiver needs it to know the end
  of the transmission; the total is in each TEXT frame.
- RaptorQ is optimised in dev and test builds, like the DSP crates.

## 2026-12-24: connected mode, state machine (branch feat/winlink-tnc)

- V5_CONNECTED section 7 changed: the caller runs the link, the called
  station transmits only to answer. With both allowed to start, a gateway
  slower than the idle poll collided with it, and equal timers then made the
  two collide again until the link was lost (5 of 600 simulated sessions
  without any radio error). An answer waits up to 0.5 s for the data of the
  host. Section 4.3: MER of a REPORT and frame count of TEXTS made precise.
- `v5-arq::station`: call, turns, repeats, polls, adaptive lead-in, IDENT,
  disconnection, abort. No clock and no IO: time and inputs in, actions out.
- `tests/two_stations.rs`, two stations in virtual time. Without errors, 1500
  random sessions and 2400 Winlink dialogues (gateway and P2P, quick and slow
  hosts; fast radios, simplex, repeater): all delivered, never on the air
  together. With heavy losses, 1000 sessions: every byte delivered is exact,
  every session ends, 973 of them normally.
- Session of `study/session_time.py`: 1.4 to 2.8 s longer than the model,
  which leaves out the first LINK and the last acknowledgement.
- Thresholds of `adapt` are still provisional, and the losses of this test are
  drawn, not measured: it checks the logic, not the throughput.

## 2026-12-24: connected mode, session over the physical layer (branch feat/winlink-tnc)

- `v5-phy`: a transmission may start with several S frames (IDENT and LINK);
  `ShortDecoder::lead_in_heard` measures the lead-in ahead of an S frame
  (0.02 s, repeater channel, 8 dB), on which its adaptation depends.
- `v5-arq::adapt`: a burst that fails lowers the MER expected by 3 dB at most.
  A dropout read as -2 dB sent the next object in slices, 30 s instead of 6.
- `tests/session_phy.rs`: whole sessions, modulated and decoded from samples
  through the repeater-like channel, objects both ways: 2 hops at 22 dB in
  INSANE++ with and without a dropout, 1 hop at 5 dB in INSANE4. The channel
  is linear: no FM threshold, no pre-emphasis. Raspberry Pi not measured.

## 2026-12-24: host ports of the TNC (branch feat/winlink-tnc)

- New crate `v5-host`: control and data TCP ports with the published VARA
  command set, and the cutting of the host's stream into objects. Pure
  settings of that other modem are accepted without effect; `CONNECT ... VIA`
  and CQ frames are refused. `SN` (sent in chat mode only) and `REGISTERED`
  (a licence of that modem) are never sent.
- V5_CONNECTED section 9: Winlink messages are followed block by block, and
  `BUFFER` leaves out what is still being gathered. Pat stops writing once 7 of
  its 127-byte blocks are in the buffer, and would send 890 bytes at a time.

## 2026-12-24: PTT guard and held audio output (branch feat/winlink-tnc)

- The PTT guard time is part of `PttConfig`; GUI and CLI keep 200 ms.
- `io_audio::HeldOutput`: sound-card output that stays open and plays silence
  between buffers, for the turnaround of the connected mode. It shares the
  opening of the device and the sample formats with `CpalSink`.

## 2026-12-24: link worker (branch feat/winlink-tnc)

- `v5_worker::link_rx`: continuous reception of the connected mode from the
  ring, S frames every 40 ms, then the elements expected, bursts superframe by
  superframe. `v5_worker::link_worker`: the station on the air, over an `Air`
  (`SoundCard`: held output and PTT line).
- `v5-arq`: a station gets its callsigns with `Listen` and `Connect` instead of
  its configuration, tells of a call being answered or missed, and renders its
  transmissions.
- `tests/link.rs`: two workers joined by memory in real time, digital silence
  or noise between transmissions. An answer starts within 0.1 s of the end of
  what it answers, sound card and PTT not counted (PC, optimised DSP).

## 2026-12-24: v5-tnc (branch feat/winlink-tnc)

- New program `apps/tnc`, binary `v5-tnc`: `run <station.toml>` joins the host
  ports to the link worker, `devices` lists sound cards and serial ports. One
  log line per frame, command and transmission; `--record` keeps the audio
  received. Examples for two stations on virtual cables and for a radio.

## 2026-12-24: two TNCs and two Pat on virtual cables (branch feat/winlink-tnc)

- `study/tnc_pair.py`: runs two `v5-tnc` and two released Pat 1.1.0 on two
  virtual cables, exchanges messages, compares the attachments and gives the
  times; `--faults` makes the caller's Pat, then its TNC, vanish in a burst.
- Results, all attachments exact, every transmission heard, no repeat: 1 kB
  each way 16.8 s, 5 kB each way 22.9 s, 30 kB each way 63.2 s, 100 kB one way
  94 s. A frame is decoded about 0.1 s after its end.
- Called station free 82 s after the caller's TNC is killed in a burst: the
  rest of the announced burst, then 60 s of silence.
- `docs/TNC.md`: user guide. `docs/ARCHITECTURE.md`: `v5-host` and `v5-tnc`
  exist.

## 2026-12-24: elements received without their S frame (branch feat/winlink-tnc)

- `v5-phy`: `SuperframeSearch` finds connected superframes of any size by
  their first 4 codewords, without the S frame; the 13 transfer profiles pass
  at -105 and 200 ppm. 2 to 6 ms every 0.2 s on the PC; Pi not measured.
- `v5-arq`, `v5-worker`: a burst or slices whose S frame is lost are kept, not
  keyed over, and answered with the number of packets held (`need` 0x8000 + n);
  only the rest is sent again. Before, up to 30 s were sent again and a caller
  could lose the link by polling over the burst.
- The called station gives up after 30 s instead of 60. The caller ends a
  session without data after about 100 s. Repeated CONNECTs are spread by up to
  2 s: two stations calling each other stayed in step for ever.
- Simulation of two stations made faithful: the channel is seen busy only
  through what the receiver decodes. 947 of 1000 sessions with heavy losses end
  normally (963 with 45 s or 60 s of silence instead of 30); 962 of 1000
  crossed calls come up. The bound of the first test goes from 950 to 930.

## 2026-12-24: who sends, who receives (branch feat/winlink-tnc)

- `study/tnc_pair.py`: several messages per station (`a+b:c`), `--show` prints
  the dialogue; each message must arrive once and leave the outbox, and every
  transmission must be heard.
- Pat to Pat on the cables, all correct: 3 kB both ways 19.6 s, caller only
  receives 15.6 s, caller only sends 14.7 s, nothing to exchange 9.1 s, three
  messages one way and two the other 23.0 s.
- Called station free 52 s after the caller's TNC is killed in a burst (82 s
  before).

## 2026-12-24: probe repeated lower down when a station is too loud (branch feat/winlink-tnc)

- `v5-arq`: a probe distorted down to its lowest segment is done again 12 dB
  lower (CONNECT with a round number and the REPORT on the ACCEPT), down to
  -25 dBFS. Still too loud there: DISC with the new reason 3, and
  `End::TooLoud` for the station at fault. About 3.6 s per round, none when
  the level is right.
- A session starts at the level the last one settled on. In-session levels
  stay within -25 and 0 dBFS too.
- Tests: loud stations in the two-station simulation, with and without
  losses; a radio clipping 30 dB down over the real physical layer goes from
  -8 to -25 dBFS and runs INSANE++.

## 2026-12-24: state of the TNC for a user interface (branch feat/winlink-tnc)

- `v5-arq`: `Station::status()`, what the operator sees of the state machine.
  `v5-worker`: `LinkEvent::{Status, Scope, InputPeak}`: state changes,
  constellation of each superframe, input peak every 200 ms.
- `v5-tnc` is a library (`Tnc`, `Handle`, `Update`) and the program on it.
- The level found by a session is kept beside the settings (`*.level`). The
  log says when the level is -12 dBFS or less, and when the input clips.
- A call that never came up no longer gives the host a DISCONNECTED.
- Pat to Pat on the cables: 3 kB both ways 19.6 s, caller only receives
  15.6 s, as before.

## 2026-12-24: window of the TNC (branch feat/winlink-tnc)

- `apps/tnc-gui` (`v5-tnc-gui`, Tauri): state machine, modes, MER, levels,
  constellation, log; settings of the sound cards and the PTT port with a
  1 s PTT test; warnings for overmodulation, a level of -12 dBFS or less and a
  clipping input. One window per radio. French and English.
- Two windows with two Pat on the cables: 20 kB and 3 kB exchanged, exact; the
  TNC stops cleanly when the window is closed. Not tried yet: PTT test, radios.

## 2026-12-26: transfer shown in the TNC window (branch feat/winlink-tnc)

- `v5-arq`: `Station::progress()`, RaptorQ packets confirmed, sent and to
  send, received and to receive. The receiver knows the size of the object
  announced and that others follow, not their size. No change on the air.
- `v5-worker`: `LinkEvent::Progress`, codeword by codeword while a burst is
  sent (from the airtime) and by superframe while one is received. The
  constellation of short frames is given too.
- `v5-tnc-gui`: one bar each way with the codewords done and left; the
  constellation shows short frames, and is erased 3 s after the last
  reception.

## 2026-12-26: choice of the profile and of the level (branch feat/winlink-tnc)

- `v5-arq`: a profile that failed is not wanted again after one good burst,
  but once the MER has risen by 2 dB or after 4 good bursts, then 8, 16, 32.
  Before, one burst in two was lost when the MER looked good.
- The slices are left again after a failure of HIGH4; a session stayed in
  them to its end before.
- A burst is also a failure when the next profile down would have carried
  more: INSANE++ with 40 % of losses was never left before.
- No higher level is asked for when the fastest profile has 4 dB of margin:
  the level kept climbed 3 dB per session on a clean path.
- A station too weak up to the top of its probe is probed again 6 dB higher
  in the same call, the caller as well as the called one; it gained 3 dB per
  session before. The call comes up all the same if that round gets no
  answer.
- Simulation: 937 of 1000 sessions with heavy losses end normally (947
  before), clean sessions last as long. The simulated probe is now limited to
  0 dBFS, as the real one. `V5_CONNECTED_SPEC.md` section 8 updated.

## 2026-12-26: ports of the TNC freed when it stops (branch feat/winlink-tnc)

- `v5-host`: the two TCP ports stayed open to the end of the program. In the
  window, the TNC could not start again after `Save`, `Stop` or a PTT test
  (os error 10048). Seen while setting up the first two radios.

## 2026-12-26: lead-in measured on immediate answers (branch feat/winlink-tnc)

- First session between two radios (FT-991A calling, FTX-1): 31 to 35 dB both
  ways, but the answers of the caller with a lead-in of 60 ms were lost, the
  FTX-1 not receiving again yet. The repeats, after a pause, were heard whole,
  so the lead-in stayed at 60 ms and the session went round for ever.
- `v5-arq`: the lead-in stays at 600 ms until it was measured on an immediate
  answer, each way on its own, and grows when it proved too short.
- A transfer that does not advance ends the session after 10 reports.
- Simulation: radios slow to receive again or to transmit, at one end or both.
  948 of 1000 sessions with heavy losses end normally (937 before); a clean
  session is 0.3 s longer.

## 2026-12-26: level kept after a burst with margin enough (branch feat/winlink-tnc)

- 50 kB each way between the FT-991A and the FTX-1, exact, no repeat, about
  9.5 kbit/s. After a burst at 30.2 dB, better than the probe let expect, the
  receiver asked for 9 dB less, and the next one was at 24.9 dB.
- `v5-arq`: such a burst no longer changes the level. A probe still does.

## 2026-12-26: no lower level on an estimate (branch feat/winlink-tnc)

- 50 kB each way through the repeater HB9MM, exact, 111 s in all. After 179
  codewords out of 180 at 22.9 dB the receiver asked for 9 dB less: the next
  burst was at 16.1 dB and lost 27 codewords out of 62. The margin of 4 dB
  asked for by the previous rule was not there.
- `v5-arq`: nothing received well lowers the level any more. A failed burst
  lowers it by 3 dB at most, taken back if the next one is no better. Only a
  probe asks for more. Replaces the rule of the previous entry.

## 2026-12-26: repeaters to open, longer lead-in (branch feat/winlink-tnc)

- 10 kB each way through the repeater La Praz, exact, 58 s of which more than
  10 s of repeats: 0.38 to 0.59 s of the lead-in lost, and four transmissions
  out of about twelve of the caller not heard. That repeater closes after 2 s
  unless a transmission lasted 6 s.
- `opening_s` (TNC settings and window, 0 by default): the caller makes its
  first transmission that long, and again after 5 s without the peer.
- `v5-arq`: the lead-in goes up to 1.5 s when 0.6 s proved too short.
  `v5-phy`: the receiver measures it up to there.

## 2026-12-26: lead-in shortened after 3 measurements (branch feat/winlink-tnc)

- La Praz again, the repeater opened first: exact, no codeword lost, but 66 s.
  The first answer of the FTX-1 lost nothing of its lead-in, which went down
  to 60 ms at once; the next ones lost 0.37 to 0.60 s and had to be repeated.
- `v5-arq`: 600 ms at least until 3 immediate answers were measured, then the
  longest loss plus 150 ms instead of 50.

## 2026-12-26: a lead-in proved needed is kept (branch feat/winlink-tnc)

- 100 kB each way through La Praz, exact: 90 s to the FTX-1 (INSANE++, no
  codeword lost), 111 s back (INSANE+, 20 codewords sent again). Up to 0.79 s
  of a lead-in lost, both ways.
- `v5-arq`: a loss measured on a repeated transmission counts too. One good
  answer took the lead-in from 0.8 s back to 0.6 s and the next transmission
  was lost. In the simulation of such a path some sessions did not end.

## Release 5.9.0 (2026-12-26)
- feat/winlink-tnc merged into main: connected mode in FM and the TNC for
  Winlink programs, first release. `v5-tnc` and its window take the version
  of the modem and have an installer of their own, `newmodem-v5-tnc`.
- Last radio test before it: 50 kB each way through La Praz, INSANE++ both
  ways, no transmission repeated, no codeword lost, 115 s.

## 2026-12-27: TNC on Linux, Flatpak of the TNC
- `io-audio`: cpal lists only the PCMs it can open, so a card in use (by
  the TNC itself) was left out and the saved choice looked missing. On
  Linux the direct-hardware entry of each card of `/proc/asound` is added
  when absent, marked busy.
- TNC window: sound cards named as in the modem window (card description,
  sound server), the saved device name unchanged.
- TNC window: WebKitGTK settings of the modem window (no DMA-BUF renderer,
  X11): the constellation and the progress bars were not always repainted.
  Its Flatpak therefore gets the X11 socket only.
- TNC window: combos styled as in the modem settings (no native GTK look),
  larger default window (1200 x 880) and settings dialog (820 px).
- `packaging/flatpak/io.github.hb9tob.NewModemV5.TNC.*`: manifest, desktop
  entry and metainfo of the TNC window, app id
  `io.github.hb9tob.NewModemV5.TNC`, built from source like the modem
  (same `cargo-sources.json`). No librtlsdr, no home folder access.
  `scripts/build_flatpak.sh` takes the app id as an optional second argument.

## Release 5.9.1 (2026-12-27)
- Linux fixes of the TNC window found on its first use under Linux (sound
  card names, card in use, repaint, combos, window size) and its Flatpak.
  Nothing changes on the air.

## Connected mode: level at the start of a session (2026-12-27)
- Found by the user: the level found on a direct link was low, was kept for
  the next session, and did not come up again through a repeater.
- Every session starts at the station setting. The file `station.level` of
  the TNC is gone.
- The level moves, up or down, only for a gain that counts: a MER up to 8 dB
  [P] over the threshold of the fastest profile, instead of the lowest level
  as good as the best one, and no rise from 4 dB of margin on.

## GUI: list of Plutos (2026-12-31)
- Settings, SDR backends: the Plutos of the station are kept in a list, each
  with its address and a name shown in the RX and TX device lists. They are
  offered without a search, reachable or not.
- The automatic discovery can be turned off (on by default, as before); the
  Plutos in use then join the list. A button runs the search once and adds
  the Plutos missing from the list, one that answers at a known address left
  out.
- The search itself has not changed: 192.168.2.1 and `pluto.local`.

## GUI: levels of each Pluto (2026-12-31)
- Each Pluto keeps its own levels, in FM and in QO-100: highest TX power, TX
  power of the modem and of the voice, RX gain / AGC, squelch, S-meter trim and
  spectrum window. The frequencies, the LNB and the filters stay common.
- The levels shared until now go to the Plutos in use, to those of the list and
  to the two addresses of the discovery. Any other one starts at -30 dB with a
  limit of -20 dB, never at the power of another Pluto.
- With one Pluto receiving and another transmitting, the TX power of the Radio
  tab and Tune act on the one that transmits; they acted on the receiver.

## GUI: QO-100 frequency memories (2026-12-31)
- Radio tab in QO-100: memory buttons with a short name, added from the tuned
  frequency, changed or deleted. The first, `NM CQ` (10489.934 MHz), is fixed.
- A new station starts QO-100 on `NM CQ` instead of the middle beacon.
- "Recenter LO" is no longer shown in QO-100, where the beacon places the LO.

## Release 5.9.2 (2026-12-31)
- List of Plutos, levels of each Pluto, QO-100 frequency memories; connected
  mode: every session starts at the station level. Nothing changes in the
  signal on the air.

## Dish pointing on the QO-100 lower beacon (2026-12-31, branch feat/dish-pointing)
- Radio tab, QO-100 with an SDR receiver behind an LNB: "Pointing" shows the
  SNR of the lower beacon (10489.500 MHz) in full screen, black on white, with
  the best value reached. Optional tone on the monitor output in place of the
  listening: an octave up every 10 dB, from 300 Hz at -12 dB; short low beeps
  while nothing is heard.
- `sdr-dsp::pointing`: SNR in 2.7 kHz over the noise 5 to 13 kHz under the
  beacon, averaged over 0.5 s. The beacon is F1A: its two tones, 400 Hz apart,
  are added up, so the level does not follow the Morse code. Down to about
  -10 dB.
- The BPSK beacon still tells the LNB error. While pointing, its search does
  not stop after 30 s, and an LNB error is corrected without an RX restart.
- The receiver LO sits 75 kHz under the BPSK beacon meanwhile, so both beacons
  are in the 576 kHz of every tuner. The dial does not move, but the top of
  the transponder (from about 10489.957 MHz) is out of view until the end.
- Simulation only (LNB off by -150 to +180 kHz): SNR within 0.3 dB, nothing
  shown without the satellite. Not tried on air yet.

# NewModem V5 — architecture

Layering rule (CLAUDE.md rule 3): an arrow points from a crate to a crate it
depends on; a lower crate never imports a higher one. The frame format is
defined in `docs/V5_FRAME_SPEC.md` and implemented only in `v5-phy`.

```
  front ends   apps/cli (v5-cli)                    [GUI later]
                     |
  orchestration  v5-worker --------------------------------------.
                    |      \                                      |
                    |       v5-worker-base ------.------.         |
  link           v5-link        |        |       |      |         |
                 |     \        |        |       |      |         |
  framing        |    v5-framing <-------'       |      |         |
  frame          v5-phy                          |      |         |
                   |                             |      |         |
  generic DSP    v5-dsp <------------------------'      |         |
                                                        v         v
  IO leaves      sdr-pluto  sdr-rtlsdr  sdr-sdrplay   sdr-dsp   io-audio
                     \          |          /             ^         ^
                      `----> sdr-radio ---+--------------'         |
                                 |                                 |
                                 `--> sdr-core --------------------'

  stand-alone    collector (HTTP collector for channel soundings)
                 study/    (Python NBFM channel simulator and channel tools)
```

(The three SDR backends also depend directly on `sdr-core`, `sdr-dsp` and
`io-audio`; the table below is the exact list.)

| Crate | Owns | Depends on |
|---|---|---|
| `v5-dsp` | Generic DSP, no frame knowledge: constellations (QPSK/8PSK/DVB-S2(X) APSK), soft demod, RRC modulator/demodulator, Farrow, streaming polyphase resampler + downmix + matched filter (SFO hint as a ppm rate), ridge-regularised LS-trained T/2 FFE, PLL, WiMAX LDPC (SIMD layered decoder), interleaver, G3RUH scrambler, Golay(24,12), FFT template matched filter and CFO estimation (`acquisition`), channel-sounder probes and analysers. | — |
| `v5-phy` | The V5 frame, physical layer only: channel families (`ChannelFamily`: profile table + carrier policy, FM and QO-100; no global table, the family is passed down from the front end), PN pilots and CTRL sync, CTRL block, codeword encoder, superframe grid (`SymbolMap`), TX burst builder and modulation; stateless RX window decoder (skeleton). Takes codeword payloads + ESIs, never framing types. | `v5-dsp` |
| `v5-link` | Link layer: payload -> `PayloadEnvelope` -> `AppHeader` + RaptorQ packets -> `v5-phy` burst (`encode_to_samples`). | `v5-phy`, `v5-framing` |
| `v5-framing` | Frame-agnostic payload framing: payload envelope, `AppHeader`, RaptorQ codec, CRCs. | — |
| `v5-worker-base` | Worker infrastructure without frame knowledge: event sink, PTT, worker handle, TX playback runtime, WAV tee, channel sounder orchestration. | `v5-dsp`, `v5-framing`, `io-audio`, `sdr-dsp` |
| `v5-arq` | Connected mode (`docs/V5_CONNECTED_SPEC.md`): content of the short frames, link state machine (turns, repeats, disconnection), profile and level asked, objects and repair. Pure: no audio, no clock, no IO. | `v5-link`, `v5-phy`, `v5-framing`, `v5-dsp` |
| `v5-worker` | Streaming orchestration: TX/RX workers, analysis-window scheduling, session store (decoded codewords by ESI); station of the connected mode on the air (`link_worker`). | `v5-arq`, `v5-link`, `v5-phy`, `v5-framing`, `v5-worker-base`, `io-audio` |
| `v5-cli` (`apps/cli`) | Command-line front end, binary `newmodem-v5`. (Skeleton.) | `v5-worker` |
| `v5-host` | TCP control and data ports with the published VARA command set, cutting of the host's stream into objects. IO leaf. | — |
| `v5-tnc` (`apps/tnc`) | TNC for Winlink programs: library, and binary `v5-tnc` without a window (`docs/TNC.md`). | `v5-worker`, `v5-host`, `v5-arq`, `v5-worker-base`, `io-audio` |
| `v5-tnc-gui` (`apps/tnc-gui`) | Window of the TNC: settings, state of the link, constellation. | `v5-tnc`, `v5-worker`, `v5-arq`, `v5-worker-base`, `io-audio` |
| `io-audio` | Sound-card IO leaf: cpal / ALSA capture and playback, device listing, mixer, monitor. | — |
| `sdr-core` | Backend-agnostic SDR traits and config (`SdrBackend`, capabilities, telemetry). | `io-audio` |
| `sdr-dsp` | NBFM/SSB radio-chain DSP for SDR backends: FM/PM mod/demod, emphasis, FIR, decimators, spectrum. | — |
| `sdr-radio` | Radio-tab runtime shared by SDR backends: spectra, S-meter, tune commands. | `sdr-core`, `sdr-dsp` |
| `sdr-pluto`, `sdr-rtlsdr`, `sdr-sdrplay` | One SDR backend each (PlutoSDR over iiod TCP, RTL-SDR via runtime-loaded librtlsdr, SDRplay API 3.x via bindgen). | `sdr-core`, `sdr-dsp`, `sdr-radio`, `io-audio` |
| `collector` | HTTP collector receiving signed channel-sounding reports. | — |

Notes
- `v5-phy` and `v5-framing` never import each other: the PHY knows
  codeword payloads and ESIs, the framing layer knows bytes and packets.
  `v5-link` is the only crate that joins them, and the worker sits above
  it.
- RX state across analysis windows is limited to the session store and an
  SFO/CFO hint (rule 5); neither lives below `v5-worker`.
- Build profiles: `release` (fat LTO) and `release-fast` (opt-level 1,
  incremental), the latter being the Raspberry Pi 4 budget profile.
- CI gate: `scripts/check.sh` (fmt, clippy `-D warnings`, tests, the
  forbidden-terms grep).

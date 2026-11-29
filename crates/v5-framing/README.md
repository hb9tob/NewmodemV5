# v5-framing

Frame-agnostic payload framing: no DSP, no audio IO, no knowledge of the
radio frame. Reusable over non-RF transports (UDP, file, ...).

## Modules

- `payload_envelope`: `PayloadEnvelope` (filename + callsign + content)
  used as the raw payload before fountain coding.
- `app_header`: `AppHeader` (file size, hash, MIME, RaptorQ params,
  session_id), carried by the META codeword. `mime::*` constants for
  AVIF / JPEG / PNG / ZSTD / BINARY.
- `raptorq_codec`: fountain encode / decode wrapper around `raptorq`.
  `k_from_payload`, `n_repair_default`, `encode_packets_range`,
  `try_decode`.
- `crc`: the CRCs used by `app_header` and the envelope.

There is no `FramingLayer` trait: there is one concrete framing. A trait
will be extracted when a second call-site appears.

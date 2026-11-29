//! Frame-agnostic payload framing for NewModem V5.
//!
//! These modules turn a user file into fountain-coded packets and back. They
//! know nothing about the radio frame, so non-RF transports (e.g. UDP) can
//! reuse them unchanged:
//!
//! - [`payload_envelope`] — fixed-format wrap of user file bytes
//!   (filename + callsign + content). Bidirectional encode/decode.
//! - [`app_header`] — session_id, mime types and short content hash
//!   computed before any FEC. Identifies a payload across retries.
//! - [`raptorq_codec`] — RFC 6330 fountain code (single source-block,
//!   ESI = linear packet index). Deterministic encoder over (bytes,
//!   T, ESI range), decoder accumulating packets until K is reached.
//!
//! No code from these modules references LDPC / RRC / pilots / symbols
//! — they are pure byte-stream operations. `crc` provides the CRCs they use.

pub mod app_header;
pub mod crc;
pub mod payload_envelope;
pub mod raptorq_codec;

//! Connected mode of NewModem V5 (`docs/V5_CONNECTED_SPEC.md`): what the
//! two stations say to each other and when.
//!
//! This crate is pure logic: no audio, no clock, no IO. The caller gives
//! the time and what was received, and carries out what comes back.
//!
//! - [`frame`]: content of the short frames (section 4).

pub mod frame;

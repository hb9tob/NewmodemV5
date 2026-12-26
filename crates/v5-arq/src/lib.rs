//! Connected mode of NewModem V5 (`docs/V5_CONNECTED_SPEC.md`): what the
//! two stations say to each other and when.
//!
//! This crate is pure logic: no audio, no clock, no IO. The caller gives
//! the time and what was received, and carries out what comes back.
//!
//! - [`adapt`]: profile and level a receiver asks for (section 8).
//! - [`frame`]: content of the short frames (section 4).
//! - [`incoming`], [`outgoing`]: the objects of each direction (section 6).
//! - [`station`]: the state machine (section 7).

pub mod adapt;
pub mod frame;
pub mod incoming;
pub mod outgoing;
pub mod station;

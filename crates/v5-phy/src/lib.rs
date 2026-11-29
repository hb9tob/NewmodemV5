//! NewModem V5 physical layer: the frame format of `docs/V5_FRAME_SPEC.md`.
//!
//! This crate owns everything the spec defines and nothing else: the profile
//! table, the PN pilot and CTRL sync sequences, the CTRL block, the
//! superframe grid, the TX burst builder and the stateless RX window decoder.
//! It composes the generic primitives of `v5-dsp` and never reaches up into
//! framing, worker or IO crates.
//!
//! The spec is the single source of truth: if code and spec disagree, the
//! spec wins and the discrepancy is raised, not improvised around.

pub mod codeword;
pub mod ctrl;
pub mod pn;
pub mod profile;
pub mod rx;
pub mod superframe;
pub mod tx;

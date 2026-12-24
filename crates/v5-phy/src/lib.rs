//! NewModem V5 physical layer: the frame format of `docs/V5_FRAME_SPEC.md`.
//!
//! This crate owns everything the spec defines and nothing else: the channel
//! families (profile tables and carrier policies), the PN pilot and CTRL sync sequences, the CTRL block, the codeword
//! and superframe grid, the TX burst builder and the stateless RX window
//! decoder. It composes the generic primitives of `v5-dsp` and never reaches
//! up into framing, worker or IO crates: the TX takes ready codeword
//! payloads (one RaptorQ packet each), their base ESI, the CTRL session_id
//! and the META payload bytes from the layer above.
//!
//! The spec is the single source of truth: if code and spec disagree, the
//! spec wins and the discrepancy is raised, not improvised around.

pub mod burst;
pub mod codeword;
pub mod connected;
pub mod ctrl;
pub mod family;
pub mod modulate;
pub mod pn;
pub mod probe;
pub mod profile;
pub mod report;
pub mod rx;
pub mod short;
pub mod superframe;

pub use burst::{build_burst, Burst, BurstContent};
pub use connected::{BurstPlan, ConnectedBurst};
pub use family::{family, CarrierPolicy, ChannelFamily, FamilyId, FM_FAMILY, QO100_FAMILY};
pub use modulate::TxOptions;
pub use profile::Profile;
pub use short::ShortKind;

/// Build one burst (lead-in, superframes, EOT) and modulate it to 48 kHz
/// real samples at the TX level of `opts`.
pub fn encode_burst_to_samples(
    profile: &Profile,
    content: &BurstContent,
    opts: &TxOptions,
) -> Vec<f32> {
    modulate::modulate_symbols(profile, &build_burst(profile, content).symbols, opts)
}

//! Stateless RX window decoder (spec section 8): detection by FFT
//! correlation against the per-profile template, timing/SFO line fit,
//! LS-trained T/2 FFE, Kalman-RTS phase smoothing, LDPC decode. Each window
//! is decoded from scratch; only an SFO/CFO hint crosses windows.
//!
//! - [`acquire`]: superframe detection, timing and SFO in a raw window.
//! - [`connected`]: the superframes of an announced burst of the connected
//!   mode.
//! - [`probe`]: the probe of the connected mode.
//! - [`short`]: short frames of the connected mode.
//! - [`symbols`]: equaliser and codeword decoder of one located frame.
//! - [`track`]: one superframe of a followed burst, at its predicted place.
//! - [`window`]: the window decoder, from raw samples to codeword payloads.

pub mod acquire;
pub mod connected;
pub mod probe;
pub mod short;
pub mod symbols;
pub mod track;
pub mod window;

pub use acquire::{Acquirer, Detection};
pub use connected::BurstDecoder;
pub use probe::ProbeDecoder;
pub use short::{ShortDecoder, ShortFrame};
pub use window::{KnownSf, Prior, SfResult, WindowDecoder, WindowResult};

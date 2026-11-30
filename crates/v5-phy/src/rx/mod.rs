//! Stateless RX window decoder (spec section 8): detection by FFT
//! correlation against the per-profile template, timing/SFO line fit,
//! LS-trained T/2 FFE, Kalman-RTS phase smoothing, LDPC decode. Each window
//! is decoded from scratch; only an SFO/CFO hint crosses windows.
//!
//! - [`acquire`]: superframe detection, timing and SFO in a raw window.
//! - [`window`]: the window decoder, from raw samples to codeword payloads.

pub mod acquire;
pub mod window;

pub use acquire::{Acquirer, Detection};
pub use window::{decode_window, KnownSf, Prior, SfResult, WindowDecoder, WindowResult};

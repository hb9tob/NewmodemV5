//! Acquisition primitives: FFT correlation of known band-limited templates
//! (window-wide bank and fractional-lag evaluation) and carrier-offset
//! estimation. Templates are supplied by the caller.

pub mod cfo;
pub mod fd_acquire;

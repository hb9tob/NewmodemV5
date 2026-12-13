//! Acquisition primitives: FFT correlation of known band-limited templates
//! (window-wide bank and fractional-lag evaluation), correlation of sparse
//! known symbols at the symbol rate, carrier-offset estimation and the
//! symbol-rate line of the squared envelope. Templates are supplied by the
//! caller.

pub mod cfo;
pub mod fd_acquire;
pub mod known_symbols;
pub mod rate_line;

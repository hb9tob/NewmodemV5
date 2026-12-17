//! LDPC WiMAX IEEE 802.16e, N = 24 z: 2304 (z = 96) unless another
//! expansion factor is asked for.
//!
//! Rates: 1/2, 2/3, 3/4, 5/6.
//! Encoder: systematic, exploiting dual-diagonal parity structure.
//! Decoder: Layered Normalized Min-Sum (LNMS), SIMD across circulant lanes.

pub mod decoder;
pub mod encoder;
pub mod wimax;

pub use crate::profile_types::LdpcRate;
pub use decoder::LdpcDecoder;
pub use encoder::LdpcEncoder;

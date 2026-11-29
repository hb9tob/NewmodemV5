//! Shared scalar types and physical constants of the audio path.

pub use num_complex::Complex;
pub type Complex64 = Complex<f64>;

/// Audio sample rate of every TX/RX path (Hz).
pub const AUDIO_RATE: u32 = 48_000;

/// Default RRC filter span in symbols.
pub const RRC_SPAN_SYM: usize = 12;

/// Peak level the modulator normalises its passband output to.
pub const PEAK_NORMALIZE: f32 = 0.9;

//! Operator XIT of the Pluto TX: the transmitted I/Q is shifted by this
//! many Hz, read again at every block so a change takes effect during a
//! transmission, without a gap. The TX LO and the dial do not move.

use std::sync::atomic::{AtomicU32, Ordering};

use num_complex::Complex32;
use sdr_dsp::nco::FreqShifter;

/// XIT in Hz, as `f32` bits. One Pluto TX at a time per program.
static XIT_HZ: AtomicU32 = AtomicU32::new(0);

/// Set the XIT (Hz) of every Pluto transmission, the running one included.
pub fn set_xit_hz(hz: f32) {
    XIT_HZ.store(hz.to_bits(), Ordering::Relaxed);
}

/// The XIT in force, Hz.
pub fn xit_hz() -> f32 {
    f32::from_bits(XIT_HZ.load(Ordering::Relaxed))
}

/// Shifts each block of a transmission by the XIT in force.
pub(crate) struct Xit(FreqShifter);

impl Xit {
    pub(crate) fn new(sample_rate_hz: f64) -> Self {
        Self(FreqShifter::new(sample_rate_hz))
    }

    pub(crate) fn apply(&mut self, iq: &mut [Complex32]) {
        self.0.shift(iq, f64::from(xit_hz()));
    }
}

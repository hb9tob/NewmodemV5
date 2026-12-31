//! Dish pointing on the QO-100 lower beacon.
//!
//! The beacon lock tells the LNB error on the middle (BPSK) beacon, so where
//! the lower one is; its level comes from a second NCO of the capture. The
//! receiver LO is placed between the two beacons meanwhile: both are in view
//! on every tuner, whatever the LNB error searched, and away from DC.

use sdr_core::BeaconIq;
use sdr_dsp::pointing::{PointingMeter, PointingTone};
use serde::Serialize;

use crate::beacon::BeaconState;

/// Lower CW beacon of the narrowband transponder, downlink (Hz).
pub const LOWER_BEACON_SKY_HZ: u64 = 10_489_500_000;
/// Receiver LO under the middle beacon while pointing (Hz).
pub const LO_BELOW_BEACON_HZ: u64 = 75_000;

/// Jump of the pointing NCO that spoils the averaged spectra (Hz).
const JUMP_HZ: f64 = 20.0;

/// Payload of the `radio_pointing` event.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PointingLevel {
    /// SNR of the lower beacon in 2.7 kHz (dB), `None` when not heard.
    pub snr_db: Option<f32>,
}

/// Dish pointing under way.
#[derive(Default)]
pub struct Pointing {
    meter: PointingMeter,
    snr_db: Option<f32>,
    center_hz: f64,
    lo_hz: u64,
    /// The tone replaces the listening.
    tone: Option<PointingTone>,
}

/// How far the lower beacon may be from its place (Hz), as the middle one is
/// followed or not.
fn half_range_hz(state: BeaconState) -> f64 {
    match state {
        BeaconState::Locked => 200.0,
        BeaconState::Lost => 1_000.0,
        BeaconState::Searching | BeaconState::NotFound | BeaconState::Correcting => 4_000.0,
    }
}

impl Pointing {
    /// Next I/Q block of the pointing NCO; a level when there is a new one.
    pub fn on_iq(&mut self, block: &BeaconIq, lock: BeaconState) -> Option<PointingLevel> {
        if block.lo_hz != self.lo_hz || (block.center_hz - self.center_hz).abs() > JUMP_HZ {
            self.meter.clear();
        }
        self.lo_hz = block.lo_hz;
        self.center_hz = block.center_hz;
        self.snr_db = self.meter.push(&block.iq, half_range_hz(lock))?;
        Some(PointingLevel {
            snr_db: self.snr_db,
        })
    }

    pub fn set_tone(&mut self, on: bool) {
        self.tone = on.then(PointingTone::new);
    }

    /// The tone over `n` audio samples, when it is on.
    pub fn audio(&mut self, n: usize) -> Option<Vec<f32>> {
        let snr = self.snr_db;
        self.tone.as_mut().map(|t| t.next(n, snr))
    }
}

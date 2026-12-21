//! Backend-agnostic SDR trait surface for the NBFM modem.
//!
//! This crate defines the contract that every SDR backend implements
//! (`PlutoBackend`, `SdrplayBackend`, future `RtlsdrBackend`, …) so
//! the GUI never `use`s a backend by name. The Tauri layer talks to
//! `&dyn SdrBackend` and `Box<dyn SdrDevice>`; controls in the
//! frontend are constructed from a serialized
//! [`BackendCapabilities`] descriptor.
//!
//! Layering — no cycles:
//!
//! ```text
//!   modem-gui   ── ne use aucun backend nommé
//!         │
//!         ▼
//!   sdr-core  (this crate; pure traits, no optional backend deps)
//!         ▲
//!         │ impl
//!   ┌─────┴───────┬────────────────┬──────────────┐
//!   │ sdr-pluto │ sdr-sdrplay  │ sdr-rtlsdr │ (futur)
//!   └──────┬──────┴────────┬───────┴──────────────┘
//!          │               │
//!          └─ sdr-dsp (decim / demod / emphasis / CTCSS)
//! ```
//!
//! The registry that turns this into a runtime list of compiled-in
//! backends lives in `modem-gui/src-tauri/src/sdr_registry.rs`,
//! gated by per-backend cargo features. Putting it there (not here)
//! keeps `sdr-core` cycle-free w.r.t. the backend crates.

#![forbid(unsafe_code)]

pub mod capabilities;
pub mod config;
pub mod device;
pub mod error;
pub mod handle;
pub mod telemetry;
pub mod traits;

pub use capabilities::{
    AgcMode, AntennaChoice, BackendCapabilities, BackendFeatures, ManualGainShape, RadioTuning,
    SampleRateStrategy, TunerOption,
};
pub use config::{rx_audio_shift_for, GainSetting, ManualGainValue, SdrConfig};
pub use device::DeviceDescriptor;
pub use error::SdrError;
pub use handle::SdrCaptureHandle;
pub use telemetry::{
    BeaconIq, BeaconTap, DemodMode, RadioCommand, RadioTelemetry, SpectrumFrame, TuneState,
};
pub use traits::{SdrBackend, SdrDevice, VoiceSink};

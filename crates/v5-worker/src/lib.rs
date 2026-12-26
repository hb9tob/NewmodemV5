//! NewModem V5 streaming orchestration.
//!
//! The RX side turns a live 48 kHz stream into session events with bounded
//! memory and CPU: the capture writes into a non-blocking [`ring`], the
//! [`rx_worker`] slices it into overlapping analysis windows decoded
//! statelessly by `v5-phy`, the [`tracker`] deduplicates superframes and
//! fixes the grid of those whose CTRL failed, and the [`session_store`]
//! reassembles files through `v5-framing`. [`events`] reach the GUI/CLI
//! through the `v5-worker-base` event sink. [`capture`] drains a live
//! capture into the ring.
//!
//! The TX side ([`tx_worker`]) renders a payload into one burst through
//! `v5-link` and plays it with PTT. The [`journal`] records what the modem
//! does (publishable subset of the events, audio queue, encode costs).
//!
//! Connected mode: [`link_rx`] receives the frames of a link, and
//! [`link_worker`] runs the state machine of `v5-arq` on the air.

pub mod capture;
pub mod events;
pub mod follow;
pub mod journal;
pub mod link_rx;
pub mod link_worker;
pub mod ring;
pub mod rx_worker;
pub mod session_disk;
pub mod session_store;
pub mod tracker;
pub mod tx_worker;

pub use capture::spawn_capture_pump;
pub use events::{EndReason, RxEvent};
pub use link_worker::{spawn_link_worker, Air, LinkEvent, LinkRequest, SoundCard};
pub use ring::AudioRing;
pub use rx_worker::{spawn_rx_worker, RxConfig, RxEngine};
pub use tx_worker::{render, spawn_tx_worker, tx_plan, RenderedBurst, TxOutput, TxRequest};

/// Audio rate of the stream (Hz).
pub const FS: f64 = v5_dsp::types::AUDIO_RATE as f64;

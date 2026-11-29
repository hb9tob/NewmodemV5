//! NewModem V5 streaming orchestration.
//!
//! Drives `v5-phy` over live audio: the TX worker turns a file into a burst
//! (framing + PHY + playback), the RX worker slices the capture into
//! overlapping analysis windows, decodes each one statelessly and feeds the
//! decoded codewords to the session store, which deduplicates them by ESI
//! and reassembles files through `v5-framing`. Events reach the GUI/CLI
//! through the `v5-worker-base` event sink.

pub mod rx_worker;
pub mod session_store;
pub mod tx_worker;

//! Worker infrastructure shared by every streaming worker: the event sink
//! trait, the PTT serial controller, the worker join handle, the TX playback
//! runtime, the SSB phone, the tee-to-WAV recording sink, the SDR radio-tab session and
//! the channel sounder.
//!
//! No frame knowledge lives here (`v5-dsp` for `AUDIO_RATE` and the sounder
//! probes, `v5-framing` for MIME codes); frame-aware orchestration is `v5-worker`.

pub mod beacon;
pub mod event_sink;
pub mod pointing;
pub mod ptt;
pub mod radio;
pub mod tx_runtime;
pub mod voice;
pub mod wav_sink;
pub mod worker_handle;

// Channel sounder — TX-side probe-schedule build + RX-side capture
// analyse, designed for two-machine deployments (one operator TX, one
// RX). Wires the `v5-dsp::probe` generators and the matching
// `probe_analyze` measurers into a workflow protected by a wake-up
// tone (VOX/squelch chain) + sync chirp (sample-accurate alignment).
pub mod sounder;

pub use event_sink::{EventSink, EventSinkExt, NoopSink, RecordingSink};
pub use tx_runtime::{
    apply_preemphasis, archive_payload, build_tx_wav_path, next_tx_esi, record_tx_esi,
    run_playback, sanitize_filename, tx_slot_free, write_tx_wav, TxCompleteEvent, TxErrorEvent,
    TxHandle, TxPlan, TxPlanEvent, TxProgressEvent, TX_ESI_FILE,
};
pub use wav_sink::{SharedWavSink, WavSink};
pub use worker_handle::WorkerHandle;

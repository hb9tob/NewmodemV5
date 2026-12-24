//! Events of the RX worker. Each is emitted through the `v5-worker-base`
//! [`EventSink`] with its variant name as the event name and the variant
//! (internally tagged `"event"`) as the JSON payload.
//!
//! `at_s` is the stream time (s, from the first captured sample) of the end
//! of the analysis window that produced the event.

use serde::{Deserialize, Serialize};
use v5_worker_base::{EventSink, EventSinkExt};

/// Why a burst or session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// EOT block decoded.
    Eot,
    /// The SF flagged LAST_SF decoded.
    LastSf,
    /// No codeword of the session for the session timeout.
    Timeout,
    /// A META with another 32-bit session_id took over the CTRL tag.
    SessionChange,
    /// End of the input stream.
    StreamEnd,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event")]
pub enum RxEvent {
    /// A superframe of a profile appeared after silence on that profile.
    SignalDetected { profile: String, at_s: f64 },
    /// A new unique DATA codeword reached the session store (also after
    /// the file is complete: surplus ESIs are counted, not kept).
    CwDecoded {
        /// CTRL tag (low 16 bits of the session_id).
        session: u16,
        /// Full session_id once META is known.
        session_id: Option<u32>,
        esi: u32,
        /// Es/N0 estimate of the SF that carried the codeword (dB).
        snr_db: Option<f64>,
        at_s: f64,
    },
    /// The AppHeader of a session decoded from META.
    MetaRecovered {
        session_id: u32,
        file_size: u32,
        k: u32,
        profile_index: u8,
        at_s: f64,
    },
    /// A session met again took back the blocks received before (session
    /// store on disk): every ESI it now holds, so the block grid shows them.
    SessionRestored {
        /// CTRL tag (low 16 bits of the session_id).
        session: u16,
        session_id: u32,
        esis: Vec<u32>,
        at_s: f64,
    },
    /// Unique ESIs collected for a session (`k` once META is known).
    Progress {
        session: u16,
        unique_esi: u32,
        k: Option<u32>,
        at_s: f64,
    },
    /// File reassembled and written.
    FileComplete {
        session_id: u32,
        path: String,
        filename: String,
        callsign: String,
        bytes: usize,
        at_s: f64,
    },
    /// A burst (EOT / LAST_SF) or a session (timeout, change, stream end)
    /// ended.
    BurstEnd {
        session: u16,
        reason: EndReason,
        complete: bool,
        unique_esi: u32,
        k: Option<u32>,
        at_s: f64,
    },
    /// A burst under way stopped: its next superframe was due and no
    /// window decoded it, while the last one decoded was neither LAST_SF
    /// nor EOT. Reported once per last-decoded superframe.
    SignalLost {
        /// CTRL tag (low 16 bits of the session_id).
        session: u16,
        profile: String,
        /// Stream time (s) of the end of the last superframe decoded.
        last_end_s: f64,
        at_s: f64,
    },
    /// Audio the worker could not keep up with and lost (never silent).
    Backlog { dropped_ms: f64, at_s: f64 },
    /// Display data of the latest SF of the window that decoded (CTRL or
    /// a codeword), at most once per window (`v5-phy` `SfScope`).
    Scope {
        profile: String,
        /// Equalised DATA symbols (re, im), constellation units.
        symbols: Vec<[f32; 2]>,
        /// Times (symbols from the SF start) of the phase points.
        phase_t: Vec<f32>,
        /// Phase observation per known-symbol group (rad).
        phase_obs: Vec<f32>,
        /// Kalman-RTS smoothed phase (rad).
        phase_smooth: Vec<f32>,
        /// Carrier offset of the SF at its centre, beyond the clock part and
        /// the station's RX audio shift (Hz, as `Superframe`).
        cfo_hz: f64,
        /// Rate of the carrier over the SF (Hz/s).
        drift_hz_per_s: f64,
        at_s: f64,
    },
    /// A superframe demodulated in a window (at most once per window; an
    /// SF whose codewords are all known is not demodulated again).
    Superframe {
        profile: String,
        /// Stream time (s) of the centre of CTRL sync symbol 0.
        start_s: f64,
        sfo_ppm: f64,
        /// Carrier offset beyond the clock part and the station's RX audio
        /// shift (Hz; 0 for FM).
        cfo_hz: f64,
        /// Es/N0 estimate (dB).
        snr_db: f64,
        /// RMS of the phase observations around the smoothed track (rad).
        phase_rms_rad: f64,
        /// MER per ring of the data constellation (dB, innermost first).
        ring_mer_db: Vec<f64>,
        /// Codewords decoded in this window (META included), and failed.
        cw_ok: u32,
        cw_failed: u32,
        at_s: f64,
    },
    /// Once per analysis window.
    Stats {
        /// Wall time of the window over the hop (smoothed).
        cpu_duty: f64,
        /// Mean Es/N0 estimate of the SFs decoded in the window (dB).
        snr: Option<f64>,
        /// SFO prior (ppm).
        ppm: Option<f64>,
        /// Wall time spent on this window (ms).
        wall_ms: f64,
        /// Codewords (META included) decoded so far, each SF slot once.
        cw_total: u64,
        hop_s: f64,
        window_s: f64,
        /// Absolute sample index of the end of the window.
        window_end: u64,
        at_s: f64,
    },
}

impl RxEvent {
    pub fn name(&self) -> &'static str {
        match self {
            RxEvent::SignalDetected { .. } => "SignalDetected",
            RxEvent::CwDecoded { .. } => "CwDecoded",
            RxEvent::MetaRecovered { .. } => "MetaRecovered",
            RxEvent::SessionRestored { .. } => "SessionRestored",
            RxEvent::Progress { .. } => "Progress",
            RxEvent::FileComplete { .. } => "FileComplete",
            RxEvent::BurstEnd { .. } => "BurstEnd",
            RxEvent::SignalLost { .. } => "SignalLost",
            RxEvent::Backlog { .. } => "Backlog",
            RxEvent::Scope { .. } => "Scope",
            RxEvent::Superframe { .. } => "Superframe",
            RxEvent::Stats { .. } => "Stats",
        }
    }

    pub fn emit(&self, sink: &dyn EventSink) {
        sink.emit(self.name(), self);
    }

    /// Parse an event from the payload an [`EventSink`] received.
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        serde_json::from_value(v.clone()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_worker_base::RecordingSink;

    #[test]
    fn events_round_trip_through_a_sink() {
        let sink = RecordingSink::new();
        let e = RxEvent::BurstEnd {
            session: 7,
            reason: EndReason::LastSf,
            complete: true,
            unique_esi: 12,
            k: Some(10),
            at_s: 3.5,
        };
        e.emit(&sink);
        let got = sink.events();
        assert_eq!(got[0].0, "BurstEnd");
        assert_eq!(got[0].1["reason"], "last_sf");
        assert_eq!(RxEvent::from_json(&got[0].1), Some(e));
    }
}

//! TX worker: payload -> `v5-link` burst -> audio sink, with PTT.
//!
//! [`render`] builds the 48 kHz samples of one burst (lead-in, superframes,
//! EOT); the lead-in is what opens the repeater and the VOX, no extra tone
//! is added. [`spawn_tx_worker`] renders on a thread and hands the samples
//! to `v5_worker_base::run_playback`, which keys the PTT, plays and reports
//! `tx_plan` / `tx_progress` / `tx_complete` / `tx_error` events.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use io_audio::AudioBackend;
use v5_framing::payload_envelope::PayloadEnvelope;
use v5_framing::raptorq_codec::k_from_payload;
use v5_link::{prepare_burst, BurstSize, LinkError, LinkTxOptions};
use v5_phy::burst::{meta_schedule, padded_packet_count, sf_count};
use v5_phy::profile::CTRL_SYMS;
use v5_phy::{encode_burst_to_samples, Profile};
use v5_worker_base::ptt::SharedPtt;
use v5_worker_base::{
    run_playback, EventSink, EventSinkExt, TxErrorEvent, TxHandle, TxPlan, TxPlanEvent,
};

use crate::FS;

/// One file to send with one profile.
#[derive(Clone, Debug)]
pub struct TxRequest {
    pub profile: Profile,
    pub payload: Vec<u8>,
    /// Filename, callsign, MIME, burst size, first ESI and TX level.
    pub link: LinkTxOptions,
}

/// Where and how the burst is played.
#[derive(Clone, Debug)]
pub struct TxOutput {
    /// Sound-card name as listed by `io_audio::devices`.
    pub device: String,
    pub backend: AudioBackend,
    /// Let the direct ALSA backend fall back to the sound server for the
    /// `default` / `pulse` / `pipewire` aliases (Linux only).
    pub allow_sound_server: bool,
    /// Station property: a plain FM transceiver (no PM slope) needs the
    /// +6 dB/octave shelf painted on by the modem.
    pub preemphasis: bool,
    /// Copy of the played audio (empty: none).
    pub wav_path: String,
}

/// Samples of one burst and its counts.
#[derive(Clone, Debug)]
pub struct RenderedBurst {
    pub samples: Vec<f32>,
    /// RaptorQ source packets K.
    pub k: u32,
    /// DATA codewords sent (burst size padded to whole superframes).
    pub packets: u32,
    pub duration_s: f64,
}

/// Build the burst of `req`.
pub fn render(req: &TxRequest) -> Result<RenderedBurst, LinkError> {
    let prepared = prepare_burst(&req.profile, &req.payload, &req.link)?;
    let samples = encode_burst_to_samples(&req.profile, &prepared.content(), &req.link.phy);
    Ok(RenderedBurst {
        k: prepared.header.k_symbols as u32,
        packets: prepared.packets.len() as u32,
        duration_s: samples.len() as f64 / FS,
        samples,
    })
}

/// Durations and counts of a transmission, by arithmetic only (no
/// RaptorQ, no modulation): what the GUI shows before the operator sends.
pub fn tx_plan(
    profile: &Profile,
    payload_len: usize,
    filename: &str,
    callsign: &str,
    size: BurstSize,
) -> Result<TxPlan, LinkError> {
    let envelope_len = PayloadEnvelope::new(filename, callsign, Vec::new())
        .ok_or(LinkError::Envelope)?
        .encoded_len()
        + payload_len;
    let k = k_from_payload(envelope_len, profile.k_bytes());
    if k > u16::MAX as usize {
        return Err(LinkError::TooLarge(k));
    }
    let n = padded_packet_count(profile, size.wanted(k).max(1));
    let n_k = padded_packet_count(profile, k);
    Ok(TxPlan {
        k_source: k as u32,
        n_initial: n as u32,
        duration_s_initial: burst_duration_s(profile, n),
        duration_s_k: burst_duration_s(profile, n_k),
        seconds_per_cw: profile.symbols_to_s(profile.l_sf()) / profile.n_cw() as f64,
    })
}

/// Burst duration for `packets` DATA codewords (a multiple of N): lead-in,
/// superframes with their META slots, EOT (two CTRL blocks).
pub fn burst_duration_s(profile: &Profile, packets: usize) -> f64 {
    let n_sf = sf_count(profile, packets);
    let metas = meta_schedule(profile, n_sf).iter().filter(|&&m| m).count();
    let syms = profile.lead_in_syms()
        + n_sf * profile.l_sf()
        + metas * profile.l_cw_meta()
        + 2 * CTRL_SYMS;
    profile.symbols_to_s(syms)
}

/// Render `req` and play it on `out` on a new thread. Errors (link layer,
/// audio device) arrive as `tx_error`.
pub fn spawn_tx_worker(
    req: TxRequest,
    out: TxOutput,
    ptt: SharedPtt,
    sink: Arc<dyn EventSink>,
) -> TxHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("v5-tx".into())
        .spawn(move || {
            let burst = match render(&req) {
                Ok(b) => b,
                Err(e) => {
                    sink.emit(
                        "tx_error",
                        TxErrorEvent {
                            message: e.to_string(),
                        },
                    );
                    return;
                }
            };
            sink.emit(
                "tx_plan",
                TxPlanEvent {
                    duration_s: burst.duration_s,
                    total_blocks: burst.packets,
                    wire_bytes: burst.packets * req.profile.k_bytes() as u32,
                    wav_path: out.wav_path.clone(),
                    mode: req.profile.name.to_string(),
                    callsign: req.link.callsign.clone(),
                    filename: req.link.filename.clone(),
                },
            );
            let tx_sink = io_audio::make_sink(out.backend, &out.device, out.allow_sound_server);
            run_playback(
                &out.device,
                burst.samples,
                burst.packets,
                burst.duration_s,
                out.wav_path,
                out.preemphasis,
                tx_sink,
                flag,
                ptt,
                sink,
            );
        })
        .expect("spawn TX worker");
    TxHandle {
        stop,
        thread: Some(thread),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_phy::default_profiles;

    fn request(profile: Profile, len: usize) -> TxRequest {
        TxRequest {
            profile,
            payload: (0..len).map(|i| (i * 7) as u8).collect(),
            link: LinkTxOptions {
                filename: "a.bin".into(),
                callsign: "HB9TOB".into(),
                ..Default::default()
            },
        }
    }

    /// The arithmetic plan matches the rendered burst.
    #[test]
    fn plan_matches_render() {
        for p in [
            default_profiles()[0],
            default_profiles()[3],
            default_profiles()[7],
        ] {
            let req = request(p, 3000);
            let plan = tx_plan(&p, 3000, "a.bin", "HB9TOB", req.link.size).unwrap();
            let burst = render(&req).unwrap();
            assert_eq!(plan.k_source, burst.k, "{}", p.name);
            assert_eq!(plan.n_initial, burst.packets, "{}", p.name);
            // A "more" burst of 3 packets: one superframe.
            let more = TxRequest {
                link: LinkTxOptions {
                    size: BurstSize::Packets(3),
                    first_esi: burst.packets,
                    ..req.link.clone()
                },
                ..req.clone()
            };
            let plan_more = tx_plan(&p, 3000, "a.bin", "HB9TOB", more.link.size).unwrap();
            assert_eq!(plan_more.n_initial, render(&more).unwrap().packets);
            assert_eq!(
                plan_more.n_initial as usize,
                p.n_cw().max(3).div_ceil(p.n_cw()) * p.n_cw()
            );
            assert!(
                (plan.duration_s_initial - burst.duration_s).abs() < 0.05,
                "{}: plan {} s, burst {} s",
                p.name,
                plan.duration_s_initial,
                burst.duration_s
            );
            assert!(plan.duration_s_k <= plan.duration_s_initial);
        }
    }

    #[test]
    fn link_errors_are_reported() {
        let mut req = request(default_profiles()[3], 10);
        req.link.callsign = "WAY-TOO-LONG-CALL".into();
        assert_eq!(render(&req).unwrap_err(), LinkError::Envelope);
    }
}

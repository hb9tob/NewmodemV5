//! cpal-backed `SampleSink` for sound-card output.
//!
//! Extracted verbatim from `modem-worker::tx_worker::run_playback`
//! (phase 3b of the layered-arch refactor). The format selection (F32 →
//! I16 → U16 preference), the mono → N-channel duplication and the
//! per-format clipping are all preserved bit-for-bit so the audio that
//! reaches the sound card is identical to what the OTA-validated
//! pipeline produced before the extraction.

use crate::traits::{sleep_until, IoError, PlaybackHandle, SampleSink};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, SampleRate, SizedSample, SupportedBufferSize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Target ALSA/WASAPI output period, in ms. Mirrors the capture side's
/// `TARGET_BUFFER_MS`: the default period the backend negotiates can be
/// as small as ~10 ms on a Pi 4 USB sound card, which is too short to
/// survive a scheduling stall when the WebKit GUI hogs a core — the
/// memcpy callback misses its deadline and ALSA underruns (audible click
/// / dropout on air). A 100 ms buffer gives the OS audio thread far more
/// slack at the cost of ~100 ms extra latency, irrelevant for a one-shot
/// pre-rendered TX burst. Clamped to the device-reported range; falls
/// back to `Default` if the device refuses the fixed size.
const TX_BUFFER_MS: u32 = 100;

/// Silence written after the last sample before the playback is done, in
/// ms: the device buffer ([`TX_BUFFER_MS`]) and half as much for the mixer
/// behind it. Closing the stream drops what they still hold.
const DRAIN_MS: u32 = TX_BUFFER_MS * 3 / 2;

/// Fills a block with the next mono samples. Runs in the audio thread: no
/// waiting there.
type Fill = Box<dyn FnMut(&mut [f32]) + Send>;

#[derive(Default, Clone, Copy)]
pub struct CpalSink;

impl SampleSink for CpalSink {
    fn play_buffer(
        &self,
        device_name: &str,
        sample_rate: u32,
        samples: Vec<f32>,
        not_before: Instant,
    ) -> Result<PlaybackHandle, IoError> {
        let total_samples = samples.len();
        let samples: Arc<[f32]> = samples.into();
        let pos = Arc::new(AtomicUsize::new(0));
        let fill = || -> Fill {
            let (samples, pos) = (samples.clone(), pos.clone());
            Box::new(move |out| {
                let p = pos.fetch_add(out.len(), Ordering::Relaxed);
                fill_from(out, &samples, p);
            })
        };
        let on_error = || |e| eprintln!("[tx] stream err: {e}");
        let stream = open_stream(device_name, sample_rate, TX_BUFFER_MS, fill, on_error)?;

        sleep_until(not_before);
        stream
            .play()
            .map_err(|e| IoError::Backend(format!("stream.play: {e}")))?;

        let drain = (sample_rate * DRAIN_MS / 1000) as usize;
        Ok(PlaybackHandle::new(pos, total_samples, Box::new(stream)).with_drain(drain))
    }
}

/// Output that stays open and plays silence between buffers, so that a
/// buffer starts within the device latency instead of the time to open it.
pub struct HeldOutput {
    playing: Arc<Mutex<Playing>>,
    failure: Arc<Mutex<Option<String>>>,
    /// See [`PlaybackHandle::with_drain`].
    drain: usize,
    _stream: cpal::Stream,
}

#[derive(Default)]
struct Playing {
    samples: Vec<f32>,
    pos: usize,
}

impl HeldOutput {
    /// `buffer_ms`: device buffer, the latency of [`play`](Self::play).
    pub fn open(device_name: &str, sample_rate: u32, buffer_ms: u32) -> Result<Self, IoError> {
        let playing = Arc::new(Mutex::new(Playing::default()));
        let failure = Arc::new(Mutex::new(None));
        let fill = || -> Fill {
            let playing = playing.clone();
            Box::new(move |out| match playing.try_lock() {
                Ok(mut p) => {
                    fill_from(out, &p.samples, p.pos);
                    p.pos += out.len();
                }
                // Being replaced: it starts with the next block.
                Err(_) => out.fill(0.0),
            })
        };
        let on_error = || {
            let failure = failure.clone();
            move |e: cpal::StreamError| {
                if let Ok(mut f) = failure.lock() {
                    *f = Some(e.to_string());
                }
            }
        };
        let stream = open_stream(device_name, sample_rate, buffer_ms, fill, on_error)?;
        stream
            .play()
            .map_err(|e| IoError::Backend(format!("stream.play: {e}")))?;
        Ok(Self {
            playing,
            failure,
            drain: (sample_rate * buffer_ms * 3 / 2 / 1000) as usize,
            _stream: stream,
        })
    }

    /// Plays `samples` from now on, in place of what was playing.
    pub fn play(&self, samples: Vec<f32>) {
        let mut p = self.playing.lock().expect("output lock");
        *p = Playing { samples, pos: 0 };
    }

    /// The last sample has been played, or the reason why it never will.
    pub fn is_done(&self) -> Result<bool, String> {
        if let Some(e) = self.failure.lock().expect("failure lock").clone() {
            return Err(e);
        }
        let p = self.playing.lock().expect("output lock");
        Ok(p.pos >= p.samples.len() + self.drain)
    }
}

/// Stream on `device_name`, not started. `fill` and `on_error` are asked for
/// a second time if the device refuses the buffer wanted.
fn open_stream<E: FnMut(cpal::StreamError) + Send + 'static>(
    device_name: &str,
    sample_rate: u32,
    buffer_ms: u32,
    fill: impl Fn() -> Fill,
    on_error: impl Fn() -> E,
) -> Result<cpal::Stream, IoError> {
    let device = cpal::default_host()
        .output_devices()
        .map_err(|e| IoError::Backend(format!("output_devices: {e}")))?
        .find(|d| d.name().map(|n| n == device_name).unwrap_or(false))
        .ok_or_else(|| IoError::DeviceNotFound(device_name.to_string()))?;
    let rank = |f: SampleFormat| match f {
        SampleFormat::F32 => 0,
        SampleFormat::I16 => 1,
        SampleFormat::U16 => 2,
        _ => 4,
    };
    let range = device
        .supported_output_configs()
        .map_err(|e| IoError::Backend(format!("supported_output_configs: {e}")))?
        .filter(|c| c.min_sample_rate().0 <= sample_rate && sample_rate <= c.max_sample_rate().0)
        .min_by_key(|c| rank(c.sample_format()))
        .ok_or_else(|| IoError::UnsupportedSampleRate {
            device: device_name.to_string(),
            rate: sample_rate,
        })?;
    // `Unknown` falls through to `Default`. See `TX_BUFFER_MS` for why the
    // default is too small on a Pi 4.
    let wanted = match *range.buffer_size() {
        SupportedBufferSize::Range { min, max } => {
            BufferSize::Fixed((sample_rate * buffer_ms / 1000).clamp(min, max))
        }
        SupportedBufferSize::Unknown => BufferSize::Default,
    };
    let format = range.sample_format();
    let config: cpal::StreamConfig = range.with_sample_rate(SampleRate(sample_rate)).into();

    let build = |buffer_size: BufferSize| {
        let config = cpal::StreamConfig {
            buffer_size,
            ..config.clone()
        };
        let (d, f, e) = (&device, fill(), on_error());
        match format {
            SampleFormat::F32 => build_as::<f32, _>(d, &config, f, e, |v| v),
            SampleFormat::I16 => build_as::<i16, _>(d, &config, f, e, to_i16),
            SampleFormat::U16 => {
                build_as::<u16, _>(d, &config, f, e, |v| (to_i16(v) as i32 + 32768) as u16)
            }
            other => Err(IoError::UnsupportedFormat(format!("{other:?}"))),
        }
    };
    match build(wanted) {
        Err(e) if matches!(wanted, BufferSize::Fixed(_)) => {
            eprintln!("[tx] {wanted:?} refused ({e}), falling back to BufferSize::Default");
            build(BufferSize::Default)
        }
        r => r,
    }
}

fn build_as<T: SizedSample + Send + 'static, E: FnMut(cpal::StreamError) + Send + 'static>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut fill: Fill,
    on_error: E,
    convert: fn(f32) -> T,
) -> Result<cpal::Stream, IoError> {
    let channels = config.channels as usize;
    let mut mono = Vec::new();
    let write = move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
        write_out(out, channels, &mut mono, &mut fill, convert)
    };
    device
        .build_output_stream(config, write, on_error, None)
        .map_err(|e| IoError::Backend(format!("build_output_stream: {e}")))
}

fn write_out<T: Copy>(
    out: &mut [T],
    channels: usize,
    mono: &mut Vec<f32>,
    fill: &mut Fill,
    convert: fn(f32) -> T,
) {
    mono.resize(out.len() / channels, 0.0);
    fill(mono);
    for (frame, &v) in out.chunks_exact_mut(channels).zip(mono.iter()) {
        frame.fill(convert(v));
    }
}

fn to_i16(v: f32) -> i16 {
    (v * 32767.0).clamp(-32768.0, 32767.0) as i16
}

/// The samples from `pos` on, then silence.
fn fill_from(out: &mut [f32], samples: &[f32], pos: usize) {
    let left = samples.get(pos..).unwrap_or_default();
    let n = left.len().min(out.len());
    out[..n].copy_from_slice(&left[..n]);
    out[n..].fill(0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The playback is done only once the device buffer has been refilled
    /// with silence behind the last sample; the progress stops at the end.
    #[test]
    fn done_after_the_device_buffer_has_drained() {
        let samples = vec![0.5f32; 1000];
        let pos = Arc::new(AtomicUsize::new(0));
        let h = PlaybackHandle::new(pos.clone(), samples.len(), Box::new(())).with_drain(300);
        let mut fill: Fill = Box::new(move |out| {
            fill_from(out, &samples, pos.fetch_add(out.len(), Ordering::Relaxed));
        });
        let mut mono = Vec::new();
        let mut out = [1i16; 2 * 400];
        for _ in 0..3 {
            assert!(!h.is_done());
            write_out(&mut out, 2, &mut mono, &mut fill, to_i16);
        }
        assert_eq!(out[2 * 199 + 1], 16383);
        assert_eq!(out[2 * 200], 0);
        assert_eq!(h.pos(), 1000);
        assert!(!h.is_done());
        write_out(&mut out, 2, &mut mono, &mut fill, to_i16);
        assert!(h.is_done());
    }
}

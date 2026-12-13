//! RX pacing modes built on a modem's batch decode.
//!
//! - fast: decode the whole capture once (CPU duty = decode wall / audio
//!   length); the entry latency is the shortest capture prefix that
//!   yields a decoded codeword, found by bisection (audio time).
//! - realtime: audio arrives in `chunk_ms` chunks every `chunk_ms` of wall
//!   time; the decoder is re-run on everything received so far every
//!   `redecode_s` of new audio (back to back when it is slower). Entry
//!   latency and lag are wall-clock measurements.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::modem::{Decode, Modem};
use crate::BenchResult;

/// Audio rate of every capture.
pub const FS: u32 = 48_000;

/// What the RX is given: the capture from the moment it starts listening.
pub struct RxInput<'a> {
    pub samples: &'a [i16],
    /// Time (s, from the first sample) at which the burst becomes audible.
    pub signal_start_s: f64,
    /// RX audio shift of the receiving station (Hz, spec section 1): the
    /// channel's `rx-shift-hz`, known to the receiver as station data.
    pub rx_audio_shift_hz: f64,
}

/// Metrics of one RX run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub entry_ok: bool,
    pub file_ok: bool,
    /// Signal start -> first decoded codeword (s).
    pub latency_s: Option<f64>,
    pub cw_ok: u32,
    pub k: Option<u32>,
    /// Unique DATA ESIs collected (modems that report it).
    pub unique_esi: Option<u32>,
    /// Sessions not recovered at the end (0 or 1 per run).
    pub lost: u32,
    /// Decode wall time / audio duration.
    pub duty: f64,
    /// Realtime only: worst (wall time of a result - end of its audio).
    pub max_lag_s: Option<f64>,
    pub ppm: Option<f64>,
    pub decodes: u32,
}

pub fn write_wav(path: &Path, samples: &[i16]) -> BenchResult<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: FS,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        w.write_sample(s)?;
    }
    w.finalize()?;
    Ok(())
}

fn decode_prefix(modem: &dyn Modem, samples: &[i16], n: usize, dir: &Path) -> BenchResult<Decode> {
    let wav = dir.join("prefix.wav");
    write_wav(&wav, &samples[..n])?;
    modem.decode(&wav, dir)
}

fn finish(last: &Decode, payload: &[u8], audio_s: f64) -> Outcome {
    let file_ok = last.output.as_deref() == Some(payload);
    Outcome {
        entry_ok: last.cw_ok > 0,
        file_ok,
        cw_ok: last.cw_ok,
        k: last.k,
        unique_esi: last.unique_esi,
        lost: u32::from(!file_ok),
        ppm: last.ppm,
        duty: last.wall_s / audio_s.max(1e-9),
        ..Outcome::default()
    }
}

/// Fast pacing (see module doc).
pub fn run_fast(
    modem: &dyn Modem,
    input: &RxInput,
    payload: &[u8],
    dir: &Path,
    resolution_s: f64,
) -> BenchResult<Outcome> {
    if let Some(o) = modem.stream(input, payload, None, dir) {
        return o;
    }
    let n = input.samples.len();
    let audio_s = n as f64 / FS as f64;
    let full = decode_prefix(modem, input.samples, n, dir)?;
    let mut out = finish(&full, payload, audio_s);
    out.decodes = 1;
    if out.entry_ok {
        let step = ((resolution_s * FS as f64) as usize).max(1);
        let mut lo = ((input.signal_start_s * FS as f64) as usize).min(n);
        let mut hi = n;
        while hi - lo > step {
            let mid = lo + (hi - lo) / 2;
            let d = decode_prefix(modem, input.samples, mid, dir)?;
            out.decodes += 1;
            if d.cw_ok > 0 {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        out.latency_s = Some(hi as f64 / FS as f64 - input.signal_start_s);
    }
    Ok(out)
}

/// Realtime pacing (see module doc).
pub fn run_realtime(
    modem: &dyn Modem,
    input: &RxInput,
    payload: &[u8],
    dir: &Path,
    chunk_ms: u32,
    redecode_s: f64,
) -> BenchResult<Outcome> {
    if let Some(o) = modem.stream(input, payload, Some(chunk_ms), dir) {
        return o;
    }
    let n = input.samples.len();
    let audio_s = n as f64 / FS as f64;
    let chunk = (FS as usize * chunk_ms as usize / 1000).max(1);
    let step = ((redecode_s * FS as f64) as usize).max(chunk);
    let t0 = Instant::now();
    // Samples delivered by wall time `t`: whole chunks only.
    let available = |t: Duration| -> usize {
        let chunks = t.as_millis() as usize / chunk_ms as usize;
        (chunks * chunk).min(n)
    };
    let mut end = 0usize;
    let mut busy = 0.0;
    let mut max_lag: f64 = 0.0;
    let mut latency = None;
    let mut decodes = 0;
    let last = loop {
        let target = (end + step).min(n);
        // Wall time at which the chunk holding sample `target` arrives.
        let need_chunks = target.div_ceil(chunk);
        let at = Duration::from_millis((need_chunks * chunk_ms as usize) as u64);
        if let Some(wait) = at.checked_sub(t0.elapsed()) {
            std::thread::sleep(wait);
        }
        end = available(t0.elapsed()).max(target);
        let d = decode_prefix(modem, input.samples, end, dir)?;
        decodes += 1;
        let done = t0.elapsed().as_secs_f64();
        busy += d.wall_s;
        max_lag = max_lag.max(done - end as f64 / FS as f64);
        if latency.is_none() && d.cw_ok > 0 {
            latency = Some(done - input.signal_start_s);
        }
        if end == n {
            break d;
        }
    };
    let mut out = finish(&last, payload, audio_s);
    out.latency_s = latency;
    out.duty = busy / audio_s.max(1e-9);
    out.max_lag_s = Some(max_lag);
    out.decodes = decodes;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modem::TxInfo;
    use std::path::PathBuf;

    /// Fake modem: decodes one codeword per second of audio past
    /// `entry_s`; the file once `full_s` seconds are present.
    struct Fake {
        entry_s: f64,
        full_s: f64,
        payload: Vec<u8>,
    }

    impl Modem for Fake {
        fn id(&self) -> &str {
            "fake"
        }
        fn describe(&self) -> String {
            "fake".into()
        }
        fn transmit(&self, _: &Path, _: &Path, _: &Path) -> BenchResult<TxInfo> {
            Ok(TxInfo { cw_sent: 5 })
        }
        fn decode(&self, wav: &Path, _: &Path) -> BenchResult<Decode> {
            let r = hound::WavReader::open(wav)?;
            let len_s = r.duration() as f64 / FS as f64;
            let cw = if len_s >= self.entry_s {
                1 + (len_s - self.entry_s) as u32
            } else {
                0
            };
            Ok(Decode {
                cw_ok: cw,
                cw_found: cw,
                k: Some(5),
                unique_esi: None,
                output: (len_s >= self.full_s).then(|| self.payload.clone()),
                ppm: Some(1.5),
                wall_s: 0.01,
            })
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("v5-bench-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn fast_finds_the_entry_point() {
        let fake = Fake {
            entry_s: 2.5,
            full_s: 3.5,
            payload: vec![1, 2, 3],
        };
        let samples = vec![0i16; 4 * FS as usize];
        let input = RxInput {
            samples: &samples,
            signal_start_s: 1.0,
            rx_audio_shift_hz: 0.0,
        };
        let dir = scratch("fast");
        let o = run_fast(&fake, &input, &[1, 2, 3], &dir, 0.05).unwrap();
        assert!(o.entry_ok && o.file_ok);
        assert_eq!(o.lost, 0);
        let lat = o.latency_s.unwrap();
        assert!((lat - 1.5).abs() <= 0.05, "latency {lat}");
        assert_eq!(o.ppm, Some(1.5));
        assert!(o.max_lag_s.is_none());
        let wrong = run_fast(&fake, &input, &[9], &dir, 0.05).unwrap();
        assert!(!wrong.file_ok);
        assert_eq!(wrong.lost, 1);
    }

    #[test]
    fn realtime_paces_on_the_wall_clock() {
        let fake = Fake {
            entry_s: 0.6,
            full_s: 1.0,
            payload: vec![7],
        };
        let samples = vec![0i16; FS as usize];
        let input = RxInput {
            samples: &samples,
            signal_start_s: 0.2,
            rx_audio_shift_hz: 0.0,
        };
        let dir = scratch("rt");
        let t0 = Instant::now();
        let o = run_realtime(&fake, &input, &[7], &dir, 20, 0.25).unwrap();
        let wall = t0.elapsed().as_secs_f64();
        assert!(wall >= 1.0, "ran faster than realtime: {wall}");
        assert!(o.entry_ok && o.file_ok);
        assert_eq!(o.decodes, 4);
        // First decode with a codeword covers 0.75 s of audio.
        let lat = o.latency_s.unwrap();
        assert!((0.55..0.9).contains(&lat), "latency {lat}");
        assert!(o.max_lag_s.unwrap() >= 0.0);
    }
}

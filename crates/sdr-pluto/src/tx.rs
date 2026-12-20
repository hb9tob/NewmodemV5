//! Pluto TX path: a whole burst of 48 kHz audio to the AD9361 over iiod.
//!
//! The burst goes through [`Modulator`] block by block, FM or SSB, and each
//! block through one WRITEBUF on `cf-ad9361-dds-core-lpc`: five minutes of
//! I/Q at 576 kS/s would not fit in memory. WRITEBUF blocks once the
//! Pluto's queue is full, so the loop runs at the pace of the DAC.
//!
//! One TX job is: program the chip if it is not ready, open the buffer, key
//! the PA, silence while the amplifier chain closes its relays, the burst,
//! silence until it has left the DAC, un-key. [`PlutoTxGuard`] frees the
//! buffer and releases the PA on every way out.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::device::{self, iio_names, PlutoConfig, PlutoSession, TX_REST_GAIN_DB};
use crate::error::PlutoError;
use crate::iiod::{ChanDir, IiodClient};
use crate::tx_modulator::{Modulator, BLOCK_AUDIO_SAMPLES, BYTES_PER_SCAN, FM_SCALE};
use crate::uplink::{self, OnAir};

pub use crate::tx_modulator::TX_SSB_BANDWIDTH_MAX_HZ;

/// Channel-enable mask for `cf-ad9361-dds-core-lpc`. Bit 0 = voltage0
/// (I), bit 1 = voltage1 (Q). Both on for normal complex TX.
const TX_CHANNEL_MASK: u32 = 0x0000_0003;

/// Kernel-side TX buffer count. The single-buffer default underruns the DAC
/// DMA between WRITEBUF round-trips over a high-latency transport (Pluto over
/// ethernet), silently dropping/repeating data — corrupt symbols with no
/// audible gap, which kills decoding. 16 x 21 ms ≈ 340 ms queued ahead of
/// the DAC.
const TX_KERNEL_BUFFERS: usize = 16;

/// Silence kept on the air after the last data sample is due out of the DAC,
/// before the PA is released.
pub(crate) const TX_DRAIN_MARGIN: Duration = Duration::from_millis(300);

/// Durations of the steps before the first sample of a burst, in order.
pub type TxStages = Vec<(&'static str, Duration)>;

/// `SampleSink`-shaped TX target for Pluto. Cheap to clone: just the
/// config; each job opens its own connections.
#[derive(Clone, Debug)]
pub struct PlutoSink {
    config: PlutoConfig,
}

impl PlutoSink {
    pub fn new(config: PlutoConfig) -> Self {
        Self { config }
    }

    pub(crate) fn config(&self) -> &PlutoConfig {
        &self.config
    }

    /// Send `audio_samples` (48 kHz) on a thread of its own. Returns once
    /// the PA is keyed and the DAC runs, with the [`TxJob`] to poll or drop;
    /// the PA is keyed no earlier than `not_before`, the end of the PTT
    /// guard time, and the burst follows the silence of the chain delay.
    pub fn play_buffer(
        &self,
        audio_samples: Vec<f32>,
        not_before: Instant,
    ) -> Result<TxJob, PlutoError> {
        let total_samples = audio_samples.len();
        let pos = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let failure = Arc::new(Mutex::new(None));
        let (ready_tx, ready_rx) =
            std::sync::mpsc::channel::<Result<(Instant, TxStages), PlutoError>>();

        let pos_thread = Arc::clone(&pos);
        let stop_thread = Arc::clone(&stop);
        let failure_thread = Arc::clone(&failure);
        let config = self.config.clone();
        let thread = thread::spawn(move || {
            let mut laps = Laps::start();
            // The air first: the dial no longer moves the TX LO from here on.
            let burst = uplink::of(&config.uri).go_on_air().and_then(|on_air| {
                let session = device::open_tx(&config)?;
                laps.lap("program");
                Burst::start(session, on_air, audio_samples, not_before, &mut laps)
            });
            match burst {
                Ok(burst) => {
                    let _ = ready_tx.send(Ok((burst.signal_at, laps.stages)));
                    if let Err(e) = burst.run(&pos_thread, &stop_thread) {
                        eprintln!("[pluto-tx] {e}");
                        if let Ok(mut f) = failure_thread.lock() {
                            *f = Some(e.to_string());
                        }
                    }
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        });

        match ready_rx.recv_timeout(Duration::from_secs(15)) {
            Ok(Ok((signal_at, stages))) => Ok(TxJob {
                pos,
                total_samples,
                signal_at,
                stages,
                failure,
                stop,
                thread: Some(thread),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                Err(PlutoError::Stream(
                    "timeout starting Pluto TX thread".into(),
                ))
            }
        }
    }

    /// Run TX on an already-configured session — used by the loopback
    /// test where one Pluto serves both directions. Unlike
    /// [`Self::play_buffer`], this is **synchronous**: it returns
    /// after the entire `audio_samples` buffer has been pushed and
    /// drained. Caller spawns its own thread if it wants async.
    pub fn play_on(
        session: PlutoSession,
        audio_samples: &[f32],
        stop: Arc<AtomicBool>,
    ) -> Result<(), PlutoError> {
        let mut laps = Laps::start();
        let on_air = uplink::of(&session.config.uri).go_on_air()?;
        let audio = audio_samples.to_vec();
        let burst = Burst::start(session, on_air, audio, Instant::now(), &mut laps)?;
        burst.run(&AtomicUsize::new(0), &stop)
    }
}

/// Live handle on a TX job. Same pos / total_samples shape as
/// `io_audio::traits::PlaybackHandle` so the worker's progress code
/// stays unchanged.
pub struct TxJob {
    /// Samples of the burst that have left the DAC.
    pub pos: Arc<AtomicUsize>,
    pub total_samples: usize,
    /// When the first sample of the burst leaves the DAC.
    pub signal_at: Instant,
    /// What the time before it was spent on.
    pub stages: TxStages,
    /// Why the burst stopped before its end (Pluto link lost), once it has.
    pub failure: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TxJob {
    pub fn pos(&self) -> usize {
        self.pos.load(Ordering::Relaxed).min(self.total_samples)
    }

    pub fn total_samples(&self) -> usize {
        self.total_samples
    }

    pub fn is_done(&self) -> bool {
        self.pos.load(Ordering::Relaxed) >= self.total_samples
    }

    /// Cancel any pending push and wait for the worker thread to exit.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for TxJob {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

/// Stopwatch of the steps before a burst.
pub(crate) struct Laps {
    last: Instant,
    stages: TxStages,
}

impl Laps {
    pub(crate) fn start() -> Self {
        Self {
            last: Instant::now(),
            stages: Vec::new(),
        }
    }

    fn lap(&mut self, stage: &'static str) {
        let now = Instant::now();
        self.stages.push((stage, now - self.last));
        self.last = now;
    }
}

/// Key the PA: power UP the TX LO (`altvoltage1`). The F5OEO Pluto firmware
/// traps this `powerdown` write and pulls the amplifier-chain relays on it
/// (`0` = TX LO on → relays engage). Must be written on a healthy (pre-stream)
/// connection. The RX LO (`altvoltage0`) is untouched, so this stays
/// full-duplex (mandatory for QO-100).
fn tx_lo_power_up(client: &mut IiodClient) -> Result<(), PlutoError> {
    client
        .write_chn_attr(
            iio_names::PHY,
            ChanDir::Output,
            "altvoltage1",
            "powerdown",
            "0",
        )
        .map_err(|e| PlutoError::Stream(format!("TX LO power up: {e}")))
}

/// Un-key the PA on a FRESH connection: max the TX attenuation, then power DOWN
/// the TX LO. The firmware traps `altvoltage1 powerdown` = 1 and releases the
/// relays. A post-streaming connection is WRITEBUF-desynced (backpressure
/// short-writes leave it out of step) so its attribute writes silently never
/// reach the firmware — hence a brand-new connection here, mirroring the proven
/// `tx_off` path.
fn tx_lo_power_down(uri: &str) {
    match IiodClient::connect(uri) {
        Ok(mut c) => {
            let _ = c.set_iiod_timeout(2000);
            let _ = device::set_tx_gain_db(&mut c, TX_REST_GAIN_DB);
            if let Err(e) = c.write_chn_attr(
                iio_names::PHY,
                ChanDir::Output,
                "altvoltage1",
                "powerdown",
                "1",
            ) {
                eprintln!("[pluto-tx] PA NOT released: {e}");
            }
            let _ = c.close();
        }
        Err(e) => eprintln!("[pluto-tx] PA NOT released: {e}"),
    }
}

/// Live-set the AD9361 TX hardware gain from an attenuation in dB (non-negative;
/// the chip wants it negated) on a FRESH control connection. The gain register
/// is chip-global, so this takes effect immediately even while a TX buffer is
/// streaming on another connection — the same way SDR Console rides TX power
/// mid-transmission. No-op-safe when idle (just sets the register).
pub fn set_tx_hardwaregain(uri: &str, atten_db: f64) -> Result<(), PlutoError> {
    let mut c = IiodClient::connect(uri)
        .map_err(|e| PlutoError::Stream(format!("set TX power connect: {e}")))?;
    let _ = c.set_iiod_timeout(2000);
    device::set_tx_gain_db(&mut c, -(atten_db.clamp(0.0, 89.75)))?;
    let _ = c.close();
    Ok(())
}

/// RAII teardown of a Pluto TX stream, shared by the bursts and the CW tune.
/// On EVERY exit — the normal end, an early `?`-return (e.g. a failed OPEN),
/// or a panic — it frees the kernel DMA buffer (dropping the streaming
/// socket, which the firmware reaps on EOF), un-keys the PA on a FRESH
/// connection (max attenuation, then TX-LO powerdown → relays release), and
/// leaves the air to the next transmission.
///
/// This is what stops a mid-setup failure from stranding the amplifier relays
/// ON and leaking the single `cf-ad9361-dds-core-lpc` buffer, which wedges
/// every later TX until a Pluto reboot.
pub(crate) struct PlutoTxGuard {
    /// Streaming connection; `Some` until Drop takes it to close it.
    client: Option<IiodClient>,
    /// Set once `open_buffer` succeeded, so Drop issues a matching CLOSE.
    buffer_open: bool,
    /// Fresh-connection URI for the relay-safe power-down.
    uri: String,
    /// Dropped after the PA is released.
    _on_air: OnAir,
}

impl PlutoTxGuard {
    /// Connect to the Pluto at `uri` for one transmission, with a buffer of
    /// `block_iq_samples` and the PA still released.
    fn open(uri: &str, on_air: OnAir, block_iq_samples: usize) -> Result<Self, PlutoError> {
        let mut client = IiodClient::connect(uri)?;
        let _ = client.set_iiod_timeout(5000);
        let mut tx = Self {
            client: Some(client),
            buffer_open: false,
            uri: uri.to_string(),
            _on_air: on_air,
        };
        // Must precede OPEN.
        let _ = tx
            .client()
            .set_buffers_count(iio_names::TX_BUFFER, TX_KERNEL_BUFFERS);
        tx.client()
            .open_buffer(
                iio_names::TX_BUFFER,
                block_iq_samples,
                TX_CHANNEL_MASK,
                false,
            )
            .map_err(|e| PlutoError::Stream(format!("OPEN cf-ad9361-dds-core-lpc: {e}")))?;
        tx.buffer_open = true;
        Ok(tx)
    }

    fn client(&mut self) -> &mut IiodClient {
        self.client
            .as_mut()
            .expect("PlutoTxGuard client present until Drop")
    }

    /// Set the power and key the PA. Only after a healthy OPEN: a failed
    /// one never moves the relays.
    fn key(&mut self, gain_db: f64) -> Result<(), PlutoError> {
        device::set_tx_gain_db(self.client(), gain_db)?;
        tx_lo_power_up(self.client())?;
        // 'fdd' is healthy; 'alert' means the chip is wedged and radiates
        // nothing.
        let ensm = self
            .client()
            .read_dev_attr(iio_names::PHY, "ensm_mode")
            .unwrap_or_else(|e| format!("<err {e}>"));
        if ensm.trim() != "fdd" {
            eprintln!("[pluto-tx] PA keyed with ensm_mode={ensm} (expected fdd)");
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, wire: &[u8]) -> Result<usize, PlutoError> {
        Ok(self.client().write_buffer(iio_names::TX_BUFFER, wire)?)
    }
}

impl Drop for PlutoTxGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.client.take() {
            // Best-effort CLOSE, then drop the socket. Even if the CLOSE reply is
            // lost on a WRITEBUF-desynced streaming connection, dropping the
            // socket EOFs the firmware, which frees the buffer — so the device
            // never wedges the next OPEN (TX or Tune).
            if self.buffer_open {
                let _ = c.close_buffer(iio_names::TX_BUFFER);
            }
            let _ = c.close();
        }
        tx_lo_power_down(&self.uri);
    }
}

/// Duration of `samples` at 48 kHz.
pub(crate) fn audio_duration(samples: usize) -> Duration {
    Duration::from_secs_f64(samples as f64 / sdr_dsp::AUDIO_RATE as f64)
}

/// Blocks of silence sent ahead of a burst, `chain_delay` for the relays.
/// At least one: it starts the DAC.
fn lead_blocks(chain_delay: Duration) -> usize {
    let block = audio_duration(BLOCK_AUDIO_SAMPLES);
    ((chain_delay.as_secs_f64() / block.as_secs_f64()).ceil() as usize).max(1)
}

/// Samples of the burst that have left the DAC at `now`, out of those
/// `pushed`. The Pluto accepts blocks well ahead of the DAC, which runs at a
/// fixed rate from the first push: the clock tells what is on the air.
fn aired_samples(signal_at: Instant, now: Instant, pushed: usize) -> usize {
    let elapsed = now.saturating_duration_since(signal_at).as_secs_f64();
    ((elapsed * sdr_dsp::AUDIO_RATE as f64) as usize).min(pushed)
}

/// Open the TX buffer, key the PA and send the silence of the chain delay.
/// Everything that can take time or fail comes before the PA is keyed.
/// Returns the keyed transmitter and when what is pushed next leaves the DAC.
///
/// No AD9361 TX quadrature calibration here: with the TX LO down it cannot
/// converge and leaves the ENSM in `alert`, radiating nothing until a reboot.
pub(crate) fn key_up(
    config: &PlutoConfig,
    on_air: OnAir,
    block_iq_samples: usize,
    not_before: Instant,
    silence: &mut dyn FnMut() -> Vec<u8>,
    laps: &mut Laps,
) -> Result<(PlutoTxGuard, Instant), PlutoError> {
    let mut tx = PlutoTxGuard::open(&config.uri, on_air, block_iq_samples)?;
    laps.lap("open");
    // The PA never keys before the PTT guard time is over: the station
    // relays switch cold.
    thread::sleep(not_before.saturating_duration_since(Instant::now()));
    laps.lap("ptt_guard");
    tx.key(-config.tx_attenuation_db.abs())?;
    laps.lap("key");

    let chain_delay = Duration::from_millis(config.tx_chain_delay_ms.into());
    let blocks = lead_blocks(chain_delay);
    tx.push(&silence())?;
    let signal_at = Instant::now() + audio_duration(blocks * BLOCK_AUDIO_SAMPLES);
    for _ in 1..blocks {
        tx.push(&silence())?;
    }
    laps.lap("lead");
    Ok((tx, signal_at))
}

/// A keyed burst, its lead of silence on its way to the DAC.
struct Burst {
    modulator: Modulator,
    tx: PlutoTxGuard,
    /// When its first sample leaves the DAC.
    signal_at: Instant,
}

impl Burst {
    fn start(
        session: PlutoSession,
        on_air: OnAir,
        audio: Vec<f32>,
        not_before: Instant,
        laps: &mut Laps,
    ) -> Result<Self, PlutoError> {
        let mut modulator = Modulator::new(&session, audio);
        laps.lap("modulate");
        let (tx, signal_at) = key_up(
            &session.config,
            on_air,
            modulator.block_iq_samples(),
            not_before,
            &mut || modulator.silence(),
            laps,
        )?;
        Ok(Self {
            modulator,
            tx,
            signal_at,
        })
    }

    /// Send the burst and wait until it has left the DAC; `pos` follows what
    /// is on the air and reaches the end only then. `stop` ends it at once.
    /// A block the Pluto does not take (link lost, iiod timeout) ends the
    /// burst with an error: the PA is released and `pos` stays where the
    /// air stopped.
    fn run(mut self, pos: &AtomicUsize, stop: &AtomicBool) -> Result<(), PlutoError> {
        let total = self.modulator.samples();
        // The end is reported once the burst is out.
        let last_pos = total.saturating_sub(1);
        let signal_at = self.signal_at;
        let report = |pushed: usize| {
            let aired = aired_samples(signal_at, Instant::now(), pushed);
            pos.store(aired.min(last_pos), Ordering::Relaxed);
        };
        let lost = |e: PlutoError| {
            let at = Instant::now().saturating_duration_since(signal_at);
            PlutoError::Stream(format!(
                "Pluto link lost {:.1} s into the burst: {e}",
                at.as_secs_f64()
            ))
        };
        let mut from = 0;
        while from < total && !stop.load(Ordering::Relaxed) {
            let wire = self.modulator.block(from);
            push_all(&mut self.tx, &wire).map_err(lost)?;
            from += BLOCK_AUDIO_SAMPLES;
            report(from);
        }

        // WRITEBUF returns once the Pluto has *accepted* a block: keep the DAC
        // fed with silence until the data is out, then release the PA.
        let end = signal_at + audio_duration(total) + TX_DRAIN_MARGIN;
        while Instant::now() < end && !stop.load(Ordering::Relaxed) {
            let silence = self.modulator.silence();
            push_all(&mut self.tx, &silence).map_err(lost)?;
            report(total);
        }
        // The PA is released before the end is reported.
        drop(self.tx);
        if !stop.load(Ordering::Relaxed) {
            pos.store(total, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Push all of `wire`: the Pluto may take a block in several parts, never
/// in none.
fn push_all(tx: &mut PlutoTxGuard, wire: &[u8]) -> Result<(), PlutoError> {
    let mut sent = 0;
    while sent < wire.len() {
        match tx.push(&wire[sent..])? {
            0 => return Err(PlutoError::Stream("WRITEBUF took no byte".into())),
            n => sent += n,
        }
    }
    Ok(())
}

/// Emit an unmodulated CW carrier for antenna/PA/QO-100 "tune": a clean tone
/// 1.2 kHz above TX_LO (off the LO-leakage spot). **Full-duplex** — it opens
/// only a TX buffer and writes TX_LO (`altvoltage1`) + TX hardwaregain
/// (`voltage0`); it does NOT touch the sample rate / FIR / RX_LO, so a
/// concurrent RX keeps running and the operator can watch the carrier on the
/// downlink. Blocks until `stop` is set or `max_secs` elapses (a hard safety
/// ceiling). TX attenuation is read live from `atten_centidb` (dB × 100) and
/// written to the AD9361 on every change, so the level can be ridden during tune.
pub fn run_tune_carrier(
    uri: &str,
    tx_lo_hz: u64,
    sample_rate_hz: u64,
    stop: &AtomicBool,
    atten_centidb: &AtomicU32,
    max_secs: u64,
) -> Result<(), PlutoError> {
    let uplink = uplink::of(uri);
    let on_air = uplink.go_on_air()?;
    {
        // TX_LO only (altvoltage1) — RX_LO (altvoltage0) is left untouched.
        let mut control = IiodClient::connect(uri)
            .map_err(|e| PlutoError::Stream(format!("tune connect: {e}")))?;
        device::tune_tx_lo(&mut control, tx_lo_hz)?;
        uplink.lo_written(tx_lo_hz);
        let _ = control.close();
    }

    // Pre-generate an integer number of 1200 Hz tone periods, so repeatedly
    // pushing the SAME buffer forms a phase-seamless continuous carrier. (The
    // iiod CYCLIC mode returns 0 on this firmware — we do "manual cyclic".)
    let tone_hz = 1200.0_f64;
    let period = (sample_rate_hz as f64 / tone_hz).round().max(1.0) as usize; // 480 @ 576k
    let n = period * 10; // ~4800 IQ — fills the kernel buffer comfortably
    let amp = 0.5_f64 * FM_SCALE as f64; // −6 dBFS digital, clean headroom
    let mut wire = vec![0u8; n * BYTES_PER_SCAN];
    for k in 0..n {
        let ph = std::f64::consts::TAU * tone_hz * (k as f64) / sample_rate_hz as f64;
        let i = (ph.cos() * amp).round() as i16;
        let q = (ph.sin() * amp).round() as i16;
        let off = k * BYTES_PER_SCAN;
        wire[off..off + 2].copy_from_slice(&i.to_le_bytes());
        wire[off + 2..off + 4].copy_from_slice(&q.to_le_bytes());
    }

    let gain_db = |centidb: u32| -(centidb as f64 / 100.0);
    let mut tx = PlutoTxGuard::open(uri, on_air, n)?;
    let mut last_centidb = atten_centidb.load(Ordering::Relaxed);
    tx.key(gain_db(last_centidb))?;
    eprintln!(
        "[pluto-tune] carrier ON: TX_LO {tx_lo_hz} Hz (+{tone_hz} Hz), atten {:.2} dB, ≤{max_secs}s",
        last_centidb as f64 / 100.0
    );

    let start = Instant::now();
    while !stop.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(max_secs) {
        let centidb = atten_centidb.load(Ordering::Relaxed);
        if centidb != last_centidb {
            last_centidb = centidb;
            let _ = device::set_tx_gain_db(tx.client(), gain_db(centidb));
        }
        // Repeat the same integer-period buffer; on backpressure write_buffer
        // returns 0 and we simply re-push next iteration (no phase drift).
        let _ = tx.push(&wire);
    }
    drop(tx);
    eprintln!("[pluto-tune] carrier OFF (TX LO powered down → relays release)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lead_covers_the_relays() {
        let ms = Duration::from_millis;
        // Blocks of 21.3 ms.
        assert_eq!(lead_blocks(ms(0)), 1);
        assert_eq!(lead_blocks(ms(21)), 1);
        assert_eq!(lead_blocks(ms(100)), 5);
    }

    #[test]
    fn the_position_follows_the_dac_not_the_queue() {
        let at = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(aired_samples(at + s(1), at, 48_000), 0);
        assert_eq!(aired_samples(at, at + s(1), 144_000), 48_000);
        assert_eq!(aired_samples(at, at + s(9), 144_000), 144_000);
    }
}

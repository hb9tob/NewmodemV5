//! Radio-tab session: hybrid tuner policy + capture↔GUI bridge.
//!
//! Two pieces:
//!   - [`RadioTuner`] — a pure, hardware-free state machine that decides,
//!     for a requested RF frequency, whether to fine-tune digitally (a
//!     glitch-free NCO offset inside the captured band) or retune the
//!     hardware LO. It also knows how to recenter the LO. Fully unit-
//!     tested; no IO, no threads.
//!   - [`spawn_session`] — a thread that sits between the SDR capture
//!     thread and the RX decode worker. It forwards the decoded audio on
//!     unchanged (so the decode worker is untouched), tees a copy to an
//!     optional [`AudioMonitor`] for live listening (in SSB through
//!     [`SsbListening`], at its natural frequency), forwards capture
//!     telemetry (spectra / S-meter / tune state) to the GUI as named
//!     events, and translates GUI [`RadioUiCommand`]s into backend
//!     [`RadioCommand`]s via the tuner.
//!
//! A separate thread keeps the RX worker free of radio concerns, and the
//! monitor's cpal `Stream` is `!Send` on Windows, so it must be owned by
//! one thread (this one), which also has the audio to feed it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use io_audio::AudioMonitor;
use sdr_core::config::GainSetting;
use sdr_core::telemetry::{DemodMode, RadioCommand, RadioTelemetry};
use sdr_core::RadioTuning;
use sdr_dsp::SsbListening;

use crate::beacon::{
    self, ActivityProbe, BeaconAction, BeaconConfig, BeaconInput, BeaconLock, BeaconState,
};
use crate::event_sink::{EventSink, EventSinkExt};
use crate::pointing::{Pointing, LOWER_BEACON_SKY_HZ, LO_BELOW_BEACON_HZ};

/// Audio sample rate of the monitored stream.
const MONITOR_SAMPLE_RATE: u32 = v5_dsp::types::AUDIO_RATE;

/// Poll period on the audio input — also the worst-case latency before a
/// queued GUI command or telemetry frame is serviced.
const TICK: Duration = Duration::from_millis(20);

/// Hybrid digital-NCO + hardware-LO tuner. Pure policy: given a target RF
/// frequency it returns the [`RadioCommand`] to realise it, updating its
/// own model of where the receiver sits. No hardware, no IO.
///
/// Frequency model: the operator listens at `displayed_rf = lo +
/// digital_offset`. Small moves change `digital_offset` only (the
/// captured band already contains the wanted signal); large moves — or
/// moves that would put the channel on DC for a zero-IF tuner — retune
/// the LO and reset the offset to its nominal value.
#[derive(Clone, Debug)]
pub struct RadioTuner {
    displayed_rf_hz: u64,
    lo_hz: u64,
    /// Digital offset the LO is placed to achieve after a retune. `0` for
    /// DC-capable backends (Pluto), `-lo_offset_hz` for zero-IF tuners
    /// (so the channel sits clear of the DC spike).
    nominal_digital_offset_hz: f64,
    dc_tunable: bool,
    dc_guard_hz: f64,
    input_rate_hz: u32,
    /// Digital half-window in Hz: a move stays digital (no LO retune) while the
    /// channel is within ±this of the LO. Defaults to `(0.5 − EDGE_MARGIN) ·
    /// span`; widened for QO-100, see [`Self::pin_lo`].
    digital_window_hz: f64,
}

/// Fraction of the captured span kept clear at each band edge: a move stays
/// digital only while the channel sits inside the inner `1 − 2·EDGE_MARGIN`
/// of the band, otherwise the LO retunes. So the digital half-window is
/// `(0.5 − EDGE_MARGIN) · span`.
const EDGE_MARGIN_FRAC: f64 = 0.15;

impl RadioTuner {
    /// Seed the tuner from the backend's tuning capabilities and the
    /// initial RF frequency the capture opened at. The LO is assumed
    /// placed so the channel sits at the nominal offset.
    pub fn new(tuning: &RadioTuning, initial_rf_hz: u64, input_rate_hz: u32) -> Self {
        let nominal = -tuning.lo_offset_hz;
        // LO such that displayed - lo = nominal  ⇒  lo = displayed - nominal.
        let lo = (initial_rf_hz as f64 - nominal).max(0.0) as u64;
        Self {
            displayed_rf_hz: initial_rf_hz,
            lo_hz: lo,
            nominal_digital_offset_hz: nominal,
            dc_tunable: tuning.dc_tunable,
            dc_guard_hz: tuning.dc_guard_hz,
            input_rate_hz,
            digital_window_hz: (0.5 - EDGE_MARGIN_FRAC) * input_rate_hz as f64,
        }
    }

    /// Keep the hardware LO where it is for every channel of the captured
    /// band, DC included (QO-100: the beacon stays in the capture and the
    /// whole transponder in view).
    pub fn pin_lo(&mut self) {
        self.digital_window_hz = 0.49 * self.input_rate_hz as f64;
        self.dc_guard_hz = 0.0;
    }

    /// RF frequency to open a capture at so that its hardware LO lands on
    /// `lo_hz` (the inverse of the LO placement in [`Self::new`]). Used to
    /// reopen the capture on the LO the operator left, e.g. the QO-100
    /// beacon kept at the spectrum centre, before tuning the channel.
    pub fn open_rf_for_lo(tuning: &RadioTuning, lo_hz: u64) -> u64 {
        (lo_hz as f64 - tuning.lo_offset_hz).max(0.0) as u64
    }

    pub fn displayed_rf_hz(&self) -> u64 {
        self.displayed_rf_hz
    }
    pub fn lo_hz(&self) -> u64 {
        self.lo_hz
    }

    /// Decide how to move the receiver to `target_rf_hz` and update the
    /// internal model. Returns the command to send to the capture thread.
    pub fn tune_to(&mut self, target_rf_hz: u64) -> RadioCommand {
        let d = target_rf_hz as f64 - self.lo_hz as f64;
        // Stay digital while the channel is within the digital half-window of the
        // LO (default ±0.35·span; wider for QO-100, see `pin_lo`).
        let within_window = d.abs() <= self.digital_window_hz;
        let dc_ok = self.dc_tunable || d.abs() >= self.dc_guard_hz;
        if within_window && dc_ok {
            self.displayed_rf_hz = target_rf_hz;
            RadioCommand::SetDigitalOffset(d as f32)
        } else {
            self.retune_lo_to(target_rf_hz)
        }
    }

    /// Recenter the LO so the digital offset returns to nominal while the
    /// displayed frequency stays put. Useful after a chain of digital
    /// fine-tunes has walked the channel toward a band edge.
    pub fn recenter(&mut self) -> RadioCommand {
        self.retune_lo_to(self.displayed_rf_hz)
    }

    /// Put the LO on `lo_hz` and the receiver on `target_rf_hz`.
    pub fn place(&mut self, lo_hz: u64, target_rf_hz: u64) -> RadioCommand {
        self.lo_hz = lo_hz;
        self.displayed_rf_hz = target_rf_hz;
        RadioCommand::RetuneLo {
            lo_hz,
            new_digital_offset_hz: (target_rf_hz as f64 - lo_hz as f64) as f32,
        }
    }

    /// Place the LO so the wanted signal lands at the nominal digital
    /// offset for `target_rf_hz`, and update the model.
    fn retune_lo_to(&mut self, target_rf_hz: u64) -> RadioCommand {
        let new_lo = (target_rf_hz as f64 - self.nominal_digital_offset_hz).max(0.0) as u64;
        self.place(new_lo, target_rf_hz)
    }

    /// Captured I/Q rate (RF spectrum span) the tuner was seeded with.
    pub fn input_rate_hz(&self) -> u32 {
        self.input_rate_hz
    }
}

/// Commands the GUI sends to the radio session (translated into backend
/// [`RadioCommand`]s and/or applied to the monitor).
#[derive(Clone, Debug)]
pub enum RadioUiCommand {
    /// Tune to an absolute RF frequency, in Hz (digital or LO, decided by
    /// the tuner).
    SetFreq(u64),
    /// Recenter the LO at the current displayed frequency.
    Recenter,
    SetGain(GainSetting),
    SetAntenna(String),
    SetDeviation(f32),
    /// Switch demodulation mode (NBFM ↔ SSB-USB).
    SetDemodMode(DemodMode),
    /// SSB channel bandwidth in Hz (2200 / 2400 / 2700).
    SetSsbBandwidth(f32),
    /// Audio squelch threshold, dBFS of channel power
    /// (`f32::NEG_INFINITY` = off).
    SetSquelch(f32),
    /// Monitor playback gain (1.0 = unity).
    SetVolume(f32),
    /// Start/stop/redirect audio monitoring. `None` stops it.
    SetMonitorDevice(Option<String>),
    /// Noise reduction of the SSB listening, strength 0 to 1 (`None` = off).
    SetNoiseReduction(Option<f32>),
    /// Cut the listening, the decoder still hears (voice TX).
    SetMuted(bool),
    /// The tuned point is the beacon: set the LNB LO from it and search
    /// again. Ignored while locked, or without a beacon lock.
    CalibrateBeacon,
    /// LNB LO (Hz) typed by the operator: the dial stays, the receiver
    /// moves, and the beacon is searched again.
    SetLnb(u64),
    /// Operator RIT (Hz), added to the beacon correction on the channel.
    SetOperatorRit(f64),
    /// Dish pointing on the lower beacon, on or off. Ignored without a
    /// beacon lock.
    SetPointing(bool),
    /// Tell the pointing by a tone in place of the listening.
    SetPointingTone(bool),
}

/// Receiver settings the listening audio depends on.
#[derive(Clone, Copy, Debug)]
pub struct ListenPlan {
    pub mode: DemodMode,
    pub audio_shift_hz: f32,
    pub ssb_bandwidth_hz: f32,
}

/// The audio output of the operator and what comes before it.
struct Listener {
    plan: ListenPlan,
    /// `None` in FM: the receiver's audio as it is.
    ssb: Option<SsbListening>,
    noise_reduction: Option<f32>,
    muted: bool,
    /// cpal `Stream` is `!Send`: built and owned by the session thread.
    monitor: Option<AudioMonitor>,
    pointing: Option<Pointing>,
}

impl Listener {
    fn new(plan: ListenPlan) -> Self {
        let mut l = Self {
            plan,
            ssb: None,
            noise_reduction: None,
            muted: false,
            monitor: None,
            pointing: None,
        };
        l.rebuild();
        l
    }

    fn rebuild(&mut self) {
        self.ssb = match self.plan.mode {
            DemodMode::Nbfm => None,
            DemodMode::SsbUsb => Some(SsbListening::new(
                self.plan.audio_shift_hz,
                self.plan.ssb_bandwidth_hz,
            )),
        };
        self.set_noise_reduction(self.noise_reduction);
    }

    fn set_noise_reduction(&mut self, strength: Option<f32>) {
        self.noise_reduction = strength;
        if let Some(ssb) = self.ssb.as_mut() {
            ssb.set_noise_reduction(strength);
        }
    }

    fn push(&mut self, chunk: &[f32]) {
        if let Some(m) = self.monitor.as_ref() {
            if let Some(tone) = self.pointing.as_mut().and_then(|p| p.audio(chunk.len())) {
                m.push(&tone);
                return;
            }
            let mut audio = match self.ssb.as_mut() {
                Some(ssb) => ssb.process(chunk),
                None => chunk.to_vec(),
            };
            if self.muted {
                audio.fill(0.0);
            }
            m.push(&audio);
        }
    }
}

/// Beacon lock of a QO-100 session.
pub struct BeaconSetup {
    pub config: BeaconConfig,
    /// Fixed offset of the receiver LO over the beacon (Hz): 0 for tuners
    /// that receive on DC.
    pub lo_offset_hz: u64,
    pub activity: ActivityProbe,
}

impl BeaconSetup {
    /// Receiver LO that keeps the beacon at its place for an LNB LO (Hz).
    pub fn rx_lo_hz(&self, lnb_lo_hz: u64) -> u64 {
        self.config.beacon_sky_hz.saturating_sub(lnb_lo_hz) + self.lo_offset_hz
    }
}

/// Payload of the `radio_lnb_corrected` event: the settings to keep.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct LnbCorrection {
    pub lnb_lo_hz: u64,
    /// Receiver frequency of the dial, which did not move on the sky.
    pub rx_freq_hz: u64,
    pub rx_lo_hz: u64,
    /// The RX must be restarted on them (else already applied).
    pub restart: bool,
}

/// The running beacon lock, as the session thread sees it.
struct BeaconLink {
    setup: BeaconSetup,
    input: Sender<BeaconInput>,
    actions: Receiver<BeaconAction>,
    thread: JoinHandle<()>,
    lnb_lo_hz: u64,
    rit_hz: f64,
    state: BeaconState,
    /// Dish pointing: the receiver LO is between the beacons.
    pointing: bool,
}

impl BeaconLink {
    fn spawn(setup: BeaconSetup) -> Self {
        let (input, input_rx) = mpsc::channel();
        let (actions_tx, actions) = mpsc::channel();
        let config = setup.config;
        let activity = Arc::clone(&setup.activity);
        let thread = thread::spawn(move || {
            beacon::run(BeaconLock::new(config), &input_rx, &actions_tx, &activity);
        });
        Self {
            input,
            actions,
            thread,
            lnb_lo_hz: config.lnb_lo_hz,
            rit_hz: config.rit_hz,
            state: BeaconState::Searching,
            pointing: false,
            setup,
        }
    }

    /// Receiver LO for the LNB LO in force (Hz).
    fn rx_lo_hz(&self) -> u64 {
        if self.pointing {
            let beacon = self.setup.config.beacon_sky_hz;
            beacon.saturating_sub(self.lnb_lo_hz + LO_BELOW_BEACON_HZ)
        } else {
            self.setup.rx_lo_hz(self.lnb_lo_hz)
        }
    }

    /// Dish pointing starts or ends: the dial stays, the receiver LO moves.
    fn set_pointing(
        &mut self,
        on: bool,
        tuner: &mut RadioTuner,
        control: &Sender<RadioCommand>,
        listener: &mut Listener,
    ) {
        if on == self.pointing {
            return;
        }
        self.pointing = on;
        listener.pointing = on.then(Pointing::default);
        let _ = control.send(tuner.place(self.rx_lo_hz(), tuner.displayed_rf_hz()));
        self.tap_pointing(control);
        let _ = self.input.send(BeaconInput::Pointing(on));
    }

    /// Put the pointing NCO on the lower beacon, or stop it.
    fn tap_pointing(&self, control: &Sender<RadioCommand>) {
        let hz = LOWER_BEACON_SKY_HZ as f64 - self.lnb_lo_hz as f64;
        let _ = control.send(RadioCommand::SetPointingTap(self.pointing.then_some(hz)));
    }

    /// Carry out what the lock asked for since the last call.
    fn service(
        &mut self,
        tuner: &mut RadioTuner,
        control: &Sender<RadioCommand>,
        sink: &dyn EventSink,
    ) {
        while let Ok(action) = self.actions.try_recv() {
            match action {
                BeaconAction::Tap(tap) => {
                    let _ = control.send(RadioCommand::SetBeaconTap(tap));
                }
                BeaconAction::Rit(hz) => {
                    self.rit_hz = hz;
                    let _ = control.send(RadioCommand::SetRit(hz));
                }
                BeaconAction::Status(status) => {
                    self.state = status.state;
                    sink.emit("radio_beacon", status);
                }
                BeaconAction::Message(message) => sink.emit("radio_beacon_message", message),
                BeaconAction::Lnb { lnb_lo_hz, restart } => {
                    let sky = tuner.displayed_rf_hz() + self.lnb_lo_hz;
                    self.move_lnb(lnb_lo_hz, sky, restart, tuner, control, sink);
                }
            }
        }
    }

    /// Take a new LNB LO with the dial on `sky_hz`: the receiver LO follows.
    fn move_lnb(
        &mut self,
        lnb_lo_hz: u64,
        sky_hz: u64,
        restart: bool,
        tuner: &mut RadioTuner,
        control: &Sender<RadioCommand>,
        sink: &dyn EventSink,
    ) {
        self.lnb_lo_hz = lnb_lo_hz;
        let correction = LnbCorrection {
            lnb_lo_hz,
            rx_freq_hz: sky_hz.saturating_sub(lnb_lo_hz),
            rx_lo_hz: self.rx_lo_hz(),
            restart,
        };
        sink.emit("radio_lnb_corrected", correction);
        if !restart {
            let _ = control.send(tuner.place(correction.rx_lo_hz, correction.rx_freq_hz));
            if self.pointing {
                self.tap_pointing(control);
            }
        }
    }

    /// The operator set the LNB LO.
    fn realign(
        &mut self,
        lnb_lo_hz: u64,
        sky_hz: u64,
        tuner: &mut RadioTuner,
        control: &Sender<RadioCommand>,
        sink: &dyn EventSink,
    ) {
        self.move_lnb(lnb_lo_hz, sky_hz, false, tuner, control, sink);
        // As the lock does on its side, without waiting for its answer.
        self.rit_hz = 0.0;
        let _ = self.input.send(BeaconInput::Realign(lnb_lo_hz));
    }

    fn stop(self) {
        drop(self.input);
        let _ = self.thread.join();
    }
}

/// Handle to a running radio session. Drop or [`Self::stop`] to tear it
/// down (also stops monitoring).
pub struct RadioSessionHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RadioSessionHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for RadioSessionHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

/// Spawn the radio session thread. Returns its handle plus the audio
/// `Receiver` the RX decode worker should consume (the session forwards
/// each chunk through unchanged).
#[allow(clippy::too_many_arguments)]
pub fn spawn_session(
    audio_in: Receiver<Vec<f32>>,
    telemetry: Receiver<RadioTelemetry>,
    control: Sender<RadioCommand>,
    ui_cmds: Receiver<RadioUiCommand>,
    sink: Arc<dyn EventSink>,
    mut tuner: RadioTuner,
    beacon: Option<BeaconSetup>,
    listen: ListenPlan,
) -> (RadioSessionHandle, Receiver<Vec<f32>>) {
    let (audio_out, audio_rx) = mpsc::channel::<Vec<f32>>();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();

    let thread = thread::spawn(move || {
        let mut listener = Listener::new(listen);
        let mut beacon = beacon.map(BeaconLink::spawn);

        loop {
            if stop_thread.load(Ordering::Relaxed) {
                break;
            }

            // 1. Audio: forward to the decode worker, tee to the monitor.
            match audio_in.recv_timeout(TICK) {
                Ok(chunk) => {
                    listener.push(&chunk);
                    if audio_out.send(chunk).is_err() {
                        // Decode worker hung up — nothing left to do.
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }

            // 2. Telemetry → named GUI events; beacon I/Q → its lock.
            while let Ok(t) = telemetry.try_recv() {
                match (t, beacon.as_ref()) {
                    (RadioTelemetry::BeaconIq(block), Some(b)) => {
                        let _ = b.input.send(BeaconInput::Iq(block));
                    }
                    (RadioTelemetry::PointingIq(block), Some(b)) => {
                        let level = listener
                            .pointing
                            .as_mut()
                            .and_then(|p| p.on_iq(&block, b.state));
                        if let Some(level) = level {
                            sink.emit("radio_pointing", level);
                        }
                    }
                    (t, _) => forward_telemetry(sink.as_ref(), t),
                }
            }
            if let Some(b) = beacon.as_mut() {
                b.service(&mut tuner, &control, sink.as_ref());
            }

            // 3. GUI commands → backend commands / monitor changes.
            while let Ok(cmd) = ui_cmds.try_recv() {
                match (cmd, beacon.as_mut()) {
                    (RadioUiCommand::CalibrateBeacon, Some(b)) => {
                        if b.state != BeaconState::Locked {
                            let sky = b.setup.config.beacon_sky_hz;
                            let at = tuner.displayed_rf_hz() as f64 + b.rit_hz;
                            let lnb = sky.saturating_sub(at.round() as u64);
                            b.realign(lnb, sky, &mut tuner, &control, sink.as_ref());
                        }
                    }
                    (RadioUiCommand::SetLnb(lnb), Some(b)) => {
                        let sky = tuner.displayed_rf_hz() + b.lnb_lo_hz;
                        b.realign(lnb, sky, &mut tuner, &control, sink.as_ref());
                    }
                    // Locked: the place of the LO is the beacon's, not the
                    // channel's. Else the operator may be looking for it
                    // anywhere, and the LO goes to the dial.
                    (RadioUiCommand::Recenter, Some(b)) if b.state == BeaconState::Locked => {
                        let _ = control.send(tuner.place(b.rx_lo_hz(), tuner.displayed_rf_hz()));
                    }
                    (RadioUiCommand::SetPointing(on), Some(b)) => {
                        b.set_pointing(on, &mut tuner, &control, &mut listener);
                    }
                    (cmd, _) => apply_ui_command(cmd, &mut tuner, &control, &mut listener),
                }
            }
        }
        if let Some(b) = beacon {
            b.stop();
        }
    });

    (
        RadioSessionHandle {
            stop,
            thread: Some(thread),
        },
        audio_rx,
    )
}

fn forward_telemetry(sink: &dyn EventSink, t: RadioTelemetry) {
    match t {
        RadioTelemetry::RfSpectrum(frame) => sink.emit("radio_spectrum", frame),
        RadioTelemetry::AudioSpectrum(frame) => sink.emit("radio_audio_spectrum", frame),
        RadioTelemetry::SMeter {
            channel_power_dbfs,
            seq,
        } => sink.emit(
            "radio_smeter",
            serde_json::json!({ "channel_power_dbfs": channel_power_dbfs, "seq": seq }),
        ),
        RadioTelemetry::Tune(state) => sink.emit("radio_tune_state", state),
        RadioTelemetry::AudioLevel { peak, rms, seq } => sink.emit(
            "radio_audio_level",
            serde_json::json!({ "peak": peak, "rms": rms, "seq": seq }),
        ),
        RadioTelemetry::FmExcursion {
            peak_hz,
            rms_hz,
            max_dev_hz,
            seq,
        } => sink.emit(
            "radio_fm_excursion",
            serde_json::json!({
                "peak_hz": peak_hz,
                "rms_hz": rms_hz,
                "max_dev_hz": max_dev_hz,
                "seq": seq,
            }),
        ),
        RadioTelemetry::BeaconIq(_) | RadioTelemetry::PointingIq(_) => {}
    }
}

fn apply_ui_command(
    cmd: RadioUiCommand,
    tuner: &mut RadioTuner,
    control: &Sender<RadioCommand>,
    listener: &mut Listener,
) {
    match cmd {
        // Only with a beacon lock, which takes them before.
        RadioUiCommand::CalibrateBeacon
        | RadioUiCommand::SetLnb(_)
        | RadioUiCommand::SetPointing(_) => {}
        RadioUiCommand::SetPointingTone(on) => {
            if let Some(p) = listener.pointing.as_mut() {
                p.set_tone(on);
            }
        }
        RadioUiCommand::SetFreq(hz) => {
            let _ = control.send(tuner.tune_to(hz));
        }
        RadioUiCommand::Recenter => {
            let _ = control.send(tuner.recenter());
        }
        RadioUiCommand::SetGain(g) => {
            let _ = control.send(RadioCommand::SetGain(g));
        }
        RadioUiCommand::SetAntenna(id) => {
            let _ = control.send(RadioCommand::SetAntenna(id));
        }
        RadioUiCommand::SetDeviation(dev) => {
            let _ = control.send(RadioCommand::SetDeviation(dev));
        }
        RadioUiCommand::SetDemodMode(mode) => {
            let _ = control.send(RadioCommand::SetDemodMode(mode));
            listener.plan.mode = mode;
            listener.rebuild();
        }
        RadioUiCommand::SetSsbBandwidth(bw) => {
            let _ = control.send(RadioCommand::SetSsbBandwidth(bw));
            listener.plan.ssb_bandwidth_hz = bw;
            listener.rebuild();
        }
        RadioUiCommand::SetSquelch(t) => {
            let _ = control.send(RadioCommand::SetSquelch(t));
        }
        RadioUiCommand::SetOperatorRit(hz) => {
            let _ = control.send(RadioCommand::SetOperatorRit(hz));
        }
        RadioUiCommand::SetVolume(g) => {
            if let Some(m) = listener.monitor.as_ref() {
                m.set_volume(g);
            }
        }
        RadioUiCommand::SetMuted(muted) => listener.muted = muted,
        RadioUiCommand::SetNoiseReduction(strength) => listener.set_noise_reduction(strength),
        RadioUiCommand::SetMonitorDevice(dev) => match dev {
            None => {
                listener.monitor = None;
            }
            Some(name) => {
                let res = match listener.monitor.as_mut() {
                    Some(m) => m.set_device(&name),
                    None => match AudioMonitor::start(&name, MONITOR_SAMPLE_RATE) {
                        Ok(m) => {
                            listener.monitor = Some(m);
                            Ok(())
                        }
                        Err(e) => Err(e),
                    },
                };
                if let Err(e) = res {
                    eprintln!("[radio] monitor device '{name}' failed: {e}");
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pluto_tuning() -> RadioTuning {
        RadioTuning {
            dc_tunable: true,
            lo_offset_hz: 0.0,
            digital_window_hz: 200_000.0,
            dc_guard_hz: 0.0,
        }
    }

    fn tuner_tuning() -> RadioTuning {
        RadioTuning {
            dc_tunable: false,
            lo_offset_hz: 75_000.0,
            digital_window_hz: 200_000.0,
            dc_guard_hz: 8_000.0,
        }
    }

    #[test]
    fn pluto_small_move_is_digital() {
        let mut t = RadioTuner::new(&pluto_tuning(), 145_500_000, 576_000);
        match t.tune_to(145_510_000) {
            RadioCommand::SetDigitalOffset(d) => assert!((d - 10_000.0).abs() < 1.0),
            other => panic!("expected digital offset, got {other:?}"),
        }
        assert_eq!(t.displayed_rf_hz(), 145_510_000);
        // LO unchanged on a digital move.
        assert_eq!(t.lo_hz(), 145_500_000);
    }

    #[test]
    fn pluto_large_move_retunes_lo() {
        let mut t = RadioTuner::new(&pluto_tuning(), 145_500_000, 576_000);
        match t.tune_to(146_000_000) {
            RadioCommand::RetuneLo {
                lo_hz,
                new_digital_offset_hz,
            } => {
                assert_eq!(lo_hz, 146_000_000);
                assert_eq!(new_digital_offset_hz, 0.0);
            }
            other => panic!("expected LO retune, got {other:?}"),
        }
        assert_eq!(t.lo_hz(), 146_000_000);
    }

    #[test]
    fn reopen_on_saved_lo_keeps_it_and_tunes_channel_digitally() {
        // QO-100: LO left on the BPSK beacon IF, channel 120 kHz below it.
        for tuning in [pluto_tuning(), tuner_tuning()] {
            let lo = 739_750_000;
            let channel = 739_630_000;
            let open = RadioTuner::open_rf_for_lo(&tuning, lo);
            let mut t = RadioTuner::new(&tuning, open, 576_000);
            t.pin_lo();
            assert_eq!(t.lo_hz(), lo);
            match t.tune_to(channel) {
                RadioCommand::SetDigitalOffset(d) => assert!((d - (-120_000.0)).abs() < 1.0),
                other => panic!("expected digital offset, got {other:?}"),
            }
            assert_eq!(t.lo_hz(), lo);
            assert_eq!(t.displayed_rf_hz(), channel);
        }
    }

    #[test]
    fn tuner_seed_keeps_channel_off_dc() {
        // Nominal offset = -75 kHz ⇒ LO sits 75 kHz above displayed.
        let t = RadioTuner::new(&tuner_tuning(), 145_500_000, 576_000);
        assert_eq!(t.lo_hz(), 145_575_000);
    }

    #[test]
    fn tuner_move_crossing_dc_forces_retune() {
        let mut t = RadioTuner::new(&tuner_tuning(), 145_500_000, 576_000);
        // Target near the LO would put d = target-lo ≈ -5 kHz, inside the
        // 8 kHz DC guard ⇒ must retune the LO instead of going digital.
        match t.tune_to(145_570_000) {
            RadioCommand::RetuneLo {
                lo_hz,
                new_digital_offset_hz,
            } => {
                // LO placed so the new offset is the nominal -75 kHz.
                assert_eq!(lo_hz, 145_645_000);
                assert!((new_digital_offset_hz - (-75_000.0)).abs() < 1.0);
            }
            other => panic!("expected LO retune across DC, got {other:?}"),
        }
    }

    #[test]
    fn tuner_in_band_move_clear_of_dc_is_digital() {
        let mut t = RadioTuner::new(&tuner_tuning(), 145_500_000, 576_000);
        // d = 145.45M - 145.575M = -125 kHz: within window, |d| > guard.
        match t.tune_to(145_450_000) {
            RadioCommand::SetDigitalOffset(d) => assert!((d - (-125_000.0)).abs() < 1.0),
            other => panic!("expected digital offset, got {other:?}"),
        }
    }

    #[test]
    fn dc_guard_boundary_is_allowed_digital() {
        let mut t = RadioTuner::new(&tuner_tuning(), 145_500_000, 576_000);
        // Choose a target so that |d| == dc_guard exactly (8 kHz).
        // lo = 145_575_000; target = lo - 8_000 = 145_567_000 ⇒ d = -8 kHz.
        match t.tune_to(145_567_000) {
            RadioCommand::SetDigitalOffset(d) => assert!((d - (-8_000.0)).abs() < 1.0),
            other => panic!("boundary |d|==guard should stay digital, got {other:?}"),
        }
    }

    #[test]
    fn recenter_keeps_displayed_freq() {
        let mut t = RadioTuner::new(&pluto_tuning(), 145_500_000, 576_000);
        // Walk digitally, then recenter.
        let _ = t.tune_to(145_650_000); // digital, d = 150 kHz
        let displayed = t.displayed_rf_hz();
        match t.recenter() {
            RadioCommand::RetuneLo { lo_hz, .. } => assert_eq!(lo_hz, displayed),
            other => panic!("expected recenter retune, got {other:?}"),
        }
        assert_eq!(t.displayed_rf_hz(), displayed);
        assert_eq!(t.lo_hz(), displayed);
    }

    #[test]
    fn pinned_lo_stays_for_the_whole_transponder() {
        let mut t = RadioTuner::new(&tuner_tuning(), 739_750_000, 576_000);
        assert_eq!(t.lo_hz(), 739_825_000);
        t.pin_lo();
        // Both TX segments, and the LO frequency itself.
        for hz in [739_580_000, 739_987_000, 739_825_000] {
            assert!(matches!(t.tune_to(hz), RadioCommand::SetDigitalOffset(_)));
        }
        assert_eq!(t.lo_hz(), 739_825_000);
    }

    /// Without a lock the receiver goes wherever the operator looks for the
    /// beacon, past the captured band too. Calibrating there: the dial becomes
    /// the beacon, the receiver LO follows, and a typed LNB LO leaves the dial
    /// alone.
    #[test]
    fn lnb_set_by_the_operator_moves_the_receiver() {
        use crate::beacon::Activity;
        use crate::event_sink::RecordingSink;
        const SKY: u64 = 10_489_750_000;
        const LNB: u64 = 9_750_000_000;
        let (_audio_tx, audio_rx) = mpsc::channel();
        let (_telemetry_tx, telemetry_rx) = mpsc::channel();
        let (control_tx, control_rx) = mpsc::channel();
        let (ui_tx, ui_rx) = mpsc::channel();
        let sink = Arc::new(RecordingSink::new());
        let tuner = RadioTuner::new(&pluto_tuning(), SKY - LNB, 576_000);
        let setup = BeaconSetup {
            config: BeaconConfig {
                beacon_sky_hz: SKY,
                lnb_lo_hz: LNB,
                rit_hz: 100.0,
                input_rate_hz: 576_000,
            },
            lo_offset_hz: 0,
            activity: Arc::new(Activity::default),
        };
        let (session, _audio) = spawn_session(
            audio_rx,
            telemetry_rx,
            control_tx,
            ui_rx,
            sink.clone(),
            tuner,
            Some(setup),
            ListenPlan {
                mode: DemodMode::SsbUsb,
                audio_shift_hz: 1_300.0,
                ssb_bandwidth_hz: 5_500.0,
            },
        );
        let retune = || loop {
            let cmd = control_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let RadioCommand::RetuneLo {
                lo_hz,
                new_digital_offset_hz,
            } = cmd
            {
                break (lo_hz, new_digital_offset_hz);
            }
        };
        // The RIT of the last session is applied first.
        let first = control_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(first, RadioCommand::SetRit(hz) if hz == 100.0));
        std::thread::sleep(Duration::from_millis(100));
        ui_tx
            .send(RadioUiCommand::SetFreq(SKY - LNB + 7_000))
            .unwrap();
        ui_tx.send(RadioUiCommand::CalibrateBeacon).unwrap();
        assert_eq!(retune(), (SKY - LNB + 7_100, 0.0));
        ui_tx
            .send(RadioUiCommand::SetFreq(SKY - LNB + 7_100 + 120_000))
            .unwrap();
        ui_tx.send(RadioUiCommand::SetLnb(LNB)).unwrap();
        assert_eq!(retune(), (SKY - LNB, 120_000.0));
        // LNB off by 650 kHz: recentring follows the dial, step by step
        // inside the captured band, then the dial becomes the beacon.
        for off in [200_000, 400_000, 600_000, 650_000] {
            ui_tx
                .send(RadioUiCommand::SetFreq(SKY - LNB + off))
                .unwrap();
            ui_tx.send(RadioUiCommand::Recenter).unwrap();
            assert_eq!(retune(), (SKY - LNB + off, 0.0));
        }
        ui_tx.send(RadioUiCommand::CalibrateBeacon).unwrap();
        assert_eq!(retune(), (SKY - LNB + 650_000, 0.0));
        ui_tx
            .send(RadioUiCommand::SetFreq(SKY - LNB + 650_000 + 120_000))
            .unwrap();
        ui_tx.send(RadioUiCommand::SetLnb(LNB)).unwrap();
        assert_eq!(retune(), (SKY - LNB, 120_000.0));
        session.stop();
        let events = sink.events();
        let last = events
            .iter()
            .rev()
            .find(|(n, _)| n == "radio_lnb_corrected")
            .unwrap();
        assert_eq!(last.1["lnb_lo_hz"], LNB);
        assert_eq!(last.1["rx_freq_hz"], SKY - LNB + 120_000);
        assert_eq!(last.1["rx_lo_hz"], SKY - LNB);
        assert_eq!(last.1["restart"], false);
    }
}

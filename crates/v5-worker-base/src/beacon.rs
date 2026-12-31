//! Lock of an SDR receiver on the QO-100 BPSK beacon.
//!
//! The LNB oscillator is off by up to +-200 kHz and drifts. [`BeaconLock`]
//! measures the beacon in the I/Q of the capture and answers with
//! [`BeaconAction`]s:
//!
//! - search, at most [`SEARCH_S`] after the RX start: an error within
//!   [`RIT_START_MAX_HZ`] goes to the RIT at once; a larger one corrects the
//!   LNB LO and asks for an RX restart. Nothing found: the values of the
//!   last session stay.
//! - tracking: the RIT follows the beacon smoothly. The decoder takes a
//!   constant offset but follows a burst only within a small drift, so the
//!   RIT goes at the smoothed pace of the LNB and catches up the remaining
//!   error very slowly while a burst is received. It never jumps then.
//! - RIT past [`RIT_TRACK_MAX_HZ`] with the station idle: the LNB LO takes
//!   it over and the RIT returns to zero.
//!
//! While the operator points the dish, the search never ends, and an LNB error
//! is corrected without a restart: the beacon comes and goes with the dish.
//!
//! While locked, the text messages of the beacon are read from the same I/Q.
//!
//! Time is counted in samples, so the logic has no clock and no IO.

use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use num_complex::Complex32;
use sdr_core::{BeaconIq, BeaconTap};
use sdr_dsp::beacon::{
    has_beacon_bits, remove_tone, BeaconFinder, SquaredLine, BEACON_RATE_HZ, LINE_MIN_RATIO,
};
use sdr_dsp::beacon_message::MessageReader;
use serde::Serialize;

/// Longest search after an RX start (s).
pub const SEARCH_S: f64 = 30.0;
/// Half-width of the search (Hz).
pub const SEARCH_HALF_HZ: f64 = 200_000.0;
/// Largest error the RIT takes at the start (Hz).
pub const RIT_START_MAX_HZ: f64 = 5_000.0;
/// Largest RIT while tracking (Hz).
pub const RIT_TRACK_MAX_HZ: f64 = 20_000.0;
/// LO offset above the beacon for tuners that cannot receive on DC (Hz):
/// keeps the search range and both TX segments in a 576 kHz capture.
pub const ZERO_IF_LO_OFFSET_HZ: u64 = 75_000;

/// Two measurements of the search agree within this (Hz).
const AGREE_HZ: f64 = 50.0;
/// Search half-width around the last position after a loss (Hz).
const LOST_HALF_HZ: f64 = 5_000.0;
/// Jump allowed while a burst is received, when the beacon is back (Hz).
const BURST_JUMP_HZ: f64 = 20.0;
/// I/Q dropped after an LO change: samples in flight, PLL settling (s).
const SETTLE_S: f64 = 1.0;
/// Tracking window and hop, samples at [`BEACON_RATE_HZ`].
const WINDOW: usize = 2_048;
const HOP: usize = WINDOW / 2;
/// Reach of a tracking measurement around the beacon NCO (Hz).
const TRACK_HALF_HZ: f64 = 300.0;
/// Tracking windows without the beacon before it is lost (~3 s).
const MISSES_MAX: u32 = 14;
/// Tracking filter bandwidth (rad/s): at lock, then settled (10 s).
const W_LOCK: f64 = 1.0;
const W_TRACK: f64 = 0.1;
/// Catch-up of the remaining error (Hz/s), burst under way or not.
const CATCH_UP_BURST: f64 = 0.2;
const CATCH_UP_IDLE: f64 = 5.0;
/// Period of the status while locked (s).
const STATUS_S: f64 = 1.0;

/// What the station is doing, as far as a correction may disturb it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// A burst is being received.
    pub rx_burst: bool,
    /// The station transmits (file, probe, tune carrier).
    pub tx: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BeaconState {
    Searching,
    Locked,
    /// Was locked; searched again around its last position.
    Lost,
    /// Search over without it.
    NotFound,
    /// LNB LO corrected, waiting for the RX restart.
    Correcting,
}

/// Payload of the `radio_beacon` event.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct BeaconStatus {
    pub state: BeaconState,
    pub rit_hz: f64,
    /// Squared line of the beacon over its noise (dB).
    pub quality_db: Option<f32>,
}

/// Payload of the `radio_beacon_message` event: a text block of the beacon,
/// its CRC checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BeaconMessage {
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BeaconAction {
    Tap(BeaconTap),
    Rit(f64),
    /// New LNB LO; the receiver LO follows it. `restart`: by restarting the
    /// RX, else live.
    Lnb {
        lnb_lo_hz: u64,
        restart: bool,
    },
    Status(BeaconStatus),
    Message(BeaconMessage),
}

/// What the lock starts from.
#[derive(Clone, Copy, Debug)]
pub struct BeaconConfig {
    /// Downlink frequency of the beacon (Hz).
    pub beacon_sky_hz: u64,
    pub lnb_lo_hz: u64,
    /// RIT of the last session (Hz).
    pub rit_hz: f64,
    pub input_rate_hz: u32,
}

/// Second-order tracking filter of the receiver error.
#[derive(Clone, Copy, Debug, Default)]
struct Track {
    /// Receiver error (Hz) and its slope (Hz/s).
    x: f64,
    v: f64,
    /// Time since the lock (s).
    age_s: f64,
}

pub struct BeaconLock {
    cfg: BeaconConfig,
    state: BeaconState,
    rit_hz: f64,
    finder: BeaconFinder,
    line: SquaredLine,
    reader: MessageReader,
    /// I/Q gathered for the next measurement, and for the tracking path
    /// the NCO frequency of each run of samples.
    buf: Vec<Complex32>,
    centers: Vec<(usize, f64)>,
    lo_hz: Option<u64>,
    skip_s: f64,
    searched_s: f64,
    last_found: Option<f64>,
    track: Track,
    misses: u32,
    quality_db: Option<f32>,
    status_s: f64,
    /// The operator points the dish.
    pointing: bool,
}

impl BeaconLock {
    pub fn new(cfg: BeaconConfig) -> Self {
        Self {
            cfg,
            state: BeaconState::Searching,
            rit_hz: cfg.rit_hz,
            finder: BeaconFinder::new(cfg.input_rate_hz),
            line: SquaredLine::new(),
            reader: MessageReader::new(),
            buf: Vec::new(),
            centers: Vec::new(),
            lo_hz: None,
            skip_s: 0.0,
            searched_s: 0.0,
            last_found: None,
            track: Track::default(),
            misses: 0,
            quality_db: None,
            status_s: 0.0,
            pointing: false,
        }
    }

    pub fn state(&self) -> BeaconState {
        self.state
    }
    pub fn rit_hz(&self) -> f64 {
        self.rit_hz
    }

    /// Commands that start the search, on the RIT of the last session.
    pub fn start(&mut self) -> Vec<BeaconAction> {
        let mut out = vec![BeaconAction::Rit(self.rit_hz)];
        self.enter(BeaconState::Searching, &mut out);
        out
    }

    /// The operator set the LNB LO: RIT to zero and a new search. The
    /// receiver LO is moved by the caller.
    pub fn realign(&mut self, lnb_lo_hz: u64) -> Vec<BeaconAction> {
        self.cfg.lnb_lo_hz = lnb_lo_hz;
        self.rit_hz = 0.0;
        self.start()
    }

    /// Dish pointing starts or ends. The receiver LO is moved by the caller.
    pub fn set_pointing(&mut self, on: bool) -> Vec<BeaconAction> {
        let mut out = Vec::new();
        self.pointing = on;
        self.searched_s = 0.0;
        if on && self.state == BeaconState::NotFound {
            self.enter(BeaconState::Searching, &mut out);
        }
        out
    }

    /// Where the beacon comes out of the LNB when its LO is right (Hz).
    fn expected_hz(&self) -> f64 {
        self.cfg.beacon_sky_hz as f64 - self.cfg.lnb_lo_hz as f64
    }

    fn tap(&self) -> BeaconTap {
        match self.state {
            BeaconState::Searching | BeaconState::Lost => BeaconTap::Wide,
            BeaconState::Locked => BeaconTap::Narrow {
                beacon_hz: self.expected_hz(),
            },
            BeaconState::NotFound | BeaconState::Correcting => BeaconTap::Off,
        }
    }

    fn enter(&mut self, state: BeaconState, out: &mut Vec<BeaconAction>) {
        self.state = state;
        self.clear();
        self.searched_s = 0.0;
        self.last_found = None;
        self.misses = 0;
        if state != BeaconState::Locked {
            self.quality_db = None;
        }
        out.push(BeaconAction::Tap(self.tap()));
        self.push_status(out);
    }

    fn push_status(&mut self, out: &mut Vec<BeaconAction>) {
        self.status_s = 0.0;
        out.push(BeaconAction::Status(BeaconStatus {
            state: self.state,
            rit_hz: self.rit_hz,
            quality_db: self.quality_db,
        }));
    }

    fn clear(&mut self) {
        self.buf.clear();
        self.centers.clear();
        self.reader = MessageReader::new();
    }

    /// One block of the capture.
    pub fn on_iq(&mut self, block: &BeaconIq, activity: Activity) -> Vec<BeaconAction> {
        let mut out = Vec::new();
        let narrow = block.rate_hz == f64::from(BEACON_RATE_HZ);
        let wanted = match self.state {
            BeaconState::Searching | BeaconState::Lost => !narrow,
            BeaconState::Locked => narrow,
            BeaconState::NotFound | BeaconState::Correcting => false,
        };
        if !wanted {
            return out; // asked for before the last tap change
        }
        let rate = block.rate_hz as u32;
        if !narrow && rate != self.cfg.input_rate_hz {
            // The tuner fell back to another capture rate.
            self.cfg.input_rate_hz = rate;
            self.finder = BeaconFinder::new(rate);
            self.clear();
        }
        let dt = block.iq.len() as f64 / block.rate_hz;
        // An RX restart waits for the end of a transmission: so does the
        // end of the search.
        if !activity.tx {
            self.searched_s += dt;
        }
        self.status_s += dt;
        if self.lo_hz.is_some_and(|lo| lo != block.lo_hz) {
            self.clear();
            self.skip_s = SETTLE_S;
        }
        self.lo_hz = Some(block.lo_hz);
        if self.skip_s > 0.0 {
            self.skip_s -= dt;
        } else {
            self.buf
                .extend(block.iq.iter().map(|s| Complex32::new(s[0], s[1])));
            if self.state == BeaconState::Locked {
                self.centers.push((block.iq.len(), block.center_hz));
                while self.state == BeaconState::Locked && self.buf.len() >= WINDOW {
                    self.follow(block.lo_hz, activity, &mut out);
                }
            } else if self.buf.len() >= self.finder.block_len() {
                self.search(block.lo_hz, activity, &mut out);
            }
        }
        if self.searched_s >= SEARCH_S {
            match (self.state, self.pointing) {
                (BeaconState::Searching, false) => self.enter(BeaconState::NotFound, &mut out),
                // The LNB drifted meanwhile: search everywhere again.
                (BeaconState::Lost, true) => self.enter(BeaconState::Searching, &mut out),
                _ => {}
            }
        }
        out
    }

    /// Search one wide block; two that agree decide.
    fn search(&mut self, lo_hz: u64, activity: Activity, out: &mut Vec<BeaconAction>) {
        let expected = self.expected_hz();
        let (center, half) = if self.state == BeaconState::Lost {
            (expected + self.rit_hz, LOST_HALF_HZ)
        } else {
            (expected, SEARCH_HALF_HZ)
        };
        let from_lo = center - lo_hz as f64;
        let found = self.finder.find(&self.buf, from_lo - half, from_lo + half);
        self.clear();
        let error = found.map(|f| lo_hz as f64 + f.offset_hz - expected);
        let agreed = error.filter(|e| self.last_found.is_some_and(|l| (e - l).abs() <= AGREE_HZ));
        self.last_found = error;
        let Some(error) = agreed else { return };
        self.quality_db = found.map(|f| 10.0 * f.line_ratio.log10());

        if self.state == BeaconState::Searching && error.abs() > RIT_START_MAX_HZ {
            if activity.tx {
                return;
            }
            self.rit_hz = 0.0;
            out.push(BeaconAction::Rit(0.0));
            let restart = !self.pointing;
            self.correct_lnb(error.round() as i64, restart, out);
            let next = if restart {
                BeaconState::Correcting
            } else {
                BeaconState::Searching
            };
            self.enter(next, out);
            return;
        }
        // Back after a loss: no jump under a burst, wait for its end.
        if self.state == BeaconState::Lost
            && activity.rx_burst
            && (error - self.rit_hz).abs() > BURST_JUMP_HZ
        {
            return;
        }
        self.rit_hz = error;
        self.track = Track {
            x: error,
            ..Track::default()
        };
        out.push(BeaconAction::Rit(error));
        self.enter(BeaconState::Locked, out);
    }

    fn correct_lnb(&mut self, error_hz: i64, restart: bool, out: &mut Vec<BeaconAction>) {
        self.cfg.lnb_lo_hz = (self.cfg.lnb_lo_hz as i64 - error_hz).max(0) as u64;
        out.push(BeaconAction::Lnb {
            lnb_lo_hz: self.cfg.lnb_lo_hz,
            restart,
        });
    }

    /// Measure the beacon in the next tracking window and move the RIT.
    fn follow(&mut self, lo_hz: u64, activity: Activity, out: &mut Vec<BeaconAction>) {
        let rate = f64::from(BEACON_RATE_HZ);
        // Mean NCO frequency over the window (it moves by fractions of Hz).
        let (mut left, mut sum) = (WINDOW, 0.0);
        for &(n, hz) in &self.centers {
            let n = n.min(left);
            sum += n as f64 * (hz - lo_hz as f64);
            left -= n;
        }
        let center = lo_hz as f64 + sum / WINDOW as f64;
        let mut z = self.buf[..WINDOW].to_vec();
        remove_tone(&mut z, rate, lo_hz as f64 - center);
        let fix = self
            .line
            .measure(&z, rate, TRACK_HALF_HZ)
            .filter(|f| f.line_ratio >= LINE_MIN_RATIO && has_beacon_bits(&z, rate, f.offset_hz));
        // The middle of the windows, end to end, is the whole signal.
        let middle = &z[(WINDOW - HOP) / 2..(WINDOW + HOP) / 2];
        let messages = self.reader.push(middle, fix.map_or(0.0, |f| f.offset_hz));
        out.extend(
            messages
                .into_iter()
                .map(|lines| BeaconAction::Message(BeaconMessage { lines })),
        );
        self.buf.drain(..HOP);
        let mut drop = HOP;
        while drop > 0 {
            let n = self.centers[0].0.min(drop);
            self.centers[0].0 -= n;
            drop -= n;
            if self.centers[0].0 == 0 {
                self.centers.remove(0);
            }
        }

        let Some(fix) = fix else {
            self.misses += 1;
            if self.misses >= MISSES_MAX {
                self.enter(BeaconState::Lost, out);
            }
            return;
        };
        self.misses = 0;
        self.quality_db = Some(10.0 * fix.line_ratio.log10());
        let error = center + fix.offset_hz - self.expected_hz();
        self.steer(error, HOP as f64 / rate, activity);
        out.push(BeaconAction::Rit(self.rit_hz));

        if self.rit_hz.abs() > RIT_TRACK_MAX_HZ && !activity.rx_burst && !activity.tx {
            let shift = self.rit_hz.round();
            self.rit_hz -= shift;
            self.track.x -= shift;
            self.clear();
            out.push(BeaconAction::Rit(self.rit_hz));
            self.correct_lnb(shift as i64, false, out);
            out.push(BeaconAction::Tap(self.tap()));
            self.push_status(out);
        } else if self.status_s >= STATUS_S {
            self.push_status(out);
        }
    }

    /// One step of the tracking loop on a measured receiver error.
    fn steer(&mut self, error_hz: f64, dt: f64, activity: Activity) {
        let t = &mut self.track;
        t.age_s += dt;
        let w = if activity.rx_burst {
            W_TRACK
        } else {
            (W_LOCK / (1.0 + t.age_s * W_LOCK)).max(W_TRACK)
        };
        let g = 1.0 - (-w * dt).exp();
        let x = t.x + t.v * dt;
        let miss = error_hz - x;
        t.x = x + (1.0 - (1.0 - g) * (1.0 - g)) * miss;
        t.v += g * g / dt * miss;
        let cap = if activity.rx_burst {
            CATCH_UP_BURST
        } else {
            CATCH_UP_IDLE
        };
        self.rit_hz += (t.v + (t.x - self.rit_hz).clamp(-cap, cap)) * dt;
    }
}

/// Input of the lock thread.
pub enum BeaconInput {
    Iq(BeaconIq),
    /// New LNB LO from the operator.
    Realign(u64),
    /// Dish pointing starts or ends.
    Pointing(bool),
}

/// Asked before each step: what the station is doing now.
pub type ActivityProbe = Arc<dyn Fn() -> Activity + Send + Sync>;

/// Body of the lock thread: the searches take tens of milliseconds, kept
/// away from the audio path. Ends when either channel closes.
pub fn run(
    mut lock: BeaconLock,
    input: &Receiver<BeaconInput>,
    actions: &Sender<BeaconAction>,
    activity: &ActivityProbe,
) {
    let mut pending = lock.start();
    loop {
        for a in pending {
            if actions.send(a).is_err() {
                return;
            }
        }
        pending = match input.recv() {
            Ok(BeaconInput::Iq(block)) => lock.on_iq(&block, activity()),
            Ok(BeaconInput::Realign(lnb)) => lock.realign(lnb),
            Ok(BeaconInput::Pointing(on)) => lock.set_pointing(on),
            Err(_) => return,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdr_dsp::beacon::BeaconSource;

    const FS: u32 = 576_000;
    const SKY: u64 = 10_489_750_000;
    const LNB: u64 = 9_750_000_000;
    const IDLE: Activity = Activity {
        rx_burst: false,
        tx: false,
    };
    const BURST: Activity = Activity {
        rx_burst: true,
        tx: false,
    };

    /// A receiver model: beacon at `SKY - LNB + error`, the LO, the RIT and
    /// the tap as commanded, blocks like the capture's.
    struct Rig {
        lock: BeaconLock,
        lnb: u64,
        lo: u64,
        rit: f64,
        tap: BeaconTap,
        t: f64,
        beacon_on: bool,
        wide: BeaconSource,
        narrow: BeaconSource,
        rng: u64,
        wander: f64,
        log: Vec<(f64, BeaconAction)>,
    }

    impl Rig {
        fn new(rit: f64) -> Self {
            let mut r = Self {
                lock: BeaconLock::new(BeaconConfig {
                    beacon_sky_hz: SKY,
                    lnb_lo_hz: LNB,
                    rit_hz: rit,
                    input_rate_hz: FS,
                }),
                lnb: LNB,
                lo: SKY - LNB,
                rit: 0.0,
                tap: BeaconTap::Off,
                t: 0.0,
                beacon_on: true,
                wide: BeaconSource::new(f64::from(FS)),
                narrow: BeaconSource::new(f64::from(BEACON_RATE_HZ)),
                rng: 1,
                wander: 0.0,
                log: Vec::new(),
            };
            let a = r.lock.start();
            r.apply(a);
            r
        }

        fn apply(&mut self, actions: Vec<BeaconAction>) {
            for a in actions {
                match a {
                    BeaconAction::Tap(t) => self.tap = t,
                    BeaconAction::Rit(r) => self.rit = r,
                    BeaconAction::Lnb { lnb_lo_hz, .. } => {
                        self.lnb = lnb_lo_hz;
                        self.lo = SKY - lnb_lo_hz;
                    }
                    BeaconAction::Status(_) | BeaconAction::Message(_) => {}
                }
                self.log.push((self.t, a));
            }
        }

        fn gauss(&mut self) -> f64 {
            // Sum of uniforms is close enough here.
            let mut s = -6.0;
            for _ in 0..12 {
                self.rng = self
                    .rng
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                s += (self.rng >> 33) as f64 / (1u64 << 31) as f64;
            }
            s
        }

        /// 50 ms of signal, the true LNB error being `error(t)`.
        fn step(&mut self, error: impl Fn(f64) -> f64, activity: Activity) {
            let dt = 0.05;
            let (rate, center) = match self.tap {
                BeaconTap::Off => {
                    self.t += dt;
                    return;
                }
                BeaconTap::Wide => (f64::from(FS), self.lo as f64),
                BeaconTap::Narrow { beacon_hz } => {
                    (f64::from(BEACON_RATE_HZ), beacon_hz + self.rit)
                }
            };
            let wide = self.tap == BeaconTap::Wide;
            let n = (rate * dt) as usize;
            // 42 dBHz beacon; LNB phase noise as a 1 Hz linewidth.
            let noise = (rate / 10f64.powf(4.2) / 2.0).sqrt();
            let mut iq = Vec::with_capacity(n);
            for i in 0..n {
                let hz = (SKY - LNB) as f64 + error(self.t + i as f64 / rate) - center;
                let src = if wide {
                    &mut self.wide
                } else {
                    &mut self.narrow
                };
                let s = src.next(hz);
                let (a, b, c) = (self.gauss(), self.gauss(), self.gauss());
                self.wander += c * (std::f64::consts::TAU / rate).sqrt();
                let (sin, cos) = self.wander.sin_cos();
                let on = if self.beacon_on { 1.0 } else { 0.0 };
                let (re, im) = (f64::from(s.re) * on, f64::from(s.im) * on);
                iq.push([
                    (re * cos - im * sin + a * noise) as f32,
                    (re * sin + im * cos + b * noise) as f32,
                ]);
            }
            let block = BeaconIq {
                iq,
                rate_hz: rate,
                lo_hz: self.lo,
                center_hz: center,
            };
            let a = self.lock.on_iq(&block, activity);
            self.t += dt;
            self.apply(a);
        }

        fn run(&mut self, seconds: f64, error: impl Fn(f64) -> f64, activity: Activity) {
            let end = self.t + seconds;
            while self.t < end {
                self.step(&error, activity);
            }
        }

        fn lnb_actions(&self) -> Vec<(u64, bool)> {
            self.log
                .iter()
                .filter_map(|(_, a)| match *a {
                    BeaconAction::Lnb { lnb_lo_hz, restart } => Some((lnb_lo_hz, restart)),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn small_error_goes_to_the_rit_at_once() {
        let mut r = Rig::new(0.0);
        r.run(3.0, |_| 4_900.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Locked);
        let locked = r
            .log
            .iter()
            .find(|(_, a)| matches!(a, BeaconAction::Rit(h) if h.abs() > 1.0))
            .unwrap();
        println!("{locked:?}, rit {}", r.rit);
        assert!(locked.0 < 2.5, "{locked:?}");
        assert!((r.rit - 4_900.0).abs() < 3.0, "{}", r.rit);
        assert!(r.lnb_actions().is_empty(), "LO untouched");
    }

    #[test]
    fn large_error_corrects_the_lnb_and_restarts() {
        for error in [5_100.0, -190_000.0] {
            let mut r = Rig::new(300.0);
            r.run(3.0, |_| error, IDLE);
            assert_eq!(r.lock.state(), BeaconState::Correcting);
            let (lnb, restart) = r.lnb_actions()[0];
            assert!(restart);
            assert!((lnb as f64 - (LNB as f64 - error)).abs() < 3.0, "{lnb}");
            assert_eq!(r.rit, 0.0);
            assert_eq!(r.tap, BeaconTap::Off);
        }
    }

    #[test]
    fn restart_waits_for_the_end_of_a_transmission() {
        let mut r = Rig::new(0.0);
        let tx = Activity {
            rx_burst: false,
            tx: true,
        };
        r.run(35.0, |_| 50_000.0, tx);
        assert_eq!(r.lock.state(), BeaconState::Searching);
        assert!(r.lnb_actions().is_empty());
        r.run(2.0, |_| 50_000.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Correcting);
    }

    #[test]
    fn nothing_found_keeps_the_last_session() {
        let mut r = Rig::new(1_234.0);
        r.beacon_on = false;
        r.run(29.0, |_| 0.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Searching);
        r.run(1.5, |_| 0.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::NotFound);
        assert_eq!(r.rit, 1_234.0);
        assert!(r.lnb_actions().is_empty());
        assert_eq!(r.tap, BeaconTap::Off);
    }

    /// What the decoder sees is the LNB error minus the RIT: its slope over
    /// 5 s stays within the 0.5 Hz/s a burst is followed to.
    #[test]
    fn tracking_is_smooth_under_a_burst() {
        for slope in [0.0, 0.3, 2.0] {
            let mut r = Rig::new(0.0);
            let error = move |t: f64| 800.0 + slope * t;
            r.run(40.0, error, IDLE);
            assert_eq!(r.lock.state(), BeaconState::Locked);
            let mut seen = Vec::new();
            let mut last = r.rit;
            let mut step = 0.0f64;
            for _ in 0..1_200 {
                r.step(error, BURST);
                step = step.max((r.rit - last).abs());
                last = r.rit;
                seen.push(error(r.t) - r.rit);
            }
            let worst = seen
                .windows(101)
                .map(|w| ((w[100] - w[0]) / 5.0).abs())
                .fold(0.0, f64::max);
            let offset = seen.iter().fold(0.0f64, |m, x| m.max(x.abs()));
            println!("{slope} Hz/s: residual drift {worst:.3} Hz/s, offset {offset:.2} Hz, step {step:.3} Hz");
            assert!(worst < 0.25, "{slope}: {worst}");
            assert!(offset < 10.0, "{slope}: {offset}");
            assert!(step < 0.6, "{slope}: {step}");
        }
    }

    /// The LNB starts to drift in the middle of a burst: the RIT takes the
    /// new slope without ever running ahead of it.
    #[test]
    fn drift_change_under_a_burst_is_absorbed() {
        let mut r = Rig::new(0.0);
        let error = |t: f64| 800.0 + 0.4 * (t - 40.0).max(0.0);
        r.run(40.0, error, BURST);
        let mut seen = Vec::new();
        for _ in 0..1_600 {
            r.step(error, BURST);
            seen.push(error(r.t) - r.rit);
        }
        let worst = seen
            .windows(101)
            .map(|w| ((w[100] - w[0]) / 5.0).abs())
            .fold(0.0, f64::max);
        println!("residual drift {worst:.3} Hz/s, end offset {}", seen[1_599]);
        assert!(worst < 0.5, "{worst}");
        assert!(seen[1_599].abs() < 10.0);
    }

    #[test]
    fn rit_past_20_khz_waits_for_an_idle_station() {
        let mut r = Rig::new(0.0);
        r.run(4.0, |_| 4_000.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Locked);
        // As if the LNB had drifted there since.
        r.lock.rit_hz = 20_050.0;
        r.lock.track.x = 20_050.0;
        r.lock.clear();
        r.rit = 20_050.0;
        let error = |_| 20_050.0;
        r.run(3.0, error, BURST);
        assert!(r.lnb_actions().is_empty(), "burst under way");
        let tx = Activity {
            rx_burst: false,
            tx: true,
        };
        r.run(3.0, error, tx);
        assert!(r.lnb_actions().is_empty(), "transmitting");
        r.run(1.0, error, IDLE);
        let done = r.lnb_actions();
        assert_eq!(done.len(), 1, "{done:?}");
        assert!(!done[0].1, "live");
        assert!((done[0].0 as f64 - (LNB as f64 - 20_050.0)).abs() < 3.0);
        assert!(r.rit.abs() < 3.0);
        r.run(10.0, error, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Locked);
        assert!((r.rit + (LNB as f64 - r.lnb as f64) - 20_050.0).abs() < 3.0);
    }

    #[test]
    fn lost_beacon_holds_the_rit_and_jumps_back_only_when_idle() {
        let mut r = Rig::new(0.0);
        r.run(5.0, |_| 1_000.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Locked);
        r.beacon_on = false;
        r.run(6.0, |_| 1_000.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Lost);
        let held = r.rit;
        assert!((held - 1_000.0).abs() < 3.0, "{held}");
        r.beacon_on = true;
        r.run(5.0, |_| 3_500.0, BURST);
        assert_eq!(r.lock.state(), BeaconState::Lost);
        assert_eq!(r.rit, held);
        r.run(2.5, |_| 3_500.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Locked);
        assert!((r.rit - 3_500.0).abs() < 3.0);
    }

    #[test]
    fn realign_restarts_the_search_from_zero() {
        let mut r = Rig::new(700.0);
        r.beacon_on = false;
        r.run(31.0, |_| 0.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::NotFound);
        let lnb = LNB - 250_000;
        let a = r.lock.realign(lnb);
        r.apply(a);
        r.lo = SKY - lnb;
        assert_eq!((r.lock.state(), r.rit), (BeaconState::Searching, 0.0));
        r.beacon_on = true;
        r.run(4.5, |_| 250_400.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Locked);
        assert!((r.rit - 400.0).abs() < 3.0, "{}", r.rit);
    }

    /// Pointing the dish: found whenever it comes, the LNB corrected live, and
    /// found again far from its last place after a long loss.
    #[test]
    fn pointing_searches_until_the_beacon_comes() {
        let mut r = Rig::new(0.0);
        r.beacon_on = false;
        r.run(31.0, |_| 0.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::NotFound);
        let a = r.lock.set_pointing(true);
        r.apply(a);
        r.run(35.0, |_| 0.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Searching);
        r.beacon_on = true;
        // The rig keeps the beacon at SKY - LNB + error, whatever the LO.
        r.run(8.0, |_| 60_000.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Locked);
        let done = r.lnb_actions();
        assert_eq!(done.len(), 1, "{done:?}");
        assert!(!done[0].1, "live");
        assert!((done[0].0 as f64 - (LNB as f64 - 60_000.0)).abs() < 3.0);
        r.beacon_on = false;
        r.run(36.0, |_| 60_000.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Searching);
        r.beacon_on = true;
        r.run(8.0, |_| 80_000.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::Locked);
        // Over: the next search ends as usual.
        let a = r.lock.realign(LNB);
        r.apply(a);
        r.lo = SKY - LNB;
        r.beacon_on = false;
        let a = r.lock.set_pointing(false);
        r.apply(a);
        r.run(31.5, |_| 0.0, IDLE);
        assert_eq!(r.lock.state(), BeaconState::NotFound);
    }

    /// The texts of the beacon come out of the lock, the LNB drifting.
    #[test]
    fn reads_the_messages_while_locked() {
        use sdr_dsp::beacon_message::block_bits;
        let text = ["K HI de QO-100 (DL50AMSAT BOCHUM)", "UPT: 3d 0h 29m"];
        let mut bits: Vec<bool> = (0..900).map(|i| (i * i) % 7 < 3).collect();
        bits.extend(block_bits(&text));
        let mut r = Rig::new(0.0);
        r.narrow = BeaconSource::with_bits(f64::from(BEACON_RATE_HZ), bits);
        r.run(20.0, |t| 1_500.0 + 2.0 * t, IDLE);
        let messages: Vec<&BeaconMessage> = r
            .log
            .iter()
            .filter_map(|(_, a)| match a {
                BeaconAction::Message(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].lines[..2], text);
    }
}

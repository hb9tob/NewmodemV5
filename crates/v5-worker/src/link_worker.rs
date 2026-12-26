//! A station of the connected mode on the air: the state machine of
//! `v5-arq`, fed by [`LinkReceiver`] and keying an [`Air`].

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use io_audio::HeldOutput;
use v5_arq::frame::{Callsign, SFrame};
use v5_arq::station::{announced, Action, Config, End, Input, Progress, Received, Station, Status};
use v5_dsp::types::AUDIO_RATE;
use v5_phy::ShortKind;
use v5_worker_base::ptt::{self, SharedPtt};
use v5_worker_base::tx_runtime::apply_preemphasis;
use v5_worker_base::WorkerHandle;

use crate::link_rx::{Heard, LinkReceiver, Scope};
use crate::ring::{AudioRing, Read};
use crate::FS;

/// Ring for [`spawn_link_worker`]: more than the longest element (samples).
pub const LINK_RING: usize = 20 * AUDIO_RATE as usize;
const POLL: Duration = Duration::from_millis(10);
/// Without a new sample for this long, the capture is dead.
const CAPTURE_LOST: Duration = Duration::from_secs(3);

/// Between two measures of the input level.
const INPUT_LEVEL_EVERY: Duration = Duration::from_millis(200);

/// What the host wants.
#[derive(Clone, Debug)]
pub enum LinkRequest {
    /// Callsigns under which calls are answered, maybe none.
    Listen(Vec<Callsign>),
    Connect {
        from: Callsign,
        to: Callsign,
    },
    /// One object.
    Send(Vec<u8>),
    Disconnect,
    Abort,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LinkEvent {
    /// A call is being answered; [`Self::Connected`] or [`Self::Missed`]
    /// follows.
    Called(Callsign),
    Missed,
    Connected {
        caller: Callsign,
        called: Callsign,
    },
    Deliver(Vec<u8>),
    /// This many more bytes reached the peer.
    Confirmed(usize),
    Ended(End),
    Ptt(bool),
    /// A V5 transmission is heard.
    Busy(bool),
    /// For the operator.
    Log(String),
    /// The state machine changed, to begin with its first state.
    Status(Status),
    /// How far the data are, at each change; follows the codewords as they
    /// are sent and decoded.
    Progress(Progress),
    /// A superframe or a short frame was decoded.
    Scope(Scope),
    /// Peak of the audio received over the last 200 ms, 1.0 = full scale. Not
    /// while transmitting.
    InputPeak(f32),
    /// The sound card failed; the worker has stopped.
    Failed(String),
}

/// Where transmissions go.
pub trait Air {
    /// Keys the transmitter and sends `samples`; returns at once.
    fn send(&mut self, samples: Vec<f32>);
    /// The transmitter is off again, or why it cannot work any more.
    fn is_over(&mut self) -> Result<bool, String>;
}

/// Sound card and PTT line.
pub struct SoundCard {
    out: HeldOutput,
    ptt: SharedPtt,
    guard: Duration,
    /// When the PTT may be released, once everything was played.
    release: Option<Instant>,
}

impl SoundCard {
    /// `buffer_ms`: output buffer, part of the turnaround.
    pub fn open(device: &str, buffer_ms: u32, ptt: SharedPtt) -> Result<Self, String> {
        let out = HeldOutput::open(device, AUDIO_RATE, buffer_ms).map_err(|e| e.to_string())?;
        Ok(Self {
            out,
            ptt,
            guard: Duration::ZERO,
            release: None,
        })
    }
}

impl Air for SoundCard {
    fn send(&mut self, mut samples: Vec<f32>) {
        self.guard = ptt::engage(&self.ptt).unwrap_or_default();
        let silence = (self.guard.as_secs_f64() * FS) as usize;
        samples.splice(..0, std::iter::repeat_n(0.0, silence));
        self.release = None;
        self.out.play(samples);
    }

    fn is_over(&mut self) -> Result<bool, String> {
        let done = self
            .out
            .is_done()
            .inspect_err(|_| ptt::release(&self.ptt))?;
        if !done {
            return Ok(false);
        }
        let release = *self
            .release
            .get_or_insert_with(|| Instant::now() + self.guard);
        let over = Instant::now() >= release;
        if over {
            ptt::release(&self.ptt);
        }
        Ok(over)
    }
}

impl Drop for SoundCard {
    fn drop(&mut self) {
        ptt::release(&self.ptt);
    }
}

/// Runs a station until stopped, until `requests` is closed, or until the
/// sound fails. `air` is opened in the thread of the worker; the audio
/// received comes through `ring`.
pub fn spawn_link_worker<A: Air>(
    config: Config,
    preemphasis: bool,
    ring: Arc<AudioRing>,
    air: impl FnOnce() -> Result<A, String> + Send + 'static,
    requests: Receiver<LinkRequest>,
    events: impl Fn(LinkEvent) + Send + 'static,
) -> WorkerHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("v5-link".into())
        .spawn(move || {
            let result = air().and_then(|air| {
                Worker {
                    station: Station::new(config),
                    preemphasis,
                    ring: &ring,
                    receiver: LinkReceiver::new(),
                    air,
                    events: &events,
                    origin: Instant::now(),
                    sending: false,
                    busy_until: None,
                    status: None,
                    progress: Progress::default(),
                    elements: None,
                    measured: ring.written(),
                    measure_at: Instant::now(),
                }
                .run(&requests, &flag)
            });
            if let Err(e) = result {
                events(LinkEvent::Failed(e));
            }
        })
        .expect("spawn link worker");
    WorkerHandle {
        stop,
        thread: Some(thread),
    }
}

struct Worker<'a, A> {
    station: Station,
    preemphasis: bool,
    ring: &'a AudioRing,
    receiver: LinkReceiver,
    air: A,
    events: &'a dyn Fn(LinkEvent),
    /// Time 0 of the state machine.
    origin: Instant,
    sending: bool,
    /// Stream position where the transmission heard ends.
    busy_until: Option<u64>,
    /// Last one told.
    status: Option<Status>,
    progress: Progress,
    /// When the elements on the air began, and their duration (s).
    elements: Option<(Instant, f64)>,
    /// Stream position up to which the input level was measured, and when to
    /// go on.
    measured: u64,
    measure_at: Instant,
}

impl<A: Air> Worker<'_, A> {
    fn run(&mut self, requests: &Receiver<LinkRequest>, stop: &AtomicBool) -> Result<(), String> {
        let mut heard = (self.ring.written(), Instant::now());
        while !stop.load(Ordering::Relaxed) {
            match requests.recv_timeout(POLL) {
                Ok(r) => self.request(r),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if self.ring.written() != heard.0 {
                heard = (self.ring.written(), Instant::now());
            } else if heard.1.elapsed() > CAPTURE_LOST {
                return Err("no audio from the input device".into());
            }
            if self.sending && self.air.is_over()? {
                self.sending = false;
                self.elements = None;
                self.receiver.restart(self.ring.written());
                (self.events)(LinkEvent::Ptt(false));
                self.give(Input::Sent);
            }
            while !self.sending {
                self.receiver.look_for(self.station.search());
                let Some(h) = self.receiver.step(self.ring) else {
                    break;
                };
                self.heard(h);
            }
            if self.busy_until.is_some_and(|b| self.ring.written() >= b) {
                self.set_busy(None);
            }
            if self.station.deadline().is_some_and(|d| d <= self.now()) {
                self.give(Input::Tick);
            }
            self.tell();
        }
        Ok(())
    }

    /// What changed, for the operator.
    fn tell(&mut self) {
        let status = self.station.status();
        if self.status != Some(status) {
            self.status = Some(status);
            (self.events)(LinkEvent::Status(status));
        }
        let progress = self.progress();
        if self.progress != progress {
            self.progress = progress;
            (self.events)(LinkEvent::Progress(progress));
        }
        if let Some(s) = self.receiver.take_scope() {
            (self.events)(LinkEvent::Scope(s));
        }
        if Instant::now() >= self.measure_at {
            self.measure_at = Instant::now() + INPUT_LEVEL_EVERY;
            let end = self.ring.written();
            let from = self.measured.max(end.saturating_sub(AUDIO_RATE as u64));
            self.measured = end;
            let mut x = vec![0.0; (end - from) as usize];
            if !self.sending && !x.is_empty() && matches!(self.ring.read(from, &mut x), Read::Ok) {
                let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                (self.events)(LinkEvent::InputPeak(peak));
            }
        }
    }

    /// That of the station, which counts whole transmissions, down to the
    /// codeword.
    fn progress(&self) -> Progress {
        let mut p = self.station.progress();
        if let Some((start, duration)) = self.elements {
            let part = Instant::now()
                .saturating_duration_since(start)
                .as_secs_f64()
                / duration;
            let on_the_air = (p.sent - p.confirmed) as f64 * part.min(1.0);
            p.sent = p.confirmed + on_the_air as usize;
        }
        // Text frames are not packets: nothing is to be received then.
        if let Some(all) = p.to_receive {
            p.received = (p.received + self.receiver.packets()).min(all);
        }
        p
    }

    fn now(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }

    fn log(&self, what: String) {
        (self.events)(LinkEvent::Log(what));
    }

    fn request(&mut self, r: LinkRequest) {
        self.give(match r {
            LinkRequest::Listen(calls) => Input::Listen(calls),
            LinkRequest::Connect { from, to } => Input::Connect {
                from,
                to,
                tag: random_tag(),
            },
            LinkRequest::Send(bytes) => Input::Send(bytes),
            LinkRequest::Disconnect => Input::Disconnect,
            LinkRequest::Abort => Input::Abort,
        });
    }

    fn heard(&mut self, h: Heard) {
        match h {
            Heard::Head(frame, lead_in) => {
                let bytes = frame.bytes.clone().unwrap_or_default();
                let expect = SFrame::decode(&bytes).ok().and_then(|f| {
                    let lead_in =
                        lead_in.map_or("-".into(), |l| format!("{:.2} s", l as f64 / 100.0));
                    self.log(format!("RX {:.1} dB, lead-in {lead_in}, {f}", frame.mer_db));
                    announced(&f)
                });
                if let Some(e) = &expect {
                    let length = (ShortKind::S.duration_s() + e.duration_s()) * FS;
                    self.set_busy(Some(frame.start as u64 + length as u64));
                }
                let input = Input::Head {
                    bytes,
                    mer_db: frame.mer_db,
                    lead_in,
                };
                for a in self.station.handle(self.now(), input) {
                    match a {
                        Action::Expect(e) => self.receiver.expect(e, &frame),
                        a => self.act(a),
                    }
                }
            }
            Heard::Elements(r) => {
                self.set_busy(None);
                self.log(match &r {
                    Received::Probe(p) => format!("RX {} probe segments", p.len()),
                    Received::Frames(f) => format!("RX {} L frames", f.len()),
                    Received::Burst { codewords, mer_db } => format!(
                        "RX {} codewords, {}",
                        codewords.len(),
                        mer_db.map_or("no signal".into(), |m| format!("{m:.1} dB"))
                    ),
                });
                self.give(Input::Elements(r));
            }
            Heard::Incoming(busy) => self.set_busy(Some(busy)),
            Heard::Superframe(sf) => {
                self.log(format!(
                    "RX superframe {} without its S frame, {} of {} codewords, {}",
                    sf.index,
                    sf.codewords.len(),
                    sf.sent,
                    sf.mer_db
                        .map_or("no signal".into(), |m| format!("{m:.1} dB"))
                ));
                if sf.last {
                    self.set_busy(None);
                }
                self.give(Input::Superframe(sf));
            }
            Heard::Frame(bytes, mer_db, busy) => {
                self.log(format!("RX L frame without its S frame, {mer_db:.1} dB"));
                self.set_busy(Some(busy));
                self.give(Input::Frame { bytes, mer_db });
            }
        }
    }

    fn set_busy(&mut self, until: Option<u64>) {
        let change = until.is_some() != self.busy_until.is_some();
        self.busy_until = until;
        if change {
            (self.events)(LinkEvent::Busy(until.is_some()));
            self.give(Input::Busy(until.is_some()));
        }
    }

    fn give(&mut self, input: Input) {
        for a in self.station.handle(self.now(), input) {
            self.act(a);
        }
    }

    fn act(&mut self, a: Action) {
        let event = match a {
            Action::Transmit(t) => {
                let mut samples = t.samples();
                if self.preemphasis {
                    apply_preemphasis(&mut samples);
                }
                self.set_busy(None);
                self.sending = true;
                let duration = t.elements.duration_s();
                let head = Duration::from_secs_f64(t.duration_s() - duration);
                self.elements = (duration > 0.0).then(|| (Instant::now() + head, duration));
                (self.events)(LinkEvent::Ptt(true));
                self.air.send(samples);
                LinkEvent::Log(format!("TX {t}"))
            }
            // Only a head is answered so, see `heard`.
            Action::Expect(_) => return,
            Action::Deliver(b) => LinkEvent::Deliver(b),
            Action::Confirmed(n) => LinkEvent::Confirmed(n),
            Action::Called(c) => LinkEvent::Called(c),
            Action::Missed => LinkEvent::Missed,
            Action::Connected { caller, called } => LinkEvent::Connected { caller, called },
            Action::Ended(e) => LinkEvent::Ended(e),
            Action::OtherVersion(v) => {
                LinkEvent::Log(format!("RX a station with link version {v}"))
            }
        };
        (self.events)(event);
    }
}

/// Session tag of a call: not 0, different from one call to the next.
fn random_tag() -> u16 {
    let h = RandomState::new().build_hasher().finish();
    (h as u16).max(1)
}

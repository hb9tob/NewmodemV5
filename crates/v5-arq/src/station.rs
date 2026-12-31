//! One station of a connected link (`docs/V5_CONNECTED_SPEC.md` section 7):
//! call, turns, polls, disconnection.
//!
//! [`Station::handle`] takes the time and one [`Input`] and returns the
//! [`Action`]s to carry out; [`Station::deadline`] tells when to call it
//! again with [`Input::Tick`] if nothing happens before.
//!
//! Reception goes in two steps: every S frame is given as [`Input::Head`];
//! the station answers with [`Action::Expect`] when elements follow, and
//! gets them all at once as [`Input::Elements`], even if none decoded.
//!
//! Elements whose S frame was lost are given one by one as
//! [`Input::Superframe`] or [`Input::Frame`]; [`Station::search`] tells which
//! ones to look for.

use std::collections::VecDeque;
use std::fmt;

use v5_phy::connected::{burst_transmission_samples, BurstPlan, N_MIN};
use v5_phy::ctrl::BASE_ESI_MAX;
use v5_phy::probe::{probe_transmission_samples, PROBE_LEVELS_DB};
use v5_phy::rx::connected::SuperframeSearch;
use v5_phy::rx::probe::SegmentMer;
use v5_phy::short::{opening_samples, short_transmission_samples, GAP_S};
use v5_phy::{Profile, ShortKind, TxOptions};

use crate::adapt::{Adapt, Carrier};
use crate::frame::{
    Call, Callsign, Descriptor, FrameError, LFrame, Link, MaxRate, Reason, Report, SBody, SFrame,
    NEED_HELD, NEED_UNKNOWN,
};
use crate::incoming::Incoming;
use crate::outgoing::{packets_of, Elements, Outgoing, Terms, OBJECT_MAX};

/// Milliseconds, from any origin, never going back.
pub type Time = u64;

/// Calls without an answer before giving up (provisional).
const CONNECT_TRIES: u32 = 5;
/// Calls are up to this much further apart, drawn from the tag.
const CONNECT_SPREAD_MS: Time = 2000;
/// The same for a probe repeated only because a station was too weak: the link
/// comes up without it (provisional).
const WEAK_TRIES: u32 = 2;
/// Polls without an answer before the link is lost (provisional).
const POLL_TRIES: u32 = 8;
/// DISC sent at most.
const DISC_TRIES: u32 = 3;
/// Turnaround of the peer before it was measured (provisional).
const TURNAROUND_FIRST_MS: Time = 2500;
/// Added to the longest turnaround measured.
const TURNAROUND_MARGIN_MS: Time = 300;
/// Turnarounds remembered.
const TURNAROUNDS: usize = 8;
/// Quiet time after which the caller polls: after the last data, then after
/// each poll that brought none, the last one from then on (provisional).
const IDLE_POLL_MS: [Time; 5] = [1000, 2000, 4000, 8000, 10_000];
/// The caller ends the session instead of the poll after this many that
/// brought no data: the seventh wait of 10 s is over (provisional).
const IDLE_POLLS_MAX: usize = 10;
/// Time left to the host to answer what it was just given, so that its data
/// go with the acknowledgement (provisional).
const HOST_MS: Time = 500;
/// Silence of the caller after which the called station gives the link up
/// (provisional).
const CALLED_SILENCE_MS: Time = 30_000;
/// The same once it has said DISC.
const CLOSING_SILENCE_MS: Time = 20_000;
/// A callsign is sent at least this often (provisional).
const IDENT_MS: Time = 5 * 60_000;
/// Lead-in of CONNECT, ACCEPT and polls (10 ms steps).
const LEAD_IN_LONG: u8 = 60;
/// Longest one, once shorter ones were not enough (10 ms, provisional).
const LEAD_IN_MAX: u8 = 150;
/// A repeater that has to be opened again: nothing heard for this long.
const OPEN_MS: Time = 5000;
/// Added to [`Config::opening_s`] for what the repeater does not hear (s).
const OPENING_EXTRA_S: f64 = 1.0;
/// Shortest lead-in, and what is added to the part not heard (10 ms).
const LEAD_IN_MIN: u8 = 6;
const LEAD_IN_EXTRA: u8 = 15;
/// Immediate answers to measure before a lead-in under the long one: what is
/// lost may change from one transmission to the next (provisional).
const LEAD_IN_MEASURED: u32 = 3;
/// Added to a lead-in that was too short for its transmission to be heard
/// (10 ms, provisional).
const LEAD_IN_STEP: u8 = 20;
/// A transmission is an immediate answer up to this long after the end of what
/// it answers. Only there does a short part not heard show that a short
/// lead-in is enough: after a pause the radio of the peer receives already.
const IMMEDIATE_MS: Time = 100;
/// Transmissions of an object in a row that bring the peer nothing before the
/// link is given up (provisional).
const STALLED_MAX: u32 = 10;
/// Time to find an element once enough of it was received.
const FIND_MS: Time = 300;
/// Allowance over the announced length for a reception to be handed over.
const RECEPTION_SLACK_MS: Time = 2000;
/// Range of the TX peak level (dBFS). A station that is still too loud at the
/// lowest one gives up.
pub const LEVEL_RANGE_DBFS: (f32, f32) = (-25.0, 0.0);
/// Level from which down the operator should lower the audio into the radio
/// (dBFS).
pub const LEVEL_WARNING_DBFS: f32 = -12.0;
/// Probes repeated in one call because a station was too loud or too weak.
const PROBE_ROUNDS_MAX: u8 = 4;
/// Shortest MAX_KEYDOWN: a superframe of N_MIN codewords in HIGH4 fits.
pub const KEYDOWN_MIN_S: u8 = 5;

/// Settings of a station.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub max_rate: MaxRate,
    /// Longest transmission (s), [`KEYDOWN_MIN_S`] at least.
    pub max_keydown_s: u8,
    /// TX peak level at the start of every session (dBFS), within
    /// [`LEVEL_RANGE_DBFS`]. What one session found says nothing of the path
    /// of the next one.
    pub level_dbfs: f32,
    /// Shortest transmission (s) that opens the repeater for good, 0 without
    /// one. The caller makes its first transmission that long.
    pub opening_s: u8,
}

/// What happens to a station.
#[derive(Clone, Debug)]
pub enum Input {
    /// Callsigns under which calls are answered, none to begin with. A session
    /// under way goes on.
    Listen(Vec<Callsign>),
    /// Call `to` as `from`. `tag`: a random number other than 0. Ignored in a
    /// session.
    Connect {
        from: Callsign,
        to: Callsign,
        tag: u16,
    },
    /// Bytes for the peer, sent as one object if they fit.
    Send(Vec<u8>),
    /// End the session once everything was sent.
    Disconnect,
    /// End the session now.
    Abort,
    /// The channel became busy or free.
    Busy(bool),
    /// The last [`Action::Transmit`] is over.
    Sent,
    /// An S frame decoded.
    Head {
        bytes: Vec<u8>,
        mer_db: f64,
        /// Lead-in heard ahead of it (10 ms), if measured.
        lead_in: Option<u8>,
    },
    /// What was expected is over.
    Elements(Received),
    /// A superframe heard although no burst was announced.
    Superframe(Superframe),
    /// The same for an L frame.
    Frame { bytes: Vec<u8>, mer_db: f64 },
    /// Only the time.
    Tick,
}

/// Elements received, as far as they decoded.
#[derive(Clone, Debug)]
pub enum Received {
    Probe(Vec<SegmentMer>),
    /// L frames, bytes and MER (dB).
    Frames(Vec<(Vec<u8>, f64)>),
    Burst {
        /// (ESI, packet).
        codewords: Vec<(u32, Vec<u8>)>,
        /// MER of the last superframe demodulated (dB).
        mer_db: Option<f64>,
    },
}

/// A superframe whose S frame was lost: what its CTRL says and what decoded.
#[derive(Clone, Debug)]
pub struct Superframe {
    pub tag: u16,
    pub profile: &'static Profile,
    pub object: u8,
    /// Its place in the burst, from 0, and whether it is the last one.
    pub index: u8,
    pub last: bool,
    /// Codewords sent in it.
    pub sent: usize,
    /// (ESI, packet) of those decoded.
    pub codewords: Vec<(u32, Vec<u8>)>,
    pub mer_db: Option<f64>,
}

/// Elements to look for while none are expected.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Search {
    /// Superframes of the session with this tag.
    Superframes(u16, &'static Profile),
    /// L frames.
    Frames,
}

/// Elements being received without their head.
#[derive(Clone, Copy, Debug, Default)]
struct Headless {
    /// Of a burst.
    profile: Option<&'static Profile>,
    decoded: usize,
    /// Codewords of the superframes heard.
    heard: usize,
    mer_db: Option<f64>,
}

/// What follows the S frame just given.
#[derive(Clone, Debug, PartialEq)]
pub enum Expect {
    Probe,
    /// Number of L frames.
    Frames(usize),
    Burst(BurstPlan),
}

impl Expect {
    /// From the end of the S frame.
    pub fn duration_s(&self) -> f64 {
        match self {
            Self::Probe => Elements::Probe.duration_s(),
            Self::Frames(n) => GAP_S + *n as f64 * ShortKind::L.duration_s(),
            Self::Burst(plan) => GAP_S + plan.duration_s(),
        }
    }
}

/// One transmission.
#[derive(Clone, Debug, PartialEq)]
pub struct Transmission {
    /// Signal ahead of the lead-in, to open a repeater.
    pub opening_s: f64,
    pub lead_in_s: f64,
    /// One S frame, or IDENT and one more, back to back.
    pub heads: Vec<SFrame>,
    pub elements: Elements,
    /// Peak level (dBFS).
    pub level_dbfs: f32,
}

impl Transmission {
    pub fn duration_s(&self) -> f64 {
        self.opening_s
            + self.lead_in_s
            + self.heads.len() as f64 * ShortKind::S.duration_s()
            + self.elements.duration_s()
    }

    /// The transmission as audio (48 kHz).
    pub fn samples(&self) -> Vec<f32> {
        let mut out = Vec::new();
        if self.opening_s > 0.0 {
            let opts = TxOptions {
                level_dbfs: self.level_dbfs,
            };
            out = opening_samples(self.opening_s, &opts);
        }
        out.extend(self.content());
        out
    }

    fn content(&self) -> Vec<f32> {
        let heads: Vec<Vec<u8>> = self.heads.iter().map(SFrame::encode).collect();
        let lead = self.lead_in_s;
        let opts = TxOptions {
            level_dbfs: self.level_dbfs,
        };
        match &self.elements {
            Elements::None => short_transmission_samples(lead, &heads, &[], &opts),
            Elements::Probe => probe_transmission_samples(lead, &heads, &opts),
            Elements::Frames(f) => {
                let f: Vec<Vec<u8>> = f.iter().map(|f| f.encode()).collect();
                short_transmission_samples(lead, &heads, &f, &opts)
            }
            Elements::Burst { plan, packets } => {
                burst_transmission_samples(lead, &heads, plan, packets, &opts)
            }
        }
    }
}

/// One line for the operator's log.
impl fmt::Display for Transmission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:+.1} dBFS, lead-in {:.2} s",
            self.level_dbfs, self.lead_in_s
        )?;
        if self.opening_s > 0.0 {
            write!(f, " after {:.1} s to open the repeater", self.opening_s)?;
        }
        for h in &self.heads {
            write!(f, ", {h}")?;
        }
        match &self.elements {
            Elements::None => Ok(()),
            Elements::Probe => f.write_str(" + probe"),
            Elements::Frames(l) => write!(f, " + {} L", l.len()),
            Elements::Burst { plan, .. } => {
                write!(f, " + {} x {}", plan.n_codewords(), plan.profile.name)
            }
        }
    }
}

/// Why a session ended, or never began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Said by one of the stations.
    Disconnected(Reason),
    /// The call was not answered.
    NoAnswer,
    /// This station overmodulates even at the lowest level: the operator has
    /// to lower the audio into the radio.
    TooLoud,
}

/// What the caller of [`Station::handle`] has to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Send this, then give [`Input::Sent`].
    Transmit(Transmission),
    /// Receive this, then give [`Input::Elements`].
    Expect(Expect),
    /// Bytes from the peer, exact and in order.
    Deliver(Vec<u8>),
    /// This many more bytes of [`Input::Send`] reached the peer.
    Confirmed(usize),
    /// A call is being answered: [`Action::Connected`] or [`Action::Missed`]
    /// follows.
    Called(Callsign),
    /// That call did not come up.
    Missed,
    Connected {
        caller: Callsign,
        called: Callsign,
    },
    Ended(End),
    /// A station with another version of the link was heard.
    OtherVersion(u8),
}

/// What a station is doing, for its operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    /// No session.
    Idle,
    Sending,
    Receiving,
    /// Its host has a moment to add data to the answer.
    Holding,
    /// The peer has to answer.
    Waiting,
    /// Nothing under way: the peer, or a timer, starts the next exchange.
    Quiet,
}

/// The state machine as its operator sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    pub doing: Doing,
    /// Station at the other end, calls included.
    pub peer: Option<Callsign>,
    /// This station made the call.
    pub caller: bool,
    /// The session is up.
    pub up: bool,
    /// The session is being ended.
    pub closing: bool,
    /// Transmissions repeated without an answer, and the most there can be.
    pub tries: (u32, u32),
    /// Probes repeated because a station was too loud or too weak.
    pub round: u8,
    /// TX peak level (dBFS).
    pub level_dbfs: f32,
    /// What the peer wants to receive, and the MER it expects (dB).
    pub sends: Option<(Carrier, Option<f32>)>,
    /// What this station wants to receive, and the MER expected (dB).
    pub receives: Option<(Carrier, Option<f32>)>,
}

/// Data on their way, for the operator, in RaptorQ packets (one per
/// codeword). Counted from the time there was nothing left to transfer; what
/// goes as text or in an S frame does not count, nor do repair packets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The peer has them.
    pub confirmed: usize,
    /// Those, and the ones sent since its last report.
    pub sent: usize,
    pub to_send: usize,
    pub received: usize,
    /// Of the objects announced so far. `None`: the announcement was lost.
    pub to_receive: Option<usize>,
    /// The peer has more objects to announce.
    pub more: bool,
}

/// Packets of the objects finished since a transfer began.
#[derive(Clone, Copy, Debug, Default)]
struct Finished {
    packets: usize,
    /// Nothing is left: the next transfer counts from 0.
    over: bool,
}

impl Finished {
    /// `under_way`: packets are being transferred now. `goes_on`: others
    /// follow.
    fn update(&mut self, under_way: bool, goes_on: bool) {
        if under_way && self.over {
            *self = Self::default();
        } else if !under_way && !goes_on {
            self.over = true;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Caller: no ACCEPT yet.
    Calling,
    /// Called: no LINK yet.
    Called,
    Up,
    /// DISC sent, or to be sent now.
    Closing(Reason),
}

#[derive(Clone, Debug)]
enum Turn {
    /// Nothing under way since that time.
    Free(Time),
    /// On the air.
    Sending { answer: bool },
    /// This station has to answer; its host has until that time to add data.
    Holding(Time),
    /// The peer has to answer, by that time.
    Waiting { sent: Time, until: Time },
    /// Elements are being received behind this head, until that time at most.
    Receiving { head: SBody, until: Time },
}

#[derive(Clone, Debug)]
struct Session {
    tag: u16,
    me: Callsign,
    peer: Callsign,
    caller: bool,
    phase: Phase,
    turn: Turn,
    max_rate: MaxRate,
    keydown_s: u8,
    /// Probes repeated because one of the stations was too loud or too weak.
    round: u8,
    /// Caller: the stations heard each other, and the probe is repeated only
    /// for more level.
    weak: bool,
    /// Transmissions repeated without an answer.
    tries: u32,
    /// Last LINK sent, and its number.
    tx_seq: u8,
    last_link: Option<Link>,
    /// tx_seq of the last LINK received.
    rx_seq: Option<u8>,
    /// Lead-in of the last transmission, of the next one, and heard on the
    /// peer's last one (10 ms).
    lead_in_sent: u8,
    lead_in: u8,
    lead_in_heard: Option<u8>,
    /// Longest part not heard of a transmission, once one was measured.
    lead_in_lost: Option<u8>,
    /// Transmissions not heard since the last one that was.
    unheard: u32,
    /// Immediate answers measured.
    lead_in_measured: u32,
    /// Shorter ones were not enough.
    lead_in_least: u8,
    /// End of what was last heard of the peer.
    heard_at: Option<Time>,
    /// The last transmission was an immediate answer.
    immediate: bool,
    /// An ACCEPT was sent.
    accepted: bool,
    /// The last transmission was long enough to open the repeater.
    opens: bool,
    /// End of the last one that was.
    opened_at: Option<Time>,
    turnarounds: VecDeque<Time>,
    last_ident: Time,
    level_dbfs: f32,
    // What the peer asked of this station.
    carrier: Carrier,
    mer_db: Option<f32>,
    // What this station asks of the peer.
    adapt: Adapt,
    level_asked: f32,
    outgoing: Option<Outgoing>,
    /// What the peer still wants of `outgoing`.
    need: u16,
    /// Reports in a row that say it got nothing more.
    stalled: u32,
    next_object: u8,
    incoming: Incoming,
    /// The peer has more to send.
    peer_goes_on: bool,
    /// Objects other than the one announced last.
    peer_more: bool,
    /// Packets sent since the last report of the peer.
    unreported: usize,
    tx_finished: Finished,
    rx_finished: Finished,
    /// Caller: polls since the last data, either way.
    idle_polls: usize,
    /// Elements heard since the last S frame of the peer, not answered.
    headless: Option<Headless>,
}

/// State machine of one station.
#[derive(Clone, Debug)]
pub struct Station {
    config: Config,
    listen: Vec<Callsign>,
    session: Option<Session>,
    /// Objects waiting.
    queue: VecDeque<Vec<u8>>,
    disconnect: bool,
    busy: bool,
    /// Last change of `busy`.
    busy_changed: Time,
    /// The last session, whose DISC may be repeated, and whether an answer to
    /// it is on the air.
    closed: Option<(u16, Callsign)>,
    /// TX peak level the last session settled on (dBFS).
    settled_dbfs: f32,
    parting: bool,
}

fn ms(s: f64) -> Time {
    (s * 1000.0).ceil() as Time
}

fn s_ms() -> Time {
    ms(ShortKind::S.duration_s())
}

impl Session {
    fn new(
        tag: u16,
        me: Callsign,
        peer: Callsign,
        caller: bool,
        now: Time,
        config: &Config,
    ) -> Self {
        Self {
            tag,
            me,
            peer,
            caller,
            phase: if caller {
                Phase::Calling
            } else {
                Phase::Called
            },
            turn: Turn::Free(now),
            max_rate: config.max_rate,
            keydown_s: config.max_keydown_s,
            round: 0,
            weak: false,
            tries: 0,
            tx_seq: 0,
            last_link: None,
            rx_seq: None,
            lead_in_sent: LEAD_IN_LONG,
            lead_in: LEAD_IN_LONG,
            lead_in_heard: None,
            lead_in_lost: None,
            unheard: 0,
            lead_in_measured: 0,
            lead_in_least: LEAD_IN_MIN,
            heard_at: None,
            immediate: false,
            accepted: false,
            opens: false,
            opened_at: None,
            turnarounds: VecDeque::new(),
            last_ident: now,
            level_dbfs: config.level_dbfs,
            carrier: Carrier::Slices,
            mer_db: None,
            adapt: Adapt::new(config.max_rate),
            level_asked: 0.0,
            outgoing: None,
            need: NEED_UNKNOWN,
            stalled: 0,
            next_object: 0,
            incoming: Incoming::default(),
            peer_goes_on: false,
            peer_more: false,
            unreported: 0,
            tx_finished: Finished::default(),
            rx_finished: Finished::default(),
            idle_polls: 0,
            headless: None,
        }
    }

    /// Limits of the other station, from its CONNECT or ACCEPT.
    fn agree(&mut self, call: &Call) {
        self.max_rate = self.max_rate.min(call.max_rate);
        self.keydown_s = self.keydown_s.min(call.max_keydown_s).max(KEYDOWN_MIN_S);
        self.adapt = Adapt::new(self.max_rate);
    }

    /// Packets the peer holds of the object being sent, and its K.
    fn sending(&self) -> Option<(usize, usize)> {
        let o = self.outgoing.as_ref().filter(|o| o.is_coded())?;
        let held = match self.need {
            NEED_UNKNOWN => 0,
            n if n & NEED_HELD != 0 => (n & !NEED_HELD) as usize,
            n => o.k().saturating_sub(n as usize),
        };
        Some((held.min(o.k()), o.k()))
    }

    /// Packets held of the object being received, and its K if known.
    fn receiving(&self) -> Option<(usize, Option<usize>)> {
        let held = self.incoming.packets();
        let announced = match &self.turn {
            Turn::Receiving {
                head: SBody::Link(l),
                ..
            } => match l.descriptor {
                Descriptor::Burst { object, info, .. }
                | Descriptor::Slices { object, info, .. }
                    if object == self.incoming.expected() =>
                {
                    Some(info.k())
                }
                _ => None,
            },
            _ => None,
        };
        match announced {
            Some(k) => Some((held.map_or(0, |h| h.0).min(k), Some(k))),
            None => held.map(|(n, k)| (k.map_or(n, |k| n.min(k)), k)),
        }
    }

    /// How long to wait for the S frame of an answer.
    fn answer_ms(&self) -> Time {
        let t = self.turnarounds.iter().max();
        // That of the peer grows by a step each time it was not heard, but
        // the first.
        let steps = self.tries.saturating_sub(1).min(u8::MAX as u32) as u8;
        let lead_in = self
            .lead_in_heard
            .map_or(LEAD_IN_LONG, |l| l.max(LEAD_IN_LONG))
            .saturating_add(steps.saturating_mul(LEAD_IN_STEP))
            .min(LEAD_IN_MAX) as Time
            * 10;
        // If the S frame is lost, the elements behind it must be found before
        // this station keys over them.
        let element = self.searched().map_or(0, |c| {
            let reach = match c {
                Carrier::Burst(p) => SuperframeSearch::reach_s(p),
                Carrier::Slices => ShortKind::L.duration_s(),
            };
            LEAD_IN_MIN as Time * 10 + ms(GAP_S + reach) + FIND_MS
        });
        // Two stations that call each other must not stay in step.
        let apart = match self.phase {
            Phase::Calling => {
                let draw = self.tag.rotate_left(5 * self.tries).wrapping_mul(0x9E37);
                draw as Time % CONNECT_SPREAD_MS
            }
            _ => 0,
        };
        t.copied().unwrap_or(TURNAROUND_FIRST_MS)
            + TURNAROUND_MARGIN_MS
            + s_ms()
            + lead_in.max(element)
            + apart
    }

    /// What the peer was last asked to send in.
    fn searched(&self) -> Option<Carrier> {
        Carrier::from_code(self.last_link.as_ref()?.report.profile)
    }

    /// The burst without a head is known to have had `sent` codewords. Those
    /// never heard say something of the profile only if they are most of it:
    /// the start may have been cut.
    fn headless_over(&mut self, sent: usize) {
        if let Some(Headless {
            profile: Some(p),
            decoded,
            heard,
            mer_db,
        }) = self.headless
        {
            let sent = if 2 * decoded < sent { sent } else { heard };
            self.adapt.burst(p, mer_db, decoded, sent);
        }
    }

    /// Something of the peer was heard, its S frame lost. `false`: not in a
    /// state to receive it.
    fn heard_headless(&mut self, now: Time) -> bool {
        let up = matches!(self.phase, Phase::Up | Phase::Closing(_));
        if !up || matches!(self.turn, Turn::Sending { .. } | Turn::Receiving { .. }) {
            return false;
        }
        self.heard_at = Some(now);
        self.tries = 0;
        self.idle_polls = 0;
        if let Turn::Free(since) = &mut self.turn {
            *since = now;
        }
        self.headless.get_or_insert_default();
        true
    }

    /// A frame of the peer was heard at `now`.
    fn heard(&mut self, now: Time, lead_in: Option<u8>) {
        if let Turn::Waiting { sent, .. } = self.turn {
            if self.tries == 0 {
                let ahead = s_ms() + lead_in.unwrap_or(0) as Time * 10;
                self.turnarounds
                    .push_back((now - sent).saturating_sub(ahead));
                if self.turnarounds.len() > TURNAROUNDS {
                    self.turnarounds.pop_front();
                }
            }
        }
        self.heard_at = Some(now);
        self.lead_in_heard = lead_in;
        self.tries = 0;
    }

    fn report(&mut self) -> Report {
        let mut w = self.adapt.wanted();
        let (object, need) = self.incoming.report();
        // The peer follows a report on a burst without its head only if it
        // says so (see `Station::link`).
        if self.headless.is_some() && (need == NEED_UNKNOWN || need & NEED_HELD == 0) {
            w.level_db = 0.0;
        }
        self.level_asked = w.level_db;
        Report {
            object,
            need,
            profile: w.carrier.code(),
            mer_db: w.mer_db,
            level_db: w.level_db,
            // That of an earlier transmission if the last S frame was lost.
            lead_in: self.lead_in_heard.filter(|_| self.headless.is_none()),
        }
    }

    /// What the peer asks, from a report on this station's last
    /// transmission.
    fn follow(&mut self, r: &Report) {
        if let Some(c) = Carrier::from_code(r.profile) {
            self.carrier = c;
        }
        self.mer_db = r.mer_db;
        let (lowest, highest) = LEVEL_RANGE_DBFS;
        self.level_dbfs = (self.level_dbfs + r.level_db).clamp(lowest, highest);
        self.unheard = 0;
        if let Some(heard) = r.lead_in {
            let lost = self.lead_in_sent.saturating_sub(heard);
            let lost = self.lead_in_lost.map_or(lost, |l| l.max(lost));
            self.lead_in_lost = Some(lost);
            self.lead_in_measured += u32::from(self.immediate);
            // Heard after all: beyond the long one, losses tell nothing.
            let enough = lost.saturating_add(LEAD_IN_EXTRA).max(LEAD_IN_LONG);
            self.lead_in_least = self.lead_in_least.min(enough);
            self.set_lead_in();
        }
    }

    /// The long one at least until enough immediate answers were measured.
    fn set_lead_in(&mut self) {
        let least = if self.lead_in_measured < LEAD_IN_MEASURED {
            LEAD_IN_LONG
        } else {
            self.lead_in_least
        };
        self.lead_in = self
            .lead_in_lost
            .map_or(LEAD_IN_LONG, |l| l.saturating_add(LEAD_IN_EXTRA))
            .clamp(least.max(self.lead_in_least), LEAD_IN_MAX);
    }

    /// The last transmission, or its beginning, was not heard: maybe for its
    /// lead-in.
    fn not_heard(&mut self) {
        self.unheard += 1;
        // One alone may have been lost for any other reason.
        let most = if self.unheard < 2 {
            LEAD_IN_LONG.max(self.lead_in_least)
        } else {
            LEAD_IN_MAX
        };
        let longer = self.lead_in_sent.saturating_add(LEAD_IN_STEP);
        self.lead_in_least = self.lead_in_least.max(longer.min(most));
        self.set_lead_in();
    }

    /// For what has to be heard at once.
    fn long_lead_in(&self) -> u8 {
        self.lead_in.max(LEAD_IN_LONG)
    }

    /// The repeater, if there is one, has to be opened again.
    fn repeater_closed(&self, now: Time) -> bool {
        self.caller
            && (self.heard_at.is_none()
                || self
                    .heard_at
                    .max(self.opened_at)
                    .is_some_and(|t| now > t + OPEN_MS))
    }
}

/// A level below the probe it was drawn from.
fn below_probe(level_db: f32) -> bool {
    level_db < PROBE_LEVELS_DB[0]
}

/// Or outside of it, either way: only a new probe tells what that level is
/// worth.
fn outside_probe(level_db: f32) -> bool {
    below_probe(level_db) || level_db > PROBE_LEVELS_DB[PROBE_LEVELS_DB.len() - 1]
}

impl Session {
    /// The probe went down to the lowest level and is still too loud there.
    fn too_loud(&self, r: &Report) -> bool {
        below_probe(r.level_db) && self.level_dbfs + PROBE_LEVELS_DB[0] <= LEVEL_RANGE_DBFS.0
    }
}

impl Station {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            listen: Vec::new(),
            session: None,
            queue: VecDeque::new(),
            disconnect: false,
            busy: false,
            busy_changed: 0,
            closed: None,
            settled_dbfs: config.level_dbfs,
            parting: false,
        }
    }

    /// In a session, or calling.
    pub fn peer(&self) -> Option<Callsign> {
        self.session.as_ref().map(|s| s.peer)
    }

    /// TX peak level the last session settled on (dBFS), or the one it began
    /// with.
    pub fn level_dbfs(&self) -> f32 {
        self.settled_dbfs
    }

    pub fn status(&self) -> Status {
        let Some(s) = &self.session else {
            return Status {
                doing: if self.parting {
                    Doing::Sending
                } else {
                    Doing::Idle
                },
                peer: None,
                caller: false,
                up: false,
                closing: false,
                tries: (0, 0),
                round: 0,
                level_dbfs: self.config.level_dbfs,
                sends: None,
                receives: None,
            };
        };
        let up = s.phase == Phase::Up;
        let wanted = s.adapt.wanted();
        Status {
            doing: match s.turn {
                Turn::Free(_) => Doing::Quiet,
                Turn::Sending { .. } => Doing::Sending,
                Turn::Holding(_) => Doing::Holding,
                Turn::Waiting { .. } => Doing::Waiting,
                Turn::Receiving { .. } => Doing::Receiving,
            },
            peer: Some(s.peer),
            caller: s.caller,
            up,
            closing: matches!(s.phase, Phase::Closing(_)),
            tries: (
                s.tries,
                match s.phase {
                    Phase::Calling => CONNECT_TRIES - 1,
                    Phase::Closing(_) => DISC_TRIES - 1,
                    Phase::Called | Phase::Up => POLL_TRIES,
                },
            ),
            round: s.round,
            level_dbfs: s.level_dbfs,
            sends: up.then_some((s.carrier, s.mer_db)),
            receives: up.then_some((wanted.carrier, wanted.mer_db)),
        }
    }

    /// How far the data of the session are, both ways.
    pub fn progress(&self) -> Progress {
        let Some(s) = &self.session else {
            return Progress::default();
        };
        let (held, k) = s.sending().unwrap_or_default();
        let confirmed = s.tx_finished.packets + held;
        let (got, wanted) = s.receiving().unwrap_or((0, Some(0)));
        let before = s.rx_finished.packets;
        Progress {
            confirmed,
            sent: confirmed + s.unreported.min(k - held),
            to_send: s.tx_finished.packets + k + self.queued_packets(),
            received: before + got,
            to_receive: wanted.map(|k| before + k),
            more: match &s.turn {
                Turn::Receiving {
                    head: SBody::Link(l),
                    ..
                } => l.more,
                _ => s.peer_more,
            },
        }
    }

    fn queued_packets(&self) -> usize {
        self.queue.iter().map(|b| packets_of(b)).sum()
    }

    /// What to look for while nothing is expected.
    pub fn search(&self) -> Option<Search> {
        let s = self.session.as_ref()?;
        let up = matches!(s.phase, Phase::Up | Phase::Closing(_));
        s.searched().filter(|_| up).map(|c| match c {
            Carrier::Burst(p) => Search::Superframes(s.tag, p),
            Carrier::Slices => Search::Frames,
        })
    }

    pub fn handle(&mut self, now: Time, input: Input) -> Vec<Action> {
        let mut out = Vec::new();
        let delivered = |s: &Station| Some(s.session.as_ref()?.incoming.delivered_packets());
        let before = delivered(self);
        match input {
            Input::Listen(calls) => self.listen = calls,
            Input::Connect { from, to, tag } => {
                if self.session.is_none() && !self.parting {
                    self.session = Some(Session::new(tag, from, to, true, now, &self.config));
                    self.queue.clear();
                    self.disconnect = false;
                }
            }
            Input::Send(bytes) => {
                if self.session.is_some() {
                    let parts = bytes.chunks(OBJECT_MAX).map(<[u8]>::to_vec);
                    self.queue.extend(parts);
                }
            }
            Input::Disconnect => match self.session.as_ref().map(|s| s.phase) {
                None => {}
                Some(Phase::Calling | Phase::Called) => self.abort(now, &mut out),
                Some(_) => self.disconnect = true,
            },
            Input::Abort => self.abort(now, &mut out),
            Input::Busy(b) => {
                if b != self.busy {
                    (self.busy, self.busy_changed) = (b, now);
                }
            }
            Input::Sent => self.sent(now),
            Input::Head {
                bytes,
                mer_db,
                lead_in,
            } => match SFrame::decode(&bytes) {
                Ok(f) => self.head(now, f, mer_db, lead_in, &mut out),
                Err(FrameError::Version(v)) => out.push(Action::OtherVersion(v)),
                Err(_) => {}
            },
            Input::Elements(r) => self.elements(now, Some(r), &mut out),
            Input::Superframe(sf) => self.superframe(now, sf, &mut out),
            Input::Frame { bytes, mer_db } => self.stray(now, &bytes, mer_db, &mut out),
            Input::Tick => {}
        }
        self.step(now, &mut out);
        if let Some(s) = self.session.as_ref().filter(|s| s.phase == Phase::Up) {
            self.settled_dbfs = s.level_dbfs;
        }
        let queued = self.queued_packets();
        if let Some(s) = &mut self.session {
            // Of the same session, or of one that has just begun.
            let new = s.incoming.delivered_packets();
            s.rx_finished.packets += new.saturating_sub(before.unwrap_or(0));
            let receiving = s.receiving().is_some();
            s.rx_finished.update(receiving, s.peer_goes_on);
            let sending = s.sending().is_some() || queued > 0;
            s.tx_finished.update(sending, false);
        }
        out
    }

    /// When to call [`handle`](Self::handle) again if nothing happens.
    pub fn deadline(&self) -> Option<Time> {
        let s = self.session.as_ref()?;
        match s.turn {
            Turn::Sending { .. } => None,
            Turn::Receiving { until, .. } => Some(until),
            Turn::Holding(_) if self.wants_to_send(s) => Some(0),
            Turn::Holding(until) => Some(until),
            // A frame may still be in the decoder when the channel gets free.
            Turn::Waiting { until, .. } => Some(self.when_free(until, TURNAROUND_MARGIN_MS)),
            // The called station only answers.
            Turn::Free(since) if !s.caller => Some(
                since
                    + match s.phase {
                        Phase::Closing(_) => CLOSING_SILENCE_MS,
                        _ => CALLED_SILENCE_MS,
                    },
            ),
            Turn::Free(since) => {
                let wait = if self.wants_to_send(s) || s.peer_goes_on {
                    0
                } else {
                    IDLE_POLL_MS[s.idle_polls.min(IDLE_POLL_MS.len() - 1)]
                };
                Some(self.when_free(since + wait, 0))
            }
        }
    }

    /// `t` at the earliest, after `quiet` of free channel. While the channel
    /// is busy: once no transmission can be that long.
    fn when_free(&self, t: Time, quiet: Time) -> Time {
        let keydown = self.config.max_keydown_s as Time * 1000;
        if self.busy {
            t.max(self.busy_changed + keydown + RECEPTION_SLACK_MS)
        } else {
            t.max(self.busy_changed + quiet)
        }
    }

    fn wants_to_send(&self, s: &Session) -> bool {
        s.phase != Phase::Up || s.outgoing.is_some() || !self.queue.is_empty() || self.disconnect
    }

    /// Whatever is due at `now`.
    fn step(&mut self, now: Time, out: &mut Vec<Action>) {
        if self.deadline().is_none_or(|d| d > now) {
            return;
        }
        let s = self.session.as_ref().expect("a deadline has a session");
        match s.turn {
            Turn::Sending { .. } => {}
            Turn::Receiving { .. } => self.elements(now, None, out),
            Turn::Waiting { .. } => self.no_answer(now, out),
            Turn::Holding(_) => self.answer(now, true, out),
            Turn::Free(_) if !s.caller => {
                let reason = match s.phase {
                    Phase::Closing(r) => r,
                    _ => Reason::LinkFailure,
                };
                self.end(End::Disconnected(reason), out)
            }
            Turn::Free(_) => match s.phase {
                Phase::Calling => self.send_connect(now, out),
                Phase::Closing(r) => self.send_disc(now, r, out),
                Phase::Up | Phase::Called => self.next_turn(now, out),
            },
        }
    }

    fn abort(&mut self, now: Time, out: &mut Vec<Action>) {
        self.queue.clear();
        self.disconnect = false;
        let Some(s) = &mut self.session else { return };
        match s.phase {
            Phase::Calling | Phase::Called => {
                // Nothing to undo at the peer that its own timer does not.
                self.parting = matches!(s.turn, Turn::Sending { .. });
                self.end(End::Disconnected(Reason::Abort), out);
            }
            Phase::Up | Phase::Closing(_) => {
                s.outgoing = None;
                s.phase = Phase::Closing(Reason::Abort);
                s.tries = 0;
                // The peer may be answering: the DISC comes after that.
                if matches!(s.turn, Turn::Holding(_) | Turn::Free(_)) {
                    s.turn = Turn::Free(now);
                }
            }
        }
    }

    fn end(&mut self, end: End, out: &mut Vec<Action>) {
        if let Some(s) = self.session.take() {
            self.closed = Some((s.tag, s.me));
            self.queue.clear();
            self.disconnect = false;
            let loud = Reason::Overmodulated;
            match s.phase {
                Phase::Called => {
                    out.push(Action::Missed);
                    if end == End::Disconnected(loud) {
                        out.push(Action::Ended(end));
                    }
                }
                // Always before the session is up.
                Phase::Closing(r) if r == loud => {
                    if !s.caller {
                        out.push(Action::Missed);
                    }
                    out.push(Action::Ended(End::TooLoud));
                }
                _ => out.push(Action::Ended(end)),
            }
        }
    }

    // ---- Transmission ----

    /// Transmission of `body` and `elements` with the settings of the
    /// session.
    fn transmit(
        &mut self,
        now: Time,
        body: SBody,
        elements: Elements,
        lead_in: u8,
        answer: bool,
        out: &mut Vec<Action>,
    ) {
        let s = self.session.as_mut().expect("in a session");
        let mut heads = Vec::with_capacity(2);
        match body {
            SBody::Link(_) if now >= s.last_ident + IDENT_MS => {
                heads.push(SFrame {
                    tag: s.tag,
                    body: SBody::Ident { from: s.me },
                });
                s.last_ident = now;
            }
            SBody::Link(_) => {}
            _ => s.last_ident = now,
        }
        heads.push(SFrame { tag: s.tag, body });
        s.lead_in_sent = lead_in;
        s.immediate = s.heard_at.is_some_and(|t| now <= t + IMMEDIATE_MS);
        s.turn = Turn::Sending { answer };
        let mut t = Transmission {
            opening_s: 0.0,
            lead_in_s: lead_in as f64 / 100.0,
            heads,
            elements,
            level_dbfs: s.level_dbfs,
        };
        if self.config.opening_s > 0 {
            let least = self.config.opening_s as f64 + OPENING_EXTRA_S;
            if s.repeater_closed(now) {
                t.opening_s = (least - t.duration_s()).max(0.0);
            }
            s.opens = t.duration_s() >= least - 1e-3;
        }
        out.push(Action::Transmit(t));
    }

    fn sent(&mut self, now: Time) {
        if std::mem::take(&mut self.parting) {
            return;
        }
        let Some(s) = &mut self.session else { return };
        let Turn::Sending { answer } = s.turn else {
            return;
        };
        if s.opens {
            s.opened_at = Some(now);
        }
        // The caller alone looks after the link.
        s.turn = if answer && s.caller {
            Turn::Waiting {
                sent: now,
                until: now + s.answer_ms(),
            }
        } else {
            Turn::Free(now)
        };
    }

    fn call(&self) -> Call {
        let s = self.session.as_ref().expect("in a session");
        let (caller, called) = if s.caller {
            (s.me, s.peer)
        } else {
            (s.peer, s.me)
        };
        Call {
            caller,
            called,
            max_rate: self.config.max_rate,
            max_keydown_s: self.config.max_keydown_s.max(KEYDOWN_MIN_S),
            lead_in: s.long_lead_in(),
            probe_segments: PROBE_LEVELS_DB.len() as u8,
        }
    }

    fn send_connect(&mut self, now: Time, out: &mut Vec<Action>) {
        let call = self.call();
        let s = self.session.as_mut().expect("in a session");
        let body = SBody::Connect {
            call,
            attempt: s.tries as u8,
            round: s.round,
            report: s.report(),
        };
        self.transmit(now, body, Elements::Probe, call.lead_in, true, out);
    }

    fn send_accept(&mut self, now: Time, out: &mut Vec<Action>) {
        let call = self.call();
        let report = self.session.as_mut().expect("in a session").report();
        let body = SBody::Accept { call, report };
        self.transmit(now, body, Elements::Probe, call.lead_in, true, out);
    }

    fn send_disc(&mut self, now: Time, reason: Reason, out: &mut Vec<Action>) {
        let s = self.session.as_mut().expect("in a session");
        s.phase = Phase::Closing(reason);
        let lead_in = if s.tries > 0 {
            s.long_lead_in()
        } else {
            s.lead_in
        };
        let body = SBody::Disc { from: s.me, reason };
        self.transmit(now, body, Elements::None, lead_in, true, out);
    }

    /// The turn is this station's: data, a disconnection, or a plain LINK.
    fn next_turn(&mut self, now: Time, out: &mut Vec<Action>) {
        let s = self.session.as_ref().expect("in a session");
        let done = s.outgoing.is_none() && self.queue.is_empty();
        let end = self.disconnect || s.idle_polls >= IDLE_POLLS_MAX;
        if done && end && !s.peer_goes_on {
            self.send_disc(now, Reason::Normal, out);
        } else {
            self.send_link(now, done, out);
        }
    }

    fn send_link(&mut self, now: Time, poll: bool, out: &mut Vec<Action>) {
        let s = self.session.as_mut().expect("in a session");
        if s.outgoing.is_none() {
            if let Some(bytes) = self.queue.pop_front() {
                s.outgoing = Some(Outgoing::new(s.next_object, bytes));
                s.next_object = s.next_object.wrapping_add(1);
                s.need = NEED_UNKNOWN;
                s.stalled = 0;
            }
        }
        let heads = 1 + usize::from(now >= s.last_ident + IDENT_MS);
        let terms = Terms {
            tag: s.tag,
            carrier: s.carrier,
            mer_db: s.mer_db,
            budget_s: s.keydown_s as f64
                - s.lead_in as f64 / 100.0
                - heads as f64 * ShortKind::S.duration_s(),
        };
        let (descriptor, elements) = match &mut s.outgoing {
            Some(o) => o.next(s.need, &terms),
            None => (Descriptor::None, Elements::None),
        };
        if s.outgoing.as_ref().is_some_and(Outgoing::is_coded) {
            s.unreported = match &elements {
                Elements::Burst { packets, .. } => packets.len(),
                Elements::Frames(f) => f.len() / 2,
                Elements::None | Elements::Probe => 0,
            };
        }
        s.tx_seq = s.tx_seq.wrapping_add(1);
        let link = Link {
            tx_seq: s.tx_seq,
            ack_seq: s.rx_seq.unwrap_or(0),
            poll,
            more: !self.queue.is_empty(),
            follows: elements != Elements::None,
            report: s.report(),
            descriptor,
        };
        let answer = poll || link.descriptor != Descriptor::None;
        s.last_link = Some(link.clone());
        s.headless = None;
        let lead_in = s.lead_in;
        self.transmit(now, SBody::Link(link), elements, lead_in, answer, out);
    }

    /// Caller: the call was answered. The called station waits for a LINK to
    /// be connected.
    fn come_up(&mut self, now: Time, out: &mut Vec<Action>) {
        let s = self.session.as_mut().expect("in a session");
        s.phase = Phase::Up;
        out.push(Action::Connected {
            caller: s.me,
            called: s.peer,
        });
        self.send_link(now, true, out);
    }

    /// The answer did not come.
    fn no_answer(&mut self, now: Time, out: &mut Vec<Action>) {
        let s = self.session.as_mut().expect("in a session");
        s.tries += 1;
        if s.headless.is_none() {
            s.not_heard();
        }
        match s.phase {
            Phase::Calling if s.weak && s.tries >= WEAK_TRIES => {
                s.tries = 0;
                self.come_up(now, out)
            }
            Phase::Calling if s.tries < CONNECT_TRIES => self.send_connect(now, out),
            Phase::Calling => self.end(End::NoAnswer, out),
            Phase::Closing(r) if s.tries < DISC_TRIES => self.send_disc(now, r, out),
            Phase::Closing(r) => self.end(End::Disconnected(r), out),
            // It did answer, and the end of that was lost.
            _ if s.headless.is_some() => self.answer_headless(now, out),
            _ if s.tries <= POLL_TRIES => {
                let mut link = s.last_link.clone().expect("an answer to a LINK");
                link.poll = true;
                link.follows = false;
                let link = SBody::Link(link);
                let lead_in = s.long_lead_in();
                self.transmit(now, link, Elements::None, lead_in, true, out);
            }
            _ => self.end(End::Disconnected(Reason::LinkFailure), out),
        }
    }

    // ---- Reception ----

    fn head(
        &mut self,
        now: Time,
        frame: SFrame,
        mer_db: f64,
        lead_in: Option<u8>,
        out: &mut Vec<Action>,
    ) {
        if let SBody::Connect { call, .. } = &frame.body {
            let own = self.session.as_ref().is_some_and(|s| s.me == call.called);
            if !own && !self.listen.contains(&call.called) {
                return;
            }
            if let Some(s) = &self.session {
                match s.phase {
                    // The ACCEPT was not heard, or a new probe; or the DISC
                    // was not heard.
                    Phase::Called | Phase::Closing(Reason::Overmodulated) if s.tag == frame.tag => {
                    }
                    _ if s.tag == frame.tag || s.peer != call.caller => return,
                    // Both called each other: this one is answered.
                    Phase::Calling => self.session = None,
                    // The peer has lost the session.
                    _ => self.end(End::Disconnected(Reason::LinkFailure), out),
                }
            }
            if self.session.is_none() {
                let s = Session::new(
                    frame.tag,
                    call.called,
                    call.caller,
                    false,
                    now,
                    &self.config,
                );
                self.session = Some(s);
                out.push(Action::Called(call.caller));
            }
        }
        let Some(s) = &mut self.session else {
            self.after_the_end(&frame, out);
            return;
        };
        if s.tag != frame.tag || matches!(s.turn, Turn::Sending { .. }) {
            return;
        }
        let expect = announced(&frame);
        // Not something this station can receive: as if not heard.
        if matches!(&frame.body, SBody::Link(l) if l.follows) && expect.is_none() {
            return;
        }
        s.heard(now, lead_in);
        s.adapt.short(mer_db);
        if let SBody::Ident { .. } = &frame.body {
            // The frame it goes with follows at once.
            if let Turn::Waiting { sent, until } = s.turn {
                let until = until.max(now + 2 * s_ms());
                s.turn = Turn::Waiting { sent, until };
            }
            return;
        }
        let length = expect.as_ref().map_or(0, |e| ms(e.duration_s()));
        s.turn = Turn::Receiving {
            head: frame.body,
            until: now + length + RECEPTION_SLACK_MS,
        };
        match expect {
            Some(e) => out.push(Action::Expect(e)),
            None => self.elements(now, None, out),
        }
    }

    /// A superframe without its S frame. The last one of a burst gives the
    /// turn to this station.
    fn superframe(&mut self, now: Time, sf: Superframe, out: &mut Vec<Action>) {
        let Some(s) = &mut self.session else { return };
        if s.tag != sf.tag || !s.heard_headless(now) {
            return;
        }
        let h = s.headless.get_or_insert_default();
        h.profile = Some(sf.profile);
        h.decoded += sf.codewords.len();
        h.heard += sf.sent;
        h.mer_db = sf.mer_db.or(h.mer_db);
        let object = s.incoming.superframe(sf.object, sf.codewords);
        out.extend(object.map(Action::Deliver));
        if sf.last {
            s.headless_over(sf.index as usize * sf.profile.n_cw() + sf.sent);
            let complete = s.incoming.report().1 == 0;
            s.peer_goes_on = !complete;
            let idle = s.outgoing.is_none() && self.queue.is_empty();
            if complete && idle && !self.disconnect && s.phase == Phase::Up {
                s.turn = Turn::Holding(now + HOST_MS);
            } else {
                self.answer_headless(now, out);
            }
        }
    }

    /// An L frame without its S frame. Nothing tells which one is the last:
    /// the caller answers by its timer, the called station when polled.
    fn stray(&mut self, now: Time, bytes: &[u8], mer_db: f64, out: &mut Vec<Action>) {
        let Some(s) = &mut self.session else { return };
        match LFrame::decode(bytes) {
            Ok(f) if f.tag == s.tag && s.heard_headless(now) => {
                s.adapt.short(mer_db);
                out.extend(s.incoming.stray(f.body).map(Action::Deliver));
                s.peer_goes_on = s.incoming.report().1 != 0;
            }
            _ => {}
        }
    }

    /// Answers elements whose S frame was lost, and with it the report on the
    /// object being sent: that one is only announced again.
    fn answer_headless(&mut self, now: Time, out: &mut Vec<Action>) {
        let s = self.session.as_mut().expect("in a session");
        match (s.phase, &s.outgoing, &s.last_link) {
            (Phase::Up, Some(_), Some(last)) => {
                let mut link = last.clone();
                s.tx_seq = s.tx_seq.wrapping_add(1);
                link.tx_seq = s.tx_seq;
                link.ack_seq = s.rx_seq.unwrap_or(0);
                link.poll = s.caller;
                link.follows = false;
                link.more = !self.queue.is_empty();
                link.report = s.report();
                s.last_link = Some(link.clone());
                s.headless = None;
                let lead_in = s.lead_in;
                self.transmit(now, SBody::Link(link), Elements::None, lead_in, true, out);
            }
            _ => self.answer(now, true, out),
        }
    }

    /// A frame while no session is open: the DISC of the last one again.
    fn after_the_end(&mut self, frame: &SFrame, out: &mut Vec<Action>) {
        if let (SBody::Disc { .. }, Some((tag, me)), false) =
            (&frame.body, self.closed, self.parting)
        {
            if tag == frame.tag {
                self.farewell(tag, me, self.settled_dbfs, out);
            }
        }
    }

    fn farewell(&mut self, tag: u16, from: Callsign, level_dbfs: f32, out: &mut Vec<Action>) {
        self.parting = true;
        out.push(Action::Transmit(Transmission {
            opening_s: 0.0,
            lead_in_s: LEAD_IN_LONG as f64 / 100.0,
            heads: vec![SFrame {
                tag,
                body: SBody::DiscAck { from },
            }],
            elements: Elements::None,
            level_dbfs,
        }));
    }

    /// The transmission of the peer is over; `None` if nothing followed its
    /// head, or nothing was handed over in time.
    fn elements(&mut self, now: Time, got: Option<Received>, out: &mut Vec<Action>) {
        let Some(s) = &mut self.session else { return };
        let Turn::Receiving { head, .. } = &s.turn else {
            return;
        };
        let head = head.clone();
        s.turn = Turn::Free(now);
        s.heard_at = Some(now);
        match head {
            SBody::Connect {
                call,
                attempt,
                round,
                report,
            } => {
                if let Phase::Closing(r) = s.phase {
                    return self.send_disc(now, r, out);
                }
                // The ACCEPT before was not heard.
                if s.accepted && round == s.round && attempt > 0 {
                    s.not_heard();
                }
                s.accepted = true;
                // The report is on the last ACCEPT: it counts once.
                if round > s.round {
                    s.round = round;
                    if s.too_loud(&report) {
                        return self.send_disc(now, Reason::Overmodulated, out);
                    }
                    s.follow(&report);
                }
                s.agree(&call);
                if let Some(Received::Probe(p)) = got {
                    s.adapt.probe(&p);
                }
                self.send_accept(now, out);
            }
            SBody::Accept { call, report } => {
                if s.phase != Phase::Calling || call.called != s.peer {
                    return;
                }
                s.agree(&call);
                if let Some(Received::Probe(p)) = got {
                    s.adapt.probe(&p);
                }
                if s.too_loud(&report) {
                    return self.send_disc(now, Reason::Overmodulated, out);
                }
                s.follow(&report);
                let asked = [report.level_db, s.adapt.wanted().level_db];
                let again = asked.into_iter().any(outside_probe);
                s.weak = again && !asked.into_iter().any(below_probe);
                if again && s.round < PROBE_ROUNDS_MAX {
                    s.round += 1;
                    return self.send_connect(now, out);
                }
                self.come_up(now, out);
            }
            SBody::Link(link) => self.link(now, link, got, out),
            SBody::Disc { reason, .. } => {
                let (tag, me, level) = (s.tag, s.me, s.level_dbfs);
                self.end(End::Disconnected(reason), out);
                self.farewell(tag, me, level, out);
            }
            SBody::DiscAck { .. } => {
                if let Phase::Closing(r) = s.phase {
                    self.end(End::Disconnected(r), out);
                }
            }
            SBody::Ident { .. } => {}
        }
    }

    fn link(&mut self, now: Time, link: Link, got: Option<Received>, out: &mut Vec<Action>) {
        let s = self.session.as_mut().expect("in a session");
        // The host of the called station speaks first.
        let first = s.phase == Phase::Called;
        match s.phase {
            Phase::Calling => return,
            Phase::Called => {
                s.phase = Phase::Up;
                s.adapt.level_changed(s.level_asked);
                s.follow(&link.report);
                out.push(Action::Connected {
                    caller: s.peer,
                    called: s.me,
                });
            }
            Phase::Up | Phase::Closing(_) => {
                let new = s.rx_seq != Some(link.tx_seq);
                // It answers the last transmission: the report is on it.
                let answers = s.last_link.is_some() && link.ack_seq == s.tx_seq;
                if new && answers {
                    s.adapt.level_changed(s.level_asked);
                    s.level_asked = 0.0;
                }
                // Or on its superframes, whose head was lost.
                let (object, need) = (link.report.object, link.report.need);
                let held = need != NEED_UNKNOWN
                    && need & NEED_HELD != 0
                    && s.outgoing
                        .as_ref()
                        .is_some_and(|o| o.is_coded() && o.id() == object);
                if new && (answers || held) {
                    s.follow(&link.report);
                }
                // The S frame of the last transmission was not, or the answer
                // to this one.
                if !new || held && !answers {
                    s.not_heard();
                }
                if new {
                    s.unreported = 0;
                    if let Some(o) = &s.outgoing {
                        if link.report.object == o.id() {
                            let nothing = answers && link.report.need == s.need;
                            s.stalled = if nothing { s.stalled + 1 } else { 0 };
                            s.need = link.report.need;
                        }
                        if s.need == 0 {
                            if o.is_coded() {
                                s.tx_finished.packets += o.k();
                            }
                            out.push(Action::Confirmed(o.len()));
                            s.outgoing = None;
                        } else if s.stalled >= STALLED_MAX {
                            s.outgoing = None;
                            s.phase = Phase::Closing(Reason::LinkFailure);
                            self.queue.clear();
                        }
                    }
                }
            }
        }
        s.rx_seq = Some(link.tx_seq);
        match &link.descriptor {
            Descriptor::Burst { codewords, .. } if !link.follows => {
                s.headless_over(*codewords as usize)
            }
            _ => {}
        }
        s.headless = None;
        out.extend(s.incoming.announced(&link.descriptor).map(Action::Deliver));
        match got {
            Some(Received::Frames(frames)) => {
                for (bytes, mer_db) in frames {
                    s.adapt.short(mer_db);
                    if let Ok(LFrame { tag, body }) = LFrame::decode(&bytes) {
                        if tag == s.tag {
                            s.incoming.frame(body);
                        }
                    }
                }
            }
            Some(Received::Burst { codewords, mer_db }) => {
                if let Some(Expect::Burst(plan)) = expected(s.tag, &link.descriptor) {
                    let sent = plan.n_codewords();
                    s.adapt.burst(plan.profile, mer_db, codewords.len(), sent);
                    for (esi, bytes) in codewords {
                        s.incoming.packet(plan.object_id, esi, bytes);
                    }
                }
            }
            Some(Received::Probe(_)) | None => {}
        }
        out.extend(s.incoming.settle().map(Action::Deliver));

        // Whose turn it is.
        let unfinished = link.descriptor != Descriptor::None && s.incoming.report().1 != 0;
        s.peer_more = link.more;
        s.peer_goes_on = link.more || unfinished;
        let data = link.descriptor != Descriptor::None;
        let idle = s.outgoing.is_none() && self.queue.is_empty();
        let moved = data
            || !idle
            || s.last_link
                .as_ref()
                .is_some_and(|l| l.descriptor != Descriptor::None);
        s.idle_polls = if moved { 0 } else { s.idle_polls + 1 };
        // The caller has to acknowledge data; the rest is up to its timers.
        if data || link.poll && !s.caller {
            let complete = data && s.incoming.report().1 == 0 && !s.peer_goes_on;
            if (complete || first) && idle && !self.disconnect && s.phase == Phase::Up {
                s.turn = Turn::Holding(now + HOST_MS);
            } else {
                self.answer(now, data, out);
            }
        }
    }

    /// Answers the peer; `data`: there are some to acknowledge.
    fn answer(&mut self, now: Time, data: bool, out: &mut Vec<Action>) {
        let s = self.session.as_ref().expect("in a session");
        let idle = s.outgoing.is_none() && self.queue.is_empty();
        match s.phase {
            Phase::Closing(r) => self.send_disc(now, r, out),
            _ if idle && self.disconnect && !data => self.send_disc(now, Reason::Normal, out),
            _ => {
                let poll = s.caller && s.peer_goes_on;
                self.send_link(now, poll, out)
            }
        }
    }
}

/// What follows `frame` in its transmission, `None` if nothing does or if
/// this station cannot receive it.
pub fn announced(frame: &SFrame) -> Option<Expect> {
    match &frame.body {
        SBody::Connect { call, .. } | SBody::Accept { call, .. } => {
            (call.probe_segments > 0).then_some(Expect::Probe)
        }
        SBody::Link(l) if l.follows => expected(frame.tag, &l.descriptor),
        _ => None,
    }
}

/// The elements `d` describes, `None` if this station cannot receive them.
fn expected(tag: u16, d: &Descriptor) -> Option<Expect> {
    match *d {
        Descriptor::None | Descriptor::Inline { .. } => None,
        Descriptor::Texts { frames, .. } | Descriptor::Slices { frames, .. } => {
            (frames > 0).then_some(Expect::Frames(frames as usize))
        }
        Descriptor::Burst {
            object,
            profile,
            codewords,
            first_esi,
            ..
        } => match Carrier::from_code(profile) {
            Some(Carrier::Burst(p)) => {
                let n = codewords as usize;
                let valid = n >= N_MIN
                    && n <= 256 * p.n_cw()
                    && first_esi as u64 + n as u64 <= BASE_ESI_MAX as u64;
                valid.then(|| Expect::Burst(BurstPlan::new(p, tag, object, first_esi, n)))
            }
            _ => None,
        },
    }
}

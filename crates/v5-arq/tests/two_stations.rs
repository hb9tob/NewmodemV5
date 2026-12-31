//! Two stations in virtual time over a lossy path: every object arrives
//! exact and in order, every session ends, and on a path without errors the
//! two never transmit together.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicUsize, Ordering};

use v5_arq::frame::{Callsign, Descriptor, MaxRate, Reason, SBody, SFrame};
use v5_arq::outgoing::Elements;
use v5_arq::station::{
    announced, Action, Config, End, Expect, Input, Progress, Received, Search, Station, Superframe,
    Time, Transmission,
};
use v5_dsp::profile_types::ConstellationType as C;
use v5_phy::connected::BurstPlan;
use v5_phy::pn::Xorshift64Star;
use v5_phy::rx::connected::SuperframeSearch;
use v5_phy::rx::probe::{BandMer, SegmentMer};
use v5_phy::{Profile, ShortKind};

struct Rng(Xorshift64Star);

impl Rng {
    fn new(seed: u64) -> Self {
        let mut g = Xorshift64Star::from_state(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        g.next_u64();
        Rng(g)
    }
    fn unit(&mut self) -> f64 {
        (self.0.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }
    fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.unit()
    }
    fn below(&mut self, n: usize) -> usize {
        (self.unit() * n as f64) as usize
    }
}

/// The path, the same both ways but for the noise.
#[derive(Clone, Copy, Debug)]
struct Path {
    /// PTT to audio at the other end (ms), the start of it not heard (ms).
    delay: Time,
    cut: Time,
    /// End of reception to PTT (ms), both stations.
    reaction: [Time; 2],
    /// End of its own transmission to receiving again (ms), each station.
    recovery: [Time; 2],
    /// PTT to a signal on the air, besides `cut` (ms), each station.
    keying: [Time; 2],
    /// Through a repeater that a shorter transmission (ms) opens for a moment
    /// only.
    opens_after: Time,
    /// Up to this much more is lost ahead of half of the transmissions (ms).
    uneven: f64,
    /// MER of a 2000 Bd profile at the starting level (dB).
    mer_db: [f64; 2],
    /// How much louder than that the audio of each radio is (dB).
    loud: [f64; 2],
    /// Lost whatever the MER: S frame, L frame, codeword, end of a burst.
    lost_s: f64,
    lost_l: f64,
    lost_cw: f64,
    cut_burst: f64,
    /// Station that goes off the air, and when.
    dead: Option<(usize, Time)>,
}

const SIMPLEX: Path = Path {
    delay: 60,
    cut: 190,
    reaction: [350, 420],
    recovery: [0, 0],
    keying: [0, 0],
    opens_after: 0,
    uneven: 0.0,
    mer_db: [22.0, 19.0],
    loud: [0.0, 0.0],
    lost_s: 0.0,
    lost_l: 0.0,
    lost_cw: 0.0,
    cut_burst: 0.0,
    dead: None,
};

/// Fast radios: 30 ms to switch, 120 ms to decode and key.
const FAST: Path = Path {
    delay: 20,
    cut: 30,
    reaction: [120, 150],
    ..SIMPLEX
};

const REPEATER: Path = Path {
    delay: 150,
    cut: 430,
    reaction: [450, 600],
    ..SIMPLEX
};

/// MER (dB) of `sps` at `level` dB over the start: noise, and saturation from
/// 4 dB up; a limiter leaves something to decode.
fn mer(base: f64, sps: usize, level: f64, loud: f64) -> f64 {
    let loss = [(24, 0.0), (20, 0.9), (18, 1.6)];
    let loss = loss.iter().find(|l| l.0 == sps).unwrap().1;
    let r = |db: f64| 10f64.powf(db / 10.0);
    -10.0 * (r(loss - base - level) + r((-26.0 + 3.0 * (level + loud - 4.0)).min(-8.0))).log10()
}

fn needed(p: &Profile) -> f64 {
    match p.constellation {
        C::Qpsk => 6.0,
        C::Psk8 => 9.0,
        C::Apsk16 => 10.5,
        C::Apsk32 => 13.5,
        _ => 16.0,
    }
}

enum Event {
    Input(Input),
    /// The first codewords of a superframe behind a lost head, on the air
    /// since that time: the channel is seen busy if the receiver looks for it.
    Found(Superframe, Time),
    /// An S frame.
    Head(Input),
    /// The PTT goes down.
    Key(Transmission),
    /// The host does something.
    Host(Input),
    /// An L frame behind a lost head, on the air since that time.
    Frame(Input, Time),
    /// That superframe is over.
    Whole(Superframe, Time),
    /// Nothing is received any more, unless something new is.
    Free,
}

struct Air {
    from: usize,
    start: Time,
    end: Time,
    what: String,
}

struct Sim {
    path: Path,
    rng: Rng,
    stations: [Station; 2],
    events: BinaryHeap<Reverse<(Time, u64, usize)>>,
    /// Payload of the events, by number.
    payload: Vec<Option<(usize, Event)>>,
    /// What the peer sent and will be asked for by `Expect`.
    pending: [Option<Transmission>; 2],
    /// Level at the start of the session.
    level0: f32,
    air: Vec<Air>,
    sent: [Vec<Vec<u8>>; 2],
    got: [Vec<Vec<u8>>; 2],
    confirmed: [usize; 2],
    busy_until: [Time; 2],
    /// The repeater closes then; it was opened for good.
    repeater: (Time, bool),
    /// Has decided to transmit: the receiver is off.
    keying: [bool; 2],
    /// The S frame of the next burst is lost.
    lose_head_of_burst: bool,
    /// Hosts disconnect once everything arrived.
    polite: bool,
    connected: [Option<Time>; 2],
    ended: [Option<(Time, End)>; 2],
    now: Time,
    /// What each operator was shown, at each change.
    progress: [Vec<Progress>; 2],
    /// Dialogue of the hosts: (who, bytes, time to prepare it in ms).
    script: std::collections::VecDeque<(usize, usize, Time)>,
}

fn call(who: usize, tag: u16) -> Input {
    let c = calls();
    Input::Connect {
        from: c[who],
        to: c[1 - who],
        tag,
    }
}

fn calls() -> [Callsign; 2] {
    ["HB9TOB".parse().unwrap(), "HB9MM-10".parse().unwrap()]
}

impl Sim {
    fn new(path: Path, seed: u64) -> Self {
        let station = |i: usize| {
            let mut s = Station::new(Config {
                max_rate: MaxRate::Bd2667,
                max_keydown_s: 30,
                opening_s: 0,
                level_dbfs: -8.0,
            });
            assert!(s.handle(0, Input::Listen(vec![calls()[i]])).is_empty());
            s
        };
        Self {
            path,
            rng: Rng::new(seed),
            stations: [station(0), station(1)],
            events: BinaryHeap::new(),
            payload: Vec::new(),
            pending: [None, None],
            level0: -8.0,
            air: Vec::new(),
            sent: [Vec::new(), Vec::new()],
            got: [Vec::new(), Vec::new()],
            confirmed: [0, 0],
            busy_until: [0, 0],
            repeater: (0, false),
            keying: [false, false],
            lose_head_of_burst: false,
            polite: false,
            connected: [None, None],
            ended: [None, None],
            now: 0,
            progress: Default::default(),
            script: Default::default(),
        }
    }

    fn at(&mut self, t: Time, who: usize, e: Event) {
        let n = self.payload.len();
        self.payload.push(Some((who, e)));
        self.events.push(Reverse((t, n as u64, n)));
    }

    fn host(&mut self, t: Time, who: usize, input: Input) {
        self.at(t, who, Event::Host(input));
    }

    fn dead(&self, who: usize, t: Time) -> bool {
        self.path.dead.is_some_and(|(w, at)| w == who && t >= at)
    }

    /// `who` was on the air within the length of an S frame before `t`.
    fn on_air(&self, who: usize, t: Time) -> bool {
        let last = self.air.iter().rev().find(|x| x.from == who);
        self.keying[who] || last.is_some_and(|x| x.end + 250 > t)
    }

    /// `who` was on the air at some time from `start` to now.
    fn on_air_since(&self, who: usize, start: Time) -> bool {
        let last = self.air.iter().rev().find(|x| x.from == who);
        self.keying[who] || last.is_some_and(|x| x.end > start)
    }

    /// Runs until nothing is left to do.
    fn run(&mut self) {
        for _ in 0..1_000_000 {
            let next = self.events.peek().map(|e| e.0 .0);
            let due = (0..2)
                .filter(|&i| !self.dead(i, self.now))
                .filter_map(|i| self.stations[i].deadline().map(|d| (d.max(self.now), i)))
                .min();
            let (who, input) = match (next, due) {
                (None, None) => return,
                (e, Some((d, i))) if e.is_none_or(|e| d < e) => {
                    self.now = d;
                    (i, Input::Tick)
                }
                _ => {
                    let Reverse((t, _, n)) = self.events.pop().unwrap();
                    self.now = t;
                    let (who, e) = self.payload[n].take().unwrap();
                    if self.dead(who, t) {
                        continue;
                    }
                    match e {
                        // Half duplex: deaf while transmitting.
                        Event::Head(_) if self.on_air(who, t) => continue,
                        Event::Head(i) => {
                            // Busy to the end of what the head announces.
                            let Input::Head { bytes, .. } = &i else {
                                unreachable!()
                            };
                            let f = SFrame::decode(bytes).unwrap();
                            if let Some(e) = announced(&f) {
                                let free = t + (e.duration_s() * 1e3) as Time;
                                self.busy_until[who] = free;
                                self.at(free, who, Event::Free);
                                for a in self.stations[who].handle(t, Input::Busy(true)) {
                                    self.act(who, a);
                                }
                            }
                            (who, i)
                        }
                        Event::Input(Input::Elements(_)) if self.on_air(who, t) => continue,
                        Event::Input(i) => (who, i),
                        Event::Found(sf, start) => {
                            if self.on_air_since(who, start)
                                || self.stations[who].search()
                                    != Some(Search::Superframes(sf.tag, sf.profile))
                            {
                                continue;
                            }
                            let len = sf.profile.symbols_to_s(128 + sf.sent * sf.profile.l_cw());
                            let end = start + (len * 1e3) as Time;
                            // Until the next one should have been found.
                            let next = (SuperframeSearch::reach_s(sf.profile) * 1e3) as Time + 300;
                            let free = if sf.last { end + 41 } else { end + next };
                            self.at(end + 40, who, Event::Whole(sf, start));
                            self.busy_until[who] = free;
                            self.at(free, who, Event::Free);
                            (who, Input::Busy(true))
                        }
                        Event::Whole(sf, start) => {
                            if self.on_air_since(who, start) {
                                continue;
                            }
                            (who, Input::Superframe(sf))
                        }
                        Event::Frame(i, start) => {
                            if self.on_air_since(who, start)
                                || self.stations[who].search() != Some(Search::Frames)
                            {
                                continue;
                            }
                            let free = t + 1200;
                            self.busy_until[who] = free;
                            self.at(free, who, Event::Free);
                            for a in self.stations[who].handle(t, Input::Busy(true)) {
                                self.act(who, a);
                            }
                            (who, i)
                        }
                        Event::Free => {
                            if self.busy_until[who] > t {
                                continue;
                            }
                            (who, Input::Busy(false))
                        }
                        Event::Host(i) => {
                            // Winlink hosts have nothing left to say then.
                            if matches!(i, Input::Disconnect) && self.polite && !self.all_got() {
                                self.at(t + 500, who, Event::Host(i));
                                continue;
                            }
                            if let Input::Send(b) = &i {
                                if self.stations[who].peer().is_none() {
                                    continue;
                                }
                                self.sent[who].push(b.clone());
                            }
                            (who, i)
                        }
                        Event::Key(t) => {
                            self.key(who, t);
                            continue;
                        }
                    }
                }
            };
            let actions = self.stations[who].handle(self.now, input);
            self.show(who);
            for a in actions {
                self.act(who, a);
            }
        }
        panic!("the session never ends: {self}");
    }

    fn show(&mut self, who: usize) {
        let p = self.stations[who].progress();
        assert!(p.confirmed <= p.sent && p.sent <= p.to_send, "{p:?}");
        assert!(p.to_receive.is_none_or(|n| p.received <= n), "{p:?}");
        if self.progress[who].last() != Some(&p) {
            self.progress[who].push(p);
        }
    }

    fn act(&mut self, who: usize, a: Action) {
        let now = self.now;
        match a {
            Action::Transmit(t) => {
                let at = now + self.path.reaction[who];
                self.keying[who] = true;
                self.at(at, who, Event::Key(t));
            }
            Action::Expect(e) => self.expect(who, e),
            Action::Deliver(b) => {
                self.got[who].push(b);
                self.say(who);
            }
            Action::Confirmed(n) => self.confirmed[who] += n,
            Action::Called(c) => assert_eq!(c, calls()[1 - who]),
            Action::Missed => {}
            Action::Connected { caller, called } => {
                assert!(calls() == [caller, called] || calls() == [called, caller]);
                assert!(self.connected[who].is_none(), "connected twice");
                self.connected[who] = Some(now);
                self.say(who);
            }
            Action::Ended(e) => {
                assert!(self.ended[who].is_none(), "ended twice: {self}");
                self.ended[who] = Some((now, e));
            }
            Action::OtherVersion(_) => panic!("version"),
        }
    }

    /// The host of `who` says its next line if it is its turn.
    fn say(&mut self, who: usize) {
        if self.script.front().is_none_or(|l| l.0 != who) {
            return;
        }
        let (_, n, wait) = self.script.pop_front().unwrap();
        let bytes = (0..n).map(|_| self.rng.0.next_u64() as u8).collect();
        self.host(self.now + wait, who, Input::Send(bytes));
        if self.script.is_empty() {
            self.host(self.now + wait + 1, who, Input::Disconnect);
        }
    }

    fn key(&mut self, who: usize, t: Transmission) {
        let (now, other) = (self.now, 1 - who);
        self.keying[who] = false;
        let len = (t.duration_s() * 1000.0) as Time;
        assert!(len <= 30_000, "{len} ms on the air");
        let end = now + len;
        let what = describe(&t);
        self.air.push(Air {
            from: who,
            start: now,
            end,
            what,
        });
        self.at(end, who, Event::Input(Input::Sent));
        let p = self.path;
        let a = now + p.delay;
        let last = self.air.iter().rev().find(|x| x.from == other);
        let deaf_until = last.map_or(0, |x| x.end + p.recovery[other]);
        let cut = (p.cut + p.keying[who]).max(deaf_until.saturating_sub(a));
        let mut cut = cut + self.through_repeater(now, end);
        if p.uneven > 0.0 && self.rng.chance(0.5) {
            cut += self.rng.range(0.6 * p.uneven, p.uneven) as Time;
        }
        let opening = (t.opening_s * 1000.0) as Time;
        let mut heard = false;
        let burst = matches!(t.elements, Elements::Burst { .. });
        let lost = burst && std::mem::take(&mut self.lose_head_of_burst);
        // S frames, in order.
        let s = ShortKind::S.duration_s() * 1000.0;
        let lead = (t.lead_in_s * 1000.0) as Time;
        for (i, h) in t.heads.iter().enumerate() {
            let done = a + opening + lead + (s * (i + 1) as f64) as Time + 40;
            if lost || cut > opening + lead + 20 || self.rng.chance(p.lost_s) {
                continue;
            }
            heard = i + 1 == t.heads.len();
            let input = Input::Head {
                bytes: h.encode(),
                mer_db: self.mer_of(who, 24, t.level_dbfs) + 1.0,
                lead_in: (i == 0)
                    .then_some(((opening + lead).saturating_sub(cut).min(lead) / 10) as u8),
            };
            // Lost if the other one transmits meanwhile: seen when it is
            // over, the event is then dropped.
            self.at(done, other, Event::Head(input));
        }
        if let (false, Elements::Burst { plan, packets }) = (heard, &t.elements) {
            let start = end - (plan.duration_s() * 1e3) as Time + p.delay;
            self.headless(who, start, plan, packets, t.level_dbfs);
        }
        if let (false, Elements::Frames(f)) = (heard, &t.elements) {
            let l = ShortKind::L.duration_s() * 1000.0;
            let mer_db = self.mer_of(who, 24, t.level_dbfs);
            for (i, frame) in f.iter().enumerate() {
                if self.rng.chance(p.lost_l) {
                    continue;
                }
                let start = end + p.delay - (l * (f.len() - i) as f64) as Time;
                if start < deaf_until {
                    continue;
                }
                let bytes = frame.encode();
                let e = Event::Frame(Input::Frame { bytes, mer_db }, start);
                self.at(start + l as Time + 60, other, e);
            }
        }
        self.pending[other] = Some(t);
    }

    /// What the repeater swallows of a transmission (ms).
    fn through_repeater(&mut self, start: Time, end: Time) -> Time {
        let after = self.path.opens_after;
        if after == 0 {
            return 0;
        }
        let closed = start > self.repeater.0;
        let open = !closed && self.repeater.1 || end - start >= after;
        self.repeater = (end + if open { 8000 } else { 200 }, open);
        if closed {
            700
        } else {
            0
        }
    }

    /// The superframes of a burst whose S frame was lost.
    fn headless(
        &mut self,
        from: usize,
        start: Time,
        plan: &BurstPlan,
        packets: &[Vec<u8>],
        level_dbfs: f32,
    ) {
        let p = plan.profile;
        let mer = self.mer_of(from, p.sps, level_dbfs);
        let ok = 1.0 / (1.0 + (-4.0 * (mer - needed(p))).exp());
        // Cut off somewhere, as an announced burst may be.
        let kept = if self.rng.chance(self.path.cut_burst) {
            self.rng.below(plan.sizes.len())
        } else {
            plan.sizes.len()
        };
        let reach = (SuperframeSearch::reach_s(p) * 1e3) as Time + 200;
        let mut packets = (plan.first_esi..).zip(packets.iter().cloned());
        for (i, sf) in plan.superframes().iter().enumerate().take(kept) {
            let sent = plan.sizes[i];
            let codewords: Vec<_> = packets.by_ref().take(sent).collect();
            // The CTRL is far stronger than the codewords.
            if mer < needed(p) - 6.0 || self.rng.chance(self.path.lost_s) {
                continue;
            }
            let start = start + (p.symbols_to_s(sf.start) * 1e3) as Time;
            let sf = Superframe {
                tag: plan.tag,
                profile: p,
                object: plan.object_id,
                index: i as u8,
                last: i + 1 == plan.sizes.len(),
                sent,
                codewords: codewords
                    .into_iter()
                    .filter(|_| self.rng.chance(ok) && !self.rng.chance(self.path.lost_cw))
                    .collect(),
                mer_db: Some(mer),
            };
            self.at(start + reach, 1 - from, Event::Found(sf, start));
        }
    }

    fn mer_of(&mut self, from: usize, sps: usize, level_dbfs: f32) -> f64 {
        let level = (level_dbfs - self.level0) as f64;
        mer(self.path.mer_db[from], sps, level, self.path.loud[from]) + self.rng.range(-0.4, 0.4)
    }

    /// The station asked for the elements behind the head it just got.
    fn expect(&mut self, who: usize, e: Expect) {
        let from = 1 - who;
        let t = self.pending[who].take().expect("a transmission");
        let sent = self.air.iter().rev().find(|a| a.from == from).unwrap();
        let done = sent.end + self.path.delay + 60;
        let p = self.path;
        let got = match (&t.elements, e) {
            (Elements::Probe, Expect::Probe) => Received::Probe(
                [-9.0f32, -6.0, -3.0, 0.0, 3.0]
                    .map(|level_db| SegmentMer {
                        level_db,
                        bands: [24, 20, 18]
                            .map(|sps| BandMer {
                                sps,
                                mer_db: self.mer_of(from, sps, (t.level_dbfs + level_db).min(0.0)),
                            })
                            .to_vec(),
                    })
                    .to_vec(),
            ),
            (Elements::Frames(f), Expect::Frames(n)) => {
                assert_eq!(f.len(), n);
                let mer = self.mer_of(from, 24, t.level_dbfs);
                Received::Frames(
                    f.iter()
                        .filter(|_| !self.rng.chance(p.lost_l))
                        .map(|f| (f.encode(), mer))
                        .collect(),
                )
            }
            (Elements::Burst { plan, packets }, Expect::Burst(q)) => {
                assert_eq!(*plan, q);
                let mer = self.mer_of(from, plan.profile.sps, t.level_dbfs);
                let ok = 1.0 / (1.0 + (-4.0 * (mer - needed(plan.profile))).exp());
                let kept = if self.rng.chance(p.cut_burst) {
                    self.rng.below(packets.len())
                } else {
                    packets.len()
                };
                Received::Burst {
                    codewords: (plan.first_esi..)
                        .zip(packets.iter().cloned())
                        .take(kept)
                        .filter(|_| self.rng.chance(ok) && !self.rng.chance(p.lost_cw))
                        .collect(),
                    mer_db: (kept > 0).then_some(mer),
                }
            }
            (sent, e) => panic!("{e:?} expected, {sent:?} sent"),
        };
        self.at(done, who, Event::Input(Input::Elements(got)));
    }

    /// Times both were on the air together: how long after the first station
    /// the second one keyed (ms).
    fn together(&self) -> Vec<Time> {
        let mut out = Vec::new();
        for a in self.air.iter().filter(|a| a.from == 0) {
            for b in self.air.iter().filter(|b| b.from == 1) {
                if a.start < b.end && b.start < a.end {
                    out.push(a.start.abs_diff(b.start));
                }
            }
        }
        out
    }

    fn all_got(&self) -> bool {
        let up = self.stations.iter().all(|s| s.peer().is_some());
        let size = |v: &Vec<Vec<u8>>| v.iter().map(Vec::len).sum::<usize>();
        !up || (0..2).all(|i| size(&self.sent[i]) == size(&self.got[1 - i]))
    }

    /// The stream that arrived is the start of the one sent.
    fn check_exact(&self) {
        for i in 0..2 {
            let (sent, got) = (self.sent[i].concat(), self.got[1 - i].concat());
            assert!(sent.starts_with(&got), "bytes differ: {self}");
        }
    }

    fn check_complete(&self) {
        self.check_exact();
        for i in 0..2 {
            let sent: usize = self.sent[i].iter().map(Vec::len).sum();
            let got: usize = self.got[1 - i].iter().map(Vec::len).sum();
            assert_eq!((got, self.confirmed[i]), (sent, sent), "{self}");
        }
    }
}

fn describe(t: &Transmission) -> String {
    let heads: Vec<String> = t.heads.iter().map(name).collect();
    let el = match &t.elements {
        Elements::None => String::new(),
        Elements::Probe => " + probe".into(),
        Elements::Frames(f) => format!(" + {} L", f.len()),
        Elements::Burst { plan, .. } => {
            format!(" + {} x {}", plan.n_codewords(), plan.profile.name)
        }
    };
    format!("{:.2} s lead-in, {}{el}", t.lead_in_s, heads.join(", "))
}

fn name(f: &SFrame) -> String {
    match &f.body {
        SBody::Link(l) => format!(
            "LINK {} ack {}{}{} {} need {} {}",
            l.tx_seq,
            l.ack_seq,
            if l.poll { " POLL" } else { "" },
            if l.more { " MORE" } else { "" },
            match &l.descriptor {
                Descriptor::None => "-".into(),
                d => format!("object {}", d.object().unwrap()),
            },
            l.report.need,
            l.report.object,
        ),
        SBody::Connect { attempt, .. } => format!("CONNECT {attempt}"),
        SBody::Accept { .. } => "ACCEPT".into(),
        SBody::Disc { reason, .. } => format!("DISC {reason:?}"),
        SBody::DiscAck { .. } => "DISC_ACK".into(),
        SBody::Ident { .. } => "IDENT".into(),
    }
}

impl std::fmt::Display for Sim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "{:?}", self.path)?;
        for a in self.air.iter().take(80) {
            let (s, e) = (a.start as f64 / 1e3, a.end as f64 / 1e3);
            writeln!(f, "{s:8.2} {e:8.2}  {}  {}", ["A", "  B"][a.from], a.what)?;
        }
        writeln!(f, "ended {:?}", self.ended)
    }
}

fn object(rng: &mut Rng) -> Vec<u8> {
    let sizes = [3, 9, 18, 60, 150, 900, 2100, 5000, 20_000, 70_000];
    let k = rng.below(sizes.len() * 2).min(rng.below(sizes.len()));
    let n = (sizes[k] as f64 * rng.range(0.7, 1.0)).ceil() as usize;
    (0..n).map(|_| rng.0.next_u64() as u8).collect()
}

/// A session: both sides send at random times, one of them ends it.
fn session(path: Path, seed: u64) -> Sim {
    let mut sim = Sim::new(path, seed);
    sim.polite = true;
    let mut rng = Rng::new(seed ^ 0xABCD);
    let tag = 1 + rng.below(65_535) as u16;
    sim.host(rng.below(3000) as Time, 0, call(0, tag));
    let objects = 1 + rng.below(8);
    for _ in 0..objects {
        let t = rng.range(0.0, 70_000.0) as Time;
        let who = rng.below(2);
        let bytes = object(&mut rng);
        // Both ends have a session by then, if there is one at all.
        sim.host(12_000 + t, who, Input::Send(bytes));
    }
    // As Winlink hosts do: once both have nothing left to say. Else the
    // caller ends the session after a while.
    if rng.chance(0.5) {
        sim.host(95_000, rng.below(2), Input::Disconnect);
    }
    sim.run();
    sim
}

/// `f` on every seed, on all cores.
fn every_seed(n: u64, f: impl Fn(u64) + Sync) {
    let jobs = std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) as u64;
    std::thread::scope(|s| {
        for j in 0..jobs {
            let f = &f;
            s.spawn(move || (j..n).step_by(jobs as usize).for_each(f));
        }
    });
}

fn normal(s: &Sim) -> bool {
    let normal = End::Disconnected(Reason::Normal);
    s.ended.iter().all(|e| e.is_some_and(|e| e.1 == normal))
}

/// Hosts that talk at any time.
#[test]
fn without_errors_never_together_and_all_delivered() {
    every_seed(500, |seed| {
        for path in [FAST, SIMPLEX, REPEATER] {
            let s = session(path, seed);
            s.check_complete();
            assert!(normal(&s), "{s}");
            assert!(s.together().is_empty(), "{s}");
        }
    });
}

#[test]
fn with_losses_exact_and_always_ended() {
    let normally = AtomicUsize::new(0);
    every_seed(1000, |seed| {
        let mut r = Rng::new(seed + 77);
        let path = Path {
            lost_s: r.range(0.0, 0.35),
            lost_l: r.range(0.0, 0.4),
            lost_cw: r.range(0.0, 0.4),
            cut_burst: r.range(0.0, 0.4),
            mer_db: [r.range(2.0, 26.0), r.range(2.0, 26.0)],
            cut: r.range(0.0, 450.0) as Time,
            delay: r.range(20.0, 400.0) as Time,
            reaction: [r.range(80.0, 900.0) as Time, r.range(80.0, 900.0) as Time],
            ..if r.chance(0.5) { SIMPLEX } else { REPEATER }
        };
        let s = session(path, seed);
        s.check_exact();
        assert!(s.ended[0].is_some(), "{s}");
        assert_eq!(s.connected[1].is_some(), s.ended[1].is_some(), "{s}");
        normally.fetch_add(usize::from(normal(&s)), Ordering::Relaxed);
    });
    let n = normally.into_inner();
    println!("{n} of 1000 sessions ended normally");
    assert!(n >= 930, "{n}");
}

/// Either station goes off the air at any time: the other one gives up, and
/// within a bounded time.
#[test]
fn a_station_that_vanishes_ends_the_session() {
    every_seed(400, |seed| {
        let gone = seed as usize % 2;
        let at = 1000 + seed * 1100;
        let path = Path {
            dead: Some((gone, at)),
            ..SIMPLEX
        };
        let s = session(path, seed);
        s.check_exact();
        let left = 1 - gone;
        match s.ended[left] {
            // The session was over, or never up for the called station.
            None => assert!(left == 1 && s.connected[1].is_none(), "{s}"),
            Some((t, _)) => assert!(t < at + 100_000, "{t}: {s}"),
        }
    });
}

/// A radio whose audio is set too high: the level comes down before any data.
/// The next session, maybe over another path, starts at the setting again.
#[test]
fn a_loud_station_is_turned_down() {
    every_seed(300, |seed| {
        let mut r = Rng::new(seed + 5);
        let loud = r.range(8.0, 16.0);
        let both = r.chance(0.3);
        let who = r.below(2);
        let mut path = Path {
            mer_db: [40.0, 40.0],
            lost_s: if seed % 2 == 0 { 0.0 } else { 0.2 },
            ..SIMPLEX
        };
        path.loud[who] = loud;
        if both {
            path.loud = [loud, loud];
        }
        let mut s = session(path, seed);
        if s.connected[0].is_none() {
            assert!(path.lost_s > 0.0, "{s}");
            return;
        }
        s.check_exact();
        for i in 0..2 {
            let level = s.stations[i].level_dbfs() as f64;
            assert!((-25.0..=0.0).contains(&level));
            // 19 dB are left 6.3 dB over the start for a radio that is not
            // loud.
            if path.loud[i] > 0.0 && path.lost_s == 0.0 {
                assert!(level < -8.0 + 7.0 - path.loud[i], "{level}: {s}");
            }
        }
        if path.lost_s == 0.0 {
            s.check_complete();
            let calls = |s: &Sim| {
                let c = s.air.iter().filter(|a| a.what.contains(", CONNECT"));
                c.count()
            };
            let before = calls(&s);
            assert!((1..=3).contains(&before), "{s}");
            for t in &s.stations {
                assert_eq!(t.status().level_dbfs, -8.0, "{s}");
            }
            (s.connected, s.ended) = ([None, None], [None, None]);
            s.host(s.now + 5000, 0, call(0, 4242));
            s.host(s.now + 30_000, 0, Input::Disconnect);
            s.run();
            assert!((1..=3).contains(&(calls(&s) - before)), "{s}");
            for i in (0..2).filter(|&i| path.loud[i] > 0.0) {
                let level = s.stations[i].level_dbfs() as f64;
                assert!(level < -8.0 + 7.0 - path.loud[i], "{level}: {s}");
            }
        }
    });
}

/// A radio whose audio is set too low, the caller's or the other one's: the
/// level goes up before any data, by more than one probe covers, and no
/// higher than needed.
#[test]
fn a_weak_station_is_turned_up() {
    every_seed(200, |seed| {
        let who = seed as usize % 2;
        let mut path = Path {
            mer_db: [40.0, 40.0],
            loud: [-30.0, -30.0],
            ..SIMPLEX
        };
        path.mer_db[who] = 14.0;
        let s = session(path, seed);
        s.check_complete();
        assert_eq!(s.stations[1 - who].level_dbfs(), -8.0, "{s}");
        let level = s.stations[who].level_dbfs();
        assert!((-2.0..=0.0).contains(&level), "{level}: {s}");
        let calls = s.air.iter().filter(|a| a.what.contains(", CONNECT"));
        assert!((2..=3).contains(&calls.count()), "{s}");
    });
}

/// Too loud even at the lowest level: no session, and both operators know
/// whose radio it is.
#[test]
fn a_station_too_loud_at_the_lowest_level() {
    every_seed(200, |seed| {
        let who = seed as usize % 2;
        let mut path = Path {
            mer_db: [40.0, 40.0],
            lost_s: if seed < 100 { 0.0 } else { 0.2 },
            ..SIMPLEX
        };
        path.loud[who] = 45.0;
        let s = session(path, seed);
        assert!(s.connected == [None, None], "{s}");
        if path.lost_s == 0.0 {
            let end = s.ended.map(|e| e.map(|e| e.1));
            let peer = Some(End::Disconnected(Reason::Overmodulated));
            assert_eq!((end[who], end[1 - who]), (Some(End::TooLoud), peer), "{s}");
            assert_eq!(s.stations[who].level_dbfs(), -8.0);
        }
    });
}

#[test]
fn nobody_answers() {
    let path = Path {
        dead: Some((1, 0)),
        ..SIMPLEX
    };
    let s = session(path, 1);
    assert_eq!(s.ended[0].map(|e| e.1), Some(End::NoAnswer));
    assert_eq!(s.air.len(), 5, "{s}");
}

#[test]
fn abort_by_either_station() {
    every_seed(100, |seed| {
        let mut sim = Sim::new(SIMPLEX, seed);
        let who = seed as usize % 2;
        sim.host(0, 0, call(0, 9));
        sim.host(12_000, 0, Input::Send(vec![1; 30_000]));
        sim.host(12_000, 1, Input::Send(vec![2; 30_000]));
        let at = 12_500 + seed * 400;
        sim.host(at, who, Input::Abort);
        sim.run();
        sim.check_exact();
        let abort = End::Disconnected(Reason::Abort);
        assert!(sim.ended.iter().all(|e| e.unwrap().1 == abort), "{sim}");
        assert!(sim.together().is_empty(), "{sim}");
    });
}

/// Both call each other, at any distance: one of the calls is answered.
#[test]
fn crossed_calls() {
    let up = AtomicUsize::new(0);
    every_seed(1000, |seed| {
        let mut r = Rng::new(seed);
        let mut sim = Sim::new([FAST, SIMPLEX, REPEATER][seed as usize % 3], seed);
        sim.host(0, 0, call(0, 1 + r.below(65_535) as u16));
        let later = r.below(3000) as Time;
        sim.host(later, 1, call(1, 1 + r.below(65_535) as u16));
        sim.host(35_000, 0, Input::Send(vec![1; 500]));
        sim.host(35_000, 1, Input::Send(vec![2; 500]));
        sim.host(48_000, 0, Input::Disconnect);
        sim.run();
        sim.check_exact();
        if normal(&sim) {
            sim.check_complete();
            up.fetch_add(1, Ordering::Relaxed);
        }
    });
    let n = up.into_inner();
    println!("{n} of 1000 crossed calls came up");
    assert!(n >= 950, "{n}");
}

/// A callsign goes out at least every 5 minutes and a transmission.
#[test]
fn stations_identify_themselves() {
    let mut sim = Sim::new(SIMPLEX, 6);
    sim.host(0, 0, call(0, 9));
    for i in 1..30 {
        sim.host(i * 50_000, i as usize % 2, Input::Send(vec![1; 9]));
    }
    sim.host(1_500_000, 0, Input::Disconnect);
    sim.run();
    assert!(normal(&sim), "{sim}");
    for who in 0..2 {
        let own: Vec<Time> = sim
            .air
            .iter()
            .filter(|a| a.from == who && !a.what.contains("in, LINK"))
            .map(|a| a.start)
            .collect();
        assert!(own.len() > 4, "{own:?}");
        assert!(own.windows(2).all(|w| w[1] - w[0] < 330_000), "{own:?}");
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    /// Gateway whose answers take up to this many ms.
    Gateway(f64),
    /// Two stations, messages both ways; an operator answers within so many
    /// ms.
    P2p(f64),
}

fn b2f(path: Path, seed: u64, kind: Kind) -> Sim {
    let mut sim = Sim::new(path, seed);
    let mut r = Rng::new(seed ^ 0x5555);
    let quick = |r: &mut Rng| r.range(20.0, 400.0) as Time;
    let size = |r: &mut Rng| (500.0 * 60f64.powf(r.unit())) as usize;
    let (slow, back) = match kind {
        Kind::Gateway(m) => (m, r.chance(0.5)),
        Kind::P2p(m) => (m, r.chance(0.7)),
    };
    let late = |r: &mut Rng| r.range(20f64.min(slow), slow) as Time;
    let mut l = vec![
        (1, 60, quick(&mut r)),
        (0, 150, quick(&mut r)),
        (1, 9, late(&mut r)),
    ];
    l.push((0, size(&mut r), quick(&mut r)));
    if back {
        l.push((1, 70, late(&mut r)));
        // In P2P the operator of the caller may choose too.
        let w = if matches!(kind, Kind::P2p(_)) {
            late(&mut r)
        } else {
            quick(&mut r)
        };
        l.push((0, 9, w));
        l.push((1, size(&mut r), quick(&mut r)));
        l.push((0, 3, quick(&mut r)));
        l.push((1, 3, quick(&mut r)));
    } else {
        l.push((1, 3, late(&mut r)));
        l.push((0, 3, quick(&mut r)));
    }
    sim.script = l.into();
    sim.host(
        100,
        0,
        Input::Connect {
            from: calls()[0],
            to: calls()[1],
            tag: 1 + seed as u16,
        },
    );
    sim.run();
    sim
}

/// Dialogues of Winlink hosts, gateway or two stations, quick or slow.
#[test]
fn winlink_dialogues() {
    let kinds = [
        Kind::Gateway(3e3),
        Kind::Gateway(4e4),
        Kind::P2p(400.0),
        Kind::P2p(4e4),
    ];
    for kind in kinds {
        for path in [FAST, SIMPLEX, REPEATER] {
            let total = AtomicUsize::new(0);
            every_seed(200, |seed| {
                let s = b2f(path, seed, kind);
                s.check_complete();
                assert!(normal(&s) && s.script.is_empty(), "{s}");
                assert!(s.together().is_empty(), "{s}");
                let t = s.ended[0].unwrap().0 as usize;
                total.fetch_add(t, Ordering::Relaxed);
            });
            let mean = total.into_inner() as f64 / 200e3;
            println!("{kind:?}, delay {} ms: {mean:.1} s", path.delay);
        }
    }
}

/// (message bytes, session in INSANE++ on the simplex path) of
/// `study/session_time.py` (s).
const MODEL: [(usize, f64); 4] = [(1000, 15.5), (5000, 18.6), (30_000, 38.3), (100_000, 98.4)];

/// Session of `study/session_time.py`: one message of `size` bytes, hosts
/// that answer at once, the path of its simplex table.
#[test]
fn length_of_a_session() {
    for (size, model) in MODEL {
        let path = Path {
            delay: 0,
            cut: 200,
            reaction: [460, 460],
            mer_db: [40.0, 40.0],
            ..SIMPLEX
        };
        let mut sim = Sim::new(path, 1);
        sim.script = [(1, 60), (0, 150), (1, 9), (0, size), (1, 3), (0, 3)]
            .map(|(who, n)| (who, n, 0))
            .into();
        sim.host(0, 0, call(0, 9));
        sim.run();
        sim.check_complete();
        let t = sim.ended[0].unwrap().0 as f64 / 1e3;
        println!("{size} bytes: {t:.1} s, model {model:.1} s");
        // The model has no long lead-ins at the start.
        assert!((t - model).abs() < 5.5, "{sim}");
    }
}

/// A station answers under the callsigns it was given, and only then.
#[test]
fn listening() {
    let c = calls();
    let answers = |listen: Vec<Callsign>| {
        let mut sim = Sim::new(SIMPLEX, 3);
        sim.host(0, 1, Input::Listen(listen));
        sim.host(10, 0, call(0, 9));
        sim.host(20_000, 0, Input::Disconnect);
        sim.run();
        sim.connected[1].is_some()
    };
    assert!(answers(vec![c[0], c[1]]));
    assert!(!answers(vec![]));
    assert!(!answers(vec![c[0]]));
}

/// Hosts that say nothing more: the caller ends the session.
#[test]
fn an_idle_session_ends() {
    let mut sim = Sim::new(FAST, 6);
    sim.host(0, 0, call(0, 9));
    sim.host(50_000, 1, Input::Send(vec![1; 9]));
    sim.run();
    sim.check_complete();
    assert!(normal(&sim), "{sim}");
    let t = sim.ended[0].unwrap().0 - 50_000;
    println!("ended {t} ms after the last data");
    assert!((85_000..110_000).contains(&t), "{sim}");
}

/// The S frame of a long burst is lost: the other station lets the burst go
/// on and nothing of it is sent again.
#[test]
fn a_burst_whose_head_is_lost() {
    for from in 0..2 {
        for seed in 0..20 {
            let mut sim = Sim::new(FAST, seed);
            sim.lose_head_of_burst = true;
            sim.host(0, 0, call(0, 9));
            sim.host(12_000, from, Input::Send(vec![1; 30_000]));
            // An object of the other one under way at the same time.
            if seed % 2 == 0 {
                sim.host(12_100, 1 - from, Input::Send(vec![2; 9000]));
            }
            sim.host(80_000, 0, Input::Disconnect);
            sim.run();
            sim.check_complete();
            assert!(normal(&sim), "{sim}");
            assert!(sim.together().is_empty(), "{sim}");
            assert!(!sim.lose_head_of_burst);
            let bursts = sim.air.iter().filter(|a| a.what.contains(" x ")).count();
            assert_eq!(bursts, 1 + usize::from(seed % 2 == 0), "{sim}");
        }
    }
}

/// Two objects one way, then one back: what the operators are shown.
#[test]
fn progress_of_a_transfer() {
    let (first, second, back) = (65_535usize.div_ceil(216), 160, 30_000usize.div_ceil(216));
    let mut sim = Sim::new(SIMPLEX, 4);
    sim.host(0, 0, call(0, 9));
    sim.host(12_000, 0, Input::Send(vec![1; 65_535 + 34_465]));
    sim.host(105_000, 1, Input::Send(vec![2; 30_000]));
    sim.host(150_000, 0, Input::Disconnect);
    sim.run();
    sim.check_complete();
    let [a, b] = &sim.progress;
    let all = first + second;
    // Everything is counted from the start, and each packet once.
    assert!(a.iter().any(|p| p.confirmed == 0 && p.to_send == all));
    assert!(a.iter().any(|p| p.confirmed == 0 && p.sent > 0));
    assert!(a.iter().any(|p| p.confirmed == all && p.to_send == all));
    // The peer learns of the objects one after the other.
    let received = |received, k, more| {
        b.iter()
            .any(|p| (p.received, p.to_receive, p.more) == (received, Some(k), more))
    };
    assert!(received(0, first, true), "{b:?}");
    assert!(received(first, all, false), "{b:?}");
    assert!(received(all, all, false), "{b:?}");
    // The next transfer counts from 0.
    assert!(b.iter().any(|p| p.confirmed == back && p.to_send == back));
    assert!(a
        .iter()
        .any(|p| p.received == back && p.to_receive == Some(back)));
    // Nothing is left on the display after the session.
    assert_eq!(a.last(), Some(&Progress::default()));
    assert_eq!(b.last(), Some(&Progress::default()));
}

/// A radio slow to receive again after its own transmissions, as seen on the
/// first two radios (2026-12-26): the lead-in is measured on the answers, and
/// hardly anything has to be repeated.
#[test]
fn a_radio_slow_to_receive_again() {
    every_seed(300, |seed| {
        let mut r = Rng::new(seed + 9);
        let who = seed as usize % 2;
        let mut path = Path {
            cut: 40,
            reaction: [30, 30],
            ..FAST
        };
        path.recovery[who] = r.range(150.0, 550.0) as Time;
        if r.chance(0.3) {
            path.recovery[1 - who] = r.range(0.0, 550.0) as Time;
        }
        let s = session(path, seed);
        s.check_complete();
        assert!(normal(&s), "{s}");
        // Sent again: the same station, the same tx_seq.
        let number = |a: &Air| {
            let seq = a.what.split("LINK ").nth(1)?.split(' ').next()?;
            Some((a.from, seq.to_string()))
        };
        let links: Vec<_> = s.air.iter().filter_map(number).collect();
        let again = links
            .iter()
            .enumerate()
            .filter(|(i, l)| links[..*i].iter().rev().take(4).any(|m| m == *l));
        assert!(again.count() <= 3, "{s}");
    });
}

/// A radio slow to transmit, at one end only: that station takes the longer
/// lead-in, the other one keeps a short one.
#[test]
fn a_radio_slow_to_transmit() {
    every_seed(200, |seed| {
        let who = seed as usize % 2;
        let mut path = Path {
            cut: 40,
            reaction: [30, 30],
            mer_db: [40.0, 40.0],
            ..FAST
        };
        path.keying[who] = Rng::new(seed + 3).range(150.0, 450.0) as Time;
        let mut s = Sim::new(path, seed);
        s.script = [(1, 60), (0, 150), (1, 9), (0, 5000), (1, 900), (0, 3)]
            .map(|(who, n)| (who, n, 0))
            .into();
        s.host(0, 0, call(0, 9));
        s.run();
        s.check_complete();
        assert!(normal(&s), "{s}");
        // The last one in the session, before the end of it.
        let lead_in = |i: usize| -> f64 {
            let mut links = s.air.iter().filter(|a| a.from == i);
            let last = links.rfind(|a| a.what.contains("LINK")).unwrap();
            last.what.split(' ').next().unwrap().parse().unwrap()
        };
        let needed = (40 + path.keying[who]) as f64 / 1e3;
        assert!((needed + 0.1..needed + 0.2).contains(&lead_in(who)), "{s}");
        assert!(lead_in(1 - who) < 0.25, "{s}");
    });
}

/// Short frames pass and nothing else: the session does not go on for ever.
#[test]
fn a_transfer_that_does_not_advance_ends() {
    let path = Path {
        lost_l: 1.0,
        ..FAST
    };
    let mut s = Sim::new(path, 2);
    s.host(0, 0, call(0, 9));
    s.host(12_000, 0, Input::Send(vec![1; 60]));
    s.run();
    let failed = End::Disconnected(Reason::LinkFailure);
    assert!(
        s.ended.iter().all(|e| e.is_some_and(|e| e.1 == failed)),
        "{s}"
    );
    assert!(s.ended[0].unwrap().0 < 60_000, "{s}");
}

/// A repeater that only a transmission of 6 s opens for good, as La Praz
/// (2026-12-26): the caller opens it, and hardly anything is repeated. Without
/// the setting the longer lead-in gets the session through.
#[test]
fn a_repeater_to_open() {
    let mut time = [0; 2];
    for (i, opening_s) in [0, 6].into_iter().enumerate() {
        let mut openings = 0;
        for seed in 0..100 {
            let path = Path {
                delay: 100,
                cut: 40,
                reaction: [30, 200],
                opens_after: 6000,
                ..FAST
            };
            let mut s = Sim::new(path, seed);
            for (who, st) in s.stations.iter_mut().enumerate() {
                *st = Station::new(Config {
                    max_rate: MaxRate::Bd2667,
                    max_keydown_s: 30,
                    level_dbfs: -8.0,
                    opening_s,
                });
                st.handle(0, Input::Listen(vec![calls()[who]]));
            }
            s.script = [(1, 60), (0, 150), (1, 9), (0, 5000), (1, 900), (0, 3)]
                .map(|(who, n)| (who, n, 0))
                .into();
            s.host(0, 0, call(0, seed as u16 + 1));
            s.run();
            s.check_complete();
            assert!(normal(&s), "{s}");
            time[i] += s.ended[0].unwrap().0;
            if opening_s > 0 {
                let count = |what| s.air.iter().filter(|a| a.what.contains(what)).count();
                // Each one answered at once.
                assert_eq!(count("CONNECT"), count("ACCEPT"), "{s}");
                assert!(count("CONNECT") <= 2, "{s}");
                assert!(s.air[0].end - s.air[0].start >= 6900, "{s}");
                let polls = s.air.iter().filter(|a| a.what.contains("POLL"));
                assert!(polls.count() <= 4, "{s}");
                openings += s.air.iter().filter(|a| a.end - a.start == 7000).count();
            }
        }
        println!(
            "opening {opening_s} s: {} ms on average, {openings}",
            time[i] / 100
        );
    }
}

/// Nothing lost ahead of one transmission, half a second ahead of the next, as
/// through La Praz (2026-12-26): one good measurement does not shorten the
/// lead-in.
#[test]
fn a_path_that_loses_unevenly() {
    let (mut time, mut polls) = (0, 0);
    for seed in 0..200 {
        let path = Path {
            delay: 100,
            cut: 40,
            reaction: [30, 200],
            uneven: 550.0,
            ..FAST
        };
        let mut s = Sim::new(path, seed);
        s.script = [(1, 60), (0, 150), (1, 9), (0, 5000), (1, 900), (0, 3)]
            .map(|(who, n)| (who, n, 0))
            .into();
        s.host(0, 0, call(0, seed as u16 + 1));
        s.run();
        s.check_complete();
        assert!(normal(&s), "{s}");
        time += s.ended[0].unwrap().0;
        polls += s.air.iter().filter(|a| a.what.contains("POLL")).count();
    }
    println!(
        "uneven: {} ms on average, {} polls in 200",
        time / 200,
        polls
    );
    // One is the first LINK of the caller.
    assert!(polls <= 200 * 5 / 2, "{polls}");
}

/// Up to 0.75 s lost ahead of half of the transmissions, as in the longest
/// sessions through La Praz (2026-12-26): once 0.6 s of lead-in proved too
/// short, it stays longer.
#[test]
fn a_path_that_needs_a_longer_lead_in() {
    let (mut time, mut again) = (0, 0);
    for seed in 0..200 {
        let path = Path {
            delay: 100,
            cut: 40,
            reaction: [30, 200],
            uneven: 750.0,
            ..FAST
        };
        let mut s = Sim::new(path, seed);
        s.script = [(1, 60), (0, 150), (1, 9), (0, 60_000), (1, 60_000), (0, 3)]
            .map(|(who, n)| (who, n, 0))
            .into();
        s.host(0, 0, call(0, seed as u16 + 1));
        s.run();
        s.check_complete();
        assert!(normal(&s), "{s}");
        time += s.ended[0].unwrap().0;
        again += s.air.iter().filter(|a| a.what.contains("POLL")).count();
    }
    println!("longer: {} ms on average, {again} polls in 200", time / 200);
    assert!(again <= 200 * 5, "{again}");
}

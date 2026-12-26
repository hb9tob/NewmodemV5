//! Continuous reception of the connected mode: the S frames of the stream,
//! then the elements that the state machine expects behind one of them.
//!
//! [`LinkReceiver::step`] is called again and again on a ring that fills up;
//! it gives one thing heard at a time, so that the state machine can say what
//! to expect before the receiver goes on.
//!
//! While nothing is expected it also looks for the elements whose S frame was
//! lost, as [`LinkReceiver::look_for`] says.

use std::collections::VecDeque;
use std::ops::Range;

use v5_arq::frame::{LFrame, SFrame};
use v5_arq::station::{Expect, Received, Search as Wanted, Superframe};
use v5_phy::ctrl::FLAG_LAST_SF;
use v5_phy::rx::connected::{BurstDecoder, FoundSf, Place, SuperframeSearch};
use v5_phy::rx::probe::ProbeDecoder;
use v5_phy::rx::short::{ShortDecoder, ShortFrame};
use v5_phy::rx::window::{CwKind, SfResult};
use v5_phy::short::GAP_S;
use v5_phy::Profile;
use v5_phy::ShortKind;

use crate::ring::{AudioRing, Read};
use crate::FS;

/// How often short frames are looked for (samples): 40 ms.
const HOP: u64 = 1920;
/// Audio of a search window besides the frame (samples): 0.7 s, for the
/// statistics of the detection.
const CONTEXT: u64 = 33_600;
/// Audio ahead of an S frame that holds the longest lead-in (samples).
const LEAD_IN: u64 = 33_600;
/// How often superframes are looked for (samples): 0.2 s.
const SF_HOP: u64 = 9600;
/// Time to find an element once enough of it was received (samples): 0.3 s.
const FIND: f64 = 14_400.0;
/// Audio taken around a superframe (samples): 0.1 s.
const AROUND: u64 = 4800;

/// Something heard.
#[derive(Clone, Debug)]
pub enum Heard {
    /// An S frame that decoded, and the lead-in heard ahead of it (10 ms), if
    /// it was the first frame of its transmission.
    Head(ShortFrame, Option<u8>),
    /// The elements expected are over.
    Elements(Received),
    /// A superframe without its S frame is being received; the channel is
    /// busy until that stream position.
    Incoming(u64),
    /// It is complete.
    Superframe(Superframe),
    /// An L frame without its S frame: bytes, MER (dB), and until when the
    /// channel is busy if another one follows.
    Frame(Vec<u8>, f64, u64),
}

/// Superframes looked for.
struct Superframes {
    search: SuperframeSearch,
    /// Stream position to have before the next look.
    next: u64,
    found: Option<FoundSf>,
}

/// Search of the short frames of one kind along the stream.
struct Search {
    decoder: ShortDecoder,
    /// Every frame that starts before this position was looked for.
    done: u64,
}

impl Search {
    fn new(kind: ShortKind) -> Self {
        Self {
            decoder: ShortDecoder::new(kind),
            done: 0,
        }
    }

    /// Frames that start from `done` on and are complete in the ring.
    fn step(&mut self, ring: &AudioRing) -> Vec<ShortFrame> {
        let (before, after) = self.decoder.reach();
        let written = ring.written();
        let limit = written.saturating_sub(after as u64);
        if limit < self.done + HOP {
            return Vec::new();
        }
        let window = before as u64 + after as u64 + CONTEXT;
        let from = written
            .saturating_sub(window)
            .min(self.done.saturating_sub(before as u64));
        let (t0, samples) = take(ring, from..written);
        let found = self
            .decoder
            .decode(&samples, t0, self.done as f64..limit as f64);
        self.done = limit;
        found
    }
}

/// Elements being received.
enum Under {
    Probe(ShortFrame),
    Frames {
        /// Start of the last one.
        last: f64,
        got: Vec<(Vec<u8>, f64)>,
    },
    Burst {
        decoder: Box<BurstDecoder>,
        /// Next superframe, and its place.
        next: usize,
        at: Place,
        codewords: Vec<(u32, Vec<u8>)>,
        mer_db: Option<f64>,
    },
}

/// Constellation of a superframe or of a short frame, for display.
#[derive(Clone, Debug, PartialEq)]
pub struct Scope {
    /// `None`: a short frame.
    pub profile: Option<&'static Profile>,
    pub mer_db: f64,
    /// Equalised data symbols (re, im), some of them.
    pub symbols: Vec<[f32; 2]>,
}

pub struct LinkReceiver {
    s: Search,
    l: Search,
    probe: ProbeDecoder,
    /// S frames found and not given yet.
    found: VecDeque<ShortFrame>,
    /// Start of the last S frame given.
    last: Option<f64>,
    under: Option<Under>,
    wanted: Option<Wanted>,
    superframes: Option<Superframes>,
    /// L frames found and not given yet.
    strays: VecDeque<ShortFrame>,
    /// Elements without an S frame start after this position.
    from: f64,
    /// Of the last superframe or short frame decoded, until taken.
    scope: Option<Scope>,
}

impl Default for LinkReceiver {
    fn default() -> Self {
        Self::new()
    }
}

impl LinkReceiver {
    pub fn new() -> Self {
        Self {
            s: Search::new(ShortKind::S),
            l: Search::new(ShortKind::L),
            probe: ProbeDecoder::new(),
            found: VecDeque::new(),
            last: None,
            under: None,
            wanted: None,
            superframes: None,
            strays: VecDeque::new(),
            from: 0.0,
            scope: None,
        }
    }

    /// The last superframe or short frame decoded since the previous call.
    pub fn take_scope(&mut self) -> Option<Scope> {
        self.scope.take()
    }

    /// Packets decoded in the elements being received.
    pub fn packets(&self) -> usize {
        match &self.under {
            Some(Under::Burst { codewords, .. }) => codewords.len(),
            Some(Under::Frames { got, .. }) => got.len() / 2,
            Some(Under::Probe(_)) | None => 0,
        }
    }

    /// Elements to look for from now on while none are expected.
    pub fn look_for(&mut self, wanted: Option<Wanted>) {
        if wanted == self.wanted {
            return;
        }
        self.wanted = wanted;
        self.strays.clear();
        self.superframes = match wanted {
            Some(Wanted::Superframes(tag, profile)) => Some(Superframes {
                search: SuperframeSearch::new(profile, tag),
                next: 0,
                found: None,
            }),
            _ => None,
        };
        self.nothing_before(self.s.done as f64);
    }

    /// Elements without an S frame are looked for from `at` on.
    fn nothing_before(&mut self, at: f64) {
        self.from = self.from.max(at);
        self.l.done = self.l.done.max(self.from as u64);
        self.strays.clear();
        if let Some(s) = &mut self.superframes {
            s.found = None;
        }
    }

    /// Forgets everything before stream position `at`: this station was
    /// transmitting.
    pub fn restart(&mut self, at: u64) {
        self.s.done = at;
        self.found.clear();
        self.last = None;
        self.under = None;
        self.nothing_before(at as f64);
    }

    /// `what` follows `head`, the last frame given.
    pub fn expect(&mut self, what: Expect, head: &ShortFrame) {
        self.found.clear();
        self.under = Some(match what {
            Expect::Probe => Under::Probe(head.clone()),
            Expect::Frames(n) => {
                let first = head.start + (ShortKind::S.duration_s() + GAP_S) * FS;
                self.l.done = (first - AROUND as f64).max(0.0) as u64;
                Under::Frames {
                    last: first + (n - 1) as f64 * ShortKind::L.duration_s() * FS,
                    got: Vec::with_capacity(n),
                }
            }
            Expect::Burst(plan) => {
                let decoder = Box::new(BurstDecoder::new(plan));
                Under::Burst {
                    at: decoder.first(head),
                    decoder,
                    next: 0,
                    codewords: Vec::new(),
                    mer_db: None,
                }
            }
        });
    }

    /// The next thing heard, `None` until the ring holds more.
    pub fn step(&mut self, ring: &AudioRing) -> Option<Heard> {
        if let Some(under) = self.under.take() {
            return match self.elements(under, ring) {
                Ok(received) => {
                    self.nothing_before(self.s.done as f64);
                    Some(Heard::Elements(received))
                }
                Err(under) => {
                    self.under = Some(under);
                    None
                }
            };
        }
        if self.found.is_empty() {
            let new = self.s.step(ring).into_iter();
            self.found.extend(new.filter(|f| f.bytes.is_some()));
        }
        let Some(head) = self.found.pop_front() else {
            return self.headless(ring);
        };
        self.scope = short_scope(&head).or(self.scope.take());
        let length = ShortKind::S.duration_s() * FS;
        let follows = self
            .last
            .is_some_and(|l| (head.start - l - length).abs() < length / 4.0);
        self.last = Some(head.start);
        let lead_in = (!follows).then(|| {
            let start = head.start as u64;
            let end = (start + length as u64).min(ring.written());
            let (t0, samples) = take(ring, start.saturating_sub(LEAD_IN)..end);
            let heard = self.s.decoder.lead_in_heard(&samples, t0, &head);
            (heard * 100.0).round() as u8
        });
        Some(Heard::Head(head, lead_in))
    }

    /// The next element without an S frame.
    fn headless(&mut self, ring: &AudioRing) -> Option<Heard> {
        match self.wanted? {
            Wanted::Frames => {
                if self.strays.is_empty() {
                    let new = self.l.step(ring).into_iter();
                    self.strays.extend(new.filter(|f| f.bytes.is_some()));
                }
                let f = self.strays.pop_front()?;
                self.scope = short_scope(&f).or(self.scope.take());
                let busy = f.start + 2.0 * ShortKind::L.duration_s() * FS + FIND;
                Some(Heard::Frame(f.bytes?, f.mer_db, busy as u64))
            }
            Wanted::Superframes(tag, profile) => {
                let written = ring.written();
                let Superframes {
                    search,
                    next,
                    found,
                } = self.superframes.as_mut()?;
                let reach = SuperframeSearch::reach_s(profile) * FS;
                if let Some(sf) = found {
                    let ready = search.ready_at(sf);
                    if written < ready {
                        return None;
                    }
                    let from = (sf.at.start as u64).saturating_sub(AROUND);
                    let (t0, samples) = take(ring, from..written.min(ready + AROUND));
                    let got = search.decode(sf, &samples, t0).filter(|s| !s.partial);
                    self.scope = got.as_ref().and_then(scope).or(self.scope.take());
                    let [object, index] = sf.ctrl.sf_counter.to_be_bytes();
                    let superframe = Superframe {
                        tag,
                        profile,
                        object,
                        index,
                        last: sf.ctrl.has_flag(FLAG_LAST_SF),
                        sent: sf.n_codewords(),
                        mer_db: got.as_ref().map(|s| -s.evm_db),
                        codewords: got.map_or_else(Vec::new, |s| data(s).collect()),
                    };
                    // The next one starts there, give or take 10 ms.
                    self.from = search.end(sf) - 0.01 * FS;
                    *next = (self.from + reach) as u64 + AROUND;
                    *found = None;
                    return Some(Heard::Superframe(superframe));
                }
                if written < *next {
                    return None;
                }
                *next = written + SF_HOP;
                let window = (SuperframeSearch::window_s(profile) * FS) as u64;
                let (t0, samples) = take(ring, written.saturating_sub(window)..written);
                let sf = search.find(&samples, t0, self.from)?;
                let end = search.end(&sf);
                *found = Some(sf);
                let last = sf.ctrl.has_flag(FLAG_LAST_SF);
                let busy = if last { end } else { end + reach + FIND };
                Some(Heard::Incoming(busy as u64 + AROUND))
            }
        }
    }

    /// Goes on with `under`; gives it back while it is not over.
    fn elements(&mut self, mut under: Under, ring: &AudioRing) -> Result<Received, Under> {
        let written = ring.written();
        match &mut under {
            Under::Probe(head) => {
                let end = self.probe.ready_at(head);
                if written < end {
                    return Err(under);
                }
                let (t0, samples) = take(ring, head.start as u64..end);
                self.s.done = end;
                Ok(Received::Probe(self.probe.measure(&samples, t0, head)))
            }
            Under::Frames { last, got } => {
                for f in self.l.step(ring) {
                    self.scope = short_scope(&f).or(self.scope.take());
                    got.extend(f.bytes.map(|b| (b, f.mer_db)));
                }
                // A clock offset moves the last one by a few milliseconds.
                if (self.l.done as f64) < *last + 0.02 * FS {
                    return Err(under);
                }
                self.s.done = self.l.done;
                Ok(Received::Frames(std::mem::take(got)))
            }
            Under::Burst {
                decoder,
                next,
                at,
                codewords,
                mer_db,
            } => {
                while *next < decoder.plan().sizes.len() {
                    let ready = decoder.ready_at(*next, *at);
                    if written < ready {
                        return Err(under);
                    }
                    let from = (at.start as u64).saturating_sub(AROUND);
                    let (t0, samples) = take(ring, from..written.min(ready + AROUND));
                    let sf = decoder.decode(*next, &samples, t0, *at, None).sfs.pop();
                    let sf = sf.filter(|s| !s.partial);
                    *at = decoder.next(*next, *at, sf.as_ref());
                    *next += 1;
                    self.s.done = ready;
                    let Some(sf) = sf else { continue };
                    *mer_db = Some(-sf.evm_db);
                    self.scope = scope(&sf).or(self.scope.take());
                    codewords.extend(data(sf));
                }
                Ok(Received::Burst {
                    codewords: std::mem::take(codewords),
                    mer_db: *mer_db,
                })
            }
        }
    }
}

fn scope(sf: &SfResult) -> Option<Scope> {
    sf.scope.as_ref().map(|s| Scope {
        profile: Some(sf.profile),
        mer_db: -sf.evm_db,
        symbols: s.symbols.clone(),
    })
}

/// `None` unless its CRC is right: noise passes the parity checks at times.
fn short_scope(f: &ShortFrame) -> Option<Scope> {
    let bytes = f.bytes.as_ref()?;
    let valid = match f.kind {
        ShortKind::S => SFrame::decode(bytes).is_ok(),
        ShortKind::L => LFrame::decode(bytes).is_ok(),
    };
    valid.then(|| Scope {
        profile: None,
        mer_db: f.mer_db,
        symbols: f.symbols.clone(),
    })
}

/// (ESI, bytes) of the codewords of `sf`.
fn data(sf: SfResult) -> impl Iterator<Item = (u32, Vec<u8>)> {
    sf.cws.into_iter().filter_map(|c| match c.kind {
        CwKind::Data { esi: Some(esi), .. } => Some((esi, c.bytes)),
        _ => None,
    })
}

/// The samples of `range` still in the ring, and the position of the first.
fn take(ring: &AudioRing, range: Range<u64>) -> (u64, Vec<f32>) {
    let mut from = range.start;
    loop {
        let mut out = vec![0.0; range.end.saturating_sub(from) as usize];
        match ring.read(from, &mut out) {
            Read::Ok => return (from, out),
            Read::NotYet { .. } => return (from, Vec::new()),
            // Far behind: leave some room for the writer.
            Read::Overwritten { oldest } => from = oldest + HOP,
        }
    }
}

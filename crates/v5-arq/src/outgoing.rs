//! The object being sent (`docs/V5_CONNECTED_SPEC.md` section 6): its form,
//! and what the next transmission carries of it.

use v5_framing::raptorq_codec::k_from_payload;
use v5_link::object::{object_packets, ObjectInfo, OBJECT_T_BYTES};
use v5_phy::connected::{BurstPlan, N_MIN};
use v5_phy::probe::probe_duration_s;
use v5_phy::short::GAP_S;
use v5_phy::ShortKind;

use crate::adapt::Carrier;
use crate::frame::{
    Descriptor, LBody, LFrame, INLINE_MAX, NEED_HELD, NEED_UNKNOWN, SLICE_BYTES, TEXT_FRAMES_MAX,
    TEXT_MAX,
};

/// Largest object (bytes, provisional).
pub const OBJECT_MAX: usize = 65_535;
/// Fewest repair packets of a burst or of a run of slices.
const REPAIR_MIN: usize = 2;

/// What follows the S frame of a transmission.
#[derive(Clone, Debug, PartialEq)]
pub enum Elements {
    None,
    Probe,
    /// L frames, back to back.
    Frames(Vec<LFrame>),
    Burst {
        plan: BurstPlan,
        packets: Vec<Vec<u8>>,
    },
}

impl Elements {
    /// Airtime, the gap ahead included (s).
    pub fn duration_s(&self) -> f64 {
        match self {
            Elements::None => 0.0,
            Elements::Probe => GAP_S + probe_duration_s(),
            Elements::Frames(f) => frames_s(f.len()),
            Elements::Burst { plan, .. } => GAP_S + plan.duration_s(),
        }
    }
}

fn frames_s(n: usize) -> f64 {
    GAP_S + n as f64 * ShortKind::L.duration_s()
}

fn burst_s(carrier: Carrier, packets: usize) -> f64 {
    match carrier {
        Carrier::Slices => frames_s(2 * packets),
        Carrier::Burst(p) => GAP_S + BurstPlan::new(p, 0, 0, 0, packets).duration_s(),
    }
}

/// How the next transmission may be sent.
#[derive(Clone, Copy, Debug)]
pub struct Terms {
    pub tag: u16,
    pub carrier: Carrier,
    /// MER the receiver reported (dB).
    pub mer_db: Option<f32>,
    /// Airtime left for the elements (s).
    pub budget_s: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    Inline,
    Texts,
    /// RaptorQ packets, in bursts or slices.
    Coded,
}

/// One object on its way to the peer.
#[derive(Clone, Debug)]
pub struct Outgoing {
    id: u8,
    bytes: Vec<u8>,
    info: ObjectInfo,
    /// Chosen at the first transmission, kept to the end.
    form: Option<Form>,
    /// Packets from this ESI on were never sent.
    next_esi: u32,
}

/// Packets an object not sent yet needs for sure: 0 if it may go as text.
pub fn packets_of(bytes: &[u8]) -> usize {
    if bytes.len() > TEXT_FRAMES_MAX * TEXT_MAX {
        k_from_payload(bytes.len(), OBJECT_T_BYTES)
    } else {
        0
    }
}

/// Packets to send so that `need` arrive.
fn with_repair(need: usize, terms: &Terms) -> usize {
    let share = terms.carrier.repair_share(terms.mer_db);
    let n = need + REPAIR_MIN.max((need as f64 * share).ceil() as usize);
    match terms.carrier {
        Carrier::Burst(_) => n.max(N_MIN),
        Carrier::Slices => n,
    }
}

impl Outgoing {
    /// Panics unless `bytes` holds 1 to [`OBJECT_MAX`] bytes.
    pub fn new(id: u8, bytes: Vec<u8>) -> Self {
        assert!((1..=OBJECT_MAX).contains(&bytes.len()), "object size");
        Self {
            id,
            info: ObjectInfo::of(&bytes),
            bytes,
            form: None,
            next_esi: 0,
        }
    }

    pub fn id(&self) -> u8 {
        self.id
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Never: an object holds at least one byte.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// K: packets the receiver needs, if it is sent as packets.
    pub fn k(&self) -> usize {
        self.info.k()
    }

    fn texts(&self) -> usize {
        self.bytes.len().div_ceil(TEXT_MAX)
    }

    /// The form with the shortest airtime.
    fn shortest_form(&self, terms: &Terms) -> Form {
        if self.bytes.len() <= INLINE_MAX {
            return Form::Inline;
        }
        let coded = burst_s(terms.carrier, with_repair(self.info.k(), terms));
        if self.texts() <= TEXT_FRAMES_MAX && frames_s(self.texts()) <= coded {
            Form::Texts
        } else {
            Form::Coded
        }
    }

    /// The next transmission of the object. `need`: what the receiver
    /// reported of it, [`NEED_UNKNOWN`] for the first one.
    pub fn next(&mut self, need: u16, terms: &Terms) -> (Descriptor, Elements) {
        let form = match self.form {
            Some(f) => f,
            None => *self.form.insert(self.shortest_form(terms)),
        };
        match form {
            Form::Inline => {
                let d = Descriptor::Inline {
                    object: self.id,
                    data: self.bytes.clone(),
                };
                (d, Elements::None)
            }
            Form::Texts => self.next_texts(need, terms),
            Form::Coded => {
                let need = match need {
                    NEED_UNKNOWN => self.info.k(),
                    n if n & NEED_HELD != 0 => {
                        self.info.k().saturating_sub((n & !NEED_HELD) as usize)
                    }
                    n => (n as usize).min(self.info.k()),
                };
                if need == 0 {
                    // The receiver only lacks the size and the CRC.
                    return (self.description(), Elements::None);
                }
                self.next_packets(need, terms)
            }
        }
    }

    /// In packets, and none of them follows.
    fn description(&self) -> Descriptor {
        Descriptor::Slices {
            object: self.id,
            frames: 0,
            first_slice: 0,
            info: self.info,
        }
    }

    /// Sent as packets.
    pub fn is_coded(&self) -> bool {
        self.form == Some(Form::Coded)
    }

    fn next_texts(&self, missing: u16, terms: &Terms) -> (Descriptor, Elements) {
        let count = self.texts();
        let fit = ((terms.budget_s - GAP_S) / ShortKind::L.duration_s()).max(1.0) as usize;
        let frames: Vec<LFrame> = self
            .bytes
            .chunks(TEXT_MAX)
            .enumerate()
            .filter(|(i, _)| missing >> i & 1 == 1)
            .take(fit)
            .map(|(i, data)| LFrame {
                tag: terms.tag,
                body: LBody::Text {
                    object: self.id,
                    index: i as u8,
                    count: count as u8,
                    data: data.to_vec(),
                },
            })
            .collect();
        let d = Descriptor::Texts {
            object: self.id,
            frames: frames.len() as u8,
        };
        (d, Elements::Frames(frames))
    }

    fn next_packets(&mut self, need: usize, terms: &Terms) -> (Descriptor, Elements) {
        let (least, most) = match terms.carrier {
            Carrier::Burst(_) => (N_MIN, usize::MAX),
            // The number of frames is one byte.
            Carrier::Slices => (1, u8::MAX as usize / 2),
        };
        let mut n = with_repair(need, terms).min(most);
        while n > least && burst_s(terms.carrier, n) > terms.budget_s {
            n -= 1;
        }
        let first_esi = self.next_esi;
        self.next_esi += n as u32;
        let packets = object_packets(&self.bytes, first_esi, n as u32);
        let (object, info) = (self.id, self.info);
        match terms.carrier {
            Carrier::Burst(p) => {
                let plan = BurstPlan::new(p, terms.tag, object, first_esi, n);
                let d = Descriptor::Burst {
                    object,
                    profile: p.index,
                    codewords: n as u16,
                    first_esi,
                    info,
                };
                (d, Elements::Burst { plan, packets })
            }
            Carrier::Slices => {
                let first_slice = 2 * first_esi;
                let frames: Vec<LFrame> = packets
                    .iter()
                    .flat_map(|p| p.chunks(SLICE_BYTES))
                    .zip(first_slice..)
                    .map(|(data, slice)| LFrame {
                        tag: terms.tag,
                        body: LBody::Slice {
                            object,
                            slice,
                            data: data.to_vec(),
                        },
                    })
                    .collect();
                let d = Descriptor::Slices {
                    object,
                    frames: u8::try_from(frames.len()).expect("a transmission of slices"),
                    first_slice,
                    info,
                };
                (d, Elements::Frames(frames))
            }
        }
    }
}

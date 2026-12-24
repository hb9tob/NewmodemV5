//! The objects being received (`docs/V5_CONNECTED_SPEC.md` section 6): one
//! open at a time, handed over once each, in order, and only when exact.

use std::collections::HashMap;

use v5_link::object::{ObjectInfo, ObjectReceiver, ObjectState};

use crate::frame::{Descriptor, LBody, NEED_UNKNOWN};
use crate::outgoing::OBJECT_MAX;

#[derive(Clone, Debug)]
enum Body {
    /// Text frames by index, empty until the first one tells how many.
    Texts(Vec<Option<Vec<u8>>>),
    Coded {
        rx: ObjectReceiver,
        /// Halves whose other half is missing, by slice index.
        halves: HashMap<u32, Vec<u8>>,
    },
}

/// Receiving side of one direction of the stream.
#[derive(Clone, Debug, Default)]
pub struct Incoming {
    /// Object to be delivered next.
    expected: u8,
    /// What was received of it.
    open: Option<Body>,
    /// (object, need) of the REPORT.
    report: Option<(u8, u16)>,
}

impl Incoming {
    /// (object, need) to report: about the object announced last.
    pub fn report(&self) -> (u8, u16) {
        self.report.unwrap_or((self.expected, NEED_UNKNOWN))
    }

    fn delivered(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        self.report = Some((self.expected, 0));
        self.expected = self.expected.wrapping_add(1);
        self.open = None;
        bytes
    }

    fn coded(&mut self, info: ObjectInfo) {
        let same = matches!(&self.open, Some(Body::Coded { rx, .. }) if rx.info() == info);
        if !same {
            self.open = Some(Body::Coded {
                rx: ObjectReceiver::new(info),
                halves: HashMap::new(),
            });
        }
    }

    /// A LINK frame announced or carried `d`. Returns the object if it was
    /// all in it.
    pub fn announced(&mut self, d: &Descriptor) -> Option<Vec<u8>> {
        let id = d.object()?;
        if id != self.expected {
            // The one before it: the peer missed the report.
            let known = id == self.expected.wrapping_sub(1) && self.report.is_some();
            self.report = Some((id, if known { 0 } else { NEED_UNKNOWN }));
            return None;
        }
        match d {
            Descriptor::None => {}
            Descriptor::Inline { data, .. } => return Some(self.delivered(data.clone())),
            Descriptor::Texts { .. } => {
                if !matches!(self.open, Some(Body::Texts(_))) {
                    self.open = Some(Body::Texts(Vec::new()));
                }
            }
            Descriptor::Burst { info, .. } | Descriptor::Slices { info, .. } => {
                if !(1..=OBJECT_MAX as u32).contains(&info.size) {
                    self.report = Some((id, NEED_UNKNOWN));
                    return None;
                }
                self.coded(*info);
            }
        }
        self.settle()
    }

    /// An L frame of the session.
    pub fn frame(&mut self, body: LBody) {
        match (body, &mut self.open) {
            (
                LBody::Text {
                    object,
                    index,
                    count,
                    data,
                },
                Some(Body::Texts(frames)),
            ) if object == self.expected => {
                if frames.is_empty() {
                    frames.resize(count as usize, None);
                }
                if frames.len() == count as usize {
                    frames[index as usize] = Some(data);
                }
            }
            (
                LBody::Slice {
                    object,
                    slice,
                    data,
                },
                Some(Body::Coded { rx, halves }),
            ) if object == self.expected => match halves.remove(&(slice ^ 1)) {
                Some(other) => {
                    let (a, b) = if slice % 2 == 0 {
                        (data, other)
                    } else {
                        (other, data)
                    };
                    rx.insert(slice / 2, [a, b].concat());
                }
                None => {
                    halves.insert(slice, data);
                }
            },
            _ => {}
        }
    }

    /// A codeword of a burst of object `object`.
    pub fn packet(&mut self, object: u8, esi: u32, bytes: Vec<u8>) {
        if let (true, Some(Body::Coded { rx, .. })) = (object == self.expected, &mut self.open) {
            rx.insert(esi, bytes);
        }
    }

    /// The transmission is over: the object if it is complete. Brings the
    /// report up to date.
    pub fn settle(&mut self) -> Option<Vec<u8>> {
        let (need, bytes) = match &mut self.open {
            None => return None,
            Some(Body::Texts(frames)) => {
                let missing = (0..)
                    .zip(frames.iter())
                    .filter(|(_, f)| f.is_none())
                    .fold(0u16, |m, (i, _)| m | 1 << i);
                if frames.is_empty() {
                    (NEED_UNKNOWN, None)
                } else if missing != 0 {
                    (missing, None)
                } else {
                    (
                        0,
                        Some(frames.iter().flatten().flatten().copied().collect()),
                    )
                }
            }
            Some(Body::Coded { rx, halves }) => match rx.state() {
                ObjectState::Needs(n) => (n as u16, None),
                ObjectState::Complete(b) => (0, Some(b)),
                ObjectState::Corrupt => {
                    halves.clear();
                    (NEED_UNKNOWN, None)
                }
            },
        };
        self.report = Some((self.expected, need));
        bytes.map(|b| self.delivered(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapt::Carrier;
    use crate::frame::LFrame;
    use crate::outgoing::{Elements, Outgoing, Terms};
    use std::collections::HashSet;
    use v5_phy::pn::Xorshift64Star;
    use v5_phy::FM_FAMILY;

    fn object(n: usize) -> Vec<u8> {
        (0..n as u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect()
    }

    fn burst(name: &str) -> Carrier {
        Carrier::Burst(FM_FAMILY.profile_by_name(name).unwrap())
    }

    fn terms(carrier: Carrier) -> Terms {
        Terms {
            tag: 77,
            carrier,
            mer_db: Some(30.0),
            budget_s: 29.0,
        }
    }

    /// Hands `e` to `rx`; `keep(i)` says whether element `i` arrives.
    fn arrive(rx: &mut Incoming, e: Elements, mut keep: impl FnMut(usize) -> bool) {
        match e {
            Elements::None | Elements::Probe => {}
            Elements::Frames(f) => {
                for (i, LFrame { body, .. }) in f.into_iter().enumerate() {
                    if keep(i) {
                        rx.frame(body);
                    }
                }
            }
            Elements::Burst { plan, packets } => {
                for (i, (esi, p)) in (plan.first_esi..).zip(packets).enumerate() {
                    if keep(i) {
                        rx.packet(plan.object_id, esi, p);
                    }
                }
            }
        }
    }

    #[test]
    fn the_form_is_the_shortest() {
        let form = |size, carrier| {
            Outgoing::new(0, object(size))
                .next(0xFFFF, &terms(carrier))
                .0
        };
        let plus = burst("HIGH+");
        assert!(matches!(form(18, plus), Descriptor::Inline { .. }));
        assert!(matches!(
            form(19, plus),
            Descriptor::Texts { frames: 1, .. }
        ));
        assert!(matches!(form(1500, plus), Descriptor::Burst { .. }));
        assert!(matches!(
            form(1500, Carrier::Slices),
            Descriptor::Texts { frames: 12, .. }
        ));
        assert!(matches!(
            form(2161, Carrier::Slices),
            Descriptor::Slices {
                frames: 26,
                first_slice: 0,
                ..
            }
        ));
    }

    #[test]
    fn repair_and_minimum_of_a_burst() {
        let codewords = |size, mer_db| {
            let t = Terms {
                mer_db,
                ..terms(burst("HIGH+"))
            };
            match Outgoing::new(0, object(size)).next(0xFFFF, &t).0 {
                Descriptor::Burst { codewords, .. } => codewords,
                d => panic!("{d:?}"),
            }
        };
        // K = 7, 93 and 93 packets.
        assert_eq!(codewords(1500, Some(30.0)), 7 + 2);
        assert_eq!(codewords(20_000, Some(30.0)), 93 + 5);
        assert_eq!(codewords(20_000, Some(15.0)), 93 + 10);
    }

    #[test]
    fn a_transmission_fits_its_budget() {
        for carrier in [burst("HIGH4"), burst("INSANE++"), Carrier::Slices] {
            for size in [2000, OBJECT_MAX] {
                let mut o = Outgoing::new(0, object(size));
                for budget_s in [4.0, 9.0, 29.0] {
                    let t = Terms {
                        budget_s,
                        ..terms(carrier)
                    };
                    let (_, e) = o.next(0xFFFF, &t);
                    assert!(e.duration_s() <= budget_s, "{size} bytes in {budget_s} s");
                    assert!(e.duration_s() > 0.0);
                }
            }
        }
    }

    /// Any size, any change of carrier, half of the elements lost.
    #[test]
    fn objects_arrive_exact_and_in_order() {
        let mut g = Xorshift64Star::from_state(11);
        let carriers = [
            Carrier::Slices,
            burst("HIGH4"),
            burst("TURBO++"),
            burst("HIGH+"),
        ];
        let mut rx = Incoming::default();
        let sizes = [1, 18, 19, 135, 136, 2160, 2161, 5000, 20_000];
        // More than 256 objects: the numbers wrap.
        for n in 0..300usize {
            let bytes = object(sizes[n % sizes.len()]);
            let mut tx = Outgoing::new(n as u8, bytes.clone());
            let mut need = NEED_UNKNOWN;
            let mut esis = HashSet::new();
            let mut got = None;
            for _ in 0..200 {
                let t = terms(carriers[(g.next_u64() >> 32) as usize % 4]);
                let (d, e) = tx.next(need, &t);
                if let Elements::Burst { plan, packets } = &e {
                    for i in 0..packets.len() as u32 {
                        assert!(esis.insert(plan.first_esi + i), "ESI sent twice");
                    }
                }
                // A head heard late, or twice, changes nothing.
                got = rx.announced(&d);
                if got.is_none() {
                    assert_eq!(rx.announced(&d), None);
                    arrive(&mut rx, e, |_| g.next_u64() >> 63 == 0);
                    got = rx.settle();
                }
                let (id, need_now) = rx.report();
                assert_eq!(id, n as u8);
                need = need_now;
                assert_eq!(got.is_some(), need == 0);
                if need == 0 {
                    break;
                }
            }
            assert_eq!(got.as_ref(), Some(&bytes), "object {n}");
            // Announced again: complete, and not delivered twice.
            let (d, _) = tx.next(NEED_UNKNOWN, &terms(burst("HIGH+")));
            assert_eq!(rx.announced(&d), None);
            assert_eq!(rx.report(), (n as u8, 0));
        }
    }

    #[test]
    fn a_wrong_object_crc_starts_it_over() {
        let bytes = object(3000);
        let mut tx = Outgoing::new(0, bytes.clone());
        let mut rx = Incoming::default();
        let (mut d, e) = tx.next(NEED_UNKNOWN, &terms(burst("HIGH+")));
        if let Descriptor::Burst { info, .. } = &mut d {
            info.crc32 ^= 1;
        }
        rx.announced(&d);
        arrive(&mut rx, e, |_| true);
        assert_eq!(rx.settle(), None);
        assert_eq!(rx.report(), (0, NEED_UNKNOWN));
        // The right announcement and new packets.
        let (d, e) = tx.next(NEED_UNKNOWN, &terms(burst("HIGH+")));
        rx.announced(&d);
        arrive(&mut rx, e, |_| true);
        assert_eq!(rx.settle(), Some(bytes));
    }

    #[test]
    fn an_object_out_of_order_is_unknown() {
        let mut rx = Incoming::default();
        assert_eq!(rx.report(), (0, NEED_UNKNOWN));
        for id in [255, 1, 9] {
            let (d, _) = Outgoing::new(id, vec![1]).next(NEED_UNKNOWN, &terms(Carrier::Slices));
            assert_eq!(rx.announced(&d), None);
            assert_eq!(rx.report(), (id, NEED_UNKNOWN));
        }
    }
}

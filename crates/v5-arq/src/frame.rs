//! Content of the short frames (`docs/V5_CONNECTED_SPEC.md` sections 4.1 to
//! 4.4): bytes of the S and L frames, to and from typed values. The last
//! two bytes of a frame are a CRC-16 over the others; multi-byte fields are
//! big-endian; reserved bytes are sent as 0 and ignored.

use std::fmt;
use std::str::FromStr;

use v5_framing::crc::crc16;
use v5_link::object::ObjectInfo;

/// Version of the link protocol (high half of byte 0).
pub const LINK_VERSION: u8 = 1;
/// Bytes of an S frame.
pub const S_BYTES: usize = 36;
/// Bytes of an L frame.
pub const L_BYTES: usize = 144;
/// Most data bytes of an INLINE object.
pub const INLINE_MAX: usize = 18;
/// Most data bytes of a TEXT frame.
pub const TEXT_MAX: usize = 135;
/// Most TEXT frames of an object.
pub const TEXT_FRAMES_MAX: usize = 16;
/// Data bytes of a SLICE frame: half a RaptorQ packet.
pub const SLICE_BYTES: usize = 108;
/// `Report::need`: the object is unknown to the receiver.
pub const NEED_UNKNOWN: u16 = 0xFFFF;
/// Bit of `need`, bursts and slices only: the rest is the number of packets
/// held of an object whose size is not known, because the S frame ahead of
/// them was lost.
pub const NEED_HELD: u16 = 0x8000;
/// `Report::profile`: slices wanted.
pub const PROFILE_SLICES: u8 = 0xF1;

/// Why the bytes of a decoded short frame are not a frame of this link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("wrong CRC")]
    Crc,
    /// Reported to the operator.
    #[error("link version {0}")]
    Version(u8),
    #[error("unknown frame type {0}")]
    Type(u8),
    #[error("field out of range")]
    Field,
}

/// One line for the operator's log.
impl fmt::Display for SFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.body {
            SBody::Connect {
                call,
                attempt,
                round,
                report,
            } => {
                write!(
                    f,
                    "CONNECT {} {} (attempt {})",
                    call.caller,
                    call.called,
                    attempt + 1
                )?;
                if *round > 0 {
                    write!(f, " round {} (asks {:+.1} dB)", round, report.level_db)?;
                }
                Ok(())
            }
            SBody::Accept { call, report } => write!(
                f,
                "ACCEPT {} {} (asks {:+.1} dB)",
                call.caller, call.called, report.level_db
            ),
            SBody::Link(l) => write!(
                f,
                "LINK {} ack {}{} (asks {:#04x} {:+.1} dB)",
                l.tx_seq,
                l.ack_seq,
                if l.poll { " poll" } else { "" },
                l.report.profile,
                l.report.level_db
            ),
            SBody::Disc { from, reason } => write!(f, "DISC {from} ({reason:?})"),
            SBody::DiscAck { from } => write!(f, "DISC_ACK {from}"),
            SBody::Ident { from } => write!(f, "IDENT {from}"),
        }
    }
}

/// Callsign of 1 to 9 characters among A-Z, 0-9, `-` and `/`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Callsign {
    /// Base-40 digits, 0 after the last character.
    digits: [u8; 9],
}

const ALPHABET: &[u8; 38] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-/";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a callsign has 1 to 9 characters among A-Z, 0-9, '-' and '/'")]
pub struct CallsignError;

impl FromStr for Callsign {
    type Err = CallsignError;

    /// Lower case is accepted.
    fn from_str(s: &str) -> Result<Self, CallsignError> {
        if s.is_empty() || s.len() > 9 {
            return Err(CallsignError);
        }
        let mut digits = [0; 9];
        for (d, c) in digits.iter_mut().zip(s.bytes()) {
            let c = c.to_ascii_uppercase();
            let i = ALPHABET.iter().position(|&a| a == c).ok_or(CallsignError)?;
            *d = i as u8 + 1;
        }
        Ok(Self { digits })
    }
}

impl fmt::Display for Callsign {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s: String = self
            .digits
            .iter()
            .take_while(|&&d| d != 0)
            .map(|&d| ALPHABET[d as usize - 1] as char)
            .collect();
        f.pad(&s)
    }
}

impl fmt::Debug for Callsign {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl Callsign {
    fn put(&self, out: &mut [u8]) {
        let v = self.digits.iter().fold(0u64, |v, &d| v * 40 + d as u64);
        out.copy_from_slice(&v.to_be_bytes()[2..]);
    }

    fn get(b: &[u8]) -> Result<Self, FrameError> {
        let mut v = b.iter().fold(0u64, |v, &x| v << 8 | x as u64);
        let mut digits = [0; 9];
        for d in digits.iter_mut().rev() {
            *d = (v % 40) as u8;
            v /= 40;
        }
        let len = digits.iter().take_while(|&&d| d != 0).count();
        let valid = v == 0
            && len > 0
            && digits[..len].iter().all(|&d| d as usize <= ALPHABET.len())
            && digits[len..].iter().all(|&d| d == 0);
        valid.then_some(Self { digits }).ok_or(FrameError::Field)
    }
}

/// Highest symbol rate a station uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MaxRate {
    Bd2000,
    Bd2400,
    Bd2667,
}

impl MaxRate {
    pub const ALL: [MaxRate; 3] = [MaxRate::Bd2000, MaxRate::Bd2400, MaxRate::Bd2667];
}

/// What a receiver tells the sender (section 4.3).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Report {
    /// Object received last.
    pub object: u8,
    /// 0: complete. Burst or slices: packets still wanted. Texts: bit map
    /// of the missing frames. [`NEED_UNKNOWN`].
    pub need: u16,
    /// Profile wanted: profile_index, or [`PROFILE_SLICES`].
    pub profile: u8,
    /// MER of the last signal (dB, 0.25 dB steps, 0 to 63.5).
    pub mer_db: Option<f32>,
    /// Level change wanted (dB, 0.5 dB steps).
    pub level_db: f32,
    /// Lead-in heard (10 ms steps).
    pub lead_in: Option<u8>,
}

impl Report {
    fn put(&self, b: &mut [u8]) {
        b[0] = self.object;
        b[1..3].copy_from_slice(&self.need.to_be_bytes());
        b[3] = self.profile;
        b[4] = self
            .mer_db
            .map_or(0xFF, |m| (m * 4.0).round().clamp(0.0, 254.0) as u8);
        b[5] = (self.level_db * 2.0).round().clamp(-128.0, 127.0) as i8 as u8;
        b[6] = self.lead_in.map_or(0xFF, |l| l.min(0xFE));
    }

    fn get(b: &[u8]) -> Self {
        let some = |v: u8| (v != 0xFF).then_some(v);
        Self {
            object: b[0],
            need: u16::from_be_bytes([b[1], b[2]]),
            profile: b[3],
            mer_db: some(b[4]).map(|m| m as f32 / 4.0),
            level_db: b[5] as i8 as f32 / 2.0,
            lead_in: some(b[6]),
        }
    }
}

/// Common part of CONNECT and ACCEPT (section 4.2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Call {
    pub caller: Callsign,
    pub called: Callsign,
    pub max_rate: MaxRate,
    /// Longest transmission of the station (s).
    pub max_keydown_s: u8,
    /// Lead-in of this transmission (10 ms).
    pub lead_in: u8,
    /// Probe segments that follow.
    pub probe_segments: u8,
}

/// What a LINK frame announces or carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Descriptor {
    None,
    /// 1 to [`INLINE_MAX`] bytes.
    Inline {
        object: u8,
        data: Vec<u8>,
    },
    Texts {
        object: u8,
        frames: u8,
    },
    Burst {
        object: u8,
        profile: u8,
        codewords: u16,
        first_esi: u32,
        info: ObjectInfo,
    },
    Slices {
        object: u8,
        frames: u8,
        first_slice: u32,
        info: ObjectInfo,
    },
}

/// LINK frame: head of every in-session transmission.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub tx_seq: u8,
    pub ack_seq: u8,
    /// An answer is wanted.
    pub poll: bool,
    /// More data waiting.
    pub more: bool,
    /// The elements described follow.
    pub follows: bool,
    pub report: Report,
    pub descriptor: Descriptor,
}

/// Why a session ends (DISC).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Normal,
    Abort,
    LinkFailure,
    /// The sender overmodulates at its lowest level.
    Overmodulated,
}

/// S frame, tag aside.
#[derive(Clone, Debug, PartialEq)]
pub enum SBody {
    Connect {
        call: Call,
        attempt: u8,
        /// Probes of the caller before this one that were too loud on either
        /// side.
        round: u8,
        /// On the last ACCEPT; says nothing in round 0.
        report: Report,
    },
    Accept {
        call: Call,
        report: Report,
    },
    Link(Link),
    Disc {
        from: Callsign,
        reason: Reason,
    },
    DiscAck {
        from: Callsign,
    },
    Ident {
        from: Callsign,
    },
}

/// S frame.
#[derive(Clone, Debug, PartialEq)]
pub struct SFrame {
    /// Session tag, never 0.
    pub tag: u16,
    pub body: SBody,
}

/// L frame, tag aside.
#[derive(Clone, Debug, PartialEq)]
pub enum LBody {
    /// 1 to [`TEXT_MAX`] bytes.
    Text {
        object: u8,
        index: u8,
        count: u8,
        data: Vec<u8>,
    },
    /// [`SLICE_BYTES`] bytes.
    Slice {
        object: u8,
        slice: u32,
        data: Vec<u8>,
    },
}

/// L frame.
#[derive(Clone, Debug, PartialEq)]
pub struct LFrame {
    /// Session tag, never 0.
    pub tag: u16,
    pub body: LBody,
}

const CONNECT: u8 = 1;
const ACCEPT: u8 = 2;
const LINK: u8 = 3;
const DISC: u8 = 4;
const DISC_ACK: u8 = 5;
const IDENT: u8 = 6;
const TEXT: u8 = 8;
const SLICE: u8 = 9;

const POLL: u8 = 1;
const MORE: u8 = 2;
const FOLLOWS: u8 = 4;

fn seal(mut b: Vec<u8>, kind: u8, tag: u16) -> Vec<u8> {
    assert_ne!(tag, 0, "session tag 0");
    b[0] = LINK_VERSION << 4 | kind;
    b[1..3].copy_from_slice(&tag.to_be_bytes());
    let end = b.len() - 2;
    let crc = crc16(&b[..end]);
    b[end..].copy_from_slice(&crc.to_be_bytes());
    b
}

/// (type, tag) of a frame whose CRC and version are right.
fn open(b: &[u8]) -> Result<(u8, u16), FrameError> {
    let end = b.len() - 2;
    if crc16(&b[..end]).to_be_bytes() != b[end..] {
        return Err(FrameError::Crc);
    }
    if b[0] >> 4 != LINK_VERSION {
        return Err(FrameError::Version(b[0] >> 4));
    }
    match u16::from_be_bytes([b[1], b[2]]) {
        0 => Err(FrameError::Field),
        tag => Ok((b[0] & 0x0F, tag)),
    }
}

fn put24(b: &mut [u8], v: u32) {
    assert!(v < 1 << 24, "value over 24 bits");
    b.copy_from_slice(&v.to_be_bytes()[1..]);
}

fn get24(b: &[u8]) -> u32 {
    u32::from_be_bytes([0, b[0], b[1], b[2]])
}

fn get32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn put_info(b: &mut [u8], info: &ObjectInfo) {
    put24(&mut b[21..24], info.size);
    b[24..28].copy_from_slice(&info.crc32.to_be_bytes());
}

fn get_info(b: &[u8]) -> ObjectInfo {
    ObjectInfo {
        size: get24(&b[21..24]),
        crc32: get32(&b[24..28]),
    }
}

impl Call {
    fn put(&self, b: &mut [u8]) {
        self.caller.put(&mut b[3..9]);
        self.called.put(&mut b[9..15]);
        b[15] = self.max_rate as u8;
        b[16] = self.max_keydown_s;
        b[17] = self.lead_in;
        b[18] = self.probe_segments;
    }

    fn get(b: &[u8]) -> Result<Self, FrameError> {
        Ok(Self {
            caller: Callsign::get(&b[3..9])?,
            called: Callsign::get(&b[9..15])?,
            max_rate: *MaxRate::ALL.get(b[15] as usize).ok_or(FrameError::Field)?,
            max_keydown_s: b[16],
            lead_in: b[17],
            probe_segments: b[18],
        })
    }
}

impl Descriptor {
    /// The object it is about.
    pub fn object(&self) -> Option<u8> {
        match *self {
            Descriptor::None => None,
            Descriptor::Inline { object, .. }
            | Descriptor::Texts { object, .. }
            | Descriptor::Burst { object, .. }
            | Descriptor::Slices { object, .. } => Some(object),
        }
    }

    fn put(&self, b: &mut [u8]) {
        b[14] = self.object().unwrap_or(0);
        match self {
            Descriptor::None => b[13] = 0,
            Descriptor::Inline { data, .. } => {
                assert!((1..=INLINE_MAX).contains(&data.len()), "INLINE length");
                b[13] = 1;
                b[15] = data.len() as u8;
                b[16..16 + data.len()].copy_from_slice(data);
            }
            Descriptor::Texts { frames, .. } => {
                b[13] = 2;
                b[15] = *frames;
            }
            Descriptor::Burst {
                profile,
                codewords,
                first_esi,
                info,
                ..
            } => {
                b[13] = 3;
                b[15] = *profile;
                b[16..18].copy_from_slice(&codewords.to_be_bytes());
                put24(&mut b[18..21], *first_esi);
                put_info(b, info);
            }
            Descriptor::Slices {
                frames,
                first_slice,
                info,
                ..
            } => {
                b[13] = 4;
                b[15] = *frames;
                put24(&mut b[18..21], *first_slice);
                put_info(b, info);
            }
        }
    }

    fn get(b: &[u8]) -> Result<Self, FrameError> {
        let object = b[14];
        Ok(match b[13] {
            0 => Descriptor::None,
            1 => {
                let len = b[15] as usize;
                if !(1..=INLINE_MAX).contains(&len) {
                    return Err(FrameError::Field);
                }
                Descriptor::Inline {
                    object,
                    data: b[16..16 + len].to_vec(),
                }
            }
            2 if (1..=TEXT_FRAMES_MAX).contains(&(b[15] as usize)) => Descriptor::Texts {
                object,
                frames: b[15],
            },
            3 => Descriptor::Burst {
                object,
                profile: b[15],
                codewords: u16::from_be_bytes([b[16], b[17]]),
                first_esi: get24(&b[18..21]),
                info: get_info(b),
            },
            4 => Descriptor::Slices {
                object,
                frames: b[15],
                first_slice: get24(&b[18..21]),
                info: get_info(b),
            },
            _ => return Err(FrameError::Field),
        })
    }
}

impl SFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![0; S_BYTES];
        let kind = match &self.body {
            SBody::Connect {
                call,
                attempt,
                round,
                report,
            } => {
                call.put(&mut b);
                b[19] = *attempt;
                report.put(&mut b[20..27]);
                b[27] = *round;
                CONNECT
            }
            SBody::Accept { call, report } => {
                call.put(&mut b);
                report.put(&mut b[20..27]);
                ACCEPT
            }
            SBody::Link(l) => {
                b[3] = l.tx_seq;
                b[4] = l.ack_seq;
                for (set, flag) in [(l.poll, POLL), (l.more, MORE), (l.follows, FOLLOWS)] {
                    b[5] |= if set { flag } else { 0 };
                }
                l.report.put(&mut b[6..13]);
                l.descriptor.put(&mut b);
                LINK
            }
            SBody::Disc { from, reason } => {
                from.put(&mut b[3..9]);
                b[9] = *reason as u8;
                DISC
            }
            SBody::DiscAck { from } => {
                from.put(&mut b[3..9]);
                DISC_ACK
            }
            SBody::Ident { from } => {
                from.put(&mut b[3..9]);
                IDENT
            }
        };
        seal(b, kind, self.tag)
    }

    /// Panics if `b` is not [`S_BYTES`] long.
    pub fn decode(b: &[u8]) -> Result<Self, FrameError> {
        assert_eq!(b.len(), S_BYTES, "S frame length");
        let (kind, tag) = open(b)?;
        let from = || Callsign::get(&b[3..9]);
        let body = match kind {
            CONNECT => SBody::Connect {
                call: Call::get(b)?,
                attempt: b[19],
                round: b[27],
                report: Report::get(&b[20..27]),
            },
            ACCEPT => SBody::Accept {
                call: Call::get(b)?,
                report: Report::get(&b[20..27]),
            },
            LINK => SBody::Link(Link {
                tx_seq: b[3],
                ack_seq: b[4],
                poll: b[5] & POLL != 0,
                more: b[5] & MORE != 0,
                follows: b[5] & FOLLOWS != 0,
                report: Report::get(&b[6..13]),
                descriptor: Descriptor::get(b)?,
            }),
            DISC => SBody::Disc {
                from: from()?,
                reason: match b[9] {
                    0 => Reason::Normal,
                    1 => Reason::Abort,
                    2 => Reason::LinkFailure,
                    3 => Reason::Overmodulated,
                    _ => return Err(FrameError::Field),
                },
            },
            DISC_ACK => SBody::DiscAck { from: from()? },
            IDENT => SBody::Ident { from: from()? },
            other => return Err(FrameError::Type(other)),
        };
        Ok(Self { tag, body })
    }
}

impl LFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![0; L_BYTES];
        let kind = match &self.body {
            LBody::Text {
                object,
                index,
                count,
                data,
            } => {
                assert!((1..=TEXT_MAX).contains(&data.len()), "TEXT length");
                b[3..7].copy_from_slice(&[*object, *index, *count, data.len() as u8]);
                b[7..7 + data.len()].copy_from_slice(data);
                TEXT
            }
            LBody::Slice {
                object,
                slice,
                data,
            } => {
                b[3] = *object;
                b[4..8].copy_from_slice(&slice.to_be_bytes());
                b[8..8 + SLICE_BYTES].copy_from_slice(data);
                SLICE
            }
        };
        seal(b, kind, self.tag)
    }

    /// Panics if `b` is not [`L_BYTES`] long.
    pub fn decode(b: &[u8]) -> Result<Self, FrameError> {
        assert_eq!(b.len(), L_BYTES, "L frame length");
        let (kind, tag) = open(b)?;
        let body = match kind {
            TEXT => {
                let (index, count, len) = (b[4], b[5], b[6] as usize);
                if !(1..=TEXT_MAX).contains(&len)
                    || index >= count
                    || count as usize > TEXT_FRAMES_MAX
                {
                    return Err(FrameError::Field);
                }
                LBody::Text {
                    object: b[3],
                    index,
                    count,
                    data: b[7..7 + len].to_vec(),
                }
            }
            SLICE => LBody::Slice {
                object: b[3],
                slice: get32(&b[4..8]),
                data: b[8..8 + SLICE_BYTES].to_vec(),
            },
            other => return Err(FrameError::Type(other)),
        };
        Ok(Self { tag, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_phy::ShortKind;

    fn call(s: &str) -> Callsign {
        s.parse().unwrap()
    }

    fn report() -> Report {
        Report {
            object: 7,
            need: 0x0102,
            profile: 23,
            mer_db: Some(14.25),
            level_db: -2.5,
            lead_in: Some(31),
        }
    }

    fn a_call() -> Call {
        Call {
            caller: call("HB9TOB-10"),
            called: call("F/HB9MM"),
            max_rate: MaxRate::Bd2667,
            max_keydown_s: 30,
            lead_in: 60,
            probe_segments: 5,
        }
    }

    fn link(descriptor: Descriptor) -> SBody {
        SBody::Link(Link {
            tx_seq: 200,
            ack_seq: 3,
            poll: true,
            more: false,
            follows: true,
            report: report(),
            descriptor,
        })
    }

    #[test]
    fn frame_lengths_are_those_of_the_physical_layer() {
        assert_eq!(S_BYTES, ShortKind::S.k_bytes());
        assert_eq!(L_BYTES, ShortKind::L.k_bytes());
        assert_eq!(2 * SLICE_BYTES, v5_link::object::OBJECT_T_BYTES);
        assert_eq!(PROFILE_SLICES, ShortKind::L.waveform().index);
    }

    #[test]
    fn callsigns() {
        for s in ["A", "HB9TOB", "HB9TOB-15", "F/HB9MM/P", "999999999"] {
            let c = call(s);
            assert_eq!(c.to_string(), s);
            let mut b = [0; 6];
            c.put(&mut b);
            assert_eq!(Callsign::get(&b), Ok(c));
        }
        assert_eq!(call("hb9tob"), call("HB9TOB"));
        for s in ["", "HB9TOB-150", "HB9 TOB", "HB9É"] {
            assert!(s.parse::<Callsign>().is_err(), "{s}");
        }
        // First character most significant: "A" = 1 * 40^8.
        let mut b = [0; 6];
        call("A").put(&mut b);
        assert_eq!(b, (40u64.pow(8)).to_be_bytes()[2..]);
        // Empty, a character after the end, digit 39, over 40^9.
        for v in [0, 1, 39 * 40u64.pow(8), 40u64.pow(9)] {
            assert_eq!(
                Callsign::get(&v.to_be_bytes()[2..]),
                Err(FrameError::Field),
                "{v}"
            );
        }
    }

    #[test]
    fn every_s_frame_round_trips() {
        let info = ObjectInfo {
            size: 65_535,
            crc32: 0xDEAD_BEEF,
        };
        let from = call("HB9TOB");
        let bodies = [
            SBody::Connect {
                call: a_call(),
                attempt: 2,
                round: 1,
                report: report(),
            },
            SBody::Accept {
                call: a_call(),
                report: report(),
            },
            link(Descriptor::None),
            link(Descriptor::Inline {
                object: 4,
                data: b"FF\r".to_vec(),
            }),
            link(Descriptor::Inline {
                object: 4,
                data: vec![9; INLINE_MAX],
            }),
            link(Descriptor::Texts {
                object: 5,
                frames: 16,
            }),
            link(Descriptor::Burst {
                object: 6,
                profile: 11,
                codewords: 321,
                first_esi: 0xABCDE,
                info,
            }),
            link(Descriptor::Slices {
                object: 6,
                frames: 33,
                first_slice: 77,
                info,
            }),
            SBody::Disc {
                from,
                reason: Reason::LinkFailure,
            },
            SBody::DiscAck { from },
            SBody::Ident { from },
        ];
        for body in bodies {
            let f = SFrame { tag: 0xCAFE, body };
            let b = f.encode();
            assert_eq!(b.len(), S_BYTES);
            assert_eq!(SFrame::decode(&b), Ok(f));
        }
    }

    #[test]
    fn every_l_frame_round_trips() {
        for body in [
            LBody::Text {
                object: 1,
                index: 15,
                count: 16,
                data: vec![0xA5; TEXT_MAX],
            },
            LBody::Slice {
                object: 2,
                slice: 70_000,
                data: vec![3; SLICE_BYTES],
            },
        ] {
            let f = LFrame { tag: 1, body };
            assert_eq!(LFrame::decode(&f.encode()), Ok(f));
        }
    }

    #[test]
    fn bytes_of_the_spec_tables() {
        let info = ObjectInfo {
            size: 0x010203,
            crc32: 0x0405_0607,
        };
        let f = SFrame {
            tag: 0x1234,
            body: link(Descriptor::Burst {
                object: 9,
                profile: 21,
                codewords: 0x0A0B,
                first_esi: 0x0C0D0E,
                info,
            }),
        };
        let b = f.encode();
        assert_eq!(b[..6], [0x13, 0x12, 0x34, 200, 3, 0b101]);
        // REPORT: 14.25 dB = 57 quarters, -2.5 dB = -5 halves.
        assert_eq!(b[6..13], [7, 1, 2, 23, 57, 251, 31]);
        assert_eq!(
            b[13..28],
            [3, 9, 21, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 1, 2, 3, 4, 5, 6, 7]
        );
        assert_eq!(b[28..34], [0; 6]);
    }

    #[test]
    fn report_values_that_do_not_fit_are_limited() {
        let r = Report {
            mer_db: Some(-3.0),
            level_db: 100.0,
            lead_in: Some(255),
            ..report()
        };
        let mut b = [0; 7];
        r.put(&mut b);
        let back = Report::get(&b);
        assert_eq!(back.mer_db, Some(0.0));
        assert_eq!(back.level_db, 63.5);
        assert_eq!(back.lead_in, Some(254));
        let none = Report {
            mer_db: None,
            lead_in: None,
            ..r
        };
        none.put(&mut b);
        assert_eq!((b[4], b[6]), (0xFF, 0xFF));
        assert_eq!(Report::get(&b).mer_db, None);
    }

    #[test]
    fn bad_frames_are_refused() {
        let good = SFrame {
            tag: 5,
            body: link(Descriptor::None),
        }
        .encode();
        for i in 0..S_BYTES * 8 {
            let mut b = good.clone();
            b[i / 8] ^= 1 << (i % 8);
            assert_eq!(SFrame::decode(&b), Err(FrameError::Crc), "bit {i}");
        }
        let resealed = |edit: fn(&mut Vec<u8>)| {
            let mut b = good.clone();
            edit(&mut b);
            let crc = crc16(&b[..S_BYTES - 2]);
            b[S_BYTES - 2..].copy_from_slice(&crc.to_be_bytes());
            SFrame::decode(&b)
        };
        assert_eq!(resealed(|b| b[0] = 0x23), Err(FrameError::Version(2)));
        assert_eq!(resealed(|b| b[0] = 0x18), Err(FrameError::Type(8)));
        assert_eq!(resealed(|b| b[2] = 0), Err(FrameError::Field));
        assert_eq!(resealed(|b| b[13] = 5), Err(FrameError::Field));
        // An INLINE longer than its field.
        assert_eq!(
            resealed(|b| {
                b[13] = 1;
                b[15] = 19;
            }),
            Err(FrameError::Field)
        );
        // Reserved bytes are ignored.
        assert!(resealed(|b| b[33] = 0xFF).is_ok());
    }
}

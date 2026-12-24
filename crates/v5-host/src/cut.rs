//! Where the byte stream of the host is cut into objects.
//!
//! An object goes on the air as one piece, so it should hold all the host
//! has to say before it waits for the peer. A pause of the host tells it for
//! the text lines. The messages of the Winlink exchange (B2F) are followed
//! block by block instead: a program may write them slowly, and the end of
//! the last one is known exactly. Their number is in the answer (`FS`) of the
//! peer to the proposals of the host (`F>`).
//!
//! Pure: times come from the caller (ms).

/// Pause that ends an object.
const PAUSE_MS: u64 = 150;
/// The same inside a message: the host is stuck, or this is no message.
const PAUSE_IN_MESSAGE_MS: u64 = 2000;
/// Longest line looked at.
const LINE_MAX: usize = 512;

const SOH: u8 = 1;
const STX: u8 = 2;
const EOT: u8 = 4;

/// Place in the blocks of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    /// The first byte of a block comes next.
    Start,
    /// Its length comes next.
    Length,
    /// This many bytes to go.
    Body(usize),
    /// The checksum that ends the message comes next.
    Checksum,
}

/// Last line of one direction, as far as received.
#[derive(Clone, Debug, Default)]
struct Line(Vec<u8>);

impl Line {
    /// The line that `b` ends.
    fn push(&mut self, b: u8) -> Option<Vec<u8>> {
        if b == b'\r' || b == b'\n' {
            return Some(std::mem::take(&mut self.0));
        }
        if self.0.len() < LINE_MAX {
            self.0.push(b);
        }
        None
    }
}

#[derive(Clone, Debug, Default)]
pub struct Cutter {
    gathered: Vec<u8>,
    last_byte: u64,
    host: Line,
    peer: Line,
    /// The host has made proposals, the peer has not answered.
    proposed: bool,
    /// Messages the host still has to send, and the place in the first.
    messages: Option<(usize, Block)>,
}

impl Cutter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes gathered and not yet given back in an object.
    pub fn gathered(&self) -> usize {
        self.gathered.len()
    }

    /// Bytes the host wrote; the objects they complete.
    pub fn from_host(&mut self, now: u64, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut objects = Vec::new();
        self.last_byte = now;
        for &b in bytes {
            self.gathered.push(b);
            match self.messages {
                Some((left, at)) => {
                    self.messages = match (at, b) {
                        (Block::Start, SOH | STX) => Some((left, Block::Length)),
                        (Block::Start, EOT) => Some((left, Block::Checksum)),
                        // Not a message after all.
                        (Block::Start, _) => None,
                        (Block::Length, 0) => Some((left, Block::Body(256))),
                        (Block::Length, n) => Some((left, Block::Body(n as usize))),
                        (Block::Body(1), _) => Some((left, Block::Start)),
                        (Block::Body(n), _) => Some((left, Block::Body(n - 1))),
                        (Block::Checksum, _) if left > 1 => Some((left - 1, Block::Start)),
                        (Block::Checksum, _) => {
                            objects.push(std::mem::take(&mut self.gathered));
                            None
                        }
                    }
                }
                None => {
                    if let Some(line) = self.host.push(b) {
                        self.proposed = line.starts_with(b"F>");
                        self.peer = Line::default();
                    }
                }
            }
        }
        objects
    }

    /// Bytes of the peer, on their way to the host.
    pub fn from_peer(&mut self, bytes: &[u8]) {
        for &b in bytes {
            let Some(line) = self.peer.push(b) else {
                continue;
            };
            if self.proposed && line.starts_with(b"FS") {
                self.proposed = false;
                let n = accepted(&line[2..]);
                self.messages = (n > 0).then_some((n, Block::Start));
            }
        }
    }

    /// When [`due`](Self::due) has something, if nothing comes before.
    pub fn deadline(&self) -> Option<u64> {
        let pause = if self.messages.is_some() {
            PAUSE_IN_MESSAGE_MS
        } else {
            PAUSE_MS
        };
        (!self.gathered.is_empty()).then_some(self.last_byte + pause)
    }

    /// The object that a pause of the host has ended.
    pub fn due(&mut self, now: u64) -> Option<Vec<u8>> {
        self.deadline().filter(|&d| d <= now)?;
        Some(std::mem::take(&mut self.gathered))
    }
}

/// Messages accepted by the answers of an `FS` line. An answer that asks for
/// a message from some place on is followed by digits.
fn accepted(answers: &[u8]) -> usize {
    answers
        .iter()
        .filter(|b| matches!(b.to_ascii_uppercase(), b'+' | b'Y' | b'H' | b'!' | b'A'))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message in blocks of `block` bytes.
    fn message(len: usize, block: usize) -> Vec<u8> {
        let title = b"Test\x000\x00";
        let mut out = vec![SOH, title.len() as u8];
        out.extend(title);
        // Bytes that look like block marks and lines.
        let data: Vec<u8> = (0..len)
            .map(|i| [EOT, b'\r', b'F', b'>', SOH][i % 5])
            .collect();
        for c in data.chunks(block) {
            out.extend([STX, c.len() as u8]);
            out.extend(c);
        }
        out.extend([EOT, 0x55]);
        out
    }

    fn proposals(c: &mut Cutter, now: u64, n: usize) {
        let mut text = "FC EM ABCDEFGHIJKL 5000 4000 0\r".repeat(n);
        text += "F> A1\r";
        assert!(c.from_host(now, text.as_bytes()).is_empty());
        assert_eq!(c.due(now + 149), None);
        assert_eq!(c.due(now + 150), Some(text.into_bytes()));
    }

    #[test]
    fn a_pause_ends_a_text() {
        let mut c = Cutter::new();
        assert_eq!(c.deadline(), None);
        c.from_host(0, b"[RMS Express-1.8.6.0-B2FHM$]\r");
        c.from_host(100, b"; HB9AK-4 DE HB9TOB\r");
        assert_eq!(c.deadline(), Some(250));
        assert_eq!(c.due(240), None);
        assert_eq!(c.due(250).unwrap().len(), 49);
        assert_eq!((c.due(9999), c.gathered()), (None, 0));
    }

    /// Whatever the pieces and the pauses between them, one object, at the
    /// last byte.
    #[test]
    fn messages_are_one_object() {
        for block in [125, 250] {
            for piece in [1, 127, 5000] {
                let mut c = Cutter::new();
                proposals(&mut c, 0, 3);
                c.from_peer(b";PM: HB9TOB\rFS +");
                c.from_peer(b"-Y\r");
                let mut all = message(3000, block);
                all.extend(message(700, block));
                let mut t = 1000;
                let mut got = Vec::new();
                for p in all.chunks(piece) {
                    assert!(got.is_empty());
                    assert_eq!(c.due(t), None);
                    got = c.from_host(t, p);
                    t += 1500;
                }
                assert_eq!(got, [all]);
                assert_eq!(c.deadline(), None);
                // Text again, and the next round.
                proposals(&mut c, t, 1);
            }
        }
    }

    #[test]
    fn refused_messages_and_resumed_ones() {
        let mut c = Cutter::new();
        proposals(&mut c, 0, 2);
        c.from_peer(b"FS N=\r");
        c.from_host(500, b"FF\r");
        assert_eq!(c.due(650), Some(b"FF\r".to_vec()));

        proposals(&mut c, 1000, 2);
        c.from_peer(b"FS !3000-\r");
        let m = message(300, 250);
        assert_eq!(c.from_host(2000, &m), [m]);
    }

    #[test]
    fn a_host_that_stops_or_does_something_else() {
        let mut c = Cutter::new();
        proposals(&mut c, 0, 1);
        c.from_peer(b"FS Y\r");
        let m = message(1000, 125);
        c.from_host(1000, &m[..500]);
        assert_eq!(c.due(2999), None);
        assert_eq!(c.due(3000).unwrap(), m[..500]);
        // The rest still ends where it ends.
        assert_eq!(c.from_host(4000, &m[500..]), [m[500..].to_vec()]);

        proposals(&mut c, 5000, 1);
        c.from_peer(b"FS Y\r");
        c.from_host(6000, b"*** error\r");
        assert_eq!(c.due(6150).unwrap(), b"*** error\r");
    }

    /// An `FS` that answers nothing, such as one inside a message.
    #[test]
    fn only_an_answer_counts() {
        let mut c = Cutter::new();
        c.from_peer(b"FS Y\r");
        c.from_host(0, b"FF\r");
        assert_eq!(c.deadline(), Some(150));
    }
}

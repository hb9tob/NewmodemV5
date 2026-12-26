//! Between the host ports and the link: what each side has to be told.
//! Pure, times in milliseconds.

use v5_arq::frame::Callsign;
use v5_host::{Command, Cutter, HostInput, Reply};
use v5_worker::{LinkEvent, LinkRequest};

/// A program that waits for the buffer to empty gives up after a minute
/// without news.
const BUFFER_EVERY_MS: u64 = 30_000;

/// Something to do.
#[derive(Clone, Debug)]
pub enum Out {
    Reply(Reply),
    Data(Vec<u8>),
    Link(LinkRequest),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Calling,
    Up,
}

pub struct Bridge {
    calls: Vec<Callsign>,
    listen: bool,
    state: State,
    cutter: Cutter,
    /// Bytes given to the link and not confirmed.
    buffer: usize,
    buffer_told: u64,
}

impl Bridge {
    pub fn new() -> Self {
        Self {
            calls: Vec::new(),
            listen: false,
            state: State::Idle,
            cutter: Cutter::new(),
            buffer: 0,
            buffer_told: 0,
        }
    }

    pub fn host(&mut self, now: u64, input: HostInput) -> Vec<Out> {
        let mut out = Vec::new();
        match input {
            HostInput::Command(_, c) => self.command(now, c, &mut out),
            HostInput::Data(bytes) if self.state == State::Up => {
                for object in self.cutter.from_host(now, &bytes) {
                    self.send(object, &mut out);
                }
                self.tell_buffer(now, &mut out);
            }
            HostInput::Data(_) => {}
            HostInput::Gone => {
                self.listen = false;
                out.push(self.listening());
                if self.state != State::Idle {
                    out.push(Out::Link(LinkRequest::Abort));
                }
            }
        }
        out
    }

    fn command(&mut self, now: u64, c: Option<Command>, out: &mut Vec<Out>) {
        let mut reply = Reply::Ok;
        match c {
            None => reply = Reply::Wrong,
            Some(Command::NoEffect) => {}
            Some(Command::Version) => {
                reply =
                    Reply::Version(concat!("NewModem V5 TNC ", env!("CARGO_PKG_VERSION")).into())
            }
            Some(Command::MyCall(calls)) => match calls.iter().map(|c| c.parse()).collect() {
                Ok(calls) => {
                    self.calls = calls;
                    out.push(self.listening());
                }
                Err(_) => reply = Reply::Wrong,
            },
            Some(Command::Listen(on)) => {
                self.listen = on;
                out.push(self.listening());
                if self.state != State::Idle {
                    self.disconnect(now, out);
                }
            }
            Some(Command::Connect { from, to }) => match (from.parse(), to.parse()) {
                (Ok(from), Ok(to)) if self.state == State::Idle => {
                    self.state = State::Calling;
                    out.push(Out::Link(LinkRequest::Connect { from, to }));
                }
                _ => reply = Reply::Wrong,
            },
            Some(Command::Disconnect) => self.disconnect(now, out),
            Some(Command::Abort) => out.push(Out::Link(LinkRequest::Abort)),
        }
        out.insert(0, Out::Reply(reply));
    }

    fn listening(&self) -> Out {
        let calls = if self.listen { &self.calls[..] } else { &[] };
        Out::Link(LinkRequest::Listen(calls.to_vec()))
    }

    /// Everything the host wrote goes first.
    fn disconnect(&mut self, now: u64, out: &mut Vec<Out>) {
        if let Some(object) = self.cutter.due(u64::MAX) {
            self.send(object, out);
            self.tell_buffer(now, out);
        }
        out.push(Out::Link(LinkRequest::Disconnect));
    }

    fn send(&mut self, object: Vec<u8>, out: &mut Vec<Out>) {
        self.buffer += object.len();
        out.push(Out::Link(LinkRequest::Send(object)));
    }

    fn tell_buffer(&mut self, now: u64, out: &mut Vec<Out>) {
        self.buffer_told = now;
        out.push(Out::Reply(Reply::Buffer(self.buffer)));
    }

    pub fn link(&mut self, now: u64, event: LinkEvent) -> Vec<Out> {
        let mut out = Vec::new();
        match event {
            LinkEvent::Called(_) => out.push(Out::Reply(Reply::Pending)),
            LinkEvent::Missed => out.push(Out::Reply(Reply::CancelPending)),
            LinkEvent::Connected { caller, called } => {
                self.state = State::Up;
                self.cutter = Cutter::new();
                self.buffer = 0;
                self.buffer_told = now;
                out.push(Out::Reply(Reply::Connected {
                    caller: caller.to_string(),
                    called: called.to_string(),
                }));
            }
            LinkEvent::Deliver(bytes) => {
                self.cutter.from_peer(&bytes);
                out.push(Out::Data(bytes));
            }
            LinkEvent::Confirmed(n) => {
                self.buffer = self.buffer.saturating_sub(n);
                self.tell_buffer(now, &mut out);
            }
            LinkEvent::Ended(_) => {
                if self.state != State::Idle {
                    self.state = State::Idle;
                    out.push(Out::Reply(Reply::Disconnected));
                }
            }
            LinkEvent::Ptt(on) => out.push(Out::Reply(Reply::Ptt(on))),
            LinkEvent::Busy(on) => out.push(Out::Reply(Reply::Busy(on))),
            LinkEvent::Failed(_) => {
                if self.state != State::Idle {
                    self.state = State::Idle;
                    out.push(Out::Reply(Reply::Disconnected));
                }
                out.push(Out::Reply(Reply::MissingSoundcard));
            }
            LinkEvent::Log(_)
            | LinkEvent::Status(_)
            | LinkEvent::Progress(_)
            | LinkEvent::Scope(_)
            | LinkEvent::InputPeak(_) => {}
        }
        out
    }

    /// When to call [`tick`](Self::tick) if nothing happens before.
    pub fn deadline(&self) -> Option<u64> {
        let told = self.buffer_told + BUFFER_EVERY_MS;
        (self.state == State::Up).then(|| self.cutter.deadline().map_or(told, |c| c.min(told)))
    }

    pub fn tick(&mut self, now: u64) -> Vec<Out> {
        let mut out = Vec::new();
        if self.state == State::Up {
            let object = self.cutter.due(now);
            let tell = object.is_some() || now >= self.buffer_told + BUFFER_EVERY_MS;
            if let Some(object) = object {
                self.send(object, &mut out);
            }
            if tell {
                self.tell_buffer(now, &mut out);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_arq::frame::Reason;
    use v5_arq::station::End;

    /// What goes out, one word or two each.
    fn told(out: Vec<Out>) -> String {
        let words = out.into_iter().map(|o| match o {
            Out::Reply(r) => r.to_string(),
            Out::Data(b) => format!("data {}", b.len()),
            Out::Link(LinkRequest::Send(b)) => format!("send {}", b.len()),
            Out::Link(LinkRequest::Listen(c)) => format!("listen {c:?}"),
            Out::Link(r) => format!("{r:?}").split(' ').next().unwrap().to_lowercase(),
        });
        words.collect::<Vec<_>>().join(", ")
    }

    fn command(b: &mut Bridge, line: &str) -> String {
        told(b.host(0, HostInput::Command(line.into(), Command::parse(line))))
    }

    fn up(b: &mut Bridge) {
        let connected = LinkEvent::Connected {
            caller: "HB9TOB".parse().unwrap(),
            called: "HB9TOB-2".parse().unwrap(),
        };
        let said = told(b.link(0, connected));
        assert_eq!(said, "CONNECTED HB9TOB HB9TOB-2 NARROW");
    }

    #[test]
    fn calls_and_listening() {
        let mut b = Bridge::new();
        assert_eq!(command(&mut b, "LISTEN ON"), "OK, listen []");
        assert_eq!(command(&mut b, "MYCALL HB9TOB"), "OK, listen [HB9TOB]");
        assert_eq!(command(&mut b, "MYCALL HB9TOB?"), "WRONG");
        assert_eq!(command(&mut b, "LISTEN OFF"), "OK, listen []");
        assert_eq!(command(&mut b, "CONNECT HB9TOB HB9TOB-2"), "OK, connect");
        assert_eq!(command(&mut b, "CONNECT HB9TOB HB9TOB-2"), "WRONG");
        up(&mut b);
        assert_eq!(command(&mut b, "DISCONNECT"), "OK, disconnect");
        let end = LinkEvent::Ended(End::Disconnected(Reason::Normal));
        assert_eq!(told(b.link(9, end)), "DISCONNECTED");
        assert_eq!(command(&mut b, "CONNECT HB9TOB HB9TOB-2"), "OK, connect");
        assert_eq!(told(b.host(0, HostInput::Gone)), "listen [], abort");
    }

    /// A host that stops writing while 7 of its blocks are in the buffer, as
    /// Pat does, gives a whole message without a pause.
    #[test]
    fn a_whole_message_from_a_careful_host() {
        let mut b = Bridge::new();
        up(&mut b);
        let text = b"FC EM ABCDEFGHIJKL 40000 30000 0\rF> 00\r";
        b.host(0, HostInput::Data(text.to_vec()));
        assert_eq!(b.deadline(), Some(150));
        assert_eq!(told(b.tick(150)), "send 39, BUFFER 39");
        assert_eq!(told(b.link(900, LinkEvent::Confirmed(39))), "BUFFER 0");
        assert_eq!(
            told(b.link(900, LinkEvent::Deliver(b"FS Y\r".to_vec()))),
            "data 5"
        );

        let mut blocks = vec![b"\x01\x04T\x000\x00".to_vec()];
        blocks.extend((0..240).map(|_| [&[2, 125][..], &[4; 125]].concat()));
        blocks.push(vec![4, 0]);
        let total: usize = blocks.iter().map(Vec::len).sum();
        let mut in_buffer = 0;
        for (i, block) in blocks.iter().enumerate() {
            assert!(in_buffer < 7 * 127, "the host is stuck");
            in_buffer += block.len();
            let out = b.host(1000, HostInput::Data(block.clone()));
            if i + 1 < blocks.len() {
                assert_eq!(told(out), "BUFFER 0");
                in_buffer = 0;
            } else {
                assert_eq!(told(out), format!("send {total}, BUFFER {total}"));
            }
        }
        assert_eq!(b.deadline(), Some(31_000));
        assert_eq!(told(b.tick(31_000)), format!("BUFFER {total}"));
    }

    #[test]
    fn the_last_bytes_go_before_the_end() {
        let mut b = Bridge::new();
        up(&mut b);
        b.host(0, HostInput::Data(b"FQ\r".to_vec()));
        assert_eq!(
            command(&mut b, "DISCONNECT"),
            "OK, send 3, BUFFER 3, disconnect"
        );
    }
}

//! Lines of the control port, each ended by a carriage return.

use std::fmt;

/// Callsigns `MYCALL` takes at most.
pub const MYCALL_MAX: usize = 5;

/// What the host asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Callsigns this station answers to, the first one being its own.
    MyCall(Vec<String>),
    /// Answer calls or not. Ends the session if there is one.
    Listen(bool),
    Connect {
        from: String,
        to: String,
    },
    /// Once everything was sent.
    Disconnect,
    Abort,
    Version,
    /// A setting of the modem this command set comes from, without object
    /// here: accepted, no effect.
    NoEffect,
}

impl Command {
    /// `None`: not a command this modem can carry out.
    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim().to_ascii_uppercase();
        let words: Vec<&str> = line.split_ascii_whitespace().collect();
        let own = |w: &&str| (*w).to_owned();
        Some(match words[..] {
            ["MYCALL", ref calls @ ..] if (1..=MYCALL_MAX).contains(&calls.len()) => {
                Self::MyCall(calls.iter().map(own).collect())
            }
            ["LISTEN", "ON"] | ["CHAT", "ON"] => Self::Listen(true),
            ["LISTEN", "OFF"] => Self::Listen(false),
            ["CONNECT", from, to] => Self::Connect {
                from: from.to_owned(),
                to: to.to_owned(),
            },
            ["DISCONNECT"] => Self::Disconnect,
            ["ABORT"] => Self::Abort,
            ["VERSION"] => Self::Version,
            ["CHAT", "OFF"]
            | ["COMPRESSION", "OFF" | "TEXT" | "FILES"]
            | ["PUBLIC" | "CWID", "ON" | "OFF"]
            | ["WINLINK" | "P2P", "SESSION"]
            | ["RETRIES", _]
            | ["BW500" | "BW2300" | "BW2750"] => Self::NoEffect,
            _ => return None,
        })
    }
}

/// What the modem says, [`fmt::Display`] being the line without its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Ok,
    Wrong,
    Version(String),
    Connected {
        caller: String,
        called: String,
    },
    Disconnected,
    /// A call is being answered.
    Pending,
    /// That call did not come up.
    CancelPending,
    Ptt(bool),
    Busy(bool),
    /// Bytes not yet confirmed by the peer.
    Buffer(usize),
    MissingSoundcard,
    IAmAlive,
}

impl fmt::Display for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let on = |b: bool| if b { "ON" } else { "OFF" };
        match self {
            Self::Ok => f.write_str("OK"),
            Self::Wrong => f.write_str("WRONG"),
            Self::Version(v) => write!(f, "VERSION {v}"),
            // The bandwidth is that of a voice channel.
            Self::Connected { caller, called } => write!(f, "CONNECTED {caller} {called} NARROW"),
            Self::Disconnected => f.write_str("DISCONNECTED"),
            Self::Pending => f.write_str("PENDING"),
            Self::CancelPending => f.write_str("CANCELPENDING"),
            Self::Ptt(b) => write!(f, "PTT {}", on(*b)),
            Self::Busy(b) => write!(f, "BUSY {}", on(*b)),
            Self::Buffer(n) => write!(f, "BUFFER {n}"),
            Self::MissingSoundcard => f.write_str("MISSING SOUNDCARD"),
            Self::IAmAlive => f.write_str("IAMALIVE"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_winlink_programs_send() {
        let connect = Command::Connect {
            from: "HB9TOB".into(),
            to: "HB9AK-4".into(),
        };
        for (line, want) in [
            ("MYCALL HB9TOB", Command::MyCall(vec!["HB9TOB".into()])),
            ("LISTEN ON", Command::Listen(true)),
            ("LISTEN OFF", Command::Listen(false)),
            ("CONNECT HB9TOB HB9AK-4", connect.clone()),
            ("connect hb9tob hb9ak-4 ", connect),
            ("DISCONNECT", Command::Disconnect),
            ("ABORT", Command::Abort),
            ("PUBLIC ON", Command::NoEffect),
            ("COMPRESSION TEXT", Command::NoEffect),
            ("BW2300", Command::NoEffect),
        ] {
            assert_eq!(Command::parse(line), Some(want), "{line}");
        }
    }

    #[test]
    fn what_this_modem_cannot_do() {
        for line in [
            "",
            "MYCALL",
            "CONNECT HB9TOB",
            "CONNECT HB9TOB HB9AK VIA HB9MM",
            "CQFRAME HB9TOB",
            "MYCALL A B C D E F",
        ] {
            assert_eq!(Command::parse(line), None, "{line}");
        }
    }
}

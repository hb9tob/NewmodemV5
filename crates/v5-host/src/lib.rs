//! Host ports of the connected mode (`docs/V5_CONNECTED_SPEC.md` section 9):
//! a control port and a data port, with the published VARA command set, so
//! that Winlink programs can drive the modem.
//!
//! - [`command`]: the lines of the control port;
//! - [`cut`]: where the byte stream of the host is cut into objects;
//! - [`server`]: the two TCP ports.

pub mod command;
pub mod cut;
pub mod server;

pub use command::{Command, Reply};
pub use cut::Cutter;
pub use server::{HostInput, HostServer};

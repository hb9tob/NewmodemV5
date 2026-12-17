//! Addresses of the Plutos already reached, kept for the life of the program.
//!
//! An mDNS name such as `pluto.local` takes seconds to resolve on Windows
//! (2.7 s measured) and the OS forgets the answer within seconds. Every
//! stream, live retune and un-key opens its own TCP connection, so each one
//! would pay that search again. The address that answered last is tried
//! first; the name is searched again only when it no longer answers.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

static BOOK: LazyLock<AddressBook> = LazyLock::new(AddressBook::default);

/// TCP connection to `host_port` (`host:port`), through the address that
/// answered last when there is one. `timeout` bounds each attempt.
pub(crate) fn connect(host_port: &str, timeout: Duration) -> io::Result<TcpStream> {
    BOOK.connect(host_port, timeout, |name| {
        Ok(name.to_socket_addrs()?.collect())
    })
}

#[derive(Default)]
struct AddressBook {
    known: Mutex<HashMap<String, SocketAddr>>,
}

impl AddressBook {
    fn known(&self) -> MutexGuard<'_, HashMap<String, SocketAddr>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn connect(
        &self,
        host_port: &str,
        timeout: Duration,
        resolve: impl Fn(&str) -> io::Result<Vec<SocketAddr>>,
    ) -> io::Result<TcpStream> {
        // The lock is never held across network I/O.
        let remembered = self.known().get(host_port).copied();
        let mut failure = None;
        if let Some(addr) = remembered {
            match TcpStream::connect_timeout(&addr, timeout) {
                Ok(stream) => return Ok(stream),
                Err(e) => {
                    self.known().remove(host_port);
                    failure = Some(e);
                }
            }
        }
        for addr in resolve(host_port)? {
            if Some(addr) == remembered {
                continue; // just tried
            }
            match TcpStream::connect_timeout(&addr, timeout) {
                Ok(stream) => {
                    self.known().insert(host_port.to_string(), addr);
                    return Ok(stream);
                }
                Err(e) => failure = Some(e),
            }
        }
        Err(failure
            .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the name has no address")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::net::TcpListener;

    const TIMEOUT: Duration = Duration::from_secs(2);

    fn server() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        (listener, addr)
    }

    #[test]
    fn the_name_is_searched_once() {
        let (_listener, addr) = server();
        let (book, searches) = (AddressBook::default(), Cell::new(0));
        for _ in 0..3 {
            let stream = book
                .connect("pluto.test:1", TIMEOUT, |_| {
                    searches.set(searches.get() + 1);
                    Ok(vec![addr])
                })
                .unwrap();
            assert_eq!(stream.peer_addr().unwrap(), addr);
        }
        assert_eq!(searches.get(), 1);
    }

    #[test]
    fn a_pluto_that_moved_is_found_again() {
        let (old, old_addr) = server();
        let book = AddressBook::default();
        book.connect("pluto.test:1", TIMEOUT, |_| Ok(vec![old_addr]))
            .unwrap();
        drop(old);
        let (_new, new_addr) = server();
        // The name may still list the dead address first.
        let stream = book
            .connect("pluto.test:1", TIMEOUT, |_| Ok(vec![old_addr, new_addr]))
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), new_addr);
        assert_eq!(book.known().get("pluto.test:1"), Some(&new_addr));
    }

    #[test]
    fn an_absent_pluto_is_an_error_and_is_not_remembered() {
        let (gone, addr) = server();
        let book = AddressBook::default();
        book.connect("pluto.test:1", TIMEOUT, |_| Ok(vec![addr]))
            .unwrap();
        drop(gone);
        assert!(book
            .connect("pluto.test:1", TIMEOUT, |_| Ok(vec![addr]))
            .is_err());
        assert!(book.known().is_empty());
        assert!(book
            .connect("pluto.test:1", TIMEOUT, |_| Ok(Vec::new()))
            .is_err());
    }
}

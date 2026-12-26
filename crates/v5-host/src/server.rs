//! The two TCP ports: control on `port`, data on `port + 1`. Each serves one
//! client, the last one that came. Both are free again once the server is
//! dropped.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::command::{Command, Reply};

const ALIVE: Duration = Duration::from_secs(60);
/// A host that does not read for this long is gone.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// Time to reach a port of this computer.
const WAKE_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest command line.
const LINE_MAX: usize = 256;

/// What comes from the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostInput {
    /// A line of the control port and what it asks, `None` if it is not
    /// something this modem does.
    Command(String, Option<Command>),
    Data(Vec<u8>),
    /// The control port has no client any more.
    Gone,
}

/// Client of a port, and its number: the reader of a former client must not
/// speak for the present one.
type Client = Arc<Mutex<(u64, Option<TcpStream>)>>;

pub struct HostServer {
    control: Client,
    data: Client,
    addrs: [SocketAddr; 2],
    closed: Arc<AtomicBool>,
    /// Threads that accept the clients, one per port.
    accepting: [Option<JoinHandle<()>>; 2],
    /// Ends the keep-alive thread when dropped.
    _alive: Sender<()>,
}

impl HostServer {
    /// Opens the ports; `input` is called from their threads.
    pub fn open(
        address: IpAddr,
        port: u16,
        input: impl Fn(HostInput) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let data_port = port.checked_add(1).ok_or(io::ErrorKind::InvalidInput)?;
        let input = Arc::new(input);
        let control = Client::default();
        let data = Client::default();

        let listener = TcpListener::bind((address, port))?;
        let data_listener = TcpListener::bind((address, data_port))?;
        let addrs = [listener.local_addr()?, data_listener.local_addr()?];
        let closed = Arc::new(AtomicBool::new(false));
        let i = Arc::clone(&input);
        let commands = serve(
            listener,
            Arc::clone(&closed),
            Arc::clone(&control),
            move |stream| {
                read_commands(stream, &*i);
            },
            {
                let i = Arc::clone(&input);
                move || i(HostInput::Gone)
            },
        );
        let bytes = serve(
            data_listener,
            Arc::clone(&closed),
            Arc::clone(&data),
            move |mut stream| {
                let mut buf = [0; 4096];
                while let Ok(n @ 1..) = stream.read(&mut buf) {
                    input(HostInput::Data(buf[..n].to_vec()));
                }
            },
            || {},
        );

        let (alive, stop) = mpsc::channel::<()>();
        let c = Arc::clone(&control);
        thread::spawn(move || {
            while stop.recv_timeout(ALIVE) == Err(RecvTimeoutError::Timeout) {
                write(&c, line(&Reply::IAmAlive).as_bytes());
            }
        });
        Ok(Self {
            control,
            data,
            addrs,
            closed,
            accepting: [Some(commands), Some(bytes)],
            _alive: alive,
        })
    }

    /// Addresses of the control and data ports.
    pub fn addrs(&self) -> [SocketAddr; 2] {
        self.addrs
    }

    /// Without a client, nothing happens.
    pub fn reply(&self, r: &Reply) {
        write(&self.control, line(r).as_bytes());
    }

    pub fn deliver(&self, bytes: &[u8]) {
        write(&self.data, bytes);
    }
}

impl Drop for HostServer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        for (addr, thread) in self.addrs.iter().zip(&mut self.accepting) {
            // A last client wakes the thread, which closes the port.
            let mut addr = *addr;
            if addr.ip().is_unspecified() {
                addr.set_ip(match addr.ip() {
                    IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
                    IpAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
                });
            }
            let woken = TcpStream::connect_timeout(&addr, WAKE_TIMEOUT).is_ok();
            if let Some(t) = thread.take().filter(|t| woken || t.is_finished()) {
                let _ = t.join();
            }
        }
        for client in [&self.control, &self.data] {
            if let Some(s) = client.lock().expect("client lock").1.take() {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }
}

fn line(r: &Reply) -> String {
    format!("{r}\r")
}

fn write(client: &Client, bytes: &[u8]) {
    let mut c = client.lock().expect("client lock");
    if let Some(s) = &mut c.1 {
        if s.write_all(bytes).is_err() {
            // Its reader sees the end.
            let _ = s.shutdown(Shutdown::Both);
            c.1 = None;
        }
    }
}

/// Accepts the clients of a port until `closed`. `read` returns when its client is gone,
/// `gone` is then called unless another client has taken its place.
fn serve(
    listener: TcpListener,
    closed: Arc<AtomicBool>,
    client: Client,
    read: impl Fn(TcpStream) + Send + Sync + 'static,
    gone: impl Fn() + Send + Sync + 'static,
) -> JoinHandle<()> {
    let calls = Arc::new((read, gone));
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if closed.load(Ordering::SeqCst) {
                return;
            }
            let _ = stream.set_nodelay(true);
            let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
            let Ok(reader) = stream.try_clone() else {
                continue;
            };
            let number = {
                let mut c = client.lock().expect("client lock");
                if let Some(old) = c.1.replace(stream) {
                    let _ = old.shutdown(Shutdown::Both);
                }
                c.0 += 1;
                c.0
            };
            let (client, calls) = (Arc::clone(&client), Arc::clone(&calls));
            thread::spawn(move || {
                (calls.0)(reader);
                let present = {
                    let mut c = client.lock().expect("client lock");
                    let present = c.0 == number;
                    if present {
                        c.1 = None;
                    }
                    present
                };
                if present {
                    (calls.1)();
                }
            });
        }
    })
}

fn read_commands(mut stream: TcpStream, input: &dyn Fn(HostInput)) {
    let mut buf = [0; 1024];
    let mut text = Vec::new();
    while let Ok(n @ 1..) = stream.read(&mut buf) {
        for &b in &buf[..n] {
            if b != b'\r' && b != b'\n' {
                if text.len() < LINE_MAX {
                    text.push(b);
                }
            } else if !text.is_empty() {
                let l = String::from_utf8_lossy(&std::mem::take(&mut text)).into_owned();
                let c = Command::parse(&l);
                input(HostInput::Command(l, c));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    const WAIT: Duration = Duration::from_secs(5);

    fn open() -> (HostServer, Receiver<HostInput>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let here = IpAddr::V4(Ipv4Addr::LOCALHOST);
        // A free pair of ports.
        for port in (42_000..60_000).step_by(2) {
            let tx = tx.lock().unwrap().clone();
            let tx = Mutex::new(tx);
            let input = move |i| {
                let _ = tx.lock().unwrap().send(i);
            };
            if let Ok(s) = HostServer::open(here, port, input) {
                return (s, rx);
            }
        }
        panic!("no free ports");
    }

    fn read(s: &mut TcpStream, n: usize) -> String {
        s.set_read_timeout(Some(WAIT)).unwrap();
        let mut b = vec![0; n];
        s.read_exact(&mut b).unwrap();
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn commands_data_and_replies() {
        let (server, rx) = open();
        let mut control = TcpStream::connect(server.addrs()[0]).unwrap();
        let mut data = TcpStream::connect(server.addrs()[1]).unwrap();
        control.write_all(b"LISTEN ON\rLIS").unwrap();
        control.write_all(b"TEN OFF\rNONSENSE\r").unwrap();
        let got = || rx.recv_timeout(WAIT).unwrap();
        let on = Some(Command::Listen(true));
        assert_eq!(got(), HostInput::Command("LISTEN ON".into(), on));
        let off = Some(Command::Listen(false));
        assert_eq!(got(), HostInput::Command("LISTEN OFF".into(), off));
        assert_eq!(got(), HostInput::Command("NONSENSE".into(), None));
        data.write_all(b"hello").unwrap();
        assert_eq!(got(), HostInput::Data(b"hello".to_vec()));

        server.reply(&Reply::Buffer(12));
        assert_eq!(read(&mut control, 10), "BUFFER 12\r");
        server.deliver(b"world");
        assert_eq!(read(&mut data, 5), "world");
    }

    /// The TNC starts again in the same program, its host still connected.
    #[test]
    fn the_ports_are_free_again() {
        let (server, _rx) = open();
        let [control, data] = server.addrs();
        let mut server = Some(server);
        for _ in 0..5 {
            let mut clients = [control, data].map(|a| TcpStream::connect(a).unwrap());
            clients[0].write_all(b"LISTEN ON\r").unwrap();
            thread::sleep(Duration::from_millis(20));
            drop(server.take());
            let mut b = [0; 1];
            clients[0].set_read_timeout(Some(WAIT)).unwrap();
            assert!(matches!(clients[0].read(&mut b), Ok(0) | Err(_)));
            let again = HostServer::open(control.ip(), control.port(), |_| {});
            server = Some(again.expect("the ports are free"));
        }
    }

    #[test]
    fn the_last_client_is_served() {
        let (server, rx) = open();
        let mut first = TcpStream::connect(server.addrs()[0]).unwrap();
        first.write_all(b"ABORT\r").unwrap();
        rx.recv_timeout(WAIT).unwrap();
        let mut second = TcpStream::connect(server.addrs()[0]).unwrap();
        second.write_all(b"ABORT\r").unwrap();
        let abort = HostInput::Command("ABORT".into(), Some(Command::Abort));
        // The end of the first is not that of the host.
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), abort);
        server.reply(&Reply::Ok);
        assert_eq!(read(&mut second, 3), "OK\r");
        drop(second);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), HostInput::Gone);
    }
}

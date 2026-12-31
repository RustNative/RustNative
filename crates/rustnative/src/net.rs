//! The sockets the command line listens on: one accept loop, one way to
//! read with a deadline, one limit on a client that does not read
//! ([`PacedStream`]), and what counts as this machine.
//!
//! Every server here (`serve static`, `dev web`'s proxy, the emulators,
//! `dev-agent`) goes through [`serve`], so a client that connects and says
//! nothing, or stops reading, holds one of a fixed number of threads for a
//! fixed time and never the server.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustnative_core::pace::{MIN_SEND_RATE, PacedStream, WRITE_WINDOW};

use crate::error::{Error, Result};

/// How long a request's head may take to arrive.
pub const HEAD_WITHIN: Duration = Duration::from_secs(10);
/// How long a request's body may take to arrive.
pub const BODY_WITHIN: Duration = Duration::from_secs(120);
/// The longest head read.
pub const HEAD_LIMIT: usize = 64 * 1024;

/// How many connections are answered at once; the next waits its turn.
const CONNECTIONS: usize = 256;

/// How many connections are being answered.
#[derive(Default)]
struct Slots {
    taken: Mutex<usize>,
    freed: Condvar,
}

struct Slot<'a>(&'a Slots);

impl Slots {
    fn take(&self) -> Slot<'_> {
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        while *taken >= CONNECTIONS {
            taken = self.freed.wait(taken).unwrap_or_else(PoisonError::into_inner);
        }
        *taken += 1;
        Slot(self)
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *self.0.taken.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.freed.notify_one();
    }
}

/// Answers each connection to `listener` with `handle`, on a thread of its
/// own: until the process is stopped or, with `requests`, after that many
/// (once all of them are answered); or until the listener itself is unusable,
/// which is said. A client that does not read what it is sent is cut off.
pub fn serve(listener: &TcpListener, requests: Option<usize>, handle: impl Fn(PacedStream) + Sync) {
    serve_at((WRITE_WINDOW, MIN_SEND_RATE), listener, requests, handle);
}

/// [`serve`], with the window a client's reading is judged in and the bytes a
/// second it must read.
fn serve_at(
    (window, rate): (Duration, u64),
    listener: &TcpListener,
    requests: Option<usize>,
    handle: impl Fn(PacedStream) + Sync,
) {
    let (slots, handle) = (Slots::default(), &handle);
    std::thread::scope(|scope| {
        let mut served = 0;
        while requests.is_none_or(|limit| served < limit) {
            let stream = match rustnative_core::listen::accept_blocking(listener) {
                Ok((stream, _)) => stream,
                Err(error) => {
                    rustnative_core::log::error(&format!(
                        "error: no more connections are accepted: {error}"
                    ));
                    break;
                }
            };
            served += 1;
            let Ok(stream) = PacedStream::with_pace(stream, window, rate) else { continue };
            let slot = slots.take();
            let spawned = std::thread::Builder::new().spawn_scoped(scope, move || {
                handle(stream);
                drop(slot);
            });
            if let Err(error) = spawned {
                rustnative_core::log::error(&format!("warning: a connection was dropped: {error}"));
            }
        }
    });
}

/// A connection read against one deadline, however slowly it sends.
pub struct Timed<'a> {
    stream: &'a PacedStream,
    until: Instant,
}

impl<'a> Timed<'a> {
    /// Reads from `stream` for at most `within` from now.
    pub fn new(stream: &'a PacedStream, within: Duration) -> Self {
        Self { stream, until: Instant::now() + within }
    }
}

impl Read for Timed<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        let mut stream = self.stream;
        stream.read(buffer)
    }
}

/// Reads up to and including `end`; `None` when it does not come within
/// `limit` bytes and `within`, or the connection closes first.
pub fn read_until(
    stream: &PacedStream,
    end: &[u8],
    limit: usize,
    within: Duration,
) -> Option<Vec<u8>> {
    let mut timed = Timed::new(stream, within);
    let mut read = Vec::new();
    let mut byte = [0u8; 1];
    while !read.ends_with(end) {
        if read.len() >= limit || timed.read(&mut byte).ok()? == 0 {
            return None;
        }
        read.push(byte[0]);
    }
    Some(read)
}

/// Reads exactly `length` bytes; `None` when they do not all come within
/// `within`. Memory is taken as they arrive, not as `length` promises.
pub fn read_body(stream: &PacedStream, length: u64, within: Duration) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    Timed::new(stream, within).take(length).read_to_end(&mut body).ok()?;
    (u64::try_from(body.len()) == Ok(length)).then_some(body)
}

/// Ends an exchange whose request was answered before all of it was read:
/// reads and drops what still comes, for a while. A connection closed over
/// unread bytes is reset, and the client can lose the answer to that.
pub fn drain(stream: &PacedStream) {
    const WITHIN: Duration = Duration::from_secs(2);
    const LIMIT: u64 = 64 * 1024 * 1024;
    if stream.shutdown(Shutdown::Write).is_ok() {
        // However it ends, the exchange is over.
        drop(std::io::copy(&mut Timed::new(stream, WITHIN).take(LIMIT), &mut std::io::sink()));
    }
}

/// Connects to `address`, for writing as [`serve`]'s clients are written to.
pub fn connect(address: SocketAddr) -> std::io::Result<PacedStream> {
    TcpStream::connect(address).and_then(PacedStream::new)
}

/// Passes bytes both ways between `client` and `server`, however long either
/// is silent, until the server is done or either stops reading. A client that
/// has sent all it had is still answered.
pub fn tunnel(client: &PacedStream, server: &PacedStream) {
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            if pass(client, server, &over) == Passed::Unread {
                over.store(true, Ordering::Relaxed);
            }
            // It fails on a connection that is closed already.
            drop(server.shutdown(Shutdown::Write));
        });
        pass(server, client, &over);
        // Else what the client sent before is still passed on (Linux).
        over.store(true, Ordering::Relaxed);
        drop(client.shutdown(Shutdown::Both));
    });
}

/// How one direction of a [`tunnel`] ended.
#[derive(PartialEq, Eq)]
enum Passed {
    /// All of it went over, or a side is gone.
    Done,
    /// The side it went to was cut off, for it does not read.
    Unread,
}

/// Copies `from` to `to` until either closes, `to` is cut off, or the tunnel
/// is `over`.
fn pass(mut from: &PacedStream, mut to: &PacedStream, over: &AtomicBool) -> Passed {
    /// How long the tunnel may be over before this sees it: on Windows, to
    /// shut a socket does not wake the thread that waits for it.
    const LOOK: Duration = Duration::from_secs(1);
    let mut piece = vec![0; 64 * 1024];
    while !over.load(Ordering::Relaxed) {
        match from.wait_to_read(LOOK) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => break,
        }
        let Ok(length @ 1..) = from.read(&mut piece) else { break };
        if let Err(error) = to.write_all(piece.get(..length).unwrap_or_default()) {
            if error.kind() == std::io::ErrorKind::TimedOut {
                return Passed::Unread;
            }
            break;
        }
    }
    Passed::Done
}

/// Writes `line` and a line break.
pub fn write_line(mut stream: &PacedStream, line: &str) -> std::io::Result<()> {
    stream.write_all(format!("{line}\n").as_bytes())
}

/// Refuses an address other machines can reach, for a protocol that sends
/// its token in the clear.
///
/// # Errors
///
/// [`Error::Usage`], with how to reach the machine instead.
pub fn loopback_only(address: SocketAddr, flag: &str) -> Result<()> {
    if address.ip().is_loopback() {
        return Ok(());
    }
    let port = address.port();
    Err(Error::Usage(format!(
        "{flag} {address} is not a loopback address, and what is sent there is not encrypted: \
         forward the port over SSH (`ssh -L {port}:127.0.0.1:{port} <host>`) and use \
         127.0.0.1:{port}"
    )))
}

/// The token in the environment variable `variable`: a command line is
/// visible to every program on the machine, so a token is never an argument.
///
/// # Errors
///
/// [`Error::Usage`] when it is not set, or is empty.
pub fn token_in(variable: &str) -> Result<String> {
    std::env::var(variable)
        .ok()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| Error::Usage(format!("put the token in the environment as {variable}")))
}

/// Whether `host` — a `Host` header's value — names this machine's
/// loopback: what a page on another site cannot make a browser send, even
/// with a name of its own that resolves here (DNS rebinding).
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            name
        }
        _ => host,
    };
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|known| name.eq_ignore_ascii_case(known))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A client's end of a connection, and the server's.
    pub fn pair() -> (TcpStream, PacedStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (client, PacedStream::new(listener.accept().unwrap().0).unwrap())
    }

    /// What `handle` gives for one connection of a server that judges its
    /// client's reading in windows of half a second, while `client` has the
    /// other end.
    fn served<T: Send>(
        rate: u64,
        handle: impl Fn(PacedStream) -> T + Sync,
        client: impl FnOnce(TcpStream),
    ) -> T {
        served_in((Duration::from_millis(500), rate), handle, client)
    }

    /// [`served`], with the window and the rate.
    fn served_in<T: Send>(
        pace: (Duration, u64),
        handle: impl Fn(PacedStream) -> T + Sync,
        client: impl FnOnce(TcpStream),
    ) -> T {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (told, outcome) = std::sync::mpsc::channel();
        let handle = &handle;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                serve_at(pace, &listener, Some(1), |stream| {
                    told.send(handle(stream)).unwrap();
                });
            });
            client(TcpStream::connect(address).unwrap());
        });
        outcome.recv().unwrap()
    }

    // Windows takes one write of any size whole: no time limit on it ever began,
    // and the machine held all that the client did not read.
    #[test]
    fn a_client_that_reads_nothing_is_cut_off_from_an_answer_of_any_size() {
        let all = vec![7; 64 << 20];
        let (wait, waiting) = std::sync::mpsc::channel::<()>();
        let sent = served(
            MIN_SEND_RATE,
            |mut stream| {
                let sent = stream.write_all(&all);
                wait.send(()).unwrap();
                sent
            },
            |_client| waiting.recv_timeout(WRITE_WINDOW).expect("the write ends"),
        );
        assert_eq!(sent.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }

    // The limit is on each window of waiting, not on the whole answer, which
    // takes this client several. Linux wakes the writer only once a large part of
    // what waits has been read, every 300 to 370 ms for this client and now and
    // then after more than 500: the window must be long beside that.
    #[test]
    fn a_client_that_reads_steadily_gets_all_of_an_answer_however_slowly() {
        let all: Vec<u8> = (0_u8..251).cycle().take(16 << 20).collect();
        let mut got = vec![0; all.len()];
        let sent = served_in(
            (Duration::from_secs(2), MIN_SEND_RATE),
            |mut stream| stream.write_all(&all),
            |mut client| {
                for part in got.chunks_mut(64 << 10) {
                    client.read_exact(part).unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                }
                assert_eq!(client.read(&mut [0]).unwrap(), 0, "nothing after it");
            },
        );
        sent.unwrap();
        assert!(got == all, "every byte once, in its place");
    }

    // What is passed on is bounded as an answer is: the end that does not read
    // ends the tunnel, and the other end is told.
    #[test]
    fn a_tunnel_ends_when_its_client_reads_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (ended, end) = std::sync::mpsc::channel::<()>();
        served(
            MIN_SEND_RATE,
            |stream| {
                tunnel(&stream, &connect(address).unwrap());
                ended.send(()).unwrap();
            },
            |_client| {
                let mut server = listener.accept().unwrap().0;
                server.set_write_timeout(Some(WRITE_WINDOW)).unwrap();
                // In pieces, or Windows takes it all here already.
                let part = vec![7; 64 << 10];
                let stopped = (0..1024).any(|_| server.write_all(&part).is_err());
                assert!(stopped, "64 MiB went to a client that read none");
                drop(server);
                end.recv_timeout(WRITE_WINDOW).expect("the tunnel ends");
            },
        );
    }

    // The other way about: the end that keeps still is the server's.
    #[test]
    fn a_tunnel_ends_when_its_server_reads_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (window, address) = (Duration::from_millis(500), listener.local_addr().unwrap());
        let (ended, end) = std::sync::mpsc::channel::<()>();
        served(
            MIN_SEND_RATE,
            |stream| {
                let server = connect(address).unwrap().at_pace(window, MIN_SEND_RATE).unwrap();
                tunnel(&stream, &server);
                ended.send(()).unwrap();
            },
            |mut client| {
                let _server = listener.accept().unwrap().0;
                client.set_write_timeout(Some(WRITE_WINDOW)).unwrap();
                let part = vec![7; 64 << 10];
                let stopped = (0..1024).any(|_| client.write_all(&part).is_err());
                assert!(stopped, "64 MiB went to a server that read none");
                end.recv_timeout(WRITE_WINDOW).expect("the tunnel ends");
            },
        );
    }

    // Linux alone gives what came before a connection was shut to who reads it
    // after. The server has sent all it had, and still reads.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_tunnel_passes_on_no_more_once_its_server_is_done() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let left = served(
            MIN_SEND_RATE,
            |mut stream| {
                tunnel(&stream, &connect(address).unwrap());
                stream.read(&mut [0])
            },
            |mut client| {
                let mut server = listener.accept().unwrap().0;
                // Until every buffer on the way is full.
                client.set_write_timeout(Some(Duration::from_millis(500))).unwrap();
                let part = vec![7; 64 << 10];
                let full = (0..1024).any(|_| client.write_all(&part).is_err());
                assert!(full, "64 MiB went to a server that read none");
                server.shutdown(Shutdown::Write).unwrap();
                // The tunnel is over once its client hears so.
                assert_eq!(client.read(&mut [0]).unwrap(), 0);
                std::io::copy(&mut server, &mut std::io::sink()).unwrap();
            },
        );
        assert_eq!(left.unwrap(), 1, "all that the client had sent was passed on");
    }

    // A page's live connection is silent for minutes; and a client that sent
    // all of its request, and says so, still waits for the answer.
    #[test]
    fn a_tunnel_outlasts_silence_and_the_end_of_what_its_client_sends() {
        let silence = || std::thread::sleep(Duration::from_millis(1500));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        served(
            MIN_SEND_RATE,
            |stream| tunnel(&stream, &connect(address).unwrap()),
            |mut client| {
                let mut server = listener.accept().unwrap().0;
                silence();
                client.write_all(b"asked").unwrap();
                client.shutdown(Shutdown::Write).unwrap();
                let mut asked = Vec::new();
                server.read_to_end(&mut asked).unwrap();
                silence();
                server.write_all(b"answered").unwrap();
                drop(server);
                let mut answered = Vec::new();
                client.read_to_end(&mut answered).unwrap();
                assert_eq!((&*asked, &*answered), (&b"asked"[..], &b"answered"[..]));
            },
        );
    }

    // L10-F23, L10-F13: a client that drips never holds a thread past the
    // deadline, though each byte arrives well inside it.
    #[test]
    fn a_dripping_client_is_given_up_on_at_the_deadline() {
        let (mut client, server) = pair();
        let dripping = std::thread::spawn(move || {
            for _ in 0..200 {
                if client.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let started = Instant::now();
        assert_eq!(read_until(&server, b"\n", 1024, Duration::from_millis(200)), None);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        drop(server);
        dripping.join().unwrap();
    }

    // L10-F8: a promised length is not an allocation, and a short body is
    // not a body.
    #[test]
    fn a_body_shorter_than_promised_is_none() {
        let (mut client, server) = pair();
        client.write_all(b"abc").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        assert_eq!(read_body(&server, u64::MAX, Duration::from_secs(5)), None);
        let (mut client, server) = pair();
        client.write_all(b"abcdef").unwrap();
        assert_eq!(read_body(&server, 3, Duration::from_secs(5)).unwrap(), b"abc");
    }

    // L10-F3: one connection that says nothing does not stop the next.
    #[test]
    fn a_silent_connection_does_not_hold_up_the_next() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            serve(&listener, Some(2), |stream| {
                if let Some(line) = read_until(&stream, b"\n", 64, HEAD_WITHIN) {
                    write_line(&stream, String::from_utf8_lossy(&line).trim()).unwrap();
                }
            });
        });
        let silent = TcpStream::connect(address).unwrap();
        let talking = connect(address).unwrap();
        write_line(&talking, "hello").unwrap();
        let answer = read_until(&talking, b"\n", 64, Duration::from_secs(5));
        assert_eq!(answer.unwrap(), b"hello\n");
        drop(silent);
        server.join().unwrap();
    }

    // E5: what a browser says when the page is this machine's own.
    #[test]
    fn only_loopback_names_are_this_machine() {
        for host in ["localhost", "LOCALHOST:3000", "127.0.0.1:80", "[::1]", "[::1]:3000"] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in
            ["", "evil.example", "localhost.evil.example", "127.0.0.1.evil.example:3000", "::1"]
        {
            assert!(!is_loopback_host(host), "{host}");
        }
        assert!(loopback_only("127.0.0.1:1".parse().unwrap(), "--listen").is_ok());
        assert!(loopback_only("0.0.0.0:1".parse().unwrap(), "--listen").is_err());
    }
}

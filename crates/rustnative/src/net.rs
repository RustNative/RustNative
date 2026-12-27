//! The sockets the command line listens on: one accept loop, one way to
//! read with a deadline, and what counts as this machine.
//!
//! Every server here (`serve static`, `dev web`'s proxy, the emulators,
//! `dev-agent`) goes through [`serve`], so a client that connects and says
//! nothing, or stops reading, holds one of a fixed number of threads for a
//! fixed time and never the server.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

/// How long a request's head may take to arrive.
pub const HEAD_WITHIN: Duration = Duration::from_secs(10);
/// How long a request's body may take to arrive.
pub const BODY_WITHIN: Duration = Duration::from_secs(120);
/// The longest head read.
pub const HEAD_LIMIT: usize = 64 * 1024;

/// How long one write may wait for a client that has stopped reading.
const WRITE_WITHIN: Duration = Duration::from_secs(10);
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
/// which is said.
pub fn serve(listener: &TcpListener, requests: Option<usize>, handle: impl Fn(TcpStream) + Sync) {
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
            if stream.set_write_timeout(Some(WRITE_WITHIN)).is_err() {
                continue;
            }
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
    stream: &'a TcpStream,
    until: Instant,
}

impl<'a> Timed<'a> {
    /// Reads from `stream` for at most `within` from now.
    pub fn new(stream: &'a TcpStream, within: Duration) -> Self {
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
    stream: &TcpStream,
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
pub fn read_body(stream: &TcpStream, length: u64, within: Duration) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    Timed::new(stream, within).take(length).read_to_end(&mut body).ok()?;
    (u64::try_from(body.len()) == Ok(length)).then_some(body)
}

/// Ends an exchange whose request was answered before all of it was read:
/// reads and drops what still comes, for a while. A connection closed over
/// unread bytes is reset, and the client can lose the answer to that.
pub fn drain(stream: &TcpStream) {
    const WITHIN: Duration = Duration::from_secs(2);
    const LIMIT: u64 = 64 * 1024 * 1024;
    if stream.shutdown(Shutdown::Write).is_ok() {
        // However it ends, the exchange is over.
        drop(std::io::copy(&mut Timed::new(stream, WITHIN).take(LIMIT), &mut std::io::sink()));
    }
}

/// Passes bytes both ways between `client` and `server` until either is
/// done.
pub fn tunnel(client: &TcpStream, server: &TcpStream) {
    // The deadlines were for the request; what follows may be a stream with
    // long silences.
    if client.set_read_timeout(None).is_err() || server.set_read_timeout(None).is_err() {
        return;
    }
    std::thread::scope(|scope| {
        scope.spawn(|| pass(client, server, Shutdown::Write));
        pass(server, client, Shutdown::Both);
    });
}

/// Copies `from` to `to` until either closes, then shuts `to` down.
fn pass(mut from: &TcpStream, mut to: &TcpStream, how: Shutdown) {
    let copied = std::io::copy(&mut from, &mut to);
    // Either call fails when a side has already closed, which is the end
    // this waits for.
    drop((copied, to.shutdown(how)));
}

/// Writes `line` and a line break.
pub fn write_line(mut stream: &TcpStream, line: &str) -> std::io::Result<()> {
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
mod tests {
    use super::*;

    /// A connection's two ends.
    pub fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (client, listener.accept().unwrap().0)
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
        let talking = TcpStream::connect(address).unwrap();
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

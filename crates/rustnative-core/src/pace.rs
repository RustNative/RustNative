//! How long a server waits for a client that does not read what it is sent:
//! one rule for every listener here. The time writes spend waiting on the
//! peer is counted in windows of `limit`; a window in which the peer took
//! fewer than `floor` bytes ends the connection. So a client that reads
//! nothing, or a byte now and then, is cut off, one that reads fast enough is
//! not, however large the answer, and time with nothing to write never counts.
//!
//! What counts is what our own system takes from us, not what the peer has
//! received. Linux takes it in lumps, once about a third of the connection's
//! send buffer is free, so a window can pass between two of them: a client
//! that reads at a few times the floor can be cut off there. Measured on Ubuntu
//! with the default limit, over slowed lines of 5, 8 and 16 KiB a second:
//! `WriteDeadline`, in the listener of `rustnative-server`, cut off 13 of 20, 6
//! of 24 and 2 of 24; [`PacedStream`], in `rustnative serve static`, 4 of 22 and
//! none of the faster ones. A program on the same machine that read at one of
//! these speeds was cut off by both every time, and by [`PacedStream`] also one
//! that read 28 KiB a second, but not one that read 48. (A model of the limit,
//! not a server, had given other figures, none cut off by `WriteDeadline` at 5
//! KiB a second among them.)
//!
//! [`PacedStream`] keeps it for a blocking socket, and `listen::WriteDeadline`
//! (feature `listen`) for an asynchronous one.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use crate::lock::Lock;

/// The window a peer's reading is judged in, unless a server is told
/// otherwise.
pub const WRITE_WINDOW: Duration = Duration::from_secs(30);

/// The fewest bytes a second a peer must take while the server waits on it,
/// unless a server is told otherwise.
pub const MIN_SEND_RATE: u64 = 4096;

/// The least and the most handed to the system in one write. Windows takes a
/// write of any size whole while its own buffer has room, and keeps in memory
/// what the peer does not: such a write never waits, so the time it takes the
/// peer was never counted, and a peer that reads nothing made the machine hold
/// all of it.
const PIECES: (usize, usize) = (4 * 1024, 64 * 1024);

/// The shortest time limit given to a socket, which takes none of zero.
const LEAST: Duration = Duration::from_millis(1);

/// What a peer has taken in the window it is judged in.
#[derive(Debug)]
pub(crate) struct Pace {
    limit: Duration,
    floor: u64,
    piece: usize,
    /// Bytes the peer took in this window.
    taken: u64,
    /// Waiting counted in this window.
    waited: Duration,
}

impl Pace {
    /// A peer must take `rate` bytes a second in each window of `limit` that
    /// writes wait for it: at least one byte in all.
    pub(crate) fn new(limit: Duration, rate: u64) -> Self {
        // At least one byte: a peer that takes nothing is always too slow.
        let floor =
            u64::try_from(u128::from(rate) * limit.as_millis() / 1000).unwrap_or(u64::MAX).max(1);
        // Several to a window: a peer is seen to read only as pieces leave, and
        // one that is just fast enough must be seen in every window.
        let piece = usize::try_from(floor / 4).unwrap_or(usize::MAX).clamp(PIECES.0, PIECES.1);
        Self { limit, floor, piece, taken: 0, waited: Duration::ZERO }
    }

    /// The most handed on in one write.
    #[cfg(feature = "listen")]
    pub(crate) const fn piece(&self) -> usize {
        self.piece
    }

    /// What is left of the window.
    #[cfg(feature = "listen")]
    pub(crate) const fn left(&self) -> Duration {
        self.limit.saturating_sub(self.waited)
    }

    /// The peer took `written` bytes, and was waited for as long as `waited`:
    /// an error when that ends a window in which it took too little.
    pub(crate) fn count(&mut self, written: usize, waited: Duration) -> io::Result<()> {
        self.taken = self.taken.saturating_add(u64::try_from(written).unwrap_or(u64::MAX));
        self.waited += waited;
        if self.waited < self.limit {
            return Ok(());
        }
        if self.taken < self.floor {
            return Err(not_reading());
        }
        (self.taken, self.waited) = (0, Duration::ZERO);
        Ok(())
    }
}

fn not_reading() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the peer is not reading its response")
}

/// A blocking connection whose writes fail once the peer takes too little over
/// a window of waiting, and from then on. The socket itself cannot be had from
/// it, so nothing is written past the limit.
///
/// Reads are the socket's own; [`Self::set_read_timeout`] bounds them.
#[derive(Debug)]
pub struct PacedStream {
    stream: TcpStream,
    /// `None` once the peer was cut off.
    pace: Lock<Option<Pace>>,
}

impl PacedStream {
    /// `stream`, with the limit every listener here has: [`MIN_SEND_RATE`] in
    /// each [`WRITE_WINDOW`].
    ///
    /// # Errors
    ///
    /// The socket takes no time limit.
    pub fn new(stream: TcpStream) -> io::Result<Self> {
        Self::with_pace(stream, WRITE_WINDOW, MIN_SEND_RATE)
    }

    /// `stream`, whose peer must take `rate` bytes a second in each window of
    /// `limit` (a millisecond at least) that writes wait for it: at least one
    /// byte in all.
    ///
    /// # Errors
    ///
    /// The socket takes no time limit.
    pub fn with_pace(stream: TcpStream, limit: Duration, rate: u64) -> io::Result<Self> {
        let limit = limit.max(LEAST);
        unless_shut(stream.set_write_timeout(Some(limit)))?;
        Ok(Self { stream, pace: Lock::new(Some(Pace::new(limit, rate))) })
    }

    /// The same connection, held to `rate` bytes a second in windows of
    /// `limit` from here on.
    ///
    /// # Errors
    ///
    /// As [`Self::with_pace`].
    pub fn at_pace(self, limit: Duration, rate: u64) -> io::Result<Self> {
        Self::with_pace(self.stream, limit, rate)
    }

    /// How long one read may wait, a millisecond at least; `None` for as long
    /// as it takes.
    ///
    /// # Errors
    ///
    /// The socket refuses it.
    pub fn set_read_timeout(&self, within: Option<Duration>) -> io::Result<()> {
        unless_shut(self.stream.set_read_timeout(within.map(|within| within.max(LEAST))))
    }

    /// Waits at most `within` for a read to have something: bytes, or the end
    /// of what the peer sends. `false` when nothing came. The next read finds
    /// what came, whenever it did: on Windows a read that runs out of time can
    /// lose what comes just then, and this takes nothing. It sets the time
    /// limit of reads to `within`.
    ///
    /// # Errors
    ///
    /// The connection is gone.
    pub fn wait_to_read(&self, within: Duration) -> io::Result<bool> {
        self.set_read_timeout(Some(within))?;
        match self.stream.peek(&mut [0]) {
            Ok(_) => Ok(true),
            Err(error) if ran_out(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The peer's address.
    ///
    /// # Errors
    ///
    /// The connection is gone.
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.stream.peer_addr()
    }

    /// Shuts one or both directions.
    ///
    /// # Errors
    ///
    /// The connection is already gone.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        self.stream.shutdown(how)
    }

    /// Whether the peer is still there, as far as can be told without waiting
    /// or reading anything.
    ///
    /// The socket does not wait while this looks: a read in another thread at
    /// that moment can fail with [`io::ErrorKind::WouldBlock`].
    #[must_use]
    pub fn is_connected(&self) -> bool {
        // Held, so that no write meets a socket that does not wait.
        let _pace = self.pace.lock();
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let there = match self.stream.peek(&mut [0]) {
            Ok(bytes) => bytes > 0,
            Err(error) => error.kind() == io::ErrorKind::WouldBlock,
        };
        self.stream.set_nonblocking(false).is_ok() && there
    }
}

/// macOS refuses a timeout on a connection shut both ways. Nothing blocks on
/// one, and the read or write itself says what is left of it.
pub(crate) fn unless_shut(set: io::Result<()>) -> io::Result<()> {
    set.or_else(|error| match error.kind() {
        io::ErrorKind::InvalidInput => Ok(()),
        _ => Err(error),
    })
}

/// Whether `error` ended a wait before anything came. Windows says "overlapped
/// I/O is in progress" now and then as a time limit ends; no other system has
/// an error of that number.
fn ran_out(error: &io::Error) -> bool {
    const IN_PROGRESS: i32 = 997;
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    ) || error.raw_os_error() == Some(IN_PROGRESS)
}

impl Read for &PacedStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (&self.stream).read(buffer)
    }
}

impl Read for PacedStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buffer)
    }
}

impl Write for &PacedStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut held = self.pace.lock();
        let Some(pace) = held.as_mut() else { return Err(not_reading()) };
        // The least there is, whatever the window: macOS begins the socket's
        // time limit anew each time there is room for 2 KiB, so within a larger
        // piece a peer could be waited for many times that limit.
        let piece = bytes.get(..pace.piece.min(PIECES.0)).unwrap_or(bytes);
        let begun = Instant::now();
        let wrote = (&self.stream).write(piece);
        let judged = match &wrote {
            // A whole window with nothing taken. Never tried again: on Windows
            // it is not known what a write that ran out of time has sent.
            Err(error)
                if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) =>
            {
                Err(not_reading())
            }
            _ => pace.count(wrote.as_ref().map_or(0, |written| *written), begun.elapsed()),
        };
        if judged.is_err() {
            *held = None;
        }
        judged.and(wrote)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&self.stream).flush()
    }
}

impl Write for PacedStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (&*self).write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};
    use std::thread::JoinHandle;

    use super::*;

    const LIMIT: Duration = Duration::from_millis(500);

    #[test]
    fn a_window_is_judged_however_it_ends() {
        let mut pace = Pace::new(WRITE_WINDOW, MIN_SEND_RATE);
        let floor = 30 * 4096;
        // With just enough, which counts for that window alone.
        pace.count(floor, WRITE_WINDOW).unwrap();
        pace.count(1, WRITE_WINDOW / 2).unwrap();
        // With too little, though something was taken just as it ended.
        let error = pace.count(floor - 2, WRITE_WINDOW / 2).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket")]
    fn a_wait_for_something_to_read_takes_none_of_it() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut server = PacedStream::new(listener.accept().unwrap().0).unwrap();
        for round in 0..50 {
            assert!(!server.wait_to_read(LEAST).unwrap(), "nothing was sent");
            client.write_all(&[round, 1]).unwrap();
            while !server.wait_to_read(LEAST).unwrap() {}
            let mut got = [0; 2];
            server.read_exact(&mut got).unwrap();
            assert_eq!(got, [round, 1]);
        }
        drop(client);
        while !server.wait_to_read(LEAST).unwrap() {}
        assert_eq!(server.read(&mut [0]).unwrap(), 0, "the end is something to read");
    }

    type Sent = (io::Result<()>, PacedStream);

    /// A client, and what becomes of writing `all` to it: as it ends, with the
    /// server's end, and once it has, for `recv_timeout`.
    fn sending(all: Vec<u8>, rate: u64) -> (TcpStream, JoinHandle<Sent>, Receiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        // The server's end outlives the write: a read must not wait for its end.
        client.set_read_timeout(Some(WRITE_WINDOW)).unwrap();
        let server = listener.accept().unwrap().0;
        let server = PacedStream::with_pace(server, LIMIT, rate).unwrap();
        let (ended, end) = channel();
        let sending = std::thread::spawn(move || {
            let sent = (&server).write_all(&all);
            drop(ended);
            (sent, server)
        });
        (client, sending, end)
    }

    // Windows took 64 MiB in one write for a client that read none of it.
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_blocking_peer_that_reads_nothing_is_cut_off_and_little_is_held_for_it() {
        let all = vec![7; 64 << 20];
        let whole = u64::try_from(all.len()).unwrap();
        let (mut client, sending, _end) = sending(all, MIN_SEND_RATE);
        let (sent, mut server) = sending.join().unwrap();
        assert_eq!(sent.unwrap_err().kind(), io::ErrorKind::TimedOut);
        client.set_read_timeout(Some(LIMIT)).unwrap();
        let mut held = 0;
        let mut part = vec![0; 64 << 10];
        while let Ok(more @ 1..) = client.read(&mut part) {
            held += u64::try_from(more).unwrap();
        }
        assert!(held < whole / 4, "the system held {held} bytes nobody read");
        // Cut off is cut off, though there is room again.
        assert_eq!(server.write(b"more").unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    // A time limit on each write begins anew with every byte that is read.
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_blocking_peer_that_reads_now_and_then_is_cut_off() {
        let (mut client, sending, end) = sending(vec![7; 64 << 20], 64 << 20);
        let mut part = vec![0; 64 << 10];
        // Some 3 MiB a second, of the 64 it must read: 20 windows at most.
        for _ in 0..500 {
            client.read_exact(&mut part).unwrap();
            if end
                .recv_timeout(Duration::from_millis(20))
                .is_err_and(|error| error == std::sync::mpsc::RecvTimeoutError::Disconnected)
            {
                break;
            }
        }
        drop(client);
        assert_eq!(sending.join().unwrap().0.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_slow_blocking_peer_gets_every_byte_once_however_many_windows_it_takes() {
        let all: Vec<u8> = (0_u8..251).cycle().take(8 << 20).collect();
        let (mut client, sending, _end) = sending(all.clone(), MIN_SEND_RATE);
        let mut got = vec![0; all.len()];
        // Some 3 MiB a second: five windows and more.
        for (parts, part) in got.chunks_mut(64 << 10).enumerate() {
            if let Err(error) = client.read_exact(part) {
                let before = if sending.is_finished() { "before" } else { "only after" };
                // Its own time limit ends it now that nobody reads.
                let sent = sending.join().unwrap().0;
                panic!(
                    "{parts} parts of 64 KiB, then {error:?}; the writer ended {before} it: {sent:?}"
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let (sent, server) = sending.join().unwrap();
        sent.unwrap();
        drop(server);
        let first = got.iter().zip(&all).position(|(got, sent)| got != sent);
        assert_eq!(first, None, "every byte once, in its place");
        assert_eq!(client.read(&mut [0]).unwrap(), 0, "and nothing after it");
    }

    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn one_blocking_write_hands_on_no_more_than_there_is_a_time_limit_for() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut server = PacedStream::new(listener.accept().unwrap().0).unwrap();
        assert_eq!(server.write(&vec![7; 100_000]).unwrap(), PIECES.0);
        assert_eq!(server.write(b"on").unwrap(), 2);
    }
}

//! The connection to a browser, whose reads can end before anything came
//! without anything being lost.

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::Duration;

/// The most pieces read ahead of the test; the browser waits beyond that.
const AHEAD: usize = 64;

/// A connection that a thread of its own reads, without a time limit on the
/// socket: on Windows a read that ends at such a limit can fail with error
/// 997 instead, and what had just come is gone (9 of 938,000 messages sent
/// as the reads of 600 sockets ended; none of 882,000 to this).
pub(crate) struct Link {
    stream: TcpStream,
    pieces: Receiver<Result<Vec<u8>>>,
    /// What is left of the piece being read, last byte first.
    rest: Vec<u8>,
    /// How long a read waits; for ever when `None`.
    pub(crate) patience: Option<Duration>,
}

impl Link {
    pub(crate) fn new(stream: TcpStream) -> Result<Self> {
        let (sender, pieces) = sync_channel(AHEAD);
        let mut read = stream.try_clone()?;
        std::thread::Builder::new().name("browser link".into()).spawn(move || {
            let mut buffer = vec![0; 64 * 1024];
            loop {
                let piece = match read.read(&mut buffer) {
                    Ok(0) => return,
                    Ok(length) => Ok(buffer[..length].to_vec()),
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => Err(error),
                };
                let last = piece.is_err();
                if sender.send(piece).is_err() || last {
                    return;
                }
            }
        })?;
        Ok(Self { stream, pieces, rest: Vec::new(), patience: None })
    }
}

impl Read for Link {
    /// Fails with [`ErrorKind::TimedOut`] when nothing came within
    /// `patience`; the next read has what comes later.
    fn read(&mut self, into: &mut [u8]) -> Result<usize> {
        if self.rest.is_empty() {
            let piece = match self.patience {
                None => self.pieces.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(patience) => self.pieces.recv_timeout(patience),
            };
            self.rest = match piece {
                Ok(piece) => piece?,
                Err(RecvTimeoutError::Timeout) => return Err(Error::from(ErrorKind::TimedOut)),
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
            };
            self.rest.reverse();
        }
        let length = into.len().min(self.rest.len());
        for (to, from) in into.iter_mut().zip(self.rest.drain(self.rest.len() - length..).rev()) {
            *to = from;
        }
        Ok(length)
    }
}

impl Write for Link {
    fn write(&mut self, bytes: &[u8]) -> Result<usize> {
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> Result<()> {
        self.stream.flush()
    }
}

impl Drop for Link {
    /// Ends the reading thread.
    fn drop(&mut self) {
        super::best_effort(self.stream.shutdown(Shutdown::Both));
    }
}

#[cfg(test)]
mod tests {
    use std::io::{ErrorKind, Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    use super::Link;

    #[test]
    fn what_comes_after_a_read_gave_up_is_read_by_the_next() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a port");
        let stream = TcpStream::connect(listener.local_addr().expect("its address"));
        let (mut browser, _) = listener.accept().expect("a connection");
        let mut link = Link::new(stream.expect("a stream")).expect("a link");
        link.patience = Some(Duration::from_millis(1));
        for round in 0..50_u8 {
            let gave_up = link.read(&mut [0; 4]).expect_err("nothing was sent");
            assert_eq!(gave_up.kind(), ErrorKind::TimedOut);
            browser.write_all(&[round, 1, 2, 3, 4]).expect("sent");
            let mut got = Vec::new();
            while got.len() < 5 {
                let mut some = [0; 2];
                match link.read(&mut some) {
                    Ok(length) => got.extend_from_slice(&some[..length]),
                    Err(error) => assert_eq!(error.kind(), ErrorKind::TimedOut, "{error}"),
                }
            }
            assert_eq!(got, [round, 1, 2, 3, 4]);
        }
        // The cause itself: no read of the socket ever ends by a limit.
        assert_eq!(link.stream.read_timeout().expect("its limit"), None);

        link.write_all(b"to it").expect("sent");
        let mut answer = [0; 5];
        browser.read_exact(&mut answer).expect("an answer");
        assert_eq!(&answer, b"to it");
        drop(browser);
        link.patience = None;
        assert_eq!(link.read(&mut [0; 4]).expect("the end"), 0);
    }

    #[test]
    fn a_dropped_link_ends_its_thread_and_the_connection() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a port");
        let stream = TcpStream::connect(listener.local_addr().expect("its address"));
        let (mut browser, _) = listener.accept().expect("a connection");
        drop(Link::new(stream.expect("a stream")).expect("a link"));
        assert_eq!(browser.read(&mut [0; 4]).expect("the end"), 0);
    }
}

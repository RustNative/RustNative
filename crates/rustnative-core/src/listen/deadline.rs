//! A socket whose writes must keep moving. hyper bounds how long a peer
//! takes to send a request's head, but not how long it takes to read the
//! answer, and a WebSocket is bounded in neither: a client that asks for a
//! large response, or for a live screen, and never reads it, or reads a few
//! bytes now and then, would hold its connection slot forever (`L9-F43`,
//! `L9-F4`). Wrapped in [`WriteDeadline`], the time writes spend waiting
//! on the peer is counted in windows of `limit`; a window in which the peer
//! took fewer than `floor` bytes fails the write, and the server closes the
//! connection. Time with nothing to write (an idle kept-alive connection, a
//! quiet event stream) never counts.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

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

/// The most buffers in one such write; further ones wait for the next.
const BUFFERS: usize = 64;

/// A socket, with writes that fail once the peer takes too little over a
/// window of waiting. The one bound of every listener here on a peer that
/// does not read.
pub struct WriteDeadline<T> {
    io: T,
    limit: Duration,
    floor: u64,
    /// The most handed on in one write.
    piece: usize,
    /// Bytes the peer took in this window.
    taken: u64,
    /// Waiting counted in this window, besides the wait in progress.
    waited: Duration,
    /// When the wait in progress began, and the end of the window it is in.
    waiting: Option<(Instant, Pin<Box<tokio::time::Sleep>>)>,
}

impl<T> WriteDeadline<T> {
    /// `io`, whose peer must take `rate` bytes a second in each window of
    /// `limit` that writes wait for it: at least one byte in all.
    pub fn new(io: T, limit: Duration, rate: u64) -> Self {
        // At least one byte: a peer that takes nothing is always too slow.
        let floor =
            u64::try_from(u128::from(rate) * limit.as_millis() / 1000).unwrap_or(u64::MAX).max(1);
        // Several to a window: a peer is seen to read only as pieces leave, and
        // one that is just fast enough must be seen in every window.
        let piece = usize::try_from(floor / 4).unwrap_or(usize::MAX).clamp(PIECES.0, PIECES.1);
        Self { io, limit, floor, piece, taken: 0, waited: Duration::ZERO, waiting: None }
    }

    /// What a write that returned `poll` comes to.
    fn watch(
        &mut self,
        cx: &mut Context<'_>,
        poll: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        match poll {
            Poll::Ready(Ok(written)) => {
                self.moved(written);
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => self.wait(cx),
        }
    }

    /// The peer took `written` bytes: the wait in progress, if any, ends.
    fn moved(&mut self, written: usize) {
        self.taken = self.taken.saturating_add(u64::try_from(written).unwrap_or(u64::MAX));
        if let Some((since, _)) = self.waiting.take() {
            self.waited += since.elapsed();
        }
        if self.waited >= self.limit {
            self.next_window();
        }
    }

    fn next_window(&mut self) {
        self.taken = 0;
        self.waited = Duration::ZERO;
    }

    /// A write waits on the peer: the window's end is armed, and reaching
    /// it with too little taken is an error.
    fn wait<R>(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<R>> {
        loop {
            let left = self.limit.saturating_sub(self.waited);
            let (_, end) = self
                .waiting
                .get_or_insert_with(|| (Instant::now(), Box::pin(tokio::time::sleep(left))));
            if end.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            if self.taken < self.floor {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the peer is not reading its response",
                )));
            }
            // Enough was taken: the wait goes on in a new window.
            self.waiting = None;
            self.next_window();
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for WriteDeadline<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for WriteDeadline<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let piece = buf.get(..this.piece).unwrap_or(buf);
        let poll = Pin::new(&mut this.io).poll_write(cx, piece);
        this.watch(cx, poll)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        // One piece in all, whichever buffers it is in.
        let mut piece = [io::IoSlice::new(&[]); BUFFERS];
        let (mut room, mut count) = (this.piece, 0);
        for (part, buf) in piece.iter_mut().zip(bufs.iter().filter(|buf| !buf.is_empty())) {
            if room == 0 {
                break;
            }
            let fits = buf.get(..room).unwrap_or(buf);
            *part = io::IoSlice::new(fits);
            room -= fits.len();
            count += 1;
        }
        let piece = piece.get(..count).unwrap_or_default();
        let poll = Pin::new(&mut this.io).poll_write_vectored(cx, piece);
        this.watch(cx, poll)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match Pin::new(&mut this.io).poll_flush(cx) {
            // Nothing waits any more: what follows is quiet, not waiting.
            Poll::Ready(result) => {
                this.moved(0);
                Poll::Ready(result)
            }
            Poll::Pending => this.wait(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::io::IoSlice;

    use tokio::net::{TcpSocket, TcpStream};

    use super::*;

    /// More than any system holds of a connection with buffers of 32 KiB: 78 KiB
    /// on Linux, 150 on Windows, 350 on macOS.
    const HELD: usize = 1 << 20;

    /// A server's end of a connection, behind the limit, and its client's, with
    /// buffers of a size of our own: without one the system makes room as it
    /// likes, up to megabytes on macOS, long after the writes began.
    async fn connection(limit: Duration, buffer: u32) -> (WriteDeadline<TcpStream>, TcpStream) {
        let [listener, client] = [(); 2].map(|()| {
            let socket = TcpSocket::new_v4().unwrap();
            socket.set_send_buffer_size(buffer).unwrap();
            socket.set_recv_buffer_size(buffer).unwrap();
            socket
        });
        listener.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = listener.listen(1).unwrap();
        let client = client.connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        (WriteDeadline::new(server, limit, MIN_SEND_RATE), client)
    }

    /// One write of `bytes`, as they are or in several buffers, with empty
    /// ones between them; how often it had to wait is added to `waits`.
    async fn write(
        to: &mut WriteDeadline<impl AsyncWrite + Unpin>,
        bytes: &[u8],
        buffers: bool,
        waits: &mut usize,
    ) -> io::Result<usize> {
        let (head, body) = bytes.split_at(bytes.len().min(100));
        let (body, tail) = body.split_at(body.len() / 2);
        let several = [&[], head, &[], body, tail].map(IoSlice::new);
        poll_fn(|cx| {
            let to = Pin::new(&mut *to);
            let poll = if buffers {
                to.poll_write_vectored(cx, &several)
            } else {
                to.poll_write(cx, bytes)
            };
            *waits += usize::from(poll.is_pending());
            poll
        })
        .await
    }

    // Windows took 64 MiB in one write for a client that read none of it.
    #[tokio::test]
    async fn a_large_write_to_a_peer_that_reads_nothing_is_neither_taken_whole_nor_let_wait() {
        let all = vec![7; 64 << 20];
        for buffers in [false, true] {
            let (mut server, _client) = connection(WRITE_WINDOW, 32 << 10).await;
            // It stands while nothing waits, and runs on by itself then.
            tokio::time::pause();
            let (begun, mut taken) = (Instant::now(), 0);
            // How many windows that takes is the system's affair here: it says
            // when there is room, and a clock that stands still does not wait.
            let ends = async {
                loop {
                    match write(&mut server, &all[taken..], buffers, &mut 0).await {
                        Ok(more) => taken += more,
                        Err(error) => break error,
                    }
                    assert!(taken < HELD, "the system holds {taken} bytes nobody reads");
                }
            };
            // An hour of that clock, which passes at once: a write that no
            // limit ends would wait for ever.
            let error = tokio::time::timeout(Duration::from_secs(3600), ends).await;
            let error = error.expect("a write to a peer that reads nothing ends");
            let after = begun.elapsed();
            tokio::time::resume();
            println!("in buffers {buffers}: {taken} bytes taken, cut off after {after:?}");
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        }
    }

    // A short write must neither lose nor repeat anything, and a peer that
    // reads slowly but steadily is not one that does not read.
    #[tokio::test]
    async fn a_slow_reader_gets_every_byte_once_and_is_not_cut_off() {
        let all: Vec<u8> = (0_u8..251).cycle().take(8 << 20).collect();
        let sent = all.clone();
        // On the real clock: a busy machine may keep the reader itself waiting.
        let (mut server, client) = connection(WRITE_WINDOW, 256 << 10).await;
        let writing = tokio::spawn(async move {
            let (mut taken, mut waits) = (0, 0);
            // Each size around a piece's own, one after the other.
            let piece = server.piece;
            let sizes = [1, 99, piece - 1, piece, piece + 1, 5 * piece + 7, 300_000];
            for (round, size) in sizes.into_iter().cycle().enumerate() {
                let end = sent.len().min(taken + size);
                let buffers = round % 2 == 1;
                taken += write(&mut server, &sent[taken..end], buffers, &mut waits).await.unwrap();
                if taken == sent.len() {
                    break;
                }
            }
            waits
        });
        let (mut got, mut part) = (Vec::with_capacity(all.len()), vec![0; 64 << 10]);
        while got.len() < all.len() {
            client.readable().await.unwrap();
            match client.try_read(&mut part) {
                Ok(0) => break,
                Ok(more) => got.extend_from_slice(&part[..more]),
                Err(error) => assert_eq!(error.kind(), io::ErrorKind::WouldBlock),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(writing.await.unwrap() > 0, "it had to wait for the reader");
        let first = got.iter().zip(&all).position(|(got, sent)| got != sent);
        assert_eq!((got.len(), first), (all.len(), None), "every byte once, in its place");
    }

    /// A socket as Windows has it: it takes a write whole, of several buffers
    /// too, while less than 64 KiB wait in it, and its peer reads `rate` bytes a
    /// second. Its flush waits
    /// while `flushing`.
    struct Socket {
        rate: u64,
        held: u64,
        since: Instant,
        wake: Pin<Box<tokio::time::Sleep>>,
        flushing: bool,
    }

    impl Socket {
        const ROOM: u64 = 64 * 1024;

        fn new(rate: u64) -> Self {
            let wake = Box::pin(tokio::time::sleep(Duration::ZERO));
            Self { rate, held: 0, since: Instant::now(), wake, flushing: false }
        }
    }

    impl AsyncWrite for Socket {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            loop {
                let read = this.rate * u64::try_from(this.since.elapsed().as_millis()).unwrap();
                if read >= 1000 {
                    this.held = this.held.saturating_sub(read / 1000);
                    this.since = Instant::now();
                }
                if this.held < Self::ROOM {
                    this.held += u64::try_from(buf.len()).unwrap();
                    return Poll::Ready(Ok(buf.len()));
                }
                // Until there is room, or for longer than any limit here.
                let left = (this.held - Self::ROOM + 1) * 1000;
                let left = left.checked_div(this.rate).map_or(3_600_000, |left| left + 1);
                this.wake.as_mut().reset(Instant::now() + Duration::from_millis(left));
                std::task::ready!(this.wake.as_mut().poll(cx));
            }
        }

        fn poll_write_vectored(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            bufs: &[IoSlice<'_>],
        ) -> Poll<io::Result<usize>> {
            let whole: Vec<u8> = bufs.iter().flat_map(|buf| buf.iter().copied()).collect();
            self.poll_write(cx, &whole)
        }

        fn is_write_vectored(&self) -> bool {
            true
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.flushing { Poll::Pending } else { Poll::Ready(Ok(())) }
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// 1 MiB, in one buffer or in several, to a peer that reads `rate` bytes a
    /// second, in windows of `window` seconds: how much of it was taken, and the
    /// error that ended it before.
    async fn send(window: u64, rate: u64, buffers: bool) -> (usize, Option<io::ErrorKind>) {
        let all = vec![7; 1 << 20];
        let socket = Socket::new(rate);
        let mut to = WriteDeadline::new(socket, Duration::from_secs(window), MIN_SEND_RATE);
        let mut taken = 0;
        while taken < all.len() {
            match write(&mut to, &all[taken..], buffers, &mut 0).await {
                Ok(more) => taken += more,
                Err(error) => return (taken, Some(error.kind())),
            }
        }
        (taken, None)
    }

    /// Windows of some lengths, each with writes of one buffer and of several.
    const WINDOWS: [(u64, bool); 6] =
        [(5, false), (5, true), (10, false), (10, true), (30, false), (30, true)];

    // In pieces as large as a window's floor, such a reader is not seen to read
    // in every window.
    #[tokio::test(start_paused = true)]
    async fn a_reader_just_fast_enough_is_not_cut_off_in_a_window_of_any_length() {
        for (window, buffers) in WINDOWS {
            for rate in [4200, 6000, 8192, 20_000] {
                let sent = send(window, rate, buffers).await;
                assert_eq!(sent, (1 << 20, None), "{rate} bytes/s, windows of {window} s");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reader_just_too_slow_is_cut_off_in_a_window_of_any_length() {
        for (window, buffers) in WINDOWS {
            let begun = Instant::now();
            let (taken, error) = send(window, 3900, buffers).await;
            println!(
                "windows of {window} s, in buffers {buffers}: {taken} bytes taken, cut off after {:?}",
                begun.elapsed()
            );
            assert_eq!(error, Some(io::ErrorKind::TimedOut), "windows of {window} s, at {taken}");
        }
        // And so is one that reads nothing, whatever such a socket holds for it.
        let all = vec![7; 1 << 20];
        let mut to = WriteDeadline::new(Socket::new(0), WRITE_WINDOW, MIN_SEND_RATE);
        while let Ok(more) = poll_fn(|cx| Pin::new(&mut to).poll_write(cx, &all)).await {
            assert!(more < all.len());
        }
        assert!(to.io.held < 2 * Socket::ROOM, "{} bytes nobody reads", to.io.held);
    }

    // What a peer took in an earlier window is no help to it in this one.
    #[tokio::test(start_paused = true)]
    async fn a_write_fails_at_the_end_of_the_first_window_that_took_less_than_its_floor() {
        let all = vec![7; 1 << 20];
        let mut to = WriteDeadline::new(Socket::new(0), WRITE_WINDOW, MIN_SEND_RATE);
        let (begun, piece) = (Instant::now(), to.floor / 4);
        assert_eq!(u64::try_from(to.piece).unwrap(), piece);
        // The socket has room for three pieces, and for one more whenever the
        // peer reads one. So four leave in each of the first two windows, which
        // is just enough, and three in the last.
        for second in [10, 31, 40, 50, 59, 61, 70, 89] {
            let read = begun + Duration::from_secs(second);
            let writes = async {
                loop {
                    poll_fn(|cx| Pin::new(&mut to).poll_write(cx, &all)).await.unwrap();
                }
            };
            assert!(tokio::time::timeout_at(read, writes).await.is_err());
            to.io.held -= piece;
        }
        let writes =
            async { while poll_fn(|cx| Pin::new(&mut to).poll_write(cx, &all)).await.is_ok() {} };
        tokio::time::timeout(WRITE_WINDOW * 9, writes).await.expect("the write fails");
        assert_eq!(begun.elapsed().as_secs(), 3 * WRITE_WINDOW.as_secs());
    }

    // The flush of a TLS connection waits; that of a bare socket never does.
    #[tokio::test(start_paused = true)]
    async fn quiet_after_a_flush_that_waited_is_not_waiting() {
        let mut to = WriteDeadline::new(Socket::new(0), WRITE_WINDOW, MIN_SEND_RATE);
        to.io.flushing = true;
        assert!(poll_fn(|cx| Poll::Ready(Pin::new(&mut to).poll_flush(cx).is_pending())).await);
        to.io.flushing = false;
        poll_fn(|cx| Pin::new(&mut to).poll_flush(cx)).await.unwrap();
        tokio::time::sleep(WRITE_WINDOW * 20).await;
        // The next write that waits has all of its window.
        to.io.held = Socket::ROOM;
        let write = poll_fn(|cx| Poll::Ready(Pin::new(&mut to).poll_write(cx, b"on").is_pending()));
        assert!(write.await, "a write that has just begun to wait fails");
    }
}

//! Accepting connections on a listener that must keep serving: an accept
//! error caused by one peer or by a passing shortage (out of file
//! descriptors, a connection aborted before it was accepted) is waited out,
//! never returned, so a burst of connections cannot stop a server.
//!
//! `accept` (feature `listen`) serves `rustnative-server`'s listener, the
//! deploy proxy, and `rustnative-sync`'s live and MQTT servers;
//! [`accept_blocking`] the inspection server and the command line's own
//! servers, which have a thread to wait on. Both make the same of an error.
//!
//! `WriteDeadline` (feature `listen`) cuts off a peer that does not read what
//! it is sent.

#[cfg(feature = "listen")]
mod deadline;

#[cfg(feature = "listen")]
pub use deadline::WriteDeadline;

pub use crate::pace::{MIN_SEND_RATE, WRITE_WINDOW};

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

/// The first wait after a resource shortage; it doubles up to
/// [`MAX_BACKOFF`] while the shortage lasts.
const MIN_BACKOFF: Duration = Duration::from_millis(10);
const MAX_BACKOFF: Duration = Duration::from_millis(100);

/// The next connection on `listener`. Errors that concern one connection
/// are skipped; a shortage (`EMFILE`, `ENFILE`, `ENOBUFS`, `ENOMEM`) is
/// logged once and retried with a short backoff until it passes.
///
/// # Errors
///
/// Only an error that says the listener itself is unusable (`EINVAL`):
/// retrying it would never succeed.
#[cfg(feature = "listen")]
pub async fn accept(
    listener: &tokio::net::TcpListener,
) -> io::Result<(tokio::net::TcpStream, SocketAddr)> {
    let mut backoff = Backoff::default();
    loop {
        match listener.accept().await {
            Ok(accepted) => return Ok(accepted),
            Err(error) => {
                if let Some(wait) = backoff.after(error)? {
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }
}

/// `accept` for a listener with a thread of its own, which it blocks.
///
/// # Errors
///
/// Only an error that says the listener itself is unusable.
pub fn accept_blocking(
    listener: &std::net::TcpListener,
) -> io::Result<(std::net::TcpStream, SocketAddr)> {
    next(|| listener.accept(), std::thread::sleep)
}

/// The first `accepted` that is not an error to wait out, with `sleep`.
fn next<T>(
    mut accepted: impl FnMut() -> io::Result<T>,
    mut sleep: impl FnMut(Duration),
) -> io::Result<T> {
    let mut backoff = Backoff::default();
    loop {
        match accepted() {
            Ok(accepted) => return Ok(accepted),
            Err(error) => {
                if let Some(wait) = backoff.after(error)? {
                    sleep(wait);
                }
            }
        }
    }
}

/// How long the next wait is, over the errors before one connection.
struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Self(MIN_BACKOFF)
    }
}

impl Backoff {
    /// How long to wait after `error` before accepting again: not at all
    /// when it concerned one connection. An error that says the listener is
    /// unusable comes back.
    fn after(&mut self, error: io::Error) -> io::Result<Option<Duration>> {
        if error.kind() == io::ErrorKind::InvalidInput {
            return Err(error);
        }
        if concerns_one_connection(&error) {
            return Ok(None);
        }
        let wait = self.0;
        if wait == MIN_BACKOFF {
            crate::log::error(&format!("rustnative: accepting a connection: {error}; retrying"));
        }
        self.0 = (wait * 2).min(MAX_BACKOFF);
        Ok(Some(wait))
    }
}

/// Whether `error` is about the one connection being accepted, so the
/// next `accept` can go ahead at once. `PermissionDenied` is Linux's
/// `EPERM` from `accept`: a firewall rule refused that connection.
fn concerns_one_connection(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::TimedOut
            | io::ErrorKind::PermissionDenied
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // L9-F46
    #[test]
    fn a_connection_a_firewall_refused_does_not_back_off_the_listener() {
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::ConnectionAborted] {
            assert!(concerns_one_connection(&io::Error::from(kind)), "{kind:?}");
        }
        assert!(!concerns_one_connection(&io::Error::from(io::ErrorKind::OutOfMemory)));
    }

    // L9-F46: the inspection server had a loop of its own, which waited after
    // a connection a firewall refused.
    #[test]
    fn a_blocking_accept_waits_for_a_shortage_only() {
        use io::ErrorKind::{InvalidInput, OutOfMemory, PermissionDenied};
        let run = |errors: &[io::ErrorKind]| {
            let (mut errors, mut waits) = (errors.iter(), Vec::new());
            let accepted = next(
                || errors.next().map_or(Ok(()), |kind| Err(io::Error::from(*kind))),
                |wait| waits.push(wait.as_millis()),
            );
            (accepted.map_err(|error| error.kind()), waits)
        };
        assert_eq!(run(&[PermissionDenied; 3]), (Ok(()), vec![]));
        assert_eq!(run(&[OutOfMemory; 6]), (Ok(()), vec![10, 20, 40, 80, 100, 100]));
        assert_eq!(run(&[OutOfMemory, InvalidInput]), (Err(InvalidInput), vec![10]));
    }
}

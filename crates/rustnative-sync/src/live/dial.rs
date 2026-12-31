//! Where a [`LiveClient`] connects, and what it may take there: the address,
//! whether the way to it is encrypted, and who hears who the person is.

use std::io;
use std::pin::Pin;
use std::sync::Arc;

use rustnative_core::services::{in_the_clear, origin, same_origin};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Error;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue, Uri};

use super::LiveClient;

/// Why a [`LiveClient`] does not connect, and will not by trying again
/// ([`LiveClient::connect`], [`LiveClient::failed`]).
///
/// Everything else is tried again, less and less often, for as long as there
/// is the client: no network, a name that does not resolve, a server that is
/// not there or does not answer, one that answers something else than a Live
/// server does, and a handshake of TLS that fails, as the network of a hotel
/// makes it until somebody has signed in there. Why that one failed is
/// logged.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum LiveError {
    /// It is not an address of a Live server: `ws://` or `wss://`, and a host
    /// that every program reads alike (no `user@`).
    Address,
    /// `ws://` to another machine than this, where anyone on the way could read
    /// the session's secret, who the person is, and what they see.
    PlainText {
        /// The host.
        host: String,
    },
    /// `wss://`, and nothing that encrypts ([`LiveConnect::over`]).
    NoEncryption {
        /// The host.
        host: String,
    },
    /// A server reached by `wss://` sent the client on to a `ws://` address
    /// ([`LiveServer::drain`](super::LiveServer::drain)). That is refused
    /// whatever [`LiveConnect::allow_plain_http`] says.
    Downgraded {
        /// The host it was sent to.
        host: String,
    },
    /// A server sent the client on to an address that the application did not
    /// name ([`LiveConnect::instances`]). The client went there without saying
    /// who the person is, and was not let in. What was shown stays.
    Unnamed {
        /// The address: its scheme, host and port.
        origin: String,
    },
    /// The application's own way to the host ([`LiveConnect::over`]) said that
    /// it leads nowhere: an error of the kind `InvalidInput` or `Unsupported`.
    Stream {
        /// The host.
        host: String,
        /// What it said.
        error: Arc<io::Error>,
    },
}

impl std::fmt::Display for LiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Not which: an address may carry a secret.
            Self::Address => f.write_str(
                "a live client's address is `ws://` or `wss://` and a host, without `user@`",
            ),
            Self::PlainText { host } => write!(
                f,
                "a live client does not connect to {host} over plain ws; use wss with \
                 LiveConnect::over, or LiveConnect::allow_plain_http"
            ),
            Self::NoEncryption { host } => write!(
                f,
                "a live client needs LiveConnect::over to reach {host} by wss: a function that \
                 opens the encrypted stream"
            ),
            Self::Downgraded { host } => write!(
                f,
                "a live server reached by wss sent its client on to {host} by plain ws, which is \
                 not followed"
            ),
            Self::Unnamed { origin } => write!(
                f,
                "a live server sent its client on to {origin}, which does not let it in without \
                 hearing who the person is; if it is one of yours, name it in \
                 LiveConnect::instances"
            ),
            Self::Stream { host, error } => {
                write!(f, "a live client has no way to {host}: {error}")
            }
        }
    }
}

/// Why a [`LiveServer`](super::LiveServer) does not drain to an address
/// ([`LiveServer::drain`](super::LiveServer::drain)).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DrainError {
    /// It is not an address of a Live server: `ws://` or `wss://`, and a host
    /// that every program reads alike (no `user@`).
    Address,
    /// It is none of the deployment's
    /// ([`LiveServer::instances`](super::LiveServer::instances)).
    Unnamed {
        /// The address: its scheme, host and port.
        origin: String,
    },
}

impl std::fmt::Display for DrainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Not which: an address may carry a secret.
            Self::Address => f.write_str(
                "the address of a live server's instance is `ws://` or `wss://` and a host, \
                 without `user@`",
            ),
            Self::Unnamed { origin } => write!(
                f,
                "{origin} is not among the live server's instances, so no client is sent there; \
                 if it is one of yours, name it in LiveServer::instances"
            ),
        }
    }
}

impl std::error::Error for DrainError {}

/// The scheme, the host and the port of `address`, if it is a Live server's.
fn live(address: &str) -> Option<(String, String, String)> {
    origin(address).filter(|(scheme, _, port)| {
        matches!(&**scheme, "ws" | "wss") && port.parse::<u16>().is_ok_and(|port| port != 0)
    })
}

/// Whether `address` leads to one of `instances`.
pub(super) fn among(address: &str, instances: &[String]) -> Result<(), DrainError> {
    let (scheme, host, port) = live(address).ok_or(DrainError::Address)?;
    if instances.iter().any(|instance| same_origin(instance, address)) {
        return Ok(());
    }
    Err(DrainError::Unnamed { origin: format!("{scheme}://{host}:{port}") })
}

impl std::error::Error for LiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Stream { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// What a WebSocket runs over.
pub(super) trait Way: AsyncRead + AsyncWrite + Send + Unpin {}

impl<S: AsyncRead + AsyncWrite + Send + Unpin> Way for S {}

/// A connection.
pub(super) type Socket = WebSocketStream<Box<dyn Way>>;

type Opening = Pin<Box<dyn Future<Output = io::Result<Box<dyn Way>>> + Send>>;

type Who = dyn Fn() -> Vec<(String, String)> + Send + Sync;

/// How a [`LiveClient`] is to connect, where [`LiveClient::connect`] is not
/// enough.
///
/// ```no_run
/// # use rustnative_sync::live::{LiveConnect, LiveError};
/// # async fn encrypted(host: String, port: u16) -> std::io::Result<tokio::net::TcpStream> {
/// #     tokio::net::TcpStream::connect((host, port)).await
/// # }
/// # fn main() -> Result<(), LiveError> {
/// let client = LiveConnect::to("wss://live.example.com")
///     // The application's TLS: connects, shakes hands, and gives the stream.
///     .over(encrypted)
///     .signed_in(|| vec![("authorization".to_owned(), "Bearer …".to_owned())])
///     .connect()?;
/// # Ok(())
/// # }
/// ```
#[must_use = "it connects with `connect`"]
pub struct LiveConnect {
    url: String,
    who: Option<Box<Who>>,
    instances: Vec<String>,
    over: Option<Box<dyn Fn(String, u16) -> Opening + Send + Sync>>,
    plain_http: bool,
}

impl std::fmt::Debug for LiveConnect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveConnect").finish_non_exhaustive()
    }
}

impl LiveConnect {
    /// To `url`: `wss://` and a host, or `ws://` and this machine.
    pub fn to(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            who: None,
            instances: Vec::new(),
            over: None,
            plain_http: false,
        }
    }

    /// With the headers `who` gives, which say who the person is (a `Cookie`,
    /// an `Authorization`): it is asked at each connection, so a session
    /// renewed meanwhile is told.
    ///
    /// They go to the server the client was made for, and to the
    /// [`instances`](Self::instances).
    pub fn signed_in(
        mut self,
        who: impl Fn() -> Vec<(String, String)> + Send + Sync + 'static,
    ) -> Self {
        self.who = Some(Box::new(who));
        self
    }

    /// The other addresses of the same server (`wss://two.example.com`), which
    /// a deploy may [drain](super::LiveServer::drain) to. Only they and the
    /// client's first address hear who the person is, and get the secret that
    /// opens the session and its state. To any other that a server names the
    /// client goes with neither, as somebody new: the session begins afresh
    /// there, or the client ends with [`LiveError::Unnamed`]. The client of a
    /// live part goes there with its page's path and query, so keep what is
    /// secret out of those.
    ///
    /// The scheme, the host and the port count, each as it is, and not the
    /// path. A name here allows no plain `ws://`. None is needed where the
    /// address stays, as behind a load balancer.
    pub fn instances<I: Into<String>>(mut self, addresses: impl IntoIterator<Item = I>) -> Self {
        self.instances.extend(addresses.into_iter().map(Into::into));
        self
    }

    /// What a `wss://` address is reached by, since this crate has no TLS of
    /// its own: `open` connects to a host (a name, or an IP address without
    /// brackets) and a port, checks the host's certificate, and gives the
    /// encrypted stream. It is called for each connection, as a client
    /// connects again by itself, and has ten seconds together with the
    /// handshake of the WebSocket.
    ///
    /// An error of the kind `InvalidInput` or `Unsupported` ends the client
    /// ([`LiveError::Stream`]); after any other it is asked again.
    pub fn over<S, F>(mut self, open: impl Fn(String, u16) -> F + Send + Sync + 'static) -> Self
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
        F: Future<Output = io::Result<S>> + Send + 'static,
    {
        self.over = Some(Box::new(move |host, port| {
            let opening = open(host, port);
            Box::pin(async move { Ok(Box::new(opening.await?) as Box<dyn Way>) })
        }));
        self
    }

    /// Connects by `ws://` to other machines than this one too, where anyone
    /// on the network can read the session's secret, who the person is, and
    /// what they see.
    pub fn allow_plain_http(mut self) -> Self {
        self.plain_http = true;
        self
    }

    /// Connects, and keeps the connection up, on the current tokio runtime.
    ///
    /// # Errors
    ///
    /// The address can never work, or one of the
    /// [`instances`](Self::instances) is no address ([`LiveError`]). Nothing
    /// was sent then. That the server is not there is no error: the client
    /// tries again.
    pub fn connect(self) -> Result<LiveClient, LiveError> {
        if !self.instances.iter().all(|address| live(address).is_some()) {
            return Err(LiveError::Address);
        }
        let target = self.target(&self.url)?;
        Ok(LiveClient::begin(self, target))
    }

    /// Where `url` leads, if a client may go there.
    fn target(&self, url: &str) -> Result<Target, LiveError> {
        // One reading of the host, for the rule and for the connection.
        let (scheme, host, port) = origin(url).ok_or(LiveError::Address)?;
        let secure = match scheme.as_str() {
            "wss" => true,
            "ws" => false,
            _ => return Err(LiveError::Address),
        };
        let port: u16 = port.parse().map_err(|_| LiveError::Address)?;
        url.parse::<Uri>().map_err(|_| LiveError::Address)?;
        if !self.plain_http && in_the_clear(url) {
            return Err(LiveError::PlainText { host });
        }
        if secure && self.over.is_none() {
            return Err(LiveError::NoEncryption { host });
        }
        let known = std::iter::once(&self.url)
            .chain(&self.instances)
            .any(|address| same_origin(address, url));
        let origin = format!("{scheme}://{host}:{port}");
        Ok(Target { url: url.to_owned(), secure, host, port, known, origin })
    }

    /// Where a server that is at `here` sends the client with `to`.
    pub(super) fn sent_on(&self, here: &Target, to: String) -> Result<Target, LiveError> {
        let to = super::moved(&here.url, to);
        if here.secure
            && let Some((scheme, host, _)) = origin(&to)
            && scheme == "ws"
        {
            return Err(LiveError::Downgraded { host });
        }
        self.target(&to)
    }

    /// Opens a connection to `target`.
    pub(super) async fn dial(&self, target: &Target) -> Result<Socket, Unreached> {
        let mut request =
            target.url.as_str().into_client_request().map_err(|error| match error {
                Error::Url(_) | Error::HttpFormat(_) => Unreached::Ends(LiveError::Address),
                _ => Unreached::Away,
            })?;
        self.sign(&mut request, target);
        let name = target.host.trim_start_matches('[').trim_end_matches(']').to_owned();
        let way: Box<dyn Way> = match self.over.as_ref().filter(|_| target.secure) {
            Some(over) => over(name, target.port).await.map_err(|error| match error.kind() {
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported => {
                    Unreached::Ends(LiveError::Stream {
                        host: target.host.clone(),
                        error: Arc::new(error),
                    })
                }
                _ => Unreached::Trouble(error.to_string()),
            })?,
            None => Box::new(
                TcpStream::connect((crate::dialled(&name), target.port))
                    .await
                    .map_err(|_| Unreached::Away)?,
            ),
        };
        match tokio_tungstenite::client_async(request, way).await {
            Ok((socket, _)) => Ok(socket),
            // The person may not be here. Anything else is asked again: an
            // instance may not have the route yet.
            Err(Error::Http(answer)) if matches!(answer.status().as_u16(), 401 | 403) => {
                Err(Unreached::Denied(answer.status().as_u16()))
            }
            Err(_) => Err(Unreached::Away),
        }
    }

    /// Says in `request` who the person is, if `target` may know.
    fn sign(&self, request: &mut Request, target: &Target) {
        let Some(who) = self.who.as_ref().filter(|_| target.known) else { return };
        for (name, value) in who() {
            match (HeaderName::try_from(&name), HeaderValue::try_from(value)) {
                (Ok(name), Ok(mut value)) => {
                    value.set_sensitive(true);
                    request.headers_mut().append(name, value);
                }
                // Never the value: it says who somebody is.
                _ => rustnative_core::log::error(&format!(
                    "rustnative-sync: a live connection goes without its header `{}`, which is no \
                     header",
                    name.escape_debug()
                )),
            }
        }
    }
}

/// An address a client may go to.
pub(super) struct Target {
    url: String,
    secure: bool,
    /// As [`origin`] reads it.
    host: String,
    port: u16,
    /// Whether it is an address the application named: whether it may hear who
    /// the person is, and get the session's secret.
    pub(super) known: bool,
    /// The scheme, the host and the port.
    pub(super) origin: String,
}

impl Target {
    /// Logs that a client goes here as somebody new.
    pub(super) fn say_that_it_is_unnamed(&self) {
        rustnative_core::log::error(&format!(
            "rustnative-sync: a live server sent its client on to {}, which gets neither the \
             session nor who the person is: name it in `LiveConnect::instances` if it is one of \
             yours",
            self.origin
        ));
    }
}

/// Why there is no connection.
pub(super) enum Unreached {
    /// There never will be one.
    Ends(LiveError),
    /// Who asks is not let in.
    Denied(u16),
    /// There may be one later.
    Away,
    /// As that, and the application's own stream said why.
    Trouble(String),
}

//! MQTT 3.1.1 (OASIS standard): the packet codec, a broker serving
//! [`crate::bus::Broker`], and a client. Enough of the protocol for
//! devices: connect with credentials, a will and a persistent session,
//! publish and subscribe at all three `QoS` levels (with acknowledgement
//! and redelivery), unsubscribe, retained messages, keep-alive, and
//! disconnect.
//!
//! # Exactly once, and where it ends
//!
//! The broker keeps its side of an exactly-once exchange with the session,
//! not the connection: whatever breaks in between, a persistent session's
//! next connection repeats a message under its first packet id until the
//! client says it has it (`PUBREC`), and after that only the end of the
//! exchange (`PUBREL`). A client that remembers its ids across connections, as
//! MQTT asks of it, gets each message once.
//!
//! [`MqttClient`] does not remember them: **with it, exactly once holds
//! within one connection.** If a connection breaks before the broker has
//! heard that a message arrived, the next one delivers it again. A message
//! that this client was publishing when the connection broke may not have
//! arrived ([`MqttClient::publish_confirmed`] says so), and in a persistent
//! session a later one that gets its packet id may be taken for it: publish
//! such messages from a clean session. Give a command that must not run twice
//! an id of its own, and have the device pass over an id it has seen.
//!
//! # Access
//!
//! An [`MqttServer`] is made with an [`Authority`], which decides who a
//! connection is from the user name and password in its `CONNECT` and
//! what that [`Principal`] may publish and subscribe to. [`Acl`] is a
//! table of users with topic-filter rules; [`Anonymous`] lets anyone do
//! anything and is meant for loopback. A client id belongs to the
//! principal whose session it is: another principal's `CONNECT` with it is
//! refused (return code 2), so a session and its queued messages cannot be
//! taken over; an `Acl` user may only use client ids under its own name,
//! and each principal holds a bounded number of sessions, which expire
//! while unused ([`crate::bus::BrokerLimits`]). Wildcards at a filter's
//! first level never reach `$` topics, in delivery or in `Acl` rules. A `PUBLISH` the authority refuses closes the connection
//! (MQTT 3.1.1 has no other way to say no); a refused filter is granted
//! `0x80` in `SUBACK`.
//!
//! What a client may subscribe to is asked when it subscribes, and again for
//! each filter of a persistent session when it connects to go on with it. One
//! that is refused then is taken from the session, with the messages that
//! waited for it and for no other filter: they are dropped, counted
//! ([`crate::bus::Broker::dropped`]) and logged. (Where the authority cannot say,
//! nothing is taken, and the client is told to come again.) The client is not told, for
//! MQTT 3.1.1 has no word for it; it may subscribe again. **While a connection
//! is open its filters are not asked about again**, nor for each message. To
//! take a right away at once, end the connection:
//! [`crate::bus::Broker::attach`] with the client's principal and id, and drop
//! what it returns. That loses nothing, and the client's next connection is
//! asked about.
//!
//! # Transport
//!
//! The crate has no TLS stack. [`MqttServer::serve`] serves plain TCP and
//! refuses a listener bound beyond loopback unless
//! [`MqttServer::insecure_plaintext_beyond_loopback`] says so. To serve
//! over TLS, accept and wrap each connection in the application's TLS
//! acceptor and hand the stream to [`MqttServer::serve_stream_from`]; the client
//! side is [`MqttClient::over`]. [`MqttClient::connect`] is plain TCP, and takes
//! no login beyond this machine unless
//! [`MqttClientOptions::allow_plain_http`] says so. Give the handshake a time limit and a bound
//! on how many run at once: this crate's begin with the stream it is handed.
//! `tests/mqtt_tls.rs` has both sides, with rustls.
//!
//! # Bounds
//!
//! The broker bounds what a client can make it hold ([`MqttLimits`],
//! [`crate::bus::BrokerLimits`]): a packet's declared length is checked
//! against a maximum before anything is allocated, a new connection has a
//! few seconds to send its `CONNECT`, only so many connections are served
//! at once, and fewer from one address that has not logged in, a connection silent past its keep-alive (capped, so 0 does not
//! mean forever) is closed, as is one that does not take what is written
//! to it ([`rustnative_core::listen::WriteDeadline`]: less than 4 KiB a
//! second for 30 s of waiting, or than [`MqttLimits::min_send_rate`]), and only so many deliveries wait for acknowledgement per
//! connection.
//!
//! The client has a largest packet too ([`MqttClientOptions`]). It cannot
//! pass over a larger one: the connection ends, [`MqttClient::closed`] says
//! that and why, and a persistent session sends the message again to the next
//! connection, until one takes it.
//!
//! # Migration (layer solidity, U10)
//!
//! `serve` and `serve_with` are replaced by
//! `MqttServer::new(broker, authority, limits).serve(listener)`;
//! `MqttClient::connect` takes an optional [`Login`]; `Packet::Connect`
//! carries `login`; `Packet::encode` returns a `Result` (a field longer
//! than MQTT can carry is refused instead of truncated); errors are
//! [`MqttError`] instead of `String`. `Broker::connect` is
//! `Broker::attach(principal, connect)`, `LocalBus::connect` returns a
//! `Result`, and `LocalBus::incoming` is a bounded receiver.
//! `Principal` is opaque (`Principal::named`), `MqttClient::incoming` is a
//! bounded receiver, `MqttClient::subscribe` waits for its SUBACK and
//! fails on a refused filter, and an `Acl` user connects only with its own
//! client ids.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use rustnative_core::AppError;
use rustnative_core::listen::{MIN_SEND_RATE, WRITE_WINDOW, WriteDeadline};
use rustnative_core::panic::catch_async;
use rustnative_core::secret::Secret;
use rustnative_core::services::{in_the_clear, origin};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;

use crate::bus::{Broker, BusMessage, Connect, LocalBus, Principal, QoS, Refused, topic_matches};
use crate::live::Seldom;

/// The largest packet [`Packet::read`] accepts unless told otherwise: its
/// remaining length, in bytes (256 KiB).
pub const DEFAULT_MAX_PACKET_SIZE: usize = 256 * 1024;

/// The largest remaining length MQTT can encode, in its four length bytes.
pub const MAX_REMAINING_LENGTH: usize = 268_435_455;

/// What the broker allows its clients ([`MqttServer::new`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MqttLimits {
    /// The largest packet a client may send, its remaining length in bytes
    /// (default [`DEFAULT_MAX_PACKET_SIZE`]). A larger one closes the
    /// connection before any of it is read.
    pub max_packet_size: usize,
    /// The most connections served at once (default 1024); one more is
    /// closed as it arrives.
    pub max_connections: usize,
    /// The most connections from one address that have not logged in yet
    /// (default 64); one more is closed as it arrives. So one client that
    /// never says who it is does not hold every place. An IPv6 address counts
    /// by its /64. It holds where the broker knows the address:
    /// [`MqttServer::serve`] and [`MqttServer::serve_stream_from`].
    pub max_connecting_per_address: usize,
    /// How long a new connection has to send its `CONNECT` (default 10 s).
    pub connect_timeout: Duration,
    /// The longest keep-alive the broker honours (default 5 minutes). A
    /// connection silent for 1.5 times its keep-alive is closed; a
    /// keep-alive of 0 ("none") or past this maximum counts as this
    /// maximum, so an idle client cannot hold a connection slot for longer
    /// (L9-F44).
    pub max_keep_alive: Duration,
    /// Deliveries at `QoS` 1 and 2 waiting for the client's acknowledgement
    /// on one connection (default 64). Past it, further deliveries wait in
    /// the session's queue.
    pub max_inflight: usize,
    /// The fewest bytes a second a client must take of what is written to it
    /// (default 4 KiB), over each 30 s that a write waits for it; one that
    /// takes less is cut off. A message is sent from its beginning again to
    /// the next connection, so a device on a slower line never gets one that
    /// is larger than what the connection's buffers hold and its line takes in
    /// that time: at the default that can be well under 120 KiB. Set it well
    /// below the slowest line. It bounds how long a client that hardly reads
    /// holds its place. `0` still cuts off one that takes nothing at all.
    ///
    /// On Linux a client whose line has a few times this speed can be cut off
    /// too, for the system takes a message in lumps (`docs/server.md`); one so
    /// slow that a lump takes it over 30 s can be, whatever is set here.
    pub min_send_rate: u64,
}

impl Default for MqttLimits {
    fn default() -> Self {
        Self {
            max_packet_size: DEFAULT_MAX_PACKET_SIZE,
            max_connections: 1024,
            max_connecting_per_address: 64,
            connect_timeout: Duration::from_secs(10),
            max_keep_alive: Duration::from_secs(300),
            max_inflight: 64,
            min_send_rate: MIN_SEND_RATE,
        }
    }
}

/// Why a packet could not be read, decoded, or encoded, or why the broker
/// refused a client.
#[derive(Debug)]
#[non_exhaustive]
pub enum MqttError {
    /// The stream failed or ended.
    Io(io::Error),
    /// The remaining length took more than four bytes.
    LengthTooLong,
    /// A declared remaining length past the limit.
    TooLarge {
        /// The declared (or, encoding, the actual) length.
        length: usize,
        /// The limit.
        limit: usize,
    },
    /// The body ended inside the field that starts at `offset`.
    Truncated {
        /// The field's offset in the body.
        offset: usize,
    },
    /// The field at `offset` is not valid MQTT 3.1.1.
    Malformed {
        /// The field's offset in the body.
        offset: usize,
        /// What is wrong.
        what: &'static str,
    },
    /// A packet type this implementation does not handle.
    Unsupported {
        /// The packet type (the fixed header's upper four bits).
        kind: u8,
    },
    /// Encoding: a field longer than its 16-bit length can say.
    FieldTooLong {
        /// Which field.
        what: &'static str,
        /// Its length in bytes.
        length: usize,
    },
    /// The broker refused the `CONNECT` with this return code.
    Refused {
        /// The `CONNACK` return code.
        code: u8,
    },
    /// The broker refused a subscription (`SUBACK` 0x80).
    SubscriptionRefused,
    /// A login for a broker on another machine, over plain TCP: nothing was
    /// sent ([`MqttClientOptions::allow_plain_http`]).
    PlainText {
        /// The broker's host.
        host: String,
    },
}

impl std::fmt::Display for MqttError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::LengthTooLong => f.write_str("remaining length longer than four bytes"),
            Self::TooLarge { length, limit } => {
                write!(f, "a packet of {length} bytes, over the limit of {limit}")
            }
            Self::Truncated { offset } => write!(f, "truncated packet at byte {offset}"),
            Self::Malformed { offset, what } => write!(f, "malformed {what} at byte {offset}"),
            Self::Unsupported { kind } => write!(f, "unsupported packet type {kind}"),
            Self::FieldTooLong { what, length } => {
                write!(f, "a {what} of {length} bytes, longer than MQTT can carry (65 535)")
            }
            Self::Refused { code } => write!(f, "the broker refused the connection (code {code})"),
            Self::SubscriptionRefused => f.write_str("the broker refused the subscription"),
            Self::PlainText { host } => write!(
                f,
                "the login is not sent to {host} over plain TCP; use a TLS stream with \
                 MqttClient::over, or MqttClientOptions::allow_plain_http"
            ),
        }
    }
}

impl std::error::Error for MqttError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for MqttError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The credentials in a `CONNECT`.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    /// The user name.
    pub username: String,
    /// The password, if one was sent.
    pub password: Option<Vec<u8>>,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// A control packet. The codec is this module's own, public for its fuzz
/// target; no promise.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Packet {
    /// CONNECT.
    Connect {
        /// The client's id.
        client_id: String,
        /// Clean session.
        clean_session: bool,
        /// Keep-alive, seconds.
        keep_alive: u16,
        /// The will.
        will: Option<BusMessage>,
        /// The credentials.
        login: Option<Login>,
    },
    /// CONNACK.
    ConnAck {
        /// Whether a session was resumed.
        session_present: bool,
        /// 0 is accepted.
        code: u8,
    },
    /// PUBLISH.
    Publish {
        /// The message.
        message: BusMessage,
        /// The packet id (`QoS` 1 and 2).
        id: Option<u16>,
        /// A redelivery.
        duplicate: bool,
    },
    /// `PUBACK` (`QoS` 1).
    PubAck(u16),
    /// `PUBREC` (`QoS` 2, step 1).
    PubRec(u16),
    /// `PUBREL` (`QoS` 2, step 2).
    PubRel(u16),
    /// `PUBCOMP` (`QoS` 2, step 3).
    PubComp(u16),
    /// SUBSCRIBE.
    Subscribe {
        /// The packet id.
        id: u16,
        /// Filters and their maximum `QoS`.
        filters: Vec<(String, QoS)>,
    },
    /// SUBACK.
    SubAck {
        /// The packet id.
        id: u16,
        /// The granted `QoS` per filter (`0x80`: refused).
        granted: Vec<u8>,
    },
    /// UNSUBSCRIBE.
    Unsubscribe {
        /// The packet id.
        id: u16,
        /// The filters, as they were subscribed to.
        filters: Vec<String>,
    },
    /// UNSUBACK.
    UnsubAck(u16),
    /// PINGREQ.
    PingReq,
    /// PINGRESP.
    PingResp,
    /// DISCONNECT.
    Disconnect,
}

/// Appends `bytes` with its 16-bit length, refusing what does not fit
/// (never truncating, L9-F10, L9-F42).
fn field(out: &mut Vec<u8>, bytes: &[u8], what: &'static str) -> Result<(), MqttError> {
    let length = u16::try_from(bytes.len())
        .map_err(|_| MqttError::FieldTooLong { what, length: bytes.len() })?;
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

/// Whether `topic` may be published to: not empty, no wildcard.
fn valid_topic(topic: &str) -> bool {
    !topic.is_empty() && !topic.contains(['+', '#'])
}

/// Whether `filter` is a well-formed filter: `+` a whole level, `#` a
/// whole last level.
fn valid_filter(filter: &str) -> bool {
    let levels = filter.split('/').count();
    !filter.is_empty()
        && filter.split('/').enumerate().all(|(index, level)| match level {
            "#" => index + 1 == levels,
            "+" => true,
            level => !level.contains(['+', '#']),
        })
}

/// Whether every topic `requested` matches is one `allowed` matches. A
/// rule whose first level is a wildcard covers no `$` topic (§4.7.2).
fn filter_covers(allowed: &str, requested: &str) -> bool {
    if requested.starts_with('$') && (allowed.starts_with('+') || allowed.starts_with('#')) {
        return false;
    }
    let mut allowed = allowed.split('/');
    let mut requested = requested.split('/');
    loop {
        match (allowed.next(), requested.next()) {
            (Some("#"), _) | (None, None) => return true,
            (Some("+"), Some(level)) if level != "#" => {}
            (Some(expected), Some(level)) if expected == level => {}
            _ => return false,
        }
    }
}

impl Packet {
    /// The packet's bytes.
    ///
    /// # Errors
    ///
    /// A string, client id, will payload, or password longer than 65 535
    /// bytes, or a packet longer than [`MAX_REMAINING_LENGTH`].
    pub fn encode(&self) -> Result<Vec<u8>, MqttError> {
        let (header, body) = match self {
            Self::Connect { client_id, clean_session, keep_alive, will, login } => {
                let mut body = Vec::new();
                field(&mut body, b"MQTT", "protocol name")?;
                body.push(4);
                let mut flags = 0u8;
                if *clean_session {
                    flags |= 0x02;
                }
                if let Some(will) = will {
                    flags |= 0x04 | (will.qos.level() << 3);
                    if will.retain {
                        flags |= 0x20;
                    }
                }
                if let Some(login) = login {
                    flags |= 0x80;
                    if login.password.is_some() {
                        flags |= 0x40;
                    }
                }
                body.push(flags);
                body.extend_from_slice(&keep_alive.to_be_bytes());
                field(&mut body, client_id.as_bytes(), "client id")?;
                if let Some(will) = will {
                    field(&mut body, will.topic.as_bytes(), "will topic")?;
                    field(&mut body, &will.payload, "will payload")?;
                }
                if let Some(login) = login {
                    field(&mut body, login.username.as_bytes(), "user name")?;
                    if let Some(password) = &login.password {
                        field(&mut body, password, "password")?;
                    }
                }
                (0x10, body)
            }
            Self::ConnAck { session_present, code } => {
                (0x20, vec![u8::from(*session_present), *code])
            }
            Self::Publish { message, id, duplicate } => {
                let mut header = 0x30 | (message.qos.level() << 1);
                if message.retain {
                    header |= 0x01;
                }
                if *duplicate {
                    header |= 0x08;
                }
                let mut body = Vec::new();
                field(&mut body, message.topic.as_bytes(), "topic")?;
                if let Some(id) = id {
                    body.extend_from_slice(&id.to_be_bytes());
                }
                body.extend_from_slice(&message.payload);
                (header, body)
            }
            Self::PubAck(id) => (0x40, id.to_be_bytes().to_vec()),
            Self::PubRec(id) => (0x50, id.to_be_bytes().to_vec()),
            Self::PubRel(id) => (0x62, id.to_be_bytes().to_vec()),
            Self::PubComp(id) => (0x70, id.to_be_bytes().to_vec()),
            Self::Subscribe { id, filters } => {
                let mut body = id.to_be_bytes().to_vec();
                for (filter, qos) in filters {
                    field(&mut body, filter.as_bytes(), "topic filter")?;
                    body.push(qos.level());
                }
                (0x82, body)
            }
            Self::SubAck { id, granted } => {
                let mut body = id.to_be_bytes().to_vec();
                body.extend_from_slice(granted);
                (0x90, body)
            }
            Self::Unsubscribe { id, filters } => {
                let mut body = id.to_be_bytes().to_vec();
                for filter in filters {
                    field(&mut body, filter.as_bytes(), "topic filter")?;
                }
                (0xA2, body)
            }
            Self::UnsubAck(id) => (0xB0, id.to_be_bytes().to_vec()),
            Self::PingReq => (0xC0, Vec::new()),
            Self::PingResp => (0xD0, Vec::new()),
            Self::Disconnect => (0xE0, Vec::new()),
        };
        if body.len() > MAX_REMAINING_LENGTH {
            return Err(MqttError::TooLarge { length: body.len(), limit: MAX_REMAINING_LENGTH });
        }
        let mut out = Vec::with_capacity(body.len() + 5);
        out.push(header);
        let mut length = body.len();
        loop {
            let mut byte = u8::try_from(length % 128).unwrap_or(0);
            length /= 128;
            if length > 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if length == 0 {
                break;
            }
        }
        out.extend(body);
        Ok(out)
    }

    /// Decodes a packet from its fixed-header byte and body. Strings must
    /// be UTF-8 without U+0000, a published topic has no wildcard, a
    /// filter is well formed, and `CONNECT` must say MQTT 3.1.1.
    ///
    /// # Errors
    ///
    /// A malformed packet, with the offset of the field at fault.
    #[allow(clippy::too_many_lines, reason = "one arm per packet type")]
    pub fn decode(header: u8, body: &[u8]) -> Result<Self, MqttError> {
        struct Cursor<'a> {
            body: &'a [u8],
            at: usize,
        }
        impl<'a> Cursor<'a> {
            fn take(&mut self, count: usize) -> Result<&'a [u8], MqttError> {
                let slice = self
                    .at
                    .checked_add(count)
                    .and_then(|end| self.body.get(self.at..end))
                    .ok_or(MqttError::Truncated { offset: self.at })?;
                self.at += count;
                Ok(slice)
            }
            fn byte(&mut self) -> Result<u8, MqttError> {
                Ok(self.take(1)?[0])
            }
            fn u16(&mut self) -> Result<u16, MqttError> {
                let bytes = self.take(2)?;
                Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
            }
            fn bytes(&mut self) -> Result<&'a [u8], MqttError> {
                let length = usize::from(self.u16()?);
                self.take(length)
            }
            fn text(&mut self, what: &'static str) -> Result<String, MqttError> {
                let offset = self.at;
                let text = std::str::from_utf8(self.bytes()?)
                    .map_err(|_| MqttError::Malformed { offset, what })?;
                if text.contains('\0') {
                    return Err(MqttError::Malformed { offset, what });
                }
                Ok(text.to_owned())
            }
            fn filter(&mut self) -> Result<String, MqttError> {
                let (offset, what) = (self.at, "topic filter");
                let filter = self.text(what)?;
                if valid_filter(&filter) {
                    Ok(filter)
                } else {
                    Err(MqttError::Malformed { offset, what })
                }
            }
            fn rest(&self) -> &'a [u8] {
                &self.body[self.at.min(self.body.len())..]
            }
        }
        let malformed = |offset, what| MqttError::Malformed { offset, what };
        let mut cursor = Cursor { body, at: 0 };
        // The fixed header's low bits: fixed per type, except PUBLISH's.
        let reserved = match header >> 4 {
            3 => None,
            6 | 8 | 10 => Some(0x02),
            _ => Some(0x00),
        };
        if reserved.is_some_and(|bits| header & 0x0F != bits) {
            return Err(malformed(0, "fixed header flags"));
        }
        if header >> 4 == 3 && header & 0x06 == 0 && header & 0x08 != 0 {
            return Err(malformed(0, "DUP on an at-most-once PUBLISH"));
        }
        Ok(match header >> 4 {
            1 => {
                let name = cursor.text("protocol name")?;
                let level = cursor.byte()?;
                if name != "MQTT" || level != 4 {
                    return Err(malformed(0, "protocol (only MQTT 3.1.1, level 4)"));
                }
                let flags_at = cursor.at;
                let flags = cursor.byte()?;
                if flags & 0x01 != 0 {
                    return Err(malformed(flags_at, "reserved connect flag"));
                }
                let keep_alive = cursor.u16()?;
                let client_id = cursor.text("client id")?;
                let will = if flags & 0x04 != 0 {
                    let topic_at = cursor.at;
                    let topic = cursor.text("will topic")?;
                    if !valid_topic(&topic) {
                        return Err(malformed(topic_at, "will topic"));
                    }
                    let payload = cursor.bytes()?.to_vec();
                    Some(BusMessage {
                        topic,
                        payload,
                        qos: QoS::from_level((flags >> 3) & 0x03)
                            .ok_or(malformed(flags_at, "will QoS"))?,
                        retain: flags & 0x20 != 0,
                    })
                } else if flags & 0x38 != 0 {
                    return Err(malformed(flags_at, "will flags without a will"));
                } else {
                    None
                };
                let login = if flags & 0x80 != 0 {
                    let username = cursor.text("user name")?;
                    let password =
                        if flags & 0x40 != 0 { Some(cursor.bytes()?.to_vec()) } else { None };
                    Some(Login { username, password })
                } else if flags & 0x40 != 0 {
                    return Err(malformed(flags_at, "password without a user name"));
                } else {
                    None
                };
                Self::Connect {
                    client_id,
                    clean_session: flags & 0x02 != 0,
                    keep_alive,
                    will,
                    login,
                }
            }
            2 => {
                let bytes = cursor.take(2)?;
                Self::ConnAck { session_present: bytes[0] & 1 != 0, code: bytes[1] }
            }
            3 => {
                let qos = QoS::from_level((header >> 1) & 0x03).ok_or(malformed(0, "QoS"))?;
                let topic = cursor.text("topic")?;
                if !valid_topic(&topic) {
                    return Err(malformed(0, "topic"));
                }
                let id = if qos == QoS::AtMostOnce {
                    None
                } else {
                    let id_at = cursor.at;
                    match cursor.u16()? {
                        0 => return Err(malformed(id_at, "packet id 0")),
                        id => Some(id),
                    }
                };
                let payload = cursor.rest().to_vec();
                Self::Publish {
                    message: BusMessage { topic, payload, qos, retain: header & 1 != 0 },
                    id,
                    duplicate: header & 0x08 != 0,
                }
            }
            4 => Self::PubAck(cursor.u16()?),
            5 => Self::PubRec(cursor.u16()?),
            6 => Self::PubRel(cursor.u16()?),
            7 => Self::PubComp(cursor.u16()?),
            8 => {
                let id = cursor.u16()?;
                let mut filters = Vec::new();
                while cursor.at < body.len() {
                    let filter = cursor.filter()?;
                    let qos_at = cursor.at;
                    let qos = QoS::from_level(cursor.byte()?).ok_or(malformed(qos_at, "QoS"))?;
                    filters.push((filter, qos));
                }
                if filters.is_empty() {
                    return Err(malformed(cursor.at, "SUBSCRIBE without a filter"));
                }
                Self::Subscribe { id, filters }
            }
            9 => {
                let id = cursor.u16()?;
                Self::SubAck { id, granted: cursor.rest().to_vec() }
            }
            10 => {
                let id = cursor.u16()?;
                let mut filters = Vec::new();
                while cursor.at < body.len() {
                    filters.push(cursor.filter()?);
                }
                if filters.is_empty() {
                    return Err(malformed(cursor.at, "UNSUBSCRIBE without a filter"));
                }
                Self::Unsubscribe { id, filters }
            }
            11 => Self::UnsubAck(cursor.u16()?),
            12 => Self::PingReq,
            13 => Self::PingResp,
            14 => Self::Disconnect,
            kind => return Err(MqttError::Unsupported { kind }),
        })
    }

    /// Reads one packet of at most [`DEFAULT_MAX_PACKET_SIZE`] bytes.
    ///
    /// # Errors
    ///
    /// The stream ended, or the packet was malformed or too large.
    pub async fn read(stream: &mut (impl AsyncRead + Unpin)) -> Result<Self, MqttError> {
        Self::read_limited(stream, DEFAULT_MAX_PACKET_SIZE).await
    }

    /// Reads one packet whose remaining length is at most `max_size`
    /// bytes; the length (at most four bytes) is checked before its body
    /// is allocated or read.
    ///
    /// # Errors
    ///
    /// The stream ended, or the packet was malformed or too large.
    pub async fn read_limited(
        stream: &mut (impl AsyncRead + Unpin),
        max_size: usize,
    ) -> Result<Self, MqttError> {
        let header = stream.read_u8().await?;
        let (mut length, mut last) = (0, false);
        let mut index = 0;
        while !last {
            (length, last) = with_length_byte(length, index, stream.read_u8().await?)?;
            index += 1;
        }
        if length > max_size {
            return Err(MqttError::TooLarge { length, limit: max_size });
        }
        let mut body = vec![0u8; length];
        stream.read_exact(&mut body).await?;
        Self::decode(header, &body)
    }
}

/// `length` with byte `index` of a packet's length added, and whether that
/// was the last one: four bytes at the most.
#[cfg_attr(never_panics, no_panic::no_panic)]
fn with_length_byte(length: usize, index: u32, byte: u8) -> Result<(usize, bool), MqttError> {
    let last = byte & 0x80 == 0;
    if index > 3 || (index == 3 && !last) {
        return Err(MqttError::LengthTooLong);
    }
    Ok((length | usize::from(byte & 0x7F) << (7 * index), last))
}

/// Links it for the proof: what nothing calls is left out, and proves nothing.
#[cfg(never_panics)]
#[used]
static LINKED: fn(usize, u32, u8) -> Result<(usize, bool), MqttError> = with_length_byte;

/// Who a connection is, and what it may do.
///
/// Each answer is "yes", "no", or an error: it could not be found out, as when
/// a database is down. An error lets nobody in and nothing through, and is
/// logged, once a minute at most. The client is not told "no": its connection
/// is refused as not possible now (return code 3) or closed, so that it comes
/// again. Never answer "no" for what you could not ask, or a device takes its
/// password for a wrong one, and a session loses its filters.
///
/// The methods are called on the connection's own task, `may_publish` for
/// every message, and none is async. Answer from memory; an authority that
/// waits for a database or a network holds up the other connections of that
/// thread, so let it read the rights once, as somebody logs in, and on a
/// runtime of several threads inside `tokio::task::block_in_place`. Give what
/// waits a time limit of its own: anybody may try to log in, and each attempt
/// would hold a thread for as long as it waits.
pub trait Authority: Send + Sync + 'static {
    /// The principal `login` proves for `client_id`, or `None` to refuse
    /// the connection (return code 4 when credentials were sent, else 5).
    ///
    /// # Errors
    ///
    /// It could not be found out: the connection is refused with return code 3
    /// (server unavailable).
    fn authenticate(
        &self,
        client_id: &str,
        login: Option<&Login>,
    ) -> Result<Option<Principal>, AppError>;
    /// Whether `principal` may publish to `topic` (its will included).
    ///
    /// # Errors
    ///
    /// It could not be found out: nobody gets the message, and the connection
    /// is closed without an acknowledgement (at a will, refused with return
    /// code 3).
    fn may_publish(&self, principal: &Principal, topic: &str) -> Result<bool, AppError>;
    /// Whether `principal` may subscribe to `filter`. Asked for each `SUBSCRIBE`,
    /// and for each filter of a session that is resumed. `false` takes that
    /// one from the session for good, with what waited for it.
    ///
    /// # Errors
    ///
    /// It could not be found out: the connection is closed, and none of the
    /// filters asked for with this one is subscribed to. A session that was to
    /// be resumed keeps all it has, and the connection is refused with return
    /// code 3.
    fn may_subscribe(&self, principal: &Principal, filter: &str) -> Result<bool, AppError>;
}

/// An authority that could not say who somebody is. (A client that is sent
/// away comes again at once.)
static WHO: Mutex<Seldom> = Mutex::new(Seldom::new());

/// An authority that could not say what somebody may do. No login ends it:
/// who somebody is may be known all the while.
static WHAT: Mutex<Seldom> = Mutex::new(Seldom::new());

/// The authority's answer; an error is logged in `line` as `what` it leaves
/// undone.
fn asked<T>(line: &Mutex<Seldom>, what: &str, answer: Result<T, AppError>) -> Option<T> {
    match answer {
        Ok(answer) => Some(answer),
        Err(error) => {
            let what =
                format!("rustnative-sync: MQTT: the authority could not be asked, so {what}");
            Seldom::say(line, &what, &error.to_string());
            None
        }
    }
}

/// Anyone may connect, as the one principal `anonymous`, and publish and
/// subscribe to anything; any client may take over any client id. For a
/// broker on loopback, or one whose application checks nothing else.
#[derive(Debug, Clone, Copy, Default)]
pub struct Anonymous;

impl Authority for Anonymous {
    fn authenticate(&self, _: &str, _: Option<&Login>) -> Result<Option<Principal>, AppError> {
        Ok(Some(Principal::anonymous()))
    }
    fn may_publish(&self, _: &Principal, _: &str) -> Result<bool, AppError> {
        Ok(true)
    }
    fn may_subscribe(&self, _: &Principal, _: &str) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// A table of users: a user name and password authenticate as the
/// principal of that name, which may publish to topics its publish
/// filters match and subscribe to filters its subscribe filters cover
/// (`devices/+/status` covers `devices/t-1/status`, not `devices/#`).
/// A user connects only with its own client ids: its name, or its name
/// followed by `/` (`cloud`, `cloud/worker-2`), so no user can hold
/// another's id. Where two names could claim an id (`a` and `a/b` for
/// `a/b/c`), the longer name owns it.
#[derive(Default)]
pub struct Acl {
    users: BTreeMap<String, AclUser>,
}

struct AclUser {
    // ponytail: the password is kept as given; an application with a
    // credential store implements `Authority` over its own hashes.
    password: Secret<Vec<u8>>,
    publish: Vec<String>,
    subscribe: Vec<String>,
}

impl Acl {
    /// An empty table: nobody may connect.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds (or replaces) `name`, with its password and topic filters.
    #[must_use]
    pub fn user(
        mut self,
        name: &str,
        password: &[u8],
        publish: &[&str],
        subscribe: &[&str],
    ) -> Self {
        let owned = |filters: &[&str]| filters.iter().map(|&filter| filter.to_owned()).collect();
        self.users.insert(
            name.to_owned(),
            AclUser {
                password: Secret::new(password.to_vec()),
                publish: owned(publish),
                subscribe: owned(subscribe),
            },
        );
        self
    }
}

impl Authority for Acl {
    fn authenticate(
        &self,
        client_id: &str,
        login: Option<&Login>,
    ) -> Result<Option<Principal>, AppError> {
        let Some(login) = login else { return Ok(None) };
        let password = login.password.as_deref().unwrap_or_default();
        // A name that is no user's, and a password of another length, cost
        // the same comparison: the time of a refusal names no user.
        let held = self.users.get(&login.username).map(|user| user.password.expose().as_slice());
        let held = held.filter(|held| held.len() == password.len());
        let equal = rustnative_core::secret::constant_time_eq(password, held.unwrap_or(password));
        let name = login.username.as_str();
        // The id belongs to the longest user name it is, or starts with
        // followed by `/`: with users `a` and `a/b`, `a/b/c` is `a/b`'s.
        let claims = |user: &str| {
            client_id
                .strip_prefix(user)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let owner = self.users.keys().filter(|user| claims(user)).max_by_key(|user| user.len());
        let own_id = owner.is_some_and(|owner| owner == name);
        Ok((equal && held.is_some() && own_id).then(|| Principal::named(name)))
    }
    fn may_publish(&self, principal: &Principal, topic: &str) -> Result<bool, AppError> {
        let user = self.users.get(principal.name().unwrap_or_default());
        Ok(user.is_some_and(|user| user.publish.iter().any(|rule| topic_matches(rule, topic))))
    }
    fn may_subscribe(&self, principal: &Principal, filter: &str) -> Result<bool, AppError> {
        let user = self.users.get(principal.name().unwrap_or_default());
        Ok(user.is_some_and(|user| user.subscribe.iter().any(|rule| filter_covers(rule, filter))))
    }
}

/// A broker served over MQTT: a [`Broker`], the [`Authority`] its clients
/// answer to, and the [`MqttLimits`] they are held to.
#[derive(Clone)]
pub struct MqttServer {
    broker: Broker,
    authority: Arc<dyn Authority>,
    limits: MqttLimits,
    slots: Arc<tokio::sync::Semaphore>,
    connecting: Arc<Mutex<HashMap<IpAddr, usize>>>,
    plaintext_beyond_loopback: bool,
}

/// A connection that has not logged in, counted for its address until dropped.
struct Connecting {
    of: Arc<Mutex<HashMap<IpAddr, usize>>>,
    address: IpAddr,
}

impl Drop for Connecting {
    fn drop(&mut self) {
        let mut all = self.of.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = all.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                all.remove(&self.address);
            }
        }
    }
}

impl MqttServer {
    /// Serves `broker` to clients `authority` admits, within `limits`.
    #[must_use]
    pub fn new(broker: Broker, authority: impl Authority, mut limits: MqttLimits) -> Self {
        // Below the 65 535 packet ids, so a free one always exists.
        limits.max_inflight = limits.max_inflight.clamp(1, usize::from(u16::MAX) - 1);
        Self {
            broker,
            authority: Arc::new(authority),
            limits,
            slots: Arc::new(tokio::sync::Semaphore::new(limits.max_connections)),
            connecting: Arc::default(),
            plaintext_beyond_loopback: false,
        }
    }

    /// Lets [`MqttServer::serve`] accept plain TCP on a listener bound
    /// beyond loopback, where passwords and messages cross the network
    /// unencrypted. Prefer TLS through
    /// [`MqttServer::serve_stream_from`].
    #[must_use]
    pub fn insecure_plaintext_beyond_loopback(mut self) -> Self {
        self.plaintext_beyond_loopback = true;
        self
    }

    /// Serves plain TCP on `listener` until the listener itself fails. An
    /// accept error a peer or a passing shortage of file descriptors
    /// caused is waited out.
    ///
    /// # Errors
    ///
    /// At once, `PermissionDenied` for a listener bound beyond loopback
    /// without [`MqttServer::insecure_plaintext_beyond_loopback`]; later,
    /// the error that made the listener unusable.
    pub async fn serve(self, listener: TcpListener) -> io::Result<()> {
        let address = listener.local_addr()?;
        if !address.ip().is_loopback() && !self.plaintext_beyond_loopback {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing plain MQTT on {address}, beyond loopback: serve TLS streams with \
                     `serve_stream_from`, or opt in with `insecure_plaintext_beyond_loopback`"
                ),
            ));
        }
        loop {
            let (stream, peer) = crate::listen::accept(&listener).await?;
            let server = self.clone();
            tokio::spawn(catch_async(async move {
                server.serve_stream_from(stream, peer.ip()).await;
            }));
        }
    }

    /// Serves one connection the application accepted, for example after
    /// its TLS handshake. Past [`MqttLimits::max_connections`] the stream
    /// is closed at once. Prefer [`MqttServer::serve_stream_from`] where the
    /// client's address is known.
    pub async fn serve_stream<S>(&self, stream: S)
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        self.connection(stream, None).await;
    }

    /// As [`MqttServer::serve_stream`], for a client at `address`, which holds
    /// [`MqttLimits::max_connecting_per_address`] places at most before it logs
    /// in. Behind a proxy it is the client's address, not the proxy's.
    pub async fn serve_stream_from<S>(&self, stream: S, address: IpAddr)
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let Some(connecting) = self.connecting(address) else { return };
        self.connection(stream, Some(connecting)).await;
    }

    /// A place among those from `address` that have not logged in.
    fn connecting(&self, address: IpAddr) -> Option<Connecting> {
        let address = crate::live::client_bucket(address);
        let mut all = self.connecting.lock().unwrap_or_else(PoisonError::into_inner);
        if all.get(&address).is_some_and(|held| *held >= self.limits.max_connecting_per_address) {
            return None;
        }
        *all.entry(address).or_default() += 1;
        Some(Connecting { of: Arc::clone(&self.connecting), address })
    }

    async fn connection<S>(&self, stream: S, connecting: Option<Connecting>)
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let Ok(_slot) = Arc::clone(&self.slots).try_acquire_owned() else { return };
        let limits = self.limits;
        let (mut reader, mut writer) =
            tokio::io::split(WriteDeadline::new(stream, WRITE_WINDOW, limits.min_send_rate));
        let first = Packet::read_limited(&mut reader, limits.max_packet_size);
        let Ok(Ok(Packet::Connect { client_id, clean_session, keep_alive, will, login })) =
            tokio::time::timeout(limits.connect_timeout, first).await
        else {
            return;
        };
        let idle = idle_timeout(keep_alive, limits.max_keep_alive);
        let refuse = |code| Packet::ConnAck { session_present: false, code };
        let known = asked(
            &WHO,
            "a login was refused as not possible now",
            self.authority.authenticate(&client_id, login.as_ref()),
        );
        let principal = match known {
            Some(Some(principal)) => principal,
            Some(None) => {
                send(&mut writer, &refuse(if login.is_some() { 4 } else { 5 })).await;
                return;
            }
            None => {
                send(&mut writer, &refuse(3)).await;
                return;
            }
        };
        Seldom::rest(&WHO, "the MQTT authority answers logins again", "logins were refused");
        let allowed = will.as_ref().map_or(Some(true), |will| {
            asked(
                &WHAT,
                "a login with a will was refused as not possible now",
                self.authority.may_publish(&principal, &will.topic),
            )
        });
        if allowed != Some(true) {
            send(&mut writer, &refuse(if allowed.is_some() { 5 } else { 3 })).await;
            return;
        }
        let connect = Connect { client_id, clean_session, will };
        let may_subscribe = |filter: &str| self.authority.may_subscribe(&principal, filter);
        let attached = asked(
            &WHAT,
            "a session was not resumed, and keeps what it has",
            self.broker.attach_asking(&principal, connect, may_subscribe),
        );
        let Some(attached) = attached else {
            send(&mut writer, &refuse(3)).await;
            return;
        };
        let bus = match attached {
            Ok(bus) => bus,
            Err(refused) => {
                let code = match refused {
                    Refused::TooManySessions | Refused::TooManySessionsForPrincipal => 3,
                    Refused::EmptyClientId | Refused::TakenByAnother => 2,
                };
                send(&mut writer, &refuse(code)).await;
                return;
            }
        };
        drop(connecting);
        let accepted = Packet::ConnAck { session_present: bus.session_present(), code: 0 };
        if !send(&mut writer, &accepted).await {
            bus.vanish();
            return;
        }
        self.session(bus, &principal, reader, writer, idle).await;
    }

    async fn session<S>(
        &self,
        mut bus: LocalBus,
        principal: &Principal,
        mut reader: ReadHalf<WriteDeadline<S>>,
        mut writer: Writes<S>,
        idle: Duration,
    ) where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        // Packets are read on their own task: a read dropped half-way by
        // `select!` would lose the bytes it had consumed. The task ends with
        // this call, also when the authority panics.
        let (packets_in, mut packets) = mpsc::channel(1);
        let max_packet_size = self.limits.max_packet_size;
        let mut reading = JoinSet::new();
        reading.spawn(catch_async(async move {
            while let Ok(Ok(packet)) =
                tokio::time::timeout(idle, Packet::read_limited(&mut reader, max_packet_size)).await
            {
                if packets_in.send(packet).await.is_err() {
                    break;
                }
            }
        }));
        let kicked = bus.kicked();
        // What an earlier connection sent and the client did not acknowledge
        // comes first, under the ids it had: by them the client knows what
        // it has already.
        let mut open = true;
        for (id, message) in bus.unacknowledged() {
            let packet = match message {
                Some(message) => Packet::Publish { message, id: Some(id), duplicate: true },
                None => Packet::PubRel(id),
            };
            let Ok(bytes) = packet.encode() else {
                open = false;
                break;
            };
            open = write_until(&kicked, &mut writer, &bytes).await;
            if !open {
                break;
            }
        }
        // A delivery taken from the buffer that a newer connection has to send.
        let mut unsent = None;
        let mut graceful = false;
        while open {
            let room = bus.inflight() < self.limits.max_inflight;
            tokio::select! {
                // Taken over, or fallen behind: end even while waiting
                // for acknowledgements.
                () = kicked.notified() => break,
                delivery = bus.incoming.recv(), if room => {
                    // `None`: the session dropped this connection.
                    let Some(message) = delivery else { break };
                    let id = if message.qos == QoS::AtMostOnce {
                        None
                    } else {
                        let Some(id) = bus.next_id() else {
                            unsent = Some(message);
                            break;
                        };
                        Some(id)
                    };
                    let packet = Packet::Publish { message, id, duplicate: false };
                    let bytes = match packet.encode() {
                        Ok(bytes) => bytes,
                        // MQTT cannot carry it (a topic past 65 535 bytes,
                        // published by the server).
                        Err(error) => {
                            bus.undeliverable(&error);
                            continue;
                        }
                    };
                    if let (Some(id), Packet::Publish { message, .. }) = (id, packet)
                        && let Err(message) = bus.sending(id, message) {
                            unsent = Some(message);
                            break;
                        }
                    open = write_until(&kicked, &mut writer, &bytes).await;
                }
                packet = packets.recv() => {
                    let Some(packet) = packet else { break };
                    let reply = match packet {
                        Packet::Publish { message, id, .. } => {
                            let allowed = asked(
                                &WHAT,
                                "a message was not taken and its connection closed",
                                self.authority.may_publish(principal, &message.topic),
                            );
                            if allowed != Some(true) {
                                break;
                            }
                            match (message.qos, id) {
                                (QoS::AtMostOnce, _) => { bus.publish(&message); None }
                                // Acknowledged only once every subscriber has
                                // it or its persistent session keeps it.
                                (QoS::AtLeastOnce, Some(id)) => { bus.publish_waiting(&message).await; Some(Packet::PubAck(id)) }
                                // A newer connection has the session: the
                                // client goes on there, and an answer from
                                // here would have it forget the exchange.
                                (QoS::ExactlyOnce, Some(id)) => {
                                    if !bus.publish_exactly_once(&message, id).await {
                                        break;
                                    }
                                    Some(Packet::PubRec(id))
                                }
                                _ => None,
                            }
                        }
                        Packet::PubRel(id) => {
                            if !bus.release(id) {
                                break;
                            }
                            Some(Packet::PubComp(id))
                        }
                        Packet::PubAck(id) | Packet::PubComp(id) => { bus.acknowledged(id); None }
                        Packet::PubRec(id) => {
                            if !bus.received(id) {
                                break;
                            }
                            Some(Packet::PubRel(id))
                        }
                        Packet::Subscribe { id, filters } => {
                            // All of them before the first is subscribed to:
                            // what cannot be asked leaves none behind.
                            let allowed: Result<Vec<bool>, AppError> = filters
                                .iter()
                                .map(|(filter, _)| self.authority.may_subscribe(principal, filter))
                                .collect();
                            let Some(allowed) = asked(
                                &WHAT,
                                "a subscription was not made and its connection closed",
                                allowed,
                            ) else {
                                break;
                            };
                            let granted = filters
                                .iter()
                                .zip(allowed)
                                .map(|((filter, qos), allowed)| {
                                    let made = allowed && bus.subscribe(filter, *qos);
                                    if made { qos.level() } else { 0x80 }
                                })
                                .collect();
                            Some(Packet::SubAck { id, granted })
                        }
                        Packet::Unsubscribe { id, filters } => {
                            for filter in &filters {
                                bus.unsubscribe(filter);
                            }
                            Some(Packet::UnsubAck(id))
                        }
                        Packet::PingReq => Some(Packet::PingResp),
                        Packet::Disconnect => { graceful = true; break }
                        // A second CONNECT, or a packet only a server sends.
                        _ => break,
                    };
                    if let Some(reply) = reply {
                        let Ok(bytes) = reply.encode() else { break };
                        open = write_until(&kicked, &mut writer, &bytes).await;
                    }
                }
            }
        }
        reading.abort_all();
        // What was never sent goes back to a persistent session; it holds
        // what was sent and not acknowledged already.
        bus.hand_back(unsent);
        if graceful {
            bus.disconnect();
        } else {
            bus.vanish();
        }
    }
}

/// How long a connection with `keep_alive` may stay silent (L9-F44).
fn idle_timeout(keep_alive: u16, max: Duration) -> Duration {
    let asked = Duration::from_secs(u64::from(keep_alive));
    let honoured = if keep_alive == 0 { max } else { asked.min(max) };
    honoured * 3 / 2
}

/// The one way to write to a client: it cannot be waited for without a limit.
type Writes<S> = WriteHalf<WriteDeadline<S>>;

/// Writes `bytes` and sees them off: a stream that buffers, as a TLS one
/// does, may keep the end of them until it is flushed.
async fn put(writer: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    writer.write_all(bytes).await?;
    writer.flush().await
}

/// Writes `bytes` to a client; `false` when it failed, or read too little of
/// them ([`WriteDeadline`]).
async fn write<S: AsyncRead + AsyncWrite + Unpin>(writer: &mut Writes<S>, bytes: &[u8]) -> bool {
    put(writer, bytes).await.is_ok()
}

/// [`write`], given up when `kicked`: a client that reads slowly can take long
/// over one message, and its session may be another connection's by then.
async fn write_until<S: AsyncRead + AsyncWrite + Unpin>(
    kicked: &Notify,
    writer: &mut Writes<S>,
    bytes: &[u8],
) -> bool {
    tokio::select! {
        () = kicked.notified() => false,
        written = write(writer, bytes) => written,
    }
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(writer: &mut Writes<S>, packet: &Packet) -> bool {
    match packet.encode() {
        Ok(bytes) => write(writer, &bytes).await,
        Err(_) => false,
    }
}

/// The keep-alive [`MqttClient`] asks for, in seconds; it pings at half.
const CLIENT_KEEP_ALIVE: u16 = 30;

/// The client's side of the stream that it writes to.
struct Writer {
    stream: Box<dyn AsyncWrite + Send + Unpin>,
    /// A packet was written in part, and nothing can follow it: its writer was
    /// dropped as it waited, or it failed.
    cut_off: bool,
}

impl Writer {
    async fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.cut_off {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "an earlier packet was not written to its end",
            ));
        }
        self.cut_off = true;
        put(&mut self.stream, bytes).await?;
        self.cut_off = false;
        Ok(())
    }
}

type SharedWriter = Arc<tokio::sync::Mutex<Writer>>;

/// The client's packet ids in use, so a wrapped id is never reused before
/// its acknowledgement.
#[derive(Default)]
struct PacketIds {
    used: Mutex<(u16, BTreeSet<u16>)>,
    /// SUBSCRIBE ids whose SUBACK refused a filter, until read.
    refused: Mutex<BTreeSet<u16>>,
    /// Under which the broker remembers no message of an earlier connection,
    /// where the session was resumed ([`Link::unused_id`]).
    unused: Mutex<BTreeSet<u16>>,
    /// Nobody reads any more what the broker acknowledges.
    over: AtomicBool,
    freed: Notify,
}

/// Lets nobody wait on for an acknowledgement, however the reader ends.
struct Reading(Arc<PacketIds>);

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.over.store(true, Ordering::SeqCst);
        self.0.freed.notify_waiters();
    }
}

impl PacketIds {
    /// Fails once the connection is over: it may have ended before the packet
    /// of the id waited for was acknowledged.
    fn open(&self) -> Result<(), MqttError> {
        if self.over.load(Ordering::SeqCst) {
            let why = "the connection ended before the broker's answer";
            return Err(io::Error::new(io::ErrorKind::ConnectionAborted, why).into());
        }
        Ok(())
    }

    async fn take(&self) -> Result<u16, MqttError> {
        loop {
            let freed = self.freed.notified();
            {
                let mut guard = self.used.lock().unwrap_or_else(PoisonError::into_inner);
                let (next, used) = &mut *guard;
                if used.len() < usize::from(u16::MAX) {
                    loop {
                        *next = next.wrapping_add(1).max(1);
                        if used.insert(*next) {
                            return Ok(*next);
                        }
                    }
                }
            }
            self.open()?;
            freed.await;
        }
    }

    /// The broker has forgotten what an earlier connection sent under `id`,
    /// which is the next to be taken.
    fn forgotten(&self, id: u16) {
        self.unused.lock().unwrap_or_else(PoisonError::into_inner).insert(id);
        self.used.lock().unwrap_or_else(PoisonError::into_inner).0 = id.wrapping_sub(1);
    }

    fn release(&self, id: u16) {
        self.used.lock().unwrap_or_else(PoisonError::into_inner).1.remove(&id);
        self.freed.notify_waiters();
    }

    /// Waits until `id` is acknowledged; `false` if its SUBACK refused.
    async fn acknowledged(&self, id: u16) -> Result<bool, MqttError> {
        loop {
            let freed = self.freed.notified();
            if !self.used.lock().unwrap_or_else(PoisonError::into_inner).1.contains(&id) {
                let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
                return Ok(!refused.remove(&id));
            }
            self.open()?;
            freed.await;
        }
    }
}

/// How many received messages [`MqttClient::incoming`] holds before the
/// client stops reading from the broker (which then slows or disconnects
/// it, as for any subscriber that falls behind).
const CLIENT_INCOMING: usize = 1024;

/// How many more it holds of those that came while a call of the client waited:
/// past it a call takes in nothing more, and waits only as long as it does for
/// the broker. More than a broker retains by default, so that one filter after
/// another can be subscribed to.
const CLIENT_EARLY: usize = 16 * 1024;

/// How long a call of the client waits for the broker's answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// Takes `id` back when it is dropped: its packet was not written, and nobody
/// will acknowledge it.
struct Unwritten<'a>(&'a PacketIds, u16);

impl Drop for Unwritten<'_> {
    fn drop(&mut self) {
        self.0.release(self.1);
    }
}

/// What a client writes with.
struct Link {
    writer: SharedWriter,
    ids: Arc<PacketIds>,
    /// The broker had the session already.
    resumed: bool,
}

impl Link {
    async fn write(&self, packet: &Packet) -> Result<(), MqttError> {
        let bytes = packet.encode()?;
        self.writer.lock().await.put(&bytes).await?;
        Ok(())
    }

    /// Writes `packet`, which has the packet id `id`. If it fails, or is dropped
    /// as it waits, the id is free again. (After a part of it was written, the
    /// connection takes no other packet.)
    async fn write_with(&self, id: u16, packet: &Packet) -> Result<(), MqttError> {
        let unwritten = Unwritten(&self.ids, id);
        self.write(packet).await?;
        std::mem::forget(unwritten);
        Ok(())
    }

    /// Waits for the end of the exchange `id`; `false` if its SUBACK refused.
    async fn answered(&self, id: u16, missing: &'static str) -> Result<bool, MqttError> {
        let answer = tokio::time::timeout(ANSWER_TIMEOUT, self.ids.acknowledged(id)).await;
        answer.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, missing).into()))
    }

    /// A packet id for a message to arrive exactly once. In a resumed session
    /// the broker may hold it for one of an earlier connection, whose end was
    /// lost, and would take the new message for that one's repeat: it is told
    /// first that the old exchange is over.
    async fn unused_id(&self) -> Result<u16, MqttError> {
        // ponytail: a round trip for each id, once; several at a time if a
        // resumed session has to publish many of them fast.
        loop {
            let id = self.ids.take().await?;
            let unused = &self.ids.unused;
            if !self.resumed || unused.lock().unwrap_or_else(PoisonError::into_inner).contains(&id)
            {
                return Ok(id);
            }
            self.write_with(id, &Packet::PubRel(id)).await?;
            self.answered(id, "no PUBCOMP").await?;
            self.ids.forgotten(id);
        }
    }

    async fn subscribe(&self, filter: &str, qos: QoS) -> Result<(), MqttError> {
        let id = self.ids.take().await?;
        let filters = vec![(filter.to_owned(), qos)];
        self.write_with(id, &Packet::Subscribe { id, filters }).await?;
        if self.answered(id, "no SUBACK").await? {
            Ok(())
        } else {
            Err(MqttError::SubscriptionRefused)
        }
    }

    async fn unsubscribe(&self, filter: &str) -> Result<(), MqttError> {
        let id = self.ids.take().await?;
        let filters = vec![filter.to_owned()];
        self.write_with(id, &Packet::Unsubscribe { id, filters }).await?;
        self.answered(id, "no UNSUBACK").await?;
        Ok(())
    }

    /// Writes `message`; the packet id it has, if any.
    async fn publish(&self, message: BusMessage) -> Result<Option<u16>, MqttError> {
        let id = match message.qos {
            QoS::AtMostOnce => None,
            QoS::AtLeastOnce => Some(self.ids.take().await?),
            QoS::ExactlyOnce => Some(self.unused_id().await?),
        };
        let packet = Packet::Publish { message, id, duplicate: false };
        match id {
            Some(id) => self.write_with(id, &packet).await?,
            None => self.write(&packet).await?,
        }
        Ok(id)
    }

    async fn publish_confirmed(&self, message: BusMessage) -> Result<(), MqttError> {
        if let Some(id) = self.publish(message).await? {
            self.answered(id, "the broker did not acknowledge the message").await?;
        }
        Ok(())
    }
}

/// What arrives at an [`MqttClient`], in the order it came.
pub struct Incoming {
    /// What came while a call of the client waited.
    early: VecDeque<BusMessage>,
    messages: mpsc::Receiver<BusMessage>,
}

impl Incoming {
    /// The next message, or `None` once the connection is over. It may be
    /// dropped while it waits (as by `select!`): nothing is lost by that.
    pub async fn recv(&mut self) -> Option<BusMessage> {
        match self.early.pop_front() {
            Some(message) => Some(message),
            None => self.messages.recv().await,
        }
    }

    /// The next message, if there is one now.
    ///
    /// # Errors
    ///
    /// There is none yet, or the connection is over.
    pub fn try_recv(&mut self) -> Result<BusMessage, mpsc::error::TryRecvError> {
        self.early.pop_front().map_or_else(|| self.messages.try_recv(), Ok)
    }

    /// Runs `call`, and takes in what arrives as it waits: the client reads
    /// nothing while its buffer is full, the answer to `call` neither, and
    /// whoever could empty it waits for `call`.
    async fn during<T>(&mut self, call: impl Future<Output = T>) -> T {
        let mut call = std::pin::pin!(call);
        loop {
            let room = self.early.len() < CLIENT_EARLY;
            tokio::select! {
                biased;
                done = &mut call => return done,
                Some(message) = self.messages.recv(), if room => self.early.push_back(message),
            }
        }
    }
}

/// What an [`MqttClient`] is made with, beside its [`Connect`]
/// ([`MqttClient::connect_with`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttClientOptions {
    /// The user name and password, if the broker asks for them.
    pub login: Option<Login>,
    /// The largest packet the client takes, its remaining length in bytes
    /// (default [`DEFAULT_MAX_PACKET_SIZE`]): at least the largest message
    /// anyone publishes to its topics, with the topic and four bytes more. A
    /// larger one ends the connection ([`MqttClient::closed`]).
    pub max_packet_size: usize,
    /// Whether [`MqttClient::connect_with`] sends the login over plain TCP to
    /// other machines than this one too, where anyone on the network can read
    /// it (default no). A stream of the application's own
    /// ([`MqttClient::over_with`]) is not asked.
    pub allow_plain_http: bool,
}

impl Default for MqttClientOptions {
    fn default() -> Self {
        Self { login: None, max_packet_size: DEFAULT_MAX_PACKET_SIZE, allow_plain_http: false }
    }
}

/// An MQTT client.
///
/// Each one begins without a memory of the messages before it. So **exactly
/// once ([`QoS::ExactlyOnce`]) holds within one connection only**: after a
/// break a message may be delivered again by the next, and one that was being
/// published may be missing. Give a command that must not run twice an id of
/// its own, and have the device pass over an id it has seen.
pub struct MqttClient {
    link: Link,
    /// What arrives (acknowledged once it is in this buffer of
    /// 1 024 messages; when full, the client stops reading). A call that waits
    /// for the broker takes in up to 16 384 more, so that the answer is read.
    /// It ends with the connection; [`MqttClient::closed`] says why.
    pub incoming: Incoming,
    closed: Arc<OnceLock<MqttError>>,
    reader: tokio::task::JoinHandle<Result<(), rustnative_core::panic::Caught>>,
    pinger: tokio::task::JoinHandle<Result<(), rustnative_core::panic::Caught>>,
}

impl MqttClient {
    /// Connects to the broker at `address` over plain TCP. A `login` goes to
    /// this machine only: to another, connect with a TLS stream
    /// ([`Self::over`]), or say [`MqttClientOptions::allow_plain_http`].
    ///
    /// # Errors
    ///
    /// [`MqttError::PlainText`], before anything is sent; the connection or
    /// handshake failed, or the broker refused.
    pub async fn connect(
        address: &str,
        connect: Connect,
        login: Option<Login>,
    ) -> Result<Self, MqttError> {
        let options = MqttClientOptions { login, ..MqttClientOptions::default() };
        Self::connect_with(address, connect, options).await
    }

    /// As [`MqttClient::connect`], with `options`.
    ///
    /// # Errors
    ///
    /// Those of [`MqttClient::connect`].
    pub async fn connect_with(
        address: &str,
        connect: Connect,
        options: MqttClientOptions,
    ) -> Result<Self, MqttError> {
        let url = format!("mqtt://{address}");
        let (host, port) = address.rsplit_once(':').unwrap_or((address, ""));
        // The host that is judged is the one that is connected to: a URL's ends
        // at a `#`, and the system would look up all of it.
        let read = origin(&url).filter(|(_, read, _)| read.eq_ignore_ascii_case(host));
        let plain = read.is_none() || in_the_clear(&url);
        if options.login.is_some() && !options.allow_plain_http && plain {
            return Err(MqttError::PlainText { host: host.to_owned() });
        }
        let to = match read.as_ref().map(|(_, read, _)| crate::dialled(read)) {
            Some("localhost") => format!("localhost:{port}"),
            _ => address.to_owned(),
        };
        let stream = TcpStream::connect(to).await?;
        Self::over_with(stream, connect, options).await
    }

    /// Connects over a stream the application opened, for example a TLS
    /// stream to the broker.
    ///
    /// # Errors
    ///
    /// The handshake failed, or the broker refused.
    pub async fn over<S>(
        stream: S,
        connect: Connect,
        login: Option<Login>,
    ) -> Result<Self, MqttError>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let options = MqttClientOptions { login, ..MqttClientOptions::default() };
        Self::over_with(stream, connect, options).await
    }

    /// As [`MqttClient::over`], with `options`.
    ///
    /// # Errors
    ///
    /// The handshake failed, or the broker refused.
    pub async fn over_with<S>(
        stream: S,
        connect: Connect,
        options: MqttClientOptions,
    ) -> Result<Self, MqttError>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let MqttClientOptions { login, max_packet_size, allow_plain_http: _ } = options;
        let (mut reader, mut writer) = tokio::io::split(stream);
        let packet = Packet::Connect {
            client_id: connect.client_id,
            clean_session: connect.clean_session,
            keep_alive: CLIENT_KEEP_ALIVE,
            will: connect.will,
            login,
        };
        put(&mut writer, &packet.encode()?).await?;
        let resumed = match Packet::read(&mut reader).await? {
            Packet::ConnAck { code: 0, session_present } => session_present,
            Packet::ConnAck { code, .. } => return Err(MqttError::Refused { code }),
            _ => return Err(MqttError::Malformed { offset: 0, what: "reply to CONNECT" }),
        };
        let writer = Writer { stream: Box::new(writer), cut_off: false };
        let writer = Arc::new(tokio::sync::Mutex::new(writer));
        let ids = Arc::new(PacketIds::default());
        let (deliver, messages) = mpsc::channel(CLIENT_INCOMING);
        let responder = Arc::clone(&writer);
        let acknowledged = Arc::clone(&ids);
        let closed = Arc::new(OnceLock::new());
        let closing = Arc::clone(&closed);
        let reading = Reading(Arc::clone(&ids));
        let reader = tokio::spawn(catch_async(async move {
            let _reading = reading;
            let mut seen_exactly_once = BTreeSet::new();
            let why = loop {
                let packet = match Packet::read_limited(&mut reader, max_packet_size).await {
                    Ok(packet) => packet,
                    Err(error) => break error,
                };
                let reply = match packet {
                    Packet::Publish { message, id, .. } => match (message.qos, id) {
                        (QoS::AtLeastOnce, Some(id)) => {
                            #[expect(
                                clippy::let_underscore_must_use,
                                reason = "the subscriber may have dropped its receiver; the broker is still acknowledged"
                            )]
                            let _ = deliver.send(message).await;
                            Some(Packet::PubAck(id))
                        }
                        (QoS::ExactlyOnce, Some(id)) => {
                            if seen_exactly_once.insert(id) {
                                #[expect(
                                    clippy::let_underscore_must_use,
                                    reason = "the subscriber may have dropped its receiver; the broker is still acknowledged"
                                )]
                                let _ = deliver.send(message).await;
                            }
                            Some(Packet::PubRec(id))
                        }
                        _ => {
                            #[expect(
                                clippy::let_underscore_must_use,
                                reason = "the subscriber may have dropped its receiver; the broker is still acknowledged"
                            )]
                            let _ = deliver.send(message).await;
                            None
                        }
                    },
                    Packet::PubRel(id) => {
                        seen_exactly_once.remove(&id);
                        Some(Packet::PubComp(id))
                    }
                    Packet::PubRec(id) => Some(Packet::PubRel(id)),
                    Packet::SubAck { id, granted } => {
                        if granted.contains(&0x80) {
                            acknowledged
                                .refused
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(id);
                        }
                        acknowledged.release(id);
                        None
                    }
                    Packet::PubAck(id) | Packet::PubComp(id) | Packet::UnsubAck(id) => {
                        acknowledged.release(id);
                        None
                    }
                    _ => None,
                };
                if let Some(reply) = reply {
                    let bytes = match reply.encode() {
                        Ok(bytes) => bytes,
                        Err(error) => break error,
                    };
                    if let Err(error) = responder.lock().await.put(&bytes).await {
                        break error.into();
                    }
                }
            };
            // It is known why before `incoming` ends. Then the broker is told:
            // a connection that is not read would keep the session attached.
            closing.get_or_init(|| why);
            drop(deliver);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the connection is over, whether the broker hears of it or not"
            )]
            let _ = responder.lock().await.stream.shutdown().await;
        }));
        let pinging = Arc::clone(&writer);
        let pinger = tokio::spawn(catch_async(async move {
            let every = Duration::from_secs(u64::from(CLIENT_KEEP_ALIVE / 2));
            loop {
                tokio::time::sleep(every).await;
                let Ok(bytes) = Packet::PingReq.encode() else { break };
                if pinging.lock().await.put(&bytes).await.is_err() {
                    break;
                }
            }
        }));
        let incoming = Incoming { early: VecDeque::new(), messages };
        Ok(Self { link: Link { writer, ids, resumed }, incoming, closed, reader, pinger })
    }

    /// Why the connection ended, once it has (`incoming` ends then too), and
    /// `None` while it is open. [`MqttError::TooLarge`]: a message is larger
    /// than [`MqttClientOptions::max_packet_size`]; a persistent session has
    /// it still, so connect again with a larger limit.
    #[must_use]
    pub fn closed(&self) -> Option<&MqttError> {
        self.closed.get()
    }

    /// Subscribes, and waits for the broker's SUBACK, so a message
    /// published after it returns is delivered.
    ///
    /// # Errors
    ///
    /// The connection failed, no SUBACK came within 10 s, the filter is
    /// longer than MQTT can carry, or the broker refused the filter
    /// ([`MqttError::SubscriptionRefused`]).
    pub async fn subscribe(&mut self, filter: &str, qos: QoS) -> Result<(), MqttError> {
        self.incoming.during(self.link.subscribe(filter, qos)).await
    }

    /// Ends the subscription to `filter`, as it was subscribed to, and waits
    /// for the broker's UNSUBACK: nothing published after it returns comes for
    /// that filter. What was on its way still arrives. A persistent session
    /// keeps its filters across connections, so this is how it gets rid of one.
    ///
    /// # Errors
    ///
    /// The connection failed, no UNSUBACK came within 10 s, or the filter is
    /// longer than MQTT can carry.
    pub async fn unsubscribe(&mut self, filter: &str) -> Result<(), MqttError> {
        self.incoming.during(self.link.unsubscribe(filter)).await
    }

    /// Publishes. At `QoS` 1 and 2 it takes a packet id no unacknowledged
    /// message holds, waiting if all 65 535 are in flight. It does not wait
    /// for the acknowledgement: if the connection breaks, the message may not
    /// have arrived, and no later connection sends it again. Where that must
    /// be known, use [`Self::publish_confirmed`]. In a persistent session that
    /// was resumed, one at `QoS` 2 waits for a round trip first, once for each
    /// packet id: the broker may hold a message of an earlier connection under
    /// it, and would take the new one for that.
    ///
    /// Dropped while it waits, it may leave a packet half written, and then the
    /// connection takes no other: put a time limit around it only to give the
    /// connection up.
    ///
    /// # Errors
    ///
    /// The connection failed, or the message is longer than MQTT can carry.
    pub async fn publish(&mut self, message: BusMessage) -> Result<(), MqttError> {
        self.incoming.during(self.link.publish(message)).await?;
        Ok(())
    }

    /// Publishes, and at `QoS` 1 and 2 waits until the broker has the message.
    /// At `QoS` 0 nobody says that, and it is [`Self::publish`].
    ///
    /// # Errors
    ///
    /// As [`Self::publish`], or the connection ended first, or no answer came
    /// within 10 s: the message may have arrived or not. Publish it again, and
    /// it may arrive twice.
    pub async fn publish_confirmed(&mut self, message: BusMessage) -> Result<(), MqttError> {
        self.incoming.during(self.link.publish_confirmed(message)).await
    }

    /// Says goodbye (no will), and shuts the stream down (for TLS, its
    /// `close_notify`).
    pub async fn disconnect(self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "disconnecting is best effort: the broker treats a dropped connection the same"
        )]
        let _ = self.link.write(&Packet::Disconnect).await;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "disconnecting is best effort: the broker treats a dropped connection the same"
        )]
        let _ = self.link.writer.lock().await.stream.shutdown().await;
    }

    /// Drops the connection without a word (the will is published).
    pub fn vanish(self) {
        drop(self);
    }
}

impl Drop for MqttClient {
    fn drop(&mut self) {
        self.reader.abort();
        self.pinger.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::{Anonymous, MqttClient, MqttLimits, MqttServer, WHAT, WHO};
    use crate::bus::{Broker, Connect};
    use crate::live::Seldom;

    // Found in review: logins went on while nobody could say who may publish.
    // Each login ended the line about that, which then said every minute that
    // the authority answers again, and its reason never a second time.
    #[tokio::test]
    async fn a_login_ends_the_line_about_logins_and_no_other() {
        for line in [&WHO, &WHAT] {
            *line.lock().unwrap() = Seldom::missed(3);
        }
        let (mine, theirs) = tokio::io::duplex(1024);
        let server = MqttServer::new(Broker::new(), Anonymous, MqttLimits::default());
        tokio::spawn(async move { server.serve_stream(theirs).await });
        let connect = Connect { client_id: "one".into(), clean_session: true, will: None };
        let _client = MqttClient::over(mine, connect, None).await.unwrap();
        let left = [&WHO, &WHAT].map(|line| line.lock().unwrap().left_out());
        assert_eq!(left, [0, 3]);
    }
}

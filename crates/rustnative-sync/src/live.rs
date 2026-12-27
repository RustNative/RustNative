//! Server-interactive mode: a component tree per connection on the
//! server, its trees sent to the client, the client's events sent back.
//!
//! - The server ([`LiveServer`]) runs each session's `ComponentTree` on its
//!   own thread (trees are not `Send`), renders after every event and task,
//!   and sends the tree as a [`WireNode`] whenever it changed.
//! - The client ([`LiveClient`] and the [`RemoteView`] component) shows the
//!   latest tree through the ordinary reconciler and sends events back.
//!   A control's new value (a text, a number, a tick, a choice, a tab, a
//!   date) shows at once and stays until the server has answered it; then
//!   the server's tree says what it is.
//! - A session belongs to the connection that started it: its id and its
//!   secret are 128-bit random tokens, sent only to that connection
//!   ([`ServerFrame::Welcome`]), and a resume must present both. Another
//!   client naming the id gets a fresh session of its own.
//! - A dropped connection reconnects with its session id and secret:
//!   within the grace period the server still holds the tree, and nothing
//!   is lost. After it, or on another instance, the client offers the
//!   sealed state it last received, and the new session starts from it.
//!   Sealed state is AES-256-GCM under the deployment's key
//!   (`LiveServer::seal_snapshots`, `server` feature), bound to the
//!   session, its secret, and an expiry: a client can carry it but never
//!   read, forge, or reuse it for another session. Without a key no state
//!   leaves the server, and such a session starts fresh.
//! - [`LiveServer::drain`] (a deploy) sends every client its sealed state
//!   and where to reconnect; the clients move to the new instance without
//!   losing state.
//! - The server, not the client, decides what an event may touch: the
//!   core refuses input at a node that is disabled, hidden, or not in the
//!   session's tree (`ComponentTree::dispatch`), and a wire key longer than
//!   [`MAX_WIRE_KEY`] is dropped before it.
//! - One client address holds at most
//!   [`DEFAULT_MAX_SESSIONS_PER_CLIENT`] sessions, and a connection sending
//!   more than [`MAX_CLIENT_FRAMES_PER_SECOND`] frames is closed.
//!
//! The transport is a WebSocket carrying JSON frames.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use rustnative_core::panic::catch_async;
use rustnative_core::wire::{WireKeys, WireKind, WireNode};
use rustnative_core::{Component, ComponentTree, Control, Event, Node};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, mpsc as async_mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;

/// An event, as it travels from the client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WireEvent {
    /// A click.
    Click {
        /// The node's wire key.
        target: String,
    },
    /// New text: the text itself, also of a masked field, and `Debug` prints
    /// it.
    TextChanged {
        /// The node's wire key.
        target: String,
        /// The whole text.
        value: String,
    },
    /// A checkbox or toggle.
    Toggled {
        /// The node's wire key.
        target: String,
        /// Its new state.
        on: bool,
    },
    /// A slider or spinner.
    ValueChanged {
        /// The node's wire key.
        target: String,
        /// Its new value.
        value: i64,
    },
    /// A choice made in a select or a list box.
    SelectionChanged {
        /// The node's wire key.
        target: String,
        /// The chosen item, if any.
        index: Option<usize>,
    },
    /// A tab chosen.
    TabSelected {
        /// The tab bar's wire key.
        target: String,
        /// The chosen tab.
        index: usize,
    },
    /// A date picker's new date.
    DateChanged {
        /// The node's wire key.
        target: String,
        /// The date.
        date: rustnative_core::CalendarDate,
    },
    /// A virtual list scrolled: the items its viewport now shows.
    VisibleRangeChanged {
        /// The list's wire key.
        target: String,
        /// The first item to realize.
        first: usize,
        /// One past the last.
        last_exclusive: usize,
    },
    /// A key pressed with one of the session's shortcuts
    /// ([`ServerFrame::Shortcuts`]), routed through the command model from
    /// the focused node.
    KeyDown {
        /// The focused node's wire key, if one has focus.
        target: Option<String>,
        /// The key.
        key: rustnative_core::KeyCode,
        /// The modifiers held.
        modifiers: rustnative_core::KeyModifiers,
    },
    /// Assistive technology activated one of a node's virtual elements (a
    /// chart's bar).
    AccessibilityAction {
        /// The node's wire key.
        target: String,
        /// The element's key within it.
        element: String,
        /// What was asked: `invoke`, `toggle`, `select`, `expand`,
        /// `collapse`, `increment`, `decrement`, `scroll_into_view`, or `focus`.
        action: String,
    },
}

/// The action `name` stands for: one with no payload, which a browser
/// element can be activated with.
fn action_from_name(name: &str) -> Option<rustnative_core::AccessibleAction> {
    rustnative_core::AccessibleActionKind::from_name(name)?.action()
}

/// [`action_from_name`]'s inverse.
fn action_name(action: &rustnative_core::AccessibleAction) -> Option<&'static str> {
    action.kind().action().is_some().then(|| action.kind().name())
}

impl WireEvent {
    /// Whether this event says all that `earlier` did: the whole new value
    /// of the same control, so `earlier` need not be sent again.
    fn replaces(&self, earlier: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(earlier)
            && self.whole().is_some()
            && self.whole() == earlier.whole()
    }

    /// The control or list whose whole new state this is, if it is one: only
    /// the last of them counts.
    fn whole(&self) -> Option<&str> {
        match self {
            Self::VisibleRangeChanged { target, .. } => Some(target),
            _ => self.value_of(),
        }
    }

    /// The control whose whole new value this is, if it is one: it shows on
    /// the client at once. `VALUES` in the browser runtime has the same ones.
    fn value_of(&self) -> Option<&str> {
        match self {
            Self::TextChanged { target, .. }
            | Self::Toggled { target, .. }
            | Self::ValueChanged { target, .. }
            | Self::SelectionChanged { target, .. }
            | Self::TabSelected { target, .. }
            | Self::DateChanged { target, .. } => Some(target),
            Self::Click { .. }
            | Self::VisibleRangeChanged { .. }
            | Self::KeyDown { .. }
            | Self::AccessibilityAction { .. } => None,
        }
    }

    /// The wire form of a client event, for the events the mode carries.
    /// A target is named by [`rustnative_core::wire::arrived_key`]: for a
    /// node that came off the wire, the key it arrived under, whatever
    /// component of the client's it is mounted under, so the server finds
    /// the node it sent; for one of the client's own, its local key
    /// (escaped as a root key is), whichever component owns it, which
    /// names the server's node of that root key if there is one. `None`
    /// only for a target with no key (U37 fix round 3, I5).
    #[must_use]
    pub fn from_event(event: &Event) -> Option<Self> {
        let key = |id: &rustnative_core::NodeId| rustnative_core::wire::arrived_key(*id);
        Some(match event {
            Event::Click { target } => Self::Click { target: key(target)? },
            Event::TextChanged { target, value } => {
                Self::TextChanged { target: key(target)?, value: value.clone() }
            }
            Event::Toggled { target, on } => Self::Toggled { target: key(target)?, on: *on },
            Event::ValueChanged { target, value } => {
                Self::ValueChanged { target: key(target)?, value: *value }
            }
            Event::SelectionChanged { target, index } => {
                Self::SelectionChanged { target: key(target)?, index: *index }
            }
            Event::TabSelected { target, index } => {
                Self::TabSelected { target: key(target)?, index: *index }
            }
            Event::DateChanged { target, date } => {
                Self::DateChanged { target: key(target)?, date: *date }
            }
            Event::VisibleRangeChanged { target, range } => Self::VisibleRangeChanged {
                target: key(target)?,
                first: range.first,
                last_exclusive: range.last_exclusive,
            },
            Event::KeyDown { target, key: code, modifiers } => Self::KeyDown {
                target: match target {
                    Some(target) => Some(key(target)?),
                    None => None,
                },
                key: *code,
                modifiers: *modifiers,
            },
            Event::AccessibilityAction { target, element: Some(element), action } => {
                Self::AccessibilityAction {
                    target: key(target)?,
                    element: element.local_key()?,
                    action: action_name(action)?.to_owned(),
                }
            }
            _ => return None,
        })
    }

    /// The server-side event, its target resolved against `keys`, the keys
    /// of the tree this session sent; `None` for a target it was not sent
    /// (nothing is interned for one, `L3-F33`), an element no node has, an
    /// action this side does not know, or a key or name longer than
    /// [`MAX_WIRE_KEY`].
    #[must_use]
    pub fn into_event(self, keys: &WireKeys) -> Option<Event> {
        let names: &[&str] = match &self {
            Self::Click { target }
            | Self::TextChanged { target, .. }
            | Self::Toggled { target, .. }
            | Self::ValueChanged { target, .. }
            | Self::SelectionChanged { target, .. }
            | Self::TabSelected { target, .. }
            | Self::DateChanged { target, .. }
            | Self::VisibleRangeChanged { target, .. } => &[target],
            Self::KeyDown { target, .. } => &[target.as_deref().unwrap_or_default()],
            Self::AccessibilityAction { target, element, action } => &[target, element, action],
        };
        if names.iter().any(|name| name.len() > MAX_WIRE_KEY) {
            return None;
        }
        let node = |target: &str| keys.node(target);
        Some(match self {
            Self::Click { target } => Event::Click { target: node(&target)? },
            Self::TextChanged { target, value } => {
                Event::TextChanged { target: node(&target)?, value }
            }
            Self::Toggled { target, on } => Event::Toggled { target: node(&target)?, on },
            Self::ValueChanged { target, value } => {
                Event::ValueChanged { target: node(&target)?, value }
            }
            Self::SelectionChanged { target, index } => {
                Event::SelectionChanged { target: node(&target)?, index }
            }
            Self::TabSelected { target, index } => {
                Event::TabSelected { target: node(&target)?, index }
            }
            // A day the calendar has: reading it refused any other.
            Self::DateChanged { target, date } => {
                Event::DateChanged { target: node(&target)?, date }
            }
            Self::VisibleRangeChanged { target, first, last_exclusive } => {
                Event::VisibleRangeChanged {
                    target: node(&target)?,
                    range: rustnative_core::VirtualRange { first, last_exclusive },
                }
            }
            Self::KeyDown { target, key, modifiers } => {
                let target = match target {
                    Some(target) => Some(node(&target)?),
                    None => None,
                };
                Event::KeyDown { target, key, modifiers }
            }
            Self::AccessibilityAction { target, element, action } => {
                let target = node(&target)?;
                Event::AccessibilityAction {
                    target,
                    // Only an element the target was sent with.
                    element: Some(keys.element(target, &element)?),
                    action: action_from_name(&action)?,
                }
            }
        })
    }
}

/// What a browser knows of the page it shows a session in: the host traits
/// a native backend feeds its tree, as the browser measures them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostFacts {
    /// The viewport's width and height, in CSS pixels (the window's size
    /// classes).
    pub viewport: (u32, u32),
    /// The safe area's insets: top, end, bottom, start
    /// (`env(safe-area-inset-*)`).
    pub safe_area: (i32, i32, i32, i32),
    /// The laid-out size of each node the session watches
    /// ([`ServerFrame::Watch`]), by wire key.
    pub sizes: Vec<(String, u32, u32)>,
    /// The node that has the focus, by wire key, if one of the session's
    /// has. A page sends its facts on every welcome, so a session's tree
    /// knows it however it began: over the server's markup, resumed, or
    /// made anew. Absent from an older page: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<String>,
}

/// What the client sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum ClientFrame {
    /// The page's host facts, when they change; the latest wins, so they are
    /// not numbered as events are.
    Host(HostFacts),
    /// The first frame: the session to resume, and the sealed state to
    /// start from if the server no longer has it.
    Hello {
        /// The session to resume.
        session: Option<String>,
        /// The session's secret, from its [`ServerFrame::Welcome`]: without
        /// it, the id resumes nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret: Option<String>,
        /// The last sealed state the client received, opened only by a
        /// server holding the deployment's key, and only for this session
        /// and secret.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sealed: Option<String>,
        /// A browser's options (its element-id scope and layout flow): the
        /// client wants rendered elements ([`ServerFrame::Dom`]) rather
        /// than trees, encoded by the server's browser encoding
        /// ([`LiveServer::set_browser_encoding`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dom: Option<Value>,
    },
    /// An event, numbered so the server can acknowledge it.
    Event {
        /// The event.
        event: WireEvent,
        /// Its number.
        sequence: u64,
    },
}

/// The number of `text`, a frame that could not be read: its event holds a
/// number no `i64` does, or is of a kind another build has. It is answered
/// all the same, or the client would keep it, and the value it is, for good.
fn unreadable_event(text: &str) -> Option<u64> {
    // The rest is passed over, whatever is in it.
    #[derive(Deserialize)]
    struct Numbered {
        sequence: u64,
    }
    let numbered: Numbered = serde_json::from_str(text).ok()?;
    if rustnative_core::dev::is_dev() {
        rustnative_core::log::error(&format!(
            "rustnative-sync: event {} of a live session cannot be read (a number out of range, \
             or a kind this build does not know): it is acknowledged and does nothing",
            numbered.sequence
        ));
    }
    Some(numbered.sequence)
}

/// What a client takes from every frame that answers events, one it cannot
/// read the rest of too.
#[derive(Deserialize)]
struct Answer {
    acknowledged: u64,
    snapshot: Option<Value>,
    #[serde(default)]
    sealed: Option<String>,
}

/// What the server sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum ServerFrame {
    /// The session this connection is.
    Welcome {
        /// Its id.
        session: String,
        /// Its secret: a resume must present it, so keep it as private as
        /// the session.
        secret: String,
    },
    /// The tree, with the last event it reflects and the state snapshot.
    Tree {
        /// The tree.
        tree: Box<WireNode>,
        /// The last event applied.
        acknowledged: u64,
        /// What the application hands a client component that takes over
        /// ([`LiveApp::handoff`]); never read back by the server.
        snapshot: Option<Value>,
        /// The root component's state, sealed, to resume with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sealed: Option<String>,
    },
    /// The tree as a browser patches it: its elements and the rules they
    /// need, from the server's browser encoding.
    Dom {
        /// The root element, with the value of each masked field in it, which
        /// `Debug` prints.
        element: Value,
        /// The `(class, rule)` pairs its classes need.
        rules: Value,
        /// The last event applied.
        acknowledged: u64,
        /// What the application hands a client module that takes over
        /// ([`LiveApp::handoff`]); never read back by the server.
        snapshot: Option<Value>,
        /// The root component's state, sealed, to resume with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sealed: Option<String>,
    },
    /// Events the session has taken that changed nothing it shows: what they
    /// did change is in the state (2026-12). A client that does not know
    /// this frame resends them, and each is applied once.
    Acknowledged {
        /// The last event applied.
        acknowledged: u64,
        /// What the application hands a client component that takes over
        /// ([`LiveApp::handoff`]); never read back by the server.
        snapshot: Option<Value>,
        /// The root component's state, sealed, to resume with; absent when it
        /// is the one this connection was sent last, as in `tree` and `dom`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sealed: Option<String>,
    },
    /// The nodes whose laid-out size a component reads (container-relative
    /// decisions), by wire key, sent when they change: the browser reports
    /// their sizes in [`ClientFrame::Host`].
    Watch {
        /// The watched nodes' wire keys.
        keys: Vec<String>,
    },
    /// The key combinations the session's enabled commands answer, sent
    /// when they change: the browser keeps them from its own defaults and
    /// sends them as [`WireEvent::KeyDown`].
    Shortcuts {
        /// Each shortcut's key and modifiers.
        keys: Vec<(rustnative_core::KeyCode, rustnative_core::KeyModifiers)>,
    },
    /// This instance is going away: reconnect to `to` after a pause.
    Drain {
        /// Where to reconnect (empty: the same address).
        to: String,
        /// How long to wait first.
        after_ms: u64,
        /// The sealed state to resume with (none: start fresh).
        sealed: Option<String>,
        /// The last event the state reflects.
        acknowledged: u64,
    },
}

/// A server-interactive application: how to build the root component,
/// from a state snapshot when one is given (see
/// [`rustnative_core::Component::inspect`], which produces it).
pub trait LiveApp: Send + Sync + 'static {
    /// The root component.
    type Root: Component;
    /// The root, started from `snapshot` when there is one. A snapshot is
    /// only ever one this deployment's servers sealed themselves: `None`
    /// for every new session that brought no sealed state.
    fn root(&self, snapshot: Option<Value>) -> Self::Root;

    /// What a client component that takes this session over starts from
    /// ([`RenderMode::Auto`], and `Auto` on a page), given the root's
    /// `state` ([`rustnative_core::Component::inspect`]).
    ///
    /// What it returns is sent to the client, readable, with every change:
    /// return only what the person may see. The default hands over nothing,
    /// and the session stays on the server (`L7-F8`).
    fn handoff(&self, _state: &Value) -> Option<Value> {
        None
    }
}

#[cfg(feature = "server")]
impl<A: LiveApp> LiveServer<A> {
    /// Serves this server's sessions on `app`'s own listener at `path` (a
    /// WebSocket upgrade), for pages whose live subtrees connect back to the
    /// origin that served them. A connection from a page of another origin
    /// is refused: a WebSocket carries the person's cookies, and only the
    /// application's own pages may use them.
    #[must_use]
    pub fn mount(
        self: &Arc<Self>,
        app: rustnative_server::ServerApp,
        path: &str,
    ) -> rustnative_server::ServerApp {
        use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
        use tokio_tungstenite::tungstenite::protocol::Role;

        let server = Arc::clone(self);
        app.upgrade(
            path,
            Arc::new(move |mut request: http::Request<hyper::body::Incoming>, client| {
                let refuse = |status: u16| {
                    let mut response =
                        http::Response::new(rustnative_server::Body::from(bytes::Bytes::new()));
                    *response.status_mut() =
                        http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::BAD_REQUEST);
                    response
                };
                let header = |name: &str| {
                    request
                        .headers()
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned)
                };
                if !same_origin(request.headers()) {
                    return refuse(403);
                }
                let Some(key) = header("sec-websocket-key") else { return refuse(400) };
                if !header("upgrade")
                    .is_some_and(|upgrade| upgrade.eq_ignore_ascii_case("websocket"))
                {
                    return refuse(400);
                }
                let accept = derive_accept_key(key.as_bytes());
                let upgrading = hyper::upgrade::on(&mut request);
                let server = Arc::clone(&server);
                tokio::spawn(catch_async(async move {
                    if let Ok(upgraded) = upgrading.await {
                        let io = hyper_util::rt::TokioIo::new(upgraded);
                        let socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
                            io,
                            Role::Server,
                            Some(websocket_config()),
                        )
                        .await;
                        server.accept_from(socket, client).await;
                    }
                }));
                let mut response = refuse(101);
                let headers = response.headers_mut();
                headers.insert(http::header::CONNECTION, http::HeaderValue::from_static("upgrade"));
                headers.insert(http::header::UPGRADE, http::HeaderValue::from_static("websocket"));
                if let Ok(value) = http::HeaderValue::from_str(&accept) {
                    headers.insert(http::header::SEC_WEBSOCKET_ACCEPT, value);
                }
                response
            }),
        )
    }
}
/// The largest message a live client may send (a hello carrying its state
/// snapshot, an event), in bytes: 1 MiB. A larger one closes the
/// connection.
pub const MAX_CLIENT_MESSAGE: usize = 1024 * 1024;

/// The largest WebSocket frame a live client may send, in bytes: 256 KiB.
pub const MAX_CLIENT_FRAME: usize = 256 * 1024;

/// How many connections a [`LiveServer`] serves at once unless told
/// otherwise ([`LiveServer::set_max_connections`]).
pub const DEFAULT_MAX_CONNECTIONS: usize = 4096;

/// How many sessions one client address holds at once unless told
/// otherwise ([`LiveServer::set_max_sessions_per_client`]), so one client
/// cannot take every session from the rest.
pub const DEFAULT_MAX_SESSIONS_PER_CLIENT: usize = 64;

/// The most frames a live client may send in a second: more closes the
/// connection. Typing and a resizing window stay well under it.
pub const MAX_CLIENT_FRAMES_PER_SECOND: u32 = 200;

/// The longest wire key, element key, or action name an event may carry,
/// in bytes; an event with a longer one is dropped.
pub const MAX_WIRE_KEY: usize = 1024;

/// How long a connection has to finish its WebSocket handshake and send
/// its hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// What a live connection reads: the client's messages and frames bounded
/// by [`MAX_CLIENT_MESSAGE`] and [`MAX_CLIENT_FRAME`], from the first byte
/// on.
fn websocket_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
        max_message_size: Some(MAX_CLIENT_MESSAGE),
        max_frame_size: Some(MAX_CLIENT_FRAME),
        ..Default::default()
    }
}

/// Whether a WebSocket handshake may go on: a browser's (one that sends
/// `Origin`) only from a page of the origin it connects to, since the
/// socket carries the person's cookies; a client that is not a browser
/// sends no `Origin`. Both of a server's paths ask this — its own listener
/// and an application's it is mounted on.
fn same_origin(headers: &tokio_tungstenite::tungstenite::http::HeaderMap) -> bool {
    let Some(origin) = headers.get("origin") else { return true };
    let Ok(origin) = origin.to_str() else { return false };
    let host = headers.get("host").and_then(|value| value.to_str().ok()).unwrap_or_default();
    origin.split_once("://").map_or(origin, |(_, rest)| rest) == host
}

/// Holds one of a server's connection slots, and gives it back.
struct ConnectionSlot<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for ConnectionSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How a browser client's trees are encoded: the view and the options the
/// browser sent in its hello, to an object with `element` and `rules`.
pub type BrowserEncoding = Arc<dyn Fn(&Node, &Value) -> Value + Send + Sync>;

enum Command {
    /// An event and its number; none where it could not be read.
    Event(Option<WireEvent>, u64),
    Host(HostFacts),
    /// A connection attaches, numbered so a later detach can tell whether
    /// it is still the one attached.
    Attach(u64, async_mpsc::UnboundedSender<ServerFrame>, Option<(BrowserEncoding, Value)>),
    /// The numbered connection went away (`None`: whichever is attached).
    Detach(Option<u64>),
    Snapshot(oneshot::Sender<Option<Value>>),
    Drain(String, u64),
    Stop,
}

struct SessionHandle {
    commands: mpsc::Sender<Command>,
    detached_at: Option<Instant>,
    /// The secret its creator was sent; a resume must present it.
    secret: String,
    /// The client address that created it, for the per-client ceiling.
    client: Option<IpAddr>,
    /// The connection attached last.
    attachment: u64,
    /// The version of the last state its thread sealed.
    issued: Arc<AtomicU64>,
    /// Its frames this second, across every connection attached to it, so
    /// a reconnect does not reset the rate.
    frames: FrameWindow,
}

/// A session's frames in the current second: when the second began, and
/// how many.
type FrameWindow = Arc<Mutex<(Instant, u32)>>;

/// The address a client's sessions count against: an IPv6 address by its
/// /64, which one host is commonly given whole, and an IPv4 address a
/// dual-stack socket reports as IPv6 as itself — else every IPv4 client
/// would share `::ffff:0:0/64`. The server's rate limit buckets the same
/// way (`rustnative_server::security::client_bucket`).
fn client_bucket(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(_) => address,
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(
            || IpAddr::V6((u128::from(v6) & !u128::from(u64::MAX)).into()),
            IpAddr::V4,
        ),
    }
}

/// A fresh 128-bit token from the operating system's random source, in
/// hex; `None` if the source fails (and then no session is made, rather
/// than one with a guessable id).
fn token() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:032x}", u128::from_le_bytes(bytes)))
}

/// Whether two secrets are equal, in time that does not depend on where
/// they differ.
fn same_secret(left: &str, right: &str) -> bool {
    rustnative_core::secret::constant_time_eq(left.as_bytes(), right.as_bytes())
}

/// What seals a session's state: the deployment's key.
#[cfg(feature = "server")]
type Sealer = rustnative_server::auth::session::Sealer;

/// Without the `server` feature there is no key to seal with, so no state
/// leaves the server.
#[cfg(not(feature = "server"))]
#[derive(Clone)]
enum Sealer {}

/// How a server seals state: its key, and how long a seal stays good.
#[derive(Clone)]
struct Seal {
    sealer: Sealer,
    lifetime: Duration,
}

/// Sealed state, inside its seal: the state and the session it belongs to.
#[derive(Serialize, Deserialize)]
struct SealedState {
    session: String,
    secret: String,
    /// Counts up with each seal of the session: an instance that has seen
    /// version `n` of a session opens nothing older.
    version: u64,
    /// Seconds since the Unix epoch.
    expires: u64,
    state: Value,
}

/// State opened from a seal, and the session it belongs to.
struct Opened {
    session: String,
    secret: String,
    version: u64,
    state: Value,
    /// The seal it came in, which stays the session's latest until its
    /// state changes.
    sealed: String,
}

/// What a live snapshot's seal is bound to, so no other value sealed under
/// the same key (a session cookie) opens as one.
#[cfg(feature = "server")]
const SNAPSHOT_PURPOSE: &[u8] = b"rustnative-live-snapshot";

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

impl Seal {
    /// `state`, sealed as version `version` of session `session` and its
    /// `secret`.
    fn seal(&self, session: &str, secret: &str, version: u64, state: Value) -> Option<String> {
        let sealed = SealedState {
            session: session.to_owned(),
            secret: secret.to_owned(),
            version,
            expires: unix_now().saturating_add(self.lifetime.as_secs()),
            state,
        };
        self.seal_bytes(&serde_json::to_vec(&sealed).ok()?)
    }

    /// The state in `sealed`, if this deployment sealed it for session
    /// `session` with `secret` and it has not expired. Whether its version
    /// is still current is for the caller, who knows what it has seen.
    fn open(&self, sealed: &str, session: &str, secret: &str) -> Option<Opened> {
        let opened: SealedState = serde_json::from_slice(&self.open_bytes(sealed)?).ok()?;
        let owned = same_secret(&opened.session, session) & same_secret(&opened.secret, secret);
        (owned && opened.expires > unix_now()).then_some(Opened {
            session: opened.session,
            secret: opened.secret,
            version: opened.version,
            state: opened.state,
            sealed: sealed.to_owned(),
        })
    }

    #[cfg(feature = "server")]
    fn seal_bytes(&self, plain: &[u8]) -> Option<String> {
        self.sealer.seal(SNAPSHOT_PURPOSE, plain)
    }

    #[cfg(feature = "server")]
    fn open_bytes(&self, sealed: &str) -> Option<Vec<u8>> {
        self.sealer.open(SNAPSHOT_PURPOSE, sealed).map(|(plain, _)| plain)
    }

    #[cfg(not(feature = "server"))]
    fn seal_bytes(&self, _: &[u8]) -> Option<String> {
        match self.sealer {}
    }

    #[cfg(not(feature = "server"))]
    fn open_bytes(&self, _: &str) -> Option<Vec<u8>> {
        match self.sealer {}
    }
}

/// The session a session's thread seals its state for, and its last seal.
struct Sealing {
    seal: Seal,
    session: String,
    secret: String,
    /// The last version sealed, shared with the session's handle.
    issued: Arc<AtomicU64>,
    /// The state last sealed, and its seal: an unchanged state is not
    /// sealed again (each seal spends a random nonce under the key).
    last: Option<(Value, String)>,
}

impl Sealing {
    fn seal(sealing: Option<&mut Self>, state: Option<Value>) -> Option<String> {
        let (sealing, state) = (sealing?, state?);
        if let Some((last, sealed)) = &sealing.last {
            if *last == state {
                return Some(sealed.clone());
            }
        }
        let version = sealing.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let sealed =
            sealing.seal.seal(&sealing.session, &sealing.secret, version, state.clone())?;
        sealing.last = Some((state, sealed.clone()));
        Some(sealed)
    }
}

/// The server side of server-interactive mode.
pub struct LiveServer<A: LiveApp> {
    app: Arc<A>,
    sessions: Mutex<HashMap<String, SessionHandle>>,
    grace: Duration,
    draining: AtomicBool,
    drain_to: Mutex<String>,
    /// The number the next attaching connection gets.
    next: AtomicU64,
    /// How state is sealed for a client to carry (none: it is not).
    seal: Mutex<Option<Seal>>,
    /// For each session this instance held and let go, the oldest version
    /// of its sealed state still accepted (its last), and until when that
    /// is remembered (its seals' lifetime). Taken inside `sessions`.
    floors: Mutex<HashMap<String, (u64, Instant)>>,
    encoding: Mutex<Option<BrowserEncoding>>,
    /// The most sessions held at once: each owns a thread, so this is the
    /// thread ceiling too ([`Self::set_max_sessions`]).
    max_sessions: std::sync::atomic::AtomicUsize,
    /// The most connections served at once, with or without a session
    /// ([`Self::set_max_connections`]), and how many are.
    max_connections: std::sync::atomic::AtomicUsize,
    connections: std::sync::atomic::AtomicUsize,
    /// The most sessions one client address holds
    /// ([`Self::set_max_sessions_per_client`]).
    max_sessions_per_client: std::sync::atomic::AtomicUsize,
}

/// How many sessions a [`LiveServer`] holds at once unless told otherwise.
pub const DEFAULT_MAX_SESSIONS: usize = 1024;

fn root_snapshot(tree: &ComponentTree) -> Option<Value> {
    tree.inspect_components()
        .into_iter()
        .find(|component| component.parent.is_none())
        .and_then(|root| root.state)
}

/// Feeds a browser's host facts to the session's tree, as a native backend
/// feeds its own: the window's size classes, the safe area, the sizes of
/// the nodes a component reads, and the focus.
fn apply_host(tree: &mut ComponentTree, keys: &WireKeys, facts: HostFacts) {
    use rustnative_core::environment::{SizeClasses, keys};
    let (width, height) = facts.viewport;
    tree.set_environment(&keys::SIZE_CLASS, SizeClasses::of(width, height));
    let (top, end, bottom, start) = facts.safe_area;
    tree.set_environment(
        &keys::SAFE_AREA,
        rustnative_core::EdgeInsets::logical(top, end, bottom, start),
    );
    tree.report_sizes(facts.sizes.into_iter().filter_map(|(key, width, height)| {
        Some((keys.node(&key)?, rustnative_core::Size::new(width, height)))
    }));
    tree.adopt_focus(facts.focused.and_then(|key| keys.node(&key)));
    // As for an event: the browser has the pointer and the input method.
    drop(tree.take_input_requests());
}

/// One session's thread: owns the tree, applies events, pumps tasks, and
/// sends the tree whenever it changed.
fn run_session<A: LiveApp>(
    app: &A,
    snapshot: Option<Value>,
    mut sealing: Option<Sealing>,
    commands: &mpsc::Receiver<Command>,
) {
    let mut tree = ComponentTree::new(app.root(snapshot));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a render error is kept in the tree's `last_render_error`, which the snapshot reports"
    )]
    let _ = tree.render();
    // The keys of the session's current tree (at first, the one about to be
    // sent): what an event from the client may name. Rebuilt whenever the
    // view changes, attached or not, so an event a reconnecting client
    // resends against a tree it saw before the change finds only the nodes
    // still there.
    let mut keyed = tree.view();
    let mut keys = WireKeys::of(&keyed);
    let mut outbound: Option<async_mpsc::UnboundedSender<ServerFrame>> = None;
    let mut attached = 0;
    let mut browser: Option<(BrowserEncoding, Value)> = None;
    let mut acknowledged = 0;
    let mut acknowledged_sent = 0;
    let mut last: Option<Node> = None;
    let mut shortcuts_sent: Option<Vec<(rustnative_core::KeyCode, rustnative_core::KeyModifiers)>> =
        None;
    let mut watch_sent: Option<Vec<String>> = None;
    // The sealed state the client has from this connection.
    let mut sealed_sent: Option<String> = None;
    loop {
        // The client's commands are this loop's input: read before every
        // pump. A pump stops on its own budget (L3-F22), so with tasks still
        // ready the read does not wait and the next pump follows at once.
        let wait = if tree.has_ready_tasks() { Duration::ZERO } else { Duration::from_millis(25) };
        let command = commands.recv_timeout(wait);
        match command {
            Ok(Command::Event(event, sequence)) => {
                // Events are resent after a reconnect; each is applied once.
                if sequence > acknowledged {
                    // An event this side cannot read, or has no node or
                    // action for, is acknowledged and dropped, so the client
                    // stops resending it and lets its control go.
                    match event.and_then(|event| event.into_event(&keys)) {
                        // A shortcut goes to its command, routed from focus;
                        // a key no command takes is an ordinary key event.
                        Some(Event::KeyDown { target, key, modifiers })
                            if tree.handle_shortcut(key, modifiers, target) => {}
                        Some(event) => {
                            tree.dispatch(event);
                            // The person's own machine has the input method
                            // and the pointer: nothing here acts on these.
                            drop(tree.take_input_requests());
                        }
                        None => {}
                    }
                    acknowledged = sequence;
                }
            }
            Ok(Command::Host(facts)) => apply_host(&mut tree, &keys, facts),
            Ok(Command::Attach(attachment, sender, encoding)) => {
                attached = attachment;
                outbound = Some(sender);
                browser = encoding;
                last = None;
                shortcuts_sent = None;
                watch_sent = None;
                sealed_sent = None;
            }
            // Only the connection still attached detaches: one replaced by a
            // resume leaves its successor attached.
            Ok(Command::Detach(attachment)) => {
                if attachment.is_none_or(|attachment| attachment == attached) {
                    outbound = None;
                }
            }
            Ok(Command::Snapshot(reply)) => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = reply.send(root_snapshot(&tree));
            }
            Ok(Command::Drain(to, after_ms)) => {
                if let Some(sender) = &outbound {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the session may already have detached; a drain then has no one to tell"
                    )]
                    let _ = sender.send(ServerFrame::Drain {
                        to,
                        after_ms,
                        sealed: Sealing::seal(sealing.as_mut(), root_snapshot(&tree)),
                        acknowledged,
                    });
                }
                return;
            }
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        tree.pump_tasks();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in the tree's `last_render_error`, which the snapshot reports"
        )]
        let _ = tree.render();
        // A browser resolves declarations itself: it gets the unresolved
        // view.
        let view = if browser.is_some() { tree.unresolved_view() } else { tree.view() };
        if keyed != view {
            keys = WireKeys::of(&view);
            keyed = view.clone();
        }
        let changed = last.as_ref() != Some(&view);
        if changed || acknowledged != acknowledged_sent {
            if let Some(sender) = &outbound {
                let state = root_snapshot(&tree);
                let snapshot = state.as_ref().and_then(|state| app.handoff(state));
                let sealed = Sealing::seal(sealing.as_mut(), state)
                    .filter(|sealed| sealed_sent.as_ref() != Some(sealed));
                if sealed.is_some() {
                    sealed_sent.clone_from(&sealed);
                }
                let frame = match &browser {
                    _ if !changed => ServerFrame::Acknowledged { acknowledged, snapshot, sealed },
                    Some((encode, options)) => {
                        let mut encoded = encode(&view, options);
                        ServerFrame::Dom {
                            element: encoded
                                .get_mut("element")
                                .map(Value::take)
                                .unwrap_or_default(),
                            rules: encoded.get_mut("rules").map(Value::take).unwrap_or_default(),
                            acknowledged,
                            snapshot,
                            sealed,
                        }
                    }
                    None => ServerFrame::Tree {
                        tree: Box::new(WireNode::from_node(&view)),
                        acknowledged,
                        snapshot,
                        sealed,
                    },
                };
                if sender.send(frame).is_err() {
                    outbound = None;
                }
            }
            if outbound.is_some() {
                last = Some(view);
                acknowledged_sent = acknowledged;
            }
        }
        // The nodes a component reads the size of, when they change.
        let watched: Vec<String> =
            tree.watched_nodes().into_iter().map(rustnative_core::wire::key_of).collect();
        if watch_sent.as_ref() != Some(&watched) {
            if let Some(sender) = &outbound {
                if sender.send(ServerFrame::Watch { keys: watched.clone() }).is_ok() {
                    watch_sent = Some(watched);
                }
            }
        }
        // The shortcuts the enabled commands answer, when they change.
        let shortcuts: Vec<_> = tree
            .commands()
            .commands()
            .filter(|command| command.is_enabled())
            .filter_map(rustnative_core::command::Command::shortcut_key)
            .map(|shortcut| (shortcut.key, shortcut.modifiers))
            .collect();
        if shortcuts_sent.as_ref() != Some(&shortcuts) {
            if let Some(sender) = &outbound {
                if sender.send(ServerFrame::Shortcuts { keys: shortcuts.clone() }).is_ok() {
                    shortcuts_sent = Some(shortcuts);
                }
            }
        }
    }
}

impl<A: LiveApp> LiveServer<A> {
    /// A server for `app`, keeping a disconnected session's tree for
    /// `grace`.
    #[must_use]
    pub fn new(app: A, grace: Duration) -> Arc<Self> {
        Arc::new(Self {
            app: Arc::new(app),
            sessions: Mutex::new(HashMap::new()),
            grace,
            draining: AtomicBool::new(false),
            drain_to: Mutex::new(String::new()),
            next: AtomicU64::new(1),
            seal: Mutex::new(None),
            floors: Mutex::new(HashMap::new()),
            encoding: Mutex::new(None),
            max_sessions: std::sync::atomic::AtomicUsize::new(DEFAULT_MAX_SESSIONS),
            max_connections: std::sync::atomic::AtomicUsize::new(DEFAULT_MAX_CONNECTIONS),
            connections: std::sync::atomic::AtomicUsize::new(0),
            max_sessions_per_client: std::sync::atomic::AtomicUsize::new(
                DEFAULT_MAX_SESSIONS_PER_CLIENT,
            ),
        })
    }

    /// Seals the state a client carries for a resume after the grace period
    /// or on another instance (a deploy): with AES-256-GCM under `sealer`'s
    /// key, which every instance of the deployment must share, good for
    /// `lifetime`. Without it no state leaves the server, and a session the
    /// server no longer holds starts fresh.
    ///
    /// A resume from sealed state is the same session (its id and secret),
    /// and each seal is numbered: an instance holding the session, or that
    /// held it within `lifetime`, opens only its latest seal, so a client
    /// cannot roll it back or fork it there. An instance that never saw the
    /// session accepts any unexpired seal of it once, so keep `lifetime`
    /// short — the drain pause plus the grace period, minutes rather than
    /// hours. State is sealed only when it changed; rotate the key with
    /// `Sealer::with_previous_keys` well before 2^32 seals under one key.
    #[cfg(feature = "server")]
    pub fn seal_snapshots(
        &self,
        sealer: rustnative_server::auth::session::Sealer,
        lifetime: Duration,
    ) {
        *self.seal.lock().unwrap_or_else(PoisonError::into_inner) = Some(Seal { sealer, lifetime });
    }

    /// A new session for `client`: the session `opened` sealed, if this
    /// instance does not hold it and the seal is its latest seen here, and
    /// otherwise a fresh one. Its id, its secret, its commands, and its
    /// frame window; `None` at a ceiling, or when the random source or the
    /// thread fails. The ceilings are checked and the session recorded
    /// under one lock, so hellos arriving together cannot pass them.
    fn start_session(
        &self,
        opened: Option<Opened>,
        client: Option<IpAddr>,
    ) -> Option<(String, String, mpsc::Sender<Command>, FrameWindow)> {
        let fresh = (token()?, token()?);
        let (sender, receiver) = mpsc::channel();
        let issued = Arc::new(AtomicU64::new(0));
        let frames = Arc::new(Mutex::new((Instant::now(), 0)));
        let (id, secret, resumed) = {
            let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            let own = client.map_or(0, |client| {
                sessions.values().filter(|handle| handle.client == Some(client)).count()
            });
            if sessions.len() >= self.max_sessions.load(Ordering::SeqCst)
                || own >= self.max_sessions_per_client.load(Ordering::SeqCst)
            {
                return None;
            }
            let floors = self.floors.lock().unwrap_or_else(PoisonError::into_inner);
            let current = |opened: &Opened| {
                !sessions.contains_key(&opened.session)
                    && floors.get(&opened.session).is_none_or(|(floor, _)| opened.version >= *floor)
            };
            let started = match opened.filter(current) {
                Some(opened) => {
                    issued.store(opened.version, Ordering::SeqCst);
                    (opened.session, opened.secret, Some((opened.state, opened.sealed)))
                }
                None => (fresh.0, fresh.1, None),
            };
            drop(floors);
            sessions.insert(
                started.0.clone(),
                SessionHandle {
                    commands: sender.clone(),
                    detached_at: None,
                    secret: started.1.clone(),
                    client,
                    attachment: 0,
                    issued: Arc::clone(&issued),
                    frames: Arc::clone(&frames),
                },
            );
            started
        };
        let app = Arc::clone(&self.app);
        let seal = self.seal.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let sealing = seal.map(|seal| Sealing {
            seal,
            session: id.clone(),
            secret: secret.clone(),
            issued,
            last: resumed.clone(),
        });
        let snapshot = resumed.map(|(state, _)| state);
        // One thread per session, named for a profiler; the ceilings above
        // keep their number at or under `max_sessions`.
        let spawned = std::thread::Builder::new()
            .name("rustnative-live".to_owned())
            .spawn(move || run_session(&*app, snapshot, sealing, &receiver));
        if spawned.is_err() {
            self.sessions.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
            return None;
        }
        Some((id, secret, sender, frames))
    }

    /// Stops sessions detached longer than the grace period.
    /// Its last seal stays the oldest this instance opens for it, for as
    /// long as its seals live.
    fn reap(&self) {
        let grace = self.grace;
        let lifetime = self
            .seal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|seal| seal.lifetime);
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let mut floors = self.floors.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        floors.retain(|_, (_, until)| *until > now);
        sessions.retain(|id, handle| {
            let expired = handle.detached_at.is_some_and(|at| at.elapsed() > grace);
            if expired {
                #[expect(clippy::let_underscore_must_use, reason = "the session thread may already have stopped, and then the command has nothing to act on")]
                let _ = handle.commands.send(Command::Stop);
                if let Some(lifetime) = lifetime {
                    floors
                        .insert(id.clone(), (handle.issued.load(Ordering::SeqCst), now + lifetime));
                }
            }
            !expired
        });
    }

    /// How many sessions the server holds.
    #[must_use]
    pub fn sessions(&self) -> usize {
        self.reap();
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// Sets the most sessions held at once (default [`DEFAULT_MAX_SESSIONS`]).
    /// A connection that would start one more is closed without a session;
    /// a reconnect to a session the server still holds is always accepted.
    pub fn set_max_sessions(&self, max: usize) {
        self.max_sessions.store(max, Ordering::SeqCst);
    }

    /// Sets the most connections served at once (default
    /// [`DEFAULT_MAX_CONNECTIONS`]), counting those still to send their
    /// hello. One more is closed as it arrives.
    pub fn set_max_connections(&self, max: usize) {
        self.max_connections.store(max, Ordering::SeqCst);
    }

    /// Sets the most sessions one client address holds at once (default
    /// [`DEFAULT_MAX_SESSIONS_PER_CLIENT`]). A connection that would start
    /// one more is closed without a session; its own reconnects still get
    /// in. A connection whose address is unknown ([`Self::accept`]) is not
    /// counted.
    pub fn set_max_sessions_per_client(&self, max: usize) {
        self.max_sessions_per_client.store(max, Ordering::SeqCst);
    }

    /// How browsers get the tree ([`ServerFrame::Dom`]): the web
    /// backend's element encoding (`rustnative_web::live::encode`).
    pub fn set_browser_encoding(&self, encoding: BrowserEncoding) {
        *self.encoding.lock().unwrap_or_else(PoisonError::into_inner) = Some(encoding);
    }

    /// Serves connections on `listener` until the task is dropped (or the
    /// listener itself fails). A handshake from a page of another origin is
    /// refused (`403`), as on an application's listener; an accept error a
    /// peer or a passing shortage of file descriptors caused is waited out.
    pub async fn serve(self: Arc<Self>, listener: tokio::net::TcpListener) {
        use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

        while let Ok((stream, peer)) = crate::listen::accept(&listener).await {
            let server = Arc::clone(&self);
            tokio::spawn(catch_async(async move {
                #[allow(
                    clippy::result_large_err,
                    reason = "the handshake callback's signature is tungstenite's"
                )]
                let check = |request: &Request, response: Response| {
                    if same_origin(request.headers()) {
                        Ok(response)
                    } else {
                        let mut refused = ErrorResponse::new(None);
                        *refused.status_mut() =
                            tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
                        Err(refused)
                    }
                };
                let handshake = tokio_tungstenite::accept_hdr_async_with_config(
                    stream,
                    check,
                    Some(websocket_config()),
                );
                if let Ok(Ok(socket)) = tokio::time::timeout(HELLO_TIMEOUT, handshake).await {
                    server.accept_from(socket, Some(peer.ip())).await;
                }
            }));
        }
    }

    /// Runs one connection that has already been upgraded to a WebSocket
    /// (by this server's listener, or by an application's own, as
    /// `rustnative-server` does), until it closes. It has ten seconds to say
    /// hello, and past the connection ceiling it is closed at once. The
    /// client's address is unknown, so the per-client session ceiling does
    /// not count it: prefer [`Self::accept_from`].
    pub async fn accept<S>(&self, socket: tokio_tungstenite::WebSocketStream<S>)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        self.accept_from(socket, None).await;
    }

    /// [`Self::accept`], for a connection from `client`, whose sessions
    /// count against its ceiling ([`Self::set_max_sessions_per_client`]).
    pub async fn accept_from<S>(
        &self,
        socket: tokio_tungstenite::WebSocketStream<S>,
        client: Option<IpAddr>,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let client = client.map(client_bucket);
        let held = self.connections.fetch_add(1, Ordering::SeqCst);
        let _slot = ConnectionSlot(&self.connections);
        let (mut sink, mut stream) = socket.split();
        if held >= self.max_connections.load(Ordering::SeqCst) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
            )]
            let _ = sink.send(Message::Close(None)).await;
            return;
        }
        let hello = async {
            loop {
                match stream.next().await {
                    Some(Ok(Message::Text(text))) => {
                        return match serde_json::from_str::<ClientFrame>(&text) {
                            Ok(ClientFrame::Hello { session, secret, sealed, dom }) => {
                                Some((session, secret, sealed, dom))
                            }
                            _ => None,
                        };
                    }
                    Some(Ok(_)) => {}
                    _ => return None,
                }
            }
        };
        // A connection that says nothing gives its slot back.
        let Ok(Some((session, secret, sealed, dom))) =
            tokio::time::timeout(HELLO_TIMEOUT, hello).await
        else {
            return;
        };
        self.reap();
        let send =
            |frame: &ServerFrame| Message::Text(serde_json::to_string(frame).unwrap_or_default());
        if self.draining.load(Ordering::SeqCst) {
            // The client's own sealed state goes back as it came: only the
            // instance it moves to opens it.
            let to = self.drain_to.lock().unwrap_or_else(PoisonError::into_inner).clone();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
            )]
            let _ = sink
                .send(send(&ServerFrame::Drain { to, after_ms: 0, sealed, acknowledged: 0 }))
                .await;
            return;
        }
        let attachment = self.next.fetch_add(1, Ordering::SeqCst);
        // A resume needs the id and the secret its creator was sent; an id
        // alone, guessed or observed, resumes nothing.
        let existing = session.as_ref().zip(secret.as_ref()).and_then(|(id, secret)| {
            let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            let handle =
                sessions.get_mut(id).filter(|handle| same_secret(&handle.secret, secret))?;
            handle.attachment = attachment;
            handle.detached_at = None;
            Some((id.clone(), secret.clone(), handle.commands.clone(), Arc::clone(&handle.frames)))
        });
        let (id, secret, commands, rate) = if let Some(existing) = existing {
            existing
        } else {
            // Only state this deployment sealed for this very session and
            // secret becomes a session's state; anything else starts fresh.
            let seal = self.seal.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let opened = seal.zip(sealed).zip(session.zip(secret)).and_then(
                |((seal, sealed), (session, secret))| seal.open(&sealed, &session, &secret),
            );
            let Some(started) = self.start_session(opened, client) else {
                // At a ceiling: no new thread. The page keeps its
                // server-rendered content and retries later.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
                )]
                let _ = sink.send(Message::Close(None)).await;
                return;
            };
            if let Some(handle) =
                self.sessions.lock().unwrap_or_else(PoisonError::into_inner).get_mut(&started.0)
            {
                handle.attachment = attachment;
            }
            started
        };
        let (outbound, mut frames) = async_mpsc::unbounded_channel();
        let encoding = dom.and_then(|options| {
            let encoding = self.encoding.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
            Some((encoding, options))
        });
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the session thread may already have stopped, and then the command has nothing to act on"
        )]
        let _ = commands.send(Command::Attach(attachment, outbound, encoding));
        if sink.send(send(&ServerFrame::Welcome { session: id.clone(), secret })).await.is_err() {
            return;
        }
        loop {
            tokio::select! {
                frame = frames.recv() => {
                    let Some(frame) = frame else { break };
                    if sink.send(send(&frame)).await.is_err() {
                        break;
                    }
                }
                message = stream.next() => {
                    // A client sending without pause is cut off; the count is
                    // the session's, so reconnecting does not reset it.
                    let flooding = {
                        let mut window = rate.lock().unwrap_or_else(PoisonError::into_inner);
                        if window.0.elapsed() >= Duration::from_secs(1) {
                            *window = (Instant::now(), 0);
                        }
                        window.1 += 1;
                        window.1 > MAX_CLIENT_FRAMES_PER_SECOND
                    };
                    if flooding {
                        #[expect(clippy::let_underscore_must_use, reason = "best effort: the peer may already have disconnected, and there is no one left to tell")]
                        let _ = sink.send(Message::Close(None)).await;
                        break;
                    }
                    match message {
                        Some(Ok(Message::Text(text))) => {
                            match serde_json::from_str(&text) {
                                Ok(ClientFrame::Event { event, sequence }) => {
                                    #[expect(clippy::let_underscore_must_use, reason = "the session thread may already have stopped, and then the command has nothing to act on")]
                                    let _ = commands.send(Command::Event(Some(event), sequence));
                                }
                                Ok(ClientFrame::Host(facts)) => {
                                    #[expect(
                                        clippy::let_underscore_must_use,
                                        reason = "the session thread may already have stopped, and then the command has nothing to act on"
                                    )]
                                    let _ = commands.send(Command::Host(facts));
                                }
                                Err(_) => {
                                    if let Some(sequence) = unreadable_event(&text) {
                                        #[expect(clippy::let_underscore_must_use, reason = "the session thread may already have stopped, and then the command has nothing to act on")]
                                        let _ = commands.send(Command::Event(None, sequence));
                                    }
                                }
                                Ok(ClientFrame::Hello { .. }) => {}
                            }
                        }
                        Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                        Some(Ok(_)) => {}
                    }
                }
            }
        }
        // Only if this connection is still the one attached: a resume that
        // replaced it keeps the session.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the session thread may already have stopped, and then the command has nothing to act on"
        )]
        let _ = commands.send(Command::Detach(Some(attachment)));
        if let Some(handle) = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&id)
            .filter(|handle| handle.attachment == attachment)
        {
            handle.detached_at = Some(Instant::now());
        }
    }

    /// Drops every connection (as a network failure would); the sessions
    /// stay for the grace period.
    pub fn drop_connections(&self) {
        for handle in self.sessions.lock().unwrap_or_else(PoisonError::into_inner).values() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the session thread may already have stopped, and then the command has nothing to act on"
            )]
            let _ = handle.commands.send(Command::Detach(None));
        }
    }

    /// Drains the instance for a deploy: every session is sent its state
    /// and told to reconnect to `to` after `after`, and stops; new
    /// connections are sent there too.
    pub fn drain(&self, to: &str, after: Duration) {
        self.draining.store(true, Ordering::SeqCst);
        to.clone_into(&mut self.drain_to.lock().unwrap_or_else(PoisonError::into_inner));
        let after_ms = u64::try_from(after.as_millis()).unwrap_or(u64::MAX);
        for (_, handle) in self.sessions.lock().unwrap_or_else(PoisonError::into_inner).drain() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the session thread may already have stopped, and then the command has nothing to act on"
            )]
            let _ = handle.commands.send(Command::Drain(to.to_owned(), after_ms));
        }
    }

    /// The state of session `id`, as a snapshot.
    pub async fn snapshot(&self, id: &str) -> Option<Value> {
        let commands =
            self.sessions.lock().unwrap_or_else(PoisonError::into_inner).get(id)?.commands.clone();
        let (reply, answer) = oneshot::channel();
        commands.send(Command::Snapshot(reply)).ok()?;
        answer.await.ok().flatten()
    }
}

/// The client side: one connection, kept up.
#[derive(Clone)]
pub struct LiveClient {
    inner: Arc<ClientInner>,
}

struct ClientInner {
    state: Mutex<ClientState>,
    changed: watch::Sender<u64>,
    /// Told when there is an event to send.
    unsent: Notify,
}

#[derive(Default)]
struct ClientState {
    tree: Option<WireNode>,
    acknowledged: u64,
    session: Option<String>,
    /// The session's secret, which a resume presents.
    secret: Option<String>,
    snapshot: Option<Value>,
    /// The last sealed state, offered when the server no longer has the
    /// session.
    sealed: Option<String>,
    connected: bool,
    /// The number of the last event.
    sequence: u64,
    /// The last event sent on this connection.
    sent: u64,
    /// Events the server has not acknowledged, with their numbers: sent
    /// again after a reconnect (the server applies each once).
    unacknowledged: Vec<(u64, WireEvent)>,
    /// Past [`MAX_UNACKNOWLEDGED`]: the last value of each control, which
    /// goes out once there is room.
    waiting: Vec<WireEvent>,
    /// How many events were refused.
    refused: u64,
}

/// The most events a client keeps for a server that has not answered them
/// (`L7-F16`): what it sends at once after a reconnect, which so stays under
/// [`MAX_CLIENT_FRAMES_PER_SECOND`].
pub const MAX_UNACKNOWLEDGED: usize = 128;

impl ClientState {
    /// The server says which session this connection is. Another than the
    /// one before is a fresh start (this one was gone, and no sealed state
    /// of it was accepted): what was done in the old one is not done to it.
    fn welcome(&mut self, session: String, secret: String) {
        if self.session.as_ref().is_some_and(|before| *before != session) {
            self.unacknowledged.clear();
            self.waiting.clear();
        }
        self.session = Some(session);
        self.secret = Some(secret);
        self.connected = true;
        self.sent = 0;
    }

    /// Takes what a frame answers.
    fn answer(&mut self, Answer { acknowledged, snapshot, sealed }: Answer) {
        self.snapshot = snapshot;
        if sealed.is_some() {
            self.sealed = sealed;
        }
        self.acknowledge(acknowledged);
    }

    /// The server has done what was done up to `acknowledged`: there is
    /// room for what waited.
    fn acknowledge(&mut self, acknowledged: u64) {
        self.acknowledged = self.acknowledged.max(acknowledged);
        let done = self.acknowledged;
        self.unacknowledged.retain(|(sequence, _)| *sequence > done);
        let room = MAX_UNACKNOWLEDGED.saturating_sub(self.unacknowledged.len());
        let waited: Vec<_> = self.waiting.drain(..room.min(self.waiting.len())).collect();
        for event in waited {
            self.push(event);
        }
    }

    fn push(&mut self, event: WireEvent) {
        self.sequence += 1;
        self.unacknowledged.push((self.sequence, event));
    }

    /// Takes `event` to send: the one place an event is kept, so nothing
    /// grows with what is done while the server is away.
    fn send(&mut self, event: WireEvent) {
        // One right after another for the same control replaces it.
        if self.unacknowledged.last().is_some_and(|(_, last)| event.replaces(last)) {
            self.unacknowledged.pop();
        }
        if self.unacknowledged.len() < MAX_UNACKNOWLEDGED {
            self.push(event);
        } else if event.whole().is_some() {
            self.waiting.retain(|earlier| !event.replaces(earlier));
            self.waiting.push(event);
        } else {
            self.refused += 1;
            if rustnative_core::dev::is_dev() {
                // Never which key: it may be one of a password.
                let what = match &event {
                    WireEvent::Click { target } => format!("a click on {target}"),
                    WireEvent::AccessibilityAction { target, action, .. } => {
                        format!("{action} on {target}")
                    }
                    _ => "a key".to_owned(),
                };
                rustnative_core::log::error(&format!(
                    "rustnative-sync: refused {what}: the server has not answered \
                     {MAX_UNACKNOWLEDGED} events"
                ));
            }
        }
    }

    /// The events not yet sent on this connection.
    fn unsent(&mut self) -> Vec<ClientFrame> {
        let sent = std::mem::replace(&mut self.sent, self.sequence);
        self.unacknowledged
            .iter()
            .filter(|(sequence, _)| *sequence > sent)
            .map(|(sequence, event)| ClientFrame::Event {
                event: event.clone(),
                sequence: *sequence,
            })
            .collect()
    }

    /// The new values of controls that the server has not answered, oldest
    /// first.
    fn values(&self) -> impl Iterator<Item = &WireEvent> {
        self.unacknowledged
            .iter()
            .map(|(_, event)| event)
            .chain(&self.waiting)
            .filter(|event| event.value_of().is_some())
    }
}

impl LiveClient {
    /// Connects to `url` (`ws://host:port`) and keeps the connection up,
    /// on the current tokio runtime.
    #[must_use]
    pub fn connect(url: &str) -> Self {
        let inner = Arc::new(ClientInner {
            state: Mutex::new(ClientState::default()),
            changed: watch::channel(0).0,
            unsent: Notify::new(),
        });
        tokio::spawn(catch_async(Self::maintain(Arc::clone(&inner), url.to_owned())));
        Self { inner }
    }

    async fn maintain(inner: Arc<ClientInner>, mut url: String) {
        loop {
            let Ok((socket, _)) = tokio_tungstenite::connect_async(url.as_str()).await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let (mut sink, mut stream) = socket.split();
            let hello = {
                let state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                ClientFrame::Hello {
                    session: state.session.clone(),
                    secret: state.secret.clone(),
                    sealed: state.sealed.clone(),
                    dom: None,
                }
            };
            if sink
                .send(Message::Text(serde_json::to_string(&hello).unwrap_or_default()))
                .await
                .is_err()
            {
                continue;
            }
            let mut redirect = None;
            // Events wait for the server to say which session this is.
            let mut welcomed = false;
            'connection: loop {
                tokio::select! {
                    () = inner.unsent.notified(), if welcomed => {
                        let frames = inner.state.lock().unwrap_or_else(PoisonError::into_inner).unsent();
                        for frame in frames {
                            if sink.send(Message::Text(serde_json::to_string(&frame).unwrap_or_default())).await.is_err() {
                                break 'connection;
                            }
                        }
                    }
                    message = stream.next() => {
                        let Some(Ok(Message::Text(text))) = message else {
                            if matches!(message, Some(Ok(_))) { continue; }
                            break;
                        };
                        match serde_json::from_str::<ServerFrame>(&text) {
                            Ok(ServerFrame::Welcome { session, secret }) => {
                                // Every event not yet acknowledged is unsent
                                // on this connection.
                                inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .welcome(session, secret);
                                inner.changed.send_modify(|version| *version += 1);
                                welcomed = true;
                                inner.unsent.notify_one();
                            }
                            Ok(ServerFrame::Tree { tree, acknowledged, snapshot, sealed }) => {
                                {
                                    let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                                    state.tree = Some(*tree);
                                    state.answer(Answer { acknowledged, snapshot, sealed });
                                }
                                inner.unsent.notify_one();
                                inner.changed.send_modify(|version| *version += 1);
                            }
                            Ok(ServerFrame::Acknowledged { acknowledged, snapshot, sealed }) => {
                                inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .answer(Answer { acknowledged, snapshot, sealed });
                                inner.unsent.notify_one();
                                inner.changed.send_modify(|version| *version += 1);
                            }
                            Ok(ServerFrame::Drain { to, after_ms, sealed, acknowledged }) => {
                                {
                                    let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                                    // The session and secret stay: the
                                    // sealed state opens only with them.
                                    if sealed.is_some() {
                                        state.sealed = sealed;
                                    }
                                    // The sealed state includes these; the
                                    // new instance must not apply them again.
                                    state.acknowledge(acknowledged);
                                }
                                tokio::time::sleep(Duration::from_millis(after_ms)).await;
                                redirect = (!to.is_empty()).then_some(to);
                                break;
                            }
                            // This client never asks for elements, and a native
                            // client's keys reach the server as they are.
                            Ok(
                                ServerFrame::Dom { .. }
                                | ServerFrame::Shortcuts { .. }
                                | ServerFrame::Watch { .. },
                            ) => {}
                            // Of a later build: a frame, or a control in the
                            // tree, this one does not know. What was shown
                            // stays; what was done is answered.
                            Err(_) => {
                                if let Ok(answer) = serde_json::from_str::<Answer>(&text) {
                                    inner
                                        .state
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .answer(answer);
                                    inner.unsent.notify_one();
                                    inner.changed.send_modify(|version| *version += 1);
                                }
                            }
                        }
                    }
                }
            }
            inner.state.lock().unwrap_or_else(PoisonError::into_inner).connected = false;
            inner.changed.send_modify(|version| *version += 1);
            if let Some(to) = redirect {
                url = to;
            } else {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    /// Sends a client event; a control's new value shows locally at once.
    /// With [`MAX_UNACKNOWLEDGED`] events the server has not answered, the
    /// last value of each control waits for room, and anything else done (a
    /// click) is refused: [`refused`](Self::refused) counts it.
    pub fn send(&self, event: &Event) {
        let Some(wire) = WireEvent::from_event(event) else { return };
        let shows = wire.value_of().is_some();
        let refused = {
            let mut state = self.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
            let before = state.refused;
            state.send(wire);
            state.refused != before
        };
        if shows || refused {
            self.inner.changed.send_modify(|version| *version += 1);
        }
        self.inner.unsent.notify_one();
    }

    /// How many events were refused since the client connected, because the
    /// server had not answered [`MAX_UNACKNOWLEDGED`] before them. Nothing on
    /// screen says so, so an application should, when this grows:
    /// [`changed`](Self::changed) answers then too.
    #[must_use]
    pub fn refused(&self) -> u64 {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).refused
    }

    /// Whether the server has done all that was done here: its state then
    /// has everything.
    fn is_settled(&self) -> bool {
        let state = self.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.unacknowledged.is_empty() && state.waiting.is_empty()
    }

    /// The latest tree, with local echoes applied.
    #[must_use]
    pub fn view(&self) -> Option<Node> {
        let state = self.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut tree = state.tree.clone()?;
        for event in state.values() {
            echo(&mut tree, event);
        }
        Some(tree.into_node())
    }

    /// Whether the connection is up.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).connected
    }

    /// The session's id.
    #[must_use]
    pub fn session(&self) -> Option<String> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).session.clone()
    }

    /// Waits until something changes.
    pub async fn changed(&self) {
        let mut receiver = self.inner.changed.subscribe();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a closed channel means no further change will come, which also ends the wait"
        )]
        let _ = receiver.changed().await;
    }
}

/// Shows the new value `event` is in its control in `tree`.
fn echo(tree: &mut WireNode, event: &WireEvent) {
    if event.value_of() == Some(tree.key.as_str()) {
        show(&mut tree.content, event);
        return;
    }
    if let WireKind::Column { children, .. } | WireKind::Row { children, .. } = &mut tree.content {
        // The radios directly in one container are one group: a tick in one
        // takes it from the others.
        let ticked = matches!(event, WireEvent::Toggled { on: true, .. })
            && children.iter().any(|child| {
                event.value_of() == Some(child.key.as_str())
                    && matches!(child.content, WireKind::Control { control: Control::Radio { .. } })
            });
        for child in children {
            if let WireKind::Control { control: Control::Radio { selected, .. } } =
                &mut child.content
            {
                *selected &= !ticked;
            }
            echo(child, event);
        }
    }
}

/// Puts the value `event` is in `content`, if it is a control that has such
/// a value.
fn show(content: &mut WireKind, event: &WireEvent) {
    match (content, event) {
        (WireKind::TextInput(field), WireEvent::TextChanged { value, .. }) => {
            value.clone_into(&mut field.value);
        }
        (
            WireKind::Control { control: Control::MultilineText { value: shown } },
            WireEvent::TextChanged { value, .. },
        ) => value.clone_into(shown),
        (WireKind::TabBar { labels, selected }, WireEvent::TabSelected { index, .. })
            if *index < labels.len() =>
        {
            *selected = *index;
        }
        (WireKind::Control { control }, event) => match (control, event) {
            (
                Control::Checkbox { checked: shown, .. }
                | Control::Toggle { on: shown, .. }
                | Control::Radio { selected: shown, .. },
                WireEvent::Toggled { on, .. },
            ) => *shown = *on,
            (
                Control::Slider { value: shown, .. } | Control::Spinner { value: shown, .. },
                WireEvent::ValueChanged { value, .. },
            ) => *shown = *value,
            // The choice may be one the server's options no longer have.
            (
                Control::Select { options: items, selected } | Control::ListBox { items, selected },
                WireEvent::SelectionChanged { index, .. },
            ) if index.is_none_or(|index| index < items.len()) => *selected = *index,
            (Control::DatePicker { date: shown }, WireEvent::DateChanged { date, .. }) => {
                *shown = *date;
            }
            _ => {}
        },
        _ => {}
    }
}

/// The client component showing a live tree: its view is the server's
/// tree, reconciled like any other; its events go to the server.
pub struct RemoteView {
    client: LiveClient,
}

/// A remote tree arrived.
#[derive(Debug, Clone, Copy)]
pub struct Changed;

impl Component for RemoteView {
    type Props = LiveClient;
    type Message = Changed;
    fn new(client: LiveClient) -> Self {
        Self { client }
    }
    fn props(&self) -> &LiveClient {
        &self.client
    }
    fn set_props(&mut self, client: LiveClient) {
        self.client = client;
    }
    fn view(&self) -> Node {
        self.client.view().unwrap_or_else(|| Node::label("connecting", "Connecting…"))
    }
    fn update(&mut self, event: Event) {
        self.client.send(&event);
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, Changed>) -> Node {
        let client = self.client.clone();
        context.spawn(async move {
            client.changed().await;
            Changed
        });
        self.view()
    }
}

impl PartialEq for LiveClient {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl LiveClient {
    /// What the application hands over of the session's state
    /// ([`LiveApp::handoff`]), as last received.
    #[must_use]
    pub fn snapshot(&self) -> Option<Value> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).snapshot.clone()
    }
}

/// How a subtree is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderMode {
    /// Rendered once on the server; no interaction.
    Static,
    /// Held on the server; events go there.
    ServerInteractive,
    /// Run on the client.
    ClientInteractive,
    /// Server-interactive until the client has the component, then
    /// client-interactive, carrying the state across: what
    /// [`LiveApp::handoff`] gives. A session that hands over none stays on
    /// the server.
    Auto,
}

type Mount = Arc<
    dyn Fn(&mut rustnative_core::ComponentContext<'_, Changed>, Option<Value>) -> Node
        + Send
        + Sync,
>;

/// The components the client has, by name — the client's module.
#[derive(Clone, Default)]
pub struct ClientModules {
    mounts: Arc<Mutex<BTreeMap<String, Mount>>>,
}

impl ClientModules {
    /// No components yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes component `C` available as `name`, its props built from the
    /// state snapshot it takes over (none: a fresh start).
    pub fn register<C: Component>(
        &self,
        name: &str,
        props: impl Fn(Option<Value>) -> C::Props + Send + Sync + 'static,
    ) where
        C::Props: Clone,
    {
        let key = format!("local-{name}");
        let mount: Mount = Arc::new(move |context, snapshot| {
            let props = props(snapshot);
            context.child_with_props::<C, _>(&key, props, C::new)
        });
        self.mounts.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_owned(), mount);
    }

    fn get(&self, name: &str) -> Option<Mount> {
        self.mounts.lock().unwrap_or_else(PoisonError::into_inner).get(name).cloned()
    }
}

/// A subtree in one of the [`RenderMode`]s.
#[derive(Clone)]
pub struct SubtreeProps {
    /// The component's name, on the server and in [`ClientModules`].
    pub name: String,
    /// How it renders.
    pub mode: RenderMode,
    /// The connection to its server session.
    pub client: LiveClient,
    /// The client's components.
    pub modules: ClientModules,
}

impl PartialEq for SubtreeProps {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.mode == other.mode && self.client == other.client
    }
}

/// See [`RenderMode`]. On a switch from the server to the client, the
/// client component starts from the server session's last state snapshot:
/// nothing the person did is lost.
pub struct Subtree {
    props: SubtreeProps,
    frozen: Option<Node>,
    /// Once on the client: the state it started from.
    local: Option<Carried>,
}

/// The state a subtree carried from the server (none: a fresh start).
#[derive(Debug, Clone)]
struct Carried(Option<Value>);

impl Component for Subtree {
    type Props = SubtreeProps;
    type Message = Changed;
    fn new(props: SubtreeProps) -> Self {
        Self { props, frozen: None, local: None }
    }
    fn props(&self) -> &SubtreeProps {
        &self.props
    }
    fn set_props(&mut self, props: SubtreeProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("subtree", [])
    }
    fn update(&mut self, event: Event) {
        if self.local.is_none() && self.props.mode != RenderMode::Static {
            self.props.client.send(&event);
        }
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, Changed>) -> Node {
        let mount = match self.props.mode {
            RenderMode::ClientInteractive => {
                self.local.get_or_insert(Carried(None));
                self.props.modules.get(&self.props.name)
            }
            RenderMode::Auto => {
                let mount = self.props.modules.get(&self.props.name);
                if mount.is_some() && self.local.is_none() {
                    // The switch: take over the server session's state. A
                    // session on screen that hands over none keeps going, and
                    // so does one that has yet to do what was done here.
                    let state = self.props.client.snapshot();
                    if (state.is_some() && self.props.client.is_settled())
                        || self.props.client.view().is_none()
                    {
                        self.local = Some(Carried(state));
                    }
                }
                mount
            }
            RenderMode::Static | RenderMode::ServerInteractive => None,
        };
        if let (Some(mount), Some(snapshot)) = (mount, &self.local) {
            return Node::column("subtree", [mount(context, snapshot.0.clone())]);
        }
        let client = self.props.client.clone();
        if self.props.mode == RenderMode::Static {
            if self.frozen.is_none() {
                self.frozen = client.view();
                if self.frozen.is_none() {
                    context.spawn(async move {
                        client.changed().await;
                        Changed
                    });
                }
            }
            return self.frozen.clone().unwrap_or_else(|| Node::label("loading", "Loading…"));
        }
        context.spawn(async move {
            client.changed().await;
            Changed
        });
        self.props.client.view().unwrap_or_else(|| Node::label("connecting", "Connecting…"))
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::environment::{SizeClass, keys};
    use rustnative_core::{
        Component, ComponentContext, ComponentTree, Control, EdgeInsets, Event, Node,
    };

    use super::{
        Arc, Changed, ClientInner, ClientModules, ClientState, HostFacts, LiveClient, Mutex,
        Notify, PoisonError, RenderMode, Subtree, SubtreeProps, WireEvent, WireNode, apply_host,
        watch,
    };

    fn click() -> WireEvent {
        WireEvent::Click { target: "pay".into() }
    }

    fn typed(target: &str, value: &str) -> WireEvent {
        WireEvent::TextChanged { target: target.into(), value: value.into() }
    }

    // L7-F16
    #[test]
    fn what_was_done_in_a_session_that_is_gone_is_not_done_to_the_next() {
        let mut state = ClientState::default();
        state.send(click());
        state.welcome("first".into(), "secret".into());
        assert_eq!(state.unsent().len(), 1, "done before the first welcome");
        assert!(state.unsent().is_empty(), "once on a connection");
        state.send(typed("name", "Ada"));
        state.welcome("first".into(), "secret".into());
        assert_eq!((state.unsent().len(), state.values().count()), (2, 1), "a resume");
        state.welcome("second".into(), "secret".into());
        assert_eq!((state.unsent().len(), state.values().count()), (0, 0));
    }

    // L7-F16: what is kept is all there is, sent or not, so this is the
    // bound of a client whose server is away.
    #[test]
    fn events_for_an_unreachable_server_are_bounded_and_no_text_is_dropped() {
        let mut state = ClientState::default();
        for value in 0..10_000 {
            state.send(WireEvent::ValueChanged { target: "slider".into(), value });
        }
        assert_eq!(state.unacknowledged.len(), 1, "a drag is its last value");
        for _ in 0..10_000 {
            state.send(click());
        }
        assert_eq!(state.unacknowledged.len(), super::MAX_UNACKNOWLEDGED);
        for text in ["A", "Ad", "Ada"] {
            state.send(typed("name", text));
            state.send(typed("city", "London"));
            state.send(click());
        }
        assert_eq!(state.unacknowledged.len(), super::MAX_UNACKNOWLEDGED);
        assert_eq!(state.refused, 10_000 - 127 + 3, "each click there was no room for");
        let last = [typed("name", "Ada"), typed("city", "London")];
        assert_eq!(state.waiting, last);
        assert_eq!(state.values().skip(1).collect::<Vec<_>>(), last.iter().collect::<Vec<_>>());
        // There is room again: the text goes out, in the order it was typed.
        state.welcome("first".into(), "secret".into());
        assert_eq!(state.unsent().len(), super::MAX_UNACKNOWLEDGED);
        state.acknowledge(10_001);
        let sent: Vec<_> = state.unsent().into_iter().map(|frame| format!("{frame:?}")).collect();
        assert!(sent[0].contains("Ada") && sent[1].contains("London"), "{sent:?}");
        assert_eq!((sent.len(), state.waiting.len()), (2, 0));
        const { assert!(super::MAX_UNACKNOWLEDGED < super::MAX_CLIENT_FRAMES_PER_SECOND as usize) };
    }

    /// A client with no connection, in `state`.
    fn client(state: ClientState) -> LiveClient {
        LiveClient {
            inner: Arc::new(ClientInner {
                state: Mutex::new(state),
                changed: watch::channel(0).0,
                unsent: Notify::new(),
            }),
        }
    }

    // L7-F16: every control's new value shows at once, waits past the bound,
    // and gives way to the server's when it is answered.
    #[test]
    fn a_new_value_shows_until_the_server_has_answered_it() {
        let date = |day| rustnative_core::CalendarDate::new(2026, 12, day).unwrap();
        let screen = |values: bool| {
            let options = ["S".to_owned(), "M".to_owned()];
            Node::column(
                "form",
                [
                    Node::text_input("name", if values { "Ada" } else { "" }),
                    Node::control(
                        "note",
                        Control::MultilineText { value: if values { "Hi" } else { "" }.into() },
                    ),
                    Node::spinner("count", if values { 12 } else { 1 }, 0, 99),
                    Node::slider("volume", if values { 30 } else { 10 }, 0, 100),
                    Node::control(
                        "agree",
                        Control::Checkbox { label: "I agree".into(), checked: values },
                    ),
                    Node::row(
                        "sizes",
                        [Node::radio("small", "S", values), Node::radio("large", "L", !values)],
                    ),
                    Node::control(
                        "size",
                        Control::Select { options: options.into(), selected: values.then_some(1) },
                    ),
                    Node::tab_bar(
                        "tabs",
                        ["One", "Two"],
                        usize::from(values),
                        rustnative_core::LayoutStyle::default(),
                    ),
                    Node::control(
                        "day",
                        Control::DatePicker { date: date(if values { 2 } else { 1 }) },
                    ),
                ],
            )
        };
        let arrived = |node: &Node| WireNode::from_node(node).into_node();
        let done = |state: &mut ClientState| {
            state.send(typed("name", "Ada"));
            state.send(typed("note", "Hi"));
            for (target, value) in [("count", 12), ("volume", 30)] {
                state.send(WireEvent::ValueChanged { target: target.into(), value });
            }
            for target in ["agree", "small"] {
                state.send(WireEvent::Toggled { target: target.into(), on: true });
            }
            state.send(WireEvent::SelectionChanged { target: "size".into(), index: Some(1) });
            state.send(WireEvent::TabSelected { target: "tabs".into(), index: 1 });
            state.send(WireEvent::DateChanged { target: "day".into(), date: date(2) });
        };
        for clicks in [0, super::MAX_UNACKNOWLEDGED] {
            let mut state = ClientState {
                tree: Some(WireNode::from_node(&screen(false))),
                ..ClientState::default()
            };
            for _ in 0..clicks {
                state.send(click());
            }
            done(&mut state);
            assert_eq!(state.refused, 0, "a value waits");
            let live = client(state);
            assert_eq!(live.view(), Some(arrived(&screen(true))), "after {clicks} clicks");
            live.inner.state.lock().unwrap_or_else(PoisonError::into_inner).acknowledge(1000);
            live.inner.state.lock().unwrap_or_else(PoisonError::into_inner).acknowledge(1000);
            assert_eq!(live.view(), Some(arrived(&screen(false))), "the server refused them");
        }
    }

    // L7-F16: `VALUES` in the browser runtime and `value_of` here say the same.
    #[test]
    fn the_browser_and_the_native_client_hold_the_same_events_values() {
        // The error for a kind that is none names every kind there is.
        let none = serde_json::from_str::<WireEvent>(r#"{"event":"?"}"#).unwrap_err().to_string();
        let kinds: Vec<&str> = none.split('`').skip(3).step_by(2).collect();
        assert!(kinds.contains(&"click") && kinds.contains(&"date_changed"), "{none}");
        let event = |kind: &str| {
            [serde_json::json!("text"), serde_json::json!(1)]
                .into_iter()
                .find_map(|value| {
                    let event = serde_json::json!({
                        "event": kind, "target": "it", "value": value, "on": true, "index": 1,
                        "date": rustnative_core::CalendarDate::new(2026, 12, 25),
                        "first": 0, "last_exclusive": 1, "key": rustnative_core::KeyCode::Enter,
                        "modifiers": rustnative_core::KeyModifiers::default(),
                        "element": "bar", "action": "invoke",
                    });
                    serde_json::from_value::<WireEvent>(event).ok()
                })
                .unwrap_or_else(|| panic!("the fields of {kind} are missing here"))
        };
        let mut here: Vec<&str> =
            kinds.into_iter().filter(|kind| event(kind).value_of().is_some()).collect();
        let runtime = concat!(env!("CARGO_MANIFEST_DIR"), "/../rustnative-web/src/runtime/rn.js");
        let runtime = std::fs::read_to_string(runtime).unwrap();
        let (_, rest) = runtime.split_once("const VALUES = ").unwrap();
        let mut there: Vec<&str> = serde_json::from_str(rest.split_once(';').unwrap().0).unwrap();
        here.sort_unstable();
        there.sort_unstable();
        assert_eq!(there, here, "VALUES in rn.js, and value_of");
    }

    // L7-F16
    #[test]
    fn a_refused_click_is_told_to_the_application() {
        let live = client(ClientState::default());
        {
            let mut state = live.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
            for _ in 0..super::MAX_UNACKNOWLEDGED {
                state.send(click());
            }
        }
        let node = WireNode::from_node(&Node::button("pay", "Pay")).into_node();
        let changes = live.inner.changed.subscribe();
        live.send(&Event::Click { target: node.id() });
        assert_eq!(live.refused(), 1);
        assert!(changes.has_changed().unwrap(), "whoever waits for a change is woken");
    }

    /// The client's own component: what it carries is in its view.
    struct Here(Option<serde_json::Value>);

    impl Component for Here {
        type Props = Option<serde_json::Value>;
        type Message = Changed;
        fn new(carried: Self::Props) -> Self {
            Self(carried)
        }
        fn props(&self) -> &Self::Props {
            &self.0
        }
        fn set_props(&mut self, carried: Self::Props) {
            self.0 = carried;
        }
        fn view(&self) -> Node {
            Node::label("here", format!("here with {:?}", self.0))
        }
        fn update(&mut self, _: Event) {}
    }

    // L7-F8: what the client would start from lacks what is on its way.
    #[test]
    fn a_subtree_stays_on_the_server_until_all_done_there_is_acknowledged() {
        let mut state = ClientState {
            tree: Some(WireNode::from_node(&Node::label("there", "on the server"))),
            snapshot: Some(serde_json::json!(7)),
            ..ClientState::default()
        };
        state.send(click());
        let live = client(state);
        let modules = ClientModules::new();
        modules.register::<Here>("tally", |carried| carried);
        let shown = || {
            let mut tree = ComponentTree::new(Subtree::new(SubtreeProps {
                name: "tally".into(),
                mode: RenderMode::Auto,
                client: live.clone(),
                modules: modules.clone(),
            }));
            tree.render().unwrap();
            format!("{:?}", tree.view())
        };
        assert!(shown().contains("on the server"), "the click is on its way");
        live.inner.state.lock().unwrap_or_else(PoisonError::into_inner).acknowledge(1);
        assert!(shown().contains("here with Some(Number(7))"), "{}", shown());
    }

    #[test]
    fn a_choice_a_tab_and_a_date_reach_the_server() {
        let bar = rustnative_core::NodeId::from_key("bar");
        let keys = rustnative_core::wire::WireKeys::of(&Node::label("bar", "b"));
        let date = rustnative_core::CalendarDate::new(2026, 12, 25).unwrap();
        for event in [
            Event::SelectionChanged { target: bar, index: Some(2) },
            Event::SelectionChanged { target: bar, index: None },
            Event::TabSelected { target: bar, index: 1 },
            Event::DateChanged { target: bar, date },
        ] {
            let wire = serde_json::to_string(&WireEvent::from_event(&event).unwrap()).unwrap();
            let back: WireEvent = serde_json::from_str(&wire).unwrap();
            assert_eq!(back.into_event(&keys), Some(event), "{wire}");
        }
        let never =
            r#"{"event":"date_changed","target":"bar","date":{"year":2026,"month":13,"day":1}}"#;
        // Refused as it is read, by the date itself: no event is made of it.
        let refused = serde_json::from_str::<WireEvent>(never).unwrap_err().to_string();
        assert!(refused.contains("2026-13-01 is not a date"), "{refused}");
    }

    // L9-F54: IPv4 clients behind a dual-stack socket keep their own bucket.
    #[test]
    fn a_mapped_ipv4_client_counts_as_itself() {
        let one: std::net::IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        let two: std::net::IpAddr = "::ffff:203.0.113.8".parse().unwrap();
        assert_ne!(super::client_bucket(one), super::client_bucket(two));
        let host: std::net::IpAddr = "2001:db8::1".parse().unwrap();
        let neighbour: std::net::IpAddr = "2001:db8::2".parse().unwrap();
        assert_eq!(super::client_bucket(host), super::client_bucket(neighbour));
    }

    /// Chooses its arrangement from its own container's width.
    struct Adaptive;

    impl Component for Adaptive {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::column("panel", [])
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let label = match context.container_classes("panel").map(|classes| classes.width) {
                Some(SizeClass::Compact) | None => "compact",
                Some(_) => "roomy",
            };
            Node::column("panel", [Node::label("arrangement", label)])
        }
    }

    fn arrangement(tree: &ComponentTree) -> String {
        use rustnative_core::wire::{WireKind, WireNode};
        fn label(node: &WireNode) -> Option<String> {
            match &node.content {
                WireKind::Label { text } => Some(text.clone()),
                WireKind::Column { children, .. } => children.iter().find_map(label),
                _ => None,
            }
        }
        label(&WireNode::from_node(&tree.view())).unwrap_or_default()
    }

    #[test]
    fn a_browsers_host_facts_reach_the_session_tree() {
        let mut tree = ComponentTree::new(Adaptive);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in the tree's `last_render_error`, which the snapshot reports"
        )]
        let _ = tree.render();
        assert_eq!(arrangement(&tree), "compact");
        let watched: Vec<String> =
            tree.watched_nodes().into_iter().map(rustnative_core::wire::key_of).collect();
        assert_eq!(watched, ["panel"], "the browser is told what to measure");
        let keys = rustnative_core::wire::WireKeys::of(&tree.view());
        apply_host(
            &mut tree,
            &keys,
            HostFacts {
                viewport: (1280, 800),
                safe_area: (24, 0, 0, 16),
                sizes: vec![
                    ("panel".to_owned(), 1000, 300),
                    // A key the session never sent is not measured.
                    ("7~never-sent".to_owned(), 5, 5),
                ],
                focused: None,
            },
        );
        assert_eq!(arrangement(&tree), "roomy", "the container decides by its own size");
        assert_eq!(tree.environment(&keys::SIZE_CLASS).width, SizeClass::Expanded);
        assert_eq!(tree.environment(&keys::SAFE_AREA), EdgeInsets::logical(24, 0, 0, 16));
    }

    /// Keeps which of its fields it heard has the focus.
    #[derive(Default)]
    struct Fields(Option<rustnative_core::NodeId>, u32);

    impl Component for Fields {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self::default()
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            let heard = match self.0.and_then(rustnative_core::NodeId::local_key) {
                Some(key) => format!("{key} after {}", self.1),
                None => format!("none after {}", self.1),
            };
            Node::column(
                "form",
                [
                    Node::label("arrangement", heard),
                    Node::text_input("name", ""),
                    Node::text_input("city", ""),
                ],
            )
        }
        fn update(&mut self, event: Event) {
            self.1 += 1;
            match event {
                Event::FocusGained { target } => self.0 = Some(target),
                Event::FocusLost { .. } => self.0 = None,
                _ => {}
            }
        }
    }

    // U36 R3: a session never knew which of its fields the person was in.
    #[test]
    fn a_browsers_focus_reaches_each_tree_the_session_has() {
        // An older page's facts name no focus.
        let mut facts: HostFacts =
            serde_json::from_str(r#"{"viewport":[800,600],"safe_area":[0,0,0,0],"sizes":[]}"#)
                .unwrap();
        // The second is a session made anew, behind the same page.
        for _ in 0..2 {
            let mut tree = ComponentTree::new(Fields::default());
            let keys = rustnative_core::wire::WireKeys::of(&tree.view());
            let mut heard = |focused: Option<&str>| {
                facts.focused = focused.map(str::to_owned);
                apply_host(&mut tree, &keys, facts.clone());
                arrangement(&tree)
            };
            assert_eq!(heard(None), "none after 0");
            assert_eq!(heard(Some("name")), "name after 1");
            assert_eq!(heard(Some("name")), "name after 1", "said again, heard once");
            assert_eq!(heard(Some("city")), "city after 3");
            assert_eq!(heard(Some("7~never-sent")), "none after 4");
        }
    }
}

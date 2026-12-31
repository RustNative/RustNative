//! Server-interactive mode: a component tree per connection on the
//! server, its trees sent to the client, the client's events sent back.
//!
//! - The server ([`LiveServer`]) runs each session's `ComponentTree` on its
//!   own thread (trees are not `Send`), and sends the tree as a [`WireNode`]
//!   whenever it changed. The thread sleeps until the client, a task or a
//!   timer has something for it, and then renders what that changed. So a
//!   `render` that reads the wall clock, or state that sessions share, is not
//!   called again when those change: a component hears of them by a task's
//!   message (a timer, a channel) or a [`rustnative_core::Store`].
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
//!   read, forge, or reuse it for another session. With a database
//!   (`LiveServer::seal_snapshots_once`) each seal is acted on once among all
//!   the instances, for as long as the record of it is kept; a state may have
//!   several seals, and each of them can be.
//!   Without a key no state leaves the server, and such a session starts
//!   fresh.
//! - [`LiveServer::drain`] (a deploy) sends every client its sealed state
//!   and where to reconnect; the clients move to the new instance without
//!   losing state.
//! - The server, not the client, decides what an event may touch: the
//!   core refuses input at a node that is disabled, hidden, or not in the
//!   session's tree (`ComponentTree::dispatch`), and a wire key longer than
//!   [`MAX_WIRE_KEY`] is dropped before it.
//! - One client address holds at most
//!   [`DEFAULT_MAX_SESSIONS_PER_CLIENT`] sessions and has at most
//!   [`DEFAULT_MAX_CONNECTIONS_PER_CLIENT`] connections, and one sending
//!   more than [`MAX_CLIENT_FRAMES_PER_SECOND`] frames is closed.
//! - A client that does not read is sent the newest tree when it reads again,
//!   not each one, and is cut off by the bound every listener here has
//!   ([`rustnative_core::listen::WriteDeadline`]). One that says nothing is
//!   asked after 20 s, and cut off when it has not answered in 40 s and the
//!   time that reading what it was sent takes on a slow line. Its
//!   session waits for it, as after any lost connection.
//!
//! The transport is a WebSocket carrying JSON frames.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rustnative_core::listen::{MIN_SEND_RATE, WRITE_WINDOW, WriteDeadline};
use rustnative_core::panic::catch_async;
use rustnative_core::secret::Secret;
use rustnative_core::wire::{
    ComponentNames, WireKeys, WireKind, WireNode, WirePlace, WireTraits, session_capabilities,
};
use rustnative_core::{
    Component, ComponentId, ComponentTree, Composition, Control, Event, HostWake, InputRequest,
    Node, Resumed, Scheduler, Services, Theme,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc as async_mpsc, oneshot, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};

mod dial;

pub use dial::{DrainError, LiveConnect, LiveError};
use dial::{Socket, Target, Unreached, among};

/// The version of the Live wire this build speaks: of [`ClientFrame`],
/// [`ServerFrame`] and what they carry, the wire tree ([`WireNode`]) too.
///
/// A frame, a kind of event or an optional field that is new does not raise
/// it: a peer passes over what it does not know, and an event a server cannot
/// read is answered as refused. A shape that changed raises it, and so does a
/// new kind of node or a new name in what a server sends (a role, a control, a
/// cursor): a client that does not know it reads nothing of that tree and keeps
/// its old screen. A server goes on reading the version before, and writes to
/// a client of it only what that version has.
pub const LIVE_PROTOCOL: u32 = 1;

/// The oldest version this build still speaks. 0 is a peer that names none,
/// of before the versions (2026-12): its frames are version 1's.
pub const OLDEST_LIVE_PROTOCOL: u32 = 0;

/// Of a `hello` only what every version has: the rest may be of another
/// shape.
#[derive(Deserialize)]
struct Greeting {
    frame: String,
    #[serde(default)]
    protocol: u32,
}

/// Whether `text` is a `hello` of a version this build does not speak.
fn outdated(text: &str) -> bool {
    serde_json::from_str::<Greeting>(text).is_ok_and(|greeting| {
        greeting.frame == "hello"
            && !(OLDEST_LIVE_PROTOCOL..=LIVE_PROTOCOL).contains(&greeting.protocol)
    })
}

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
        /// Whether the key is held down since an earlier press, which this one
        /// repeats. Left out, as by a client of an earlier build: it is not.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        repeated: bool,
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
    /// What an input method, or the keyboard, says of the text a person is
    /// entering in a node that takes raw text itself (a canvas editor), and
    /// so the text itself, which `Debug` prints. The session's core makes
    /// what components hear of it, as of a native host's
    /// ([`rustnative_core::Composition`]).
    Composition {
        /// The node's wire key.
        target: String,
        /// The step.
        composition: WireComposition,
    },
}

/// A step of [`WireEvent::Composition`]: [`rustnative_core::Composition`] on
/// the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireComposition {
    /// An input method began to compose.
    Started,
    /// The text not yet committed changed.
    Updated {
        /// All of it.
        text: String,
        /// How many of its characters are before the caret.
        cursor: usize,
    },
    /// Text to insert: what was composed, or typed with nothing composed.
    Committed {
        /// The text.
        text: String,
    },
    /// The composition ended with no text.
    Cancelled,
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
            | Self::Composition { .. }
            | Self::AccessibilityAction { .. } => None,
        }
    }

    /// Whether a person did this, and so wants to hear that nothing came of
    /// it. The rest is a page or an input method tidying up, as an ordinary
    /// render has it do; of a composition only the text that came of it is
    /// lost to a person.
    fn is_done(&self) -> bool {
        match self {
            Self::VisibleRangeChanged { .. } => false,
            Self::Composition { composition, .. } => {
                matches!(composition, WireComposition::Committed { text } if !text.is_empty())
            }
            Self::Click { .. }
            | Self::TextChanged { .. }
            | Self::Toggled { .. }
            | Self::ValueChanged { .. }
            | Self::SelectionChanged { .. }
            | Self::TabSelected { .. }
            | Self::DateChanged { .. }
            | Self::KeyDown { .. }
            | Self::AccessibilityAction { .. } => true,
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
            Event::KeyDown { target, key: code, modifiers, repeated } => Self::KeyDown {
                target: match target {
                    Some(target) => Some(key(target)?),
                    None => None,
                },
                key: *code,
                modifiers: *modifiers,
                repeated: *repeated,
            },
            Event::AccessibilityAction { target, element: Some(element), action } => {
                Self::AccessibilityAction {
                    target: key(target)?,
                    element: element.local_key()?,
                    action: action_name(action)?.to_owned(),
                }
            }
            Event::Composition { target, composition } => Self::Composition {
                target: key(target.as_ref()?)?,
                composition: match composition {
                    Composition::Started => WireComposition::Started,
                    Composition::Updated { text, cursor } => {
                        WireComposition::Updated { text: text.clone(), cursor: *cursor }
                    }
                    // Its text follows as `TextInput`, which is sent instead:
                    // the session's core makes both of one.
                    Composition::Committed { text } if !text.is_empty() => return None,
                    Composition::Committed { text } => {
                        WireComposition::Committed { text: text.clone() }
                    }
                    Composition::Cancelled => WireComposition::Cancelled,
                },
            },
            Event::TextInput { target, text } => Self::Composition {
                target: key(target.as_ref()?)?,
                composition: WireComposition::Committed { text: text.clone() },
            },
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
            | Self::Composition { target, .. }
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
            Self::KeyDown { target, key, modifiers, repeated } => {
                let target = match target {
                    Some(target) => Some(node(&target)?),
                    None => None,
                };
                Event::KeyDown { target, key, modifiers, repeated }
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
            Self::Composition { target, composition } => Event::Composition {
                target: Some(node(&target)?),
                composition: match composition {
                    WireComposition::Started => Composition::Started,
                    // A place in the text, whatever the client wrote.
                    WireComposition::Updated { text, cursor } => {
                        let cursor = cursor.min(text.chars().count());
                        Composition::Updated { text, cursor }
                    }
                    WireComposition::Committed { text } => Composition::Committed { text },
                    WireComposition::Cancelled => Composition::Cancelled,
                },
            },
        })
    }
}

/// What a client knows of the window or page it shows a session in: the host
/// traits a native backend feeds its tree, as a browser measures them, or as
/// a native client's host reports them ([`LiveClient::report_host`]).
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
    /// has. A client sends its facts on every welcome, so a session's tree
    /// knows it however it began: over the server's markup, resumed, or
    /// made anew. Absent from an older page: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<String>,
    /// What the person's system is set to, and the window's `width`: those
    /// that are known (its `area` is the viewport's). Absent from an older
    /// page: none, and the session's tree keeps what it has.
    #[serde(default, skip_serializing_if = "WireTraits::is_empty")]
    pub traits: WireTraits,
}

/// What `Debug` prints for a secret or a seal of a frame.
struct Hidden;

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// What the client sends. `Debug` prints neither the session's secret nor its
/// sealed state.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum ClientFrame {
    /// The client's host facts, when they change; the latest wins, so they are
    /// not numbered as events are.
    Host(HostFacts),
    /// The first frame: the session to resume, and the sealed state to
    /// start from if the server no longer has it.
    Hello {
        /// The version of this wire the client speaks ([`LIVE_PROTOCOL`]);
        /// absent: 0.
        #[serde(default)]
        protocol: u32,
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
        /// Where on its page the session's component goes on: its language,
        /// what the page provides around it, and the browser's platform. A
        /// tree that this `hello` begins has them before it renders, also one
        /// made from the sealed state; a session that is still held keeps its
        /// own. From the client, so nothing to trust. Absent from an older
        /// page and a native client: the defaults.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env: Option<WirePlace>,
    },
    /// An event, numbered so the server can acknowledge it.
    Event {
        /// The event.
        event: WireEvent,
        /// Its number.
        sequence: u64,
    },
}

impl std::fmt::Debug for ClientFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Host(facts) => f.debug_tuple("Host").field(facts).finish(),
            Self::Hello { protocol, session, secret, sealed, dom, env } => f
                .debug_struct("Hello")
                .field("protocol", protocol)
                .field("session", session)
                .field("secret", &secret.as_ref().map(|_| Hidden))
                .field("sealed", &sealed.as_ref().map(|_| Hidden))
                .field("dom", dom)
                .field("env", env)
                .finish(),
            Self::Event { event, sequence } => {
                f.debug_struct("Event").field("event", event).field("sequence", sequence).finish()
            }
        }
    }
}

/// The number of `text`, a frame that could not be read: its event holds a
/// number no `i64` does, or is of a kind another build has. It is answered
/// all the same, or the client would keep it, and the value it is, for good.
fn unreadable_event(text: &str) -> Option<Unread> {
    // The rest is passed over, whatever is in it.
    #[derive(Deserialize)]
    struct Numbered {
        sequence: u64,
    }
    #[derive(Deserialize)]
    struct Kind {
        event: String,
    }
    // Its event may have any shape.
    #[derive(Deserialize)]
    struct Named {
        event: Kind,
    }
    let numbered: Numbered = serde_json::from_str(text).ok()?;
    if rustnative_core::dev::is_dev() {
        rustnative_core::log::error(&format!(
            "rustnative-sync: event {} of a live session cannot be read (a number out of range, \
             or a kind this build does not know): it is refused",
            numbered.sequence
        ));
    }
    let page = serde_json::from_str::<Named>(text)
        .is_ok_and(|named| named.event.event == "visible_range_changed");
    Some(Unread { sequence: numbered.sequence, done: !page })
}

/// An event that could not be read.
struct Unread {
    sequence: u64,
    /// [`WireEvent::is_done`], as far as it can be told.
    done: bool,
}

/// What a client takes from every frame that answers events, one it cannot
/// read the rest of too.
#[derive(Deserialize)]
struct Answer {
    acknowledged: u64,
    snapshot: Option<Value>,
    #[serde(default)]
    sealed: Option<String>,
    #[serde(default)]
    refused: Vec<u64>,
}

/// What the server sends. `Debug` prints neither the session's secret nor its
/// sealed state.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum ServerFrame {
    /// The session this connection is.
    Welcome {
        /// The version of this wire the server speaks ([`LIVE_PROTOCOL`]);
        /// absent: 0. What it sends is of the lower of the two.
        #[serde(default)]
        protocol: u32,
        /// Its id.
        session: String,
        /// Its secret: a resume must present it, so keep it as private as
        /// the session.
        secret: String,
    },
    /// The server does not speak the client's version of this wire, and
    /// closes the connection: another server may, now or after a deploy.
    Outdated {
        /// The version it speaks ([`LIVE_PROTOCOL`]).
        protocol: u32,
    },
    /// The person may not be shown this, or not any more, and the server
    /// closes the connection (2026-12): the client shows nothing of it from
    /// here on, and does not ask again by itself.
    Denied {
        /// What a request for the page is answered now: `401` for nobody
        /// signed in, `403` for somebody else.
        status: u16,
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
        /// The events a person hears nothing of otherwise
        /// ([`ServerFrame::Acknowledged`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refused: Vec<u64>,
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
        /// The events a person hears nothing of otherwise
        /// ([`ServerFrame::Acknowledged`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refused: Vec<u64>,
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
        /// The numbers of the events that were taken and given to no
        /// component, because they could not be read, or name a node that is
        /// not in the tree the session shows; only of what a person did. A
        /// client may have heard of one before.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refused: Vec<u64>,
    },
    /// The nodes whose laid-out size a component reads (container-relative
    /// decisions), by wire key, sent when they change: the client reports
    /// their sizes in [`ClientFrame::Host`].
    Watch {
        /// The watched nodes' wire keys.
        keys: Vec<String>,
    },
    /// Where a node that draws its own text draws the text being typed
    /// ([`rustnative_core::InputRequest::SetCaretArea`]), sent when it
    /// changes: the browser's input method shows its candidates there.
    Caret {
        /// The node's wire key.
        target: String,
        /// The caret in the node's own coordinates: left, top, width,
        /// height.
        area: (i32, i32, i32, i32),
    },
    /// A component asks for the keyboard at a node of its own
    /// ([`rustnative_core::InputRequest::Focus`]), after the frame that shows
    /// the node: the client moves it there if it is where it was and no word is
    /// being composed. A client of an earlier build passes over it.
    Focus {
        /// The node's wire key.
        target: String,
        /// The node that had the keyboard as the component asked; `null`: no
        /// node had it, or it has gone since.
        from: Option<String>,
    },
    /// The key combinations the session's enabled commands answer, sent
    /// when they change: the browser keeps them from its own defaults and
    /// sends them as [`WireEvent::KeyDown`].
    Shortcuts {
        /// Each shortcut's key and modifiers.
        keys: Vec<(rustnative_core::KeyCode, rustnative_core::KeyModifiers)>,
        /// Those of them that a dialog gives a command: once for each press,
        /// and Enter not where a control in the dialog answers it
        /// (`ComponentTree::given_shortcuts`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        given: Vec<(rustnative_core::KeyCode, rustnative_core::KeyModifiers)>,
    },
    /// This instance is going away: reconnect to `to` after a pause.
    Drain {
        /// Where to reconnect (empty: the same address). A client whose
        /// address names a part of a page (`_rn_live` in its query) keeps the
        /// page's path and query, and goes to the server of this one.
        to: String,
        /// How long to wait first.
        after_ms: u64,
        /// The sealed state to resume with (none: start fresh).
        sealed: Option<String>,
        /// The last event the state reflects.
        acknowledged: u64,
        /// The events a person hears nothing of otherwise
        /// ([`ServerFrame::Acknowledged`]): the instance the client goes to
        /// knows of none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refused: Vec<u64>,
    },
}

impl std::fmt::Debug for ServerFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Welcome { protocol, session, secret: _ } => f
                .debug_struct("Welcome")
                .field("protocol", protocol)
                .field("session", session)
                .field("secret", &Hidden)
                .finish(),
            Self::Outdated { protocol } => {
                f.debug_struct("Outdated").field("protocol", protocol).finish()
            }
            Self::Denied { status } => f.debug_struct("Denied").field("status", status).finish(),
            Self::Tree { tree, acknowledged, snapshot, sealed, refused } => f
                .debug_struct("Tree")
                .field("tree", tree)
                .field("acknowledged", acknowledged)
                .field("snapshot", snapshot)
                .field("sealed", &sealed.as_ref().map(|_| Hidden))
                .field("refused", refused)
                .finish(),
            Self::Dom { element, rules, acknowledged, snapshot, sealed, refused } => f
                .debug_struct("Dom")
                .field("element", element)
                .field("rules", rules)
                .field("acknowledged", acknowledged)
                .field("snapshot", snapshot)
                .field("sealed", &sealed.as_ref().map(|_| Hidden))
                .field("refused", refused)
                .finish(),
            Self::Acknowledged { acknowledged, snapshot, sealed, refused } => f
                .debug_struct("Acknowledged")
                .field("acknowledged", acknowledged)
                .field("snapshot", snapshot)
                .field("sealed", &sealed.as_ref().map(|_| Hidden))
                .field("refused", refused)
                .finish(),
            Self::Watch { keys } => f.debug_struct("Watch").field("keys", keys).finish(),
            Self::Caret { target, area } => {
                f.debug_struct("Caret").field("target", target).field("area", area).finish()
            }
            Self::Focus { target, from } => {
                f.debug_struct("Focus").field("target", target).field("from", from).finish()
            }
            Self::Shortcuts { keys, given } => {
                f.debug_struct("Shortcuts").field("keys", keys).field("given", given).finish()
            }
            Self::Drain { to, after_ms, sealed, acknowledged, refused } => f
                .debug_struct("Drain")
                .field("to", to)
                .field("after_ms", after_ms)
                .field("sealed", &sealed.as_ref().map(|_| Hidden))
                .field("acknowledged", acknowledged)
                .field("refused", refused)
                .finish(),
        }
    }
}

/// A server-interactive application: how to build the root component,
/// from a state snapshot when one is given (see
/// [`rustnative_core::Component::inspect`], which produces it).
///
/// Its components ask their services who is there, by the type a page's
/// handler takes: `context.services().extension::<Principal<User>>()`, and by
/// `extension::<RequestInfo>()` for which page (its path, query and
/// parameters). Both stay as they are for as long as the session lives.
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
    /// WebSocket upgrade), to whom `guard` lets in, as it would to a page
    /// there. For a live part of a page, [`LiveRoute::live`] on the page's own
    /// route is the better way: there is one rule then, and not two.
    ///
    /// ```no_run
    /// # use rustnative_core::Component;
    /// # use rustnative_server::ServerApp;
    /// # use rustnative_sync::live::{LiveApp, LiveServer};
    /// # fn app<A: LiveApp>(clock: std::sync::Arc<LiveServer<A>>, notes: std::sync::Arc<LiveServer<A>>) {
    /// let app = ServerApp::new();
    /// // Anyone, and no component asks who.
    /// let app = clock.mount::<()>(app, "/live/clock", |route| route.public());
    /// // Whoever is signed in, a `String` here.
    /// let app = notes.mount::<String>(app, "/live/notes", |route| route.signed_in::<String>());
    /// # }
    /// ```
    ///
    /// `P` is how the application models people (`auth::Principal<P>`), and
    /// `()` where a component asks for nobody. Who is let in, for how long and
    /// what of a session is whose: `docs/sync.md`, "Who is served".
    ///
    /// A connection from a page of another origin is refused: a WebSocket
    /// carries the person's cookies, and only the application's own pages may
    /// use them.
    ///
    /// An image a session shows, drawn on a canvas or a node of its own, is
    /// served by `app` as a page's images are, from the same store
    /// (`ServerApp::image_bytes`), and a frame only names it: a browser
    /// fetches it once, whichever frame or session shows it, and one
    /// that is shown stays there. Whoever is told its address can fetch it,
    /// signed in or not, for as long as the store has it; nobody finds it,
    /// even who can draw the same image, since a secret of the application's
    /// is in its name. No shared cache keeps it.
    ///
    /// The secret comes from `ServerApp::owner_key`, or is made when the
    /// service starts. Instances that serve one page's requests between them
    /// need that key, the same on each, to name an image alike.
    ///
    /// Migration (2026-12): `P` and `guard` are new. Whoever opened the socket
    /// was served, also where the page asked for a person: say what the page
    /// says, or `|route| route.public()`.
    #[must_use]
    pub fn mount<P: Clone + Serialize + Send + Sync + 'static>(
        self: &Arc<Self>,
        app: rustnative_server::ServerApp,
        path: &str,
        guard: impl FnOnce(
            rustnative_server::MethodRouter,
        ) -> rustnative_server::MethodRouter<rustnative_server::Guarded>,
    ) -> rustnative_server::ServerApp {
        app.route(path, guard(rustnative_server::MethodRouter::default()).live::<P>("", self))
    }

    /// Asks `admission` who is there now, and adds that to `services`.
    fn admitted<P: Clone + Serialize + Send + Sync + 'static>(
        admission: &rustnative_server::upgrade::Admission,
        services: Services,
    ) -> Result<Allowed, rustnative_server::ServerError> {
        use rustnative_server::ServerError;
        use rustnative_server::auth::Principal;

        let context = admission.check()?;
        let person = context.value::<Principal<P>>().cloned();
        if person.is_none() && !admission.is_public() {
            return Err(ServerError::internal(
                "a live part's guard lets in somebody who is no `P` of its `live::<P>` or `mount::<P>`",
            ));
        }
        let named = person.as_ref().map(|Principal(person)| serde_json::to_value(person));
        let named = named
            .transpose()
            .map_err(|error| ServerError::internal(format!("a person of a live part: {error}")))?;
        let mut services = admission.describe(&context, services);
        if let Some(person) = person {
            services = services.with_extension(Arc::new(person));
        }
        // The person as middleware left them, in any order, and as they were
        // signed in, to the letter: a list in another order may mean another.
        let named = named.map(|named| {
            let signed = rustnative_server::upgrade::signed_in_as(&context);
            [Some(in_order(&named)), signed]
        });
        // JSON has no line breaks of its own ([`bound`]).
        let who = serde_json::json!([admission.page(), named]).to_string();
        let session = rustnative_server::upgrade::session_family(&context);
        Ok(Allowed { who, page: context.route().to_owned(), services, session })
    }

    /// The visitor who comes by `admission`, if they are let in.
    fn guest<P: Clone + Serialize + Send + Sync + 'static>(
        &self,
        admission: rustnative_server::upgrade::Admission,
    ) -> Result<Guest, rustnative_server::ServerError> {
        // First: a session that ends while it is being asked has ended.
        let mut ends = admission.ends();
        let at = Instant::now();
        let Allowed { who, page, services, session } =
            Self::admitted::<P>(&admission, self.own_services())?;
        let work = admission.work();
        let page = Page { name: page, work: Box::new(move || Box::new(work())) };
        let first = session.clone();
        let mut next: Option<Ended> = Some(Box::pin(async move { ends.of(&first).await }));
        let (asked, runtime) = (admission.clone(), tokio::runtime::Handle::current());
        let check: Check = Box::new(move || {
            // As the middleware has it for any other request.
            let _entered = runtime.enter();
            match Self::admitted::<P>(&asked, Services::default()) {
                Ok(allowed) => Ok(allowed.who),
                // Nobody knows just now, or it was asked too often.
                Err(error)
                    if error.status().is_server_error()
                        || error.status() == http::StatusCode::TOO_MANY_REQUESTS =>
                {
                    Err(Over::Unasked)
                }
                Err(_) => Err(Over::Withdrawn),
            }
        });
        Ok(Guest {
            visit: Visit { who, page: Arc::new(page), check, at, every: self.check_every() },
            services,
            ended: Box::new(move || {
                next.take().unwrap_or_else(|| {
                    let (mut ends, session) = (admission.ends(), session.clone());
                    Box::pin(async move { ends.of(&session).await })
                })
            }),
        })
    }
}

/// A live part of a page, served to whoever gets the page.
///
/// Sealed: a guarded route has it, and the guard is what says who is let in.
#[cfg(feature = "server")]
pub trait LiveRoute: sealed::Sealed + Sized {
    /// Serves `server`'s sessions to the live part `name` of the pages of this
    /// route (`rustnative_web::live::LiveProps::here`), at the page's own
    /// address: the application's middleware and the route's own guard say who
    /// is let in, so the live part needs no rule of its own and cannot have
    /// another.
    ///
    /// ```no_run
    /// # use rustnative_server::auth::Policy;
    /// # use rustnative_server::{RequestContext, ServerApp, ServerError, get};
    /// # use rustnative_sync::live::{LiveApp, LiveRoute, LiveServer};
    /// # async fn page() -> &'static str { "" }
    /// # struct Payroll;
    /// # impl Policy<String> for Payroll {
    /// #     const NAME: &'static str = "payroll";
    /// #     fn allows(_: &String, _: &RequestContext) -> Result<bool, ServerError> { Ok(true) }
    /// # }
    /// # fn app<A: LiveApp>(salaries: std::sync::Arc<LiveServer<A>>) {
    /// let app = ServerApp::new().route(
    ///     "/salaries/:team",
    ///     get(page).authorized::<String, Payroll>().live::<String>("table", &salaries),
    /// );
    /// # }
    /// ```
    ///
    /// `P` is as for [`LiveServer::mount`], which also says how images are
    /// served.
    #[must_use]
    fn live<P: Clone + Serialize + Send + Sync + 'static>(
        self,
        name: &str,
        server: &Arc<LiveServer<impl LiveApp>>,
    ) -> Self;
}

#[cfg(feature = "server")]
mod sealed {
    pub trait Sealed {}
    impl Sealed for rustnative_server::MethodRouter<rustnative_server::Guarded> {}
}

#[cfg(feature = "server")]
impl LiveRoute for rustnative_server::MethodRouter<rustnative_server::Guarded> {
    fn live<P: Clone + Serialize + Send + Sync + 'static>(
        self,
        name: &str,
        server: &Arc<LiveServer<impl LiveApp>>,
    ) -> Self {
        self.upgrade(name, answering::<P, _>(Arc::clone(server)))
    }
}

/// What answers a WebSocket handshake for a session of `server`.
#[cfg(feature = "server")]
fn answering<P: Clone + Serialize + Send + Sync + 'static, A: LiveApp>(
    server: Arc<LiveServer<A>>,
) -> rustnative_server::upgrade::GuardedUpgrade {
    use rustnative_server::ServerError;
    use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

    Arc::new(move |mut request, admission| {
        let headers = request.headers();
        if !same_origin(headers) {
            return Err(ServerError::forbidden());
        }
        let is_websocket = headers
            .get("upgrade")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|upgrade| upgrade.eq_ignore_ascii_case("websocket"));
        let key = headers.get("sec-websocket-key").filter(|_| is_websocket);
        let Some(key) = key else { return Err(ServerError::bad_request("No WebSocket")) };
        let accept = derive_accept_key(key.as_bytes());
        // A page's script is not told why a handshake was refused, only that
        // it was. So a browser, and only it (the one client with an `Origin`),
        // gets a connection that says so and ends.
        let told = headers.contains_key("origin");
        let client = admission.client();
        let guest = match server.guest::<P>(admission) {
            Ok(guest) => Ok(guest),
            Err(error) if told && rustnative_server::upgrade::is_denial(&error) => {
                Err(error.status().as_u16())
            }
            Err(error) => return Err(error),
        };
        let images = request.extensions_mut().remove::<LiveImages>();
        let upgrading = hyper::upgrade::on(&mut request);
        let server = Arc::clone(&server);
        let slot = server.admit(client);
        tokio::spawn(catch_async(async move {
            if let Ok(upgraded) = upgrading.await {
                // The application's listener has the deadline of its writes
                // already.
                let socket = websocket(hyper_util::rt::TokioIo::new(upgraded)).await;
                match guest {
                    Ok(guest) => {
                        server.converse(socket, client, images, slot, Some(guest)).await;
                    }
                    Err(status) => turn_away(socket, slot, status).await,
                }
            }
        }));
        let mut response = http::Response::new(rustnative_server::Body::from(bytes::Bytes::new()));
        *response.status_mut() = http::StatusCode::SWITCHING_PROTOCOLS;
        let headers = response.headers_mut();
        headers.insert(http::header::CONNECTION, http::HeaderValue::from_static("upgrade"));
        headers.insert(http::header::UPGRADE, http::HeaderValue::from_static("websocket"));
        if let Ok(value) = http::HeaderValue::from_str(&accept) {
            headers.insert(http::header::SEC_WEBSOCKET_ACCEPT, value);
        }
        Ok(response)
    })
}

fn said(frame: &ServerFrame) -> Message {
    Message::Text(serde_json::to_string(frame).unwrap_or_default())
}

/// Ends a connection from this side, after `last`: says that it closes, and
/// lets the socket go once the client has closed too, or after
/// [`HELLO_TIMEOUT`].
///
/// A connection that is let go with something of the client's unread, or before
/// that comes, takes the last words of this side with it: the system resets it,
/// and the client's may throw away what it had not read yet. What comes
/// meanwhile is not looked at, so it is not acknowledged, and the client sends
/// it again where it goes on.
async fn part<S>(
    mut sink: SplitSink<WebSocketStream<S>, Message>,
    mut stream: SplitStream<WebSocketStream<S>>,
    last: Option<Message>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Some(last) = last
        && sink.send(last).await.is_err()
    {
        return;
    }
    let gone = async {
        if sink.send(Message::Close(None)).await.is_ok() {
            while stream.next().await.is_some() {}
        }
    };
    drop(tokio::time::timeout(HELLO_TIMEOUT, gone).await);
}

/// Closes `socket`, for which there is no place, and waits for nobody: no
/// ceiling counts it.
async fn no_place<S>(mut socket: WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
    )]
    let _ = socket.send(Message::Close(None)).await;
}

/// Tells the browser at `socket` that it is not let in, and nothing else:
/// what it says is not looked at.
#[cfg(feature = "server")]
async fn turn_away<S>(socket: WebSocketStream<S>, slot: Option<ConnectionSlot>, status: u16)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(_slot) = slot else { return no_place(socket).await };
    let (sink, stream) = socket.split();
    part(sink, stream, Some(said(&ServerFrame::Denied { status }))).await;
}

/// Who is there, as the page's own check has just said.
#[cfg(feature = "server")]
struct Allowed {
    /// The page and the person.
    who: String,
    /// Its route's pattern.
    page: String,
    /// What the session's components are told of both.
    services: Services,
    /// The family of the person's session, empty without one.
    session: String,
}

/// `value` as JSON that is the same whatever order its lists and maps are in: a
/// person is read anew for each check, and a `HashSet` of rights has another
/// order each time.
#[cfg(feature = "server")]
fn in_order(value: &Value) -> String {
    let joined = |mut parts: Vec<String>| {
        parts.sort_unstable();
        parts.join(",")
    };
    match value {
        Value::Array(items) => format!("[{}]", joined(items.iter().map(in_order).collect())),
        Value::Object(fields) => {
            let field = |(name, value): (&String, &Value)| {
                format!("{}:{}", Value::from(name.as_str()), in_order(value))
            };
            format!("{{{}}}", joined(fields.iter().map(field).collect()))
        }
        _ => value.to_string(),
    }
}

/// Asks the page's check now: who is there ([`Visit::who`]), or why nobody is
/// let in.
type Check = Box<dyn Fn() -> Result<String, Over> + Send>;

/// Why a visit is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over {
    /// They may not be here, or it is somebody else.
    Withdrawn,
    /// It could not be found out: a store is down, say.
    #[cfg(feature = "server")]
    Unasked,
}

/// Resolves when the person's session ends on this instance.
type Ended = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

/// A connection's visitor, let in by an application's check.
struct Guest {
    visit: Visit,
    services: Services,
    /// The next end of their session.
    ended: Box<dyn FnMut() -> Ended + Send>,
}

/// The page of an application that a session is of.
struct Page {
    /// Its route's pattern: an address may say what is nobody else's business.
    name: String,
    /// Has the application wait for the session, when it shuts down, until
    /// what this returns is dropped.
    work: Box<dyn Fn() -> Box<dyn Send + Sync> + Send + Sync>,
}

/// What a session asks of its connection for as long as it is attached:
/// whether its person would still get the page.
struct Visit {
    /// The page and the person the session is of.
    who: String,
    page: Arc<Page>,
    check: Check,
    /// When it was asked last.
    at: Instant,
    every: Duration,
}

impl Visit {
    /// Why they may not be here any more, if so: asked again where the last
    /// answer is older than `age`.
    ///
    /// Then the connection ends and nothing says why: it is asked of what the
    /// connection came with, and the client may have something newer by now (a
    /// session renewed, or somebody else's). It comes back with that, and is
    /// let in or told ([`ServerFrame::Denied`]) then.
    fn over(&mut self, age: Duration) -> Option<Over> {
        if self.at.elapsed() < age {
            return None;
        }
        self.at = Instant::now();
        match (self.check)() {
            Ok(who) => (who != self.who).then_some(Over::Withdrawn),
            Err(over) => Some(over),
        }
    }

    /// How old the answer may be on which `command` is done.
    fn age_for(&self, command: &Command) -> Duration {
        match command {
            // Where the focus went is something they did too.
            Command::Event(..) | Command::Host(..) => self.every.min(EVENT_CHECK),
            Command::Check => Duration::ZERO,
            _ => self.every,
        }
    }
}

/// The longest wait between two questions, as good as none.
const LONGEST_CHECK: Duration = Duration::from_hours(24);

/// How old the answer may be on which something a person did is handled.
const EVENT_CHECK: Duration = Duration::from_secs(1);

/// How often it is asked whether who is there may still be, unless told
/// otherwise ([`LiveServer::set_check_every`]).
pub const DEFAULT_CHECK_EVERY: Duration = Duration::from_secs(10);

/// What a session is resumed by: the secret its client was sent, for the page
/// and the person it is of. Neither the address nor the name has a line break,
/// so no other pair of them reads the same.
fn bound(secret: &str, who: &str) -> Secret<String> {
    Secret::new(if who.is_empty() { secret.to_owned() } else { format!("{secret}\n{who}") })
}

/// [`bound`] for the secret a client says it was sent. None the server sends
/// has a line break ([`token`]), and one that has is not taken for one.
fn claimed(secret: Option<Secret<String>>, who: &str) -> Option<Secret<String>> {
    let secret = secret.filter(|secret| !secret.expose().contains('\n'))?;
    Some(bound(secret.expose(), who))
}

/// The secret in [`bound`]: all of it that goes to the client, which is told
/// nothing of who the server takes it for.
fn unbound(bound: &Secret<String>) -> Secret<String> {
    Secret::new(bound.expose().split('\n').next().unwrap_or_default().to_owned())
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

/// How many connections one client address has at once unless told otherwise
/// ([`LiveServer::set_max_connections_per_client`]): one for each session it
/// may hold, and as many again that it left and that the server has not
/// missed yet.
pub const DEFAULT_MAX_CONNECTIONS_PER_CLIENT: usize = 2 * DEFAULT_MAX_SESSIONS_PER_CLIENT;

/// The most frames a live client may send in a second: more closes the
/// connection. Typing and a resizing window stay well under it.
pub const MAX_CLIENT_FRAMES_PER_SECOND: u32 = 200;

/// The longest wire key, element key, or action name an event may carry,
/// in bytes; an event with a longer one is dropped.
pub const MAX_WIRE_KEY: usize = 1024;

/// How long a connection has to finish its WebSocket handshake and send
/// its hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a client may say nothing before it is asked whether it is there,
/// with a ping, which a browser and [`LiveClient`] answer by themselves.
const PING_AFTER: Duration = Duration::from_secs(20);

/// How long it has to say anything then. A phone without network never does,
/// and nothing else tells: its connection would stay open for good (`L9-F4`).
const ANSWER_WITHIN: Duration = Duration::from_secs(40);

/// The bytes sent before a ping that its answer is waited for longer for. The
/// system takes a write long before the client has it, and the ping comes
/// behind: a client on a slow line answers late, and is not gone. Bounded, as
/// one that is gone keeps its place for as long.
const MOST_UNREAD: u64 = 1 << 20;

/// How long an answer to a ping may take behind `unread` bytes, at the
/// slowest a client may read.
fn answer_within(unread: u64) -> Duration {
    ANSWER_WITHIN + Duration::from_secs(unread.min(MOST_UNREAD) / MIN_SEND_RATE)
}

/// What may wait for a connection that is writing: one batch of frames, and
/// the last word of a drain. While a batch waits its session makes no other:
/// the next one has what the session shows by then (`L9-F4`).
const BATCHES: usize = 2;

/// The bytes of a client's messages that may wait for its session: past them
/// the connection is not read, so a session slower than its client holds that
/// one up and nothing grows (`L9-F4`).
const MAX_WAITING: usize = 4 * MAX_CLIENT_MESSAGE;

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

/// The server's end of the WebSocket on `io`, which has been upgraded to one.
async fn websocket<S>(io: S) -> WebSocketStream<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    WebSocketStream::from_raw_socket(io, Role::Server, Some(websocket_config())).await
}

/// Whether a WebSocket handshake may go on: a browser's (one that sends
/// `Origin`) only from a page of the origin it connects to, since the
/// socket carries the person's cookies; a client that is not a browser
/// sends no `Origin`. Both of a server's paths ask this — its own listener
/// and an application's it is mounted on.
///
/// The server speaks no TLS itself, so the request has to say whether the
/// person's browser spoke it ([`over_https`]). Where it does, a page over
/// `http` is another origin: anybody on the way can answer for one.
fn same_origin(headers: &tokio_tungstenite::tungstenite::http::HeaderMap) -> bool {
    static SAID: std::sync::Once = std::sync::Once::new();
    let Some(origin) = headers.get("origin") else { return true };
    let origin = origin.to_str().ok().and_then(|origin| origin.split_once("://"));
    let Some((scheme, from)) = origin else { return false };
    let usual = match scheme {
        "https" => ":443",
        "http" => ":80",
        _ => return false,
    };
    let host = headers.get("host").and_then(|value| value.to_str().ok()).unwrap_or_default();
    let named = |authority: &str| authority.strip_suffix(usual).unwrap_or(authority).to_owned();
    if !named(from).eq_ignore_ascii_case(&named(host)) {
        return false;
    }
    let same = scheme == "https" || !over_https(headers, host);
    if !same {
        SAID.call_once(|| {
            rustnative_core::log::error(
                "a page over http asked for a live session of this site, which is served over \
                 https, and was refused, as every other one will be: send people from http to \
                 https (docs/sync.md, \"Who is served\")",
            );
        });
    }
    same
}

/// Whether the browser that sent `headers` to `host` did so over TLS: the proxy
/// in front, which ended it, says so in `X-Forwarded-Proto` (`https`, or `wss`,
/// as some name it for a WebSocket); or there is a cookie that a browser sends
/// in no other way, by its name. It does send one to the machine itself, which
/// it counts as safe.
///
/// Both are believed from anybody, for nothing is gained by making them up:
/// `https` only refuses more. Nor by a false `http` before the proxy's own
/// word, which is taken as if nothing had been said: the page this keeps out
/// cannot set a header of its handshake, and a client that can is no browser,
/// and may as well send no `Origin`. So nothing may ever ask this in order to
/// allow something: it is there to refuse.
fn over_https(headers: &tokio_tungstenite::tungstenite::http::HeaderMap, host: &str) -> bool {
    let said = headers.get("x-forwarded-proto").and_then(|value| value.to_str().ok());
    // The first is the proxy the browser spoke to.
    let said = said.and_then(|said| said.split(',').next());
    let tls = |said: &str| said.eq_ignore_ascii_case("https") || said.eq_ignore_ascii_case("wss");
    if said.is_some_and(|said| tls(said.trim())) {
        return true;
    }
    let secure = headers.get_all("cookie").iter().any(|cookies| {
        cookies.as_bytes().split(|byte| *byte == b';').any(|cookie| {
            let name = cookie.trim_ascii_start();
            name.starts_with(b"__Host-") || name.starts_with(b"__Secure-")
        })
    });
    secure && !is_this_machine(host)
}

/// Whether `host`, with a port or without, is the machine of the browser itself.
fn is_this_machine(host: &str) -> bool {
    let name = match host.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((address, _)) => address,
        None => host.split(':').next().unwrap_or_default(),
    };
    let name = name.to_ascii_lowercase();
    name == "localhost"
        || name.ends_with(".localhost")
        || name.parse::<IpAddr>().is_ok_and(|address| address.is_loopback())
}

/// How many connections a server has, or sessions whose clients have left
/// ([`Leaving`]): in all, and of each address ([`client_bucket`]) it knows.
#[derive(Default)]
struct Connections {
    all: usize,
    of: HashMap<IpAddr, usize>,
}

/// Holds one of a server's places for a connection, and gives it back.
struct ConnectionSlot {
    connections: Arc<Mutex<Connections>>,
    client: Option<IpAddr>,
}

impl Connections {
    fn of(&self, client: IpAddr) -> usize {
        self.of.get(&client).copied().unwrap_or(0)
    }

    fn add(&mut self, client: Option<IpAddr>) {
        self.all += 1;
        if let Some(client) = client {
            *self.of.entry(client).or_default() += 1;
        }
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        let mut connections = self.connections.lock().unwrap_or_else(PoisonError::into_inner);
        connections.all -= 1;
        if let Some(client) = self.client {
            let own = connections.of.get(&client).map_or(0, |own| own - 1);
            if own == 0 {
                connections.of.remove(&client);
            } else {
                connections.of.insert(client, own);
            }
        }
    }
}

/// How a browser client's trees are encoded: the view, what the page calls
/// the components in it, the options the browser sent in its hello, and where
/// the images it is shown are served from, to an object with `element` and
/// `rules`.
///
/// Migration (2026-12): the names are new. Key every element by them
/// (`ComponentNames::key_of`): the session finds an event's target so.
///
/// Migration (2026-12): the images are new. There are some for a connection
/// to an application the server is mounted on (`LiveServer::mount`): name
/// each by its address there, as `rustnative_web::live::encode` does, instead
/// of putting it in the frame.
pub type BrowserEncoding =
    Arc<dyn Fn(&Node, &ComponentNames, &Value, Option<&mut LiveImages>) -> Value + Send + Sync>;

#[cfg(feature = "server")]
pub use rustnative_server::LiveImages;

/// Without the `server` feature there is no application to serve images, so
/// a frame carries them.
///
/// With the feature it is another type, which has values. So no other crate
/// may take it for empty: that would stop compiling once anything in the build
/// turns the feature on.
#[cfg(not(feature = "server"))]
#[derive(Debug)]
#[non_exhaustive]
pub enum LiveImages {}

/// How the browser on one connection gets the tree.
struct Browser {
    encoding: BrowserEncoding,
    options: Value,
    images: Option<LiveImages>,
}

impl Browser {
    /// The elements of `view`, whose components go by `names`, and the rules
    /// they need.
    fn shown(&mut self, view: &Node, names: &ComponentNames) -> (Value, Value) {
        let Self { encoding, options, images } = self;
        let mut encoded = encoding(view, names, options, images.as_mut());
        let mut part = |name| encoded.get_mut(name).map(Value::take).unwrap_or_default();
        (part("element"), part("rules"))
    }
}

/// A client's message as it waits for its session: its part of
/// [`MAX_WAITING`], given back once it is dealt with.
type Weight = Option<OwnedSemaphorePermit>;

/// Where a session's frames go, a batch for each change ([`BATCHES`]).
type Outbound = async_mpsc::Sender<Vec<ServerFrame>>;

enum Command {
    /// An event and its number; where it could not be read, whether a person
    /// did it.
    Event(Result<WireEvent, bool>, u64, Weight),
    Host(HostFacts, Weight),
    /// A connection attaches, numbered so a later detach can tell whether
    /// it is still the one attached.
    Attach(u64, Outbound, Option<Box<Browser>>, Option<Visit>),
    /// The numbered connection went away (`None`: whichever is attached).
    Detach(Option<u64>),
    /// Asks whether who is there may still be.
    Check,
    Snapshot(oneshot::Sender<Option<Value>>),
    Drain(String, u64, Leaving),
    /// The client has left, and will not come back.
    Finish(Leaving),
    /// A task or a timer has something for the tree.
    Wake,
    /// The connection has taken a batch: there is room for the next.
    Room,
    Stop,
}

/// Where a session's thread is told something. The thread ends once none is
/// left who could.
type Commands = Arc<mpsc::Sender<Command>>;

/// A session on its way out: no client comes to it any more, and what a person
/// began in it is done first ([`ComponentTree::has_tracked_work`]), for as long
/// as the session of a lost connection would wait.
struct Leaving {
    /// Its own: its tasks wake it by this, and nobody else may have it any
    /// more.
    _commands: Commands,
    /// Until when (none: for as long as it takes), and how long that was.
    until: Option<Instant>,
    grace: Duration,
    /// The page it is of, as the log names it.
    page: String,
    counts: Arc<Counts>,
}

/// A session on its way out counts against the limits until this is dropped,
/// and the application it is mounted on waits for it when it shuts down. A
/// drained one has it for its thread ([`Leaving`]) and for its connection
/// ([`Line`]), until both have ended.
struct Counts {
    _place: ConnectionSlot,
    _work: Option<Box<dyn Send + Sync>>,
}

/// A connection, as its session has it.
#[derive(Default)]
struct Line {
    /// Cuts it off.
    cut: Notify,
    /// Its session was drained, and it is waited for until its client has heard
    /// that. The connection drops this once it has let its socket go.
    counts: Mutex<Option<Arc<Counts>>>,
}

impl Leaving {
    #[cfg(test)]
    fn of(commands: &Commands, until: Option<Instant>) -> Self {
        let connections = Arc::new(Mutex::new(Connections { all: 1, of: HashMap::new() }));
        Self {
            _commands: Arc::clone(commands),
            until,
            grace: Duration::ZERO,
            page: "/test".to_owned(),
            counts: Arc::new(Counts {
                _place: ConnectionSlot { connections, client: None },
                _work: None,
            }),
        }
    }

    /// Has `tree`, which the client has left, do what a person began in it,
    /// and no more: whether there is something to do.
    fn has_work(tree: &mut ComponentTree, sealing: &mut Option<Sealing>) -> bool {
        // What is of use only to who sees it pauses: a stream that is shown.
        tree.set_backgrounded(true);
        // And what it asks of a host is asked of nobody.
        tree.take_input_requests();
        tree.forget_host_requests();
        let more = tree.has_tracked_work();
        // Nothing is done here after the last event, so nobody has to wait for
        // this until the rest is done.
        if let Some(sealing) = sealing.take_if(|_| more) {
            sealing.ended();
        }
        more
    }

    /// The time is over, and something was not done.
    fn too_late(&self) {
        let what = format!(
            "rustnative-sync: a live session of {} was dropped in the middle of what a person had \
             begun there",
            self.page
        );
        let why = format!(
            "it went on for {:?} after they had left, as long as a session waits for anybody. Work \
             that must be done whatever happens belongs in a durable run (docs/sync.md, \"What was \
             begun when somebody leaves\")",
            self.grace
        );
        Seldom::say(&NOT_DONE, &what, &why);
    }
}

/// What a session's thread is told, and how its own tasks tell it that they
/// are done. They come by the same queue as the client: whatever comes while
/// the thread is at something is there when it asks for the next, and the
/// client's events wait behind one pump at most, however busy the tasks are.
struct Inbox {
    commands: mpsc::Receiver<Command>,
    /// Weak: tasks that wait keep no session.
    own: std::sync::Weak<mpsc::Sender<Command>>,
    /// A [`Command::Wake`] is in the queue, and one is enough.
    woken: Arc<AtomicBool>,
}

impl Inbox {
    fn new() -> (Commands, Self) {
        let (sender, commands) = mpsc::channel();
        let sender = Arc::new(sender);
        let own = Arc::downgrade(&sender);
        (sender, Self { commands, own, woken: Arc::default() })
    }

    /// Has `scheduler` wake the thread that reads this.
    fn wakes_for(&self, scheduler: &Scheduler) {
        let (own, woken) = (self.own.clone(), Arc::clone(&self.woken));
        let wake = move || {
            woken.swap(true, Ordering::SeqCst)
                || own.upgrade().is_some_and(|own| own.send(Command::Wake).is_ok())
        };
        let resume = wake.clone();
        scheduler.set_host(HostWake::new(
            move || {
                wake();
            },
            move || if resume() { Resumed::Queued } else { Resumed::Refused },
        ));
    }

    /// The next command; none once nobody is left to give one, or the time of
    /// one that is `leaving` is over.
    fn next(&self, leaving: Option<&Leaving>) -> Option<Command> {
        let command = match leaving.and_then(|leaving| Some((leaving, leaving.until?))) {
            None => self.commands.recv().ok()?,
            Some((leaving, until)) => {
                // Also where there is always a command: tasks can wake each
                // other without end.
                let left = until.checked_duration_since(Instant::now());
                let next = left.and_then(|left| self.commands.recv_timeout(left).ok());
                if next.is_none() {
                    leaving.too_late();
                }
                next?
            }
        };
        if matches!(command, Command::Wake) {
            // Before the pump: what is done from here on wakes it again.
            self.woken.store(false, Ordering::SeqCst);
        }
        Some(command)
    }
}

/// A connection of `server` at its session, which it leaves however it ends:
/// also when whoever serves it gives it up in the middle ([`LiveServer::accept`]
/// under a time limit).
struct Attached<'a, A: LiveApp> {
    server: &'a LiveServer<A>,
    id: String,
    attachment: u64,
    commands: Commands,
    /// The client will not come back.
    over: bool,
}

impl<A: LiveApp> Drop for Attached<'_, A> {
    fn drop(&mut self) {
        self.server.leave(&self.id, self.attachment, &self.commands, self.over);
    }
}

/// The task that lets the detached sessions of a server go in time. However it
/// ends, also with its runtime in the middle, the next detached one starts
/// another.
struct Reaping<A: LiveApp>(Weak<LiveServer<A>>);

impl<A: LiveApp> Drop for Reaping<A> {
    fn drop(&mut self) {
        if let Some(server) = self.0.upgrade() {
            server.reaping.store(false, Ordering::SeqCst);
        }
    }
}

struct SessionHandle {
    commands: Commands,
    /// By tokio's clock, which [`LiveServer::reap_in_time`] sleeps by.
    detached_at: Option<tokio::time::Instant>,
    /// The secret its creator was sent, and who that was ([`bound`]); a
    /// resume must present the one, and be the other.
    secret: Secret<String>,
    /// The client address that created it, for the per-client ceiling.
    client: Option<IpAddr>,
    /// When the seal it was resumed from expires, in seconds since the Unix
    /// epoch (0: it was not).
    expires: u64,
    /// The connection attached last.
    attachment: u64,
    line: Arc<Line>,
    /// The page that one came from; none on a listener of the server's own.
    page: Option<Arc<Page>>,
    /// The room for its clients' messages ([`MAX_WAITING`]), across every
    /// connection attached to it.
    room: Arc<Semaphore>,
    /// The version of the last state its thread sealed.
    issued: Arc<AtomicU64>,
    /// The version of the seal that followed its last event: the oldest one
    /// with all of them in it.
    settled: Arc<AtomicU64>,
    /// Its frames this second, across every connection attached to it, so
    /// a reconnect does not reset the rate.
    frames: FrameWindow,
}

/// A connection that is to attach to a session: its number, the connection,
/// where the frames for it go, how its browser gets the tree, and who it is.
struct Arrival {
    attachment: u64,
    line: Arc<Line>,
    outbound: Outbound,
    browser: Option<Box<Browser>>,
    visit: Option<Visit>,
    /// Where the session's component goes on, for a tree that is made now.
    place: Box<WirePlace>,
}

impl Arrival {
    /// The page and the person ([`Visit::who`]), empty where nobody was asked.
    fn who(&self) -> &str {
        self.visit.as_ref().map_or("", |visit| &visit.who)
    }
}

/// The session a connection attached to.
struct Joined {
    id: String,
    secret: Secret<String>,
    commands: Commands,
    frames: FrameWindow,
    room: Arc<Semaphore>,
    /// Whether its thread still ran.
    alive: bool,
}

impl SessionHandle {
    /// Attaches a connection, in place of the one before. The handle names it
    /// and its thread is told in one step, under the lock on `sessions`: of
    /// two that come at once both take the same one for the last.
    ///
    /// The one before is cut off there and then, whatever it is at: one whose
    /// client does not read would keep its slot for as long as its write may
    /// take, and a client could take them all with one session (`L9-F4`).
    fn attach(&mut self, id: &str, arrival: Arrival) -> Joined {
        let Arrival { attachment, line, outbound, browser, visit, place: _ } = arrival;
        std::mem::replace(&mut self.line, line).cut.notify_one();
        self.attachment = attachment;
        self.page = visit.as_ref().map(|visit| Arc::clone(&visit.page));
        self.detached_at = None;
        Joined {
            id: id.to_owned(),
            secret: unbound(&self.secret),
            alive: self
                .commands
                .send(Command::Attach(attachment, outbound, browser, visit))
                .is_ok(),
            commands: Arc::clone(&self.commands),
            frames: Arc::clone(&self.frames),
            room: Arc::clone(&self.room),
        }
    }

    /// The oldest seal still accepted once the session is let go, and until
    /// when that is remembered: as long as any of its seals may live.
    fn floor(&self, lifetime: Duration) -> (u64, Instant) {
        let sealed_before = Duration::from_secs(self.expires.saturating_sub(unix_now()));
        (self.settled.load(Ordering::SeqCst), Instant::now() + lifetime.max(sealed_before))
    }
}

/// A session's frames in the current second: when the second began, and
/// how many.
type FrameWindow = Arc<Mutex<(Instant, u32)>>;

/// Attaches a connection to session `id`, if it is among `sessions`, for the
/// client that has its `secret` ([`bound`]). Not for one with a seal that is newer than
/// what is held (`offered`, its version): that client went on from here on
/// another instance, and what is held lacks what it did there. And `Ok(None)`
/// where a later connection has the session: this one, held up since its hello,
/// is to be closed, and not that.
fn attach_held(
    sessions: &mut HashMap<String, SessionHandle>,
    id: &str,
    secret: &str,
    offered: Option<u64>,
    arrival: Arrival,
) -> Result<Option<Joined>, Arrival> {
    let held = sessions.get_mut(id).filter(|held| same_secret(held.secret.expose(), secret));
    let Some(held) = held else { return Err(arrival) };
    if arrival.attachment < held.attachment {
        return Ok(None);
    }
    if offered.is_some_and(|offered| offered > held.issued.load(Ordering::SeqCst)) {
        return Err(arrival);
    }
    Ok(Some(held.attach(id, arrival)))
}

/// The address a client's sessions count against: an IPv6 address by its
/// /64, which one host is commonly given whole, and an IPv4 address a
/// dual-stack socket reports as IPv6 as itself — else every IPv4 client
/// would share `::ffff:0:0/64`. The server's rate limit buckets the same
/// way (`rustnative_server::security::client_bucket`).
pub(crate) fn client_bucket(address: IpAddr) -> IpAddr {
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

/// How a server seals state: its key, how long a seal stays good, and where
/// the seals used are recorded (none: each instance knows its own only).
#[derive(Clone)]
struct Seal {
    sealer: Sealer,
    lifetime: Duration,
    used: Option<Used>,
}

/// The database in which every instance records the seals it used up.
#[cfg(feature = "server")]
#[derive(Clone)]
struct Used(rustnative_server::db::Db);

#[cfg(not(feature = "server"))]
#[derive(Clone)]
enum Used {}

/// What a version says of the state it numbers: the last event acknowledged
/// with it, by its client's number, times this; and one for each seal since,
/// which a clock or a task made.
///
/// So the higher of two versions has every event its client was told of, though
/// more than one instance holds the session. A client numbers what it does
/// once, sends it again until it is answered, and has a seal with each answer.
/// When it comes to an instance with a seal, that one has gone at least as far
/// by events (it got all those before too, or goes on from the seal instead),
/// however many seals its clock made. The events are not counted: a value that
/// a newer one replaced on its way is never sent again, and only one instance
/// had it.
///
/// Where the seals used are recorded, that holds as well: the instance that
/// made a session asks nobody before it goes on with it, so another may have
/// taken an event meanwhile. The record then only keeps a seal from being acted
/// on twice, and with it all that are older.
const LEAP: u64 = 1 << 32;

/// No event has this number, nor a higher one: its version would not fit what
/// SQLite stores ([`LEAP`] times it is 2^63).
const EVENTS: u64 = 1 << 31;

/// How long a seal's record is asked for.
#[cfg(feature = "server")]
const RECORD_WAIT: Duration = Duration::from_secs(5);

/// How long a record is kept after its seal has expired, in seconds: the clock
/// of another instance may be behind the one that deletes it, and the seal
/// still open there.
#[cfg(feature = "server")]
const CLOCKS_APART: i64 = 300;

/// The seals that were used up, until some minutes after they expire.
#[cfg(feature = "server")]
const SEALS: rustnative_server::db::OwnTables = rustnative_server::db::OwnTables {
    name: "live-seals",
    format: 1,
    create: "CREATE TABLE IF NOT EXISTS _live_seals (
                session TEXT PRIMARY KEY, floor INTEGER NOT NULL, expires INTEGER NOT NULL
            ) WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS _live_seals_expires ON _live_seals (expires);",
    deleted: Some("a live session can be resumed from a state that was used up"),
};

#[cfg(feature = "server")]
impl Used {
    fn new(db: rustnative_server::db::Db) -> Result<Self, rustnative_server::db::DbError> {
        use rustnative_server::db::rusqlite::TransactionBehavior::Immediate;
        let mut connection = db.blocking_writer()?;
        let transaction = connection.transaction_with_behavior(Immediate)?;
        SEALS.open(&transaction)?;
        transaction.commit()?;
        drop(connection);
        Ok(Self(db))
    }

    /// Whether the seal `version` of `session` opens: it was not used up, nor
    /// any after it. An error when the database could not say. Asking uses up
    /// nothing.
    async fn opens(&self, session: &str, version: u64) -> Result<bool, String> {
        let Ok(version) = i64::try_from(version) else { return Ok(false) };
        let session = session.to_owned();
        let used = self.0.run(move |connection| {
            let used = "SELECT 1 FROM _live_seals WHERE session = ?1 AND floor > ?2";
            rustnative_server::db::again_while_locked(|| {
                Ok(connection.prepare(used)?.exists((&session, version))?)
            })
        });
        match tokio::time::timeout(RECORD_WAIT, used).await {
            Ok(used) => used.map(|used| !used).map_err(|error| error.to_string()),
            Err(_) => Err("the database did not answer in time".to_owned()),
        }
    }

    /// Runs `write` as one transaction, given the time now, after deleting
    /// the records of seals that expired some minutes ago. On the session's
    /// own thread, which may wait.
    fn write<T>(
        &self,
        write: impl Fn(
            &rustnative_server::db::rusqlite::Transaction<'_>,
            i64,
        ) -> rustnative_server::db::rusqlite::Result<T>,
    ) -> Result<T, rustnative_server::db::DbError> {
        let mut connection = self.0.blocking_writer()?;
        rustnative_server::db::transaction_while_locked(&mut connection, |transaction| {
            let now = seconds(unix_now());
            let expired = "DELETE FROM _live_seals WHERE expires <= ?1";
            transaction.execute(expired, [now.saturating_sub(CLOCKS_APART)])?;
            Ok(write(transaction, now)?)
        })
    }

    /// Uses up the seal `version` of `session`, and each before it: no
    /// instance opens them after that. The version the session goes on from;
    /// `None` when another instance was first. The record is kept for as long
    /// as such a seal may live: one sealed before (`expires`), or now.
    ///
    /// That version names `event`, which the session takes next, and is past
    /// any that a clock made of the same seal elsewhere.
    fn take(
        &self,
        session: &str,
        version: u64,
        event: u64,
        expires: u64,
        lifetime: Duration,
    ) -> Result<Option<u64>, String> {
        let event = event.max(version / LEAP + 1);
        if event >= EVENTS {
            return Ok(None);
        }
        let next = event * LEAP;
        let taken = self.write(|transaction, now| {
            let expires = seconds(expires).max(now.saturating_add(seconds(lifetime.as_secs())));
            transaction.execute(
                "INSERT INTO _live_seals (session, floor, expires) VALUES (?1, ?2, ?3)
                 ON CONFLICT (session) DO UPDATE
                 SET floor = excluded.floor, expires = max(expires, excluded.expires)
                 WHERE floor <= ?4",
                (session, seconds(next), expires, seconds(version)),
            )
        });
        match taken {
            Ok(1) => Ok(Some(next)),
            Ok(_) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Records that `session` ended here, and that seal `version` followed its
    /// last event, so that no instance opens an older one.
    fn ended(&self, session: &str, version: u64, expires: u64, lifetime: Duration) {
        let recorded = self.write(|transaction, now| {
            let expires = seconds(expires).max(now.saturating_add(seconds(lifetime.as_secs())));
            transaction.execute(
                "INSERT INTO _live_seals (session, floor, expires) VALUES (?1, ?2, ?3)
                 ON CONFLICT (session) DO UPDATE
                 SET floor = max(floor, excluded.floor), expires = max(expires, excluded.expires)",
                (session, seconds(version), expires),
            )
        });
        if let Err(error) = recorded {
            rustnative_core::log::error(&format!(
                "the last seal of a live session was not recorded: {error}"
            ));
        }
    }
}

/// A count, as SQLite stores it.
#[cfg(feature = "server")]
fn seconds(count: u64) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

#[cfg(not(feature = "server"))]
impl Used {
    fn opens(&self, _: &str, _: u64) -> std::future::Ready<Result<bool, String>> {
        match *self {}
    }

    fn take(&self, _: &str, _: u64, _: u64, _: u64, _: Duration) -> Result<Option<u64>, String> {
        match *self {}
    }

    fn ended(&self, _: &str, _: u64, _: u64, _: Duration) {
        match *self {}
    }
}

/// Sealed state, inside its seal: the state and the session it belongs to.
#[derive(Serialize, Deserialize)]
struct SealedState {
    session: String,
    #[serde(serialize_with = "exposed")]
    secret: Secret<String>,
    /// Counts up with each seal of the session: an instance that has seen
    /// version `n` of a session opens nothing older.
    version: u64,
    /// Seconds since the Unix epoch.
    expires: u64,
    state: Value,
}

/// A secret as it is, where a [`Secret`] writes `[redacted]`: this goes into a
/// seal.
fn exposed<S: serde::Serializer>(secret: &Secret<String>, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(secret.expose())
}

/// State opened from a seal, and the session it belongs to.
struct Opened {
    session: String,
    secret: Secret<String>,
    version: u64,
    expires: u64,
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
            secret: Secret::new(secret.to_owned()),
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
        let owned =
            same_secret(&opened.session, session) & same_secret(opened.secret.expose(), secret);
        (owned && opened.expires > unix_now()).then_some(Opened {
            session: opened.session,
            secret: opened.secret,
            version: opened.version,
            expires: opened.expires,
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

/// A line of the error log that clients can cause again and again: it is
/// written once a minute at most, and says how many were left out.
pub(crate) struct Seldom {
    said: Option<Instant>,
    left_out: u64,
}

impl Seldom {
    const EVERY: Duration = Duration::from_secs(60);

    pub(crate) const fn new() -> Self {
        Self { said: None, left_out: 0 }
    }

    #[cfg(test)]
    pub(crate) const fn missed(left_out: u64) -> Self {
        Self { said: None, left_out }
    }

    #[cfg(test)]
    pub(crate) const fn left_out(&self) -> u64 {
        self.left_out
    }

    fn due(&mut self, now: Instant) -> bool {
        let due = self.said.is_none_or(|said| now.saturating_duration_since(said) >= Self::EVERY);
        if due {
            self.said = Some(now);
        }
        due
    }

    /// It happened: how many were left out before it, if it is to be said.
    fn again(&mut self, now: Instant) -> Option<u64> {
        if self.due(now) {
            return Some(std::mem::take(&mut self.left_out));
        }
        self.left_out += 1;
        None
    }

    /// It did not happen: how many were left out, if that is still to be said.
    fn over(&mut self, now: Instant) -> Option<u64> {
        (self.left_out > 0 && self.due(now)).then(|| std::mem::take(&mut self.left_out))
    }

    /// Writes `what` and `why` in `line`, if it is to be said now.
    pub(crate) fn say(line: &Mutex<Self>, what: &str, why: &str) {
        let again = line.lock().unwrap_or_else(PoisonError::into_inner).again(Instant::now());
        if let Some(count) = again {
            let more = match count {
                0 => String::new(),
                _ => format!(" ({count} more since this was last said)"),
            };
            rustnative_core::log::error(&format!("{what}{more}: {why}"));
        }
    }

    /// `line` has no more to say, since now `well`: writes how many were left
    /// out of it, if that is still to be said.
    pub(crate) fn rest(line: &Mutex<Self>, well: &str, missed: &str) {
        let rest = line.lock().unwrap_or_else(PoisonError::into_inner).over(Instant::now());
        if let Some(count) = rest {
            rustnative_core::log::error(&format!("{well}; {count} more {missed} before that"));
        }
    }
}

/// An event that was not taken, since its session's seal could not be used
/// up. A client tries again 50 ms after its connection was closed.
static NOT_TAKEN: Mutex<Seldom> = Mutex::new(Seldom::new());

/// A client was sent away since nobody could say whether its seal opens. It
/// tries again as soon.
static NOT_ASKED: Mutex<Seldom> = Mutex::new(Seldom::new());

/// A client got a fresh session for the same reason.
static NOT_RESUMED: Mutex<Seldom> = Mutex::new(Seldom::new());

/// Something a person had begun was not done before its session had to go.
static NOT_DONE: Mutex<Seldom> = Mutex::new(Seldom::new());

/// A state for which no seal could be made.
static NOT_SEALED: Mutex<Seldom> = Mutex::new(Seldom::new());

/// A seal, and what it says.
struct LastSeal {
    state: Value,
    sealed: String,
    version: u64,
    /// When it expires, in seconds since the Unix epoch.
    expires: u64,
}

/// The session a session's thread seals its state for, and its last seal.
struct Sealing {
    seal: Seal,
    session: String,
    secret: Secret<String>,
    /// The last version sealed, and the one that followed the last event,
    /// both shared with the session's handle.
    issued: Arc<AtomicU64>,
    settled: Arc<AtomicU64>,
    /// The last seal. A state is not sealed again (each seal spends a random
    /// nonce under the key) that is as it was, unless the version has to name
    /// another event ([`LEAP`]), or no more than half of `lifetime` is left to
    /// the seal: who gets it may need it for longer. The one a session was
    /// resumed from was made elsewhere, perhaps long ago.
    last: Option<LastSeal>,
    /// When the seal it was resumed from expires (0: it was not).
    expires: u64,
    /// Whether the seals before this session are used up. One resumed from a
    /// seal begins with the first event: until then the seal opens again.
    begun: bool,
    /// An event was applied, and no seal has followed it yet. Where the state
    /// is as it was, the last seal has the event in it: the next one may be a
    /// clock's (or of a task the event began, which looks the same).
    applied: bool,
    /// The seal that followed the last event here, which no record names yet:
    /// those before it must not open once the session has ended. Those after
    /// it may never have reached the client (a clock went on, into a dead
    /// connection), so it is not one of them that is recorded.
    unrecorded: Option<u64>,
}

impl Sealing {
    /// Before event number `event` is acknowledged, whether or not it can be
    /// read: uses up the seal the session was resumed from. `false` when another
    /// instance did so first, and the session is that one's; an error when the
    /// database could not say. (An unreadable one too: its answer has a seal
    /// that names it, and a state used up elsewhere must not get a new number.)
    /// Without a database it only notes that there is an event.
    fn begin(&mut self, event: u64) -> Result<bool, String> {
        if let Some(used) = self.seal.used.as_ref().filter(|_| !self.begun) {
            let version = self.issued.load(Ordering::SeqCst);
            let lifetime = self.seal.lifetime;
            let taken = used.take(&self.session, version, event, self.expires, lifetime)?;
            let Some(next) = taken else { return Ok(false) };
            // The seal that follows the event is `next`, as at any instance
            // that took no more: the end of this session voids none of those.
            self.issued.store(next - 1, Ordering::SeqCst);
            // The client is due another seal.
            self.last = None;
            self.begun = true;
            Seldom::rest(&NOT_TAKEN, "live sessions take events again", "were not taken");
        }
        self.applied = true;
        Ok(true)
    }

    /// The seal of `state`, with every event up to number `acknowledged` in it:
    /// the last one, if it says that. `None` without a key, and when none can be
    /// made, which is logged: the client keeps the one it has, and what it did
    /// since is not in that.
    fn seal(sealing: Option<&mut Self>, state: Option<Value>, acknowledged: u64) -> Option<String> {
        let (sealing, state) = (sealing?, state?);
        let (now, lifetime) = (unix_now(), sealing.seal.lifetime.as_secs());
        let same = sealing.last.as_ref().filter(|last| {
            last.version / LEAP >= acknowledged
                && last.state == state
                && last.expires.saturating_sub(now) > lifetime / 2
        });
        let (version, sealed) = if let Some(last) = same {
            (last.version, last.sealed.clone())
        } else {
            match sealing.next(&state, acknowledged) {
                Ok((version, sealed)) => {
                    let expires = now.saturating_add(lifetime);
                    let last = LastSeal { state, sealed: sealed.clone(), version, expires };
                    sealing.last = Some(last);
                    (version, sealed)
                }
                Err(why) => {
                    let what = "a live session's state has no seal, and its client keeps an older";
                    Seldom::say(&NOT_SEALED, what, why);
                    return None;
                }
            }
        };
        if std::mem::take(&mut sealing.applied) {
            sealing.settled.store(version, Ordering::SeqCst);
            sealing.unrecorded = Some(version);
        }
        Some(sealed)
    }

    /// A new seal, of `state`, and its version ([`LEAP`] says which); none past
    /// the last one ([`EVENTS`]).
    fn next(&mut self, state: &Value, acknowledged: u64) -> Result<(u64, String), &'static str> {
        let after = self.issued.load(Ordering::SeqCst).checked_add(1);
        let named = after.zip(acknowledged.checked_mul(LEAP));
        let version = named.map(|(after, event)| after.max(event));
        let version = version.filter(|version| version / LEAP < EVENTS);
        let version = version.ok_or("the session has no version left")?;
        let sealed = self
            .seal
            .seal(&self.session, self.secret.expose(), version, state.clone())
            .ok_or("the operating system gave no random numbers")?;
        self.issued.store(version, Ordering::SeqCst);
        Seldom::rest(&NOT_SEALED, "live sessions' states are sealed again", "were not said");
        Ok((version, sealed))
    }

    /// Records the seal that followed the last event, once the session has
    /// ended: a client that did nothing here leaves no record.
    fn ended(&self) {
        if let Some((used, version)) = self.seal.used.as_ref().zip(self.unrecorded) {
            used.ended(&self.session, version, self.expires, self.seal.lifetime);
        }
    }
}

/// The server side of server-interactive mode.
pub struct LiveServer<A: LiveApp> {
    /// Itself, for the task that lets detached sessions go
    /// ([`Self::reap_in_time`]), and whether there is one.
    own: Weak<Self>,
    reaping: AtomicBool,
    app: Arc<A>,
    /// What a session that begins now renders with ([`Self::set_services`]).
    services: Mutex<Services>,
    sessions: Mutex<HashMap<String, SessionHandle>>,
    /// Those that no client comes to any more, and that still do what a person
    /// began in them ([`Leaving`]). Taken inside `sessions`.
    leaving: Arc<Mutex<Connections>>,
    grace: Duration,
    draining: AtomicBool,
    drain_to: Mutex<String>,
    /// Where it may drain to ([`Self::instances`]).
    instances: Mutex<Vec<String>>,
    /// The number the next attaching connection gets.
    next: AtomicU64,
    /// How state is sealed for a client to carry (none: it is not).
    seal: Mutex<Option<Seal>>,
    /// For each session this instance held and let go, the oldest version
    /// of its sealed state still accepted (the one that followed its last
    /// event), and until when that is remembered (its seals' lifetime).
    /// Taken inside `sessions`.
    floors: Mutex<HashMap<String, (u64, Instant)>>,
    encoding: Mutex<Option<BrowserEncoding>>,
    /// The most sessions held at once: each owns a thread, so this bounds the
    /// threads too, but for those about to end ([`Self::set_max_sessions`]).
    max_sessions: std::sync::atomic::AtomicUsize,
    /// The most connections served at once, with or without a session
    /// ([`Self::set_max_connections`]), the most of one client address
    /// ([`Self::set_max_connections_per_client`]), and those there are.
    max_connections: std::sync::atomic::AtomicUsize,
    max_connections_per_client: std::sync::atomic::AtomicUsize,
    connections: Arc<Mutex<Connections>>,
    /// The most sessions one client address holds
    /// ([`Self::set_max_sessions_per_client`]).
    max_sessions_per_client: std::sync::atomic::AtomicUsize,
    /// How often it is asked who may be here ([`Self::set_check_every`]).
    check_every: Mutex<Duration>,
}

/// How many sessions a [`LiveServer`] holds at once unless told otherwise.
pub const DEFAULT_MAX_SESSIONS: usize = 1024;

/// `view` for a native client, which reads [`WireNode::MAX_DEPTH`] levels: a
/// deeper one is cut there, and a session says so once, in `cut`.
fn readable(view: &Node, cut: &mut bool) -> WireNode {
    let (depth, limit) = (view.depth(), WireNode::MAX_DEPTH);
    if depth > limit && !std::mem::replace(cut, true) {
        rustnative_core::log::error(&format!(
            "rustnative-sync: a Live screen nests {depth} levels deep, and a native client reads \
             {limit}: what is deeper is left out. Nest fewer containers."
        ));
    }
    WireNode::from_node(view)
}

fn root_snapshot(tree: &ComponentTree) -> Option<Value> {
    tree.inspect_components()
        .into_iter()
        .find(|component| component.parent.is_none())
        .and_then(|root| root.state)
}

/// What the client that began a session said of it.
#[derive(Default)]
struct Begun {
    place: WirePlace,
    /// Whether a browser shows it, which gets elements.
    in_browser: bool,
}

impl Begun {
    /// Gives it to the session's tree. Of what the client said only what the
    /// page provides is kept beside it.
    fn tell(self, tree: &mut ComponentTree) -> WireTraits {
        use rustnative_core::environment::keys;
        self.place.tell(tree);
        if self.in_browser {
            tree.set_environment(&keys::CAPABILITIES, session_capabilities());
        }
        self.place.provided
    }
}

/// Feeds a client's host facts to the session's tree, as a native backend
/// feeds its own: the window's size classes, the safe area, the sizes of
/// the nodes a component reads, the focus, and what the person's system is
/// set to. What the page provides around the component (`provided`) stays.
fn apply_host(tree: &mut ComponentTree, keys: &WireKeys, facts: HostFacts, provided: &WireTraits) {
    use rustnative_core::environment::keys;
    WireTraits { area: Some(facts.viewport), ..facts.traits }.tell(tree, provided);
    // What a client says below 0 is nothing.
    let inset = |length: i32| u32::try_from(length).unwrap_or(0);
    let (top, end, bottom, start) = facts.safe_area;
    tree.set_environment(
        &keys::SAFE_AREA,
        rustnative_core::EdgeInsets::logical(inset(top), inset(end), inset(bottom), inset(start)),
    );
    tree.report_sizes(facts.sizes.into_iter().filter_map(|(key, width, height)| {
        Some((keys.node(&key)?, rustnative_core::Size::new(width, height)))
    }));
    // Where the focus is, is a person's doing too, and a field that is left may
    // save what is in it.
    let focused = facts.focused.and_then(|key| keys.node(&key));
    tree.tracking_work(|tree| tree.adopt_focus(focused));
}

/// The numbers of the events of a session that no component was given
/// ([`ServerFrame::Acknowledged`]).
#[derive(Default)]
struct Refused {
    /// The last of them: a client keeps no more unanswered events than this.
    numbers: VecDeque<u64>,
    /// How many of the last this connection was not told of.
    untold: usize,
}

impl Refused {
    fn add(&mut self, sequence: u64) {
        if self.numbers.len() == MAX_UNACKNOWLEDGED {
            self.numbers.pop_front();
        }
        self.numbers.push_back(sequence);
        self.untold = (self.untold + 1).min(self.numbers.len());
    }

    /// A connection began: the one before may have gone with the answer.
    fn again(&mut self) {
        self.untold = self.numbers.len();
    }

    fn tell(&mut self) -> Vec<u64> {
        let from = self.numbers.len() - std::mem::take(&mut self.untold);
        self.numbers.range(from..).copied().collect()
    }
}

/// The event a component of the session is given for `event`, whose keys are
/// those of the `tree` it shows; or that there is none, as its node could not
/// have sent it either, and whether that is to be told (`true`: a person did
/// it).
fn accepted(
    event: Result<WireEvent, bool>,
    keys: &WireKeys,
    tree: &ComponentTree,
) -> Result<Event, bool> {
    let event = event?;
    let done = event.is_done();
    event.into_event(keys).filter(|event| tree.could_send(event)).ok_or(done)
}

/// Where the text being typed is drawn, by its editor's key.
type CaretAreas = BTreeMap<String, (i32, i32, i32, i32)>;

/// What a session's components asked of its client's text input and keyboard.
#[derive(Default)]
struct Untold {
    /// Where the session's own editors draw the text being typed.
    carets: CaretAreas,
    /// Where a component asked for the keyboard, and where that was, until
    /// there is room to say it.
    keyboard: Option<(String, Option<String>)>,
}

impl Untold {
    /// What was told or asked while nothing was sent is under its component's
    /// number, which has a name `now`, or its node has gone.
    fn rename(&mut self, before: &WireKeys, now: &WireKeys) {
        let new =
            |key: &str| Some(now.key_of(before.node(key)?)).filter(|key| now.node(key).is_some());
        self.carets = std::mem::take(&mut self.carets)
            .into_iter()
            .filter_map(|(key, area)| Some((new(&key)?, area)))
            .collect();
        self.keyboard = self.keyboard.take().and_then(|(target, from)| {
            // The browser has the keyboard nowhere once that node goes.
            Some((new(&target)?, from.and_then(|from| new(&from))))
        });
    }

    /// Takes what the components of `tree` asked since. Of two requests for
    /// the keyboard the later one counts.
    fn take(&mut self, tree: &mut ComponentTree, keys: &WireKeys) {
        let requests = tree.take_input_requests();
        self.keyboard = InputRequest::focus_of(&requests, keys).or(self.keyboard.take());
        InputRequest::caret_areas(requests, keys, &mut self.carets);
        tree.forget_host_requests();
    }

    /// Puts into `batch` what a connection that knows of the carets `sent` is
    /// still to be told.
    fn tell(&mut self, sent: &mut CaretAreas, batch: &mut Vec<ServerFrame>) {
        for (target, area) in &self.carets {
            if sent.get(target) != Some(area) {
                batch.push(ServerFrame::Caret { target: target.clone(), area: *area });
            }
        }
        sent.clone_from(&self.carets);
        let keyboard = self.keyboard.take();
        batch.extend(keyboard.map(|(target, from)| ServerFrame::Focus { target, from }));
    }
}

/// Has `tree` do what a person did.
fn handle(tree: &mut ComponentTree, event: Event) {
    // A shortcut goes to its command, routed from focus, if one of the
    // command's controls could be used; a key no command takes is an ordinary
    // key event.
    if runs_shortcut(tree, &event) {
        return;
    }
    // The facts that say where the focus is may come after the text entered
    // there.
    if let Event::Composition { target, .. } = &event {
        tree.adopt_focus(*target);
    }
    tree.dispatch(event);
}

/// The tree of a session that shows `root`.
fn session_tree(root: impl Component, services: Services, scheduler: &Scheduler) -> ComponentTree {
    let mut tree =
        ComponentTree::with_scheduler(root, services, Theme::default(), scheduler.clone());
    // Its client's keys are not known, and this machine's are not its own.
    tree.set_environment(&rustnative_core::keys::KEY_NAMES, rustnative_core::KeyNames::Other);
    tree
}

/// A shortcut's key and modifiers, as [`ServerFrame::Shortcuts`] has them.
type Pressed = (rustnative_core::KeyCode, rustnative_core::KeyModifiers);

/// The `keys` and the `given` of a [`ServerFrame::Shortcuts`] for `tree`.
fn shortcuts_of(tree: &ComponentTree) -> [Vec<Pressed>; 2] {
    let given = tree.given_shortcuts();
    let mut keys = tree.shortcuts();
    // One whose command is disabled is taken too: a dialog's is not for what
    // is under it.
    keys.extend(
        given.iter().filter(|shortcut| !keys.contains(shortcut)).copied().collect::<Vec<_>>(),
    );
    [keys, given].map(|shortcuts| {
        shortcuts.into_iter().map(|shortcut| (shortcut.key, shortcut.modifiers)).collect()
    })
}

/// Whether `event` is a key that a shortcut of `tree` takes. Held down it runs
/// again what it ran, as on every host, except with Enter or Space, or where a
/// dialog gives a command that key.
fn runs_shortcut(tree: &mut ComponentTree, event: &Event) -> bool {
    match *event {
        Event::KeyDown { target, key, modifiers, repeated: false } => {
            tree.handle_shortcut(key, modifiers, target)
        }
        Event::KeyDown { target, key, modifiers, repeated: true } => {
            tree.repeat_shortcut(key, modifiers, target)
        }
        _ => false,
    }
}

/// One session's thread: owns the tree, applies events, runs its tasks on
/// `scheduler`, and sends the tree whenever it changed. It sleeps while there
/// is nothing to do, and never renders what nothing changed: each open session
/// rendered all of its tree 40 times a second (`L3-F30`).
fn run_session<A: LiveApp>(
    app: &A,
    services: Services,
    snapshot: Option<Value>,
    sealing: &mut Option<Sealing>,
    scheduler: &Scheduler,
    inbox: Inbox,
    begun: Begun,
) {
    inbox.wakes_for(scheduler);
    // No client comes any more, and what was begun is done first. Its place is
    // given back after the tree has gone, so this is before it.
    let mut leaving: Option<Leaving> = None;
    let mut tree = session_tree(app.root(snapshot), services, scheduler);
    // As the page rendered it.
    let provided = begun.tell(&mut tree);
    // The keys of the session's current tree (at first, the one about to be
    // sent): what an event from the client may name. Rebuilt whenever the
    // view changes, attached or not, so an event a reconnecting client
    // resends against a tree it saw before the change finds only the nodes
    // still there.
    let mut keyed = tree.view();
    // What a browser calls the components of the last frame it was sent: the
    // first finds the page's elements by it. A native client has numbers.
    let mut names = ComponentNames::default();
    let mut keys = WireKeys::of(&keyed);
    let mut outbound: Option<Outbound> = None;
    let mut attached = 0;
    let mut browser: Option<Box<Browser>> = None;
    let mut acknowledged = 0;
    let mut acknowledged_sent = 0;
    let mut last: Option<Node> = None;
    let mut shortcuts_sent: Option<[Vec<Pressed>; 2]> = None;
    let mut watch_sent: Option<Vec<String>> = None;
    // What the components asked of the browser, and the carets that this
    // connection knows of.
    let mut untold = Untold::default();
    let mut carets_sent = BTreeMap::new();
    // The sealed state the client has from this connection.
    let mut sealed_sent: Option<String> = None;
    // Whether the log has it that a view was too deep for a native client.
    let mut cut = false;
    // An event of this connection was not taken, so none after it is: the
    // client sends them all again when it has reconnected.
    let mut stopped = false;
    // And those that were taken, and given to nobody.
    let mut refused = Refused::default();
    // The connection has not taken what was sent last, and there may be more
    // to send since.
    let mut behind = false;
    // Who the connection is of, where an application says who may be here.
    let mut visit: Option<Visit> = None;
    // That one may not be here any more.
    let mut withdrawn = false;
    while let Some(command) = inbox.next(leaving.as_ref()) {
        let woken = matches!(command, Command::Wake);
        // Asked here, and not where the connection is read: however long an
        // event waited for this thread, the answer is new when it is handled,
        // and so it is when something is shown.
        if let Some(over) = visit.as_mut().and_then(|visit| visit.over(visit.age_for(&command))) {
            (visit, outbound, stopped) = (None, None, true);
            withdrawn = over == Over::Withdrawn;
        }
        match command {
            Command::Room if !behind => continue,
            Command::Room => {}
            Command::Wake => scheduler.resume_fired(),
            // No seal could name it, so it is not taken, nor any after it: the
            // connection is closed. No client counts that far.
            Command::Event(_, sequence, _) if sequence >= EVENTS => {
                (stopped, outbound) = (true, None);
                continue;
            }
            Command::Event(event, sequence, _weight) => {
                // Events are resent after a reconnect; each is applied once.
                if sequence > acknowledged && !stopped {
                    if let Some(sealing) = sealing.as_mut() {
                        match sealing.begin(sequence) {
                            Ok(true) => {}
                            // The client comes back with a seal that opens no
                            // more, and starts fresh: the commands end before
                            // the connection does, so this session is let go
                            // by then.
                            Ok(false) => {
                                drop(inbox);
                                return;
                            }
                            // The client reconnects to this session, and sends
                            // the event again. One that has gone does not: this
                            // was its last word, and is lost.
                            Err(error) => {
                                Seldom::say(
                                    &NOT_TAKEN,
                                    "a live session takes no event before its seal is used up",
                                    &error,
                                );
                                (stopped, outbound) = (true, None);
                                continue;
                            }
                        }
                    }
                    // An event this side cannot read, has no node or action
                    // for, or whose node as rendered could not have sent it, is
                    // acknowledged too, so the client stops resending it and
                    // shows its control as it is here.
                    match accepted(event, &keys, &tree) {
                        Ok(event) => tree.tracking_work(|tree| handle(tree, event)),
                        Err(true) => refused.add(sequence),
                        Err(false) => {}
                    }
                    acknowledged = sequence;
                }
            }
            // Nor what a person did who may not be here any more.
            Command::Host(..) if stopped => {}
            Command::Host(facts, _weight) => apply_host(&mut tree, &keys, facts, &provided),
            Command::Check => continue,
            Command::Attach(attachment, sender, arrived, visitor) => {
                (attached, outbound, browser, visit) = (attachment, Some(sender), arrived, visitor);
                (last, shortcuts_sent, watch_sent, sealed_sent) = (None, None, None, None);
                carets_sent.clear();
                (stopped, withdrawn) = (false, false);
                refused.again();
                // Nor shown anything on an old answer, however long this
                // waited for the thread.
                if let Some(over) = visit.as_mut().and_then(|visit| visit.over(EVENT_CHECK)) {
                    (visit, outbound, stopped) = (None, None, true);
                    withdrawn = over == Over::Withdrawn;
                }
            }
            // Only the connection still attached detaches: one replaced by a
            // resume leaves its successor attached.
            Command::Detach(attachment) => {
                if attachment.is_none_or(|attachment| attachment == attached) {
                    outbound = None;
                    // Nobody is asked who it was, and so nothing more of it is
                    // taken.
                    stopped |= visit.take().is_some();
                    // The frame it comes back to stores them anew, so images
                    // nobody watches take no other session's place (L7-F17).
                    if let Some(browser) = &mut browser {
                        browser.images = None;
                    }
                }
            }
            Command::Snapshot(reply) => {
                // The receiver may have hung up: no one waits for it then.
                drop(reply.send(root_snapshot(&tree)));
            }
            Command::Drain(to, after_ms, left) => {
                if let Some(sender) = &outbound {
                    // It may have gone already: a drain has no one to tell then.
                    drop(sender.try_send(vec![ServerFrame::Drain {
                        to,
                        after_ms,
                        sealed: Sealing::seal(sealing.as_mut(), root_snapshot(&tree), acknowledged),
                        acknowledged,
                        refused: refused.tell(),
                    }]));
                }
                (visit, outbound, stopped, leaving) = (None, None, true, Some(left));
            }
            Command::Finish(left) => {
                (visit, outbound, stopped, leaving) = (None, None, true, Some(left));
            }
            Command::Stop => return,
        }
        if leaving.is_some() && (withdrawn || !Leaving::has_work(&mut tree, sealing)) {
            return;
        }
        tree.pump_tasks();
        // What may wait goes on in slices, behind what the client has sent.
        if woken {
            tree.pump_deferred();
        }
        if tree.has_deferred_work() {
            scheduler.request_resume();
        }
        if leaving.is_some() {
            if !Leaving::has_work(&mut tree, sealing) {
                return;
            }
            continue;
        }
        // A browser resolves declarations itself: it gets the unresolved
        // view.
        let view = if browser.is_some() { tree.unresolved_view() } else { tree.view() };
        // Nothing is made for a connection that has not taken the last batch
        // yet: once it has, it says so, and gets what is shown by then.
        behind = outbound.as_ref().is_some_and(|sender| sender.capacity() < BATCHES);
        let room = outbound.as_ref().filter(|_| !behind);
        // Only what a browser is sent changes what it calls a component.
        let sent = browser.is_some() && room.is_some() && last.as_ref() != Some(&view);
        if sent {
            names = tree.component_names(ComponentId::ROOT).after(&names);
        }
        if sent || keyed != view {
            let now = WireKeys::named(&view, &names);
            untold.rename(&keys, &now);
            keys = now;
            keyed = view.clone();
        }
        untold.take(&mut tree, &keys);
        let Some(sender) = room else { continue };
        let mut batch = Vec::new();
        let changed = last.as_ref() != Some(&view);
        if changed || acknowledged != acknowledged_sent {
            let state = root_snapshot(&tree);
            let snapshot = state.as_ref().and_then(|state| app.handoff(state));
            let sealed = Sealing::seal(sealing.as_mut(), state, acknowledged)
                .filter(|sealed| sealed_sent.as_ref() != Some(sealed));
            if sealed.is_some() {
                sealed_sent.clone_from(&sealed);
            }
            let refused = refused.tell();
            batch.push(match &mut browser {
                _ if !changed => {
                    ServerFrame::Acknowledged { acknowledged, snapshot, sealed, refused }
                }
                Some(browser) => {
                    let (element, rules) = browser.shown(&view, &names);
                    ServerFrame::Dom { element, rules, acknowledged, snapshot, sealed, refused }
                }
                None => ServerFrame::Tree {
                    tree: Box::new(readable(&view, &mut cut)),
                    acknowledged,
                    snapshot,
                    sealed,
                    refused,
                },
            });
            last = Some(view);
            acknowledged_sent = acknowledged;
        }
        untold.tell(&mut carets_sent, &mut batch);
        // The nodes a component reads the size of, when they change.
        let watched: Vec<String> =
            tree.watched_nodes().into_iter().map(|node| names.key_of(node)).collect();
        if watch_sent.as_ref() != Some(&watched) {
            batch.push(ServerFrame::Watch { keys: watched.clone() });
            watch_sent = Some(watched);
        }
        // The shortcuts a key press can invoke, when they change.
        let shortcuts = shortcuts_of(&tree);
        if shortcuts_sent.as_ref() != Some(&shortcuts) {
            let [keys, given] = shortcuts.clone();
            batch.push(ServerFrame::Shortcuts { keys, given });
            shortcuts_sent = Some(shortcuts);
        }
        // There is room; the connection may be gone.
        if !batch.is_empty() && sender.try_send(batch).is_err() {
            outbound = None;
        }
    }
}

impl<A: LiveApp> LiveServer<A> {
    /// A server for `app`, keeping a disconnected session's tree for
    /// `grace`.
    #[must_use]
    pub fn new(app: A, grace: Duration) -> Arc<Self> {
        Arc::new_cyclic(|own| Self {
            own: Weak::clone(own),
            reaping: AtomicBool::new(false),
            app: Arc::new(app),
            services: Mutex::new(Services::default()),
            sessions: Mutex::new(HashMap::new()),
            leaving: Arc::default(),
            grace,
            draining: AtomicBool::new(false),
            drain_to: Mutex::new(String::new()),
            instances: Mutex::default(),
            next: AtomicU64::new(1),
            seal: Mutex::new(None),
            floors: Mutex::new(HashMap::new()),
            encoding: Mutex::new(None),
            max_sessions: std::sync::atomic::AtomicUsize::new(DEFAULT_MAX_SESSIONS),
            max_connections: std::sync::atomic::AtomicUsize::new(DEFAULT_MAX_CONNECTIONS),
            max_connections_per_client: std::sync::atomic::AtomicUsize::new(
                DEFAULT_MAX_CONNECTIONS_PER_CLIENT,
            ),
            connections: Arc::default(),
            max_sessions_per_client: std::sync::atomic::AtomicUsize::new(
                DEFAULT_MAX_SESSIONS_PER_CLIENT,
            ),
            check_every: Mutex::new(DEFAULT_CHECK_EVERY),
        })
    }

    /// Sets how often each connection by way of an application
    /// ([`Self::mount`], [`LiveRoute::live`]) is asked again whether its person
    /// would still get the page (default [`DEFAULT_CHECK_EVERY`]); it holds
    /// for the connections made from then on.
    ///
    /// Signing out ends their connections on this instance at once. For as
    /// long as this somebody may go on seeing changes whose session has
    /// expired, was revoked, was replaced by signing somebody else in, or was
    /// ended on another instance. What they do is
    /// never handled on an answer older than a second. What they had started
    /// before their right was withdrawn still runs, for the grace period at
    /// most. Each time costs the application's middleware and the route's guard
    /// one request.
    pub fn set_check_every(&self, every: Duration) {
        *self.check_every.lock().unwrap_or_else(PoisonError::into_inner) = every;
    }

    #[cfg(feature = "server")]
    fn check_every(&self) -> Duration {
        *self.check_every.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Says, in a development run, that nobody is asked who they are on a
    /// listener of this server's own.
    fn is_public() {
        static SAID: std::sync::Once = std::sync::Once::new();
        if rustnative_core::dev::is_dev() {
            SAID.call_once(|| {
                rustnative_core::log::error(
                    "rustnative-sync: this live server asks nobody who they are: whoever reaches \
                     its address is served. LiveServer::mount on a ServerApp takes a rule",
                );
            });
        }
    }

    /// Seals the state a client carries for a resume after the grace period
    /// or on another instance (a deploy): with AES-256-GCM under `sealer`'s
    /// key, which every instance of the deployment must share, good for
    /// `lifetime`. Without it no state leaves the server, and a session the
    /// server no longer holds starts fresh.
    ///
    /// A resume from sealed state is the same session (its id and secret),
    /// and each seal is numbered: an instance holding the session, or that
    /// held it within `lifetime`, opens none older than the seal that followed
    /// its last event, so a client cannot roll it back or fork it there. (A
    /// newer one, of an instance the client was on meanwhile, takes the place
    /// of the session it holds. A seal's number names the last event in it, so
    /// every event the client was told of is in the newer; what a clock or a
    /// task changed since may not be. Two pages that use one session at once
    /// can still undo each other's events.) An instance that never saw the
    /// session, or that started since, accepts any unexpired seal of it
    /// once, so keep `lifetime` short: the drain pause plus the grace
    /// period, minutes rather than hours (120 s, say: a client can go back
    /// that far).
    ///
    /// A drain, and each new connection, gives the client a seal that is good
    /// for at least half of `lifetime`, however long nothing happened. While
    /// nothing happens it gets none: so after a crash, or a drain while it was
    /// away, a person who had done nothing for longer than `lifetime` starts
    /// afresh.
    ///
    /// So a client can carry its own session on in more than one place, and
    /// from one state as often as it asks, for as long as an instance holds the
    /// session: each answer and each new connection there gives that state a new
    /// seal. What must count once, a payment or a voucher, belongs in the
    /// application's database and not in a component's state.
    ///
    /// State is sealed when it changed, with the answer to each event, also one
    /// that changed nothing (its seal names it), and for a drain or a new
    /// connection once half the last seal's time is over. A seal holds the whole
    /// state, and is a third larger than its JSON, plus some 270 bytes: with
    /// 10 kB of state each event's answer has 14 kB, with 100 kB it has 138 kB.
    /// Keep what `inspect` gives small for a component whose events are
    /// frequent (a slider, a text field).
    ///
    /// Rotate the key with `Sealer::with_previous_keys` well before 2^32 seals
    /// under one key. When no seal can be made (the system gives no random
    /// numbers), events are acknowledged all the same, and that is logged:
    /// until the next seal the client's own lacks them. An event numbered 2^31
    /// or higher closes its connection; no client counts that far.
    #[cfg(feature = "server")]
    pub fn seal_snapshots(
        &self,
        sealer: rustnative_server::auth::session::Sealer,
        lifetime: Duration,
    ) {
        *self.seal.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Seal { sealer, lifetime, used: None });
    }

    /// [`Self::seal_snapshots`], with the seals used recorded in `db`: among
    /// all the instances that share the database, and across their restarts,
    /// each seal is acted on once (but see the limits below).
    ///
    /// A resume does not use its seal up: until the client does something the
    /// same seal opens again, on any instance, so a connection that fails
    /// right after it, a drain or a crash costs nothing. The first event
    /// does, with every seal that lacks it, in one step before it is applied.
    /// Where another instance was first, the session ends, and its client
    /// starts fresh. A session that ends records the seal that followed its
    /// last event, so none opens an older one. (Not the last it made: what a
    /// clock or a task changed later may never have reached the client.)
    ///
    /// While the database cannot be read no seal opens, and such a session
    /// starts fresh, or, where this instance holds an older state of it, has
    /// its connection closed for the client to try again (once that state's
    /// grace period is over, it starts fresh too); while it cannot be written a
    /// resumed session takes no event, and closes its connection for the
    /// client to try again.
    ///
    /// Three limits stay. State is lost when an event was answered, even one that
    /// changed nothing or could not be read, and the client never received that
    /// answer, once the grace period is over: the seal it has is used up. A
    /// client may still go back, within `lifetime`, to an older seal of a
    /// session whose instance holds it or was killed: a session leaves its
    /// record when it ends, not with each seal. While an instance holds it, the
    /// client can do so again with each newer seal it gets there. And a state
    /// that was resumed at a second instance and left alone there can be acted
    /// on again once the record of its use is gone, `lifetime` and some minutes
    /// later. So what must count once belongs in the application's database here
    /// too.
    ///
    /// # Errors
    ///
    /// The table cannot be made; seals are used as before.
    #[cfg(feature = "server")]
    pub fn seal_snapshots_once(
        &self,
        sealer: rustnative_server::auth::session::Sealer,
        lifetime: Duration,
        db: rustnative_server::db::Db,
    ) -> Result<(), rustnative_server::db::DbError> {
        let used = Some(Used::new(db)?);
        *self.seal.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Seal { sealer, lifetime, used });
        Ok(())
    }

    /// Attaches a connection of `client` to a new session: the one `opened`
    /// sealed, if the seal is its latest seen here and no instance used it up,
    /// and otherwise a fresh one. `None` at a ceiling, while the instance
    /// drains, or when the random source or the thread fails. The ceilings are
    /// checked and the session recorded under one lock, so hellos arriving
    /// together cannot pass them; and one whose session another of them has
    /// started meanwhile attaches to that, as if it came a moment later (or is
    /// closed, if that one's hello was the later).
    ///
    /// Where this instance holds an older state of the session, the one that
    /// goes on from the seal takes its place, in one step once its thread
    /// runs: until then, and whenever this fails, the held one stays as it is.
    /// `None` too, then, when nobody can say whether the seal opens: the client
    /// keeps it, and a fresh session would take it away.
    async fn start_session(
        &self,
        opened: Option<Opened>,
        client: Option<IpAddr>,
        arrival: Arrival,
        services: Services,
    ) -> Option<Joined> {
        let fresh = (token()?, bound(&token()?, arrival.who()));
        let seal = self.seal.lock().unwrap_or_else(PoisonError::into_inner).clone();
        // Asked before the session has a place, and nothing is used up: no
        // one waits for the database with a session half made.
        let opens = match (&opened, seal.as_ref().and_then(|seal| seal.used.as_ref())) {
            (Some(opened), Some(used)) => {
                let opens = used.opens(&opened.session, opened.version).await;
                if opens.is_ok() {
                    let well = "the seals of live sessions are looked up again";
                    Seldom::rest(&NOT_ASKED, well, "clients were sent away");
                    Seldom::rest(&NOT_RESUMED, well, "sessions started without their state");
                }
                opens
            }
            _ => Ok(true),
        };
        let sent_away = |why: &str| {
            let what = "a live client is to try again, as its seal cannot be looked up";
            Seldom::say(&NOT_ASKED, what, why);
        };
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        // `drain` says so before it takes the sessions it tells: one that is
        // added after that would hear of nothing.
        if self.draining.load(Ordering::SeqCst) {
            return None;
        }
        let arrival = match &opened {
            None => arrival,
            Some(Opened { session, secret, version, .. }) => {
                match attach_held(&mut sessions, session, secret.expose(), Some(*version), arrival)
                {
                    Ok(joined) => return joined,
                    Err(arrival) => arrival,
                }
            }
        };
        let (opened, unasked) = match opens {
            Ok(opens) => (opened.filter(|_| opens), None),
            Err(why)
                if opened.as_ref().is_some_and(|opened| sessions.contains_key(&opened.session)) =>
            {
                drop(sessions);
                sent_away(&why);
                return None;
            }
            Err(why) => (None, Some(why)),
        };
        // One held with this secret is older than the seal, or the connection
        // would be attached to it.
        let floors = self.floors.lock().unwrap_or_else(PoisonError::into_inner);
        let opened = opened.filter(|opened| match sessions.get(&opened.session) {
            Some(held) => same_secret(held.secret.expose(), opened.secret.expose()),
            None => floors.get(&opened.session).is_none_or(|(floor, _)| opened.version >= *floor),
        });
        drop(floors);
        // It is still its client's one session: no more are held than before,
        // and its frames count on.
        let held = opened.as_ref().and_then(|opened| sessions.get(&opened.session));
        let (client, frames, expires) = if let Some(held) = held {
            (held.client, Arc::clone(&held.frames), held.expires)
        } else {
            let leaving = self.leaving.lock().unwrap_or_else(PoisonError::into_inner);
            let own = client.map_or(0, |client| {
                let held = sessions.values().filter(|handle| handle.client == Some(client));
                held.count() + leaving.of(client)
            });
            let all = sessions.len() + leaving.all;
            drop(leaving);
            if all >= self.max_sessions.load(Ordering::SeqCst)
                || own >= self.max_sessions_per_client.load(Ordering::SeqCst)
            {
                drop(sessions);
                if let Some(why) = unasked {
                    sent_away(&why);
                }
                return None;
            }
            (client, Arc::new(Mutex::new((Instant::now(), 0))), 0)
        };
        let (id, secret, resumed, version, expires) = match opened {
            Some(opened) => (
                opened.session,
                opened.secret,
                Some(LastSeal {
                    state: opened.state,
                    sealed: opened.sealed,
                    version: opened.version,
                    expires: opened.expires,
                }),
                opened.version,
                opened.expires.max(expires),
            ),
            None => (fresh.0, fresh.1, None, 0, 0),
        };
        let issued = Arc::new(AtomicU64::new(version));
        let settled = Arc::new(AtomicU64::new(version));
        let (commands, inbox) = Inbox::new();
        let mut handle = SessionHandle {
            commands,
            detached_at: None,
            secret: secret.clone(),
            client,
            expires,
            attachment: 0,
            line: Arc::default(),
            page: None,
            room: Arc::new(Semaphore::new(MAX_WAITING)),
            issued: Arc::clone(&issued),
            settled: Arc::clone(&settled),
            frames,
        };
        let begun =
            Begun { place: (*arrival.place).clone(), in_browser: arrival.browser.is_some() };
        let joined = handle.attach(&id, arrival);
        let app = Arc::clone(&self.app);
        // Numbers and dates as the page around the session has them.
        let services =
            services.or_locale_service(Arc::new(rustnative_core::i18n::CldrLocale::new()));
        let snapshot = resumed.as_ref().map(|last| last.state.clone());
        let mut sealing = seal.map(|seal| Sealing {
            seal,
            session: id.clone(),
            secret,
            issued,
            settled,
            begun: resumed.is_none(),
            last: resumed,
            expires,
            applied: false,
            unrecorded: None,
        });
        // One thread per session, named for a profiler; the ceilings above
        // bound their number ([`Self::set_max_sessions`]).
        let spawned =
            std::thread::Builder::new().name("rustnative-live".to_owned()).spawn(move || {
                run_session(
                    &*app,
                    services,
                    snapshot,
                    &mut sealing,
                    &Scheduler::new(),
                    inbox,
                    begun,
                );
                if let Some(sealing) = &sealing {
                    sealing.ended();
                }
            });
        if spawned.is_err() {
            return None;
        }
        if let Some(held) = sessions.insert(id, handle) {
            held.line.cut.notify_one();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the session thread may already have stopped, and then the command has nothing to act on"
            )]
            let _ = held.commands.send(Command::Stop);
        }
        drop(sessions);
        if let Some(why) = unasked {
            let what = "a live session starts again without its state";
            Seldom::say(&NOT_RESUMED, what, &why);
        }
        Some(joined)
    }

    /// How long a seal made now lives; none are made without a key.
    fn seal_lifetime(&self) -> Option<Duration> {
        let seal = self.seal.lock().unwrap_or_else(PoisonError::into_inner);
        seal.as_ref().map(|seal| seal.lifetime)
    }

    /// Connection `attachment` is done with session `id`, which waits for the
    /// next one for the grace period; or is let go, when its thread has ended,
    /// or once it has done what it was told and what that began, when its client
    /// is done with it too (`over`). Nothing changes when another connection has
    /// taken the session over.
    fn leave(&self, id: &str, attachment: u64, commands: &mpsc::Sender<Command>, over: bool) {
        let ended = commands.send(Command::Detach(Some(attachment))).is_err() || over;
        let lifetime = self.seal_lifetime();
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(handle) = sessions.get_mut(id).filter(|handle| handle.attachment == attachment)
        else {
            return;
        };
        handle.detached_at = Some(tokio::time::Instant::now());
        if ended {
            let leaving = self.leaving(handle);
            // An error is that it has ended already.
            drop(handle.commands.send(Command::Finish(leaving)));
            if let Some(floor) = lifetime.map(|lifetime| handle.floor(lifetime)) {
                let mut floors = self.floors.lock().unwrap_or_else(PoisonError::into_inner);
                floors.insert(id.to_owned(), floor);
            }
            sessions.remove(id);
        }
        drop(sessions);
        self.reap_in_time();
    }

    /// The session of `handle`, which no client comes to from now on.
    fn leaving(&self, handle: &SessionHandle) -> Leaving {
        let page = handle.page.as_ref();
        let client = handle.client;
        self.leaving.lock().unwrap_or_else(PoisonError::into_inner).add(client);
        Leaving {
            _commands: Arc::clone(&handle.commands),
            until: Instant::now().checked_add(self.grace),
            grace: self.grace,
            page: page.map_or_else(
                || std::any::type_name::<A::Root>().to_owned(),
                |page| page.name.clone(),
            ),
            counts: Arc::new(Counts {
                _place: ConnectionSlot { connections: Arc::clone(&self.leaving), client },
                _work: page.map(|page| (page.work)()),
            }),
        }
    }

    /// Lets each detached session go at the end of its grace period, also
    /// when nobody connects any more: one task for all of them, for as long
    /// as there is one.
    fn reap_in_time(&self) {
        // Without a runtime (one that is going down) it is as late as the next
        // hello.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        if self.reaping.swap(true, Ordering::SeqCst) {
            return;
        }
        let task = Reaping(Weak::clone(&self.own));
        runtime.spawn(async move {
            // The server is not held while this sleeps.
            while let Some(next) = task.0.upgrade().and_then(|server| server.next_to_reap()) {
                tokio::time::sleep_until(next).await;
                if let Some(server) = task.0.upgrade() {
                    server.reap();
                }
            }
        });
    }

    /// When the first detached session is to go. Without one the task of
    /// [`Self::reap_in_time`] is over: said under the lock that the next to
    /// detach is noted under, which so starts another.
    fn next_to_reap(&self) -> Option<tokio::time::Instant> {
        let sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let detached = sessions.values().filter_map(|handle| handle.detached_at);
        // A grace period without an end is none to wait for.
        let next = detached.min().and_then(|first| first.checked_add(self.grace));
        if next.is_none() {
            self.reaping.store(false, Ordering::SeqCst);
        }
        next
    }

    /// Stops sessions detached for the grace period.
    /// The seal that followed a session's last event stays the oldest this
    /// instance opens for it, for as long as its seals live.
    fn reap(&self) {
        let grace = self.grace;
        let lifetime = self.seal_lifetime();
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let mut floors = self.floors.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        floors.retain(|_, (_, until)| *until > now);
        sessions.retain(|id, handle| {
            let expired = handle.detached_at.is_some_and(|at| at.elapsed() >= grace);
            if expired {
                #[expect(clippy::let_underscore_must_use, reason = "the session thread may already have stopped, and then the command has nothing to act on")]
                let _ = handle.commands.send(Command::Stop);
                if let Some(lifetime) = lifetime {
                    floors.insert(id.clone(), handle.floor(lifetime));
                }
            }
            !expired
        });
    }

    /// How many sessions the server holds, with those that nobody comes to any
    /// more (their client has left, or the server was [drained](Self::drain))
    /// and that are not done yet with what a person began there. Of those one
    /// is counted until it has ended, and a drained one until its connection has
    /// too.
    #[must_use]
    pub fn sessions(&self) -> usize {
        self.reap();
        let sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.len() + self.leaving.lock().unwrap_or_else(PoisonError::into_inner).all
    }

    /// Sets the most sessions held at once (default [`DEFAULT_MAX_SESSIONS`]).
    /// A connection that would start one more is closed without a session;
    /// a reconnect to a session the server still holds is always accepted.
    ///
    /// A session whose client has left is one of them until it is done with
    /// what a person began there, the grace period at most: nobody gets work
    /// done for nothing by coming and going.
    ///
    /// Each session has a thread, and one let go after its grace period, or
    /// replaced, keeps its own a little longer: until it is done with what it
    /// is at, and with `seal_snapshots_once` has written its record (some
    /// seconds at most). By so many there may be more threads than `max`.
    pub fn set_max_sessions(&self, max: usize) {
        self.max_sessions.store(max, Ordering::SeqCst);
    }

    /// Sets the most connections served at once (default
    /// [`DEFAULT_MAX_CONNECTIONS`]), counting those still in their handshake
    /// or to send their hello. One more is closed as it arrives.
    pub fn set_max_connections(&self, max: usize) {
        self.max_connections.store(max, Ordering::SeqCst);
    }

    /// Sets the most connections one client address has at once (default
    /// [`DEFAULT_MAX_CONNECTIONS_PER_CLIENT`]), counted alike, so one client
    /// cannot take every place from the rest. One more is closed as it
    /// arrives. A connection whose address is unknown ([`Self::accept`]) is
    /// not counted. Behind a proxy every client has the proxy's address on
    /// this server's own listener: raise this and
    /// [`Self::set_max_sessions_per_client`] there, or mount the server on an
    /// application, which knows its proxies.
    pub fn set_max_connections_per_client(&self, max: usize) {
        self.max_connections_per_client.store(max, Ordering::SeqCst);
    }

    /// A place for one more connection, of `client`; none past a ceiling. It
    /// is asked for as the connection arrives: one that never finishes its
    /// handshake, or never says hello, has one too (`L9-F4`).
    fn admit(&self, client: Option<IpAddr>) -> Option<ConnectionSlot> {
        let client = client.map(client_bucket);
        let mut connections = self.connections.lock().unwrap_or_else(PoisonError::into_inner);
        let own = client.map_or(0, |client| connections.of(client));
        if connections.all >= self.max_connections.load(Ordering::SeqCst)
            || own >= self.max_connections_per_client.load(Ordering::SeqCst)
        {
            return None;
        }
        connections.add(client);
        drop(connections);
        Some(ConnectionSlot { connections: Arc::clone(&self.connections), client })
    }

    /// Sets the most sessions one client address holds at once (default
    /// [`DEFAULT_MAX_SESSIONS_PER_CLIENT`]). A connection that would start
    /// one more is closed without a session; its own reconnects still get
    /// in. A connection whose address is unknown ([`Self::accept`]) is not
    /// counted.
    pub fn set_max_sessions_per_client(&self, max: usize) {
        self.max_sessions_per_client.store(max, Ordering::SeqCst);
    }

    /// The services the sessions that begin from now on render with: the
    /// message catalogues above all, without which a message shows its key.
    /// Give it what the pages have (`ServerApp::page_services`), so that a
    /// session writes what the page around it was served with.
    pub fn set_services(&self, services: Services) {
        *self.services.lock().unwrap_or_else(PoisonError::into_inner) = services;
    }

    /// What was given to [`Self::set_services`].
    fn own_services(&self) -> Services {
        self.services.lock().unwrap_or_else(PoisonError::into_inner).clone()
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
    ///
    /// Nobody is asked who they are: whoever reaches the listener is served
    /// (`docs/sync.md`, "Who is served"). [`Self::mount`] takes a rule.
    pub async fn serve(self: Arc<Self>, listener: tokio::net::TcpListener) {
        use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

        Self::is_public();
        while let Ok((stream, peer)) = crate::listen::accept(&listener).await {
            let Some(slot) = self.admit(Some(peer.ip())) else { continue };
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
                    WriteDeadline::new(stream, WRITE_WINDOW, MIN_SEND_RATE),
                    check,
                    Some(websocket_config()),
                );
                if let Ok(Ok(socket)) = tokio::time::timeout(HELLO_TIMEOUT, handshake).await {
                    server.converse(socket, Some(peer.ip()), None, Some(slot), None).await;
                }
            }));
        }
    }

    /// Runs one connection, `io`, that a listener of the application's own has
    /// upgraded to a WebSocket (it has sent the answer to the handshake, and
    /// read nothing after it), until it closes. The connection has ten seconds
    /// to say hello, and past the connection ceiling it is closed at once. A
    /// client that does not read, or says nothing, is cut off as on this
    /// server's own listener. The client's address is unknown, so the
    /// per-client session ceiling does not count it: prefer
    /// [`Self::accept_from`]. Who they are is for the application to ask
    /// before it calls this, as nobody is asked here.
    pub async fn accept<S>(&self, io: S)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        Self::is_public();
        let slot = self.admit(None);
        let io = WriteDeadline::new(io, WRITE_WINDOW, MIN_SEND_RATE);
        self.converse(websocket(io).await, None, None, slot, None).await;
    }

    /// [`Self::accept`], for a connection from `client`, whose sessions
    /// count against its ceiling ([`Self::set_max_sessions_per_client`]), as
    /// this connection does ([`Self::set_max_connections_per_client`]).
    pub async fn accept_from<S>(&self, io: S, client: IpAddr)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        Self::is_public();
        let slot = self.admit(Some(client));
        let io = WriteDeadline::new(io, WRITE_WINDOW, MIN_SEND_RATE);
        self.converse(websocket(io).await, Some(client), None, slot, None).await;
    }

    /// Runs one connection until it closes, or until another takes its
    /// session; or, without a place for it (`slot`), only closes it. The writes
    /// of `socket` have a deadline: nothing else ends one whose client does not
    /// read. `images` is where a browser gets its images from, on a connection
    /// to an application, and `guest` who the application says is there.
    async fn converse<S>(
        &self,
        socket: WebSocketStream<S>,
        client: Option<IpAddr>,
        images: Option<LiveImages>,
        slot: Option<ConnectionSlot>,
        guest: Option<Guest>,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let Some(_slot) = slot else { return no_place(socket).await };
        // It outlives the socket, for who waits for that.
        let line = Arc::<Line>::default();
        tokio::select! {
            biased;
            // Its session is the other's, or the network is to have failed: it
            // has nothing to be told.
            () = line.cut.notified() => {}
            () = self.serve_session(socket, client, images, guest, &line) => {}
        }
    }

    /// How a page that asks for elements is drawn, if this server can.
    fn browser(&self, options: Value, images: Option<LiveImages>) -> Option<Box<Browser>> {
        let encoding = self.encoding.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
        Some(Box::new(Browser { encoding, options, images }))
    }

    async fn serve_session<S>(
        &self,
        socket: WebSocketStream<S>,
        client: Option<IpAddr>,
        images: Option<LiveImages>,
        guest: Option<Guest>,
        line: &Arc<Line>,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let client = client.map(client_bucket);
        let (mut sink, mut stream) = socket.split();
        let hello = async {
            loop {
                match stream.next().await {
                    Some(Ok(Message::Text(text))) if outdated(&text) => return Some(None),
                    Some(Ok(Message::Text(text))) => {
                        return match serde_json::from_str::<ClientFrame>(&text) {
                            Ok(ClientFrame::Hello {
                                session, secret, sealed, dom, env, ..
                            }) => Some(Some((session, secret.map(Secret::new), sealed, dom, env))),
                            _ => None,
                        };
                    }
                    Some(Ok(_)) => {}
                    _ => return None,
                }
            }
        };
        // A connection that says nothing gives its slot back.
        let Ok(Some(hello)) = tokio::time::timeout(HELLO_TIMEOUT, hello).await else {
            return;
        };
        let Some((session, secret, sealed, dom, env)) = hello else {
            let outdated = said(&ServerFrame::Outdated { protocol: LIVE_PROTOCOL });
            return part(sink, stream, Some(outdated)).await;
        };
        // The answer to the handshake may be old by now, and nothing of a
        // session is looked for on an old one.
        let (mut visit, services, mut ended) = match guest {
            Some(Guest { visit, services, ended }) => (Some(visit), services, Some(ended)),
            None => (None, self.own_services(), None),
        };
        if visit.as_mut().is_some_and(|visit| visit.over(EVENT_CHECK).is_some()) {
            return;
        }
        let every = visit.as_ref().map(|visit| visit.every);
        self.reap();
        // The client's own sealed state goes back as it came: only the instance
        // it moves to opens it.
        let elsewhere = |sealed| {
            let to = self.drain_to.lock().unwrap_or_else(PoisonError::into_inner).clone();
            said(&ServerFrame::Drain {
                to,
                after_ms: 0,
                sealed,
                acknowledged: 0,
                refused: Vec::new(),
            })
        };
        if self.draining.load(Ordering::SeqCst) {
            return part(sink, stream, Some(elsewhere(sealed))).await;
        }
        let attachment = self.next.fetch_add(1, Ordering::SeqCst);
        let browser = dom.and_then(|options| self.browser(options, images));
        let (outbound, mut frames) = async_mpsc::channel(BATCHES);
        let place = Box::new(env.unwrap_or_default());
        let arrival =
            Arrival { attachment, line: Arc::clone(line), outbound, browser, visit, place };
        let secret = claimed(secret, arrival.who());
        // Only state this deployment sealed for this very session and secret
        // becomes a session's state; anything else starts fresh.
        let seal = self.seal.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let opened =
            seal.zip(sealed.as_deref()).zip(session.as_ref().zip(secret.as_ref())).and_then(
                |((seal, sealed), (session, secret))| seal.open(sealed, session, secret.expose()),
            );
        // A resume needs the id and the secret its creator was sent; an id
        // alone, guessed or observed, resumes nothing.
        let held = match session.as_ref().zip(secret.as_ref()) {
            Some((id, secret)) => {
                let offered = opened.as_ref().map(|opened| opened.version);
                let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
                attach_held(&mut sessions, id, secret.expose(), offered, arrival)
            }
            None => Err(arrival),
        };
        let joined = match held {
            Ok(joined) => joined,
            Err(arrival) => self.start_session(opened, client, arrival, services).await,
        };
        let Some(Joined { id, secret, commands, frames: rate, room, alive }) = joined else {
            // The drain began after this hello was read. Or at a ceiling, while
            // its seal cannot be looked up, or behind a later connection: no
            // new thread. The page keeps its server-rendered content and
            // retries later.
            let draining = self.draining.load(Ordering::SeqCst);
            return part(sink, stream, draining.then(|| elsewhere(sealed))).await;
        };
        let mut attached = Attached {
            server: self,
            id: id.clone(),
            attachment,
            commands: Arc::clone(&commands),
            over: false,
        };
        // Its thread has ended (another instance was first, or it panicked):
        // the client comes back, and gets the state its seal has, if it opens.
        if !alive {
            drop(attached);
            return part(sink, stream, None).await;
        }
        let secret = secret.expose().clone();
        let welcome = ServerFrame::Welcome { protocol: LIVE_PROTOCOL, session: id, secret };
        if sink.send(said(&welcome)).await.is_err() {
            return;
        }
        // Until when the client may say nothing, and whether it was asked.
        let quiet = tokio::time::sleep(PING_AFTER);
        tokio::pin!(quiet);
        let mut asked = false;
        // The bytes sent, and those before the last ping that was answered: a
        // ping says how many were sent before it, and its answer repeats it.
        let (mut written, mut read) = (0_u64, 0_u64);
        // When it is asked again who may be here: in time, and when the
        // person's session ends.
        let every = every.map(|every| every.clamp(Duration::from_millis(1), LONGEST_CHECK));
        let due = tokio::time::Instant::now() + every.unwrap_or(LONGEST_CHECK);
        let mut again = tokio::time::interval_at(due, every.unwrap_or(LONGEST_CHECK));
        again.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut end = ended.as_mut().map(|ended| ended());
        'connection: loop {
            tokio::select! {
                // What has arrived first: a client is not silent whose word
                // came while a long write went on.
                biased;
                message = stream.next() => {
                    asked = false;
                    quiet.as_mut().reset(tokio::time::Instant::now() + PING_AFTER);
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
                        // Not one word more is read of it, so it may not hear
                        // this. Its session stays, and tells it what it missed.
                        #[expect(clippy::let_underscore_must_use, reason = "best effort: the peer may already have disconnected, and there is no one left to tell")]
                        let _ = sink.send(Message::Close(None)).await;
                        break;
                    }
                    let text = match message {
                        Some(Ok(Message::Text(text))) => text,
                        // Its last word was that it is done, and not only that
                        // this connection is.
                        Some(Ok(Message::Close(Some(last)))) if last.code == CloseCode::Normal => {
                            attached.over = true;
                            break;
                        }
                        Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                        Some(Ok(Message::Pong(before))) => {
                            if let Ok(before) = before.try_into().map(u64::from_be_bytes) {
                                read = read.max(before.min(written));
                            }
                            continue;
                        }
                        Some(Ok(_)) => continue,
                    };
                    // Nothing more is read while the session is behind.
                    let weight = u32::try_from(text.len()).unwrap_or(u32::MAX);
                    let weight = Arc::clone(&room).acquire_many_owned(weight).await.ok();
                    let command = match serde_json::from_str(&text) {
                        Ok(ClientFrame::Event { event, sequence }) => {
                            Command::Event(Ok(event), sequence, weight)
                        }
                        Ok(ClientFrame::Host(facts)) => Command::Host(facts, weight),
                        Ok(ClientFrame::Hello { .. }) => continue,
                        Err(_) => match unreadable_event(&text) {
                            Some(Unread { sequence, done }) => {
                                Command::Event(Err(done), sequence, weight)
                            }
                            None => continue,
                        },
                    };
                    #[expect(clippy::let_underscore_must_use, reason = "the session thread may already have stopped, and then the command has nothing to act on")]
                    let _ = commands.send(command);
                }
                batch = frames.recv() => {
                    #[expect(clippy::let_underscore_must_use, reason = "the session thread may already have stopped, and then the command has nothing to act on")]
                    let _ = commands.send(Command::Room);
                    for frame in batch.iter().flatten() {
                        let frame = said(frame);
                        written += u64::try_from(frame.len()).unwrap_or(u64::MAX);
                        if sink.send(frame).await.is_err() {
                            break 'connection;
                        }
                    }
                    if batch.is_none() {
                        // The session has said its last, as at a drain. It is
                        // let go first: the client may be back before this ends.
                        drop(attached);
                        return part(sink, stream, None).await;
                    }
                }
                () = async { if let Some(end) = &mut end { end.await } }, if end.is_some() => {
                    // The next one is listened for before this one is asked of.
                    end = ended.as_mut().map(|ended| ended());
                    #[expect(clippy::let_underscore_must_use, reason = "the session thread may already have stopped, and then the command has nothing to act on")]
                    let _ = commands.send(Command::Check);
                }
                _ = again.tick(), if every.is_some() => {
                    #[expect(clippy::let_underscore_must_use, reason = "the session thread may already have stopped, and then the command has nothing to act on")]
                    let _ = commands.send(Command::Check);
                }
                () = &mut quiet => {
                    // The network may be gone without a word of it.
                    let ping = Message::Ping(written.to_be_bytes().to_vec());
                    if asked || sink.send(ping).await.is_err() {
                        break;
                    }
                    asked = true;
                    let within = answer_within(written - read);
                    quiet.as_mut().reset(tokio::time::Instant::now() + within);
                }
            }
        }
    }

    /// Drops every connection (as a network failure would); the sessions
    /// stay for the grace period.
    pub fn drop_connections(&self) {
        for handle in self.sessions.lock().unwrap_or_else(PoisonError::into_inner).values() {
            // A failure takes leave of nobody.
            handle.line.cut.notify_one();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the session thread may already have stopped, and then the command has nothing to act on"
            )]
            let _ = handle.commands.send(Command::Detach(None));
        }
    }

    /// The addresses of the deployment's instances, which [`drain`](Self::drain)
    /// may send clients to: `ws://` or `wss://`, the host and the port. Say it
    /// at the start, with the list its native clients have
    /// ([`LiveConnect::instances`]); it takes the place of the one before.
    ///
    /// # Errors
    ///
    /// One of them is no such address. The list stays as it was.
    pub fn instances<I: Into<String>>(
        &self,
        addresses: impl IntoIterator<Item = I>,
    ) -> Result<(), DrainError> {
        let addresses: Vec<String> = addresses.into_iter().map(Into::into).collect();
        for address in &addresses {
            among(address, &addresses)?;
        }
        *self.instances.lock().unwrap_or_else(PoisonError::into_inner) = addresses;
        Ok(())
    }

    /// Drains the instance for a deploy: every session is sent its state
    /// and told to reconnect to `to` after `after`, and stops; new
    /// connections are sent there too. An empty `to` is the address a client
    /// has, as where a load balancer knows which instances are left. Any other
    /// is one of the [`instances`](Self::instances), at whatever path.
    ///
    /// A page stays at its own origin, wherever that leads: of a `to` with its
    /// host and port it takes the path and the query, where its session begins
    /// anew, as it is of its address ([`LiveServer::mount`]): name the path, or
    /// it asks at `/`. For any other `to` it asks again where it was. A live
    /// part of a page ([`LiveRoute::live`]) stays at its page's address. To
    /// move pages to another instance with their sessions, let what is in front
    /// of them do it.
    ///
    /// A [`LiveClient`] takes its session, and who the person is, only to
    /// addresses that its application named ([`LiveConnect::instances`]). It
    /// gives up ([`LiveClient::failed`]) at a `ws://` address if it came by
    /// `wss://`, or if that is another machine than its own.
    ///
    /// What a person had begun in a session goes on here to its end, for the
    /// grace period at most. And each connection stays until its client has heard
    /// where to go and closed it, for ten seconds at most once that is sent,
    /// however long `after` is: who has heard waits by themselves.
    ///
    /// An application the server is mounted on waits for both when it is told to
    /// shut down (`AppService::serve`), within `Security::shutdown_grace`: that
    /// may be right after this, if its runtime goes on until `serve` returns. **On
    /// a listener of its own, let the process go on until
    /// [`sessions`](Self::sessions) is 0, for a minute at most.** What was queued
    /// for a client goes first, and one that does not read holds that up for 30 s;
    /// one that reads slowly can take longer than the minute, and so can what a
    /// person had begun.
    ///
    /// A process that ends sooner can leave a client without its new seal and the
    /// address. It tries again where it was, with the seal it had, and if nothing
    /// has happened for longer than that is good, the session's state is lost.
    ///
    /// # Errors
    ///
    /// `to` is not among the instances. Nothing is drained then: the server
    /// goes on.
    ///
    /// With `seal_snapshots_once` each session whose client did something then
    /// writes one record, in the queue of the database's writers. Of
    /// thousands of sessions some may not get their turn in the five to ten
    /// seconds they try: that is logged, and an older seal of such a session still
    /// opens, once. Meanwhile the application's own `Db::blocking_writer` calls may
    /// meet their limit. Nothing waits for these records: give the process
    /// some seconds before it exits.
    pub fn drain(&self, to: &str, after: Duration) -> Result<(), DrainError> {
        if !to.is_empty() {
            among(to, &self.instances.lock().unwrap_or_else(PoisonError::into_inner))?;
        }
        // Where to go first: whoever finds the instance draining says it.
        to.clone_into(&mut self.drain_to.lock().unwrap_or_else(PoisonError::into_inner));
        self.draining.store(true, Ordering::SeqCst);
        let after_ms = u64::try_from(after.as_millis()).unwrap_or(u64::MAX);
        for (_, handle) in self.sessions.lock().unwrap_or_else(PoisonError::into_inner).drain() {
            let leaving = self.leaving(&handle);
            // Without a connection nobody else has the line, and this goes with
            // the handle.
            *handle.line.counts.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(Arc::clone(&leaving.counts));
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the session thread may already have stopped, and then the command has nothing to act on"
            )]
            let _ = handle.commands.send(Command::Drain(to.to_owned(), after_ms, leaving));
        }
        Ok(())
    }

    /// The state of session `id`, as a snapshot.
    pub async fn snapshot(&self, id: &str) -> Option<Value> {
        let commands = Arc::clone(
            &self.sessions.lock().unwrap_or_else(PoisonError::into_inner).get(id)?.commands,
        );
        let (reply, answer) = oneshot::channel();
        commands.send(Command::Snapshot(reply)).ok()?;
        answer.await.ok().flatten()
    }
}

/// The client side: one connection, kept up for as long as there is a clone of
/// this. When the last one goes, what was done here is sent if the connection
/// is up, and the connection and its session on the server end: that session
/// once it is done with what was begun there. A wait of [`now`](Self::now) is
/// no clone, and ends with it.
///
/// What was done last is not sent, and lost, where the connection is not up:
///
/// - also between two servers, for as long as one that is
///   [drained](LiveServer::drain) has the client wait before it goes to the
///   next;
/// - where the runtime the client was made on ends with it, as when a program
///   exits: a task of that runtime sends it, so keep the runtime a moment
///   longer.
///
/// And what is sent last is lost where the server cannot take it just then (its
/// database is away, with `seal_snapshots_once`), as nobody is there to send it
/// again. Wait until [`Seen::settled`] before the client goes, where that
/// matters.
///
/// Migration (2026-12): the connection of a client that was dropped went on for
/// ever. Keep the client for as long as something shows it, as [`RemoteView`]
/// does.
///
/// Migration (2027-01): [`connect`](Self::connect) and
/// [`connect_as`](Self::connect_as) give a `Result`. An address on another
/// machine needs `wss://` and [`LiveConnect::over`], or
/// [`LiveConnect::allow_plain_http`]; it was connected to without encryption,
/// or never. Who [drains](LiveServer::drain) to another address names it in
/// [`LiveConnect::instances`], or its clients start afresh there.
#[derive(Clone)]
pub struct LiveClient {
    inner: Arc<ClientInner>,
    /// Its going tells the connection.
    _open: Arc<oneshot::Sender<()>>,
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
    /// Whether `tree` is of the session before this one, which has sent none
    /// yet: what is done on it is for neither. Only a Welcome says so.
    outlived: bool,
    /// Where nodes of `tree` draw the text being typed.
    carets: Arc<Carets>,
    /// How often the session asked for the keyboard, and for which node last,
    /// until the person moves it.
    asked: (u64, Option<String>),
    acknowledged: u64,
    session: Option<String>,
    /// The session's secret, which a resume presents.
    secret: Option<Secret<String>>,
    /// Shared with each look at it ([`Seen`]): it is as large as the
    /// application makes it.
    snapshot: Option<Arc<Value>>,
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
    /// How many the session took and gave to no component.
    undelivered: u64,
    /// Since when servers have said that they do not speak this client's
    /// version of the wire, and whether that is to be told.
    outdated: Option<(tokio::time::Instant, bool)>,
    /// What the host says of itself, and where the focus is; none until one
    /// of them was said.
    host: Option<HostFacts>,
    /// What this connection was not told of them yet, oldest first: every
    /// move of the focus, with the last event before it, and the sizes of
    /// the time until the next one. Each is sent after
    /// that event, so the session hears a field's last text, then that the
    /// focus left it, then the click that took it.
    moves: Vec<(u64, HostFacts)>,
    /// The last event before they changed last.
    host_after: u64,
    /// The last event that was sent on any connection, whether or not it
    /// arrived.
    told: u64,
    /// The nodes the session reads the size of, by wire key.
    watched: Vec<String>,
    /// What the server answered who may not see the session.
    denied: Option<u16>,
    /// Why there will be no connection any more.
    failed: Option<LiveError>,
}

/// How it goes to connect.
#[derive(Default)]
struct Trying {
    /// How often it was tried since a server last had this client.
    tries: u32,
    /// What the application's own stream said last.
    trouble: Option<String>,
}

impl ClientInner {
    /// Changes the state, and tells whoever waits.
    fn change(&self, change: impl FnOnce(&mut ClientState)) {
        change(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
        self.changed.send_modify(|version| *version += 1);
    }

    /// There will be no connection any more.
    fn fail(&self, error: LiveError) {
        rustnative_core::log::error(&format!("rustnative-sync: {error}"));
        self.change(|state| {
            state.connected = false;
            state.failed = Some(error);
        });
    }

    /// The server at `target` does not let the client in, and says `status`.
    fn not_let_in(&self, status: u16, target: &Target) {
        if target.known {
            self.change(|state| state.deny(status));
        } else {
            // It was not told who the person is, so that says nothing of them.
            self.fail(LiveError::Unnamed { origin: target.origin.clone() });
        }
    }

    /// Connects to `target`, however often that takes. None once the client is
    /// `gone`, or there will be no connection.
    async fn reach(
        &self,
        how: &LiveConnect,
        target: &Target,
        trying: &mut Trying,
        gone: &mut oneshot::Receiver<()>,
    ) -> Option<Socket> {
        loop {
            let connecting = tokio::time::timeout(HELLO_TIMEOUT, how.dial(target));
            match unless(gone, connecting).await? {
                Ok(Ok(socket)) => {
                    trying.trouble = None;
                    return Some(socket);
                }
                Ok(Err(Unreached::Denied(status))) => {
                    self.not_let_in(status, target);
                    return None;
                }
                Ok(Err(Unreached::Ends(error))) => {
                    self.fail(error);
                    return None;
                }
                // Once: it is asked again for as long as that lasts.
                Ok(Err(Unreached::Trouble(why))) if trying.trouble.as_ref() != Some(&why) => {
                    rustnative_core::log::error(&format!(
                        "rustnative-sync: a live client could not reach {}, and tries again: {why}",
                        target.origin
                    ));
                    trying.trouble = Some(why);
                }
                Ok(Err(Unreached::Trouble(_) | Unreached::Away)) | Err(_) => {}
            }
            unless(gone, tokio::time::sleep(retry_after(&mut trying.tries))).await?;
        }
    }
}

/// The most events a client keeps for a server that has not answered them
/// (`L7-F16`): what it sends at once after a reconnect, which so stays under
/// [`MAX_CLIENT_FRAMES_PER_SECOND`].
pub const MAX_UNACKNOWLEDGED: usize = 128;

/// The most moves of the focus a client keeps while it has no connection:
/// past it the one before the last is not told.
const MAX_MOVES: usize = 64;

/// How long servers of an earlier build may be all there is, as in a rolling
/// deploy, before a client says so; the browser runtime has the same.
const OUTDATED_AFTER: Duration = Duration::from_secs(60);

/// How long a client waits before it asks again after
/// [`ServerFrame::Outdated`].
const OUTDATED_RETRY: Duration = Duration::from_secs(5);

/// The most bytes of text a client joins into one event.
const MAX_JOINED: usize = 4096;

/// Where nodes draw the text being typed, by the wire key of each.
type Carets = BTreeMap<String, rustnative_core::Rect>;

/// Whether `tree` has a node `key`.
fn has(tree: &WireNode, key: &str) -> bool {
    tree.key == key
        || matches!(
            &tree.content,
            WireKind::Column { children, .. } | WireKind::Row { children, .. }
                if children.iter().any(|child| has(child, key))
        )
}

impl ClientState {
    /// Shows `tree`. A caret goes with its node: one that comes back is a new
    /// one, for the session too.
    fn show(&mut self, tree: WireNode) {
        if self.carets.keys().any(|key| !has(&tree, key)) {
            Arc::make_mut(&mut self.carets).retain(|key, _| has(&tree, key));
        }
        self.tree = Some(tree);
        self.outlived = false;
    }

    /// The caret of node `target` is at `area`.
    fn caret(&mut self, target: String, (left, top, width, height): (i32, i32, i32, i32)) {
        // A tree may have been cut above it.
        if self.tree.as_ref().is_some_and(|tree| has(tree, &target)) {
            let area = rustnative_core::Rect::new(left, top, width, height);
            Arc::make_mut(&mut self.carets).insert(target, area);
        }
    }

    /// The session asks for the keyboard at `target`, which was at `from` then.
    fn focus(&mut self, target: String, from: Option<&str>) {
        let shown = |key: &&str| self.tree.as_ref().is_some_and(|tree| has(tree, key));
        // The host may not have said yet that the node it was at is gone.
        let at = self.host.as_ref().and_then(|facts| facts.focused.as_deref()).filter(shown);
        if at == from {
            self.asked = (self.asked.0 + 1, Some(target));
        }
    }

    /// The server says which session this connection is. Another than the
    /// one before is a fresh start (this one was gone, and no sealed state
    /// of it was accepted): what was done in the old one is not done to it, and
    /// its sealed state, which opens with it alone, goes no further. So it is
    /// with a server that was not told of the old one (not `own`), whatever it
    /// calls this one.
    fn welcome(&mut self, session: String, secret: String, own: bool) {
        if self.session.as_ref().is_some_and(|before| !own || *before != session) {
            self.sealed = None;
            self.unacknowledged.clear();
            self.waiting.clear();
            self.moves.clear();
            self.carets = Arc::default();
            // None of those is left to answer, whatever that server said.
            self.acknowledged = self.sequence;
            self.outlived = self.tree.is_some();
        }
        self.session = Some(session);
        self.secret = Some(Secret::new(secret));
        self.connected = true;
        self.outdated = None;
        self.sent = 0;
        // Its tree may be a new one.
        if self.moves.is_empty() {
            self.moves.extend(self.host.clone().map(|facts| (self.host_after, facts)));
        }
    }

    /// A server speaks only `protocol` of this wire. One of an earlier build
    /// is on its way out: that is told only once it has lasted.
    fn outdated(&mut self, protocol: u32) {
        let now = tokio::time::Instant::now();
        let (since, told) = self.outdated.unwrap_or((now, false));
        let told = told || protocol > LIVE_PROTOCOL || now - since >= OUTDATED_AFTER;
        self.outdated = Some((since, told));
    }

    /// What a connection begins with: what opens the session only if `own`.
    fn hello(&self, own: bool) -> ClientFrame {
        ClientFrame::Hello {
            protocol: LIVE_PROTOCOL,
            session: self.session.clone().filter(|_| own),
            secret: self.secret.as_ref().filter(|_| own).map(|secret| secret.expose().clone()),
            sealed: self.sealed.clone().filter(|_| own),
            dom: None,
            env: None,
        }
    }

    fn ended(&self) -> Option<WhyEnded> {
        let failed = self.failed.clone().map(WhyEnded::Failed);
        self.denied.map(WhyEnded::Denied).or(failed)
    }

    /// The person may not see the session, or not any more: nothing of it
    /// stays, nor of what they did in it.
    fn deny(&mut self, status: u16) {
        *self = Self {
            denied: Some(status),
            refused: self.refused,
            undelivered: self.undelivered,
            ..Self::default()
        };
    }

    /// Changes the host facts; whether that changed anything.
    fn host(&mut self, change: impl FnOnce(&mut HostFacts)) -> bool {
        // The window's size until the host reports one: of the size class a
        // session's tree has without any.
        let before = self.host.clone();
        let facts = self.host.get_or_insert_with(|| HostFacts {
            viewport: (600, 600),
            safe_area: (0, 0, 0, 0),
            sizes: Vec::new(),
            focused: None,
            traits: WireTraits::default(),
        });
        change(facts);
        let facts = facts.clone();
        if before.as_ref() == Some(&facts) {
            return false;
        }
        if before.and_then(|facts| facts.focused) != facts.focused {
            self.asked.1 = None;
        }
        self.host_after = self.sequence;
        match self.moves.last_mut() {
            // A change that moves no focus is told with the last move: sizes
            // have no place among the events, and would push out the moves
            // that are kept.
            Some((_, last)) if last.focused == facts.focused => *last = facts,
            _ => {
                if self.moves.len() == MAX_MOVES {
                    self.moves.pop();
                }
                self.moves.push((self.host_after, facts));
            }
        }
        true
    }

    /// Takes what a frame answers.
    fn answer(&mut self, Answer { acknowledged, snapshot, sealed, refused }: Answer) {
        self.snapshot = snapshot.map(Arc::new);
        if sealed.is_some() {
            self.sealed = sealed;
        }
        self.acknowledge(acknowledged, &refused);
    }

    /// The server has done what was done up to `acknowledged`, but gave those
    /// in `refused` to no component: there is room for what waited.
    fn acknowledge(&mut self, acknowledged: u64, refused: &[u64]) {
        // One that is not kept any more was told of before.
        let undelivered =
            self.unacknowledged.iter().filter(|(sequence, _)| refused.contains(sequence)).count();
        self.undelivered += undelivered as u64;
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
        // What a list shows is no act of the person's: this session has to know.
        let shows = matches!(event, WireEvent::VisibleRangeChanged { .. });
        if self.failed.is_some() || (self.outlived && !shows) {
            self.refused += 1;
            return;
        }
        if self.denied.is_some() || self.join(&event) {
            return;
        }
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
                    WireEvent::Composition { target, .. } => format!("text for {target}"),
                    _ => "a key".to_owned(),
                };
                rustnative_core::log::error(&format!(
                    "rustnative-sync: refused {what}: the server has not answered \
                     {MAX_UNACKNOWLEDGED} events"
                ));
            }
        }
    }

    /// What the event `back` from the last one says of text in `node`, if no
    /// connection was given it.
    fn untold(&mut self, node: &str, back: usize) -> Option<(u64, &mut WireComposition)> {
        match self.unacknowledged.iter_mut().nth_back(back)? {
            (sequence, WireEvent::Composition { target, composition })
                if *sequence > self.told && target == node =>
            {
                Some((*sequence, composition))
            }
            _ => None,
        }
    }

    /// Takes `event` into the text before it, which no connection was given;
    /// whether nothing of it is left to send. What is typed or composed while
    /// the server is away is one event for each stay in a node, and not one
    /// for each letter:
    ///
    /// - of a composition the session has not heard begin, it is told only
    ///   what came of it, and of one that goes on only how it is now;
    /// - text is added to text, if no move of the focus parts them.
    fn join(&mut self, event: &WireEvent) -> bool {
        let WireEvent::Composition { target, composition } = event else { return false };
        let updated = matches!(self.untold(target, 0), Some((_, WireComposition::Updated { .. })));
        let open = usize::from(updated);
        let begun = matches!(self.untold(target, open), Some((_, WireComposition::Started)));
        let (gone, more) = match composition {
            WireComposition::Started => return false,
            WireComposition::Updated { .. } => (open, ""),
            WireComposition::Cancelled => (if begun { open + 1 } else { 0 }, ""),
            WireComposition::Committed { text } => {
                (if begun { open + 1 } else { 0 }, text.as_str())
            }
        };
        self.unacknowledged.truncate(self.unacknowledged.len() - gone);
        if more.is_empty() {
            // One that came to nothing, and that nobody heard begin.
            return begun && !matches!(composition, WireComposition::Updated { .. });
        }
        let left = self
            .moves
            .iter()
            .rfind(|(_, facts)| facts.focused.as_ref() != Some(target))
            .map_or(0, |(after, _)| *after);
        match self.untold(target, 0) {
            Some((sequence, WireComposition::Committed { text }))
                if sequence > left && !text.is_empty() && text.len() + more.len() < MAX_JOINED =>
            {
                text.push_str(more);
                true
            }
            _ => false,
        }
    }

    /// The events not yet sent on this connection, and the changes of the
    /// host facts among them.
    fn unsent(&mut self) -> Vec<ClientFrame> {
        let sent = std::mem::replace(&mut self.sent, self.sequence);
        self.told = self.sequence;
        let mut moves = std::mem::take(&mut self.moves).into_iter().peekable();
        let mut frames = Vec::new();
        for (sequence, event) in self.unacknowledged.iter().filter(|(sequence, _)| *sequence > sent)
        {
            while let Some((_, facts)) = moves.next_if(|(after, _)| after < sequence) {
                frames.push(ClientFrame::Host(facts));
            }
            frames.push(ClientFrame::Event { event: event.clone(), sequence: *sequence });
        }
        frames.extend(moves.map(|(_, facts)| ClientFrame::Host(facts)));
        frames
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

    /// The latest tree, with local echoes applied.
    fn view(&self) -> Option<Node> {
        let mut tree = self.tree.clone()?;
        for event in self.values() {
            echo(&mut tree, event);
        }
        Some(tree.into_node())
    }

    /// Whether the server has done all that was done here.
    fn is_settled(&self) -> bool {
        self.unacknowledged.is_empty() && self.waiting.is_empty()
    }
}

impl LiveClient {
    /// Connects to `url` and keeps the connection up, on the current tokio
    /// runtime, as somebody who is not signed in: `ws://` and this machine
    /// (`ws://127.0.0.1:8095`). To another machine the connection is encrypted,
    /// by a stream the application brings: [`LiveConnect::over`].
    ///
    /// # Errors
    ///
    /// The address can never work ([`LiveError`]). Nothing was sent then. That
    /// the server is not there is no error: the client tries again.
    pub fn connect(url: &str) -> Result<Self, LiveError> {
        LiveConnect::to(url).connect()
    }

    /// As [`connect`](Self::connect), with the headers `who` gives, which say
    /// who the person is ([`LiveConnect::signed_in`]).
    ///
    /// Whom the server does not let in, or not any more, is not connected
    /// again: [`denied`](Self::denied) says so, and nothing of the session
    /// stays here. Make another client once they have signed in.
    ///
    /// # Errors
    ///
    /// Those of [`connect`](Self::connect).
    pub fn connect_as(
        url: &str,
        who: impl Fn() -> Vec<(String, String)> + Send + Sync + 'static,
    ) -> Result<Self, LiveError> {
        LiveConnect::to(url).signed_in(who).connect()
    }

    /// The client of `how`, which found `target` in its address.
    fn begin(how: LiveConnect, target: Target) -> Self {
        let inner = Arc::new(ClientInner {
            state: Mutex::new(ClientState::default()),
            changed: watch::channel(0).0,
            unsent: Notify::new(),
        });
        let (open, gone) = oneshot::channel();
        tokio::spawn(catch_async(Self::maintain(Arc::clone(&inner), how, target, gone)));
        Self { inner, _open: Arc::new(open) }
    }

    async fn maintain(
        inner: Arc<ClientInner>,
        how: LiveConnect,
        mut target: Target,
        mut gone: oneshot::Receiver<()>,
    ) {
        use tokio_tungstenite::tungstenite::Error;

        let mut trying = Trying::default();
        // Which address gave the session its secret, and whether it is one of
        // the application's.
        let mut given: Option<(String, bool)> = None;
        // The last address that was said to be none of the application's.
        let mut unnamed = None;
        loop {
            let Some(socket) = inner.reach(&how, &target, &mut trying, &mut gone).await else {
                return;
            };
            let (mut sink, mut stream) = socket.split();
            // What opens the session is for the one that gave it, and among the
            // application's own servers for each. They do not get one that
            // another gave: it could be somebody else's, who then sees what is
            // done in it.
            let own = given
                .as_ref()
                .is_none_or(|(origin, known)| *origin == target.origin || (*known && target.known));
            let hello = inner.state.lock().unwrap_or_else(PoisonError::into_inner).hello(own);
            // The bytes sent since something was heard, and the most that one
            // message had: on a slow line the server's word comes behind those
            // before it. What the first brings, nobody knows.
            let mut unheard = 0;
            let mut largest = u64::MAX;
            let quiet = tokio::time::sleep(PING_AFTER);
            tokio::pin!(quiet);
            let mut asked = false;
            let hello = Message::Text(serde_json::to_string(&hello).unwrap_or_default());
            // One it does not get ends the connection below.
            let mut lost = !in_time(&mut sink, hello, &mut unheard).await;
            let mut redirect = None;
            // Events wait for the server to say which session this is.
            let mut welcomed = false;
            let mut outdated = false;
            while !lost {
                tokio::select! {
                    _ = &mut gone => {
                        let frames = if welcomed {
                            inner.state.lock().unwrap_or_else(PoisonError::into_inner).unsent()
                        } else {
                            Vec::new()
                        };
                        let farewell = async {
                            for frame in frames {
                                let frame = serde_json::to_string(&frame).unwrap_or_default();
                                sink.send(Message::Text(frame)).await?;
                            }
                            let done = CloseFrame { code: CloseCode::Normal, reason: "".into() };
                            sink.send(Message::Close(Some(done))).await?;
                            // Until the server has it all.
                            while stream.next().await.is_some_and(|frame| frame.is_ok()) {}
                            Ok::<_, Error>(())
                        };
                        drop(tokio::time::timeout(HELLO_TIMEOUT, farewell).await);
                        return;
                    }
                    () = inner.unsent.notified(), if welcomed => {
                        let frames = inner.state.lock().unwrap_or_else(PoisonError::into_inner).unsent();
                        for frame in frames {
                            let frame = serde_json::to_string(&frame).unwrap_or_default();
                            if !in_time(&mut sink, Message::Text(frame), &mut unheard).await {
                                lost = true;
                                break;
                            }
                        }
                    }
                    // The network may be gone without a word of it, and what is
                    // sent then is taken all the same.
                    () = &mut quiet => {
                        if asked || !in_time(&mut sink, Message::Ping(Vec::new()), &mut unheard).await {
                            break;
                        }
                        asked = true;
                        let within = answer_within(unheard.saturating_add(largest));
                        quiet.as_mut().reset(tokio::time::Instant::now() + within);
                    }
                    message = stream.next() => {
                        if let Some(Ok(message)) = &message {
                            let heard = u64::try_from(message.len()).unwrap_or(u64::MAX);
                            if welcomed && message.is_text() {
                                largest = if largest == u64::MAX { heard } else { largest.max(heard) };
                            }
                            (unheard, asked) = (0, false);
                            quiet.as_mut().reset(tokio::time::Instant::now() + PING_AFTER);
                        }
                        let Some(Ok(Message::Text(text))) = message else {
                            if matches!(message, Some(Ok(_))) { continue; }
                            break;
                        };
                        match serde_json::from_str::<ServerFrame>(&text) {
                            Ok(ServerFrame::Welcome { session, secret, .. }) => {
                                // Every event not yet acknowledged is unsent
                                // on this connection.
                                inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .welcome(session, secret, own);
                                inner.changed.send_modify(|version| *version += 1);
                                given = Some((target.origin.clone(), target.known));
                                welcomed = true;
                                trying.tries = 0;
                                inner.unsent.notify_one();
                            }
                            Ok(ServerFrame::Denied { status }) => {
                                inner.not_let_in(status, &target);
                                return;
                            }
                            // What was done is kept, for a server that does.
                            Ok(ServerFrame::Outdated { protocol }) => {
                                inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .outdated(protocol);
                                outdated = true;
                                break;
                            }
                            // Of no session of this client's: what is on the
                            // screen, and what was done on it, is another's.
                            Ok(
                                ServerFrame::Tree { .. }
                                | ServerFrame::Acknowledged { .. }
                                | ServerFrame::Watch { .. }
                                | ServerFrame::Caret { .. }
                                | ServerFrame::Focus { .. },
                            )
                            | Err(_)
                                if !welcomed => {}
                            Ok(ServerFrame::Tree { tree, acknowledged, snapshot, sealed, refused }) => {
                                {
                                    let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                                    state.show(*tree);
                                    state.answer(Answer { acknowledged, snapshot, sealed, refused });
                                }
                                inner.unsent.notify_one();
                                inner.changed.send_modify(|version| *version += 1);
                            }
                            Ok(ServerFrame::Acknowledged { acknowledged, snapshot, sealed, refused }) => {
                                inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .answer(Answer { acknowledged, snapshot, sealed, refused });
                                inner.unsent.notify_one();
                                inner.changed.send_modify(|version| *version += 1);
                            }
                            Ok(ServerFrame::Drain { to, after_ms, sealed, acknowledged, refused }) => {
                                // One that had no session of it only says
                                // where to go.
                                if welcomed {
                                    let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                                    // The session and secret stay: the
                                    // sealed state opens only with them.
                                    if sealed.is_some() {
                                        state.sealed = sealed;
                                    }
                                    // The sealed state includes these; the
                                    // new instance must not apply them again.
                                    state.acknowledge(acknowledged, &refused);
                                }
                                // It has heard all of this one, which may wait
                                // for that before it stops.
                                drop((sink, stream));
                                let pause = tokio::time::sleep(Duration::from_millis(after_ms));
                                if unless(&mut gone, pause).await.is_none() {
                                    return;
                                }
                                redirect = (!to.is_empty()).then_some(to);
                                break;
                            }
                            Ok(ServerFrame::Watch { keys }) => {
                                inner.state.lock().unwrap_or_else(PoisonError::into_inner).watched = keys;
                                inner.changed.send_modify(|version| *version += 1);
                            }
                            Ok(ServerFrame::Caret { target, area }) => {
                                inner.change(|state| state.caret(target, area));
                            }
                            Ok(ServerFrame::Focus { target, from }) => {
                                inner.change(|state| state.focus(target, from.as_deref()));
                            }
                            // This client never asks for elements, and a native
                            // client's keys reach the server as they are.
                            Ok(ServerFrame::Dom { .. } | ServerFrame::Shortcuts { .. }) => {}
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
                target = match how.sent_on(&target, to) {
                    Ok(target) => target,
                    Err(error) => {
                        inner.fail(error);
                        return;
                    }
                };
                if !target.known && unnamed.as_ref() != Some(&target.origin) {
                    target.say_that_it_is_unnamed();
                    unnamed = Some(target.origin.clone());
                }
                // One that had this client said how long to wait. Another only
                // sends it on, and there may be no end of that.
                if welcomed {
                    continue;
                }
            }
            let pause = if outdated { OUTDATED_RETRY } else { retry_after(&mut trying.tries) };
            if unless(&mut gone, tokio::time::sleep(pause)).await.is_none() {
                return;
            }
        }
    }

    /// Sends a client event; a control's new value shows locally at once.
    /// With [`MAX_UNACKNOWLEDGED`] events the server has not answered, the
    /// last value of each control waits for room, and anything else done (a
    /// click) is refused: [`refused`](Self::refused) counts it.
    ///
    /// [`Event::FocusGained`] and [`Event::FocusLost`] go too: the session's
    /// components hear them, in their place among the events.
    pub fn send(&self, event: &Event) {
        if let Event::FocusGained { target } | Event::FocusLost { target } = event {
            let target = rustnative_core::wire::arrived_key(*target);
            let gained = matches!(event, Event::FocusGained { .. });
            self.host(|facts| {
                if gained {
                    facts.focused = target;
                } else if facts.focused == target {
                    facts.focused = None;
                }
            });
            return;
        }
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

    fn host(&self, change: impl FnOnce(&mut HostFacts)) {
        if self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).host(change) {
            self.inner.unsent.notify_one();
        }
    }

    /// Tells the session what only the host of this client knows: the
    /// window's width and height, the insets of its safe area (top, end,
    /// bottom, start), and the laid-out size of each node of
    /// [`watched`](Self::watched), by its key there. Call it when one of
    /// them changes; what the session knows already is not sent again.
    ///
    /// Until it is called the session's window is of the medium size class
    /// with no insets, and no node has a size.
    pub fn report_host(
        &self,
        viewport: (u32, u32),
        safe_area: (i32, i32, i32, i32),
        sizes: Vec<(String, u32, u32)>,
    ) {
        self.host(|facts| {
            let focused = facts.focused.take();
            let traits = WireTraits { width: Some(viewport.0), ..WireTraits::default() };
            *facts = HostFacts { viewport, safe_area, sizes, focused, traits };
        });
    }

    /// The nodes whose laid-out size the session reads, by wire key:
    /// [`rustnative_core::wire::arrived_key`] is the key of a node of
    /// [`view`](Self::view). The wait of [`now`](Self::now) ends when they
    /// change.
    #[must_use]
    pub fn watched(&self) -> Vec<String> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).watched.clone()
    }

    /// How many events were refused since the client connected, because the
    /// server had not answered [`MAX_UNACKNOWLEDGED`] before them, or because
    /// they were done on the screen of a session that is over, before the next
    /// one had sent its own. Nothing on screen says so, so an application
    /// should, when this grows: the wait of [`now`](Self::now) ends then too.
    #[must_use]
    pub fn refused(&self) -> u64 {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).refused
    }

    /// How many events the session took and gave to no component since the
    /// client connected, as a click on a button that was gone by then. Nothing
    /// on screen says so, as of [`refused`](Self::refused), and the wait of
    /// [`now`](Self::now) ends then too. Only what a person did is counted.
    #[must_use]
    pub fn undelivered(&self) -> u64 {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).undelivered
    }

    /// Whether this client is of another build than its servers, which do not
    /// speak its version of the wire ([`LIVE_PROTOCOL`]): the application
    /// should offer an update. It is said at once of an older client, and of a
    /// newer one after a minute, since a deploy may still be going on. The
    /// client goes on asking, keeps what was done, and says no again once a
    /// server has welcomed it. The wait of [`now`](Self::now) ends when this
    /// changes.
    #[must_use]
    pub fn is_outdated(&self) -> bool {
        let state = self.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.outdated.is_some_and(|(_, told)| told)
    }

    /// What the server answered whom it does not let in, or not any more:
    /// `401` where they should sign in, `403` where that is no use. The view
    /// and the snapshot are gone then, what is done here goes nowhere, and the
    /// client does not ask again. The wait of [`now`](Self::now) ends when this
    /// changes.
    #[must_use]
    pub fn denied(&self) -> Option<u16> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).denied
    }

    /// Why the client gave up, if it did: a server that drained sent it to an
    /// address that can never work, or to one that the application did not name
    /// and that does not let it in, or the application's own stream refused
    /// ([`LiveError`] says what is only tried again). What was shown
    /// stays, but what is done here goes nowhere, and is counted by
    /// [`refused`](Self::refused). The wait of [`now`](Self::now) ends when this
    /// changes.
    #[must_use]
    pub fn failed(&self) -> Option<LiveError> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).failed.clone()
    }

    /// The latest tree, with local echoes applied.
    #[must_use]
    pub fn view(&self) -> Option<Node> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).view()
    }

    /// Whether the connection is up. One that is gone without a word of it is
    /// noticed after about a minute, when the server has not answered a ping;
    /// after a large tree a little later, as a slow line may still bring it.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).connected
    }

    /// The session's id.
    #[must_use]
    pub fn session(&self) -> Option<String> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).session.clone()
    }

    /// What there is at this moment, and the wait for what comes after it.
    ///
    /// The two come together because they belong together: a frame that
    /// arrives between a look and the start of a wait would be shown by
    /// neither. Look again when the wait is over, by calling this again.
    ///
    /// Migration (2026-12): this is in place of `changed`, which counted from
    /// the first poll of its future and so missed what came before that:
    /// `let (seen, changed) = client.now();`, then show `seen` and await
    /// `changed`.
    pub fn now(&self) -> (Seen, impl Future<Output = ()> + Send + use<>) {
        // One lock over both. Whatever changes the state takes it too, and
        // tells of the change after that: to this receiver, if the change is
        // not in what is seen here.
        let state = self.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut receiver = self.inner.changed.subscribe();
        let seen = Seen {
            view: state.view(),
            snapshot: state.snapshot.clone(),
            ended: state.ended(),
            settled: state.is_settled(),
            carets: Arc::clone(&state.carets),
            focus: (state.asked.0, state.asked.1.clone()),
        };
        drop(state);
        let changed = async move {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a closed channel means no further change will come, which also ends the wait"
            )]
            let _ = receiver.changed().await;
        };
        (seen, changed)
    }
}

/// Where a client of `here` goes that a drain sends to `to`: the same part of
/// the same page on that server, where `here` is one's address
/// ([`LiveServer::drain`]).
fn moved(here: &str, to: String) -> String {
    use tokio_tungstenite::tungstenite::http::Uri;

    let (Ok(before), Ok(after)) = (here.parse::<Uri>(), to.parse::<Uri>()) else { return to };
    let part = |pair: &str| pair.split_once('=').is_some_and(|(name, _)| name == PART);
    if !before.query().is_some_and(|query| query.split('&').any(part)) {
        return to;
    }
    let page = before.path_and_query().map_or("/", |page| page.as_str());
    match (after.scheme_str(), after.authority()) {
        (Some(scheme), Some(server)) => format!("{scheme}://{server}{page}"),
        _ => here.to_owned(),
    }
}

/// `rustnative_web::live::PART`, which this has not without a server.
const PART: &str = "_rn_live";

/// How long to wait before the next of `tries` since a server last had this
/// client, as the browser runtime does: a server that is full, or starts, is
/// not asked by everybody ten times a second.
fn retry_after(tries: &mut u32) -> Duration {
    let wait = Duration::from_millis(100 << (*tries).min(6));
    *tries += 1;
    wait.min(Duration::from_secs(5))
}

/// Sends `message`; whether the system took it in the time that a slow line has
/// for it. Its bytes are added to `unheard`.
async fn in_time(
    sink: &mut (impl futures_util::Sink<Message> + Unpin),
    message: Message,
    unheard: &mut u64,
) -> bool {
    *unheard = unheard.saturating_add(u64::try_from(message.len()).unwrap_or(u64::MAX));
    let sending = tokio::time::timeout(answer_within(*unheard), sink.send(message));
    matches!(sending.await, Ok(Ok(())))
}

/// What `work` comes to, or none if `gone` is first.
async fn unless<T>(gone: &mut oneshot::Receiver<()>, work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        _ = gone => None,
        done = work => Some(done),
    }
}

/// What a [`LiveClient`] has at one moment ([`LiveClient::now`]), all of the
/// same frame.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Seen {
    /// [`LiveClient::view`].
    pub view: Option<Node>,
    /// [`LiveClient::snapshot`].
    pub snapshot: Option<Arc<Value>>,
    /// Why nothing more comes from the server. None: it is connected, or will
    /// be, so a view that is not there yet may still come.
    pub ended: Option<WhyEnded>,
    /// Whether the server has done all that was done here: its state then has
    /// everything.
    pub settled: bool,
    /// Where nodes of the view that draw their own text draw what is being
    /// typed, in the node's own coordinates, by the key each arrived under. A
    /// component that shows the view itself gives them to its host with
    /// [`InputRequests::set_arrived_caret_area`](rustnative_core::InputRequests::set_arrived_caret_area),
    /// when they change, as [`RemoteView`] does: the input method shows its
    /// candidates there. The host forgets the caret of a node that was not
    /// shown for a while. To tell the same one again does no harm, so when in
    /// doubt tell all.
    pub carets: Arc<BTreeMap<String, rustnative_core::Rect>>,
    /// Where the session wants the keyboard: how often it has asked, and the
    /// key that node arrived under, or none once the person has moved the focus
    /// since. A component that shows the view itself passes a request on, once,
    /// with
    /// [`InputRequests::focus_arrived`](rustnative_core::InputRequests::focus_arrived),
    /// when the number is another than it saw, as [`RemoteView`] does.
    pub focus: (u64, Option<String>),
}

/// Passes on a request for the keyboard that this view did not see: `told` is
/// how many it did, none before its first look, which asks for nothing.
fn tell_focus(
    told: &mut Option<u64>,
    (asked, key): (u64, Option<String>),
    input: &rustnative_core::InputRequests,
) {
    if told.replace(asked).is_some_and(|told| told != asked)
        && let Some(key) = key
    {
        input.focus_arrived(&key);
    }
}

/// Why nothing more comes to a [`LiveClient`] ([`Seen::ended`]).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum WhyEnded {
    /// [`LiveClient::denied`], with the server's status.
    Denied(u16),
    /// [`LiveClient::failed`].
    Failed(LiveError),
}

/// Tells the host the carets in `now` that it was not told: `told` is what this
/// view told it.
fn tell_carets(told: &mut Arc<Carets>, now: Arc<Carets>, input: &rustnative_core::InputRequests) {
    for (key, area) in now.iter().filter(|(key, area)| told.get(*key) != Some(*area)) {
        input.set_arrived_caret_area(key, *area);
    }
    *told = now;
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
    /// The carets the host was told.
    carets: Arc<Carets>,
    /// How many requests for the keyboard it was told.
    asked: Option<u64>,
}

/// A remote tree arrived.
#[derive(Debug, Clone, Copy)]
pub struct Changed;

impl Component for RemoteView {
    type Props = LiveClient;
    type Message = Changed;
    fn new(client: LiveClient) -> Self {
        Self { client, carets: Arc::default(), asked: None }
    }
    fn props(&self) -> &LiveClient {
        &self.client
    }
    fn set_props(&mut self, client: LiveClient) {
        if self.client != client {
            self.asked = None;
        }
        self.client = client;
    }
    fn view(&self) -> Node {
        connected(self.client.now().0)
    }
    fn update(&mut self, event: Event) {
        self.client.send(&event);
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, Changed>) -> Node {
        let (seen, changed) = self.client.now();
        context.spawn(async move {
            changed.await;
            Changed
        });
        tell_carets(&mut self.carets, Arc::clone(&seen.carets), &context.input());
        tell_focus(&mut self.asked, seen.focus.clone(), &context.input());
        connected(seen)
    }
}

/// The server's tree, or why there is none.
fn connected(seen: Seen) -> Node {
    seen.view.unwrap_or_else(|| match seen.ended {
        None => Node::label("connecting", "Connecting…"),
        Some(ended) => none_will_come(&ended),
    })
}

/// Stands where the server's tree would be.
fn none_will_come(ended: &WhyEnded) -> Node {
    let text = match ended {
        WhyEnded::Denied(401) => "You are not signed in",
        WhyEnded::Denied(_) => "You may not see this",
        WhyEnded::Failed(_) => "This cannot be reached",
    };
    Node::label("ended", text)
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
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).snapshot.as_deref().cloned()
    }
}

/// How a subtree is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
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
    /// The carets the host was told.
    carets: Arc<Carets>,
    /// How many requests for the keyboard it was told.
    asked: Option<u64>,
}

/// The state a subtree carried from the server (none: a fresh start).
#[derive(Debug, Clone)]
struct Carried(Option<Value>);

impl Component for Subtree {
    type Props = SubtreeProps;
    type Message = Changed;
    fn new(props: SubtreeProps) -> Self {
        Self { props, frozen: None, local: None, carets: Arc::default(), asked: None }
    }
    fn props(&self) -> &SubtreeProps {
        &self.props
    }
    fn set_props(&mut self, props: SubtreeProps) {
        if self.props.client != props.client {
            self.asked = None;
        }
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
        // Where the session is not shown its nodes go, and their carets with
        // them: they are told again when it is.
        let mut told = std::mem::take(&mut self.carets);
        let mount = match self.props.mode {
            RenderMode::ClientInteractive => {
                self.local.get_or_insert(Carried(None));
                self.props.modules.get(&self.props.name)
            }
            RenderMode::Auto => self.props.modules.get(&self.props.name),
            RenderMode::Static | RenderMode::ServerInteractive => None,
        };
        if let (Some(mount), Some(carried)) = (&mount, &self.local) {
            return Node::column("subtree", [mount(context, carried.0.clone())]);
        }
        let still = self.props.mode == RenderMode::Static;
        if let Some(frozen) = self.frozen.as_ref().filter(|_| still) {
            return frozen.clone();
        }
        let (seen, changed) = self.props.client.now();
        if let Some(mount) = mount {
            // The switch: take over the server session's state. A session on
            // screen that hands over none keeps going, and so does one that
            // has yet to do what was done here. With nothing on screen it starts
            // afresh, but not in place of what somebody may not see any more:
            // the same form, empty, would pass for theirs.
            let nothing_yet = seen.view.is_none() && seen.ended.is_none();
            if (seen.snapshot.is_some() && seen.settled) || nothing_yet {
                let state = seen.snapshot.as_deref().cloned();
                self.local = Some(Carried(state.clone()));
                return Node::column("subtree", [mount(context, state)]);
            }
        }
        if still {
            self.frozen.clone_from(&seen.view);
            if let Some(frozen) = seen.view {
                return frozen;
            }
        }
        context.spawn(async move {
            changed.await;
            Changed
        });
        if still {
            return seen.ended.map_or_else(
                || Node::label("loading", "Loading…"),
                |ended| none_will_come(&ended),
            );
        }
        tell_carets(&mut told, Arc::clone(&seen.carets), &context.input());
        tell_focus(&mut self.asked, seen.focus.clone(), &context.input());
        self.carets = told;
        connected(seen)
    }
}

#[cfg(test)]
mod input_tests;

#[cfg(test)]
mod session_tests;

#[cfg(test)]
mod tests {
    use rustnative_core::environment::{ColorScheme, SizeClass, keys};
    use rustnative_core::{
        Component, ComponentContext, ComponentTree, Control, EdgeInsets, Event, MotionPreference,
        Node, Services, Theme,
    };

    use super::{
        Arc, Begun, Changed, ClientFrame, ClientInner, ClientModules, ClientState, Command,
        HostFacts, Inbox, LiveApp, LiveClient, LiveError, Mutex, Notify, PoisonError, RenderMode,
        Scheduler, ServerFrame, Subtree, SubtreeProps, Value, WireEvent, WireNode, WireTraits,
        apply_host, async_mpsc, mpsc, readable, run_session, watch,
    };

    #[test]
    fn no_frame_prints_a_secret_or_a_sealed_state() {
        let secret = || "hunter2".to_owned();
        let sealed = || Some(secret());
        let session = || "one".to_owned();
        let hello = ClientFrame::Hello {
            protocol: 41,
            session: Some(session()),
            secret: sealed(),
            sealed: sealed(),
            dom: None,
            env: None,
        };
        let tree = Box::new(WireNode::from_node(&Node::label("a", "A")));
        let (acknowledged, snapshot) = (7, None::<Value>);
        let refused = || vec![43];
        let frames = [
            ServerFrame::Welcome { protocol: 41, session: session(), secret: secret() },
            ServerFrame::Tree {
                tree,
                acknowledged,
                snapshot: None,
                sealed: sealed(),
                refused: refused(),
            },
            ServerFrame::Dom {
                element: Value::Null,
                rules: Value::Null,
                acknowledged,
                snapshot: None,
                sealed: sealed(),
                refused: refused(),
            },
            ServerFrame::Acknowledged {
                acknowledged,
                snapshot,
                sealed: sealed(),
                refused: refused(),
            },
            ServerFrame::Drain {
                to: session(),
                after_ms: 0,
                sealed: sealed(),
                acknowledged,
                refused: refused(),
            },
        ];
        let sent = serde_json::to_string(&hello).unwrap();
        assert_eq!(sent.matches("hunter2").count(), 2, "it is sent as it is: {sent}");
        let sent = serde_json::to_string(&frames).unwrap();
        assert_eq!(sent.matches("hunter2").count(), frames.len(), "and so are these: {sent}");
        for printed in [format!("{hello:?}")].into_iter().chain(frames.map(|f| format!("{f:?}"))) {
            assert!(!printed.contains("hunter2"), "{printed}");
            assert!(printed.contains("[redacted]"), "{printed}");
            // What tells two frames apart is still there.
            let said = ["protocol: 41", "refused: [43]"].iter().any(|said| printed.contains(said));
            assert!(said, "{printed}");
        }
        let outdated = ServerFrame::Outdated { protocol: 41 };
        assert_eq!(format!("{outdated:?}"), "Outdated { protocol: 41 }");
        assert_eq!(format!("{:?}", ServerFrame::Denied { status: 403 }), "Denied { status: 403 }");
    }

    struct Plain;

    impl Component for Plain {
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
            Node::label("plain", "Plain")
        }
        fn update(&mut self, _: Event) {}
    }

    impl LiveApp for Plain {
        type Root = Self;
        fn root(&self, _: Option<Value>) -> Self {
            Self
        }
    }

    // The client answered a deeper one with "not a frame", and showed nothing.
    #[test]
    fn a_view_deeper_than_a_native_client_reads_is_cut_where_it_can_be_read() {
        let nested = |depth: usize| {
            (1..depth).fold(Node::label("leaf", "Deep"), |inner, level| {
                Node::column(format!("level-{level}"), [inner])
            })
        };
        let limit = WireNode::MAX_DEPTH;
        for (depth, shown) in [(limit, limit), (limit + 1, limit), (Node::MAX_DEPTH, limit)] {
            let mut cut = false;
            let frame = ServerFrame::Tree {
                tree: Box::new(readable(&nested(depth), &mut cut)),
                acknowledged: 1,
                snapshot: None,
                sealed: None,
                refused: Vec::new(),
            };
            let text = serde_json::to_string(&frame).unwrap();
            let Ok(ServerFrame::Tree { tree, .. }) = serde_json::from_str(&text) else {
                panic!("{depth} levels: a frame that can be read")
            };
            assert_eq!((tree.into_node().depth(), cut), (shown, depth > limit), "{depth}");
        }
    }

    // U51 L1, third review 3: a drained session without a connection waited for
    // one that was attaching, for as long as an old connection had its commands.
    #[test]
    fn a_drained_session_ends_though_an_old_connection_lingers() {
        let (commands, inbox) = Inbox::new();
        commands
            .send(Command::Drain("ws://new".into(), 5, super::Leaving::of(&commands, None)))
            .unwrap();
        let (ended, end) = mpsc::channel();
        std::thread::spawn(move || {
            run_session(
                &Plain,
                Services::default(),
                None,
                &mut None,
                &Scheduler::new(),
                inbox,
                Begun::default(),
            );
            ended.send(())
        });
        let waited = end.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(waited, Ok(()), "it waits for a connection that never comes");
        drop(commands);
    }

    fn arrival(attachment: u64, outbound: super::Outbound) -> super::Arrival {
        super::Arrival {
            attachment,
            line: Arc::default(),
            outbound,
            browser: None,
            visit: None,
            place: Box::default(),
        }
    }

    /// What a session shows, once it has done all it was told before.
    fn settled(commands: &super::Commands) {
        let (reply, answer) = super::oneshot::channel();
        commands.send(Command::Snapshot(reply)).unwrap();
        answer.blocking_recv().unwrap();
    }

    // L9-F4: a tree for each change waited for a connection that did not take
    // them, without end.
    #[cfg(feature = "server")]
    #[test]
    fn a_connection_that_takes_nothing_has_one_batch_waiting_and_then_the_newest() {
        let (commands, inbox) = Inbox::new();
        let (outbound, mut frames) = async_mpsc::channel(super::BATCHES);
        let session = std::thread::spawn(move || {
            run_session(
                &Tally(0),
                Services::default(),
                None,
                &mut None,
                &Scheduler::new(),
                inbox,
                Begun::default(),
            );
        });
        commands.send(Command::Attach(1, outbound, None, None)).unwrap();
        settled(&commands);
        for sequence in 1..=50 {
            commands.send(Command::Event(Ok(click()), sequence, None)).unwrap();
        }
        settled(&commands);
        let mut shown = Vec::new();
        for _ in 0..2 {
            for frame in frames.blocking_recv().unwrap() {
                if let ServerFrame::Tree { tree, acknowledged, .. } = frame {
                    let WireNode { content: super::WireKind::Button { text, .. }, .. } = *tree
                    else {
                        panic!("a button")
                    };
                    shown.push((text, acknowledged));
                }
            }
            commands.send(Command::Room).unwrap();
        }
        assert_eq!(shown, [("0".to_owned(), 0), ("50".to_owned(), 50)]);
        // The last word of a drain has a place of its own, behind a batch
        // that nobody takes.
        commands.send(Command::Event(Ok(click()), 51, None)).unwrap();
        settled(&commands);
        commands
            .send(Command::Drain("ws://new".into(), 5, super::Leaving::of(&commands, None)))
            .unwrap();
        session.join().unwrap();
        let last: Vec<ServerFrame> =
            std::iter::from_fn(|| frames.blocking_recv()).flatten().collect();
        assert!(
            matches!(
                &last[..],
                [
                    ServerFrame::Tree { acknowledged: 51, .. },
                    ServerFrame::Drain { acknowledged: 51, .. }
                ]
            ),
            "{last:?}"
        );
    }

    // The answer to a refused event waited for room, and the drain
    // acknowledged it without a word: the next instance knows nothing of it.
    #[cfg(feature = "server")]
    #[test]
    fn a_drain_tells_of_what_no_component_was_given() {
        let (commands, inbox) = Inbox::new();
        let (outbound, mut frames) = async_mpsc::channel(super::BATCHES);
        let session = std::thread::spawn(move || {
            run_session(
                &Tally(0),
                Services::default(),
                None,
                &mut None,
                &Scheduler::new(),
                inbox,
                Begun::default(),
            );
        });
        commands.send(Command::Attach(1, outbound, None, None)).unwrap();
        settled(&commands);
        let gone = super::WireEvent::Click { target: "gone".into() };
        for (sequence, event) in [(1, click()), (2, gone)] {
            commands.send(Command::Event(Ok(event), sequence, None)).unwrap();
        }
        settled(&commands);
        commands
            .send(Command::Drain("ws://new".into(), 5, super::Leaving::of(&commands, None)))
            .unwrap();
        session.join().unwrap();
        let last = std::iter::from_fn(|| frames.blocking_recv()).flatten().last();
        let Some(ServerFrame::Drain { acknowledged: 2, refused, .. }) = last else {
            panic!("{last:?}")
        };
        assert_eq!(refused, [2]);
    }

    /// Its root has a button that adds an editor, and takes it away again; the
    /// editor asks for the keyboard and says where its caret is as it comes.
    struct Editors(bool);

    impl Component for Editors {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self(false)
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::button("pay", "Toggle")
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let editor =
                self.0.then(|| context.child_with_props::<Editor, _>("editor", (), Editor::new));
            Node::column("editors", std::iter::once(self.view()).chain(editor).collect::<Vec<_>>())
        }
        fn update(&mut self, _: Event) {
            self.0 = !self.0;
        }
    }

    impl LiveApp for Editors {
        type Root = Self;
        fn root(&self, _: Option<Value>) -> Self {
            Self(false)
        }
    }

    struct Editor;

    impl Component for Editor {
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
            Node::text_input("text", "Text")
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let area = rustnative_core::Rect { x: 1, y: 2, width: 3, height: 4 };
            context.input().set_caret_area("text", area);
            context.input().focus("text");
            self.view()
        }
        fn update(&mut self, _: Event) {}
    }

    // L9-F4 with L7-F17: while a browser is sent nothing, no component gets a
    // name, so the one it is shown next has its own; and a caret told and the
    // keyboard asked for in between go by it too.
    #[test]
    fn what_comes_while_a_browser_takes_nothing_has_its_name_when_it_is_sent() {
        let encoding: super::BrowserEncoding = Arc::new(|view, names, _, _| {
            let mut keys = Vec::new();
            view.visit(&mut |node, _, _| keys.push(names.key_of(node.id())));
            serde_json::json!({ "element": keys, "rules": [] })
        });
        let browser = super::Browser { encoding, options: Value::Null, images: None };
        let (commands, inbox) = Inbox::new();
        let (outbound, mut frames) = async_mpsc::channel(super::BATCHES);
        std::thread::spawn(move || {
            run_session(
                &Editors(false),
                Services::default(),
                None,
                &mut None,
                &Scheduler::new(),
                inbox,
                Begun::default(),
            );
        });
        commands.send(Command::Attach(1, outbound, Some(Box::new(browser)), None)).unwrap();
        settled(&commands);
        // It comes, goes, and another comes.
        for sequence in 1..=3 {
            let click = WireEvent::Click { target: "pay".into() };
            commands.send(Command::Event(Ok(click), sequence, None)).unwrap();
            settled(&commands);
        }
        let first = frames.blocking_recv().unwrap();
        assert!(matches!(first[0], ServerFrame::Dom { acknowledged: 0, .. }), "{first:?}");
        commands.send(Command::Room).unwrap();
        let then = frames.blocking_recv().unwrap();
        let ServerFrame::Dom { element, .. } = &then[0] else { panic!("{then:?}") };
        assert_eq!(*element, serde_json::json!(["editors", "pay", "/editor~text"]));
        let caret = then.iter().find_map(|frame| match frame {
            ServerFrame::Caret { target, area } => Some((target.as_str(), *area)),
            _ => None,
        });
        assert_eq!(caret, Some(("/editor~text", (1, 2, 3, 4))));
        let asked = then.iter().find_map(|frame| match frame {
            ServerFrame::Focus { target, from } => Some((target.as_str(), from.as_deref())),
            _ => None,
        });
        assert_eq!(asked, Some(("/editor~text", None)));
    }

    /// Two rows: a click asks for the keyboard at the second, the next takes
    /// the first away, and one more the second. The browser takes the first
    /// frame while the click of that number is handled, where there is one: a
    /// test cannot see from outside when a session has done a command, only
    /// that it is at it.
    struct Shrinking(u32, Option<(u32, Frames)>);

    /// What a browser is sent.
    type Frames = Arc<super::Mutex<async_mpsc::Receiver<Vec<ServerFrame>>>>;

    impl Component for Shrinking {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self(0, None)
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::column("rows", [])
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            if self.0 == 1 {
                context.input().focus("b");
            }
            let shown = [("a", 2), ("b", 3), ("go", u32::MAX)];
            let shown = shown.into_iter().filter(|(_, until)| self.0 < *until);
            Node::column("rows", shown.map(|(key, _)| Node::button(key, key)))
        }
        fn update(&mut self, event: Event) {
            self.0 += u32::from(matches!(event, Event::Click { .. }));
            if let Some((_, frames)) = self.1.take_if(|(at, _)| *at == self.0) {
                frames.lock().unwrap().try_recv().unwrap();
            }
        }
    }

    impl LiveApp for Shrinking {
        type Root = Self;
        fn root(&self, _: Option<Value>) -> Self {
            Self(0, self.1.clone())
        }
    }

    // Found in review: the keyboard was asked for from a node that went before
    // the browser was sent anything, which then has it nowhere.
    #[test]
    fn the_keyboard_is_asked_for_from_what_the_browser_still_shows() {
        // How often it is clicked, and at which click the browser takes the
        // first frame, or after all: a click it is taken at has the change and
        // the request at once.
        for (clicks, taken_at, asked) in [
            (1, None, Some(("b".to_owned(), Some("a".to_owned())))),
            (2, None, Some(("b".to_owned(), None))),
            (3, None, None),
            (2, Some(2), Some(("b".to_owned(), None))),
            (3, Some(3), None),
        ] {
            let encoding: super::BrowserEncoding =
                Arc::new(|_, _, _, _| serde_json::json!({ "element": [], "rules": [] }));
            let browser = super::Browser { encoding, options: Value::Null, images: None };
            let (commands, inbox) = Inbox::new();
            let (outbound, frames) = async_mpsc::channel(super::BATCHES);
            let frames = Arc::new(super::Mutex::new(frames));
            let app = Shrinking(0, taken_at.map(|at| (at, Arc::clone(&frames))));
            std::thread::spawn(move || {
                run_session(
                    &app,
                    Services::default(),
                    None,
                    &mut None,
                    &Scheduler::new(),
                    inbox,
                    Begun::default(),
                );
            });
            commands.send(Command::Attach(1, outbound, Some(Box::new(browser)), None)).unwrap();
            settled(&commands);
            let facts = HostFacts {
                viewport: (600, 600),
                safe_area: (0, 0, 0, 0),
                sizes: Vec::new(),
                focused: Some("a".into()),
                traits: WireTraits::default(),
            };
            commands.send(Command::Host(facts, None)).unwrap();
            for sequence in 1..=clicks {
                let click = WireEvent::Click { target: "go".into() };
                commands.send(Command::Event(Ok(click), sequence, None)).unwrap();
                settled(&commands);
            }
            let mut frames = frames.lock().unwrap();
            if taken_at.is_none() {
                frames.blocking_recv().unwrap();
                commands.send(Command::Room).unwrap();
            }
            let then = frames.blocking_recv().unwrap();
            let told = then.into_iter().find_map(|frame| match frame {
                ServerFrame::Focus { target, from } => Some((target, from)),
                _ => None,
            });
            assert_eq!(told, asked, "after {clicks}, taken at {taken_at:?}");
        }
    }

    // U51 third review 3: one that attached as the drain began is told.
    #[tokio::test]
    async fn a_client_that_has_just_attached_is_told_of_the_drain() {
        let server = super::LiveServer::new(Plain, std::time::Duration::from_secs(30));
        let (outbound, mut frames) = async_mpsc::channel(super::BATCHES);
        let arrival = arrival(1, outbound);
        server.start_session(None, None, arrival, Services::default()).await.unwrap();
        server.instances(["ws://new"]).unwrap();
        server.drain("ws://new", std::time::Duration::ZERO).unwrap();
        let mut told = None;
        while let Some(batch) = frames.recv().await {
            for frame in batch {
                if let ServerFrame::Drain { to, .. } = frame {
                    told = Some(to);
                }
            }
        }
        assert_eq!(told.as_deref(), Some("ws://new"));
    }

    // U51 third review 3: and one whose hello was read before the drain began,
    // and that finds no session after it, is not only closed.
    #[test]
    fn a_client_whose_hello_the_drain_overtook_is_told_of_it() {
        use tokio_tungstenite::WebSocketStream;
        use tokio_tungstenite::tungstenite::protocol::Role;

        let server = super::LiveServer::new(Plain, std::time::Duration::from_secs(30));
        let come = || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            runtime.unwrap().block_on(async {
                let (near, far) = tokio::io::duplex(1 << 12);
                let mut client = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
                let hello = serde_json::json!({ "frame": "hello", "session": null, "dom": {} });
                let hello = super::Message::Text(hello.to_string());
                futures_util::SinkExt::send(&mut client, hello).await.unwrap();
                // It leaves once it has heard that, which the server waits for.
                let hear = async move {
                    match futures_util::StreamExt::next(&mut client).await {
                        Some(Ok(super::Message::Text(told))) => told,
                        _ => String::new(),
                    }
                };
                tokio::join!(server.accept(far), hear).1
            })
        };
        let told = std::thread::scope(|scope| {
            // It is held up where it reads the browser's encoding, after it has
            // its number.
            let encoding = server.encoding.lock().unwrap();
            let hello = scope.spawn(come);
            while server.next.load(super::Ordering::SeqCst) == 1 {
                assert!(!hello.is_finished(), "it ended before it had its number");
                std::thread::yield_now();
            }
            server.instances(["ws://new"]).unwrap();
            server.drain("ws://new", std::time::Duration::ZERO).unwrap();
            drop(encoding);
            hello.join().unwrap()
        });
        assert!(told.contains("ws://new"), "it is only closed: {told:?}");
    }

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn used_seals_v1_are_still_used_up_and_another_format_is_refused() {
        let db = rustnative_server::db::Db::memory("live-seals-v1", 2).unwrap();
        let stored = include_str!("../tests/fixtures/live/used-seals-v1.sql");
        db.blocking_writer().unwrap().execute_batch(stored).unwrap();
        let used = super::Used::new(db.clone()).unwrap();
        assert_eq!(used.opens("one", 7).await, Ok(false), "it was used up");
        assert_eq!(used.opens("one", 8).await, Ok(true));

        let later = "UPDATE _formats SET format = 2 WHERE name = 'live-seals'";
        db.blocking_writer().unwrap().execute(later, []).unwrap();
        let refused = super::Used::new(db).err().unwrap().to_string();
        assert!(refused.contains("format 2") && refused.contains("_live_seals"), "{refused}");
    }

    // U51 T1: a database in memory answers at once that it is locked.
    #[cfg(feature = "server")]
    #[test]
    fn a_seals_record_is_tried_again_while_the_database_is_locked() {
        use rustnative_server::db::{Db, rusqlite};
        let used = super::Used::new(Db::memory("live-seals-locked", 2).unwrap()).unwrap();
        let tries = std::cell::Cell::new(0);
        let recorded = used.write(|_, _| {
            tries.set(tries.get() + 1);
            if tries.get() > 2 {
                return Ok(());
            }
            let locked = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_LOCKED);
            Err(rusqlite::Error::SqliteFailure(locked, None))
        });
        assert!(recorded.is_ok(), "{recorded:?}");
        assert_eq!(tries.get(), 3);
        // Nothing else is worth another try.
        let refused = used.write(|_, _| {
            tries.set(tries.get() + 1);
            Err::<(), _>(rusqlite::Error::InvalidQuery)
        });
        assert!(refused.is_err());
        assert_eq!(tries.get(), 4);
    }

    // U51 R4: the clock of the instance that deletes may be ahead of the one
    // that is offered the seal.
    #[cfg(feature = "server")]
    #[test]
    fn a_seals_record_outlives_it_by_as_much_as_clocks_differ() {
        use rustnative_server::db::Db;
        let used = super::Used::new(Db::memory("live-seals-clocks", 2).unwrap()).unwrap();
        let now = super::seconds(super::unix_now());
        used.write(|db, _| {
            for (session, expired) in [("lately", now - 60), ("long ago", now - 3600)] {
                let row = "INSERT INTO _live_seals VALUES (?1, 1, ?2)";
                db.execute(row, (session, expired))?;
            }
            Ok(())
        })
        .unwrap();
        used.ended("ended", 1, 0, std::time::Duration::from_secs(120));
        let left: Vec<String> = used
            .write(|db, _| {
                let left = "SELECT session FROM _live_seals ORDER BY session";
                db.prepare(left)?.query_map([], |row| row.get(0))?.collect()
            })
            .unwrap();
        assert_eq!(left, ["ended", "lately"]);
    }

    // U51 R5
    #[test]
    fn a_line_said_seldom_says_how_many_were_left_out() {
        use super::Seldom;
        let mut line = Seldom { said: None, left_out: 0 };
        let start = std::time::Instant::now();
        let after = |seconds| start + std::time::Duration::from_secs(seconds);
        assert_eq!(line.over(start), None);
        let said = [0, 1, 59, 60, 61, 200].map(|seconds| line.again(after(seconds)));
        assert_eq!(said, [Some(0), None, None, Some(2), None, Some(1)]);
        // Those after the last line are told of too, when it is over.
        assert_eq!(line.again(after(201)), None);
        assert_eq!([202, 260, 400].map(|seconds| line.over(after(seconds))), [None, Some(1), None]);
    }

    /// What [`super::LiveServer::seal_snapshots`] seals with here.
    #[cfg(feature = "server")]
    fn seal(used: Option<super::Used>) -> super::Seal {
        let key = rustnative_server::config::Secret::new([7; 32]);
        let sealer = rustnative_server::auth::session::Sealer::new(&key);
        super::Seal { sealer, lifetime: std::time::Duration::from_secs(120), used }
    }

    /// The sealing of a session that began here, up to version `issued`.
    #[cfg(feature = "server")]
    fn sealing(issued: u64) -> super::Sealing {
        super::Sealing {
            seal: seal(None),
            session: "one".to_owned(),
            secret: super::Secret::new("secret".to_owned()),
            issued: Arc::new(issued.into()),
            settled: Arc::new(issued.into()),
            last: None,
            expires: 0,
            begun: true,
            applied: false,
            unrecorded: None,
        }
    }

    /// The error log of these tests: each looks for lines of its own.
    #[cfg(feature = "server")]
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    #[cfg(feature = "server")]
    fn logged(what: &str) -> usize {
        rustnative_core::log::set_error_log(|line| LINES.lock().unwrap().push(line.to_owned()));
        LINES.lock().unwrap().iter().filter(|line| line.contains(what)).count()
    }

    // U51 re-review 2: of two hellos with one seal the second, which had found
    // no session either, got an empty one and took the client's state with it.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn a_hello_whose_session_another_has_just_started_joins_it() {
        use rustnative_server::db::Db;
        let arrival = |attachment| {
            let (outbound, frames) = async_mpsc::channel(super::BATCHES);
            (arrival(attachment, outbound), frames)
        };
        for db in [None, Some(Db::memory("live-seals-hellos", 2).unwrap())] {
            let server = super::LiveServer::new(Plain, std::time::Duration::from_secs(30));
            let used = db.clone().map(|db| super::Used::new(db).unwrap());
            *server.seal.lock().unwrap() = Some(seal(used));
            let opened = |secret: &str, version| {
                let state = Value::from(version);
                let sealed = seal(None).seal("one", secret, version, state)?;
                seal(None).open(&sealed, "one", secret)
            };
            let (first, _first) = arrival(1);
            let (second, mut frames) = arrival(2);
            let first = server
                .start_session(opened("secret", 7), None, first, Services::default())
                .await
                .unwrap();
            let second = server
                .start_session(opened("secret", 7), None, second, Services::default())
                .await
                .unwrap();
            assert_eq!((&*first.id, &*second.id), ("one", "one"), "the second starts afresh");
            assert_eq!(server.sessions(), 1);
            assert!(matches!(frames.recv().await.as_deref(), Some([ServerFrame::Tree { .. }, ..])));
            // Not one with another secret.
            let (other, _other) = arrival(3);
            let other = server
                .start_session(opened("another", 7), None, other, Services::default())
                .await
                .unwrap();
            assert_eq!(server.sessions.lock().unwrap()["one"].secret.expose(), "secret");
            assert_ne!(other.secret.expose(), "secret");
            // As a moment later, nobody has to be asked.
            if let Some(db) = db {
                db.blocking_writer().unwrap().execute_batch("DROP TABLE _live_seals").unwrap();
                let (third, _third) = arrival(4);
                let third = server
                    .start_session(opened("secret", 7), None, third, Services::default())
                    .await;
                assert_eq!(third.expect("it is sent away").id, "one");
            }
        }
    }

    // U51 third review 2: of two hellos that waited for the database the older,
    // whose connection was dead, came second and took the session from the other.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn an_older_hello_does_not_push_out_a_newer_one() {
        let server = super::LiveServer::new(Plain, std::time::Duration::from_secs(30));
        *server.seal.lock().unwrap() = Some(seal(None));
        let mut frames = Vec::new();
        for (attachment, joins) in [(2, true), (1, false), (3, true)] {
            let sealed = seal(None).seal("one", "secret", 7, Value::Null).unwrap();
            let opened = seal(None).open(&sealed, "one", "secret");
            let (outbound, of_this_one) = async_mpsc::channel(super::BATCHES);
            frames.push(of_this_one);
            let arrival = arrival(attachment, outbound);
            let joined = server.start_session(opened, None, arrival, Services::default()).await;
            assert_eq!(joined.is_some(), joins, "connection {attachment}");
            let named = server.sessions.lock().unwrap()["one"].attachment;
            assert_eq!(named, attachment.max(2), "after connection {attachment}");
        }
        assert_eq!(server.sessions(), 1);
        assert!(matches!(frames[2].recv().await.as_deref(), Some([ServerFrame::Tree { .. }, ..])));
    }

    // U51 re-review 4: those left out after the last line were never told of.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn clients_sent_away_are_told_of_once_their_seals_are_looked_up() {
        use rustnative_server::db::Db;
        assert_eq!(logged("before that"), 0);
        for line in [&super::NOT_ASKED, &super::NOT_RESUMED] {
            line.lock().unwrap().left_out = 3;
        }
        let server = super::LiveServer::new(Plain, std::time::Duration::from_secs(30));
        let db = Db::memory("live-seals-rest", 2).unwrap();
        *server.seal.lock().unwrap() = Some(seal(Some(super::Used::new(db).unwrap())));
        let sealed = seal(None).seal("one", "secret", 7, Value::Null).unwrap();
        let (outbound, _frames) = async_mpsc::channel(super::BATCHES);
        let arrival = arrival(1, outbound);
        let opened = seal(None).open(&sealed, "one", "secret");
        server.start_session(opened, None, arrival, Services::default()).await.unwrap();
        assert_eq!(logged("3 more clients were sent away before that"), 1);
        assert_eq!(logged("3 more sessions started without their state before that"), 1);
    }

    /// A count, which a click makes one more.
    #[cfg(feature = "server")]
    struct Tally(u64);

    #[cfg(feature = "server")]
    impl Component for Tally {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self(0)
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::button("pay", self.0.to_string())
        }
        fn update(&mut self, _: Event) {
            self.0 += 1;
        }
        fn inspect(&self) -> Option<Value> {
            Some(self.0.into())
        }
    }

    #[cfg(feature = "server")]
    impl LiveApp for Tally {
        type Root = Self;
        fn root(&self, _: Option<Value>) -> Self {
            Self(0)
        }
    }

    // U51 re-review 3, third review 1: a version counted the seals, or the
    // events, that an instance had: one that had more of either was the newer,
    // though the client had gone on elsewhere. (Numbers may be left out: a
    // value that a newer one replaced is not sent again.)
    #[cfg(feature = "server")]
    #[test]
    fn a_version_names_the_last_event_in_the_state() {
        let (commands, inbox) = Inbox::new();
        let (before, _before) = async_mpsc::channel(super::BATCHES);
        let (after, mut frames) = async_mpsc::channel(super::BATCHES);
        commands.send(Command::Attach(1, before, None, None)).unwrap();
        commands.send(Command::Detach(None)).unwrap();
        for sequence in [1, 5] {
            commands.send(Command::Event(Ok(click()), sequence, None)).unwrap();
        }
        commands.send(Command::Attach(2, after, None, None)).unwrap();
        commands.send(Command::Stop).unwrap();
        run_session(
            &Tally(0),
            Services::default(),
            None,
            &mut Some(sealing(0)),
            &Scheduler::new(),
            inbox,
            Begun::default(),
        );
        let first = frames.try_recv().unwrap().into_iter().next();
        let Some(ServerFrame::Tree { sealed: Some(sealed), .. }) = first else {
            panic!("no tree with a seal");
        };
        let opened = seal(None).open(&sealed, "one", "secret").unwrap();
        assert_eq!(opened.state, 2);
        assert_eq!(opened.version, 5 * super::LEAP, "it does not name the event");
    }

    // U51 fourth review 1: the numbers through the record, up to the last one.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn a_record_names_the_event_that_used_the_seal_up() {
        use super::{EVENTS, LEAP};
        let db = rustnative_server::db::Db::memory("live-seals-names", 2).unwrap();
        let used = super::Used::new(db).unwrap();
        let lifetime = std::time::Duration::from_secs(120);
        let take = |session, version, event| used.take(session, version, event, 0, lifetime);
        assert_eq!(take("one", LEAP + 5, 7), Ok(Some(7 * LEAP)));
        assert_eq!(used.opens("one", LEAP + 9).await, Ok(false), "a clock's, of the same seal");
        assert_eq!(used.opens("one", 7 * LEAP).await, Ok(true), "another's with that event");
        assert_eq!(take("one", LEAP + 5, 8), Ok(None), "twice");
        // A client that counts from one again gets past the clock's too.
        assert_eq!(take("again", 2 * LEAP + 5, 1), Ok(Some(3 * LEAP)));

        let last = EVENTS - 1;
        assert_eq!(take("last", (last - 1) * LEAP + 5, last), Ok(Some(last * LEAP)));
        assert_eq!(used.opens("last", (last - 1) * LEAP + 5).await, Ok(false));
        assert_eq!(used.opens("last", last * LEAP).await, Ok(true));
        assert_eq!(take("last", last * LEAP, last), Ok(None), "past the last");
        assert_eq!(used.opens("last", last * LEAP).await, Ok(true), "nothing was recorded");
        used.ended("last", last * LEAP + 9, 0, lifetime);
        assert_eq!(used.opens("last", last * LEAP + 8).await, Ok(false));
        assert_eq!(used.opens("last", last * LEAP + 9).await, Ok(true));
    }

    // U51 fourth review 1: versions of before counted the seals, and one leap
    // for each resume; both kinds meet while a deploy goes on. No seal is acted
    // on twice, whichever instance was first.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn seals_and_records_from_before_open_once() {
        use super::LEAP;
        let db = rustnative_server::db::Db::memory("live-seals-before", 2).unwrap();
        let used = super::Used::new(db).unwrap();
        let lifetime = std::time::Duration::from_secs(120);
        // It ended at an instance from before, with its eighth seal.
        used.ended("ended", 8, 0, lifetime);
        assert_eq!(used.opens("ended", 7).await, Ok(false));
        assert_eq!(used.opens("ended", 8).await, Ok(true));
        assert_eq!(used.take("ended", 8, 6, 0, lifetime), Ok(Some(6 * LEAP)));
        assert_eq!(used.take("ended", 8, 6, 0, lifetime), Ok(None), "twice");
        // One used the eighth up, and went on to its third seal after it.
        used.ended("resumed", 8 + LEAP, 0, lifetime);
        assert_eq!(used.take("resumed", 8, 6, 0, lifetime), Ok(None), "twice");
        assert_eq!(used.take("resumed", 11 + LEAP, 6, 0, lifetime), Ok(Some(6 * LEAP)));
        assert_eq!(used.opens("resumed", 12 + LEAP).await, Ok(false), "what it seals after that");
    }

    // U51 fourth review 1: two instances took one event, and one of them, whose
    // answer was lost, ended: its record voided the seal of the other.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn the_end_of_a_session_voids_no_seal_with_the_same_events_in_it() {
        use super::LEAP;
        let db = rustnative_server::db::Db::memory("live-seals-same", 2).unwrap();
        let used = super::Used::new(db).unwrap();
        let mut resumed =
            super::Sealing { seal: seal(Some(used.clone())), begun: false, ..sealing(LEAP) };
        assert_eq!(resumed.begin(2), Ok(true));
        assert!(super::Sealing::seal(Some(&mut resumed), Some(Value::Null), 2).is_some());
        resumed.ended();
        assert_eq!(used.opens("one", 2 * LEAP).await, Ok(true), "the answered event is lost");
        assert_eq!(used.opens("one", LEAP).await, Ok(false));
    }

    // U51 fourth review 1: a client that numbers its events from one again has
    // one seal for more than one of them. What a clock changes after those is
    // not what followed the last, and voids it at no instance.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn a_seal_that_answers_a_second_event_is_the_one_that_followed_it() {
        use super::{LEAP, Sealing};
        let db = rustnative_server::db::Db::memory("live-seals-again", 2).unwrap();
        let used = super::Used::new(db).unwrap();
        let mut again = Sealing { seal: seal(Some(used.clone())), ..sealing(3 * LEAP) };
        assert_eq!(again.begin(1), Ok(true));
        let first = Sealing::seal(Some(&mut again), Some(Value::Null), 1);
        assert_eq!(again.begin(2), Ok(true));
        assert_eq!(Sealing::seal(Some(&mut again), Some(Value::Null), 2), first);
        assert_ne!(Sealing::seal(Some(&mut again), Some(Value::Bool(true)), 2), first);
        again.ended();
        assert_eq!(used.opens("one", 3 * LEAP + 1).await, Ok(true), "the client's seal is void");
        assert_eq!(again.settled.load(super::Ordering::SeqCst), 3 * LEAP + 1);
    }

    // A seal in the second half of its time is made anew, of the same state and
    // after the same event: so each of the two is used up with the other.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn a_seal_made_anew_is_used_up_with_the_one_before_it() {
        use super::{LEAP, Sealing};
        let db = rustnative_server::db::Db::memory("live-seals-anew", 2).unwrap();
        let used = super::Used::new(db).unwrap();
        let of = |sealing: &mut Sealing, state: u64, event| {
            Sealing::seal(Some(sealing), Some(state.into()), event).unwrap()
        };
        let older = |sealing: &mut Sealing, seconds| {
            sealing.last.as_mut().unwrap().expires -= seconds;
        };
        let mut here = Sealing { seal: seal(Some(used.clone())), ..sealing(0) };
        assert_eq!(here.begin(1), Ok(true));
        let first = of(&mut here, 1, 1);
        // Good for 120 seconds. (Not 59: a second may pass meanwhile.)
        older(&mut here, 50);
        assert_eq!(of(&mut here, 1, 1), first, "each seal spends a random nonce");
        older(&mut here, 10);
        let anew = of(&mut here, 1, 1);
        assert_ne!(anew, first, "it is good for less than half its time");
        assert_eq!(of(&mut here, 1, 1), anew, "and that once");
        let opened = [&first, &anew].map(|it| here.seal.open(it, "one", "secret").unwrap());
        assert_eq!(opened.each_ref().map(|it| it.version), [LEAP, LEAP + 1]);
        assert_eq!(opened.each_ref().map(|it| &it.state), [1, 1]);

        // The session ends: its client may have got either.
        here.ended();
        assert_eq!(here.settled.load(super::Ordering::SeqCst), LEAP);
        for version in [LEAP, LEAP + 1] {
            assert_eq!(used.opens("one", version).await, Ok(true), "{version}");
        }
        // It goes on from one of them elsewhere, and neither opens again.
        let lifetime = here.seal.lifetime;
        assert_eq!(used.take("one", LEAP, 2, 0, lifetime), Ok(Some(2 * LEAP)));
        for version in [LEAP, LEAP + 1] {
            assert_eq!(used.opens("one", version).await, Ok(false), "{version}");
            assert_eq!(used.take("one", version, 2, 0, lifetime), Ok(None), "{version}");
        }
        // As it is where the session goes on here: what followed the event is
        // the oldest that opens.
        assert_eq!(here.begin(2), Ok(true));
        of(&mut here, 2, 2);
        assert_eq!(here.settled.load(super::Ordering::SeqCst), 2 * LEAP);
    }

    // A session that is resumed goes on with the seal it came in, which was
    // made elsewhere: who only reads on would leave the next instance with it.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn a_session_resumed_from_a_seal_that_is_nearly_over_has_a_new_one() {
        for (left, same) in [(110, true), (30, false)] {
            let server = super::LiveServer::new(Tally(0), std::time::Duration::from_secs(30));
            *server.seal.lock().unwrap() = Some(seal(None));
            let sealed = seal(None).seal("one", "secret", super::LEAP, Value::from(0)).unwrap();
            let mut opened = seal(None).open(&sealed, "one", "secret").unwrap();
            // As if it had been made that long ago.
            opened.expires = super::unix_now() + left;
            let (outbound, mut frames) = async_mpsc::channel(super::BATCHES);
            let arrival = arrival(1, outbound);
            server.start_session(Some(opened), None, arrival, Services::default()).await.unwrap();
            let first = frames.recv().await.unwrap().into_iter().next();
            let Some(ServerFrame::Tree { sealed: Some(now), .. }) = first else {
                panic!("no tree with a seal");
            };
            assert_eq!(now == sealed, same, "{left} s of 120 were left");
        }
    }

    // U51 re-review 6: an event was acknowledged without a seal, and nothing
    // said so. (Here since no version is left; there is no making the system's
    // random numbers fail.)
    #[cfg(feature = "server")]
    #[test]
    fn a_state_that_cannot_be_sealed_is_said_once() {
        let line = "no seal, and its client keeps an older: the session has no version";
        assert_eq!(logged(line), 0);
        let mut sealing = sealing(0);
        let mut seal_after = |event: u64, state: u64| {
            assert_eq!(sealing.begin(event), Ok(true));
            super::Sealing::seal(Some(&mut sealing), Some(state.into()), event)
        };
        let last = super::EVENTS - 1;
        assert!(seal_after(last, 1).is_some(), "the last version is one");
        assert_eq!(seal_after(last + 1, 2), None, "a version past the last");
        assert_eq!(seal_after(last + 1, 2), None, "a version past the last");
        assert_eq!(logged(line), 1);
        assert_eq!(sealing.settled.load(super::Ordering::SeqCst), last * super::LEAP);
    }

    // U51 re-review 5: a connection took its number and attached in two steps,
    // so of two at once the handle could name one while the thread served the
    // other. The first is held up where it reads the browser's encoding, which
    // was between the two steps; some rounds, as it may not have got there yet.
    #[test]
    fn the_connection_a_session_names_is_the_one_its_thread_serves() {
        use std::sync::atomic::AtomicU64;

        use tokio_tungstenite::WebSocketStream;
        use tokio_tungstenite::tungstenite::protocol::Role;

        let server = super::LiveServer::new(Plain, std::time::Duration::from_secs(30));
        server.set_browser_encoding(Arc::new(|_, _, _, _| Value::Null));
        let (commands, inbox) = Inbox::new();
        let handle = super::SessionHandle {
            commands,
            detached_at: None,
            secret: super::Secret::new("secret".to_owned()),
            client: None,
            expires: 0,
            attachment: 0,
            line: Arc::default(),
            page: None,
            room: Arc::new(super::Semaphore::new(super::MAX_WAITING)),
            issued: Arc::new(AtomicU64::new(0)),
            settled: Arc::new(AtomicU64::new(0)),
            frames: Arc::new(Mutex::new((std::time::Instant::now(), 0))),
        };
        server.sessions.lock().unwrap().insert("one".to_owned(), handle);
        let come = |dom: Value| {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            runtime.unwrap().block_on(async {
                let (near, far) = tokio::io::duplex(1 << 12);
                let mut client = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
                let hello = serde_json::json!({
                    "frame": "hello", "session": "one", "secret": "secret", "dom": dom,
                });
                let hello = super::Message::Text(hello.to_string());
                futures_util::SinkExt::send(&mut client, hello).await.unwrap();
                drop(client);
                server.accept(far).await;
            });
        };
        for round in 0..100 {
            std::thread::scope(|scope| {
                let encoding = server.encoding.lock().unwrap();
                let next = server.next.load(super::Ordering::SeqCst);
                let first = scope.spawn(|| come(serde_json::json!({})));
                while server.next.load(super::Ordering::SeqCst) == next {
                    assert!(!first.is_finished(), "it ended before it had its number");
                    std::thread::yield_now();
                }
                scope.spawn(|| come(Value::Null)).join().unwrap();
                drop(encoding);
            });
            let told = inbox.commands.try_iter().filter_map(|command| match command {
                Command::Attach(attachment, ..) => Some(attachment),
                _ => None,
            });
            let named = server.sessions.lock().unwrap()["one"].attachment;
            assert_eq!(Some(named), told.last(), "round {round}: it serves another than it names");
        }
    }

    fn click() -> WireEvent {
        WireEvent::Click { target: "pay".into() }
    }

    fn typed(target: &str, value: &str) -> WireEvent {
        WireEvent::TextChanged { target: target.into(), value: value.into() }
    }

    // Servers of an earlier build are what a deploy has for a while.
    #[tokio::test(start_paused = true)]
    async fn a_newer_native_client_waits_a_minute_before_it_says_so() {
        let mut state = ClientState::default();
        let told = |state: &ClientState| state.outdated.is_some_and(|(_, told)| told);
        state.outdated(super::LIVE_PROTOCOL - 1);
        tokio::time::advance(
            super::OUTDATED_AFTER.saturating_sub(std::time::Duration::from_millis(1)),
        )
        .await;
        state.outdated(super::LIVE_PROTOCOL - 1);
        assert!(!told(&state), "a deploy may be going on");
        tokio::time::advance(std::time::Duration::from_millis(1)).await;
        state.outdated(super::LIVE_PROTOCOL - 1);
        assert!(told(&state));
        // A server of its own build, and another deploy.
        state.welcome("session".into(), "secret".into(), true);
        assert!(!told(&state));
        state.outdated(super::LIVE_PROTOCOL - 1);
        assert!(!told(&state), "its minute is a new one");
        // A server of a later build: at once.
        state.outdated(super::LIVE_PROTOCOL + 1);
        assert!(told(&state));
    }

    // L7-F16
    #[test]
    fn what_was_done_in_a_session_that_is_gone_is_not_done_to_the_next() {
        let mut state = ClientState::default();
        state.send(click());
        state.welcome("first".into(), "secret".into(), true);
        assert_eq!(state.unsent().len(), 1, "done before the first welcome");
        assert!(state.unsent().is_empty(), "once on a connection");
        state.send(typed("name", "Ada"));
        state.welcome("first".into(), "secret".into(), true);
        assert_eq!((state.unsent().len(), state.values().count()), (2, 1), "a resume");
        state.welcome("second".into(), "secret".into(), true);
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
        state.welcome("first".into(), "secret".into(), true);
        assert_eq!(state.unsent().len(), super::MAX_UNACKNOWLEDGED);
        state.acknowledge(10_001, &[]);
        let sent: Vec<_> = state.unsent().into_iter().map(|frame| format!("{frame:?}")).collect();
        assert!(sent[0].contains("Ada") && sent[1].contains("London"), "{sent:?}");
        assert_eq!((sent.len(), state.waiting.len()), (2, 0));
        const {
            assert!(
                super::MAX_UNACKNOWLEDGED + super::MAX_MOVES
                    < super::MAX_CLIENT_FRAMES_PER_SECOND as usize
            );
        };
    }

    /// A client with no connection, in `state`.
    fn client(state: ClientState) -> LiveClient {
        LiveClient {
            inner: Arc::new(ClientInner {
                state: Mutex::new(state),
                changed: watch::channel(0).0,
                unsent: Notify::new(),
            }),
            _open: Arc::new(super::oneshot::channel().0),
        }
    }

    // U41b: what the session hears of the focus keeps its place among the
    // events, and a new connection is told it all again.
    #[test]
    fn the_focus_is_told_between_the_events_before_and_after_it() {
        let kinds = |state: &mut ClientState| -> Vec<&'static str> {
            let kind = |frame| match frame {
                super::ClientFrame::Host(_) => "host",
                super::ClientFrame::Event { event: WireEvent::Click { .. }, .. } => "click",
                _ => "text",
            };
            state.unsent().into_iter().map(kind).collect()
        };
        let mut state = ClientState::default();
        state.welcome("first".into(), "secret".into(), true);
        assert!(kinds(&mut state).is_empty(), "nothing is known of the host");
        state.send(typed("name", "Ada"));
        assert!(state.host(|facts| facts.focused = Some("name".into())));
        state.send(click());
        assert_eq!(kinds(&mut state), ["text", "host", "click"]);
        assert!(!state.host(|facts| facts.focused = Some("name".into())), "it is known");
        assert_eq!(kinds(&mut state), [] as [&str; 0]);
        state.welcome("first".into(), "secret".into(), true);
        assert_eq!(kinds(&mut state), ["text", "host", "click"], "a resume");
        state.welcome("second".into(), "secret".into(), true);
        assert_eq!(kinds(&mut state), ["host"], "another session's tree is a new one");

        // Before the host says how large its window is, the session's tree is
        // as it was made.
        let said = SizeClass::of(state.host.unwrap().viewport.0);
        assert_eq!(said, rustnative_core::environment::SizeClasses::default().width);
    }

    // U41b review, L3, L4: with no connection the focus leaves a field and
    // comes back between two texts, and the session was told of the last move
    // alone; and every letter was an event of the few that are kept.
    #[test]
    fn what_is_typed_offline_is_one_text_for_each_stay_in_the_editor() {
        use super::WireComposition;
        let text = |target: &str, text: &str| WireEvent::Composition {
            target: target.into(),
            composition: WireComposition::Committed { text: text.into() },
        };
        let sent = |state: &mut ClientState| -> Vec<String> {
            let brief = |frame| match frame {
                super::ClientFrame::Host(facts) => format!("focus {:?}", facts.focused),
                super::ClientFrame::Event {
                    event:
                        WireEvent::Composition {
                            composition: WireComposition::Committed { text }, ..
                        },
                    sequence,
                } => format!("{sequence} {text}"),
                _ => "another".to_owned(),
            };
            state.unsent().into_iter().map(brief).collect()
        };
        let mut state = ClientState::default();
        state.host(|facts| facts.focused = Some("notes".into()));
        for letter in ["a", "b"] {
            state.send(text("notes", letter));
        }
        state.host(|facts| facts.focused = None);
        state.host(|facts| facts.viewport = (800, 600));
        state.host(|facts| facts.focused = Some("notes".into()));
        for letter in ["c", "d"] {
            state.send(text("notes", letter));
        }
        state.send(text("title", "e"));
        state.welcome("first".into(), "secret".into(), true);
        let notes = "focus Some(\"notes\")";
        assert_eq!(sent(&mut state), [notes, "1 ab", "focus None", notes, "2 cd", "3 e"]);

        // What a connection was given is not added to: it may have arrived.
        state.send(text("title", "f"));
        assert_eq!(sent(&mut state), ["4 f"]);
        // A resume says once where the focus is.
        state.welcome("first".into(), "secret".into(), true);
        assert_eq!(sent(&mut state), ["1 ab", notes, "2 cd", "3 e", "4 f"]);

        // Nothing grows with what is done while the server is away.
        for _ in 0..super::MAX_MOVES {
            state.host(|facts| facts.focused = None);
            state.host(|facts| facts.focused = Some("title".into()));
        }
        assert_eq!(state.moves.len(), super::MAX_MOVES);
        assert_eq!(state.moves.last().unwrap().1.focused.as_deref(), Some("title"));
        for _ in 0..2 * super::MAX_JOINED {
            state.send(text("title", "g"));
        }
        assert!(state.unacknowledged.len() < 8, "{}", state.unacknowledged.len());
        assert_eq!(state.refused, 0);
    }

    // U41b re-review, R1: a word that is composed was an event for each letter
    // and two more, and 30 of them passed the bound: 18 arrived.
    #[test]
    fn what_is_composed_offline_is_one_text_for_each_stay_in_the_editor() {
        use super::WireComposition::{self, Cancelled, Committed, Started, Updated};
        let step = |composition: WireComposition| WireEvent::Composition {
            target: "notes".into(),
            composition,
        };
        let now = |text: &str| Updated { text: text.into(), cursor: text.chars().count() };
        let done = |text: &str| Committed { text: text.into() };
        let compose = |state: &mut ClientState, word: &str| {
            state.send(step(Started));
            let mut shown = String::new();
            for letter in word.chars() {
                shown.push(letter);
                state.send(step(now(&shown)));
            }
        };
        let kept = |state: &ClientState| -> Vec<WireComposition> {
            let of = |(_, event): &(u64, WireEvent)| match event {
                WireEvent::Composition { composition, .. } => composition.clone(),
                other => panic!("{other:?}"),
            };
            state.unacknowledged.iter().map(of).collect()
        };
        let mut state = ClientState::default();
        state.host(|facts| facts.focused = Some("notes".into()));
        for word in 0..30 {
            compose(&mut state, "hello");
            // The keyboard's coming resizes the window, and moves no focus.
            state.host(|facts| facts.viewport = (600, 400 + word));
            state.send(step(done("hello")));
            state.send(step(done(" ")));
        }
        assert_eq!((kept(&state), state.refused), (vec![done(&"hello ".repeat(30))], 0));
        // One that comes to nothing is nothing.
        for end in [Cancelled, done("")] {
            compose(&mut state, "oh");
            state.send(step(end));
            assert_eq!(kept(&state).len(), 1);
        }

        // Of one that goes on the session is told how it is.
        compose(&mut state, "wor");
        assert_eq!(kept(&state)[1..], [Started, now("wor")]);
        assert_eq!(state.moves.len(), 1, "sizes push out no move of the focus");
        assert_eq!(state.moves[0].1.viewport, (600, 429), "and the last is told");
        state.welcome("first".into(), "secret".into(), true);
        assert_eq!(state.unsent().len(), 4, "the text, the composition, and the host");
        // It has heard this one begin, so it hears it end.
        state.send(step(now("worl")));
        state.send(step(now("world")));
        state.send(step(done("world")));
        state.host(|facts| facts.viewport = (600, 1));
        state.send(step(done("!")));
        assert_eq!(kept(&state)[1..], [Started, now("wor"), now("world"), done("world!")]);
        let sent: Vec<u64> = state
            .unsent()
            .iter()
            .filter_map(|frame| match frame {
                super::ClientFrame::Event { sequence, .. } => Some(*sequence),
                _ => None,
            })
            .collect();
        assert!(sent.len() == 2 && sent[0] < sent[1], "{sent:?}");
        state.send(step(Cancelled));
        assert_eq!(kept(&state).last(), Some(&Cancelled), "nor is the end of one taken back");
    }

    // U41b: the session's core makes one `TextInput` of what is committed, so
    // the client sends one of the two its own core made.
    #[test]
    fn composed_text_crosses_once_and_its_caret_stays_in_it() {
        use rustnative_core::Composition;
        let editor = Node::column("editor", []);
        let keys = rustnative_core::wire::WireKeys::of(&editor);
        let target = Some(editor.id());
        let step = |composition| Event::Composition { target, composition };
        let crosses = |event: &Event| {
            let wire = WireEvent::from_event(event)?;
            let text = serde_json::to_string(&wire).unwrap();
            serde_json::from_str::<WireEvent>(&text).unwrap().into_event(&keys)
        };
        for same in [
            step(Composition::Started),
            step(Composition::Updated { text: "にほ".into(), cursor: 1 }),
            step(Composition::Cancelled),
            step(Composition::Committed { text: String::new() }),
        ] {
            assert_eq!(crosses(&same), Some(same.clone()));
        }
        let committed = step(Composition::Committed { text: "日本".into() });
        assert_eq!(crosses(&committed), None);
        assert_eq!(crosses(&Event::TextInput { target, text: "日本".into() }), Some(committed));
        let past = step(Composition::Updated { text: "か".into(), cursor: 9 });
        let end = step(Composition::Updated { text: "か".into(), cursor: 1 });
        assert_eq!(crosses(&past), Some(end), "a component may cut the text there");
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
            live.inner.state.lock().unwrap_or_else(PoisonError::into_inner).acknowledge(1000, &[]);
            live.inner.state.lock().unwrap_or_else(PoisonError::into_inner).acknowledge(1000, &[]);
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
                        "element": "bar", "action": "invoke", "composition": "Started",
                    });
                    serde_json::from_value::<WireEvent>(event).ok()
                })
                .unwrap_or_else(|| panic!("the fields of {kind} are missing here"))
        };
        let mut here: Vec<&str> =
            kinds.into_iter().filter(|kind| event(kind).value_of().is_some()).collect();
        let runtime =
            concat!(env!("CARGO_MANIFEST_DIR"), "/../rustnative-web/src/runtime/rn-live.js");
        let runtime = std::fs::read_to_string(runtime).unwrap();
        let (_, rest) = runtime.split_once("const VALUES = ").unwrap();
        let mut there: Vec<&str> = serde_json::from_str(rest.split_once(';').unwrap().0).unwrap();
        here.sort_unstable();
        there.sort_unstable();
        assert_eq!(there, here, "VALUES in rn-live.js, and value_of");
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
            snapshot: Some(Arc::new(serde_json::json!(7))),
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
        live.inner.state.lock().unwrap_or_else(PoisonError::into_inner).acknowledge(1, &[]);
        assert!(shown().contains("here with Some(Number(7))"), "{}", shown());
    }

    // Found by group 2's run of `examples/live-counter`, 1 of 400: a frame that
    // came after a render read the view, and before the task of that render
    // first ran, was not shown until the one after it.
    #[test]
    fn a_frame_that_comes_before_a_renders_task_first_runs_is_shown() {
        let modes = [RenderMode::Static, RenderMode::ServerInteractive, RenderMode::Auto];
        for mode in std::iter::once(None).chain(modes.map(Some)) {
            let live = client(ClientState::default());
            let frame = |text: &str| {
                live.inner.state.lock().unwrap_or_else(PoisonError::into_inner).tree =
                    Some(WireNode::from_node(&Node::label("count", text)));
                live.inner.changed.send_modify(|version| *version += 1);
            };
            let executor = rustnative_core::ManualExecutor::new();
            let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
            let (services, theme) = (Services::default(), Theme::default());
            let mut tree = if let Some(mode) = mode {
                let root = Subtree::new(SubtreeProps {
                    name: "count".into(),
                    mode,
                    client: live.clone(),
                    modules: ClientModules::new(),
                });
                ComponentTree::with_scheduler(root, services, theme, scheduler)
            } else {
                let root = super::RemoteView::new(live.clone());
                ComponentTree::with_scheduler(root, services, theme, scheduler)
            };
            tree.render().unwrap();
            // A static subtree keeps the first one.
            let frames = if mode == Some(RenderMode::Static) { 1 } else { 3 };
            for frame_number in 1..=frames {
                let text = format!("Count {frame_number}");
                frame(&text);
                executor.run_until_stalled();
                tree.pump_tasks();
                let shown = format!("{:?}", tree.view());
                assert!(shown.contains(&text), "{mode:?}, {text}: {shown}");
            }
        }
    }

    // It said "Connecting…" for good, and `Auto` put the client's own component,
    // empty, where the person's form had been.
    #[test]
    fn who_is_let_in_no_more_is_told_so_and_gets_no_empty_form() {
        let modes = [RenderMode::Static, RenderMode::ServerInteractive, RenderMode::Auto];
        let modules = ClientModules::new();
        modules.register::<Here>("form", |carried| carried);
        let shown = |mode: Option<RenderMode>, live: &LiveClient| {
            let mut tree = if let Some(mode) = mode {
                ComponentTree::new(Subtree::new(SubtreeProps {
                    name: "form".into(),
                    mode,
                    client: live.clone(),
                    modules: modules.clone(),
                }))
            } else {
                ComponentTree::new(super::RemoteView::new(live.clone()))
            };
            tree.render().unwrap();
            format!("{:?}", tree.view())
        };
        let failed = || ClientState { failed: Some(LiveError::Address), ..ClientState::default() };
        let denied = |status| {
            let mut state = ClientState {
                tree: Some(WireNode::from_node(&Node::label("there", "on the server"))),
                ..ClientState::default()
            };
            state.deny(status);
            state
        };
        for mode in std::iter::once(None).chain(modes.map(Some)) {
            for (state, said) in [
                (denied(401), "You are not signed in"),
                (denied(403), "You may not see this"),
                (failed(), "This cannot be reached"),
            ] {
                let shown = shown(mode, &client(state));
                assert!(shown.contains(said), "{mode:?}, {said}: {shown}");
                assert!(!shown.contains("here with"), "{mode:?}, {said}: {shown}");
            }
        }
        // Before the server has answered, the client's own component may start.
        let shown = shown(Some(RenderMode::Auto), &client(ClientState::default()));
        assert!(shown.contains("here with None"), "{shown}");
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
                traits: WireTraits {
                    dark: Some(true),
                    reduced: Some(true),
                    width: Some(1280),
                    ..WireTraits::default()
                },
            },
            &WireTraits { reduced: Some(false), ..WireTraits::default() },
        );
        assert_eq!(arrangement(&tree), "roomy", "the container decides by its own size");
        assert_eq!(tree.environment(&keys::COLOR_SCHEME), ColorScheme::Dark);
        assert_eq!(tree.environment(&keys::WINDOW_WIDTH), 1280);
        let motion = tree.environment(&keys::REDUCED_MOTION);
        assert_eq!(motion, MotionPreference::Full, "the page's own stays");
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
                apply_host(&mut tree, &keys, facts.clone(), &WireTraits::default());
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

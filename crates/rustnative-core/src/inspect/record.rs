//! Record, replay, and time travel (`C61`).
//!
//! State changes only through messages, time only through the clock
//! service, and work only through the executor — so replaying the same
//! input and the same service responses against the same program reaches
//! the same state. A [`Recording`] holds the input (by node key and owning
//! component, not by id, so it replays in another process), the HTTP
//! responses a [`RecordingHttp`] saw, and the inspectable state it ended
//! in; [`Recording::replay`] drives an [`Application`] through it, and
//! [`Recording::to_test`] writes it out as a regression test.
//!
//! A recording keeps only what it was told to (`L3-F41`): the text a
//! person typed into a field, character keystrokes, and pasted text are
//! withheld unless the field's key is one the [`RecordingPolicy`]
//! reveals, and so is every string of the application's own state when
//! recording stops unless the policy reveals its key
//! ([`Recording::final_state`], compared with [`Recording::kept_state`]);
//! anything this format does not replay is kept by its kind alone; the
//! HTTP tape keeps no query string, no credentials, and no body unless
//! made [`HttpTape::with_bodies`], and an error's text keeps no query
//! either; and both stop growing at a limit
//! ([`MAX_RECORDED_INPUTS`], [`MAX_RECORDED_EXCHANGES`]).
//!
//! Migration (2026-12, `U37`): [`Application::start_recording`] takes a
//! [`RecordingPolicy`] instead of the keys to redact — everything is
//! redacted unless revealed, so `start_recording(vec!["password".into()])`
//! becomes `start_recording(RecordingPolicy::default())`, and a recording
//! that is to replay typed text names its fields with
//! [`RecordingPolicy::reveal`]. A recording made before still reads and
//! replays as it did.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::application::Application;
use crate::component::ComponentTree;
use crate::event::{Event, KeyCode, KeyModifiers};
use crate::identity::{NodeId, WindowId};
use crate::layout::Size;
use crate::services::{HttpRequest, HttpResponse, HttpService, Method, ServiceError};

/// Text recorded in place of a redacted value.
const REDACTED: &str = "[redacted]";

/// The most inputs a recording keeps; later ones are counted, not kept.
pub const MAX_RECORDED_INPUTS: usize = 100_000;

/// The most HTTP exchanges a tape keeps; later ones are not kept.
pub const MAX_RECORDED_EXCHANGES: usize = 10_000;

/// What a recording may keep of what a person typed: by default nothing —
/// every text value, character keystroke, and paste is withheld. A field
/// whose key contains a pattern [`Self::reveal`] names is recorded as
/// typed, so the recording replays it; one whose key contains a pattern
/// [`Self::redact`] names is withheld even then.
///
/// ```
/// use rustnative_core::inspect::RecordingPolicy;
///
/// let policy = RecordingPolicy::default().reveal("search").redact("password");
/// assert!(policy.reveals("search-box"));
/// assert!(!policy.reveals("password"), "never revealed");
/// assert!(!policy.reveals("note"), "not revealed");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordingPolicy {
    reveal: Vec<String>,
    redact: Vec<String>,
}

impl RecordingPolicy {
    /// Records text entered into fields whose key contains `pattern`.
    #[must_use]
    pub fn reveal(mut self, pattern: impl Into<String>) -> Self {
        self.reveal.push(pattern.into());
        self
    }

    /// Withholds text entered into fields whose key contains `pattern`,
    /// whatever [`Self::reveal`] says.
    #[must_use]
    pub fn redact(mut self, pattern: impl Into<String>) -> Self {
        self.redact.push(pattern.into());
        self
    }

    /// Whether text entered into the field keyed `key` is recorded.
    #[must_use]
    pub fn reveals(&self, key: &str) -> bool {
        let matches =
            |patterns: &[String]| patterns.iter().any(|pattern| key.contains(pattern.as_str()));
        matches(&self.reveal) && !matches(&self.redact)
    }
}

/// Headers never recorded.
const SECRET_HEADERS: [&str; 4] = ["authorization", "cookie", "set-cookie", "proxy-authorization"];

/// A node, named the way it survives a restart: the key path of the
/// component that rendered it, relative to the window's root (`""` for the
/// root, `/child` below it), and the key its author wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRef {
    /// The owning component's key path, relative to the root.
    pub component: String,
    /// The node's key.
    pub key: String,
}

impl NodeRef {
    fn of(tree: &ComponentTree, id: NodeId) -> Option<Self> {
        let path = tree.node_component_path(id)?;
        let component = path.strip_prefix(tree.root_path()).unwrap_or(&path).to_owned();
        Some(Self { component, key: id.local_key()? })
    }

    fn resolve(&self, tree: &ComponentTree) -> Result<NodeId, ReplayError> {
        tree.find_node(Some(&format!("{}{}", tree.root_path(), self.component)), &self.key)
            .ok_or_else(|| ReplayError::MissingNode(self.clone()))
    }
}

/// One recorded input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RecordedEvent {
    /// A click.
    Click {
        /// The target.
        node: NodeRef,
    },
    /// Focus arrived.
    FocusGained {
        /// The target.
        node: NodeRef,
    },
    /// Focus left.
    FocusLost {
        /// The target.
        node: NodeRef,
    },
    /// A text field's value changed.
    TextChanged {
        /// The target.
        node: NodeRef,
        /// The new value, or `[redacted]`.
        value: String,
    },
    /// Text typed.
    TextInput {
        /// The target.
        node: Option<NodeRef>,
        /// The text, or `[redacted]`.
        text: String,
    },
    /// A key went down.
    KeyDown {
        /// The target.
        node: Option<NodeRef>,
        /// The key.
        key: KeyCode,
        /// The modifiers held.
        modifiers: KeyModifiers,
    },
    /// A key came up.
    KeyUp {
        /// The target.
        node: Option<NodeRef>,
        /// The key.
        key: KeyCode,
        /// The modifiers held.
        modifiers: KeyModifiers,
    },
    /// The window was resized.
    Resized {
        /// Its new width.
        width: u32,
        /// Its new height.
        height: u32,
    },
    /// An event this format does not replay (pointer streams, gestures,
    /// drags, pastes, opened links), kept so the recording says it
    /// happened.
    Unreplayable {
        /// The event's kind (`Clipboard`, `DeepLink`, …) — never its
        /// payload. A recording made before `U37` holds its debug text.
        description: String,
    },
    /// A character keystroke into a field the recording does not reveal:
    /// that it happened, not which key.
    Withheld {
        /// The target.
        node: Option<NodeRef>,
        /// `KeyDown` or `KeyUp`.
        kind: String,
    },
}

/// One input and when it arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedInput {
    /// Milliseconds since the recording started, by the application's
    /// clock service.
    pub at_ms: u64,
    /// The input.
    pub event: RecordedEvent,
}

/// One HTTP exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedHttp {
    /// The request's method.
    pub method: String,
    /// The request's URL.
    pub url: String,
    /// The response's status, or `None` when the request failed.
    pub status: Option<u16>,
    /// The response's headers, secrets removed and every URL in a value
    /// without its query or credentials.
    pub headers: Vec<(String, String)>,
    /// The response's body, as UTF-8 (lossily); empty unless the tape
    /// keeps bodies ([`HttpTape::with_bodies`]).
    pub body: String,
    /// Why the request failed, when it did.
    pub error: Option<String>,
    /// Whether the body was left out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub body_withheld: bool,
}

impl RecordedHttp {
    /// The request's method.
    ///
    /// # Errors
    ///
    /// The recording names something that is not an HTTP method.
    pub fn method(&self) -> Result<Method, ServiceError> {
        Method::parse(&self.method)
    }

    /// The response, or the failure, as the service returned it.
    ///
    /// # Errors
    ///
    /// The recorded failure.
    pub fn response(&self) -> Result<HttpResponse, ServiceError> {
        match (self.status, &self.error) {
            (Some(status), _) => {
                Ok(HttpResponse::new(status, self.headers.clone(), self.body.clone().into_bytes()))
            }
            (None, error) => Err(ServiceError::new(error.clone().unwrap_or_default())),
        }
    }
}

/// A recording: input, service responses, and the state it ended in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    /// The protocol version it was recorded under.
    pub version: u32,
    /// The input, in order.
    pub inputs: Vec<RecordedInput>,
    /// The HTTP exchanges, in order.
    pub http: Vec<RecordedHttp>,
    /// The node-key patterns whose text was redacted.
    pub redacted: Vec<String>,
    /// The node-key patterns whose text was recorded; every other field's
    /// text was withheld. `None` in a recording made before `U37`, where
    /// only [`Self::redacted`] was withheld.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revealed: Option<Vec<String>>,
    /// How many inputs arrived after [`MAX_RECORDED_INPUTS`] and were not
    /// kept.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped_inputs: u64,
    /// Each inspectable component's state when recording stopped, by key
    /// path relative to the root (see [`ComponentTree::relative_states`]).
    /// Every string reads `"[redacted]"` unless its map key is one the
    /// policy reveals, as does a number or a map key holding text typed
    /// into a field the policy did not reveal (the key then reads
    /// `"[redacted]<n>"`, its value too): compare a state with
    /// [`Self::kept_state`] (U37 fix round 1).
    pub final_state: BTreeMap<String, serde_json::Value>,
}

/// Why a recording could not be replayed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplayError {
    /// A recorded target is not in the tree at that point: the program
    /// differs from the one recorded.
    MissingNode(NodeRef),
    /// The window is not open.
    MissingWindow(WindowId),
    /// A recorded value was redacted, so replaying it would not reproduce
    /// the session.
    Redacted(NodeRef),
    /// A recorded value is not one the request could have carried (an
    /// HTTP method that is not a token).
    Malformed(String),
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingNode(node) => write!(
                f,
                "`{}` in `{}` is not in the tree when the recording reaches it",
                node.key, node.component
            ),
            Self::MissingWindow(window) => write!(f, "window {} is not open", window.get()),
            Self::Redacted(node) => write!(
                f,
                "the text entered into `{}` was redacted when recorded, so it cannot be replayed",
                node.key
            ),
            Self::Malformed(why) => write!(f, "the recording is malformed: {why}"),
        }
    }
}

impl std::error::Error for ReplayError {}

impl Recording {
    /// Replays the input into `window` of `app`, calling `between` with the
    /// time that passed before each input (a headless host advances its
    /// executor; a native one pumps). Unreplayable inputs are skipped.
    /// Returns how many inputs were replayed.
    ///
    /// # Errors
    ///
    /// The first input whose target is missing, or whose text was
    /// redacted.
    pub fn replay(
        &self,
        app: &mut Application,
        window: WindowId,
        mut between: impl FnMut(&mut Application, Duration),
    ) -> Result<usize, ReplayError> {
        let mut replayed = 0;
        let mut previous = 0;
        for input in &self.inputs {
            between(app, Duration::from_millis(input.at_ms.saturating_sub(previous)));
            previous = input.at_ms;
            let tree = app.components_for(window).ok_or(ReplayError::MissingWindow(window))?;
            let Some(event) = self.event(tree, window, &input.event)? else { continue };
            app.dispatch_to_window(window, event);
            replayed += 1;
        }
        between(app, Duration::ZERO);
        Ok(replayed)
    }

    /// The event `event` stands for in `window`, whose tree is `tree`, or
    /// `None` for an input this format does not replay — for a host that
    /// drives replay itself.
    ///
    /// # Errors
    ///
    /// The target is missing, or its text was redacted.
    pub fn event(
        &self,
        tree: &ComponentTree,
        window: WindowId,
        event: &RecordedEvent,
    ) -> Result<Option<Event>, ReplayError> {
        let optional =
            |node: &Option<NodeRef>| node.as_ref().map(|node| node.resolve(tree)).transpose();
        let text = |node: Option<&NodeRef>, text: &str| {
            if text == REDACTED && node.is_some_and(|node| self.is_redacted(&node.key)) {
                Err(ReplayError::Redacted(
                    node.cloned()
                        .unwrap_or(NodeRef { component: String::new(), key: String::new() }),
                ))
            } else {
                Ok(text.to_owned())
            }
        };
        Ok(Some(match event {
            RecordedEvent::Click { node } => Event::Click { target: node.resolve(tree)? },
            RecordedEvent::FocusGained { node } => {
                Event::FocusGained { target: node.resolve(tree)? }
            }
            RecordedEvent::FocusLost { node } => Event::FocusLost { target: node.resolve(tree)? },
            RecordedEvent::TextChanged { node, value } => {
                Event::TextChanged { target: node.resolve(tree)?, value: text(Some(node), value)? }
            }
            RecordedEvent::TextInput { node, text: typed } => {
                Event::TextInput { target: optional(node)?, text: text(node.as_ref(), typed)? }
            }
            RecordedEvent::KeyDown { node, key, modifiers } => {
                Event::KeyDown { target: optional(node)?, key: *key, modifiers: *modifiers }
            }
            RecordedEvent::KeyUp { node, key, modifiers } => {
                Event::KeyUp { target: optional(node)?, key: *key, modifiers: *modifiers }
            }
            RecordedEvent::Resized { width, height } => {
                Event::WindowResized { window, size: Size::new(*width, *height) }
            }
            RecordedEvent::Unreplayable { .. } => return Ok(None),
            RecordedEvent::Withheld { node, .. } => {
                return Err(ReplayError::Redacted(
                    node.clone()
                        .unwrap_or(NodeRef { component: String::new(), key: String::new() }),
                ));
            }
        }))
    }

    /// `state` with what this recording withheld from its final state
    /// withheld the same way, to compare with [`Self::final_state`]: a
    /// replay can only be checked against what was kept.
    #[must_use]
    pub fn kept_state(
        &self,
        mut state: BTreeMap<String, serde_json::Value>,
    ) -> BTreeMap<String, serde_json::Value> {
        for (path, value) in &mut state {
            if let Some(recorded) = self.final_state.get(path) {
                mask(value, recorded);
            }
        }
        state
    }

    fn is_redacted(&self, key: &str) -> bool {
        let matches =
            |patterns: &[String]| patterns.iter().any(|pattern| key.contains(pattern.as_str()));
        matches(&self.redacted)
            || self.revealed.as_deref().is_some_and(|revealed| !matches(revealed))
    }

    /// This recording as a regression test on the headless backend:
    /// `launch` is the expression that creates the application's root
    /// component (for example `my_app::Root::new(())`). The test replays
    /// the input and asserts every inspectable component ends in the state
    /// the recording ended in.
    #[must_use]
    pub fn to_test(&self, name: &str, launch: &str) -> String {
        let json = serde_json::to_string_pretty(self).unwrap_or_default();
        // The recording's paths are relative to the root, so the test
        // compares relative states.
        let hashes = "#".repeat(longest_hash_run(&json) + 1);
        format!(
            r#"// Generated by `rustnative inspect to-test` from a recording (`PLAN.md`
// Milestone 44, `C61`): replays the recorded input and service responses on
// the headless backend and checks the state it ends in.

#[test]
fn {name}() {{
    use rustnative_core::Component as _;

    let recording: rustnative_core::inspect::Recording = serde_json::from_str(
        r{hashes}"{json}"{hashes},
    )
    .expect("the recording is valid");
    let mut app = rustnative_headless::HeadlessApp::launch(
        rustnative_core::Window::new("{name}", rustnative_core::Size::new(800, 600)),
        || {launch},
    );
    app.replay(&recording).expect("the recording replays");
    assert_eq!(recording.kept_state(app.inspected_state()), recording.final_state);
}}
"#
        )
    }
}

/// Withholds in `value` what `recorded` withheld (see
/// [`Recording::kept_state`]).
fn mask(value: &mut serde_json::Value, recorded: &serde_json::Value) {
    use serde_json::Value;
    match (value, recorded) {
        (value, Value::String(text)) if text == REDACTED => *value = Value::String(text.clone()),
        (Value::Array(items), Value::Array(kept)) => {
            for (item, kept) in items.iter_mut().zip(kept) {
                mask(item, kept);
            }
        }
        (Value::Object(map), Value::Object(kept)) => {
            let withheld: Vec<&String> =
                kept.keys().filter(|key| key.starts_with(REDACTED)).collect();
            let unkept: Vec<String> =
                map.keys().filter(|key| !kept.contains_key(*key)).cloned().collect();
            if !withheld.is_empty() && unkept.len() == withheld.len() {
                for (key, name) in unkept.iter().zip(&withheld) {
                    map.remove(key);
                    map.insert((*name).clone(), Value::String(REDACTED.to_owned()));
                }
            }
            for (key, item) in map.iter_mut() {
                if let Some(kept) = kept.get(key) {
                    mask(item, kept);
                }
            }
        }
        _ => {}
    }
}

/// Whether `value` is its type's default (serde's `skip_serializing_if`
/// passes a reference).
fn is_zero<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn longest_hash_run(text: &str) -> usize {
    let (mut longest, mut run) = (0, 0);
    for character in text.chars() {
        run = if character == '#' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

/// What is being recorded.
#[derive(Debug)]
pub(crate) struct Recorder {
    started: Duration,
    policy: RecordingPolicy,
    inputs: Vec<RecordedInput>,
    dropped: u64,
    /// What was typed into a field not revealed, kept only to withhold it
    /// from the final state: a hash of every value (never the text itself,
    /// so this costs one word an input), and each field's latest value.
    typed: std::collections::HashSet<u64>,
    latest: BTreeMap<String, String>,
    hasher: std::collections::hash_map::RandomState,
}

impl Recorder {
    pub(crate) fn new(started: Duration, policy: RecordingPolicy) -> Self {
        Self {
            started,
            policy,
            inputs: Vec::new(),
            dropped: 0,
            typed: std::collections::HashSet::new(),
            latest: BTreeMap::new(),
            hasher: std::collections::hash_map::RandomState::new(),
        }
    }

    fn reveals(&self, node: Option<&NodeRef>) -> bool {
        node.is_some_and(|node| self.policy.reveals(&node.key))
    }

    fn redacted(&mut self, node: Option<&NodeRef>, text: &str) -> String {
        if self.reveals(node) {
            return text.to_owned();
        }
        if !text.is_empty() {
            use std::hash::BuildHasher as _;
            self.typed.insert(self.hasher.hash_one(text));
            let field = node.map(|node| format!("{}/{}", node.component, node.key));
            self.latest.insert(field.unwrap_or_default(), text.to_owned());
        }
        REDACTED.to_owned()
    }

    /// Whether `text` is, or holds, what was typed into a field not
    /// revealed: one such value, or one holding a field's latest.
    fn typed_into(&self, text: &str) -> bool {
        use std::hash::BuildHasher as _;
        !text.is_empty()
            && (self.typed.contains(&self.hasher.hash_one(text))
                || self.latest.values().any(|typed| text.contains(typed.as_str())))
    }

    /// Withholds from the state `value`, found under the map key `under`,
    /// what may hold typed text: every string unless `under` is a key the
    /// policy reveals (state mirrors what was typed under names of its
    /// own, so only a string the policy names is known not to), every
    /// number on the same terms (a parsed PIN), and a map key that holds
    /// typed text ([`Self::typed_into`]).
    fn withhold(&self, value: &mut serde_json::Value, under: Option<&str>) {
        use serde_json::Value;
        let withheld = match &*value {
            // A number is withheld as a string is: a PIN parsed into a
            // `u32` drops its leading zero, and a typed amount its
            // formatting, so matching typed text misses them (U37 fix
            // round 2, R3). A bool carries one bit and is kept.
            Value::String(_) | Value::Number(_) => {
                !under.is_some_and(|key| self.policy.reveals(key))
            }
            Value::Bool(_) | Value::Null | Value::Array(_) | Value::Object(_) => false,
        };
        if withheld {
            *value = Value::String(REDACTED.to_owned());
            return;
        }
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| self.withhold(item, under)),
            Value::Object(map) => {
                for (index, (key, mut item)) in std::mem::take(map).into_iter().enumerate() {
                    if self.typed_into(&key) {
                        map.insert(
                            format!("{REDACTED}{index}"),
                            Value::String(REDACTED.to_owned()),
                        );
                    } else {
                        self.withhold(&mut item, Some(&key));
                        map.insert(key, item);
                    }
                }
            }
            _ => {}
        }
    }

    /// A key event: a character into a field not revealed is withheld.
    fn key(
        &self,
        node: Option<NodeRef>,
        key: KeyCode,
        modifiers: KeyModifiers,
        up: bool,
    ) -> RecordedEvent {
        if matches!(key, KeyCode::Character(_)) && !self.reveals(node.as_ref()) {
            let kind = if up { "KeyUp" } else { "KeyDown" }.to_owned();
            return RecordedEvent::Withheld { node, kind };
        }
        if up {
            RecordedEvent::KeyUp { node, key, modifiers }
        } else {
            RecordedEvent::KeyDown { node, key, modifiers }
        }
    }

    /// Records `event`, dispatched to a window whose tree is `tree`.
    pub(crate) fn record(&mut self, now: Duration, tree: &ComponentTree, event: &Event) {
        if self.inputs.len() >= MAX_RECORDED_INPUTS {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        let node = |id: &NodeId| NodeRef::of(tree, *id);
        let optional = |id: &Option<NodeId>| id.as_ref().and_then(node);
        let unreplayable =
            || RecordedEvent::Unreplayable { description: super::trace::event_name(event) };
        let recorded = match event {
            Event::Click { target } => node(target).map(|node| RecordedEvent::Click { node }),
            Event::FocusGained { target } => {
                node(target).map(|node| RecordedEvent::FocusGained { node })
            }
            Event::FocusLost { target } => {
                node(target).map(|node| RecordedEvent::FocusLost { node })
            }
            Event::TextChanged { target, value } => node(target).map(|node| {
                let value = self.redacted(Some(&node), value);
                RecordedEvent::TextChanged { node, value }
            }),
            Event::TextInput { target, text } => {
                let node = optional(target);
                let text = self.redacted(node.as_ref(), text);
                Some(RecordedEvent::TextInput { node, text })
            }
            Event::KeyDown { target, key, modifiers } => {
                Some(self.key(optional(target), *key, *modifiers, false))
            }
            Event::KeyUp { target, key, modifiers } => {
                Some(self.key(optional(target), *key, *modifiers, true))
            }
            Event::WindowResized { size, .. } => {
                Some(RecordedEvent::Resized { width: size.width, height: size.height })
            }
            // A text field's native value is text: a password field's
            // pointer and gesture events carry none.
            _ => None,
        }
        .unwrap_or_else(unreplayable);
        let at_ms = u64::try_from(now.saturating_sub(self.started).as_millis()).unwrap_or(u64::MAX);
        self.inputs.push(RecordedInput { at_ms, event: recorded });
    }

    pub(crate) fn finish(
        self,
        http: Vec<RecordedHttp>,
        mut final_state: BTreeMap<String, serde_json::Value>,
    ) -> Recording {
        for value in final_state.values_mut() {
            self.withhold(value, None);
        }
        Recording {
            version: super::PROTOCOL_VERSION,
            inputs: self.inputs,
            http,
            redacted: self.policy.redact,
            revealed: Some(self.policy.reveal),
            dropped_inputs: self.dropped,
            final_state,
        }
    }
}

/// Where a [`RecordingHttp`] writes the exchanges it sees: each request's
/// method and URL without its query string (`?[redacted]` in its place),
/// and the response's status and headers, secrets removed — its body only
/// when made [`Self::with_bodies`]. At most [`MAX_RECORDED_EXCHANGES`]
/// between [`Self::take`]s.
#[derive(Debug, Clone, Default)]
pub struct HttpTape {
    exchanges: Arc<Mutex<Vec<RecordedHttp>>>,
    bodies: bool,
}

impl HttpTape {
    /// An empty tape that keeps no response bodies.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// This tape, keeping response bodies — so a replay answers with them;
    /// for a session whose responses hold nothing private.
    #[must_use]
    pub fn with_bodies(mut self) -> Self {
        self.bodies = true;
        self
    }

    /// Everything recorded since the last call.
    #[must_use]
    pub fn take(&self) -> Vec<RecordedHttp> {
        std::mem::take(&mut *self.exchanges.lock())
    }
}

/// `url` with its query string replaced by `?[redacted]`, its fragment
/// dropped, and any credentials before the host (`user:secret@`) removed
/// (U37 fix round 1).
fn without_query(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let (head, tail) = url.split_at(end);
    let head = match head.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(authority);
            let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
            format!("{scheme}://{host}{path}")
        }
        None => head.to_owned(),
    };
    if tail.starts_with('?') { format!("{head}?{REDACTED}") } else { head }
}

/// An error's text with every URL in it put through [`without_query`]: a
/// failure names the URL it failed on (a refused redirect's `Location`,
/// an OAuth callback's code and all), and the tape keeps its text.
fn scrubbed(error: &str) -> String {
    error
        .split(' ')
        .map(|word| {
            if !word.contains("://") && !word.contains('?') {
                return word.to_owned();
            }
            let rest = word.trim_start_matches(|c: char| !(c.is_alphanumeric() || c == '/'));
            let before = word.get(..word.len() - rest.len()).unwrap_or_default();
            let url = rest.trim_end_matches(['"', '\'', ')', ',', '.', ':']);
            let after = rest.get(url.len()..).unwrap_or_default();
            format!("{before}{}{after}", without_query(url))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// An HTTP service that records every exchange onto a tape, secrets
/// removed, while passing it through. Installed in place of the real
/// service (`Services::with_http`), with its tape handed to
/// [`Application::record_http`].
pub struct RecordingHttp {
    inner: Arc<dyn HttpService>,
    tape: HttpTape,
}

impl fmt::Debug for RecordingHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordingHttp").finish_non_exhaustive()
    }
}

impl RecordingHttp {
    /// Wraps `inner`, recording onto `tape`.
    #[must_use]
    pub fn new(inner: Arc<dyn HttpService>, tape: HttpTape) -> Self {
        Self { inner, tape }
    }
}

#[async_trait::async_trait]
impl HttpService for RecordingHttp {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let method = request.method().as_str().to_owned();
        let url = without_query(request.url());
        let result = self.inner.execute(request).await;
        let bodies = self.tape.bodies;
        let recorded = match &result {
            Ok(response) => RecordedHttp {
                method,
                url,
                status: Some(response.status()),
                headers: response
                    .headers()
                    .iter()
                    .filter(|(name, _)| {
                        !SECRET_HEADERS.contains(&name.to_ascii_lowercase().as_str())
                    })
                    // Every value goes through the URL scrubber, not a list
                    // of URL-valued headers: `Location`, `Content-Location`,
                    // `Link` and `Refresh` carry URLs (an OAuth callback's
                    // code), and so may a header nobody listed (U37 fix
                    // round 2, R2). Request headers (`Referer`, `Origin`)
                    // are never taped.
                    .map(|(name, value)| (name.clone(), scrubbed(value)))
                    .collect(),
                body: if bodies {
                    String::from_utf8_lossy(response.body_bytes()).into_owned()
                } else {
                    String::new()
                },
                error: None,
                body_withheld: !bodies && !response.body_bytes().is_empty(),
            },
            Err(error) => RecordedHttp {
                method,
                url,
                status: None,
                headers: Vec::new(),
                body: String::new(),
                error: Some(scrubbed(&error.to_string())),
                body_withheld: false,
            },
        };
        let mut exchanges = self.tape.exchanges.lock();
        if exchanges.len() < MAX_RECORDED_EXCHANGES {
            exchanges.push(recorded);
        }
        drop(exchanges);
        result
    }
}

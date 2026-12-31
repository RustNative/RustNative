//! Record, replay, and time travel (`C61`).
//!
//! State changes only through messages, time only through the clock
//! service, and work only through the executor — so replaying the same
//! input and the same service responses against the same program reaches
//! the same state. A [`Recording`] holds the input (by node key and owning
//! component, not by id, so it replays in another process), the HTTP
//! responses a [`RecordingHttp`] saw, and the inspectable state it ended
//! in; [`Recording::replay`] drives an [`crate::Application`] through it, and
//! [`Recording::to_test`] writes it out as a regression test.
//!
//! A recording keeps only what it was told to (`L3-F41`): the text a
//! person typed into a field, the keys that type (letters, the space bar), and
//! pasted text are withheld unless the field's key is one the [`RecordingPolicy`]
//! reveals, and so is every string of the application's own state when
//! recording stops unless the policy reveals its key
//! ([`Recording::final_state`], compared with [`Recording::kept_state`]);
//! anything this format does not replay is kept by its kind alone; the
//! HTTP tape keeps no query string, no credentials, and no body unless
//! made [`HttpTape::with_bodies`], and no error text unless made
//! [`HttpTape::with_error_text`]; and both stop growing at a limit
//! ([`MAX_RECORDED_INPUTS`], [`MAX_RECORDED_EXCHANGES`]). That a text
//! changed is kept, and when: how many letters it has stays visible. Of the
//! keys that made the change, and of an input method's composing, nothing is
//! kept: an accent takes more of them than a letter.
//!
//! Migration (2026-12, `U37`): [`crate::Application::start_recording`] takes a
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

use serde::{Deserialize, Serialize};

use crate::event::{KeyCode, KeyModifiers};
use crate::identity::WindowId;
use crate::lock::Lock;
use crate::log::{scrubbed, without_query};
use crate::secret::REDACTED;
use crate::services::{HttpRequest, HttpResponse, HttpService, Method, ServiceError};

/// The most inputs a recording keeps; later ones are counted, not kept.
pub const MAX_RECORDED_INPUTS: usize = 100_000;

/// The most HTTP exchanges a tape keeps; later ones are not kept.
pub const MAX_RECORDED_EXCHANGES: usize = 10_000;

/// What a recording may keep of what a person typed: by default nothing —
/// every text value, key that types, and paste is withheld (how many
/// there were is not). A field
/// whose key holds a pattern [`Self::reveal`] names, as whole words (the
/// key and the pattern split at every character that is not a letter or a
/// digit), is recorded as typed, so the recording replays it; one whose
/// key contains a pattern [`Self::redact`] names, anywhere, is withheld
/// even then.
///
/// A masked field ([`crate::Node::masked`]) is withheld whatever the policy
/// says (L6-F28).
///
/// ```
/// use rustnative_core::inspect::RecordingPolicy;
///
/// let policy = RecordingPolicy::default().reveal("search").reveal("count").redact("password");
/// assert!(policy.reveals("search-box"));
/// assert!(!policy.reveals("research"), "a whole word only");
/// assert!(!policy.reveals("account"), "a whole word only");
/// assert!(!policy.reveals("password"), "never revealed");
/// assert!(!policy.reveals("note"), "not revealed");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordingPolicy {
    reveal: Vec<String>,
    redact: Vec<String>,
}

impl RecordingPolicy {
    /// Records text entered into fields whose key holds `pattern` as whole
    /// words, and keeps state under such a map key.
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
        self.reveal.iter().any(|pattern| holds_words(key, pattern))
            && !self.redact.iter().any(|pattern| key.contains(pattern.as_str()))
    }
}

/// Whether `key` holds `pattern`'s words, in order and next to each other,
/// each word a run of letters and digits (U37 fix round 3, N2: `count`
/// names `count` and `item-count`, never `account`). A pattern with no
/// word matches as it always did, as text.
fn holds_words(key: &str, pattern: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let pattern_words = words(pattern);
    if pattern_words.is_empty() {
        return key.contains(pattern);
    }
    words(key).windows(pattern_words.len()).any(|window| window == pattern_words.as_slice())
}

/// Response headers whose values are taped (U37 fix round 3, N1): the
/// ones an app reads to handle a body, none of which names a URL. Every
/// other header's value is taped as `[redacted]` (an authorization or a
/// cookie, a `Location`, a `Link`, a header nobody listed).
const TAPED_HEADERS: [&str; 15] = [
    "accept-ranges",
    "age",
    "cache-control",
    "content-encoding",
    "content-language",
    "content-length",
    "content-range",
    "content-type",
    "date",
    "etag",
    "expires",
    "last-modified",
    "retry-after",
    "vary",
    "x-conformance",
];

/// The value of the response header `name` as taped: kept only for a
/// header in [`TAPED_HEADERS`] and only in a form that cannot carry a
/// query, a fragment, credentials or a path (no `?`, `#`, `@`, `\`, `%`,
/// `//` or `:/`, and no leading `/`), and `[redacted]` otherwise. The rule
/// fails closed: a form it does not know is withheld, never parsed.
fn taped_header(name: &str, value: &str) -> String {
    let listed = TAPED_HEADERS.contains(&name.to_ascii_lowercase().as_str());
    let plain = !value.contains(['?', '#', '@', '\\', '%'])
        && !value.contains("//")
        && !value.contains(":/")
        && !value.trim_start().starts_with('/');
    if listed && plain { value.to_owned() } else { REDACTED.to_owned() }
}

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
        /// Whether it was down already ([`crate::Event::KeyDown`]). Left out,
        /// and read, as false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        repeated: bool,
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
    /// Any text into a masked field, or a key that types (a letter, the space
    /// bar) where the recording reveals nothing and no change of text says
    /// that it did (a container, a number, a letter with Ctrl): that it
    /// happened, not what it was.
    Withheld {
        /// The target.
        node: Option<NodeRef>,
        /// `KeyDown` or `KeyUp`; `TextChanged` or `TextInput` into a masked
        /// field.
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
    /// The response's headers, each value `[redacted]` unless it is a
    /// header known to carry no URL, in a plain form.
    pub headers: Vec<(String, String)>,
    /// The response's body, as UTF-8 (lossily); empty unless the tape
    /// keeps bodies ([`HttpTape::with_bodies`]).
    pub body: String,
    /// That the request failed, when it did: `"[redacted]"`, since an
    /// error's text is free text (a refused redirect names its whole
    /// `Location`, token and all), unless the tape keeps error text
    /// ([`HttpTape::with_error_text`]). A replay fails the request with a
    /// [`ServiceError`] carrying this text (U37 fix round 4, N1b).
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
    /// path relative to the root (see [`crate::ComponentTree::relative_states`]).
    /// Outside a map key the policy reveals, every string and number reads
    /// `"[redacted]"` and every map key `"[redacted]<n>"`, `n` its place in
    /// its map; what a revealed key holds is kept whole. A segment of the
    /// key path the policy does not reveal reads `"[redacted]<n>"`, `n` the
    /// path's place among the paths, since a component may be keyed by
    /// typed text. Compare a state with [`Self::kept_state`] (U37 fix
    /// rounds 1, 3 and 4).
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
    /// `state` with what this recording withheld from its final state
    /// withheld the same way, to compare with [`Self::final_state`]: a
    /// replay can only be checked against what was kept.
    #[must_use]
    pub fn kept_state(
        &self,
        state: BTreeMap<String, serde_json::Value>,
    ) -> BTreeMap<String, serde_json::Value> {
        state
            .into_iter()
            .enumerate()
            .map(|(place, (path, mut value))| {
                let path = withheld_path(&path, place, |segment| !self.is_redacted(segment));
                if let Some(recorded) = self.final_state.get(&path) {
                    mask(&mut value, recorded);
                }
                (path, value)
            })
            .collect()
    }

    pub(crate) fn is_redacted(&self, key: &str) -> bool {
        self.redacted.iter().any(|pattern| key.contains(pattern.as_str()))
            || self
                .revealed
                .as_deref()
                .is_some_and(|revealed| !revealed.iter().any(|pattern| holds_words(key, pattern)))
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
            // `[redacted]<n>` names the map's `n`th key.
            let keys: Vec<String> = map.keys().cloned().collect();
            for name in kept.keys().filter(|name| name.starts_with(REDACTED)) {
                let place = name.get(REDACTED.len()..).and_then(|n| n.parse::<usize>().ok());
                let key =
                    place.and_then(|place| keys.get(place)).filter(|key| !kept.contains_key(*key));
                if let Some(item) = key.and_then(|key| map.remove(key)) {
                    map.insert(name.clone(), item);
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

/// Component key path `path` with every segment `reveals` refuses read as
/// `[redacted]<place>`, `place` the path's place among the paths (U37 fix
/// round 4, N5): a component keyed by typed text names it in its path.
fn withheld_path(path: &str, place: usize, reveals: impl Fn(&str) -> bool) -> String {
    path.split('/')
        .map(|segment| {
            if segment.is_empty() || reveals(segment) {
                segment.to_owned()
            } else {
                format!("{REDACTED}{place}")
            }
        })
        .collect::<Vec<_>>()
        .join("/")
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
    pub(crate) started: Duration,
    policy: RecordingPolicy,
    pub(crate) inputs: Vec<RecordedInput>,
    /// The most it keeps; [`MAX_RECORDED_INPUTS`] but in a test.
    pub(crate) limit: usize,
    pub(crate) dropped: u64,
}

/// Whether `key` changes the text of a field it is pressed in. A letter with
/// Ctrl or the meta key is a shortcut; with Alt too it types (`AltGr`).
pub(crate) const fn types(key: KeyCode, modifiers: KeyModifiers) -> bool {
    matches!(key, KeyCode::Character(_) | KeyCode::Space)
        && (modifiers.alt || !(modifiers.ctrl || modifiers.meta))
}

impl Recorder {
    pub(crate) fn new(started: Duration, policy: RecordingPolicy) -> Self {
        Self { started, policy, inputs: Vec::new(), limit: MAX_RECORDED_INPUTS, dropped: 0 }
    }

    pub(crate) fn reveals(&self, node: Option<&NodeRef>) -> bool {
        node.is_some_and(|node| self.policy.reveals(&node.key))
    }

    pub(crate) fn redacted(&self, node: Option<&NodeRef>, text: &str) -> String {
        if self.reveals(node) { text.to_owned() } else { REDACTED.to_owned() }
    }

    /// Withholds from the state `value` what may hold typed text, failing
    /// closed (U37 fix round 3, N2): every string and number, and every map
    /// key, unless it sits under a map key the policy reveals, which keeps
    /// what it holds whole. State mirrors what was typed under names of its
    /// own and in forms of its own (a PIN parsed into a number, a tag
    /// trimmed into a map key), so only what the policy names is known not
    /// to. A bool carries one bit and is kept.
    fn withhold(&self, value: &mut serde_json::Value) {
        use serde_json::Value;
        match value {
            Value::String(_) | Value::Number(_) => *value = Value::String(REDACTED.to_owned()),
            Value::Bool(_) | Value::Null => {}
            Value::Array(items) => items.iter_mut().for_each(|item| self.withhold(item)),
            Value::Object(map) => {
                for (index, (key, mut item)) in std::mem::take(map).into_iter().enumerate() {
                    if self.policy.reveals(&key) {
                        map.insert(key, item);
                    } else {
                        self.withhold(&mut item);
                        map.insert(format!("{REDACTED}{index}"), item);
                    }
                }
            }
        }
    }

    /// A key event: a key that types, at what is not revealed, is withheld,
    /// and one without a name leaves nothing. What types into a text field
    /// does not come here ([`Self::record`]). `press` is `None` for a release,
    /// and else whether the press is a repeated one.
    pub(crate) fn key(
        &self,
        node: Option<NodeRef>,
        key: KeyCode,
        modifiers: KeyModifiers,
        press: Option<bool>,
        masked: bool,
        pressed: bool,
    ) -> Option<RecordedEvent> {
        if masked || !self.reveals(node.as_ref()) {
            let kind = if press.is_some() { "KeyDown" } else { "KeyUp" }.to_owned();
            // Each key by name, so that a new one is asked about here: where
            // the spaces and the accents of a password are says much of it.
            match key {
                KeyCode::Character(_) => return Some(RecordedEvent::Withheld { node, kind }),
                KeyCode::Space if !pressed => {
                    return Some(RecordedEvent::Withheld { node, kind });
                }
                // A dead key, or one that types nothing, as Shift alone is on
                // some hosts: it would say where an accent or a capital is.
                KeyCode::Unknown(_) => return None,
                KeyCode::Space
                | KeyCode::Enter
                | KeyCode::Tab
                | KeyCode::Escape
                | KeyCode::Backspace
                | KeyCode::ArrowLeft
                | KeyCode::ArrowRight
                | KeyCode::ArrowUp
                | KeyCode::ArrowDown
                | KeyCode::Delete
                | KeyCode::Insert
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Function(_) => {}
            }
        }
        Some(match press {
            None => RecordedEvent::KeyUp { node, key, modifiers },
            Some(repeated) => RecordedEvent::KeyDown { node, key, modifiers, repeated },
        })
    }

    pub(crate) fn finish(
        self,
        http: Vec<RecordedHttp>,
        final_state: BTreeMap<String, serde_json::Value>,
    ) -> Recording {
        let final_state = final_state
            .into_iter()
            .enumerate()
            .map(|(place, (path, mut value))| {
                self.withhold(&mut value);
                (withheld_path(&path, place, |segment| self.policy.reveals(segment)), value)
            })
            .collect();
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
/// and the response's status and headers, each value `[redacted]` but a
/// plain one of a header known to name no URL — its body only
/// when made [`Self::with_bodies`], and a failure's text only when made
/// [`Self::with_error_text`]. At most [`MAX_RECORDED_EXCHANGES`]
/// between [`Self::take`]s.
#[derive(Debug, Clone)]
pub struct HttpTape {
    exchanges: Arc<Lock<Vec<RecordedHttp>>>,
    bodies: bool,
    error_text: bool,
    /// The most it keeps; [`MAX_RECORDED_EXCHANGES`] but in a test.
    limit: usize,
}

impl Default for HttpTape {
    fn default() -> Self {
        Self {
            exchanges: Arc::default(),
            bodies: false,
            error_text: false,
            limit: MAX_RECORDED_EXCHANGES,
        }
    }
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

    /// This tape, keeping a failed request's error text, with the query,
    /// fragment and credentials of each URL in it removed — for a session
    /// whose errors name nothing private. Without it a failure is taped as
    /// `[redacted]`: that it failed, not why (U37 fix round 4, N1b).
    #[must_use]
    pub fn with_error_text(mut self) -> Self {
        self.error_text = true;
        self
    }

    /// Everything recorded since the last call.
    #[must_use]
    pub fn take(&self) -> Vec<RecordedHttp> {
        std::mem::take(&mut *self.exchanges.lock())
    }
}

/// An HTTP service that records every exchange onto a tape, secrets
/// removed, while passing it through. Installed in place of the real
/// service (`Services::with_http`), with its tape handed to
/// [`crate::Application::record_http`].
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
        let (bodies, error_text) = (self.tape.bodies, self.tape.error_text);
        let recorded = match &result {
            Ok(response) => RecordedHttp {
                method,
                url,
                status: Some(response.status()),
                headers: response
                    .headers()
                    .iter()
                    .map(|(name, value)| (name.clone(), taped_header(name, value)))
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
                error: Some(if error_text {
                    scrubbed(&error.to_string())
                } else {
                    REDACTED.to_owned()
                }),
                body_withheld: false,
            },
        };
        let mut exchanges = self.tape.exchanges.lock();
        if exchanges.len() < self.tape.limit {
            exchanges.push(recorded);
        }
        drop(exchanges);
        result
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
mod tests {
    use super::*;

    struct Answers;

    #[async_trait::async_trait]
    impl HttpService for Answers {
        async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
            Ok(HttpResponse::new(200, Vec::new(), Vec::new()))
        }
    }

    // L3-F41
    #[test]
    fn a_tape_keeps_the_first_exchanges_until_it_is_taken() {
        assert_eq!(HttpTape::new().limit, MAX_RECORDED_EXCHANGES);
        let tape = HttpTape { limit: 2, ..HttpTape::new() };
        let http = RecordingHttp::new(Arc::new(Answers), tape.clone());
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let fetch = |path: &str| {
            let request = HttpRequest::get(format!("https://api.example.com/{path}"));
            assert!(runtime.block_on(http.execute(request)).is_ok(), "the caller is answered");
        };
        let kept = || tape.take().into_iter().map(|exchange| exchange.url).collect::<Vec<_>>();
        for path in ["1", "2", "3"] {
            fetch(path);
        }
        assert_eq!(kept(), ["https://api.example.com/1", "https://api.example.com/2"]);
        fetch("4");
        assert_eq!(kept(), ["https://api.example.com/4"], "taken, it has room again");
    }
}

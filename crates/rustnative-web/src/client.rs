//! Client components (`PLAN.md` Web milestone A): client logic, written as
//! ordinary Rust in a restricted subset, that runs in the browser as
//! JavaScript generated at compile time — and, on every other target and on
//! the server, as the Rust it is.
//!
//! A client component is a module marked `#[rustnative_web::client]`
//! holding a state type and its `update`, `view`, and optionally `message`
//! and `init`:
//!
//! ```ignore
//! #[rustnative_web::client]
//! pub mod counter {
//!     use rustnative_core::{Event, Node, NodeId, rsx};
//!     use rustnative_web::Effects;
//!
//!     #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
//!     pub struct Counter { pub count: i32 }
//!
//!     impl Counter {
//!         pub fn update(&mut self, event: Event, _fx: &mut Effects<()>) {
//!             if let Event::Click { target } = event {
//!                 if target == NodeId::from_key("add") { self.count += 1; }
//!             }
//!         }
//!         pub fn view(&self) -> Node {
//!             rsx! {
//!                 <Column key="counter">
//!                     <Label key="count" text={format!("Count: {}", self.count)} />
//!                     <Button key="add" text="Add" />
//!                 </Column>
//!             }
//!         }
//!     }
//! }
//! // `counter::Island` is a `Component` whose props are its initial state:
//! // `<counter::Island key="c" count={3} />`.
//! ```
//!
//! The macro implements [`ClientLogic`] for the state type — its generated
//! JavaScript, the CSS its class strings need, the server functions it
//! calls — and leaves the Rust as written, except that integer arithmetic
//! becomes the checked arithmetic of [`rt`], so an overflow is the same
//! error in both languages. [`Client`] is the component that runs it.
//!
//! Effects — a server call, a navigation, a timer, the clipboard — are
//! requested through [`Effects`] rather than performed in `update`: the
//! browser's runtime carries them out there, and [`Client::render`] carries
//! them out through the tree's services everywhere else.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use crate::capability::CapabilityError;
use rustnative_core::server_fn::{ServerFn, ServerFnError};
use rustnative_core::services::CallerHeaders;
use rustnative_core::wire::{WireKeys, WirePlace};
use rustnative_core::{
    Component, ComponentContext, ComponentId, ComponentTree, Event, HttpRequest, HttpResponse,
    Method, Node, NodeId, Services,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// A client component's compiled form: what the `#[client]` macro writes for
/// the browser.
#[derive(Debug)]
pub struct ClientModule {
    /// Its name (the module's), unique in the application.
    pub name: &'static str,
    /// Its JavaScript: an ES module whose default export takes the runtime
    /// and returns `{ update, message, init, view }`.
    pub js: &'static str,
    /// The CSS its class strings need: `(class, rule)`.
    pub css: &'static [(&'static str, &'static str)],
    /// The theme tokens those rules refer to.
    pub tokens: &'static [&'static str],
    /// The server functions it calls: `(type name, path)`.
    pub server_fns: &'static [(&'static str, &'static str)],
    /// The Rust file its logic is in, for source maps.
    pub file: &'static str,
    /// For each line of [`Self::js`], the Rust line it came from (`0`: none).
    pub lines: &'static [u32],
}

impl ClientModule {
    /// The hash its URL carries, so the URL changes when the code does and
    /// the file can be cached forever.
    #[must_use]
    pub fn hash(&self) -> String {
        crate::hash::class_name("", self.js)
    }

    /// Its URL below `base` (the runtime's asset path, `/_rn/`).
    #[must_use]
    pub fn url(&self, base: &str) -> String {
        format!("{base}m/{}.{}.js", self.name, self.hash())
    }

    /// Its source map (Source Map v3): each generated line to the line of
    /// Rust it came from, so a browser's debugger and error stacks show the
    /// client logic as written. Served beside the module in development.
    #[must_use]
    pub fn source_map(&self) -> String {
        let mut mappings = String::new();
        let mut previous_line: i64 = 0;
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                mappings.push(';');
            }
            // A line with no span of its own belongs to the statement before
            // it (a statement can expand to several lines).
            let line = if *line == 0 {
                if index == 0
                    || previous_line == 0 && self.lines[..index].iter().all(|line| *line == 0)
                {
                    continue;
                }
                previous_line
            } else {
                i64::from(*line) - 1
            };
            // generated column 0, source 0 (a delta of 0 after the first),
            // source line as a delta, source column 0.
            vlq(&mut mappings, 0);
            vlq(&mut mappings, 0);
            vlq(&mut mappings, line - previous_line);
            vlq(&mut mappings, 0);
            previous_line = line;
        }
        serde_json::json!({
            "version": 3,
            "file": format!("{}.{}.js", self.name, self.hash()),
            "sources": [self.file.replace('\\', "/")],
            "names": [],
            "mappings": mappings,
        })
        .to_string()
    }
}

/// Appends `value` as a Base64 VLQ (the source map encoding).
fn vlq(out: &mut String, value: i64) {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut rest = if value < 0 { ((-value) << 1) | 1 } else { value << 1 };
    loop {
        let mut digit = rest & 0b1_1111;
        rest >>= 5;
        if rest > 0 {
            digit |= 0b10_0000;
        }
        out.push(char::from(DIGITS[usize::try_from(digit).unwrap_or(0)]));
        if rest == 0 {
            break;
        }
    }
}

/// A client component's logic; implemented by `#[client]`.
///
/// Not to be implemented by hand: it may get a method without a default, which
/// the macro of the same version then writes.
pub trait ClientLogic: Clone + PartialEq + Serialize + DeserializeOwned + 'static {
    /// What its effects answer with.
    type Message: Send + 'static;

    /// Its compiled form.
    const MODULE: &'static ClientModule;

    /// Handles `event`.
    fn update(&mut self, event: Event, fx: &mut Effects<Self::Message>);

    /// Handles an effect's answer.
    fn message(&mut self, message: Self::Message, fx: &mut Effects<Self::Message>) {
        let _ = (message, fx);
    }

    /// Runs once where the component comes alive: in the browser when it
    /// attaches, and natively when it mounts — never while a server renders
    /// its initial state.
    fn init(&mut self, fx: &mut Effects<Self::Message>) {
        let _ = fx;
    }

    /// Its view.
    fn view(&self) -> Node;
}

pub(crate) type Task<M> = Pin<Box<dyn Future<Output = Option<M>> + Send>>;
type Perform<M> = Box<dyn FnOnce(&Services) -> Option<Task<M>> + Send>;

/// One requested effect: what it is (for tests and the inspector) and how a
/// native host carries it out.
pub struct Effect<M> {
    /// What it is, as the browser's runtime names it (`call`, `navigate`,
    /// `after`, …).
    pub kind: &'static str,
    /// Its arguments, as the browser's runtime receives them.
    pub args: serde_json::Value,
    perform: Perform<M>,
}

impl<M> Effect<M> {
    /// Carries the effect out through services, as a native host does:
    /// the task that answers it, if it answers.
    #[must_use]
    pub fn perform(
        self,
        services: &Services,
    ) -> Option<Pin<Box<dyn Future<Output = Option<M>> + Send>>> {
        (self.perform)(services)
    }
}

impl<M> std::fmt::Debug for Effect<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Effect")
            .field("kind", &self.kind)
            .field("args", &self.args)
            .finish_non_exhaustive()
    }
}

/// Where a native client component's server calls go, and what they carry:
/// a `Services` extension. Its `Debug` names the headers and prints none of
/// their values. It prints the server as it is written, so a password does not
/// belong in it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClientConfig {
    /// The server's base URL (`https://example.com`).
    pub server: String,
    /// Headers every call carries (an `Authorization`): encrypted or to this
    /// machine only ([`CallerHeaders`]), or the call is an error and nothing is
    /// sent.
    pub headers: Vec<(String, String)>,
    /// Sends the headers over plain `http` to another machine too, where anyone
    /// on the way can read them. For a network that you trust.
    pub allow_plain_http: bool,
}

impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("server", &self.server)
            .field("headers", &crate::request::names(&self.headers))
            .field("allow_plain_http", &self.allow_plain_http)
            .finish()
    }
}

/// Where a native client component's navigations go: a `Services`
/// extension a host with its own router provides.
pub trait Navigate: Send + Sync {
    /// Go to `url`.
    fn navigate(&self, url: &str);
    /// Go back.
    fn back(&self);
}

/// Page-shared values between client components, by topic: a `Services`
/// extension. In the browser the runtime keeps them for the page.
#[derive(Default)]
pub struct Topics {
    values: Mutex<BTreeMap<String, serde_json::Value>>,
    subscribers: Mutex<Vec<Subscriber>>,
}

/// One component's subscription to one topic. The component owns what it
/// receives into: once it is unmounted the subscription is over, with
/// nothing to unsubscribe (`L7-F15`).
struct Subscriber {
    topic: String,
    channel: Weak<Channel>,
}

impl std::fmt::Debug for Topics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Topics").finish_non_exhaustive()
    }
}

impl Topics {
    /// Sets `topic` to `value` and tells its subscribers. Each turns it into
    /// a message in its own component's task, so a subscriber may publish
    /// and subscribe itself.
    #[expect(clippy::needless_pass_by_value, reason = "a value is made to be published")]
    pub fn publish(&self, topic: &str, value: serde_json::Value) {
        // Set, then queued, while the list is locked: every subscriber hears
        // the values in the order they were set, and who has heard one finds
        // it, or a later one, in `get`. Only the framework's own code
        // runs under that lock: the tasks are woken after it.
        let subscribers = self.subscribed();
        let told: Vec<Arc<Channel>> = subscribers
            .iter()
            .filter(|subscriber| subscriber.topic == topic)
            .filter_map(|subscriber| subscriber.channel.upgrade())
            .collect();
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        values.insert(topic.to_owned(), value.clone());
        drop(values);
        for channel in &told {
            channel.put(value.clone());
        }
        drop(subscribers);
        for channel in told {
            channel.wake();
        }
    }

    /// `topic`'s current value.
    #[must_use]
    pub fn get(&self, topic: &str) -> Option<serde_json::Value> {
        self.values.lock().unwrap_or_else(PoisonError::into_inner).get(topic).cloned()
    }

    /// How many live subscriptions `topic` has.
    #[must_use]
    pub fn subscriber_count(&self, topic: &str) -> usize {
        self.subscribed().iter().filter(|subscriber| subscriber.topic == topic).count()
    }

    /// The subscriptions whose components are still mounted; the others are
    /// forgotten here.
    fn subscribed(&self) -> MutexGuard<'_, Vec<Subscriber>> {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(PoisonError::into_inner);
        subscribers.retain(|subscriber| subscriber.channel.strong_count() > 0);
        subscribers
    }
}

/// The effects a client component requests from `update`, `message`, or
/// `init`; see the [module documentation](self).
pub struct Effects<M> {
    queue: Vec<Effect<M>>,
    subscriptions: Vec<Subscribe<M>>,
}

impl<M> Default for Effects<M> {
    fn default() -> Self {
        Self { queue: Vec::new(), subscriptions: Vec::new() }
    }
}

impl<M> std::fmt::Debug for Effects<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(&self.queue).finish()
    }
}

impl<M: Send + 'static> Effects<M> {
    /// No effects.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The requested effects, in order.
    #[must_use]
    pub fn requested(&self) -> &[Effect<M>] {
        &self.queue
    }

    /// Takes the requested effects.
    pub fn take(&mut self) -> Vec<Effect<M>> {
        std::mem::take(&mut self.queue)
    }

    fn take_subscriptions(&mut self) -> Vec<Subscribe<M>> {
        std::mem::take(&mut self.subscriptions)
    }

    pub(crate) fn push(
        &mut self,
        kind: &'static str,
        args: serde_json::Value,
        perform: impl FnOnce(&Services) -> Option<Task<M>> + Send + 'static,
    ) {
        self.queue.push(Effect { kind, args, perform: Box::new(perform) });
    }

    /// Calls server function `F` with `input`; `reply` turns its answer into
    /// a message.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "the input is owned at the call site, as a native call reads"
    )]
    pub fn call<F: ServerFn>(
        &mut self,
        input: F::Input,
        reply: impl FnOnce(Result<F::Output, ServerFnError>) -> M + Send + 'static,
    ) {
        let body = serde_json::to_value(&input);
        let args = serde_json::json!([F::PATH, body.as_ref().ok()]);
        self.push("call", args, move |services| {
            let http = services.http().cloned();
            let config = services
                .extension::<ClientConfig>()
                .map(|config| (*config).clone())
                .unwrap_or_default();
            Some(Box::pin(async move {
                let result = match (http, body) {
                    (Some(http), Ok(body)) => {
                        let mut caller = CallerHeaders::from(config.headers);
                        if config.allow_plain_http {
                            caller = caller.allow_plain_http();
                        }
                        let request = caller
                            .on(HttpRequest::new(Method::Post, F::url(&config.server))
                                .body(body.to_string().into_bytes()))
                            .and_then(|request| request.header("content-type", "application/json"))
                            .and_then(|request| request.header("accept", "application/json"));
                        match request {
                            Ok(request) => match http.execute(request).await {
                                Ok(response) => decode::<F::Output>(&response),
                                Err(error) => Err(ServerFnError::Transport(error.to_string())),
                            },
                            Err(error) => Err(ServerFnError::Transport(error.to_string())),
                        }
                    }
                    (None, _) => Err(ServerFnError::Transport("no HTTP service".into())),
                    (_, Err(error)) => Err(ServerFnError::Decode(error.to_string())),
                };
                Some(reply(result))
            }))
        });
    }

    /// Delivers `message` after `milliseconds`.
    pub fn after(&mut self, milliseconds: u64, message: M) {
        // The delay is the tree's own clock's: `Client::render` sleeps
        // through the component's context before this answers.
        self.push("after", serde_json::json!([milliseconds]), move |_| {
            Some(Box::pin(async move { Some(message) }))
        });
    }

    /// Navigates to `url`: in the browser a same-origin page is fetched and
    /// swapped in place (Web milestone G); natively the host's
    /// [`Navigate`] extension decides.
    pub fn navigate(&mut self, url: impl Into<String>) {
        let url = url.into();
        self.push("navigate", serde_json::json!([url.clone()]), move |services| {
            if let Some(navigate) = services.extension::<Box<dyn Navigate>>() {
                navigate.navigate(&url);
            }
            None
        });
    }

    /// Goes back in the history.
    pub fn back(&mut self) {
        self.push("back", serde_json::json!([]), |services| {
            if let Some(navigate) = services.extension::<Box<dyn Navigate>>() {
                navigate.back();
            }
            None
        });
    }

    /// Moves keyboard focus to the node keyed `key` in this component.
    pub fn focus(&mut self, key: impl Into<String>) {
        self.push("focus", serde_json::json!([key.into()]), |_| None);
    }

    /// Puts `text` on the clipboard.
    pub fn copy(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.push("copy", serde_json::json!([text.clone()]), move |services| {
            let clipboard = services.clipboard().cloned()?;
            Some(Box::pin(async move {
                #[expect(clippy::let_underscore_must_use, reason = "a fire-and-forget command: the client has no channel to report its failure back")]
                let _ = clipboard.write_text(text).await;
                None
            }))
        });
    }

    /// Keeps `value` under `key` on this device (Web Storage in the
    /// browser, the storage service elsewhere); the reply says whether it
    /// was kept: a full or refused storage, or a value that does not
    /// serialize, is an error, and nothing is written (`L7-F17`).
    ///
    /// Migration (2026-12): it takes a `reply`; before, a failure was lost.
    pub fn store(
        &mut self,
        key: impl Into<String>,
        value: &impl Serialize,
        reply: impl FnOnce(Result<(), CapabilityError>) -> M + Send + 'static,
    ) {
        let key = key.into();
        let value = state_json(value).map_err(CapabilityError::failed);
        let args = serde_json::json!([key.clone(), value.as_ref().ok()]);
        self.push("store", args, move |services| {
            Some(crate::capability::keep(services, key, value, reply))
        });
    }

    /// Reads what [`Self::store`] kept under `key`: `Ok(None)` if nothing
    /// is, and an error if it could not be read, so an application does not
    /// take a failing storage for an empty one (`L7-F17`).
    ///
    /// Migration (2026-12): `reply` took `Option<T>`.
    pub fn load<T: DeserializeOwned + Send + 'static>(
        &mut self,
        key: impl Into<String>,
        reply: impl FnOnce(Result<Option<T>, CapabilityError>) -> M + Send + 'static,
    ) {
        let key = key.into();
        self.push("load", serde_json::json!([key.clone()]), move |services| {
            Some(crate::capability::kept(services, key, reply))
        });
    }

    /// Posts a notification.
    pub fn notify(&mut self, title: impl Into<String>, body: impl Into<String>) {
        let (title, body) = (title.into(), body.into());
        self.push("notify", serde_json::json!([title.clone(), body.clone()]), move |services| {
            let system = services.system().cloned()?;
            Some(Box::pin(async move {
                #[expect(clippy::let_underscore_must_use, reason = "a fire-and-forget command: the client has no channel to report its failure back")]
                let _ = system.notify(title, body).await;
                None
            }))
        });
    }

    /// Sends an HTTP request through the `HttpService`; `reply` turns the
    /// response into a message. Client logic compiled to JavaScript has
    /// `http_get` and `http_post`: the translator refuses this one.
    pub fn fetch(
        &mut self,
        request: HttpRequest,
        reply: impl FnOnce(Result<HttpResponse, CapabilityError>) -> M + Send + 'static,
    ) {
        let args = serde_json::json!([
            request.url(),
            request.method().as_str(),
            std::str::from_utf8(request.body_bytes())
                .map_or_else(|_| serde_json::json!(request.body_bytes()), Into::into)
        ]);
        self.push("fetch", args, move |services| {
            let http = services.http().cloned();
            Some(Box::pin(async move {
                let result = match http {
                    Some(http) => http.execute(request).await.map_err(CapabilityError::failed),
                    None => Err(CapabilityError::Unavailable),
                };
                Some(reply(result))
            }))
        });
    }

    /// Sets the page-shared value `topic` (see [`Topics`]).
    ///
    /// # Panics
    ///
    /// `value` cannot cross to the browser ([`state_json`]): as client
    /// arithmetic that overflows, a mistake in the logic, stopped the same
    /// way.
    #[expect(clippy::panic, reason = "documented: a value no island could read is a mistake")]
    pub fn publish(&mut self, topic: impl Into<String>, value: &impl Serialize) {
        let topic = topic.into();
        let value = match state_json(value) {
            Ok(value) => value,
            Err(error) => panic!("the value published to {topic:?}: {error}"),
        };
        self.push("publish", serde_json::json!([topic.clone(), value.clone()]), move |services| {
            if let Some(topics) = services.extension::<Topics>() {
                topics.publish(&topic, value);
            }
            None
        });
    }

    /// Hands a file to the person to save.
    pub fn download(&mut self, name: impl Into<String>, text: impl Into<String>) {
        self.push("download", serde_json::json!([name.into(), text.into()]), |_| None);
    }

    /// Calls hand-written JavaScript — the native escape hatch for what the
    /// client subset does not express: `function` exported by the module at
    /// `module` (a URL the page can import), with `args`. Natively there is
    /// no JavaScript, and `reply` receives [`CapabilityError::Unavailable`].
    pub fn js(
        &mut self,
        module: impl Into<String>,
        function: impl Into<String>,
        args: serde_json::Value,
        reply: impl FnOnce(Result<serde_json::Value, CapabilityError>) -> M + Send + 'static,
    ) {
        self.push(
            "js",
            serde_json::Value::Array(vec![module.into().into(), function.into().into(), args]),
            move |_| Some(Box::pin(async move { Some(reply(Err(CapabilityError::Unavailable))) })),
        );
    }
}

impl<M: Send + 'static> Effects<M> {
    /// Subscribes to the page-shared value `topic`: `reply` turns each new
    /// value into a message, for as long as the component lives. Natively
    /// this needs a [`Topics`] extension.
    pub fn subscribe<T: DeserializeOwned + Send + 'static>(
        &mut self,
        topic: impl Into<String>,
        reply: impl Fn(T) -> M + Send + Sync + 'static,
    ) {
        let topic = topic.into();
        let topic_name = topic.clone();
        self.subscriptions.push(Box::new(move |services: &Services| {
            let topics = services.extension::<Topics>()?;
            let channel = Arc::new(Channel::default());
            // The value it already has comes first, as in the browser. The
            // list stays locked from reading it until the subscription is
            // there: `publish` sets a value under the same lock, so one
            // published meanwhile is either the value read here or queued
            // after it, never missed (`L7-F15`). `reply` runs later, in the
            // component's task, where it may use the topics itself.
            let mut subscribed = topics.subscribed();
            if let Some(value) = topics.get(&topic) {
                channel.put(value);
            }
            subscribed.push(Subscriber { topic, channel: Arc::downgrade(&channel) });
            drop(subscribed);
            let reply: Reply<M> =
                Arc::new(move |value| serde_json::from_value::<T>(value).ok().map(&reply));
            Some((channel, reply))
        }));
        self.push("subscribe", serde_json::json!([topic_name]), |_| None);
    }
}

/// A topic's values on their way to one component, awaited one at a time.
#[derive(Default)]
struct Channel {
    queue: Mutex<(std::collections::VecDeque<serde_json::Value>, Option<std::task::Waker>)>,
}

impl Channel {
    /// Queues `value`; [`Self::wake`] then tells who waits for it.
    fn put(&self, value: serde_json::Value) {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).0.push_back(value);
    }

    fn wake(&self) {
        let waker = self.queue.lock().unwrap_or_else(PoisonError::into_inner).1.take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    async fn take(&self) -> serde_json::Value {
        std::future::poll_fn(|context| {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(value) = queue.0.pop_front() {
                std::task::Poll::Ready(value)
            } else {
                queue.1 = Some(context.waker().clone());
                std::task::Poll::Pending
            }
        })
        .await
    }
}

/// What a subscription makes of a value: a message, or nothing of one that
/// is not of its type.
type Reply<M> = Arc<dyn Fn(serde_json::Value) -> Option<M> + Send + Sync>;

/// The next message of a subscription.
async fn next_message<M>(channel: Arc<Channel>, reply: Reply<M>) -> M {
    loop {
        if let Some(message) = reply(channel.take().await) {
            return message;
        }
    }
}

type Subscribe<M> = Box<dyn FnOnce(&Services) -> Option<(Arc<Channel>, Reply<M>)> + Send>;

/// A server function's answer: its output, or the error the server gave.
fn decode<T: DeserializeOwned>(response: &HttpResponse) -> Result<T, ServerFnError> {
    if !(200..300).contains(&response.status()) {
        let message = serde_json::from_slice::<serde_json::Value>(response.body_bytes())
            .ok()
            .and_then(|value| value.get("error")?.as_str().map(str::to_owned))
            .unwrap_or_default();
        return Err(ServerFnError::Server { status: response.status(), message });
    }
    serde_json::from_slice(response.body_bytes())
        .map_err(|error| ServerFnError::Decode(rustnative_core::log::json_error(&error)))
}

/// Where a render is happening: a server rendering a page's initial state
/// sets this `Services` extension, and a client component then neither
/// runs `init` nor performs effects, and registers itself as an island.
#[derive(Debug, Default)]
pub struct ServerRender {
    islands: Mutex<Vec<Island>>,
    marks: Mutex<RenderMarks>,
}

/// What a render's components noted besides islands.
#[derive(Debug, Default)]
struct RenderMarks {
    /// What each render of a component noted of its nodes, by the component
    /// and the render's number.
    notes: HashMap<(ComponentId, u64), HashMap<NodeId, Note>>,
    /// The streamed boundaries there have been, in the order first rendered.
    boundaries: Vec<NodeId>,
    /// Components that read the request. One that did stays so: what it read
    /// may be in its state.
    dynamic: HashSet<ComponentId>,
    /// The nodes whose address was refused, and what of it nobody was told
    /// yet: a render has several passes, and each notes them all.
    refused: HashSet<NodeId>,
    untold: Vec<String>,
}

/// What a component's render says a page is to make of a node. A page goes by
/// what the render said that the component shows, all of it: a node that one
/// says nothing of is what it is in the tree, whatever an earlier one said
/// (`L7-F1`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Note {
    /// A form, and where it posts.
    Form(crate::html::SafeUrl),
    /// A link, and where it goes.
    Link(crate::html::SafeUrl),
    /// A streamed boundary, and whether it has its content.
    Boundary(bool),
}

/// The identity the tree gives node `key` of component `owner` — the
/// same scoping `ComponentTree` applies to every node a component renders.
#[must_use]
pub fn global_id(owner: ComponentId, key: &str) -> NodeId {
    NodeId::in_component(owner, key)
}

/// What a page's interactive subtree needs in the browser.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Island {
    /// The component whose view is the subtree's root.
    pub owner: ComponentId,
    /// Where another process goes on with the subtree (live and WebAssembly):
    /// the component that placed it. Its child is that process's root, the
    /// owner itself or a component that shows nothing but the owner.
    pub placed_by: Option<ComponentId>,
    /// How it runs in the browser.
    pub kind: IslandKind,
    /// Its state, as the browser receives it.
    pub state: serde_json::Value,
    /// Its state is kept in the browser's storage and outlives the page
    /// ([`Persisted`]).
    pub persist: bool,
}

/// How an island runs in the browser.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub(crate) enum IslandKind {
    /// Generated JavaScript.
    Client(&'static ClientModule),
    /// A component in a WebAssembly module (`crate::wasm`).
    Wasm {
        /// The module's name.
        module: &'static str,
        /// The component's name in it.
        component: &'static str,
        /// What its place on the page knows and the module does not, its
        /// language first. Its tree has it before it renders, as the
        /// server's had.
        env: WirePlace,
        /// Whether it runs in a Web Worker.
        worker: bool,
    },
    /// Held on the server, over a persistent connection (`C33`).
    Live {
        /// The WebSocket URL of its server session.
        url: String,
        /// The client module that takes over in `Auto` mode, if any.
        then: Option<&'static ClientModule>,
        /// What its place on the page knows and the session does not: the
        /// page says it in its `hello`, for the session's tree to begin with.
        env: WirePlace,
    },
}

impl PartialEq for ClientModule {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.js == other.js
    }
}

impl Eq for ClientModule {}

impl ServerRender {
    /// A render collecting islands.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `island`, in the place of the one its owner registered
    /// before: an island's position is what its element and its data carry
    /// to find each other, so it never changes in a render (`L7-F19`).
    pub(crate) fn register(&self, island: Island) {
        let mut islands = self.islands.lock().unwrap_or_else(PoisonError::into_inner);
        match islands.iter_mut().find(|existing| existing.owner == island.owner) {
            Some(existing) => *existing = island,
            None => islands.push(island),
        }
    }

    /// The islands registered, in the order they first were.
    #[must_use]
    pub(crate) fn islands(&self) -> Vec<Island> {
        self.islands.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn marks(&self) -> std::sync::MutexGuard<'_, RenderMarks> {
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records what the component rendering makes of its node `key`.
    fn note<M: Send + 'static>(&self, context: &ComponentContext<'_, M>, key: &str, note: Note) {
        let (owner, render) = (context.id(), context.render_number());
        let id = global_id(owner, key);
        self.marks().notes.entry((owner, render)).or_default().insert(id, note);
    }

    /// Records a streamed boundary and whether it has its content yet.
    pub(crate) fn note_pending<M: Send + 'static>(
        &self,
        context: &ComponentContext<'_, M>,
        key: &str,
        resolved: bool,
    ) {
        let id = global_id(context.id(), key);
        let mut marks = self.marks();
        if !marks.boundaries.contains(&id) {
            marks.boundaries.push(id);
        }
        drop(marks);
        self.note(context, key, Note::Boundary(resolved));
    }

    /// Records a form that posts to `action`. An `action` that is not a
    /// [`SafeUrl`](crate::html::SafeUrl) records nothing: the node stays a
    /// column that posts nowhere (`L7-F1`), and the developer is told.
    pub(crate) fn note_form<M: Send + 'static>(
        &self,
        context: &ComponentContext<'_, M>,
        key: &str,
        action: &str,
    ) {
        if let Some(action) = crate::html::SafeUrl::parse(action) {
            self.note(context, key, Note::Form(action));
        } else {
            self.note_refused(global_id(context.id(), key), "form", "posts nowhere", action);
        }
    }

    /// Records a link to `href`. An `href` that is not a
    /// [`SafeUrl`](crate::html::SafeUrl) records nothing: the link goes to
    /// `#` (`L7-F1`), and the developer is told.
    pub(crate) fn note_link<M: Send + 'static>(
        &self,
        context: &ComponentContext<'_, M>,
        key: &str,
        href: &str,
    ) {
        if let Some(href) = crate::html::SafeUrl::parse(href) {
            self.note(context, key, Note::Link(href));
        } else {
            self.note_refused(global_id(context.id(), key), "link", "goes to \"#\"", href);
        }
    }

    /// What `tree`, whose components these notes are of, shows now. The notes
    /// of every other render are dropped.
    pub(crate) fn notes(&self, tree: &ComponentTree) -> HashMap<NodeId, Note> {
        let mut marks = self.marks();
        marks.notes.retain(|(owner, render), _| tree.render_of(*owner) == Some(*render));
        marks.notes.values().flatten().map(|(id, note)| (*id, note.clone())).collect()
    }

    fn note_refused(&self, id: NodeId, what: &str, instead: &str, address: &str) {
        let mut marks = self.marks();
        if marks.refused.insert(id) {
            let key = id.local_key().unwrap_or_default();
            let why = crate::html::SafeUrl::refusal(address);
            marks
                .untold
                .push(format!("the {what} {key:?} {instead}: its address is refused, {why}"));
        }
    }

    /// The addresses refused since this was asked last: each a mistake to
    /// report in development.
    pub(crate) fn take_refused(&self) -> Vec<String> {
        std::mem::take(&mut self.marks().untold)
    }

    /// Records that `component` read the request.
    pub fn note_dynamic(&self, component: ComponentId) {
        self.marks().dynamic.insert(component);
    }

    /// The streamed boundaries `tree` shows, in the order first rendered, with
    /// whether each has its content.
    pub(crate) fn boundaries(&self, tree: &ComponentTree) -> Vec<(NodeId, bool)> {
        let notes = self.notes(tree);
        let state = |id: &NodeId| match notes.get(id) {
            Some(Note::Boundary(resolved)) => Some((*id, *resolved)),
            _ => None,
        };
        self.marks().boundaries.iter().filter_map(state).collect()
    }

    /// Whether any component read the request.
    #[must_use]
    pub fn is_dynamic(&self) -> bool {
        !self.marks().dynamic.is_empty()
    }

    /// How many components read the request.
    #[must_use]
    pub fn dynamic_count(&self) -> usize {
        self.marks().dynamic.len()
    }
}

/// `event` as the browser's runtime delivers it to generated client code
/// (`{ type: "Click", target: "key" }`, …), or `None` for an event the
/// browser does not deliver to client logic. Targets are local keys.
#[must_use]
pub fn event_json(event: &Event) -> Option<serde_json::Value> {
    use serde_json::json;
    let key = |id: rustnative_core::NodeId| id.local_key().unwrap_or_default();
    let key_code = |code: &rustnative_core::KeyCode| match code {
        rustnative_core::KeyCode::Character(ch) => json!({ "Character": ch.to_string() }),
        rustnative_core::KeyCode::Function(n) => json!({ "Function": n }),
        rustnative_core::KeyCode::Unknown(n) => json!({ "Unknown": n }),
        other => json!(format!("{other:?}")),
    };
    Some(match event {
        Event::Click { target } => json!({ "type": "Click", "target": key(*target) }),
        Event::FocusGained { target } => json!({ "type": "FocusGained", "target": key(*target) }),
        Event::FocusLost { target } => json!({ "type": "FocusLost", "target": key(*target) }),
        Event::TextChanged { target, value } => {
            json!({ "type": "TextChanged", "target": key(*target), "value": value })
        }
        Event::Toggled { target, on } => {
            json!({ "type": "Toggled", "target": key(*target), "on": on })
        }
        Event::ValueChanged { target, value } => {
            json!({ "type": "ValueChanged", "target": key(*target), "value": value })
        }
        Event::SelectionChanged { target, index } => {
            json!({ "type": "SelectionChanged", "target": key(*target), "index": index })
        }
        Event::DateChanged { target, date } => {
            json!({ "type": "DateChanged", "target": key(*target), "date": date })
        }
        Event::TabSelected { target, index } => {
            json!({ "type": "TabSelected", "target": key(*target), "index": index })
        }
        Event::KeyDown { target, key: code, modifiers, repeated } => json!({
            "type": "KeyDown",
            "target": target.map(key),
            "key": key_code(code),
            "modifiers": modifiers_json(*modifiers),
            "repeated": repeated,
        }),
        Event::KeyUp { target, key: code, modifiers } => json!({
            "type": "KeyUp",
            "target": target.map(key),
            "key": key_code(code),
            "modifiers": modifiers_json(*modifiers),
        }),
        Event::TextInput { target, text } => {
            json!({ "type": "TextInput", "target": target.map(key), "text": text })
        }
        Event::PointerDown { target, pointer }
        | Event::PointerMove { target, pointer }
        | Event::PointerUp { target, pointer }
        | Event::PointerCancel { target, pointer } => json!({
            "type": match event {
                Event::PointerDown { .. } => "PointerDown",
                Event::PointerMove { .. } => "PointerMove",
                Event::PointerUp { .. } => "PointerUp",
                _ => "PointerCancel",
            },
            "target": key(*target),
            "pointer": pointer_json(pointer),
        }),
        Event::PointerEnter { target } => json!({ "type": "PointerEnter", "target": key(*target) }),
        Event::PointerLeave { target } => json!({ "type": "PointerLeave", "target": key(*target) }),
        Event::Wheel { target, delta } => {
            let (variant, x, y) = match delta {
                rustnative_core::WheelDelta::Lines { x, y } => ("Lines", x, y),
                rustnative_core::WheelDelta::Pixels { x, y } => ("Pixels", x, y),
            };
            json!({ "type": "Wheel", "target": key(*target), "delta": { variant: { "x": x, "y": y } } })
        }
        Event::Composition { target, composition } => {
            let composition = match composition {
                rustnative_core::Composition::Started => json!("Started"),
                rustnative_core::Composition::Updated { text, cursor } => {
                    json!({ "Updated": { "text": text, "cursor": cursor } })
                }
                rustnative_core::Composition::Committed { text } => {
                    json!({ "Committed": { "text": text } })
                }
                rustnative_core::Composition::Cancelled => json!("Cancelled"),
            };
            json!({ "type": "Composition", "target": target.map(key), "composition": composition })
        }
        Event::Clipboard { target, action } => {
            let action = match action {
                rustnative_core::ClipboardAction::Copy => json!("Copy"),
                rustnative_core::ClipboardAction::Cut => json!("Cut"),
                rustnative_core::ClipboardAction::PasteFailed => json!("PasteFailed"),
                rustnative_core::ClipboardAction::Paste { text } => {
                    json!({ "Paste": { "text": text } })
                }
            };
            json!({ "type": "Clipboard", "target": target.map(key), "action": action })
        }
        Event::AccessibilityAction { target, element, action } => {
            // The page asks with an action that carries no value.
            action.kind().action()?;
            json!({
                "type": "AccessibilityAction", "target": key(*target),
                "element": element.map(key), "action": action.kind().name(),
            })
        }
        Event::DeepLink { url } => json!({ "type": "DeepLink", "url": url }),
        Event::Lifecycle(lifecycle) => {
            json!({ "type": "Lifecycle", "value": format!("{lifecycle:?}") })
        }
        _ => return None,
    })
}

/// The event `json` describes, as the runtime delivers it ([`event_json`]'s
/// inverse): how a WebAssembly subtree receives its events. `shown` are the
/// keys of the view the page has; an event whose target is none of them is
/// `None`. That holds for the events whose target may be absent (text,
/// keys, composition, clipboard: `null` means no node has focus) too: one
/// naming a node that is not here is dropped, never delivered as if
/// nothing had focus (U37 fix round 3, I3).
///
/// Migration (2026-12): `shown` is new: `WireKeys::named` of the view and the
/// names it was encoded with, or `WireKeys::of` where it had none. A bare key
/// named a node of the root component only.
#[must_use]
pub fn event_from_json(json: &serde_json::Value, shown: &WireKeys) -> Option<Event> {
    use rustnative_core::{
        CalendarDate, ClipboardAction, Composition, KeyCode, KeyModifiers, Lifecycle, WheelDelta,
    };
    use serde_json::Value;
    let text = |field: &str| json.get(field).and_then(Value::as_str).map(str::to_owned);
    // A key the page sends is looked up, never interned: one the page was not
    // shown names nothing and costs nothing (U32's review, U37 fix round 2).
    let node = |value: Option<&Value>| shown.node(value?.as_str()?);
    let target = || node(json.get("target"));
    // `null` or absent: no node has focus. A key: that node, or the event
    // is dropped.
    let focused = || match json.get("target") {
        None | Some(Value::Null) => Some(None),
        named => node(named).map(Some),
    };
    let key_code = |value: &Value| -> KeyCode {
        match value {
            Value::String(name) => match name.as_str() {
                "Enter" => KeyCode::Enter,
                "Space" => KeyCode::Space,
                "Tab" => KeyCode::Tab,
                "Escape" => KeyCode::Escape,
                "Backspace" => KeyCode::Backspace,
                "ArrowLeft" => KeyCode::ArrowLeft,
                "ArrowRight" => KeyCode::ArrowRight,
                "ArrowUp" => KeyCode::ArrowUp,
                "ArrowDown" => KeyCode::ArrowDown,
                "Delete" => KeyCode::Delete,
                "Insert" => KeyCode::Insert,
                "Home" => KeyCode::Home,
                "End" => KeyCode::End,
                "PageUp" => KeyCode::PageUp,
                "PageDown" => KeyCode::PageDown,
                _ => KeyCode::Unknown(0),
            },
            other => {
                if let Some(character) = other
                    .get("Character")
                    .and_then(Value::as_str)
                    .and_then(|text| text.chars().next())
                {
                    KeyCode::Character(character)
                } else if let Some(number) = other.get("Function").and_then(Value::as_u64) {
                    KeyCode::Function(u8::try_from(number).unwrap_or(0))
                } else {
                    KeyCode::Unknown(
                        other
                            .get("Unknown")
                            .and_then(Value::as_u64)
                            .and_then(|code| u32::try_from(code).ok())
                            .unwrap_or(0),
                    )
                }
            }
        }
    };
    let modifiers = |value: Option<&Value>| {
        let flag = |name: &str| {
            value
                .and_then(|modifiers| modifiers.get(name))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        KeyModifiers {
            shift: flag("shift"),
            ctrl: flag("ctrl"),
            alt: flag("alt"),
            meta: flag("meta"),
        }
    };
    let kind = json.get("type").and_then(Value::as_str)?;
    Some(match kind {
        "Click" => Event::Click { target: target()? },
        "FocusGained" => Event::FocusGained { target: target()? },
        "FocusLost" => Event::FocusLost { target: target()? },
        "PointerEnter" => Event::PointerEnter { target: target()? },
        "PointerLeave" => Event::PointerLeave { target: target()? },
        "TextChanged" => Event::TextChanged { target: target()?, value: text("value")? },
        "TextInput" => Event::TextInput { target: focused()?, text: text("text")? },
        "Toggled" => Event::Toggled { target: target()?, on: json.get("on")?.as_bool()? },
        "ValueChanged" => {
            Event::ValueChanged { target: target()?, value: json.get("value")?.as_i64()? }
        }
        "SelectionChanged" => Event::SelectionChanged {
            target: target()?,
            index: json
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok()),
        },
        "TabSelected" => Event::TabSelected {
            target: target()?,
            index: usize::try_from(json.get("index")?.as_u64()?).ok()?,
        },
        "DateChanged" => {
            let date = json.get("date")?;
            let part = |name: &str| date.get(name).and_then(Value::as_i64);
            Event::DateChanged {
                target: target()?,
                date: CalendarDate::new(
                    i32::try_from(part("year")?).ok()?,
                    u8::try_from(part("month")?).ok()?,
                    u8::try_from(part("day")?).ok()?,
                )?,
            }
        }
        "KeyDown" | "KeyUp" => {
            let (key, modifiers) = (key_code(json.get("key")?), modifiers(json.get("modifiers")));
            if kind == "KeyDown" {
                let repeated = json.get("repeated").and_then(Value::as_bool).unwrap_or_default();
                Event::KeyDown { target: focused()?, key, modifiers, repeated }
            } else {
                Event::KeyUp { target: focused()?, key, modifiers }
            }
        }
        "PointerDown" | "PointerMove" | "PointerUp" | "PointerCancel" => {
            let pointer = pointer_from_json(
                json.get("pointer")?,
                modifiers(json.pointer("/pointer/modifiers")),
            )?;
            let target = target()?;
            match kind {
                "PointerDown" => Event::PointerDown { target, pointer },
                "PointerMove" => Event::PointerMove { target, pointer },
                "PointerUp" => Event::PointerUp { target, pointer },
                _ => Event::PointerCancel { target, pointer },
            }
        }
        "Wheel" => {
            let delta = json.get("delta")?;
            let amount = |variant: &Value| -> Option<(i32, i32)> {
                Some((
                    i32::try_from(variant.get("x")?.as_i64()?).ok()?,
                    i32::try_from(variant.get("y")?.as_i64()?).ok()?,
                ))
            };
            let delta = if let Some((x, y)) = delta.get("Lines").and_then(amount) {
                WheelDelta::Lines { x, y }
            } else {
                let (x, y) = delta.get("Pixels").and_then(amount)?;
                WheelDelta::Pixels { x, y }
            };
            Event::Wheel { target: target()?, delta }
        }
        "Composition" => {
            let value = json.get("composition")?;
            let composition = match value.as_str() {
                Some("Started") => Composition::Started,
                Some("Cancelled") => Composition::Cancelled,
                _ => {
                    if let Some(updated) = value.get("Updated") {
                        Composition::Updated {
                            text: updated.get("text")?.as_str()?.to_owned(),
                            cursor: usize::try_from(updated.get("cursor")?.as_u64()?).ok()?,
                        }
                    } else {
                        Composition::Committed {
                            text: value.get("Committed")?.get("text")?.as_str()?.to_owned(),
                        }
                    }
                }
            };
            Event::Composition { target: focused()?, composition }
        }
        "Clipboard" => {
            let value = json.get("action")?;
            let action = match value.as_str() {
                Some("Copy") => ClipboardAction::Copy,
                Some("Cut") => ClipboardAction::Cut,
                Some("PasteFailed") => ClipboardAction::PasteFailed,
                _ => ClipboardAction::Paste {
                    text: value
                        .get("Paste")?
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                },
            };
            Event::Clipboard { target: focused()?, action }
        }
        "Lifecycle" => Event::Lifecycle(match json.get("value")?.as_str()? {
            "Suspending" => Lifecycle::Suspending,
            "Resuming" => Lifecycle::Resuming,
            "Terminating" => Lifecycle::Terminating,
            "LowMemory" => Lifecycle::LowMemory,
            _ => return None,
        }),
        "AccessibilityAction" => Event::AccessibilityAction {
            target: target()?,
            element: match json.get("element")? {
                Value::Null => None,
                element => Some(shown.element(target()?, element.as_str()?)?),
            },
            action: rustnative_core::AccessibleActionKind::from_name(&text("action")?)?.action()?,
        },
        "DeepLink" => Event::DeepLink { url: text("url")? },
        _ => return None,
    })
}

fn pointer_from_json(
    json: &serde_json::Value,
    modifiers: rustnative_core::KeyModifiers,
) -> Option<rustnative_core::PointerEvent> {
    use rustnative_core::{Point, PointerButton, PointerButtons, PointerEvent, PointerKind};
    use serde_json::Value;
    let button = |name: &str| match name {
        "Primary" => Some(PointerButton::Primary),
        "Secondary" => Some(PointerButton::Secondary),
        "Middle" => Some(PointerButton::Middle),
        "Back" => Some(PointerButton::Back),
        "Forward" => Some(PointerButton::Forward),
        _ => None,
    };
    let kind = match json.get("kind").and_then(Value::as_str) {
        Some("Touch") => PointerKind::Touch,
        Some("Pen") => PointerKind::Pen,
        _ => PointerKind::Mouse,
    };
    let coordinate = |name: &str| {
        json.pointer(&format!("/position/{name}"))
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
    };
    let bits = json.get("buttons").and_then(Value::as_u64).unwrap_or(0);
    let all = [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
        PointerButton::Forward,
    ];
    let buttons = all
        .into_iter()
        .enumerate()
        .filter(|(index, _)| bits & (1 << index) != 0)
        .fold(PointerButtons::none(), |buttons, (_, button)| buttons.with(button));
    let id = u32::try_from(json.get("pointer_id")?.as_u64()?).ok()?;
    let mut pointer = PointerEvent::new(
        id,
        kind,
        Point::new(coordinate("x")?, coordinate("y")?),
        std::time::Duration::ZERO,
    )
    .with_buttons(buttons)
    .with_modifiers(modifiers)
    .with_region(
        json.get("region").and_then(Value::as_u64).and_then(|region| u32::try_from(region).ok()),
    );
    if let Some(pressed) = json.get("button").and_then(Value::as_str).and_then(button) {
        pointer = pointer.with_button(pressed);
    }
    if let Some(pressure) = json.get("pressure").and_then(Value::as_f64) {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a pressure in [0, 1], which an f32 holds"
        )]
        let pressure = pressure as f32;
        pointer = pointer.with_pressure(pressure);
    }
    Some(pointer)
}
/// A pointer sample as the runtime delivers it (`rn.pointerOf`).
fn pointer_json(pointer: &rustnative_core::PointerEvent) -> serde_json::Value {
    use rustnative_core::{PointerButton, PointerKind};
    let name = |button: PointerButton| match button {
        PointerButton::Primary => "Primary",
        PointerButton::Secondary => "Secondary",
        PointerButton::Middle => "Middle",
        PointerButton::Back => "Back",
        PointerButton::Forward => "Forward",
    };
    let all = [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
        PointerButton::Forward,
    ];
    let bits = all
        .iter()
        .enumerate()
        .filter(|(_, button)| pointer.buttons().contains(**button))
        .fold(0, |bits, (index, _)| bits | (1 << index));
    let modifiers = pointer.modifiers();
    serde_json::json!({
        "pointer_id": pointer.pointer_id(),
        "kind": match pointer.kind() { PointerKind::Mouse => "Mouse", PointerKind::Touch => "Touch", PointerKind::Pen => "Pen" },
        "position": { "x": pointer.position().x, "y": pointer.position().y },
        "button": pointer.button().map(name),
        "buttons": bits,
        "modifiers": modifiers_json(modifiers),
        "pressure": pointer.pressure(),
        "region": pointer.region(),
    })
}

fn modifiers_json(modifiers: rustnative_core::KeyModifiers) -> serde_json::Value {
    serde_json::json!({
        "shift": modifiers.shift, "ctrl": modifiers.ctrl, "alt": modifiers.alt, "meta": modifiers.meta,
    })
}

/// The largest integer JavaScript represents exactly, 2⁵³ − 1: client state
/// and client arithmetic stay within it on both sides.
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Why a client component's state cannot cross to the browser.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StateError {
    /// It did not serialize.
    Serialize(String),
    /// A number is beyond what JavaScript represents exactly.
    Unsafe(String),
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Serialize(error) => write!(f, "the client state did not serialize: {error}"),
            // Not which: a state's values are not for a log.
            Self::Unsafe(_) => f.write_str(
                "the client state holds an integer beyond ±(2^53 − 1), which JavaScript cannot represent exactly",
            ),
        }
    }
}

impl std::error::Error for StateError {}

/// `state` as the JSON the browser receives, checked: every integer within
/// ±(2⁵³ − 1).
///
/// # Errors
///
/// It does not serialize, or holds an integer JavaScript cannot represent.
pub fn state_json(state: &impl Serialize) -> Result<serde_json::Value, StateError> {
    fn check(value: &serde_json::Value) -> Result<(), StateError> {
        match value {
            serde_json::Value::Number(number) => {
                let safe = number.as_i64().map_or_else(
                    || number.as_u64().is_none_or(|value| value <= MAX_SAFE_INTEGER.unsigned_abs()),
                    |value| value.unsigned_abs() <= MAX_SAFE_INTEGER.unsigned_abs(),
                );
                if safe { Ok(()) } else { Err(StateError::Unsafe(number.to_string())) }
            }
            serde_json::Value::Array(items) => items.iter().try_for_each(check),
            serde_json::Value::Object(fields) => fields.values().try_for_each(check),
            _ => Ok(()),
        }
    }
    let value = serde_json::to_value(state)
        .map_err(|error| StateError::Serialize(rustnative_core::log::json_error(&error)))?;
    check(&value)?;
    Ok(value)
}

/// The component that runs a client component's logic ([`ClientLogic`])
/// on a native target and on the server; see the [module
/// documentation](self). Its props are the initial state.
pub struct Client<S: ClientLogic, const PERSIST: bool = false> {
    initial: S,
    state: S,
    fx: Effects<S::Message>,
    started: bool,
    /// Topic subscriptions, and whether a task is waiting on each.
    channels: Vec<(Arc<Channel>, Reply<S::Message>, bool)>,
}

/// What a [`Client`]'s own tasks deliver. Public because `Client` is a
/// component, whose message everybody can name; no promise.
#[doc(hidden)]
#[non_exhaustive]
pub enum ClientMessage<M> {
    /// An effect's answer, for the logic's `message`.
    Reply(M),
    /// An effect finished with no answer.
    Done,
    /// Subscription `.0` (its index) delivered a value.
    Topic(usize, M),
}

impl<M> std::fmt::Debug for ClientMessage<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reply(_) => f.write_str("Reply"),
            Self::Done => f.write_str("Done"),
            Self::Topic(index, _) => write!(f, "Topic({index})"),
        }
    }
}

/// A client component whose state the browser keeps (`localStorage`):
/// it comes back as the person left it, on any page that has it, until
/// the site's storage is cleared. Natively it is a [`Client`].
pub type Persisted<S> = Client<S, true>;

impl<S: ClientLogic, const PERSIST: bool> Client<S, PERSIST> {
    /// The current state.
    #[must_use]
    pub const fn state(&self) -> &S {
        &self.state
    }
}

impl<S: ClientLogic, const PERSIST: bool> Component for Client<S, PERSIST> {
    type Props = S;
    type Message = ClientMessage<S::Message>;

    fn new(props: S) -> Self {
        Self {
            initial: props.clone(),
            state: props,
            fx: Effects::new(),
            started: false,
            channels: Vec::new(),
        }
    }

    fn props(&self) -> &S {
        &self.initial
    }

    fn set_props(&mut self, props: S) {
        // New initial state from the parent replaces the running state, as a
        // new server render would.
        self.initial = props.clone();
        self.state = props;
    }

    fn view(&self) -> Node {
        self.state.view()
    }

    fn update(&mut self, event: Event) {
        self.state.update(event, &mut self.fx);
    }

    fn message(&mut self, message: Self::Message) {
        match message {
            ClientMessage::Reply(message) => self.state.message(message, &mut self.fx),
            ClientMessage::Topic(index, message) => {
                if let Some((_, _, waiting)) = self.channels.get_mut(index) {
                    *waiting = false;
                }
                self.state.message(message, &mut self.fx);
            }
            ClientMessage::Done => {}
        }
    }

    fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
        if let Some(render) = context.services().extension::<ServerRender>() {
            match state_json(&self.state) {
                Ok(state) => render.register(Island {
                    owner: context.id(),
                    placed_by: None,
                    kind: IslandKind::Client(S::MODULE),
                    state,
                    persist: PERSIST,
                }),
                // The page shows it all the same, and says nothing of it to
                // a person; whoever runs the server is told.
                Err(error) => {
                    rustnative_core::log::error(&format!(
                        "rustnative-web: {} is not interactive: {error}",
                        S::MODULE.name
                    ));
                }
            }
            return self.view();
        }
        if !self.started {
            self.started = true;
            self.state.init(&mut self.fx);
        }
        let services = context.services().clone();
        for effect in self.fx.take() {
            // The caret's place and pointer capture are the tree's own input
            // requests.
            if effect.kind == "setCaretArea" {
                let area = serde_json::from_value::<(String, i32, i32, i32, i32)>(effect.args);
                if let Ok((key, x, y, width, height)) = area {
                    context
                        .input()
                        .set_caret_area(key, rustnative_core::Rect::new(x, y, width, height));
                }
                continue;
            }
            if matches!(effect.kind, "capturePointer" | "releasePointer") {
                let key =
                    effect.args.get(0).and_then(serde_json::Value::as_str).unwrap_or_default();
                let id = effect
                    .args
                    .get(1)
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|id| u32::try_from(id).ok());
                if let Some(id) = id {
                    if effect.kind == "capturePointer" {
                        context.input().capture_pointer(key, id);
                    } else {
                        context.input().release_pointer(key, id);
                    }
                }
                continue;
            }
            let delay = if effect.kind == "after" {
                effect.args.get(0).and_then(serde_json::Value::as_u64)
            } else {
                None
            };
            if let Some(task) = (effect.perform)(&services) {
                let sleep =
                    delay.map(|milliseconds| context.sleep(Duration::from_millis(milliseconds)));
                context.spawn(async move {
                    if let Some(sleep) = sleep {
                        sleep.await;
                    }
                    task.await.map_or(ClientMessage::Done, ClientMessage::Reply)
                });
            }
        }
        for subscribe in self.fx.take_subscriptions() {
            if let Some((channel, reply)) = subscribe(&services) {
                self.channels.push((channel, reply, false));
            }
        }
        for (index, (channel, reply, waiting)) in self.channels.iter_mut().enumerate() {
            if !*waiting {
                *waiting = true;
                let next = next_message(Arc::clone(channel), Arc::clone(reply));
                context.spawn(async move { ClientMessage::Topic(index, next.await) });
            }
        }
        self.view()
    }

    fn inspect(&self) -> Option<serde_json::Value> {
        serde_json::to_value(&self.state).ok()
    }
}

/// The checked arithmetic `#[client]` rewrites client logic's integer
/// operators into, so both languages agree on every result: an overflow —
/// beyond the type's range, or for 64-bit integers beyond ±(2⁵³ − 1), where
/// JavaScript stops being exact — is the same error in Rust (this panic, in
/// every build, as a debug build already does) and in the browser (the
/// generated code throws).
///
/// Its traits are sealed: they are for Rust's integers and references to
/// them, which is what the generated code computes with. What `#[client]`
/// writes stands in the application's crate, so it is public; no promise.
#[doc(hidden)]
pub mod rt {
    mod sealed {
        /// What the traits of [`super`] are implemented for.
        pub trait Sealed {}
        macro_rules! sealed {
            ($($type:ty),*) => {$(
                impl Sealed for $type {}
                impl Sealed for &$type {}
                impl Sealed for &&$type {}
                impl Sealed for &mut $type {}
            )*};
        }
        sealed!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);
    }
    use sealed::Sealed;

    /// An integer type client logic may compute with.
    pub trait Int: Sealed + Copy + PartialOrd {
        /// `self + other`, if it fits.
        fn checked_add(self, other: Self) -> Option<Self>;
        /// `self - other`, if it fits.
        fn checked_sub(self, other: Self) -> Option<Self>;
        /// `self * other`, if it fits.
        fn checked_mul(self, other: Self) -> Option<Self>;
        /// `self / other` truncated toward zero, if defined and it fits.
        fn checked_div(self, other: Self) -> Option<Self>;
        /// `self % other`, if defined.
        fn checked_rem(self, other: Self) -> Option<Self>;
        /// `-self`, if it fits.
        fn checked_neg(self) -> Option<Self>;
        /// `self` to the power `exponent`, if it fits.
        fn checked_pow(self, exponent: u32) -> Option<Self>;
        /// `self + other`, saturating at the type's bounds.
        #[must_use]
        fn saturating_add(self, other: Self) -> Self;
        /// `self - other`, saturating at the type's bounds.
        #[must_use]
        fn saturating_sub(self, other: Self) -> Self;
        /// `self * other`, saturating at the type's bounds.
        #[must_use]
        fn saturating_mul(self, other: Self) -> Self;
        /// Whether JavaScript represents it exactly.
        fn is_safe(self) -> bool;
    }

    macro_rules! narrow {
        ($($type:ty),*) => {$(
            impl Int for $type {
                fn checked_add(self, other: Self) -> Option<Self> { <$type>::checked_add(self, other) }
                fn checked_sub(self, other: Self) -> Option<Self> { <$type>::checked_sub(self, other) }
                fn checked_mul(self, other: Self) -> Option<Self> { <$type>::checked_mul(self, other) }
                fn checked_div(self, other: Self) -> Option<Self> { <$type>::checked_div(self, other) }
                fn checked_rem(self, other: Self) -> Option<Self> { <$type>::checked_rem(self, other) }
                fn checked_neg(self) -> Option<Self> { <$type>::checked_neg(self) }
                fn checked_pow(self, exponent: u32) -> Option<Self> { <$type>::checked_pow(self, exponent) }
                fn saturating_add(self, other: Self) -> Self { <$type>::saturating_add(self, other) }
                fn saturating_sub(self, other: Self) -> Self { <$type>::saturating_sub(self, other) }
                fn saturating_mul(self, other: Self) -> Self { <$type>::saturating_mul(self, other) }
                fn is_safe(self) -> bool { true }
            }
        )*};
    }

    macro_rules! wide {
        ($($type:ty),*) => {$(
            impl Int for $type {
                fn checked_add(self, other: Self) -> Option<Self> { <$type>::checked_add(self, other) }
                fn checked_sub(self, other: Self) -> Option<Self> { <$type>::checked_sub(self, other) }
                fn checked_mul(self, other: Self) -> Option<Self> { <$type>::checked_mul(self, other) }
                fn checked_div(self, other: Self) -> Option<Self> { <$type>::checked_div(self, other) }
                fn checked_rem(self, other: Self) -> Option<Self> { <$type>::checked_rem(self, other) }
                fn checked_neg(self) -> Option<Self> { <$type>::checked_neg(self) }
                fn checked_pow(self, exponent: u32) -> Option<Self> { <$type>::checked_pow(self, exponent) }
                fn saturating_add(self, other: Self) -> Self { <$type>::saturating_add(self, other) }
                fn saturating_sub(self, other: Self) -> Self { <$type>::saturating_sub(self, other) }
                fn saturating_mul(self, other: Self) -> Self { <$type>::saturating_mul(self, other) }
                fn is_safe(self) -> bool {
                    let limit = i128::from(super::MAX_SAFE_INTEGER);
                    i128::try_from(self).is_ok_and(|value| value <= limit && value >= -limit)
                }
            }
        )*};
    }

    /// Holds where `Self` is the framework's type `T`, which the translator
    /// took it for by its name.
    #[doc(hidden)]
    #[diagnostic::on_unimplemented(
        message = "`{Self}` has the name of the framework's `{T}` and is another type",
        note = "the client subset knows a framework type by its name: use this one under another \
                name, as in `use map::Point as Place;`, or declare it in the client module"
    )]
    pub trait FrameworkType<T> {}
    impl<T> FrameworkType<T> for T {}

    /// ```compile_fail,E0277
    /// struct Point;
    /// const _: () = rustnative_web::client::rt::framework_type::<Point, rustnative_core::Point>();
    /// ```
    #[doc(hidden)]
    pub const fn framework_type<A: FrameworkType<T>, T>() {}

    /// What [`Is`] says of a type that is not `Copy`.
    #[doc(hidden)]
    pub trait Moved {
        /// Nothing to object to.
        const MOVED: () = ();
    }
    impl<T: ?Sized> Moved for T {}

    /// Asks whether a type of a client module is `Copy` where its translator
    /// saw no `#[derive(Copy)]`: the browser would share what Rust copies.
    ///
    /// ```compile_fail,E0080
    /// # #[rustnative_web::client]
    /// # mod sample {
    /// #     use rustnative_core::{Event, Node};
    /// #     use rustnative_web::Effects;
    /// use std::marker::Copy as K;
    /// #[derive(Clone, K)]
    /// pub struct Spot { pub x: i32 }
    /// #     #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    /// #     pub struct State { n: i32 }
    /// #     impl State {
    /// #         pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}
    /// #         pub fn view(&self) -> Node { Node::label("n", "n") }
    /// #     }
    /// # }
    /// ```
    ///
    /// ```
    /// # #[rustnative_web::client]
    /// # mod sample {
    /// #     use rustnative_core::{Event, Node};
    /// #     use rustnative_web::Effects;
    /// #[derive(Clone, Copy)]
    /// pub struct Spot { pub x: i32 }
    /// #     #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    /// #     pub struct State { n: i32 }
    /// #     impl State {
    /// #         pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}
    /// #         pub fn view(&self) -> Node { Node::label("n", "n") }
    /// #     }
    /// # }
    /// ```
    #[doc(hidden)]
    #[derive(Debug)]
    pub struct Is<T: ?Sized>(core::marker::PhantomData<T>);

    impl<T: Copy> Is<T> {
        /// Takes the place of [`Moved`]'s where the type is `Copy`, and does not
        /// compile.
        #[allow(clippy::panic, reason = "it is said while the module compiles")]
        pub const MOVED: () = panic!(
            "this type of a client module is `Copy`, and the translator does not see it: write \
             `#[derive(Copy)]` on it, by that name and in the module"
        );
    }

    narrow!(i8, i16, i32, u8, u16, u32);
    wide!(i64, u64, isize, usize);

    #[track_caller]
    #[allow(
        clippy::panic,
        reason = "an overflow in client logic is the error Rust itself raises, in both languages"
    )]
    fn refuse(attempt: &str) -> ! {
        panic!("attempt to {attempt}")
    }

    #[track_caller]
    fn overflow(operation: &str) -> ! {
        refuse(&format!("{operation} with overflow"))
    }

    #[track_caller]
    fn checked<T: Int>(result: Option<T>, operation: &str) -> T {
        match result {
            Some(value) if value.is_safe() => value,
            _ => overflow(operation),
        }
    }

    /// An integer the type of which is known: a receiver (`Checked(x)`) or
    /// a cast's source, the integer or a reference to one.
    pub trait Value: Sealed {
        /// The integer type.
        type Int: Int;
        /// The integer.
        fn get(self) -> Self::Int;
    }

    macro_rules! value {
        ($($type:ty),*) => {$(
            impl Value for $type { type Int = $type; fn get(self) -> $type { self } }
            impl Value for &$type { type Int = $type; fn get(self) -> $type { *self } }
            impl Value for &&$type { type Int = $type; fn get(self) -> $type { **self } }
            impl Value for &mut $type { type Int = $type; fn get(self) -> $type { *self } }
        )*};
    }
    value!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

    /// An operand of an operator: the integer, or a reference to one (an
    /// iterator's item, a pattern's binding), as Rust's operators accept
    /// both. Its integer type is the trait's parameter rather than an
    /// associated type, so an operand whose type Rust infers (`let step =
    /// 1; count + step`) is inferred from the other operand or from the
    /// result, as it is for the operator itself (L7-F12). `#[client]` names
    /// `T`, the operator's type as the translator resolved it
    /// (`rt::add::<u8>(a, b)`), so operands nested in operators whose type
    /// only the result decides (`let y: i64 = 7 % 4 / 1`) agree with it too.
    pub trait Operand<T: Int>: Sealed {
        /// The integer.
        fn int(self) -> T;
    }

    macro_rules! operand {
        ($($type:ty),*) => {$(
            impl Operand<$type> for $type { fn int(self) -> $type { self } }
            impl Operand<$type> for &$type { fn int(self) -> $type { *self } }
            impl Operand<$type> for &&$type { fn int(self) -> $type { **self } }
            impl Operand<$type> for &mut $type { fn int(self) -> $type { *self } }
        )*};
    }
    operand!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

    /// `a + b`.
    #[track_caller]
    pub fn add<T: Int>(a: impl Operand<T>, b: impl Operand<T>) -> T {
        checked(a.int().checked_add(b.int()), "add")
    }

    /// `a - b`.
    #[track_caller]
    pub fn sub<T: Int>(a: impl Operand<T>, b: impl Operand<T>) -> T {
        checked(a.int().checked_sub(b.int()), "subtract")
    }

    /// `a * b`.
    #[track_caller]
    pub fn mul<T: Int>(a: impl Operand<T>, b: impl Operand<T>) -> T {
        checked(a.int().checked_mul(b.int()), "multiply")
    }

    /// `a / b`, truncated toward zero.
    ///
    /// # Panics
    ///
    /// `b` is zero, or the quotient overflows.
    #[track_caller]
    pub fn div<T: Int>(a: impl Operand<T>, b: impl Operand<T>) -> T {
        let (a, b) = (a.int(), b.int());
        match a.checked_div(b) {
            Some(value) if value.is_safe() => value,
            None if a.checked_sub(a).is_some_and(|zero| b == zero) => refuse("divide by zero"),
            _ => overflow("divide"),
        }
    }

    /// `a % b`.
    ///
    /// # Panics
    ///
    /// `b` is zero.
    #[track_caller]
    pub fn rem<T: Int>(a: impl Operand<T>, b: impl Operand<T>) -> T {
        let (a, b) = (a.int(), b.int());
        match a.checked_rem(b) {
            Some(value) => value,
            None if a.checked_sub(a).is_some_and(|zero| b == zero) => {
                refuse("calculate the remainder with a divisor of zero")
            }
            None => overflow("calculate the remainder"),
        }
    }

    /// `-a`.
    #[track_caller]
    pub fn neg<T: Int>(a: impl Operand<T>) -> T {
        checked(a.int().checked_neg(), "negate")
    }

    /// The integer methods `#[client]` rewrites to checked ones:
    /// `a.pow(e)` becomes `Checked(a).pow(e)`, `abs` alike, and an integer `sum` or
    /// `product` of an iterator `Checked(iterator).sum()`, so an overflow
    /// (or a 64-bit result beyond ±(2⁵³ − 1)) is the same error in Rust, in
    /// every build, as in the browser.
    #[derive(Debug, Clone, Copy)]
    pub struct Checked<T>(pub T);

    /// A result that fits the type but not JavaScript's exact range.
    #[track_caller]
    fn safe<T: Int>(value: T, operation: &str) -> T {
        if value.is_safe() { value } else { overflow(operation) }
    }

    impl<A: Value> Checked<A> {
        /// `a.pow(exponent)`.
        #[track_caller]
        #[must_use]
        pub fn pow(self, exponent: u32) -> A::Int {
            checked(self.0.get().checked_pow(exponent), "exponentiate")
        }

        /// `a.checked_add(b)`: `None` beyond the type, an overflow beyond
        /// ±(2⁵³ − 1). `b` has the receiver's type, as for the inherent
        /// method, so an argument whose type Rust infers (`let step = 1`, a
        /// block, an `if`) is inferred from the receiver (L7-F12).
        #[track_caller]
        pub fn checked_add(self, b: A::Int) -> Option<A::Int> {
            self.0.get().checked_add(b).map(|value| safe(value, "add"))
        }

        /// `a.checked_sub(b)`, as [`Checked::checked_add`].
        #[track_caller]
        pub fn checked_sub(self, b: A::Int) -> Option<A::Int> {
            self.0.get().checked_sub(b).map(|value| safe(value, "subtract"))
        }

        /// `a.checked_mul(b)`, as [`Checked::checked_add`].
        #[track_caller]
        pub fn checked_mul(self, b: A::Int) -> Option<A::Int> {
            self.0.get().checked_mul(b).map(|value| safe(value, "multiply"))
        }

        /// `a.saturating_add(b)`: saturating at the type's bounds, an
        /// overflow beyond ±(2⁵³ − 1).
        #[track_caller]
        pub fn saturating_add(self, b: A::Int) -> A::Int {
            safe(self.0.get().saturating_add(b), "add")
        }

        /// `a.saturating_sub(b)`, as [`Checked::saturating_add`].
        #[track_caller]
        pub fn saturating_sub(self, b: A::Int) -> A::Int {
            safe(self.0.get().saturating_sub(b), "subtract")
        }

        /// `a.saturating_mul(b)`, as [`Checked::saturating_add`].
        #[track_caller]
        pub fn saturating_mul(self, b: A::Int) -> A::Int {
            safe(self.0.get().saturating_mul(b), "multiply")
        }
    }

    impl<A: Value> Checked<A>
    where
        A::Int: std::ops::Neg,
    {
        /// `a.abs()`, of a signed type: the least value has none, which
        /// only a build with overflow checks said (L7-F12).
        #[track_caller]
        #[must_use]
        pub fn abs(self) -> A::Int {
            let value = self.0.get();
            let negative = value.checked_sub(value).is_some_and(|zero| value < zero);
            if negative { checked(value.checked_neg(), "negate") } else { value }
        }
    }

    /// An integer type's `abs_diff`, whose result is its unsigned type.
    pub trait AbsDiff: Sealed + Int {
        /// The unsigned type of the difference.
        type Output: Int;
        /// `self.abs_diff(other)`.
        fn abs_diff(self, other: Self) -> Self::Output;
    }

    macro_rules! abs_diff {
        ($($type:ty => $output:ty),*) => {$(
            impl AbsDiff for $type {
                type Output = $output;
                fn abs_diff(self, other: Self) -> $output { <$type>::abs_diff(self, other) }
            }
        )*};
    }

    abs_diff!(i8 => u8, i16 => u16, i32 => u32, i64 => u64, isize => usize,
        u8 => u8, u16 => u16, u32 => u32, u64 => u64, usize => usize);

    impl<A: Value> Checked<A>
    where
        A::Int: AbsDiff,
    {
        /// `a.abs_diff(b)`: an overflow beyond ±(2⁵³ − 1) (L7-F12).
        #[track_caller]
        #[must_use]
        pub fn abs_diff(self, b: A::Int) -> <A::Int as AbsDiff>::Output {
            safe(AbsDiff::abs_diff(self.0.get(), b), "subtract")
        }
    }

    impl<S: AsRef<str>> Checked<S> {
        /// `text.parse::<T>()` of an integer.
        ///
        /// # Errors
        ///
        /// What `str::parse` returns, and "too large" or "too small" also
        /// for a value beyond ±(2⁵³ − 1): the browser cannot hold it
        /// exactly (L7-F12), and what a person typed is for the application
        /// to answer, not a mistake in it.
        pub fn parse<T: std::str::FromStr + Int>(self) -> Result<T, T::Err> {
            let text = self.0.as_ref();
            match text.parse::<T>() {
                // Past every integer type's range, so the type's own error.
                Ok(value) if !value.is_safe() => {
                    let sign = if text.starts_with('-') { "-" } else { "" };
                    format!("{sign}{}", "9".repeat(60)).parse()
                }
                parsed => parsed,
            }
        }
    }

    impl<I: Iterator> Checked<I> {
        /// `iterator.sum()` of integers.
        #[track_caller]
        pub fn sum<S: Cast>(self) -> S
        where
            I::Item: Operand<S>,
        {
            self.0.fold(S::narrow(0), |total, item| checked(total.checked_add(item.int()), "add"))
        }

        /// `iterator.product()` of integers.
        #[track_caller]
        pub fn product<S: Cast>(self) -> S
        where
            I::Item: Operand<S>,
        {
            self.0.fold(S::narrow(1), |total, item| {
                checked(total.checked_mul(item.int()), "multiply")
            })
        }
    }
    /// An integer as an `i128` and back, with `as`'s wrapping.
    pub trait Cast: Sealed + Int {
        /// Widened.
        fn widen(self) -> i128;
        /// `value as Self`.
        fn narrow(value: i128) -> Self;
    }

    macro_rules! cast {
        ($($type:ty),*) => {$(
            impl Cast for $type {
                fn widen(self) -> i128 { i128::from(self) }
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_possible_wrap, reason = "`as`'s wrapping is the semantics being reproduced")]
                fn narrow(value: i128) -> Self { value as $type }
            }
        )*};
    }
    cast!(i8, i16, i32, i64, u8, u16, u32, u64);

    impl Cast for isize {
        #[allow(clippy::cast_possible_truncation, reason = "64-bit targets; 32-bit ones hold less")]
        fn widen(self) -> i128 {
            self as i128
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "`as`'s wrapping is the semantics being reproduced"
        )]
        fn narrow(value: i128) -> Self {
            value as isize
        }
    }

    impl Cast for usize {
        #[allow(clippy::cast_possible_truncation, reason = "64-bit targets; 32-bit ones hold less")]
        fn widen(self) -> i128 {
            self as i128
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "`as`'s wrapping is the semantics being reproduced"
        )]
        fn narrow(value: i128) -> Self {
            value as usize
        }
    }

    /// `value as T` between integers: `as`'s wrapping, with a 64-bit result
    /// beyond ±(2⁵³ − 1) an overflow (what the browser's runtime does).
    #[track_caller]
    pub fn cast<F: Value, T: Cast>(value: F) -> T
    where
        F::Int: Cast,
    {
        let result = T::narrow(value.get().widen());
        if result.is_safe() { result } else { overflow("cast") }
    }

    /// `value as T` from a float: saturating (`NaN` is zero), with a 64-bit
    /// result beyond ±(2⁵³ − 1) an overflow.
    #[track_caller]
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "saturating float-to-integer conversion is `as`'s own"
    )]
    pub fn cast_float<T: Cast>(value: impl Into<f64>) -> T {
        // Narrow targets saturate, as `as` does; a wide result beyond
        // JavaScript's range is an overflow.
        let saturated = saturate::<T>(value.into());
        if saturated.is_safe() { saturated } else { overflow("cast") }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        reason = "saturating float-to-integer conversion is `as`'s own"
    )]
    fn saturate<T: Cast>(value: f64) -> T {
        // `f64 as i128` saturates at i128's range; clamping to T's range
        // gives `f64 as T`.
        let wide = value as i128;
        let min = range::<T>(false);
        let max = range::<T>(true);
        T::narrow(wide.clamp(min, max))
    }

    fn range<T: Cast>(max: bool) -> i128 {
        // The type's extremes, found through wrapping: all ones narrowed.
        let all_ones = T::narrow(-1).widen();
        if all_ones == -1 {
            // Signed: 2^(bits-1) - 1 and its negative minus one.
            let top = (0..128)
                .map(|bit| 1_i128 << bit)
                .find(|value| T::narrow(*value).widen() != *value)
                .unwrap_or(1 << 64);
            if max { top - 1 } else { -top }
        } else if max {
            all_ones
        } else {
            0
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn results_within_range_are_exact() {
            assert_eq!(add(2_i32, 3), 5);
            assert_eq!(div(-7_i32, 2), -3, "truncated toward zero");
            assert_eq!(rem(-7_i32, 2), -1);
            assert_eq!(sub(5_usize, 5_usize), 0);
        }

        #[test]
        #[should_panic(expected = "attempt to add with overflow")]
        fn a_narrow_overflow_panics() {
            let _ = add(i32::MAX, 1);
        }

        #[test]
        #[should_panic(expected = "attempt to multiply with overflow")]
        fn a_wide_result_beyond_javascript_panics() {
            let _ = mul(super::super::MAX_SAFE_INTEGER, 2_i64);
        }

        #[test]
        #[should_panic(expected = "attempt to subtract with overflow")]
        fn an_unsigned_underflow_panics() {
            let _ = sub(0_usize, 1_usize);
        }

        #[test]
        #[should_panic(expected = "attempt to divide by zero")]
        fn division_by_zero_panics() {
            let _ = div(1_i32, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_config_prints_the_names_of_its_headers_only() {
        let config = ClientConfig {
            server: "https://example.com".into(),
            headers: vec![("Authorization".into(), "Bearer zq-marker".into())],
            allow_plain_http: false,
        };
        let printed = format!("{config:?} {config:#?}");
        assert!(!printed.contains("zq-marker"), "{printed}");
        assert!(printed.contains("Authorization"), "{printed}");
    }

    #[test]
    fn state_beyond_javascript_is_refused() {
        #[derive(Serialize)]
        struct State {
            id: i64,
        }
        assert!(state_json(&State { id: MAX_SAFE_INTEGER }).is_ok());
        let error = state_json(&State { id: MAX_SAFE_INTEGER + 1 }).unwrap_err();
        assert!(matches!(error, StateError::Unsafe(_)));
        assert!(!error.to_string().contains("9007199254740992"), "{error}");
    }

    // U46, after U36 N2: the error quoted the answer.
    #[test]
    fn an_answer_that_does_not_decode_is_not_quoted() {
        let answer = HttpResponse::new(200, Vec::new(), br#""typed""#.to_vec());
        let error = decode::<u32>(&answer).unwrap_err().to_string();
        assert!(error.contains("Data error at line 1") && !error.contains("typed"), "{error}");
    }
}

#[cfg(test)]
mod parse_tests {
    use super::rt::Checked;

    #[test]
    fn a_whole_number_the_browser_cannot_hold_is_an_error_not_a_panic() {
        let parse = |text: &str| Checked(text).parse::<i64>().map_err(|error| error.to_string());
        assert_eq!(parse("9007199254740991"), Ok(super::MAX_SAFE_INTEGER));
        assert_eq!(parse("-9007199254740991"), Ok(-super::MAX_SAFE_INTEGER));
        let refused = |text: &str, why: &str| {
            assert_eq!(parse(text), Err(format!("number too {why} to fit in target type")));
        };
        refused("9007199254740992", "large");
        refused("-9007199254740992", "small");
        refused("9223372036854775807", "large");
        refused("9223372036854775808", "large");
        assert!(Checked("9007199254740991").parse::<u64>().is_ok());
        assert!(Checked("9007199254740992").parse::<u64>().is_err());
    }
}

#[cfg(test)]
mod topic_tests {
    use std::pin::pin;
    use std::sync::{Arc, PoisonError, mpsc};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use rustnative_core::Services;

    use super::{Channel, Effects, Reply, Topics, next_message};

    fn subscribe<M: Send + 'static>(
        topics: &Arc<Topics>,
        reply: impl Fn(i32) -> M + Send + Sync + 'static,
    ) -> (Arc<Channel>, Reply<M>) {
        let services = Services::default().with_extension(Arc::clone(topics));
        let mut fx = Effects::<M>::new();
        fx.subscribe("total", reply);
        let subscribe = fx.take_subscriptions().remove(0);
        subscribe(&services).expect("there are topics")
    }

    /// The messages there are now, as the component's task takes them.
    fn heard<M: 'static>((channel, reply): &(Arc<Channel>, Reply<M>)) -> Vec<M> {
        std::iter::from_fn(|| {
            let mut next = pin!(next_message(Arc::clone(channel), Arc::clone(reply)));
            match next.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                Poll::Ready(message) => Some(message),
                Poll::Pending => None,
            }
        })
        .collect()
    }

    // L7-F15: published from another thread while a component subscribes.
    #[test]
    fn a_value_published_during_a_subscription_is_not_missed() {
        let topics = Arc::new(Topics::default());
        topics.publish("total", 1.into());
        // A publisher that has the list, and has yet to set its value.
        let list = topics.subscribed();
        let (subscribed, wait) = mpsc::channel();
        let others = Arc::clone(&topics);
        std::thread::spawn(move || subscribed.send(subscribe(&others, |value| value)).ok());
        // Time for the other thread to come as far as it can.
        assert!(wait.recv_timeout(Duration::from_millis(200)).is_err(), "the list is taken");
        let mut values = topics.values.lock().unwrap_or_else(PoisonError::into_inner);
        values.insert("total".into(), 2.into());
        drop(values);
        drop(list);
        let subscription = wait.recv().expect("the thread subscribes");
        assert_eq!(heard(&subscription), [2]);
        topics.publish("total", 3.into());
        topics.publish("total", "not a number".into());
        topics.publish("total", 4.into());
        assert_eq!(heard(&subscription), [3, 4]);
    }

    // L7-F15: what the application makes of a value runs under no lock.
    #[test]
    fn a_reply_that_uses_the_topics_does_not_wait_for_itself() {
        let topics = Arc::new(Topics::default());
        topics.publish("total", 1.into());
        let (done, wait) = mpsc::channel();
        // On a thread of its own: what waits for itself never ends.
        std::thread::spawn(move || {
            let own = Arc::clone(&topics);
            let subscription = subscribe(&topics, move |value| {
                own.publish("double", (value * 2).into());
                own.subscriber_count("total")
            });
            topics.publish("total", 4.into());
            done.send((heard(&subscription), topics.get("double"))).ok();
        });
        let answer =
            wait.recv_timeout(Duration::from_secs(10)).expect("the reply waits for itself");
        assert_eq!(answer, (vec![1, 1], Some(8.into())));
    }

    // L7-F15: who hears a value and asks for it is given no older one.
    #[test]
    fn a_value_is_set_before_a_subscriber_can_hear_it() {
        let topics = Arc::new(Topics::default());
        let subscription = subscribe(&topics, |value| value);
        // The publisher comes as far as the queue, and no further.
        let queue = subscription.0.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let others = Arc::clone(&topics);
        let publisher = std::thread::spawn(move || others.publish("total", 5.into()));
        let set = (0..1000).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            topics.get("total") == Some(5.into())
        });
        drop(queue);
        publisher.join().expect("the value is published");
        assert!(set, "the value is queued before it is set");
        assert_eq!(heard(&subscription), [5]);
    }

    // L7-F15: a `reply` that panics is its own component's failure.
    #[test]
    fn a_reply_that_panics_stops_neither_the_publisher_nor_the_others() {
        let topics = Arc::new(Topics::default());
        topics.publish("total", 1.into());
        let failing =
            subscribe(&topics, |value| -> i32 { panic!("the reply to {value} has failed") });
        let other = subscribe(&topics, |value| value);
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| heard(&failing)));
        assert!(failed.is_err(), "the panic is the component's");
        topics.publish("total", 2.into());
        assert_eq!(heard(&other), [1, 2]);
        assert_eq!((topics.get("total"), topics.subscriber_count("total")), (Some(2.into()), 2));
    }
}

#[cfg(test)]
mod event_tests {
    use rustnative_core::wire::WireKeys;
    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, CalendarDate, ClipboardAction, Composition, Event,
        KeyCode, KeyModifiers, Lifecycle, Node, NodeId, Point, PointerButton, PointerButtons,
        PointerEvent, PointerKind, Rect, VirtualElement, WheelDelta,
    };

    #[test]
    fn every_browser_event_reads_back_as_itself() {
        let id = || NodeId::from_key("k");
        let pointer =
            PointerEvent::new(3, PointerKind::Pen, Point::new(4, -5), std::time::Duration::ZERO)
                .with_buttons(
                    PointerButtons::none().with(PointerButton::Primary).with(PointerButton::Back),
                )
                .with_button(PointerButton::Primary)
                .with_modifiers(KeyModifiers { shift: true, ..KeyModifiers::default() })
                .with_pressure(0.25);
        let events = [
            Event::Click { target: id() },
            Event::TextChanged { target: id(), value: "héllo".into() },
            Event::Toggled { target: id(), on: true },
            Event::ValueChanged { target: id(), value: -7 },
            Event::SelectionChanged { target: id(), index: Some(2) },
            Event::TabSelected { target: id(), index: 1 },
            Event::DateChanged { target: id(), date: CalendarDate::new(2026, 9, 27).unwrap() },
            Event::key_down(
                Some(id()),
                KeyCode::Character('é'),
                KeyModifiers { ctrl: true, ..KeyModifiers::default() },
            ),
            Event::KeyUp {
                target: None,
                key: KeyCode::Function(5),
                modifiers: KeyModifiers::default(),
            },
            Event::key_down(None, KeyCode::ArrowLeft, KeyModifiers::default()),
            Event::FocusGained { target: id() },
            Event::PointerDown { target: id(), pointer: pointer.clone() },
            Event::PointerMove { target: id(), pointer },
            Event::PointerEnter { target: id() },
            Event::Wheel { target: id(), delta: WheelDelta::Lines { x: 0, y: -120 } },
            Event::Composition {
                target: None,
                composition: Composition::Updated { text: "にほ".into(), cursor: 2 },
            },
            Event::Composition { target: Some(id()), composition: Composition::Cancelled },
            Event::Clipboard { target: None, action: ClipboardAction::Paste { text: None } },
            Event::Lifecycle(Lifecycle::Resuming),
            Event::AccessibilityAction {
                target: id(),
                element: Some(NodeId::from_key("bar-1")),
                action: rustnative_core::AccessibleAction::Increment,
            },
            Event::AccessibilityAction {
                target: id(),
                element: None,
                action: rustnative_core::AccessibleAction::ScrollIntoView,
            },
        ];
        let label = AccessibilityInfo::new(AccessibilityRole::Label);
        let bar = VirtualElement::new("bar-1", label, Rect::new(0, 0, 4, 4));
        let bars = AccessibilityInfo::new(AccessibilityRole::Image).element(bar);
        let shown = WireKeys::of(&Node::label("k", "").with_accessibility(bars));
        for event in events {
            let json = super::event_json(&event).expect("a browser event");
            assert_eq!(super::event_from_json(&json, &shown), Some(event), "{json}");
        }
    }

    // L7-F17: it was read as `LowMemory`.
    #[test]
    fn a_lifecycle_this_build_does_not_know_is_dropped() {
        use serde_json::json;
        let named = |value| {
            let json = json!({ "type": "Lifecycle", "value": value });
            super::event_from_json(&json, &WireKeys::default())
        };
        assert_eq!(named(json!("LowMemory")), Some(Event::Lifecycle(Lifecycle::LowMemory)));
        for value in [json!("Frozen"), json!("lowmemory"), json!(""), json!(null), json!(4)] {
            assert_eq!(named(value.clone()), None, "{value}");
        }
    }

    // U37 fix round 2 (U32's review): targets a page makes up are not
    // interned, and the event names nothing.
    #[test]
    fn a_made_up_target_names_nothing_and_interns_nothing() {
        let before = rustnative_core::NodeId::interned_keys();
        let shown = WireKeys::default();
        for index in 0..1_000 {
            let json = serde_json::json!({ "type": "Click", "target": format!("made-up-{index}") });
            assert_eq!(super::event_from_json(&json, &shown), None);
        }
        assert_eq!(rustnative_core::NodeId::interned_keys(), before);
    }

    // Second pass over the hosts, 7: a page did not say that a key is held
    // down. One of an earlier build leaves it out: it is a press.
    #[test]
    fn a_key_that_is_held_down_is_so_for_a_component_in_a_page() {
        use serde_json::json;
        let shown = WireKeys::default();
        for (said, repeated) in
            [(json!(true), true), (json!(false), false), (json!(null), false), (json!(1), false)]
        {
            let read = super::event_from_json(
                &json!({ "type": "KeyDown", "key": "Enter", "repeated": said }),
                &shown,
            );
            let (key, modifiers) = (KeyCode::Enter, KeyModifiers::default());
            let event = Event::KeyDown { target: None, key, modifiers, repeated };
            assert_eq!(read.as_ref(), Some(&event), "{said}");
            assert_eq!(
                super::event_from_json(&super::event_json(&event).unwrap(), &shown),
                Some(event)
            );
        }
        let earlier = super::event_from_json(&json!({ "type": "KeyDown", "key": "Enter" }), &shown);
        assert_eq!(earlier, Some(Event::key_down(None, KeyCode::Enter, KeyModifiers::default())));
    }

    // U37 fix round 3 (I3): text, keys, composition and clipboard aimed at
    // a node that is not here are dropped, not delivered as typed with
    // nothing focused; with no target they still arrive, untargeted.
    #[test]
    fn focus_events_at_an_unknown_node_are_dropped() {
        use serde_json::json;
        let made_up = "made-up-focus-target";
        let shown = WireKeys::default();
        let events = [
            json!({ "type": "TextInput", "text": "secret" }),
            json!({ "type": "KeyDown", "key": "Enter" }),
            json!({ "type": "KeyUp", "key": "Enter" }),
            json!({ "type": "Composition", "composition": "Started" }),
            json!({ "type": "Clipboard", "action": "Copy" }),
        ];
        for mut event in events {
            let untargeted =
                super::event_from_json(&event, &shown).expect("no target: nothing focused");
            assert_eq!(untargeted.target(), None, "{event}");
            event["target"] = json!(null);
            assert_eq!(super::event_from_json(&event, &shown), Some(untargeted), "{event}");
            event["target"] = json!(made_up);
            assert_eq!(super::event_from_json(&event, &shown), None, "{event}");
            event["target"] = json!(7);
            assert_eq!(super::event_from_json(&event, &shown), None, "{event}");
        }
    }
}

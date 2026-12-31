//! WebAssembly subtrees (Web milestone A's opt-in, and F): a component —
//! any component, with full Rust — built for `wasm32-unknown-unknown` and
//! run in the browser, in the page or in a Web Worker.
//!
//! A crate built for the browser names its components once:
//!
//! ```ignore
//! rustnative_web::wasm_subtree! {
//!     "counter" => rustnative_web::Client<counter::Counter>,
//!     "notes" => notes::Notes,
//! }
//! ```
//!
//! which, on `wasm32`, exports the module's interface to the runtime
//! (`rn_alloc`, `rn_init`, `rn_dispatch`, `rn_pump`, `rn_view`,
//! `rn_deadline`, `rn_complete`), and on every other target is nothing. The
//! glue is the framework's own: there is no `wasm-bindgen`, and the module
//! imports only the runtime's `rn` functions — the host clock, a wake-up
//! request, and one request channel through which the component's services
//! (HTTP, storage, the clipboard) reach the browser.
//!
//! Inside, a `ComponentTree` on a [`HostExecutor`] over the browser's clock
//! renders the component; its view leaves as the same elements the rest of
//! the page is made of, and the runtime patches them in.
//!
//! On the server, [`WasmSubtree`] renders the same component natively in
//! the page — so the subtree's first markup is there before the module
//! loads — and registers it as an island, so the module is loaded only by
//! pages that have one.
//!
//! [`HostExecutor`]: rustnative_core::HostExecutor

use rustnative_core::wire::WirePlace;
use rustnative_core::{
    Component, ComponentContext, Event, HttpRequest, HttpResponse, Node, Redirects, ServiceError,
    keys,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::client::{Island, IslandKind, ServerRender};

/// The file of module `name` below a page's assets
/// (`w/{name}.{hash}.wasm`). Its name carries the hash of `bytes`, as every
/// other script's does: a page runs the module it was rendered for, or, where
/// that is gone, none, and never one of another build.
#[must_use]
pub fn module_file(name: &str, bytes: &[u8]) -> String {
    let hash: String = crate::hash::sha256(&[bytes]).chars().take(16).collect();
    format!("w/{name}.{hash}.wasm")
}

/// A WebAssembly subtree: the module and the component in it, the
/// component's props (also the state the browser starts it from), and
/// whether it runs in a Web Worker.
pub struct WasmProps<C: Component> {
    /// The module's name (served below `/_rn/` as its [`module_file`]).
    pub module: &'static str,
    /// The component's name in the module (`wasm_subtree!`).
    pub component: &'static str,
    /// The component's props.
    pub props: C::Props,
    /// Run it in a Web Worker, off the page's main thread.
    pub worker: bool,
}

impl<C: Component> Clone for WasmProps<C> {
    fn clone(&self) -> Self {
        Self {
            module: self.module,
            component: self.component,
            props: self.props.clone(),
            worker: self.worker,
        }
    }
}

impl<C: Component> PartialEq for WasmProps<C> {
    fn eq(&self, other: &Self) -> bool {
        self.module == other.module
            && self.component == other.component
            && self.props == other.props
            && self.worker == other.worker
    }
}

impl<C: Component> WasmProps<C> {
    /// Component `component` of module `module`, starting from `props`, on
    /// the page's main thread.
    pub const fn new(module: &'static str, component: &'static str, props: C::Props) -> Self {
        Self { module, component, props, worker: false }
    }

    /// In a Web Worker.
    #[must_use]
    pub fn in_worker(mut self) -> Self {
        self.worker = true;
        self
    }
}

/// See the [module documentation](self).
pub struct WasmSubtree<C: Component> {
    props: WasmProps<C>,
}

impl<C: Component> Component for WasmSubtree<C>
where
    C::Props: Serialize,
{
    type Props = WasmProps<C>;
    type Message = ();

    fn new(props: WasmProps<C>) -> Self {
        Self { props }
    }

    fn props(&self) -> &WasmProps<C> {
        &self.props
    }

    fn set_props(&mut self, props: WasmProps<C>) {
        self.props = props;
    }

    fn view(&self) -> Node {
        Node::column("wasm", [])
    }

    fn update(&mut self, _: Event) {}

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let page = context.services().extension::<ServerRender>();
        if page.is_some() {
            // What the module's component will be told, not the page's.
            context.provide_env(&keys::CAPABILITIES, crate::traits::capabilities());
        }
        // What takes this markup over does not know the reader's keys, so
        // both name none's.
        context.provide_env(&keys::KEY_NAMES, rustnative_core::KeyNames::Other);
        let node = context.child_with_props::<C, _>("wasm", self.props.props.clone(), C::new);
        if let Some(render) = page {
            let env = WirePlace::of(context);
            if let (Some(owner), Ok(state)) =
                (node.id().owner(), crate::client::state_json(&self.props.props))
            {
                render.register(Island {
                    owner,
                    placed_by: Some(context.id()),
                    kind: IslandKind::Wasm {
                        module: self.props.module,
                        component: self.props.component,
                        env,
                        worker: self.props.worker,
                    },
                    state,
                    persist: false,
                });
            }
        }
        node
    }
}

/// Names a crate's components for the browser; see the [module
/// documentation](crate::wasm).
#[macro_export]
macro_rules! wasm_subtree {
    ($($name:literal => $component:ty),+ $(,)?) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            fn __rn_components() -> ::std::vec::Vec<(&'static str, $crate::wasm::host::Start)> {
                ::std::vec![$(($name, $crate::wasm::host::start::<$component> as $crate::wasm::host::Start)),+]
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn rn_alloc(length: usize) -> usize {
                $crate::wasm::host::alloc(length)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn rn_init(length: usize) -> u32 {
                $crate::wasm::host::init(length, &__rn_components())
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn rn_dispatch(length: usize) {
                $crate::wasm::host::dispatch(length);
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn rn_pump(resumed: u32) -> u32 {
                $crate::wasm::host::pump(resumed)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn rn_view(first: u32) -> usize {
                $crate::wasm::host::view(first)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn rn_out() -> usize {
                $crate::wasm::host::out()
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn rn_deadline() -> f64 {
                $crate::wasm::host::deadline()
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn rn_complete(id: u32, length: usize) {
                $crate::wasm::host::complete(id, length);
            }
        };
    };
}

/// `bytes` as text, one character (U+0000 to U+00FF) to a byte: how they
/// cross to the runtime, unchanged whatever they hold (`L7-F14`).
fn bytes_text(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The bytes [`bytes_text`] wrote, or `None` for text it did not write.
fn text_bytes(text: &str) -> Option<Vec<u8>> {
    text.chars().map(|character| u8::try_from(character).ok()).collect()
}

/// The bytes `answer` has at `field`, if any.
fn answered_bytes(answer: &Value, field: &str) -> Result<Option<Vec<u8>>, ServiceError> {
    let Some(text) = answer.get(field).and_then(Value::as_str) else { return Ok(None) };
    text_bytes(text).map(Some).ok_or_else(|| {
        ServiceError::new(format!("the runtime answered a {field} that is not bytes"))
    })
}

/// What the runtime is asked for the value stored under `key`, which
/// [`stored`] reads in its answer.
#[doc(hidden)]
#[must_use]
pub fn load(key: &str) -> Value {
    json!({ "kind": "storage_get", "key": key })
}

/// The value in the runtime's `answer` to [`load`], if one is stored.
///
/// # Errors
///
/// The browser refused, or what is stored was not written by [`store`].
#[doc(hidden)]
pub fn stored(answer: &Value) -> Result<Option<Vec<u8>>, ServiceError> {
    done(answer)?;
    answered_bytes(answer, "value")
}

/// What the runtime is asked, to store `value` under `key`.
#[doc(hidden)]
#[must_use]
pub fn store(key: &str, value: &[u8]) -> Value {
    json!({ "kind": "storage_set", "key": key, "value": bytes_text(value) })
}

/// What the runtime is asked, to remove what is stored under `key`.
#[doc(hidden)]
#[must_use]
pub fn forget(key: &str) -> Value {
    json!({ "kind": "storage_remove", "key": key })
}

/// What the runtime is asked for the clipboard's text, which [`pasted`]
/// reads in its answer.
#[doc(hidden)]
#[must_use]
pub fn paste() -> Value {
    json!({ "kind": "clipboard_read" })
}

/// The text in the runtime's `answer` to [`paste`], if there is any.
///
/// # Errors
///
/// The browser refused.
#[doc(hidden)]
pub fn pasted(answer: &Value) -> Result<Option<String>, ServiceError> {
    done(answer)?;
    Ok(answer.get("text").and_then(Value::as_str).map(str::to_owned))
}

/// What the runtime is asked, to copy `text` to the clipboard.
#[doc(hidden)]
#[must_use]
pub fn copy(text: &str) -> Value {
    json!({ "kind": "clipboard_write", "text": text })
}

/// Whether the runtime did what it was asked ([`store`], [`forget`],
/// [`copy`]).
///
/// # Errors
///
/// It did not, and `answer` says why.
#[doc(hidden)]
pub fn done(answer: &Value) -> Result<(), ServiceError> {
    match answer.get("error").and_then(Value::as_str) {
        Some(error) => Err(ServiceError::new(error)),
        None => Ok(()),
    }
}

/// `request` as the runtime reads it (`serviceRequest`).
#[doc(hidden)]
#[must_use]
pub fn fetch(request: &HttpRequest) -> Value {
    json!({
        "kind": "fetch",
        "url": request.url(),
        "method": request.method().as_str(),
        "headers": request.headers(),
        "body": bytes_text(request.body_bytes()),
        // The request's limits (L3-F36), which `rn-wasm.js` applies. It
        // reads a timeout of 0 as none, so what is left of a millisecond is one.
        "timeout": u64::try_from(request.time_limit().as_nanos().div_ceil(1_000_000))
            .unwrap_or(u64::MAX)
            .max(1),
        "limit": request.response_limit(),
        "redirect": if request.redirect_policy() == Redirects::Stop { "manual" } else { "follow" },
    })
}

/// The response in the runtime's `answer` to `request` ([`fetch`]).
///
/// # Errors
///
/// The request failed, or the server redirected one that does not follow
/// redirects.
#[doc(hidden)]
pub fn fetched(request: &HttpRequest, answer: &Value) -> Result<HttpResponse, ServiceError> {
    if let Some(error) = answer.get("error").and_then(Value::as_str) {
        // An error names the host at most, as the rest of an address may be a
        // secret. A browser quotes one it does not take: as it was asked for,
        // or written out in full.
        let url = request.url();
        let told = if url.contains("//") { error.replace(url, "") } else { error.to_owned() };
        let told: Vec<_> = told.split(' ').filter(|word| !word.contains("//")).collect();
        return Err(ServiceError::new(told.join(" ")));
    }
    let status = answer
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|status| u16::try_from(status).ok())
        .unwrap_or(0);
    // A browser answers a redirect it was told not to follow with an
    // opaque response (status 0, no `Location`), so a scoped
    // request, which follows redirects itself to check each hop
    // against its grant, cannot follow it here: say so rather than
    // hand back an empty success (U37 fix round 1, review L6).
    if status == 0 && request.redirect_policy() == Redirects::Stop {
        return Err(ServiceError::new(
            "the server redirected, and a browser does not expose where to; a request \
             scoped to granted origins cannot follow it here",
        ));
    }
    let body = answered_bytes(answer, "body")?.unwrap_or_default();
    let headers = answer
        .get("headers")
        .and_then(|headers| serde_json::from_value(headers.clone()).ok())
        .unwrap_or_default();
    Ok(HttpResponse::new(status, headers, body))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rustnative_core::HttpRequest;

    // L3-F36: a limit under a millisecond was sent as 0, which the runtime
    // reads as no limit.
    #[test]
    fn a_time_limit_under_a_millisecond_is_still_one() {
        let sent = |limit| {
            super::fetch(&HttpRequest::get("https://example.test").timeout(limit))["timeout"]
                .as_u64()
        };
        assert_eq!(sent(Duration::from_micros(300)), Some(1));
        assert_eq!(sent(Duration::ZERO), Some(1));
        assert_eq!(sent(Duration::from_micros(1500)), Some(2));
        assert_eq!(sent(Duration::from_secs(30)), Some(30_000));
        assert_eq!(sent(Duration::MAX), Some(u64::MAX));
    }

    // As Chrome says it, which writes the address out, and as Firefox does.
    #[test]
    fn an_error_does_not_quote_the_address_asked_for() {
        let told = |url: &str, error: &str| {
            let answer = serde_json::json!({ "error": error });
            super::fetched(&HttpRequest::get(url), &answer).expect_err("it failed").to_string()
        };
        let (url, full) = ("https://me:zq@a.test?t=z q", "https://me:zq@a.test/?t=z%20q");
        assert_eq!(
            told(url, &format!("a URL that includes credentials: {full}")),
            "a URL that includes credentials:"
        );
        assert_eq!(
            told(url, &format!("URL constructor: {url} is not a valid URL.")),
            "URL constructor:  is not a valid URL."
        );
        assert_eq!(told(url, "Failed to fetch"), "Failed to fetch");
    }

    // L7-F14, L7.10
    #[test]
    fn every_byte_crosses_to_the_runtime_and_back_unchanged() {
        let bytes: Vec<u8> = (0..=u8::MAX).collect();
        let text = super::bytes_text(&bytes);
        assert_eq!(text.chars().count(), bytes.len());
        assert_eq!(super::text_bytes(&text), Some(bytes));
        assert_eq!(super::text_bytes("\u{100}"), None, "not a byte");
    }
}

/// The browser host a `wasm_subtree!` module runs its component in.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod host {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashMap};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use rustnative_core::services::ServiceError;
    use rustnative_core::wire::{ComponentNames, WireKeys, WirePlace, WireTraits};
    use rustnative_core::{
        ClipboardService, Clock, Component, ComponentId, ComponentTree, Event, HostExecutor,
        HostWake, HttpRequest, HttpResponse, HttpService, Scheduler, Services, StorageService,
        Theme, keys,
    };
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    use super::{fetch, fetched};
    use crate::traits::Offers;

    #[link(wasm_import_module = "rn")]
    unsafe extern "C" {
        /// The page's clock, in milliseconds.
        fn rn_now() -> f64;
        /// Asks the runtime to call `rn_pump` after `delay` milliseconds;
        /// a negative `delay` is the resume: a pump as a task of its own,
        /// behind the input and rendering already queued (L3-F22), passed
        /// `resumed` = 1 so it reports the resume run (R2).
        fn rn_wake(delay: f64);
        /// Writes the `length` bytes of text at `pointer` to the console, as
        /// an error.
        fn rn_log(pointer: usize, length: usize);
        /// A request of the component's services: `id`, and the request as
        /// JSON at `pointer` (`length` bytes). The answer arrives through
        /// `rn_complete`.
        fn rn_request(id: u32, pointer: usize, length: usize);
    }

    /// Builds a component tree from its props.
    pub type Start = fn(Value, Services, Scheduler) -> Option<ComponentTree>;

    /// A component started from its props' JSON.
    #[must_use]
    pub fn start<C: Component>(
        props: Value,
        services: Services,
        scheduler: Scheduler,
    ) -> Option<ComponentTree>
    where
        C::Props: DeserializeOwned,
    {
        let props: C::Props = serde_json::from_value(props).ok()?;
        Some(ComponentTree::with_scheduler(C::new(props), services, Theme::default(), scheduler))
    }

    /// Asks the runtime for a pump (`rn_wake`).
    fn wake_after(delay: f64) {
        // SAFETY: an import the runtime provides, taking a number.
        unsafe { rn_wake(delay) };
    }

    /// A module has no standard error: what the framework logs goes to the
    /// page's console.
    fn log(line: &str) {
        // SAFETY: an import the runtime provides, which reads the text
        // before it returns.
        unsafe { rn_log(line.as_ptr() as usize, line.len()) };
    }

    struct BrowserClock;

    impl Clock for BrowserClock {
        fn now(&self) -> Duration {
            // SAFETY: an import the runtime provides, taking and returning
            // plain numbers.
            let milliseconds = unsafe { rn_now() };
            Duration::from_secs_f64(milliseconds.max(0.0) / 1000.0)
        }
    }

    struct Host {
        tree: ComponentTree,
        /// What the page calls the components of the last view, and its nodes.
        names: ComponentNames,
        shown: WireKeys,
        executor: HostExecutor,
        options: Value,
        /// Where on the page it is, as the page and the browser said it.
        place: WirePlace,
        /// Where the component's own editors draw the text being typed: left,
        /// top, width and height, by node key.
        carets: BTreeMap<String, (i32, i32, i32, i32)>,
        /// The node a component asked the keyboard for, and where it was then.
        asked: Option<(String, Option<String>)>,
    }

    impl Host {
        /// The view to give the page, whose events are then read by it.
        fn show(&mut self) -> rustnative_core::Node {
            let view = self.tree.unresolved_view();
            self.names = self.tree.component_names(ComponentId::ROOT).after(&self.names);
            self.shown = WireKeys::named(&view, &self.names);
            view
        }
    }

    #[derive(Default)]
    struct Pending {
        answer: Option<Value>,
        waker: Option<Waker>,
    }

    thread_local! {
        static INBOX: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        static OUTBOX: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    }

    /// Requests in flight, by id; shared with the services, which must be
    /// `Send + Sync` (a module has one thread, so the lock never waits).
    static REQUESTS: Mutex<Option<HashMap<u32, Pending>>> = Mutex::new(None);
    static NEXT: Mutex<u32> = Mutex::new(1);

    fn inbox() -> Vec<u8> {
        INBOX.with(|inbox| std::mem::take(&mut *inbox.borrow_mut()))
    }

    /// A buffer of `length` bytes the runtime writes its input into.
    #[must_use]
    pub fn alloc(length: usize) -> usize {
        INBOX.with(|inbox| {
            let mut inbox = inbox.borrow_mut();
            inbox.clear();
            inbox.resize(length, 0);
            inbox.as_mut_ptr() as usize
        })
    }

    /// Starts the component named in the input (`{component, props, scope,
    /// flow, env}`); `1` if it started.
    #[must_use]
    pub fn init(length: usize, components: &[(&'static str, Start)]) -> u32 {
        rustnative_core::log::set_error_log(log);
        let input: Value = serde_json::from_slice(&inbox()[..length]).unwrap_or_default();
        let name = input.get("component").and_then(Value::as_str).unwrap_or_default();
        let Some((_, start)) = components.iter().find(|(candidate, _)| *candidate == name) else {
            return 0;
        };
        let executor = HostExecutor::new(Arc::new(BrowserClock));
        // The island's wake from its creation (H3): a task the first render
        // spawns already reaches the page. Woken outside a pump: as soon as
        // the page's current job ends. Resumed after a pump that left tasks
        // ready: as a task of its own, so the page's input and rendering
        // come first (L3-F22).
        // The page's macrotask channel never refuses.
        let host = HostWake::new(
            || wake_after(0.0),
            || {
                wake_after(-1.0);
                rustnative_core::Resumed::Queued
            },
        );
        let scheduler = Scheduler::with_host(Arc::new(executor.clone()), host);
        let services = Services::default()
            .with_http(Arc::new(Bridge))
            .with_storage(Arc::new(Bridge))
            .with_clipboard(Arc::new(Bridge));
        let props = input.get("props").cloned().unwrap_or(Value::Null);
        let Some(mut tree) = start(props, services, scheduler) else { return 0 };
        let env = input.get("env").cloned().unwrap_or_default();
        let place: WirePlace = serde_json::from_value(env).unwrap_or_default();
        place.tell(&mut tree);
        tree.set_environment(&keys::CAPABILITIES, crate::traits::capabilities());
        // A render error is kept in the tree's `last_render_error`; the page
        // reads the view either way.
        drop(tree.render());
        let options = json!({ "scope": input.get("scope"), "flow": input.get("flow") });
        HOST.with(|host| {
            // Nothing is named yet: the first view the page takes is (`view`).
            *host.borrow_mut() = Some(Host {
                tree,
                names: ComponentNames::default(),
                shown: WireKeys::default(),
                executor,
                options,
                place,
                carets: BTreeMap::new(),
                asked: None,
            });
        });
        1
    }

    /// Delivers the event in the input, or what the browser is like
    /// (`{traits}`).
    pub fn dispatch(length: usize) {
        let input: Value = serde_json::from_slice(&inbox()[..length]).unwrap_or_default();
        HOST.with(|host| {
            if let Some(host) = host.borrow_mut().as_mut() {
                if let Some(traits) = input.get("traits") {
                    if let Ok(traits) = serde_json::from_value::<WireTraits>(traits.clone()) {
                        host.place.tell_browser(&mut host.tree, &traits);
                    }
                    if let Ok(offers) = serde_json::from_value::<Offers>(traits.clone()) {
                        offers.tell(&mut host.tree);
                    }
                } else if let Some(event) = crate::client::event_from_json(&input, &host.shown) {
                    if matches!(event, Event::FocusGained { .. } | Event::FocusLost { .. }) {
                        host.asked = None;
                    }
                    host.tree.dispatch(event);
                }
            }
        });
    }

    /// Runs the tasks that are ready; `1` if the view may have changed.
    /// `resumed` is `1` for the pump the island's resume asked for: it is
    /// reported first, so the next may be asked for (R2).
    #[must_use]
    pub fn pump(resumed: u32) -> u32 {
        HOST.with(|host| {
            host.borrow_mut().as_mut().map_or(0, |host| {
                if resumed != 0 {
                    host.tree.scheduler().resume_fired();
                }
                u32::from(host.tree.pump_tasks())
            })
        })
    }

    /// Milliseconds until the next delay is due (`-1`: none).
    #[must_use]
    pub fn deadline() -> f64 {
        HOST.with(|host| {
            let host = host.borrow();
            let Some(host) = host.as_ref() else { return -1.0 };
            host.executor.next_deadline().map_or(-1.0, |deadline| {
                let now = BrowserClock.now();
                deadline.saturating_sub(now).as_secs_f64() * 1000.0
            })
        })
    }

    /// The view as elements, written to the output buffer; its length.
    /// `first` is `1` for one the page may take over the server's markup with:
    /// the names it knows begin with that view, as the server's do, and not
    /// with one it was given before and did not take.
    #[must_use]
    pub fn view(first: u32) -> usize {
        let encoded = HOST.with(|host| {
            let mut host = host.borrow_mut();
            host.as_mut().map(|host| {
                if first != 0 {
                    host.names = ComponentNames::default();
                }
                let view = host.show();
                let mut encoded = crate::live::encode(&view, &host.names, &host.options, None);
                let requests = host.tree.take_input_requests();
                host.tree.forget_host_requests();
                // Said until the focus moves: a page passes over a view that is
                // older than what was done since.
                let asked = rustnative_core::InputRequest::focus_of(&requests, &host.shown);
                host.asked = asked.or(host.asked.take());
                if let Some(asked) = &host.asked {
                    encoded["focus"] = json!(asked);
                }
                if !(host.carets.is_empty() && requests.is_empty()) {
                    let carets = &mut host.carets;
                    rustnative_core::InputRequest::caret_areas(requests, &host.shown, carets);
                    encoded["carets"] = json!(host.carets.iter().collect::<Vec<_>>());
                }
                encoded
            })
        });
        let bytes = serde_json::to_vec(&encoded.unwrap_or(Value::Null)).unwrap_or_default();
        let length = bytes.len();
        OUTBOX.with(|outbox| *outbox.borrow_mut() = bytes);
        length
    }

    /// Where the output buffer is.
    #[must_use]
    pub fn out() -> usize {
        OUTBOX.with(|outbox| outbox.borrow().as_ptr() as usize)
    }

    /// The answer to request `id`, in the input.
    pub fn complete(id: u32, length: usize) {
        let answer: Value = serde_json::from_slice(&inbox()[..length]).unwrap_or(Value::Null);
        let waker = {
            let mut requests = REQUESTS.lock().unwrap_or_else(PoisonError::into_inner);
            let pending = requests.get_or_insert_with(HashMap::new).entry(id).or_default();
            pending.answer = Some(answer);
            pending.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// One request to the runtime, answered through `complete`.
    struct Request {
        id: u32,
    }

    impl Future for Request {
        type Output = Value;
        fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Value> {
            let mut requests = REQUESTS.lock().unwrap_or_else(PoisonError::into_inner);
            let pending = requests.get_or_insert_with(HashMap::new).entry(self.id).or_default();
            if let Some(answer) = pending.answer.take() {
                requests.get_or_insert_with(HashMap::new).remove(&self.id);
                return Poll::Ready(answer);
            }
            pending.waker = Some(context.waker().clone());
            Poll::Pending
        }
    }

    fn request(value: &Value) -> Request {
        let id = {
            let mut next = NEXT.lock().unwrap_or_else(PoisonError::into_inner);
            *next += 1;
            *next
        };
        let bytes = serde_json::to_vec(value).unwrap_or_default();
        // SAFETY: the pointer and length describe `bytes`, alive for the
        // call; the runtime copies them out before returning.
        unsafe { rn_request(id, bytes.as_ptr() as usize, bytes.len()) };
        Request { id }
    }

    /// The component's services, carried out by the runtime.
    struct Bridge;

    #[async_trait::async_trait]
    impl HttpService for Bridge {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
            fetched(&request, &self::request(&fetch(&request)).await)
        }
    }

    #[async_trait::async_trait]
    impl StorageService for Bridge {
        async fn get(&self, key: String) -> Result<Option<Vec<u8>>, ServiceError> {
            super::stored(&request(&super::load(&key)).await)
        }

        async fn set(&self, key: String, value: Vec<u8>) -> Result<(), ServiceError> {
            super::done(&request(&super::store(&key, &value)).await)
        }

        async fn remove(&self, key: String) -> Result<(), ServiceError> {
            super::done(&request(&super::forget(&key)).await)
        }
    }

    #[async_trait::async_trait]
    impl ClipboardService for Bridge {
        async fn read_text(&self) -> Result<Option<String>, ServiceError> {
            super::pasted(&request(&super::paste()).await)
        }

        async fn write_text(&self, value: String) -> Result<(), ServiceError> {
            super::done(&request(&super::copy(&value)).await)
        }
    }
}

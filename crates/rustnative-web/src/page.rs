//! Pages (Web milestone H): a component tree rendered on the server for
//! one request, as a complete HTML document — whole, or streamed with its
//! slow parts following the first bytes.
//!
//! A [`Page`] is a head, a root component with its props, and how it
//! renders ([`Strategy`]). [`render`] runs it: a `ComponentTree` per
//! request, on the calling thread, with the request's services (the
//! [`RequestInfo`], the render's island registry) and a [`HostExecutor`] of
//! its own, so the render can wait for the data its components load — and
//! nothing process-wide is on the path. The renderer renders, runs the
//! request's tasks until none is left (or the page's budget runs out), and
//! renders again: a render may await, and is deterministic. When the
//! response is written, the tree and its executor are dropped, and every
//! task the request started is dropped with them.
//!
//! The document ships JavaScript only when the tree has an interactive
//! subtree (selective attachment, `W-IS-1`): each client component's root
//! is marked `data-rn-i`, the page data (`#rn-data`) lists them with their
//! state, and one module script — the runtime — attaches them.
//!
//! ```
//! use rustnative_core::{Component, Event, Node};
//! use rustnative_web::head::Head;
//! use rustnative_web::page::{Page, PageContext, render};
//! use rustnative_web::request::RequestInfo;
//!
//! struct About;
//! impl Component for About {
//!     type Props = ();
//!     type Message = ();
//!     fn new(_: ()) -> Self { Self }
//!     fn props(&self) -> &() { &() }
//!     fn set_props(&mut self, _: ()) {}
//!     fn view(&self) -> Node { Node::label("about", "Rust Native") }
//!     fn update(&mut self, _: Event) {}
//! }
//!
//! let page = Page::new::<About>(Head::new("About", "What Rust Native is."), ()).lang("en");
//! let rendered = render(page, &PageContext::new(Some(RequestInfo::get("/about"))));
//! assert!(rendered.html.starts_with("<!doctype html><html lang=\"en\" data-rn-build="));
//! assert!(rendered.html.contains("<span id=\"about\""));
//! assert!(!rendered.html.contains("<script"), "no interactive subtree, no JavaScript");
//! ```

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use rustnative_core::{
    Clock, Component, ComponentId, ComponentTree, HostExecutor, KeyNames, LayoutDirection, Locale,
    Scheduler, Services, SystemClock, Theme, keys, wire,
};
use serde_json::{Map, Value, json};

use crate::client::{ClientModule, IslandKind, Note, ServerRender};
use crate::css::StyleSheet;
use crate::dom::{Child, Element, Marks, Realizer};
use crate::head::Head;
use crate::html::{escape_into, json_for_script, render_into};
use crate::image::ImageFiles;
use crate::request::RequestInfo;

/// How a page renders (`W-MF-2`), declared per route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strategy {
    /// Rendered once, with no request, and served as it is (a static
    /// export's pages; a server caches the document).
    Static,
    /// Rendered for each request, whole: the response starts when the
    /// render has settled.
    #[default]
    Server,
    /// Rendered for each request and streamed: the shell, with each
    /// [`crate::pending::pending`] boundary's fallback, is sent at once, and
    /// each boundary follows on the same response when its data arrives.
    Streamed,
    /// The server renders everything but the interactive subtrees, which
    /// the browser renders when it attaches them.
    ClientOnly,
}

type Build = Arc<dyn Fn(Services, Theme, Scheduler) -> ComponentTree + Send + Sync>;

/// A page: its head, its root component, and how it renders.
#[derive(Clone)]
pub struct Page {
    head: Head,
    lang: Option<String>,
    rtl: Option<bool>,
    strategy: Strategy,
    partial: bool,
    theme: Theme,
    budget: Duration,
    status: u16,
    build: Build,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("head", &self.head)
            .field("strategy", &self.strategy)
            .field("partial", &self.partial)
            .finish_non_exhaustive()
    }
}

impl Page {
    /// A page whose root is component `C` with `props`.
    #[must_use]
    pub fn new<C: Component>(head: Head, props: C::Props) -> Self
    where
        C::Props: Send + Sync,
    {
        Self {
            head,
            lang: None,
            rtl: None,
            strategy: Strategy::Server,
            partial: false,
            theme: Theme::default(),
            budget: Duration::from_secs(5),
            status: 200,
            build: Arc::new(move |services, theme, scheduler| {
                ComponentTree::with_scheduler(C::new(props.clone()), services, theme, scheduler)
            }),
        }
    }

    /// The page's language, as a BCP 47 tag: the locale its components
    /// render in (`keys::LOCALE`: messages, and what a component does by
    /// it), the document's language (`<html lang>`), and, unless
    /// [`Self::rtl`] says otherwise, the direction its script is written in.
    /// Without it, the framework's default locale. A WebAssembly subtree goes
    /// on in it too. A live subtree ([`crate::live::Live`]) does not have it
    /// yet: its session is not told, so it is in the default locale here as
    /// well. (Migration, 2026-12: it was only `<html lang>`, and the
    /// components rendered in the default.)
    #[must_use]
    pub fn lang(mut self, lang: &str) -> Self {
        self.lang = Some(lang.to_owned());
        self
    }

    /// Whether the page is right-to-left (`<html dir="rtl">`, and
    /// `keys::LAYOUT_DIRECTION`): layout mirrors with no change to the
    /// application. Without it, as the page's language is written.
    #[must_use]
    pub const fn rtl(mut self, rtl: bool) -> Self {
        self.rtl = Some(rtl);
        self
    }

    /// How the page renders.
    #[must_use]
    pub const fn strategy(mut self, strategy: Strategy) -> Self {
        self.strategy = strategy;
        self
    }

    /// Partial prerendering (`C06-1`): the page's static shell — rendered
    /// once with no request, every boundary a dynamic component is in left
    /// as its fallback — is cached and sent at once, and the dynamic parts
    /// are streamed for each request. Implies [`Strategy::Streamed`].
    #[must_use]
    pub const fn partial(mut self) -> Self {
        self.partial = true;
        self.strategy = Strategy::Streamed;
        self
    }

    /// Whether the page is partially prerendered.
    #[must_use]
    pub const fn is_partial(&self) -> bool {
        self.partial
    }

    /// The page's strategy.
    #[must_use]
    pub const fn render_strategy(&self) -> Strategy {
        self.strategy
    }

    /// The theme its styles resolve against.
    #[must_use]
    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// How long a render may wait for its data (default 5 seconds): past
    /// it, whatever has not arrived is sent as its fallback.
    #[must_use]
    pub const fn budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// The response status (default 200; a not-found page is 404).
    #[must_use]
    pub const fn status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    /// The response status.
    #[must_use]
    pub const fn response_status(&self) -> u16 {
        self.status
    }

    /// The page's head.
    #[must_use]
    pub const fn head(&self) -> &Head {
        &self.head
    }
}

/// Where a page renders: the request (none for a static export or a
/// prerendered shell), the application's services, and where the
/// framework's assets are served.
#[derive(Clone)]
pub struct PageContext {
    /// The request, if the render answers one.
    pub request: Option<RequestInfo>,
    /// The application's services (HTTP, storage, …); the render adds its
    /// own extensions to them.
    pub services: Services,
    /// The URL path the runtime and client modules are served under
    /// (`/_rn/`).
    pub assets: String,
    /// The application's path prefix, for server calls (`""`).
    pub base: String,
    /// The clock the render's tasks measure time with.
    pub clock: Arc<dyn Clock>,
    /// The build's version, which the runtime sends with server calls.
    pub version: Option<String>,
    /// Which build the page is of: `<html data-rn-build>`, on every page. The
    /// runtime swaps in a page of its own build only, and has the browser
    /// load one of another. By default the runtime's hash
    /// ([`crate::runtime::hash`]); an export's covers every file its pages
    /// load, and a server's is its version, if it has one, or in a development
    /// run what `rustnative dev web` calls the build ([`Self::dev`]).
    pub build: String,
    /// The application's offline and install settings, when it has them:
    /// every page then links the manifest and registers the service worker.
    pub pwa: Option<Arc<crate::pwa::Pwa>>,
    /// Link the page's stylesheet as a file rather than inlining it: a
    /// static host serves one policy for every page, so it has no nonce to
    /// give an inline style (a static export).
    pub external_css: bool,
    /// The WebAssembly modules that are served, and each one's file below
    /// [`Self::assets`] ([`crate::wasm::module_file`]). A subtree of a module
    /// that is not in here loads `w/{name}.wasm`, which no host answers, and
    /// the error log says so.
    pub wasm: Arc<BTreeMap<String, String>>,
    /// Where images become responsive files; without it they are inlined.
    pub images: Option<Arc<crate::image::ImageStore>>,
    /// The site's fonts, subset: every page preloads them and carries their
    /// faces.
    pub fonts: Vec<Arc<crate::fonts::FontFace>>,
    /// A development server's page: the runtime listens for rebuilds
    /// (`/_rn/dev`) and reloads, also for one that came before it listened
    /// ([`Self::build`]), or shows the build's errors.
    pub dev: bool,
    /// What the reader's modifier keys are called
    /// ([`rustnative_core::keys::KEY_NAMES`]). [`KeyNames::Other`] until a
    /// server knows them ([`RequestInfo::key_names`]) and sends the page to
    /// nobody else; a page many readers share is never one reader's.
    pub key_names: KeyNames,
    /// What a prerendered shell's inline `<style>` and `<script>` carry
    /// where a request's nonce goes ([`Shell::html`]).
    shell: Option<String>,
}

impl std::fmt::Debug for PageContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageContext")
            .field("request", &self.request)
            .field("assets", &self.assets)
            .finish_non_exhaustive()
    }
}

impl PageContext {
    /// A context for `request`, with no services and the default asset path.
    #[must_use]
    pub fn new(request: Option<RequestInfo>) -> Self {
        Self {
            request,
            services: Services::default(),
            assets: "/_rn/".into(),
            base: String::new(),
            clock: Arc::new(SystemClock),
            version: None,
            build: crate::runtime::hash().to_owned(),
            pwa: None,
            external_css: false,
            wasm: Arc::default(),
            images: None,
            fonts: Vec::new(),
            dev: false,
            key_names: KeyNames::Other,
            shell: None,
        }
    }

    /// With the application's `services`.
    #[must_use]
    pub fn services(mut self, services: Services) -> Self {
        self.services = services;
        self
    }

    /// With the clock the render's tasks measure time with (a test's
    /// manual clock).
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    fn nonce(&self) -> &str {
        match &self.request {
            Some(request) => request.nonce.as_str(),
            None => self.shell.as_deref().unwrap_or_default(),
        }
    }
}

/// A rendered page.
#[derive(Debug, Clone)]
pub struct RenderedPage {
    /// The document.
    pub html: String,
    /// The response status.
    pub status: u16,
    /// The client modules its islands run, for the server to serve.
    pub modules: Vec<&'static ClientModule>,
    /// Whether any component read the request (a dynamic page).
    pub dynamic: bool,
    /// Whether it has a WebAssembly subtree (its policy then allows
    /// `'wasm-unsafe-eval'`).
    pub wasm: bool,
    /// With [`PageContext::external_css`], the stylesheet it links: its
    /// address and its text.
    pub stylesheet: Option<(String, String)>,
}

/// Wakes a request thread blocked on its render's tasks.
#[derive(Default)]
struct Signal {
    woken: Mutex<bool>,
    condvar: Condvar,
}

impl Signal {
    fn wake(&self) {
        *self.woken.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.condvar.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let woken = self.woken.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut woken, _) = self
            .condvar
            .wait_timeout_while(woken, timeout, |woken| !*woken)
            .unwrap_or_else(PoisonError::into_inner);
        *woken = false;
    }
}

/// One request's render: its tree, its executor, and what the render
/// registered.
struct Session {
    tree: ComponentTree,
    executor: HostExecutor,
    render: Arc<ServerRender>,
    signal: Arc<Signal>,
    clock: Arc<dyn Clock>,
    started: Duration,
    theme: Theme,
    csrf: String,
    strategy: Strategy,
    sheet: StyleSheet,
    /// The index of the render's first island: past those of the cached
    /// shell it fills, which numbered its own.
    first_island: usize,
}

/// The islands of the markup a response has sent, by index: each one's data
/// as it was in the render that wrote the markup, so the browser attaches
/// it to elements that show that state (`L7-F19`, L7.12).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Sent {
    islands: BTreeMap<usize, Value>,
    modules: Vec<&'static ClientModule>,
    wasm: bool,
}

impl Sent {
    /// Notes that `element` was sent, rendered with `realized`.
    fn note(&mut self, element: &Element, realized: &Realized) {
        if let Some(index) = element.get("data-rn-i").and_then(|index| index.parse().ok()) {
            if let Some((spec, module, wasm)) = realized.islands.get(&index) {
                self.islands.insert(index, spec.clone());
                self.wasm |= wasm;
                if let Some(module) = module.filter(|module| !self.modules.contains(module)) {
                    self.modules.push(module);
                }
            }
        }
        for child in &element.children {
            if let Child::Element(child) = child {
                self.note(child, realized);
            }
        }
    }

    fn specs(&self) -> Vec<Value> {
        self.islands.values().cloned().collect()
    }
}

/// One rendering of a tree: its elements, and its islands' data, each with
/// the client module it runs and whether it is a WebAssembly subtree.
struct Realized {
    element: Element,
    /// The files of its images, which their store keeps while these live.
    images: Vec<ImageFiles>,
    islands: BTreeMap<usize, (Value, Option<&'static ClientModule>, bool)>,
}

impl Session {
    fn start(page: &Page, cx: &PageContext) -> Self {
        let theme = page.theme.clone();
        let clock = Arc::clone(&cx.clock);
        let executor = HostExecutor::new(Arc::clone(&clock));
        let signal = Arc::new(Signal::default());
        // The render's own loop (`settle`) waits on the signal: a wake and a
        // resume both end that wait, and the loop reads its deadline before
        // pumping again.
        let wake = Arc::clone(&signal);
        let resume = Arc::clone(&signal);
        let scheduler = Scheduler::with_host(
            Arc::new(executor.clone()),
            rustnative_core::HostWake::new(
                move || wake.wake(),
                move || {
                    resume.wake();
                    rustnative_core::Resumed::Queued
                },
            ),
        );
        let render = Arc::new(ServerRender::new());
        // The table, not the server's system: a page is the same whichever
        // machine renders it.
        let mut services = (cx.services.clone())
            .or_locale_service(Arc::new(rustnative_core::i18n::CldrLocale::new()))
            .with_extension(Arc::clone(&render));
        if let Some(request) = &cx.request {
            services = services.with_extension(Arc::new(request.clone()));
        }
        let mut tree = (page.build)(services, theme.clone(), scheduler);
        // A component rendered for a page asks the Web backend's question:
        // what a browser realizes (`crate::answers`).
        tree.set_environment(&keys::CAPABILITIES, crate::answers::capabilities());
        // And in the page's language: set before the first render, so what
        // is sent first is in it.
        let lang = page.lang.as_deref().map(Locale::new);
        let locale = lang.unwrap_or_else(|| tree.environment(&keys::LOCALE));
        let direction = match page.rtl {
            Some(true) => LayoutDirection::Rtl,
            Some(false) => LayoutDirection::Ltr,
            None => locale.direction(),
        };
        tree.set_environment(&keys::LOCALE, locale);
        tree.set_environment(&keys::LAYOUT_DIRECTION, direction);
        // The reader's keys, never this machine's.
        tree.set_environment(&keys::KEY_NAMES, cx.key_names);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in the tree's `last_render_error` and the page serves what did render, as on every backend"
        )]
        let _ = tree.render();
        Self {
            tree,
            executor,
            render,
            signal,
            started: clock.now(),
            clock,
            theme,
            csrf: cx.request.as_ref().map(|request| request.csrf.clone()).unwrap_or_default(),
            strategy: page.strategy,
            sheet: StyleSheet::new(),
            first_island: 0,
        }
    }

    /// The document of a page declared with `head`: in the language and
    /// direction its tree renders in.
    fn document(&self, head: Head) -> Document {
        let lang = self.tree.environment(&keys::LOCALE).tag().to_owned();
        let rtl = self.tree.environment(&keys::LAYOUT_DIRECTION).is_rtl();
        Document { head, lang, rtl }
    }

    /// One pump. The render's loop is the host's whole queue: every pump
    /// of it is the continuation a resume asked for, and the signal holds
    /// at most one, so the resume is reported first (R2).
    fn pump(&mut self) {
        self.tree.scheduler().resume_fired();
        self.tree.pump_tasks();
    }

    /// Runs every task that is ready now, without waiting for one that is
    /// not: what the page's first look holds (M5). A pump stops on its own
    /// budget (L3-F22), so this pumps again while tasks are ready, at most
    /// 64 times, so a task that keeps waking itself cannot hold the request.
    fn pump_ready(&mut self) {
        for _ in 0..64 {
            self.pump();
            if !self.tree.has_ready_tasks() {
                break;
            }
        }
    }

    /// Runs the request's tasks until none is left or `budget` (from the
    /// start of the render) has passed; `true` if they all finished.
    fn settle(&mut self, budget: Duration) -> bool {
        let deadline = self.started.saturating_add(budget);
        loop {
            self.pump();
            // A pump runs passes within its own budget (L3-F22): the
            // deadline is checked before another, or a task that keeps
            // waking itself would hold the request past its budget.
            if self.executor.pending_task_count() == 0 && !self.tree.has_ready_tasks() {
                return true;
            }
            let now = self.clock.now();
            if now >= deadline {
                return false;
            }
            if self.tree.has_ready_tasks() {
                continue;
            }
            let until = self.executor.next_deadline().map_or(deadline, |timer| timer.min(deadline));
            self.signal.wait(until.saturating_sub(now).max(Duration::from_millis(1)));
        }
    }

    /// The tree as elements, with its islands' data.
    fn realize(&mut self, cx: &PageContext) -> Realized {
        let view = self.tree.unresolved_view();
        let islands = self.render.islands();
        let mut marks = Marks {
            csrf: self.csrf.clone(),
            notes: self.render.notes(&self.tree),
            images: cx.images.clone().map(|images| (images, cx.assets.clone())),
            client_only: self.strategy == Strategy::ClientOnly,
            ..Marks::default()
        };
        for (index, island) in (self.first_island..).zip(&islands) {
            marks.islands.insert(island.owner, index);
            if matches!(island.kind, IslandKind::Live { .. }) {
                marks.live.insert(island.owner);
            }
        }
        let placed = islands.iter().filter_map(|it| Some((it.owner, it.placed_by?)));
        let roots: HashMap<ComponentId, ComponentId> = placed
            .filter_map(|(owner, by)| Some((self.tree.child_above(by, owner)?, owner)))
            .collect();
        let names = self.tree.subtree_names(roots.keys().copied());
        marks.names = names.into_iter().map(|(root, names)| (roots[&root], names)).collect();
        if marks.notes.values().any(|note| matches!(note, Note::Form(_))) {
            view.visit(&mut |node, _, _| {
                let owner = node.id().owner().unwrap_or(ComponentId::ROOT);
                if let Entry::Vacant(path) = marks.paths.entry(owner) {
                    path.insert(self.tree.node_component_path(node.id()).unwrap_or_default());
                }
            });
        }
        let mut realizer = Realizer::with_marks(&mut self.sheet, "", &view, &marks);
        let element = realizer.root(&view);
        let flows: HashMap<usize, Value> = realizer.island_flows().into_iter().collect();
        let images = realizer.image_files();
        // A mistake of the application's, for whoever is writing it.
        if cx.dev || cfg!(debug_assertions) {
            for problem in realizer.field_problems().iter().chain(&self.render.take_refused()) {
                rustnative_core::log::error(&format!("rustnative-web: {problem}"));
            }
        }
        let mut written = BTreeMap::new();
        for (index, island) in (self.first_island..).zip(&islands) {
            let Some(flow) = flows.get(&index) else { continue };
            let mut runs = None;
            let mut spec = Map::new();
            spec.insert("i".into(), json!(index));
            spec.insert("s".into(), island.state.clone());
            spec.insert("flow".into(), flow.clone());
            match &island.kind {
                IslandKind::Client(module) => {
                    spec.insert("kind".into(), json!("client"));
                    spec.insert("name".into(), json!(module.name));
                    if island.persist {
                        spec.insert("persist".into(), json!(true));
                    }
                    spec.insert("m".into(), json!(module.url(&cx.assets)));
                    spec.insert("fns".into(), fns(module));
                    runs = Some(*module);
                }
                IslandKind::Wasm { module, component, env, worker } => {
                    spec.insert("kind".into(), json!("wasm"));
                    let file = cx.wasm.get(*module).cloned();
                    let file = file.unwrap_or_else(|| {
                        rustnative_core::log::error(&format!(
                            "rustnative-web: no WebAssembly module {module:?} is served, so its \
                             subtree does not start: give it to `ServerApp::wasm_module`, or to \
                             `Site::wasm_module` for an export"
                        ));
                        format!("w/{module}.wasm")
                    });
                    spec.insert("m".into(), json!(format!("{}{file}", cx.assets)));
                    spec.insert("component".into(), json!(component));
                    spec.insert("env".into(), json!(env));
                    if *worker {
                        spec.insert("worker".into(), json!(crate::runtime::worker_url(&cx.assets)));
                    }
                }
                IslandKind::Live { url, then, env } => {
                    spec.insert("kind".into(), json!("live"));
                    spec.insert("env".into(), json!(env));
                    spec.insert("url".into(), json!(format!("{}{url}", cx.base)));
                    if let Some(module) = then {
                        spec.insert("m".into(), json!(module.url(&cx.assets)));
                        spec.insert("fns".into(), fns(module));
                        runs = Some(*module);
                    }
                }
            }
            if self.strategy == Strategy::ClientOnly {
                spec.insert("fresh".into(), json!(true));
            }
            for token in runs.iter().flat_map(|module| module.tokens) {
                self.sheet.note_token(token);
            }
            let wasm = matches!(island.kind, IslandKind::Wasm { .. });
            written.insert(index, (Value::Object(spec), runs, wasm));
        }
        Realized { element, images, islands: written }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The response is written: every task the request started ends
        // here, finished or not.
        self.executor.shutdown();
    }
}

fn fns(module: &ClientModule) -> Value {
    Value::Object(
        module.server_fns.iter().map(|(name, path)| ((*name).to_owned(), json!(path))).collect(),
    )
}

/// A page's head and document attributes, kept while its tree renders.
struct Document {
    head: Head,
    lang: String,
    rtl: bool,
}

/// Notes which elements were scrolled before the runtime loaded. A browser
/// tells of a scroll only as it happens, and an element somebody scrolled and
/// brought back to its start afterwards looks like one that nobody touched.
/// The runtime goes on with the same map, says what it holds (`scrolled` and
/// `saw` in `rn.js`), and once it listens itself puts one that keeps nothing
/// in its place here.
#[doc(hidden)]
pub const NOTE_SCROLLING: &str = "rnScrolled=new Map;addEventListener(\"scroll\",({target:t})=>t!=document&&rnScrolled.set(t,getComputedStyle(t).overflowY==\"auto\"),{capture:!0,passive:!0})";

/// The SHA-256 of [`NOTE_SCROLLING`], for the policy of a page that has no
/// nonce (a static export's).
pub(crate) const NOTE_SCROLLING_HASH: &str = "ZlhaBjG/QBSWqEZonodXFT6xXgOhC/9VCM2kyC8Y66o=";

/// Whether a page that has sent `sent`, and shows `element`, has a virtual
/// list of an island. `open`: something is still to come, which may be one.
fn may_scroll(element: &Element, sent: &Sent, open: bool) -> bool {
    fn holds_list(element: &Element) -> bool {
        element.get("data-vlist").is_some()
            || element.children.iter().any(|child| match child {
                Child::Element(child) => holds_list(child),
                Child::Text(_) => false,
            })
    }
    open || (!sent.islands.is_empty() && holds_list(element))
}

/// The document up to and including `<body>`. `scrolls` as [`may_scroll`]
/// says.
fn document_start(
    document: &Document,
    cx: &PageContext,
    css: &str,
    preload: &[String],
    scrolls: bool,
) -> String {
    let nonce = cx.nonce();
    let mut out = String::from("<!doctype html><html lang=\"");
    escape_into(&mut out, &document.lang);
    out.push('"');
    if document.rtl {
        out.push_str(" dir=\"rtl\"");
    }
    out.push_str(" data-rn-build=\"");
    escape_into(&mut out, &cx.build);
    out.push_str("\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    out.push_str(&document.head.render(nonce));
    if let Some(pwa) = &cx.pwa {
        out.push_str(&pwa.head(&cx.base));
    }
    for face in &cx.fonts {
        out.push_str("<link rel=\"preload\" as=\"font\" type=\"font/ttf\" crossorigin href=\"");
        escape_into(&mut out, crate::html::address(&under(cx, &face.url)));
        out.push_str("\">");
    }
    for url in preload {
        out.push_str("<link rel=\"modulepreload\" href=\"");
        escape_into(&mut out, crate::html::address(url));
        out.push_str("\">");
    }
    // Before the style sheet, for which a browser would keep it waiting.
    if scrolls {
        script(&mut out, nonce, NOTE_SCROLLING);
    }
    if cx.external_css {
        out.push_str("<link rel=\"stylesheet\" href=\"");
        escape_into(&mut out, crate::html::address(&stylesheet_url(cx, css)));
        out.push_str("\">");
    } else {
        style(&mut out, nonce, css);
    }
    out.push_str("</head><body>");
    out
}

/// The framework asset `url` (`/_rn/…`) where this application serves it:
/// below its prefix.
fn under(cx: &PageContext, url: &str) -> String {
    url.strip_prefix("/_rn/").map_or_else(|| url.to_owned(), |rest| format!("{}{rest}", cx.assets))
}

/// `css` with the site's font faces first.
fn with_fonts(cx: &PageContext, css: String) -> String {
    if cx.fonts.is_empty() {
        return css;
    }
    let mut out: String =
        cx.fonts.iter().map(|face| face.css.replace(&face.url, &under(cx, &face.url))).collect();
    out.push_str(&css);
    out
}

/// Where a page's stylesheet is, as a file: its contents' hash names it.
fn stylesheet_url(cx: &PageContext, css: &str) -> String {
    format!("{}c/{}.css", cx.assets, crate::hash::class_name("", css))
}

fn style(out: &mut String, nonce: &str, css: &str) {
    // `data-rn`: the framework's own, which client navigation replaces.
    out.push_str("<style data-rn nonce=\"");
    escape_into(out, nonce);
    out.push_str("\">");
    // `</style` inside the text would end the element; rules never hold it,
    // but a token's value is application text.
    out.push_str(&css.replace("</", "<\\/"));
    out.push_str("</style>");
}

/// The page data and the runtime script, when there are islands; then the
/// end of the document.
fn document_end(out: &mut String, cx: &PageContext, specs: &[Value]) {
    // An offline-capable application registers its service worker from
    // every page, so it ships the runtime even where nothing is interactive.
    if !specs.is_empty() || cx.pwa.is_some() {
        let data = json!({
            "config": {
                "base": cx.base,
                "assets": cx.assets,
                "version": cx.version,
                "owner": cx.request.as_ref().map(|request| request.owner.peek().as_str()),
                "sw": cx.pwa.as_ref().map(|_| format!("{}{}", cx.base, crate::pwa::SERVICE_WORKER)),
                "dev": cx.dev,
            },
            "islands": specs,
        });
        out.push_str("<script type=\"application/json\" id=\"rn-data\">");
        out.push_str(&json_for_script(&data));
        out.push_str("</script>");
        let mut runs = |how: &str, url: &str| {
            out.push_str("<script type=\"module\"");
            out.push_str(how);
            out.push_str(" src=\"");
            escape_into(out, url);
            out.push_str("\" nonce=\"");
            escape_into(out, cx.nonce());
            out.push_str("\"></script>");
        };
        // Beside the runtime, not after it, for the runtime to find when it
        // begins them. `async`: one that does not come keeps nothing else of
        // the page waiting.
        if specs.iter().any(|spec| spec["kind"] == "live") {
            runs(" async", &crate::runtime::runtime_live_url(&cx.assets));
        }
        runs("", &crate::runtime::runtime_url(&cx.assets));
    }
    out.push_str("</body></html>");
}

/// Renders `page` whole: the document once the render has settled (or its
/// budget has run out).
#[must_use]
pub fn render(page: Page, cx: &PageContext) -> RenderedPage {
    let mut session = Session::start(&page, cx);
    let Page { head, budget, status, .. } = page;
    session.settle(budget);
    let document = session.document(head);
    let realized = session.realize(cx);
    let mut sent = Sent::default();
    sent.note(&realized.element, &realized);
    let css = with_fonts(cx, session.sheet.css(&session.theme));
    let mut preload: Vec<String> =
        sent.modules.iter().map(|module| module.url(&cx.assets)).collect();
    if sent.wasm {
        preload.push(crate::runtime::runtime_wasm_url(&cx.assets));
    }
    let scrolls = may_scroll(&realized.element, &sent, false);
    let mut html = document_start(&document, cx, &css, &preload, scrolls);
    render_into(&mut html, &realized.element);
    document_end(&mut html, cx, &sent.specs());
    let stylesheet = cx.external_css.then(|| (stylesheet_url(cx, &css), css));
    let dynamic = session.render.is_dynamic();
    RenderedPage { html, status, modules: sent.modules, dynamic, wasm: sent.wasm, stylesheet }
}

/// A page's static shell (`C06-1`): the document up to its first hole
/// filling, rendered once with no request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shell {
    /// The document's start and the body with each boundary's fallback, cut
    /// where a nonce goes.
    parts: Vec<String>,
    /// The element ids of the boundaries left for each request to fill.
    pub holes: Vec<String>,
    /// The same boundaries, with where each is.
    open: Vec<Waiting>,
    /// The classes the shell's stylesheet already has.
    classes: BTreeSet<String>,
    /// The islands in it, with the state its markup shows.
    sent: Sent,
    /// The files of the images it names: they are there as long as it is.
    images: Vec<ImageFiles>,
}

impl Shell {
    /// The shell for a response whose policy has `nonce`. The cached shell
    /// itself carries none, so one visitor's never reaches another; and the
    /// nonce goes only where the shell's own elements have one, whatever
    /// the page's text says (`L7-F17`).
    #[must_use]
    pub fn html(&self, nonce: &str) -> String {
        let mut escaped = String::new();
        escape_into(&mut escaped, nonce);
        self.parts.join(&escaped)
    }

    /// The files of the images it names, which it keeps while it lives.
    #[must_use]
    pub fn images(&self) -> &[ImageFiles] {
        &self.images
    }
}

/// The script a streamed document defines once: fills a boundary from its
/// `<template>`.
const FILL: &str = "function rnFill(i){var t=document.getElementById(\"rn-f-\"+i),e=document.getElementById(i);if(t&&e)e.replaceWith(t.content);if(t)t.remove()}";

fn script(out: &mut String, nonce: &str, text: &str) {
    out.push_str("<script nonce=\"");
    escape_into(out, nonce);
    out.push_str("\">");
    out.push_str(text);
    out.push_str("</script>");
}

/// The element with id `id` in `element`'s subtree.
fn find<'a>(element: &'a Element, id: &str) -> Option<&'a Element> {
    if element.get("id") == Some(id) {
        return Some(element);
    }
    element.children.iter().find_map(|child| match child {
        Child::Element(child) => find(child, id),
        Child::Text(_) => None,
    })
}

/// A boundary whose fallback the browser shows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Waiting {
    /// Its element's id.
    id: String,
    /// The ids of the elements around it, the outermost first.
    around: Vec<String>,
}

/// Adds to `open` the boundaries of `unresolved` that are in `element`, which
/// is sent inside the elements `around`.
fn note_waiting(
    element: &Element,
    unresolved: &[String],
    around: &mut Vec<String>,
    open: &mut Vec<Waiting>,
) {
    let id = element.get("id").map(str::to_owned);
    if let Some(id) = &id {
        if unresolved.contains(id) {
            open.push(Waiting { id: id.clone(), around: around.clone() });
        }
        around.push(id.clone());
    }
    for child in &element.children {
        if let Child::Element(child) = child {
            note_waiting(child, unresolved, around, open);
        }
    }
    if id.is_some() {
        around.pop();
    }
}

/// An element to send in place of the one the browser has as `at`.
struct Fill<'a> {
    at: String,
    /// The ids of the elements around `at`, the outermost first.
    around: Vec<String>,
    with: &'a Element,
}

/// What to send for those of `open` that `unresolved` has no more, where the
/// page is `root` now: the boundary with its content. Where the page has no
/// such element any more (a component around it failed, or shows something
/// else), the nearest one around it that is still there, and if none is, the
/// page.
fn fills<'a>(open: &[Waiting], unresolved: &[String], root: &'a Element) -> Vec<Fill<'a>> {
    let mut fills: Vec<Fill<'a>> = Vec::new();
    for Waiting { id, around } in open.iter().filter(|it| !unresolved.contains(&it.id)) {
        let mut around = around.clone();
        let mut at = id.clone();
        let with = loop {
            if let Some(element) = find(root, &at) {
                break element;
            }
            match around.pop() {
                Some(outer) => at = outer,
                None => break root,
            }
        };
        fills.push(Fill { at, around, with });
    }
    // Each once, and none that another one brings.
    let places: HashSet<String> = fills.iter().map(|fill| fill.at.clone()).collect();
    let mut seen = HashSet::new();
    fills.retain(|fill| {
        !fill.around.iter().any(|outer| places.contains(outer)) && seen.insert(fill.at.clone())
    });
    fills
}

/// Renders `page`'s shell with no request, for a partially prerendered
/// route's cache.
#[must_use]
pub fn prerender_shell(page: &Page, cx: &PageContext) -> Shell {
    let mut cx = PageContext { request: None, shell: None, ..cx.clone() };
    let mut session = Session::start(page, &cx);
    // The shell is what renders without waiting: whatever a component
    // loads is a hole.
    session.pump_ready();
    let document = session.document(page.head.clone());
    let realized = session.realize(&cx);
    let mut sent = Sent::default();
    sent.note(&realized.element, &realized);
    let css = with_fonts(&cx, session.sheet.css(&session.theme));
    let mut body = String::new();
    render_into(&mut body, &realized.element);
    let mut open = Vec::new();
    note_waiting(&realized.element, &session.open_boundaries(), &mut Vec::new(), &mut open);
    let holes: Vec<String> = open.iter().map(|it| it.id.clone()).collect();
    let scrolls = may_scroll(&realized.element, &sent, !open.is_empty());
    // Cut at a marker the page itself does not contain.
    let without = document_start(&document, &cx, &css, &[], scrolls);
    #[expect(clippy::maybe_infinite_iter, reason = "a page has room for only so many of them")]
    let marker = (0_u64..)
        .map(|n| format!("rn-nonce-{n}"))
        .find(|marker| !without.contains(marker) && !body.contains(marker));
    cx.shell.clone_from(&marker);
    let html = document_start(&document, &cx, &css, &[], scrolls) + &body;
    let parts = html.split(cx.nonce()).map(str::to_owned).collect();
    let classes = session.sheet.classes().map(str::to_owned).collect();
    Shell { parts, holes, open, classes, sent, images: realized.images }
}

/// Renders `page` streamed: `emit` receives the shell at once, then each
/// boundary as its data arrives, then the document's end. With `shell`, a
/// partially prerendered route's cached shell is sent instead of rendering
/// one, and the request's render fills its holes. `emit` returns whether
/// the reader is still there: once it says no, rendering stops (migration,
/// 2026-11: `emit` returned nothing). When it is first called, the request
/// says whether the page may be one person's ([`RequestInfo::is_personal`]):
/// with a boundary still open it may.
pub fn render_streamed(
    page: Page,
    cx: &PageContext,
    shell: Option<&Shell>,
    emit: &mut dyn FnMut(String) -> bool,
) -> RenderedPage {
    let nonce = cx.nonce().to_owned();
    let mut session = Session::start(&page, cx);
    let Page { head, budget, status, .. } = page;
    session.pump_ready();
    // What the browser has of each island: outside the boundaries nothing
    // changes once sent, so an island there keeps the state it was sent
    // with, and one in a boundary has the state its boundary brought.
    let mut islands = shell.map(|shell| shell.sent.clone()).unwrap_or_default();
    session.first_island = islands.islands.keys().next_back().map_or(0, |last| last + 1);

    // The shell: sent before anything is awaited.
    let (mut first, mut sent, mut open): (String, BTreeSet<String>, Vec<Waiting>);
    if let Some(shell) = shell {
        first = shell.html(&nonce);
        // Its browser asks for its images next, and the shell may be
        // dropped by then (`L7-F13`).
        if let Some(images) = &cx.images {
            images.mark_used(&shell.images);
        }
        sent = shell.classes.clone();
        open = shell.open.clone();
    } else {
        let realized = session.realize(cx);
        islands.note(&realized.element, &realized);
        let css = with_fonts(cx, session.sheet.css(&session.theme));
        open = Vec::new();
        note_waiting(&realized.element, &session.open_boundaries(), &mut Vec::new(), &mut open);
        let scrolls = may_scroll(&realized.element, &islands, !open.is_empty());
        first = document_start(&session.document(head), cx, &css, &[], scrolls);
        render_into(&mut first, &realized.element);
        sent = session.sheet.classes().map(str::to_owned).collect();
    }
    if !open.is_empty() {
        script(&mut first, &nonce, FILL);
    }
    let gone = |status| RenderedPage {
        html: String::new(),
        status,
        modules: Vec::new(),
        dynamic: false,
        wasm: false,
        stylesheet: None,
    };
    if let (Some(request), false) = (&cx.request, open.is_empty()) {
        request.note_more_to_come();
    }
    if !emit(first) {
        return gone(status);
    }

    // Each boundary, once the page shows no fallback there any more; with a
    // cached shell some are so already.
    let mut last = false;
    loop {
        let unresolved = session.open_boundaries();
        if open.iter().any(|it| !unresolved.contains(&it.id)) {
            let realized = session.realize(cx);
            let fills = fills(&open, &unresolved, &realized.element);
            let mut chunk = String::new();
            let new_rules: Vec<(String, String)> = session
                .sheet
                .entries()
                .into_iter()
                .filter(|(class, _)| !sent.contains(class))
                .collect();
            if !new_rules.is_empty() {
                let mut css = session.sheet.token_css(&session.theme);
                for (class, rule) in new_rules {
                    css.push_str(&rule);
                    sent.insert(class);
                }
                style(&mut chunk, &nonce, &css);
            }
            for Fill { at, mut around, with } in fills {
                islands.note(with, &realized);
                chunk.push_str("<template id=\"rn-f-");
                escape_into(&mut chunk, &at);
                chunk.push_str("\">");
                render_into(&mut chunk, with);
                chunk.push_str("</template><script nonce=\"");
                escape_into(&mut chunk, &nonce);
                chunk.push_str("\">rnFill(");
                chunk.push_str(&json_for_script(&Value::String(at.clone())));
                chunk.push_str(")</script>");
                // What it brought may wait for something itself.
                open.retain(|it| it.id != at && !it.around.contains(&at));
                note_waiting(with, &unresolved, &mut around, &mut open);
            }
            if !emit(chunk) {
                return gone(status);
            }
        }
        if last || open.is_empty() {
            break;
        }
        // Idle with boundaries still open (nothing left that could fill
        // them), or out of budget: what is open then stays its fallback.
        last = session.settle_step(budget) != Some(false);
    }

    let mut end = String::new();
    document_end(&mut end, cx, &islands.specs());
    emit(end);
    RenderedPage {
        html: String::new(),
        status,
        modules: islands.modules,
        dynamic: session.render.is_dynamic(),
        wasm: islands.wasm,
        stylesheet: None,
    }
}

impl Session {
    /// The element ids of the boundaries that still show their fallback, in
    /// the order first rendered.
    fn open_boundaries(&self) -> Vec<String> {
        let boundaries = self.render.boundaries(&self.tree).into_iter();
        boundaries.filter(|(_, resolved)| !resolved).map(|(id, _)| wire::key_of(id)).collect()
    }

    /// Waits for the next change, up to `budget` from the start: `None`
    /// when the budget ran out, `Some(true)` when no task is left.
    fn settle_step(&mut self, budget: Duration) -> Option<bool> {
        let deadline = self.started.saturating_add(budget);
        loop {
            let before = self.open_boundaries();
            self.pump();
            let idle = self.executor.pending_task_count() == 0 && !self.tree.has_ready_tasks();
            if idle {
                return Some(true);
            }
            // Checked before another pump, as in `Self::settle`, and before a
            // change is told: a page may open a boundary with each it fills.
            let now = self.clock.now();
            if now >= deadline {
                return None;
            }
            if self.open_boundaries() != before {
                return Some(false);
            }
            if self.tree.has_ready_tasks() {
                continue;
            }
            let until = self.executor.next_deadline().map_or(deadline, |timer| timer.min(deadline));
            self.signal.wait(until.saturating_sub(now).max(Duration::from_millis(1)));
        }
    }
}

/// What a page is made of, for development (`/_rn/explain`): which
/// boundaries its shell leaves open, and which components read the request.
#[must_use]
pub fn explain(page: &Page, cx: &PageContext) -> Value {
    let cx = PageContext { request: None, ..cx.clone() };
    let (strategy, partial) = (page.strategy, page.partial);
    let mut session = Session::start(page, &cx);
    session.pump_ready();
    let boundaries = session.render.boundaries(&session.tree).into_iter();
    let boundaries: Vec<Value> = boundaries
        .map(|(id, resolved)| json!({ "boundary": wire::key_of(id), "static": resolved }))
        .collect();
    json!({
        "strategy": format!("{strategy:?}"),
        "partial": partial,
        "boundaries": boundaries,
        "dynamic_components": session.render.dynamic_count(),
    })
}

//! Pages on the server (Web milestone H): a handler returns a
//! [`rustnative_web::Page`], and the application renders it for the
//! request — on a thread of its own, with the request's content security
//! nonce and request-forgery token — whole or streamed, and serves the
//! runtime and the client modules its islands need.
//!
//! ```
//! use rustnative_core::{Component, Event, Node};
//! use rustnative_server::{ServerApp, get};
//! use rustnative_web::{Head, Page};
//!
//! struct Home;
//! impl Component for Home {
//!     type Props = ();
//!     type Message = ();
//!     fn new(_: ()) -> Self { Self }
//!     fn props(&self) -> &() { &() }
//!     fn set_props(&mut self, _: ()) {}
//!     fn view(&self) -> Node { Node::label("hello", "Hello") }
//!     fn update(&mut self, _: Event) {}
//! }
//!
//! async fn home() -> Page {
//!     Page::new::<Home>(Head::new("Home", "The home page."), ())
//! }
//!
//! let app = ServerApp::new().route("/", get(home).public());
//! ```
//!
//! The framework's own paths are under `/_rn/`: the runtime
//! (`/_rn/rn.<hash>.js`) and each client module (`/_rn/m/<name>.<hash>.js`),
//! both cached forever (their names change when their contents do). In
//! development ([`crate::ServerApp::explain_pages`]), a page's address with
//! `?_rn_explain` answers what the page is made of instead of the page.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method, StatusCode, header};
use rustnative_core::Services;
use rustnative_core::panic::catch;
use rustnative_web::image::bytes_held;
use rustnative_web::page::{self, PageContext, Shell, Strategy};
use rustnative_web::{ClientModule, Page, RequestInfo};

use crate::request::RequestContext;
use crate::response::{IntoResponse, OF_ONE_BODY, Response};

/// A page waiting in its response for the application to render it with
/// the request. What the handler sets on the response meanwhile, its status and
/// its headers, is the page's.
#[derive(Clone)]
pub(crate) struct PendingPage(Arc<Mutex<Option<Page>>>);

impl IntoResponse for Page {
    fn into_response(self) -> Response {
        let mut response = Response::new(Bytes::new());
        let status = self.response_status();
        if let Ok(status) = StatusCode::from_u16(status) {
            *response.status_mut() = status;
        } else if rustnative_core::dev::is_dev() {
            rustnative_core::log::error(&format!(
                "rustnative-server: a page's status is {status}, which is none: it is sent as 200"
            ));
        }
        response.extensions_mut().insert(PendingPage(Arc::new(Mutex::new(Some(self)))));
        response
    }
}

/// What a kept shell is found by: the build it names the assets of, the
/// method (a route's `GET` and `POST` answer different pages), and the
/// response cache's key for the request.
type ShellKey = (String, Method, String);

/// The application's web assets: the client modules its pages have used,
/// the shells of partially prerendered routes, and the services pages
/// render with.
#[derive(Default)]
pub(crate) struct WebAssets {
    modules: Mutex<HashMap<String, &'static ClientModule>>,
    wasm: Mutex<WasmModules>,
    images: Mutex<Arc<rustnative_web::image::ImageStore>>,
    fonts: Mutex<Vec<Arc<rustnative_web::fonts::FontFace>>>,
    shells: Mutex<HashMap<ShellKey, Arc<Shell>>>,
    pub(crate) services: Mutex<Services>,
    pub(crate) version: Mutex<Option<String>>,
    pub(crate) pwa: Mutex<Option<Arc<rustnative_web::pwa::Pwa>>>,
    /// The icons the framework drew for it, by their addresses.
    icons: Mutex<HashMap<String, Bytes>>,
    pub(crate) explain: std::sync::atomic::AtomicBool,
    pub(crate) development: std::sync::atomic::AtomicBool,
}

/// The WebAssembly modules the application serves.
#[derive(Default)]
struct WasmModules {
    /// The file of each, by its name: what the pages load.
    names: Arc<BTreeMap<String, String>>,
    files: HashMap<String, Bytes>,
}

/// The build an application with `version` is: that, or the runtime's own.
fn build(version: Option<String>) -> String {
    version.unwrap_or_else(|| rustnative_web::runtime::hash().to_owned())
}

impl WebAssets {
    fn images(&self) -> Arc<rustnative_web::image::ImageStore> {
        Arc::clone(&self.images.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Where a live session's images go for a browser that connects to the
    /// application mounted at `prefix`: where its pages' do. `invite` hears
    /// of the requests that come of it.
    #[cfg(feature = "serve")]
    pub(crate) fn live_images(
        &self,
        prefix: &str,
        invite: impl Fn(&str) + Send + Sync + 'static,
    ) -> rustnative_web::live::LiveImages {
        let assets = format!("{prefix}/_rn/");
        rustnative_web::live::LiveImages::new(self.images(), assets, Arc::new(invite))
    }

    /// The name of the image at `path`, if the store has it, and whether it
    /// is a live session's.
    pub(crate) fn image<'a>(&self, path: &'a str) -> Option<(&'a str, bool)> {
        self.images().find(path.strip_prefix("/_rn/")?)
    }

    /// Names live sessions' images by `secret`.
    pub(crate) fn name_live_images_by(&self, secret: &crate::config::Secret<[u8; 32]>) {
        self.images().name_live_images_by(*secret.expose());
    }

    fn remember(&self, modules: &[&'static ClientModule]) {
        let mut known = self.modules.lock().unwrap_or_else(PoisonError::into_inner);
        for module in modules {
            known.insert(format!("{}.{}.js", module.name, module.hash()), module);
        }
    }

    /// The build's version: the application's, or the runtime's own.
    fn version(&self) -> String {
        build(self.version.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }

    /// Whether its pages are those of a development run, and reload with it.
    fn develops(&self) -> bool {
        self.development.load(std::sync::atomic::Ordering::Relaxed)
            && rustnative_core::dev::is_dev()
    }

    /// Whether a development run says that `page`, a handler's answer, is not
    /// kept: only a page is, and only by an offline application.
    pub(crate) fn says_what_is_not_kept(&self, page: &Response) -> bool {
        self.develops()
            && self.pwa.lock().unwrap_or_else(PoisonError::into_inner).is_some()
            && page.extensions().get::<PendingPage>().is_some()
    }

    /// The offline application's own addresses: the manifest, the service
    /// worker, the offline page, and the framework's icons.
    fn pwa_asset(&self, path: &str, prefix: &str) -> Option<Response> {
        use rustnative_web::pwa;
        let config = self.pwa.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
        let (body, kind, cache): (Bytes, &'static str, &'static str) = match path {
            "/manifest.webmanifest" => (
                Bytes::from(config.manifest(prefix).to_string()),
                "application/manifest+json",
                "no-cache",
            ),
            pwa::SERVICE_WORKER => {
                // Only what the build fixes: the worker's bytes are the same
                // in every process until the build changes (`L7-F23`). Client
                // modules are cached as pages load them.
                let assets = [
                    rustnative_web::runtime::runtime_url("/_rn/"),
                    rustnative_web::runtime::runtime_live_url("/_rn/"),
                    rustnative_web::runtime::runtime_wasm_url("/_rn/"),
                    rustnative_web::runtime::runtime_inspect_url("/_rn/"),
                    rustnative_web::runtime::worker_url("/_rn/"),
                ];
                (
                    Bytes::from(config.service_worker(&self.version(), &assets)),
                    "text/javascript; charset=utf-8",
                    "no-cache",
                )
            }
            pwa::OFFLINE => {
                (Bytes::from(config.offline_page()), "text/html; charset=utf-8", "no-cache")
            }
            icon if icon.starts_with("/_rn/icon-") => {
                let icons = self.icons.lock().unwrap_or_else(PoisonError::into_inner);
                (icons.get(icon)?.clone(), "image/png", "public, max-age=31536000, immutable")
            }
            _ => return None,
        };
        let mut response = Response::new(body);
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        if path == pwa::SERVICE_WORKER {
            // Served below `/_rn/`, it controls the application's addresses
            // — only those, when it is mounted below a prefix (`L7-F9`).
            if let Ok(scope) = HeaderValue::from_str(&format!("{prefix}/")) {
                headers.insert("service-worker-allowed", scope);
            }
        }
        Some(response)
    }

    /// A framework asset at `path` (below `/_rn/`), if there is one, for
    /// the application mounted at `prefix`.
    pub(crate) fn asset(&self, path: &str, prefix: &str) -> Option<Response> {
        if let Some(response) = self.pwa_asset(path, prefix) {
            return Some(response);
        }
        let rest = path.strip_prefix("/_rn/")?;
        if rest.starts_with("f/") {
            let fonts = self.fonts.lock().unwrap_or_else(PoisonError::into_inner);
            let face = fonts.iter().find(|face| face.url == path)?;
            let mut response = Response::new(Bytes::from(face.bytes.clone()));
            let headers = response.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("font/ttf"));
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            return Some(response);
        }
        if rest.starts_with("img/") {
            // Asked first: it may be dropped, or stored, in between.
            let (_, live) = self.image(path)?;
            let mut response = Response::new(Bytes::from(self.images().get(rest)?));
            let headers = response.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
            // Named by their contents. What a session showed is in no cache
            // but the browser's own: a shared one would have it long after
            // the session.
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(if live {
                    "private, max-age=31536000, immutable"
                } else {
                    "public, max-age=31536000, immutable"
                }),
            );
            return Some(response);
        }
        if rest.starts_with("w/") {
            let wasm = self.wasm.lock().unwrap_or_else(PoisonError::into_inner);
            let bytes = wasm.files.get(rest)?.clone();
            let mut response = Response::new(bytes);
            let headers = response.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/wasm"));
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            return Some(response);
        }
        if rest == "rebuild.js" && self.develops() {
            let mut response =
                Response::new(Bytes::from_static(rustnative_web::runtime::REBUILD_JS.as_bytes()));
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/javascript; charset=utf-8"),
            );
            // Its name does not change with its contents.
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            return Some(response);
        }
        if rest == rustnative_web::answers::INSPECTION_TABLE {
            // What the browser runtime's inspection answers from (`rn.inspect`).
            let mut response =
                Response::new(Bytes::from(rustnative_web::answers::inspection_table().to_string()));
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            return Some(response);
        }
        let body = if rest == rustnative_web::runtime::runtime_url("").as_str() {
            Bytes::from_static(rustnative_web::runtime::RUNTIME_JS.as_bytes())
        } else if rest == rustnative_web::runtime::runtime_live_url("").as_str() {
            Bytes::from_static(rustnative_web::runtime::RUNTIME_LIVE_JS.as_bytes())
        } else if rest == rustnative_web::runtime::runtime_wasm_url("").as_str() {
            Bytes::from_static(rustnative_web::runtime::RUNTIME_WASM_JS.as_bytes())
        } else if rest == rustnative_web::runtime::runtime_inspect_url("").as_str() {
            Bytes::from_static(rustnative_web::runtime::RUNTIME_INSPECT_JS.as_bytes())
        } else if rest == rustnative_web::runtime::worker_url("").as_str() {
            Bytes::from(rustnative_web::runtime::worker_js())
        } else {
            let name = rest.strip_prefix("m/")?;
            let development = self.development.load(std::sync::atomic::Ordering::Relaxed);
            let modules = self.modules.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(module) =
                name.strip_suffix(".map").and_then(|name| modules.get(name)).filter(|_| development)
            {
                let mut response = Response::new(Bytes::from(module.source_map()));
                response
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
                return Some(response);
            }
            let module = modules.get(name)?;
            if development {
                Bytes::from(format!(
                    "{}
//# sourceMappingURL={name}.map
",
                    module.js
                ))
            } else {
                Bytes::from_static(module.js.as_bytes())
            }
        };
        let mut response = Response::new(body);
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/javascript; charset=utf-8"),
        );
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
        Some(response)
    }
}

impl crate::ServerApp {
    /// The services pages render with (HTTP, storage, the data layer); the
    /// render adds the request and its island registry to them.
    #[must_use]
    pub fn page_services(self, services: Services) -> Self {
        *self.web.services.lock().unwrap_or_else(PoisonError::into_inner) = services;
        self
    }

    /// Serves the WebAssembly module `name` (built for
    /// `wasm32-unknown-unknown` with `rustnative_web::wasm_subtree!`) for the
    /// pages whose subtrees run it, at `/_rn/w/{name}.{hash}.wasm`
    /// ([`rustnative_web::wasm::module_file`]).
    #[must_use]
    pub fn wasm_module(self, name: &str, bytes: impl Into<Bytes>) -> Self {
        let bytes = bytes.into();
        let file = rustnative_web::wasm::module_file(name, &bytes);
        let mut wasm = self.web.wasm.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(before) = Arc::make_mut(&mut wasm.names).insert(name.to_owned(), file.clone()) {
            wasm.files.remove(&before);
        }
        wasm.files.insert(file, bytes);
        drop(wasm);
        self
    }

    /// Uses `font` on every page, subset to printable ASCII and the
    /// characters of `text` (the application's other text: a language's
    /// letters, its catalogue's strings), preloaded, with a metric-adjusted
    /// fallback.
    ///
    /// # Errors
    ///
    /// The font could not be subset.
    pub fn font(
        self,
        font: &rustnative_web::fonts::Font,
        text: &str,
    ) -> Result<Self, rustnative_web::fonts::FontError> {
        let ascii: String = (' '..='~').collect();
        let face = font.face(&format!("{ascii}{text}"), "/_rn/")?;
        self.web.fonts.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::new(face));
        Ok(self)
    }

    /// Serves `T`'s client module from the start, rather than once a page
    /// that uses it has rendered. An instance that lives for one request —
    /// an edge module, a function scaled out — never rendered the page that
    /// asks for the module, so a serverless application declares each
    /// client component its pages use.
    #[must_use]
    pub fn client<T: rustnative_web::ClientLogic>(self) -> Self {
        self.web.remember(&[T::MODULE]);
        self
    }

    /// Makes the application installable and able to work offline
    /// (`rustnative_web::pwa`): every page links the manifest and registers
    /// the service worker.
    #[must_use]
    pub fn pwa(self, mut pwa: rustnative_web::pwa::Pwa) -> Self {
        // Drawn once: the manifest names them, and a request finds them.
        let mut icons = HashMap::new();
        if pwa.icons.is_empty() {
            for (icon, png) in pwa.drawn_icons() {
                icons.insert(icon.src.clone(), Bytes::from(png));
                pwa.icons.push(icon);
            }
        }
        *self.web.icons.lock().unwrap_or_else(PoisonError::into_inner) = icons;
        *self.web.pwa.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(pwa));
        self
    }

    /// Keeps at most `bytes` of the image files its pages show (default
    /// [`STORE_BYTES`](rustnative_web::image::STORE_BYTES)); past it the ones
    /// used longest ago are dropped until a page shows them again. A browser
    /// asks for a page's images after it has the page, so give it a multiple
    /// of what the pages open at one time show. Live subtrees have at most
    /// half of it, and a frame carries the image that finds no room there. The
    /// shells of partially prerendered pages are kept only while their images
    /// fit in it together; one whose own images do not is rendered for every
    /// request.
    #[must_use]
    pub fn image_bytes(self, bytes: usize) -> Self {
        *self.web.images.lock().unwrap_or_else(PoisonError::into_inner) =
            Arc::new(rustnative_web::image::ImageStore::with_limit(bytes));
        self
    }

    /// The build's version, which the browser runtime sends with each
    /// server call (`x-rn-fn-version`): a call from a page of another build
    /// is answered `409` with this version, and the runtime reloads the
    /// page rather than speak an old wire format.
    ///
    /// It is also the build every page says it is of (`PageContext::build`):
    /// following a link to a page of another build loads that page whole.
    /// Without a version a page says its runtime's hash only, and the browser
    /// finds another build by a client module both pages use that changed;
    /// one that differs in anything else is not told apart. Give a version.
    #[must_use]
    pub fn version(self, version: impl Into<String>) -> Self {
        *self.web.version.lock().unwrap_or_else(PoisonError::into_inner) = Some(version.into());
        self
    }

    /// Development mode: client modules link their source maps (served
    /// beside them), so the browser shows client logic as the Rust it was
    /// written in. Off in production, where the maps would only cost bytes.
    #[must_use]
    pub fn development(self) -> Self {
        self.web.development.store(true, std::sync::atomic::Ordering::Relaxed);
        self
    }

    /// Answers a page's address with `?_rn_explain` (for development) with
    /// what the page is made of — which of its boundaries are static, and
    /// how many of its components read the request — as JSON.
    #[must_use]
    pub fn explain_pages(self) -> Self {
        self.web.explain.store(true, std::sync::atomic::Ordering::Relaxed);
        self
    }
}

/// The request as a page render sees it.
pub(crate) fn request_info(
    context: &RequestContext,
    nonce: &str,
    csrf: &str,
    owner: &str,
) -> RequestInfo {
    // The headers a page may read: never the cookie or authorization.
    let headers: Vec<_> = context
        .headers
        .iter()
        .filter(|(name, _)| {
            !matches!(name.as_str(), "cookie" | "authorization" | "proxy-authorization")
        })
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect();
    let params = context
        .param_order
        .iter()
        .filter_map(|name| Some((name.clone(), context.params.get(name)?.to_owned())))
        .collect();
    RequestInfo {
        path: context.path.clone(),
        query: context.query.clone(),
        headers: headers.into(),
        params,
        csrf: csrf.to_owned(),
        nonce: nonce.to_owned(),
        limits: context.value::<rustnative_web::HostLimits>().cloned().unwrap_or_default(),
        owner: owner.to_owned().into(),
    }
}

/// How many prerendered shells the application keeps; past that they are
/// all dropped and rendered again as requested.
const SHELLS: usize = 256;

/// Renders the page `response` carries, if it carries one, in its place: the
/// status, the headers and the extensions the handler set on it stay, but for
/// what a page says itself ([`own_headers`]). `shared` and `keep` are as in
/// [`render`]; neither is for an answer that sets a cookie, which is one
/// person's.
pub(crate) async fn render_pending(
    web: &Arc<WebAssets>,
    prefix: &str,
    mut response: Response,
    request: RequestInfo,
    shared: Option<(Method, String)>,
    keep: bool,
) -> Response {
    let Some(pending) = response.extensions_mut().remove::<PendingPage>() else {
        return response;
    };
    let Some(page) = pending.0.lock().unwrap_or_else(PoisonError::into_inner).take() else {
        return response;
    };
    own_headers(web, &request.path, &mut response);
    let (set, _) = response.into_parts();
    let one_persons = set.headers.contains_key(header::SET_COOKIE);
    // A refusal's shell is not the page's that is there later, nor the other
    // way round.
    let shared = shared.filter(|_| !one_persons && set.status.is_success());
    let mut made = render(web, prefix, page, request, shared, keep && !one_persons).await;
    if made.extensions().get::<crate::ServerError>().is_none() {
        *made.status_mut() = set.status;
    }
    crate::response::keep_headers(set.headers, &mut made);
    let mut extensions = set.extensions;
    extensions.extend(std::mem::take(made.extensions_mut()));
    *made.extensions_mut() = extensions;
    made
}

/// Takes from `response`, which has a page, the headers that the page says
/// itself: of its body, and who may keep it, as it carries its reader's nonce
/// and token. A development run says which of them said something else.
fn own_headers(web: &WebAssets, path: &str, response: &mut Response) {
    let headers = response.headers_mut();
    let mut lost = Vec::new();
    let of_the_body = OF_ONE_BODY.into_iter().chain(["content-type", OFFLINE_KEEP]);
    let own = of_the_body.map(HeaderName::from_static).chain(crate::cache::who_keeps(headers));
    for name in own.collect::<Vec<_>>() {
        let forbids = headers.get_all(&name).iter().any(crate::cache::forbids);
        let Some(value) = headers.remove(&name) else { continue };
        let same = forbids
            || (name == header::CONTENT_TYPE && value == HTML)
            || (value == "0" && (name == header::EXPIRES || name == "x-accel-expires"));
        if !same {
            lost.push(name.to_string());
        }
    }
    if !lost.is_empty() && web.develops() {
        rustnative_core::log::error(&format!(
            "rustnative-server: the page at {path} says {} itself, so what its handler set there \
             is not sent (docs/server.md, \"What a handler sets on a page\")",
            lost.join(", ")
        ));
    }
}

/// Renders `page` for `request`, with the headers that are the page's to say.
/// `shared` is the method and the response cache's key for the request when the
/// handler read nothing personal: a partially prerendered page's shell is kept
/// under it and served to everyone asking the same; otherwise the shell is
/// rendered for this request alone (`L9-F38`). `keep` is whether the service
/// worker may keep the page, if its render reads nothing personal either.
async fn render(
    web: &Arc<WebAssets>,
    prefix: &str,
    page: Page,
    request: RequestInfo,
    shared: Option<(Method, String)>,
    keep: bool,
) -> Response {
    let services = web.services.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut cx = PageContext::new(Some(request.clone())).services(services);
    cx.assets = format!("{prefix}/_rn/");
    cx.base = prefix.to_owned();
    // Read once: a new version may come between two reads.
    cx.version.clone_from(&web.version.lock().unwrap_or_else(PoisonError::into_inner));
    cx.build = build(cx.version.clone());
    cx.pwa.clone_from(&web.pwa.lock().unwrap_or_else(PoisonError::into_inner));
    cx.wasm = Arc::clone(&web.wasm.lock().unwrap_or_else(PoisonError::into_inner).names);
    let images = web.images();
    cx.images = Some(Arc::clone(&images));
    cx.dev = web.develops();
    // Another at each start, so that the page can tell (`/_rn/dev`).
    if let Some(build) = rustnative_core::dev::build().filter(|_| cx.dev) {
        cx.build = build;
    }
    cx.fonts.clone_from(&web.fonts.lock().unwrap_or_else(PoisonError::into_inner));
    // Written for its reader's keyboard, unless its shell is kept for others:
    // that would need a copy for each platform. No other page is shown to
    // anybody but its reader (`html_headers`).
    if !(shared.is_some() && page.is_partial()) {
        cx.key_names = request.key_names();
    }
    let web = Arc::clone(web);
    if page.render_strategy() == Strategy::Streamed {
        let shell = if page.is_partial() {
            // With the build this page is of: a new version may come between
            // any two steps here, and neither takes the other's (`L9-F38`).
            let key = shared.map(|(method, request)| (cx.build.clone(), method, request));
            let cached = key.as_ref().and_then(|key| {
                web.shells.lock().unwrap_or_else(PoisonError::into_inner).get(key).cloned()
            });
            if let Some(shell) = cached {
                Some(shell)
            } else {
                let page = page.clone();
                let cx = cx.clone();
                let shell = blocking(move || page::prerender_shell(&page, &cx)).await;
                let Some(shell) = shell else {
                    return crate::ServerError::unanswered("the page's shell did not render");
                };
                let shell = Arc::new(shell);
                if let Some(key) = key {
                    keep_shell(&web, key, &shell, images.limit());
                }
                Some(shell)
            }
        } else {
            None
        };
        if !threaded() {
            // One invocation on one thread: the page is rendered whole, in
            // the order it would have streamed.
            let mut html = String::new();
            let rendered = page::render_streamed(page, &cx, shell.as_deref(), &mut |chunk| {
                html.push_str(&chunk);
                true
            });
            web.remember(&rendered.modules);
            let mut response = Response::new(Bytes::from(html));
            html_headers(&mut response, keep && !request.is_personal());
            return response;
        }
        let (mut response, chunks) = crate::body::streamed(Response::new(Bytes::new()));
        // The head waits for the page's first part, which nothing holds up.
        let (began, begins) = tokio::sync::oneshot::channel();
        let mut began = Some(began);
        let render = move || {
            let rendered = page::render_streamed(page, &cx, shell.as_deref(), &mut |chunk| {
                if let Some(began) = began.take()
                    && began.send(keep && !request.is_personal()).is_err()
                {
                    return false;
                }
                // A client that left stops the render (`L9-F8`).
                chunks.send_blocking(chunk)
            });
            web.remember(&rendered.modules);
        };
        tokio::task::spawn_blocking(move || catch(false, render));
        let Ok(keep) = begins.await else {
            return crate::ServerError::unanswered("the page did not render");
        };
        html_headers(&mut response, keep);
        return response;
    }
    let rendered = blocking(move || page::render(page, &cx)).await;
    let Some(rendered) = rendered else {
        return crate::ServerError::unanswered("the page did not render");
    };
    web.remember(&rendered.modules);
    let mut response = Response::new(Bytes::from(rendered.html));
    html_headers(&mut response, keep && !request.is_personal());
    if rendered.wasm {
        response.extensions_mut().insert(crate::security::WasmPage);
    }
    response
}

/// Keeps `shell` for the requests after this one. A shell holds the images it
/// names, so the store keeps them, and so all shells together hold at most
/// `limit` bytes of them: a new one past that, or past [`SHELLS`], takes the
/// place of all the others, and one that holds more by itself is not kept
/// (`L7-F13`). What renders in progress hold is not the shells' doing and
/// drops none.
fn keep_shell(web: &WebAssets, key: ShellKey, shell: &Arc<Shell>, limit: usize) {
    if bytes_held(shell.images()) > limit {
        return;
    }
    let mut shells = web.shells.lock().unwrap_or_else(PoisonError::into_inner);
    let held = bytes_held(shells.values().chain(std::iter::once(shell)).flat_map(|it| it.images()));
    if shells.len() >= SHELLS || held > limit {
        // ponytail: drop all at the bound; an eviction order if hot shells
        // ever matter.
        shells.clear();
    }
    shells.insert(key, Arc::clone(shell));
}

/// Whether rendering may leave the request's thread for the runtime's
/// blocking pool (so the runtime keeps driving the render's timers and
/// sockets); on `wasm32-wasip1` there are no other threads, and a render
/// runs where it is.
fn threaded() -> bool {
    !cfg!(target_family = "wasm") && tokio::runtime::Handle::try_current().is_ok()
}

/// Runs `work` off the runtime's threads when there are others, in place
/// when there are not; `None` when it panicked on another thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    if threaded() {
        tokio::task::spawn_blocking(move || catch(false, work)).await.ok()?.ok()
    } else {
        Some(work())
    }
}

/// What a page is.
const HTML: &str = "text/html; charset=utf-8";

fn html_headers(response: &mut Response, keep: bool) {
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(HTML));
    // A page carries the request's nonce and token: never shared.
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if keep {
        // Nothing personal shaped it, neither the handler nor the render, and
        // everybody may open it, or its route says that it may stay on the
        // device: the service worker may keep it for offline use; it keeps no
        // other page (`L7-F7`).
        response.headers_mut().insert(OFFLINE_KEEP, HeaderValue::from_static("keep"));
    }
}

/// The header with which a page says the service worker may keep it.
const OFFLINE_KEEP: &str = "x-rn-offline";

/// What the page `response` carries is made of, as JSON (development).
pub(crate) fn explain(
    web: &Arc<WebAssets>,
    prefix: &str,
    response: Response,
    request: RequestInfo,
) -> Response {
    let Some(page) = response
        .extensions()
        .get::<PendingPage>()
        .and_then(|pending| pending.0.lock().unwrap_or_else(PoisonError::into_inner).take())
    else {
        return response;
    };
    let services = web.services.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut cx = PageContext::new(Some(request)).services(services);
    cx.assets = format!("{prefix}/_rn/");
    crate::response::Json(page::explain(&page, &cx)).into_response()
}

/// Where the application should listen: `RUSTNATIVE_WEB_ADDR` when
/// `rustnative run web` or `rustnative dev web` started it, `default`
/// otherwise.
#[must_use]
pub fn address(default: &str) -> String {
    std::env::var("RUSTNATIVE_WEB_ADDR").unwrap_or_else(|_| default.to_owned())
}

/// The `[web.pwa]` table of an application's `rustnative.toml`, if it has
/// one.
///
/// # Errors
///
/// The document is not valid TOML or of another `schema`, or the table is
/// not a valid [`Pwa`].
///
/// [`Pwa`]: rustnative_web::pwa::Pwa
pub fn pwa_config(
    text: &str,
) -> Result<Option<rustnative_web::pwa::Pwa>, crate::config::ConfigError> {
    let document: toml::Value =
        toml::from_str(text).map_err(|error| crate::config::ConfigError(error.to_string()))?;
    rustnative_core::format::schema::check("rustnative.toml", document.get("schema"))
        .map_err(|error| crate::config::ConfigError(error.to_string()))?;
    let Some(table) = document.get("web").and_then(|web| web.get("pwa")) else { return Ok(None) };
    table
        .clone()
        .try_into()
        .map(Some)
        .map_err(|error| crate::config::ConfigError(error.to_string()))
}

impl crate::AppService {
    /// Replaces the build's version while the application runs — a deploy
    /// in place: pages of the old build are told to reload on their next
    /// server call, and offline applications get the new service worker.
    pub fn set_version(&self, version: impl Into<String>) {
        let web = &self.0.app.web;
        *web.version.lock().unwrap_or_else(PoisonError::into_inner) = Some(version.into());
        // The new build renders its own: this only makes room.
        web.shells.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]
    use rustnative_core::{Component, Event, Node};
    use rustnative_web::Head;

    use super::*;
    use crate::ServerApp;

    // L7-F17: the limiter asked for the image itself, which made it the last
    // to be dropped.
    #[tokio::test]
    async fn a_request_the_limit_refuses_does_not_keep_an_image() {
        let picture = |shade| {
            let pixels = [shade, 90, 160, 255].repeat(100 * 100);
            rustnative_core::ImageData::rgba(100, 100, pixels, false).unwrap()
        };
        let one = rustnative_web::image::ImageStore::new();
        one.add(&picture(0), "/_rn/").unwrap();
        let each: usize = one.files().values().map(Vec::len).sum();
        let hour = std::time::Duration::from_secs(3600);
        let security =
            crate::security::Security { rate_limit: Some((1, hour)), ..Default::default() };
        let app = ServerApp::new().security(security).image_bytes(each * 2 + each / 2);
        let web = Arc::clone(&app.web);
        let service = app.into_service();
        let add = |shade| web.images().add(&picture(shade), "/_rn/").unwrap().src;
        let get = async |path: &str| {
            let request = http::Request::get(path).body(Bytes::new()).unwrap();
            service.handle(request, None).await.status()
        };
        let first = add(1);
        assert_eq!(get(&first).await, StatusCode::OK);
        let second = add(2);
        assert_eq!(get(&first).await, StatusCode::TOO_MANY_REQUESTS);
        add(3);
        assert!(web.image(&second).is_some() && web.image(&first).is_none());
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

    async fn plain() -> Page {
        Page::new::<Plain>(Head::new("Plain", "A plain page."), ()).partial()
    }

    /// The whole streamed page at `/`.
    fn page(mut service: crate::AppService) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let request = http::Request::get("/").body(http_body_util::Full::new(Bytes::new()));
            let answer = tower_service::Service::call(&mut service, request.unwrap());
            let body = http_body_util::BodyExt::collect(answer.await.unwrap().into_body());
            String::from_utf8(body.await.unwrap().to_bytes().to_vec()).unwrap()
        })
    }

    // L9-F38, the other way round: a page that had read the old version took
    // the shell a page of the new one had stored since.
    #[test]
    fn a_page_takes_no_shell_of_the_version_after_its_own() {
        // The rate limit looks among the images too, before a page is made.
        let security = crate::Security { rate_limit: None, ..Default::default() };
        let app = ServerApp::new().security(security).version("new");
        let app = app.route("/", crate::get(plain).public());
        let service = app.into_service();
        assert!(page(service.clone()).contains("data-rn-build=\"new\""));
        let web = &service.0.app.web;
        let newer = std::mem::take(&mut *web.shells.lock().unwrap());
        assert_eq!(newer.len(), 1);
        service.set_version("old");
        // A page takes the images after its version, and then waits here.
        let fonts = web.fonts.lock().unwrap();
        let images = web.images();
        let held = Arc::strong_count(&images);
        let older = std::thread::spawn({
            let service = service.clone();
            move || page(service)
        });
        while Arc::strong_count(&images) == held {
            std::thread::yield_now();
        }
        service.set_version("new");
        web.shells.lock().unwrap().extend(newer);
        drop(fonts);
        let older = older.join().unwrap();
        assert!(older.contains("data-rn-build=\"old\""), "{older}");
        assert!(!older.contains("data-rn-build=\"new\""), "{older}");
    }
}

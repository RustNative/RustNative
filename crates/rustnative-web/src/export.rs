//! Static export (Web milestone J, the client-side mode): every route
//! rendered once, with no request, to files a static host serves — the
//! pages, their stylesheets, the runtime and client modules, WebAssembly
//! modules, the offline files, a sitemap, `_headers` with the security
//! headers static hosts apply, and a report of what each route ships.
//!
//! ```no_run
//! use rustnative_core::{Component, Event, Node};
//! use rustnative_web::export::Site;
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
//! fn main() -> std::process::ExitCode {
//!     let site = Site::new().page("/", || Page::new::<Home>(Head::new("Home", "The home page."), ()));
//!     // `rustnative build web --mode client` runs this with `--export <dir>`.
//!     rustnative_web::export::run(&site)
//! }
//! ```
//!
//! A static host sends one policy for every file, so there is no per-response
//! nonce: pages link their stylesheet as a file (named by its hash) instead
//! of inlining it, and the policy allows scripts and styles from the site
//! itself only.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::page::{self, Page, PageContext, Strategy};
use crate::pwa::Pwa;

type Build = Arc<dyn Fn() -> Page + Send + Sync>;

/// A site to export: its routes and what they need.
#[derive(Default, Clone)]
pub struct Site {
    pages: Vec<(String, Build)>,
    pwa: Option<Pwa>,
    wasm: Vec<(String, Vec<u8>)>,
    origin: Option<String>,
    policy: Option<String>,
    fonts: Vec<crate::fonts::Font>,
}

impl std::fmt::Debug for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Site")
            .field("pages", &self.pages.iter().map(|(path, _)| path).collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// What one route ships.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteReport {
    /// The route.
    pub path: String,
    /// The page itself, in bytes.
    pub html_bytes: usize,
    /// Its stylesheet.
    pub css_bytes: usize,
    /// The JavaScript it loads: the runtime and its islands' modules (none
    /// without an island).
    pub script_bytes: usize,
    /// The WebAssembly it loads.
    pub wasm_bytes: usize,
}

/// What an export wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Each route.
    pub routes: Vec<RouteReport>,
    /// Every file written, relative to the export's folder.
    pub files: Vec<String>,
}

impl Site {
    /// A site with no routes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the route `path`, rendered by `page`.
    #[must_use]
    pub fn page(mut self, path: &str, page: impl Fn() -> Page + Send + Sync + 'static) -> Self {
        self.pages.push((path.to_owned(), Arc::new(page)));
        self
    }

    /// Makes the site installable and able to work offline.
    #[must_use]
    pub fn pwa(mut self, pwa: Pwa) -> Self {
        self.pwa = Some(pwa);
        self
    }

    /// Uses `font`, subset to the characters the site's pages use.
    #[must_use]
    pub fn font(mut self, font: crate::fonts::Font) -> Self {
        self.fonts.push(font);
        self
    }

    /// Serves WebAssembly module `name` for the site's subtrees.
    #[must_use]
    pub fn wasm_module(mut self, name: &str, bytes: Vec<u8>) -> Self {
        self.wasm.push((name.to_owned(), bytes));
        self
    }

    /// The site's public origin (`https://notes.example.com`): the export
    /// then writes `sitemap.xml`.
    #[must_use]
    pub fn origin(mut self, origin: &str) -> Self {
        self.origin = Some(origin.trim_end_matches('/').to_owned());
        self
    }

    /// The `Permissions-Policy` to send (default: every powerful feature
    /// closed).
    #[must_use]
    pub fn permissions_policy(mut self, policy: &str) -> Self {
        self.policy = Some(policy.to_owned());
        self
    }

    /// The routes.
    pub fn routes(&self) -> impl Iterator<Item = &str> {
        self.pages.iter().map(|(path, _)| path.as_str())
    }

    /// Renders route `path` as the export would (for a development server).
    #[must_use]
    pub fn render(&self, path: &str) -> Option<page::RenderedPage> {
        let (_, build) = self.pages.iter().find(|(candidate, _)| candidate == path)?;
        Some(page::render(build().strategy(Strategy::Static), &self.context()))
    }

    fn context(&self) -> PageContext {
        let mut cx = PageContext::new(None);
        cx.external_css = true;
        cx.pwa = self.pwa.clone().map(Arc::new);
        cx.wasm = Arc::new(
            self.wasm
                .iter()
                .map(|(name, bytes)| (name.clone(), crate::wasm::module_file(name, bytes)))
                .collect(),
        );
        // An export writes every image it renders, so none may be dropped.
        cx.images = Some(Arc::new(crate::image::ImageStore::with_limit(usize::MAX)));
        cx
    }

    /// Writes the site to `folder`: each file replaced in one step, the
    /// pages after what they load, and then the files a previous export left
    /// there and this one does not have (as its report lists them) removed.
    /// Nothing else in `folder` is touched (`L7-F9`). The report is written
    /// first, with the files of both, so whatever an interrupted export left
    /// is known to the next.
    ///
    /// A file an earlier export wrote under a name that differs only in case
    /// from one of this export's stays: on some systems they are one file.
    ///
    /// One export at a time writes to a folder: a second one meanwhile is
    /// refused before it writes anything. The system lets go of the folder
    /// when the process ends, however it ends, so an interrupted export
    /// refuses no later one. Nothing refuses the second on a system other
    /// than Linux, Windows, macOS and the BSDs, nor on a disk of macOS or a
    /// BSD that has no locks (some network disks). On Linux only exports on
    /// one machine and in one network namespace see each other: containers
    /// or machines that share a folder have to take turns by themselves.
    ///
    /// # Errors
    ///
    /// Another export is writing to `folder`
    /// ([`WouldBlock`](std::io::ErrorKind::WouldBlock)).
    ///
    /// Two files have one name, or names that differ only in case, or one is
    /// a folder of the other's; a route or a module's name would be a file
    /// outside `folder`, or one no static host can serve; or a file's place
    /// is behind a link in `folder`: nothing is written then. Or a file
    /// could not be written.
    pub fn export(&self, folder: &Path) -> std::io::Result<Report> {
        let mut files = Files::default();
        let mut routes = Vec::new();
        let mut wasm_pages = Vec::new();
        let mut scrolls = false;
        let mut cx = self.context();
        let modules: Vec<(String, &Vec<u8>)> = self
            .wasm
            .iter()
            .filter_map(|(name, bytes)| Some((format!("/_rn/{}", cx.wasm.get(name)?), bytes)))
            .collect();
        if !self.fonts.is_empty() {
            // The site's text: every character its pages set.
            let mut text = String::new();
            for (_, build) in &self.pages {
                text.push_str(&visible_text(
                    &page::render(build().strategy(Strategy::Static), &cx).html,
                ));
            }
            for font in &self.fonts {
                let face = font.face(&text, "/_rn/").map_err(std::io::Error::other)?;
                files.add(&face.url, face.bytes.clone())?;
                cx.fonts.push(Arc::new(face));
            }
        }
        let runtime = crate::runtime::runtime_url("/_rn/");
        let live = crate::runtime::runtime_live_url("/_rn/");
        let runtime_bytes = crate::runtime::RUNTIME_JS.len();
        // What the pages are of is known once they are all rendered.
        cx.build = String::new();
        let mut pages = Vec::new();
        for (path, build) in &self.pages {
            let rendered = page::render(build().strategy(Strategy::Static), &cx);
            let mut script_bytes = 0;
            if rendered.html.contains(&runtime) {
                script_bytes += runtime_bytes;
            }
            if rendered.html.contains(&live) {
                script_bytes += crate::runtime::RUNTIME_LIVE_JS.len();
            }
            if rendered.wasm {
                script_bytes += crate::runtime::RUNTIME_WASM_JS.len();
            }
            for module in &rendered.modules {
                script_bytes += module.js.len();
                files.add(&module.url("/_rn/"), module.js.as_bytes().to_vec())?;
            }
            let mut wasm_bytes = 0;
            for (file, bytes) in &modules {
                if rendered.html.contains(file.as_str()) {
                    wasm_bytes += bytes.len();
                }
            }
            if rendered.wasm {
                wasm_pages.push(path.clone());
            }
            scrolls |= rendered.html.contains(page::NOTE_SCROLLING);
            let css_bytes = rendered.stylesheet.as_ref().map_or(0, |(_, css)| css.len());
            if let Some((url, css)) = rendered.stylesheet {
                files.add(&url, css.into_bytes())?;
            }
            routes.push(RouteReport {
                path: path.clone(),
                html_bytes: 0,
                css_bytes,
                script_bytes,
                wasm_bytes,
            });
            pages.push(rendered.html);
        }
        for (file, bytes) in cx.images.iter().flat_map(|images| images.files()) {
            files.add(&format!("/_rn/{file}"), bytes)?;
        }
        files.add(&runtime, crate::runtime::RUNTIME_JS.as_bytes().to_vec())?;
        files.add(&live, crate::runtime::RUNTIME_LIVE_JS.as_bytes().to_vec())?;
        files.add(
            &crate::runtime::runtime_wasm_url("/_rn/"),
            crate::runtime::RUNTIME_WASM_JS.as_bytes().to_vec(),
        )?;
        files.add(
            &crate::runtime::runtime_inspect_url("/_rn/"),
            crate::runtime::RUNTIME_INSPECT_JS.as_bytes().to_vec(),
        )?;
        files
            .add(&crate::runtime::worker_url("/_rn/"), crate::runtime::worker_js().into_bytes())?;
        for (file, bytes) in modules {
            files.add(&file, bytes.clone())?;
        }
        let build = files.build();
        for (route, html) in routes.iter_mut().zip(pages) {
            // The first in the document is the one `<html>` has.
            let html =
                html.replacen("data-rn-build=\"\"", &format!("data-rn-build=\"{build}\""), 1);
            route.html_bytes = html.len();
            files.add(&page_file(&route.path), html.into_bytes())?;
        }
        if let Some(pwa) = &self.pwa {
            let assets: Vec<String> = files.assets().map(|(file, _)| file.clone()).collect();
            files.add(
                crate::pwa::SERVICE_WORKER,
                pwa.service_worker(&build, &assets).into_bytes(),
            )?;
            files.add(
                &format!("{}/index.html", crate::pwa::OFFLINE),
                pwa.offline_page().into_bytes(),
            )?;
            files.add("/manifest.webmanifest", pwa.manifest("").to_string().into_bytes())?;
            for (icon, png) in pwa.drawn_icons() {
                files.add(&icon.src, png)?;
            }
        }
        if let Some(origin) = &self.origin {
            let sitemap = self
                .pages
                .iter()
                .fold(crate::head::Sitemap::new(origin.clone()), |map, (path, _)| {
                    map.page(path, None)
                });
            files.add("/sitemap.xml", sitemap.xml().into_bytes())?;
        }
        files.add("/_headers", self.headers(&wasm_pages, scrolls).into_bytes())?;
        let report = Report { routes, files: files.by_name.keys().cloned().collect() };
        let mut targets = Vec::new();
        for (file, bytes) in &files.by_name {
            let target = files.place(file)?;
            if through_link(folder, &target, true) {
                return Err(refused(file, "a link in the export's folder leads elsewhere"));
            }
            let page = target.extension().is_some_and(|extension| extension == "html");
            targets.push((page, folder.join(target), bytes));
        }
        for own in [REPORT, LOCK] {
            if through_link(folder, Path::new(own), true) {
                return Err(refused(own, "a link in the export's folder leads elsewhere"));
            }
        }
        // From reading the last report to writing this one.
        let _lock = lock(folder)?;
        // The report is what the next export removes by: it names the old
        // files too until they are gone, and the new ones before they are
        // there, so one interrupted anywhere is finished by the next.
        let stale: Vec<String> = previous_files(folder)?
            .into_iter()
            .filter(|file| !files.folded.contains(&file.to_lowercase()))
            .collect();
        let listed = Report {
            routes: report.routes.clone(),
            files: report.files.iter().chain(&stale).cloned().collect(),
        };
        write_report(folder, &listed)?;
        // The pages last: what one loads is there before it.
        targets.sort_by_key(|(page, ..)| *page);
        for (_, target, bytes) in targets {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            rustnative_core::fs::write_atomic(target, bytes)?;
        }
        for file in &stale {
            remove_stale(folder, file)?;
        }
        write_report(folder, &report)?;
        Ok(report)
    }

    /// `_headers` (the format Netlify and Cloudflare Pages read): the
    /// security headers for every file, immutable caching for hashed
    /// assets, and what the service worker and WebAssembly pages need.
    /// `scrolls`: a page has the one script that is written in a page
    /// ([`page::NOTE_SCROLLING`]).
    fn headers(&self, wasm_pages: &[String], scrolls: bool) -> String {
        let policy = self.policy.clone().unwrap_or_else(|| {
            "accelerometer=(), ambient-light-sensor=(), bluetooth=(), camera=(), clipboard-read=(), display-capture=(), \
             geolocation=(), gyroscope=(), hid=(), magnetometer=(), microphone=(), midi=(), payment=(), serial=(), usb=(), \
             web-share=()"
                .to_owned()
        });
        let hash = format!(" 'sha256-{}'", page::NOTE_SCROLLING_HASH);
        let hash = if scrolls { hash.as_str() } else { "" };
        let csp = |wasm: bool| {
            format!(
                "default-src 'self'; script-src 'self'{hash}{}; style-src 'self'; img-src 'self' data:; object-src 'none'; \
                 base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
                if wasm { " 'wasm-unsafe-eval'" } else { "" }
            )
        };
        let mut out = String::new();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = write!(
            out,
            "/*\n  Content-Security-Policy: {}\n  X-Content-Type-Options: nosniff\n  X-Frame-Options: DENY\n  \
             Referrer-Policy: strict-origin-when-cross-origin\n  Permissions-Policy: {policy}\n\n",
            csp(false)
        );
        for path in wasm_pages.iter().flat_map(|path| page_addresses(path)) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(
                out,
                "{path}\n  ! Content-Security-Policy\n  Content-Security-Policy: {}\n\n",
                csp(true)
            );
        }
        out.push_str("/_rn/*\n  Cache-Control: public, max-age=31536000, immutable\n\n");
        if self.pwa.is_some() {
            // A static page is shaped by nothing personal: the service
            // worker may keep it for offline use.
            out.push_str("/*\n  X-Rn-Offline: keep\n\n");
            out.push_str("/_rn/sw.js\n  ! Cache-Control\n  Cache-Control: no-cache\n  Service-Worker-Allowed: /\n\n");
            out.push_str("/manifest.webmanifest\n  Content-Type: application/manifest+json\n");
        }
        out
    }
}

/// The text of a document: what is outside its tags (and its scripts).
#[allow(
    clippy::string_slice,
    reason = "every index is a `find` of ASCII `<`, `>`, or `</script>`, plus its length"
)]
fn visible_text(html: &str) -> String {
    let mut text = String::new();
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        text.push_str(&rest[..open]);
        let after = &rest[open..];
        let skip = if after.starts_with("<script") {
            after.find("</script>").map(|end| end + 9)
        } else {
            after.find('>').map(|end| end + 1)
        };
        rest = &after[skip.unwrap_or(after.len())..];
    }
    text.push_str(rest);
    text
}

/// The file a route's page is written to: `/` is `index.html`, `/about` is
/// `about/index.html`.
fn page_file(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() { "/index.html".to_owned() } else { format!("/{trimmed}/index.html") }
}

/// The addresses a host answers with a route's page: a rule for one is not a
/// rule for the other, and a host may send a browser from the one to the other.
fn page_addresses(path: &str) -> Vec<String> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return vec!["/".to_owned()];
    }
    vec![format!("/{trimmed}"), format!("/{trimmed}/")]
}

/// The error for `name`, which an export cannot write.
fn refused(name: &str, why: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{name:?} is refused: {why}"))
}

/// The files of an export, each once.
struct Files {
    by_name: BTreeMap<String, Vec<u8>>,
    /// Their names in lower case: what a disk that does not tell cases
    /// apart, or the host the export is copied to, knows them by.
    folded: BTreeSet<String>,
}

impl Default for Files {
    /// None yet. The names of what an export writes besides them are taken.
    fn default() -> Self {
        let own = [REPORT, LOCK].map(|name| format!("/{name}"));
        Self { by_name: BTreeMap::new(), folded: BTreeSet::from(own) }
    }
}

impl Files {
    /// Adds `file`. An asset several pages load is one file; anything else
    /// that is there already, under a name that is the same but for case, is
    /// refused rather than replaced.
    fn add(&mut self, file: &str, bytes: Vec<u8>) -> std::io::Result<()> {
        if self.folded.insert(file.to_lowercase()) {
            self.by_name.insert(file.to_owned(), bytes);
            return Ok(());
        }
        if file.starts_with(ASSETS) && self.by_name.get(file) == Some(&bytes) {
            return Ok(());
        }
        Err(refused(file, "another file of the export has that name, or one that differs in case"))
    }

    /// What the pages load.
    fn assets(&self) -> impl Iterator<Item = (&String, &Vec<u8>)> {
        self.by_name.iter().filter(|(file, _)| file.starts_with(ASSETS))
    }

    /// What the export's pages are of: the hash of everything they load.
    fn build(&self) -> String {
        let parts: Vec<&[u8]> =
            self.assets().flat_map(|(file, bytes)| [file.as_bytes(), bytes.as_slice()]).collect();
        crate::hash::sha256(&parts).chars().take(16).collect()
    }

    /// Where `file` goes below the export's folder.
    fn place(&self, file: &str) -> std::io::Result<PathBuf> {
        let folded = file.to_lowercase();
        for (at, _) in folded.match_indices('/').skip(1) {
            if folded.get(..at).is_some_and(|folder| self.folded.contains(folder)) {
                return Err(refused(file, "another file of the export is where its folder goes"));
            }
        }
        contained(file).ok_or_else(|| refused(file, "it is not the name of a file in the export"))
    }
}

/// Whether a folder on the way to `path` below `folder` — or, with `itself`,
/// what is at `path` — is a link (a junction too): writing or removing there
/// would reach files that are not the export's.
fn through_link(folder: &Path, path: &Path, itself: bool) -> bool {
    path.ancestors()
        .skip(usize::from(!itself))
        .filter(|part| !part.as_os_str().is_empty())
        .any(|part| folder.join(part).is_symlink())
}

/// `file` (`/about/index.html`) as a path below the export's folder, or
/// `None` where a part of it is empty, leads out of the folder, or is not a
/// name on every system a site is built on.
fn contained(file: &str) -> Option<PathBuf> {
    let parts = file.strip_prefix('/')?.split('/');
    let mut path = PathBuf::new();
    for part in parts {
        let plain = !part.is_empty()
            && !part.ends_with(['.', ' '])
            && !part.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
            && !part.contains(char::is_control)
            && !rustnative_core::crash::is_device_name(part);
        if !plain {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

const REPORT: &str = "_rn/report.json";

/// The file an export holds open while it writes, where the system locks files
/// that way. An empty one stays behind: removed, it could be the file a link
/// leads to that was put there meanwhile.
const LOCK: &str = "_rn/export.lock";

/// What holds a folder: closed, by this process or by its end, it lets go.
#[cfg(target_os = "linux")]
type Held = std::os::unix::net::UnixListener;
#[cfg(not(target_os = "linux"))]
type Held = Option<std::fs::File>;

/// Takes `folder` for one export, by each system's own way of opening
/// something once. Not by the standard library's `File::try_lock` (Rust
/// 1.89), which locks a file that is open already: on Linux this leaves no
/// file in the folder, and elsewhere the opening and the lock are one step
/// that goes through no link.
fn lock(folder: &Path) -> std::io::Result<Held> {
    std::fs::create_dir_all(folder.join(ASSETS.trim_matches('/')))?;
    let held = held(folder);
    // Whatever came of it: a link put there since the export looked. Opening
    // it did no more than make an empty file where there was none.
    if through_link(folder, Path::new(LOCK), true) {
        return Err(refused(LOCK, "a link in the export's folder leads elsewhere"));
    }
    held.map_err(|error| {
        // On Windows, `ERROR_SHARING_VIOLATION`.
        let taken =
            matches!(error.kind(), std::io::ErrorKind::AddrInUse | std::io::ErrorKind::WouldBlock)
                || cfg!(windows) && error.raw_os_error() == Some(32);
        if taken {
            let message = format!(
                "another export is writing to {}: run this one once that is over",
                folder.display()
            );
            std::io::Error::new(std::io::ErrorKind::WouldBlock, message)
        } else {
            error
        }
    })
}

/// A socket whose name is no file: the kernel knows it while it is open.
#[cfg(target_os = "linux")]
fn held(folder: &Path) -> std::io::Result<Held> {
    use std::os::linux::net::SocketAddrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::net::{SocketAddr, UnixListener};
    let folder = std::fs::metadata(folder)?;
    let name = format!("rustnative-export:{}:{}", folder.dev(), folder.ino());
    UnixListener::bind_addr(&SocketAddr::from_abstract_name(name)?)
}

/// A file opened so that nobody else can open it, and not through a link; none
/// where the system, or the disk, has no such way.
#[cfg(not(target_os = "linux"))]
fn held(folder: &Path) -> std::io::Result<Held> {
    #[allow(unused_mut, reason = "set only where the system has such a way to open a file")]
    let mut once: Option<std::fs::OpenOptions> = None;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let options = once.insert(std::fs::OpenOptions::new());
        options.share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // The same on all of them.
        const O_NONBLOCK: i32 = 0x4;
        const O_EXLOCK: i32 = 0x20;
        const O_NOFOLLOW: i32 = 0x100;
        once.insert(std::fs::OpenOptions::new()).custom_flags(O_EXLOCK | O_NONBLOCK | O_NOFOLLOW);
    }
    let Some(mut options) = once else { return Ok(None) };
    match options.write(true).create(true).truncate(false).open(folder.join(LOCK)) {
        // `EOPNOTSUPP` of the BSDs and `ENOTSUP` of Apple's, then Apple's
        // `EOPNOTSUPP`: a disk without locks.
        Err(error) if cfg!(unix) && matches!(error.raw_os_error(), Some(45 | 102)) => Ok(None),
        opened => opened.map(Some),
    }
}

/// The folder of what the pages load.
const ASSETS: &str = "/_rn/";

/// The format of the report an export leaves for the next one.
const REPORT_FORMAT: u64 = 1;

fn write_report(folder: &Path, report: &Report) -> std::io::Result<()> {
    #[derive(Serialize)]
    struct Written<'a> {
        format: u64,
        #[serde(flatten)]
        report: &'a Report,
    }
    let written = Written { format: REPORT_FORMAT, report };
    let bytes = serde_json::to_vec_pretty(&written).map_err(std::io::Error::other)?;
    let path = folder.join(REPORT);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    rustnative_core::fs::write_atomic(path, &bytes)
}

/// The files the export already in `folder` wrote, as its report lists them;
/// none if there is no report, or not one of an export. One in another
/// format is an error: its files would stay among the new ones, unsaid.
fn previous_files(folder: &Path) -> std::io::Result<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Previous {
        files: Vec<String>,
    }
    let Ok(bytes) = std::fs::read(folder.join(REPORT)) else { return Ok(Vec::new()) };
    if let Err(error) = rustnative_core::format::check("its report", &bytes, REPORT_FORMAT) {
        let why = format!(
            "{error}, so what the last export left here is not known: export into an empty \
             folder, or delete this one"
        );
        return Err(refused(REPORT, &why));
    }
    Ok(serde_json::from_slice::<Previous>(&bytes)
        .map(|previous| previous.files)
        .unwrap_or_default())
}

/// Removes `file` of an earlier export, and the folders it leaves empty. A
/// name that leads out of `folder`, or through a link in it, is not one an
/// export wrote.
fn remove_stale(folder: &Path, file: &str) -> std::io::Result<()> {
    let Some(path) = contained(file).filter(|path| !through_link(folder, path, false)) else {
        return Ok(());
    };
    match std::fs::remove_file(folder.join(&path)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    for parent in path.ancestors().skip(1).filter(|parent| !parent.as_os_str().is_empty()) {
        // One that still has files is refused, and so are those above it.
        if std::fs::remove_dir(folder.join(parent)).is_err() {
            break;
        }
    }
    Ok(())
}

/// The folder `--export <folder>` names in this process's arguments.
#[must_use]
pub fn export_folder() -> Option<PathBuf> {
    let mut arguments = std::env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == "--export" {
            return arguments.next().map(PathBuf::from);
        }
    }
    None
}

/// A client-side application's entry point: with `--export <folder>`, writes
/// the site there (what `rustnative build web --mode client` runs) and
/// prints the report; otherwise says how to use it.
#[must_use = "the process ends with this code"]
pub fn run(site: &Site) -> std::process::ExitCode {
    let Some(folder) = export_folder() else {
        eprintln!("usage: --export <folder>  (write the site's static files)");
        return std::process::ExitCode::FAILURE;
    };
    match site.export(&folder) {
        Ok(report) => {
            println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("the export failed: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_become_folders() {
        assert_eq!(page_file("/"), "/index.html");
        assert_eq!(page_file("/notes/"), "/notes/index.html");
        assert_eq!(page_file("/a/b"), "/a/b/index.html");
    }

    // L7-F9
    #[test]
    fn a_second_export_into_a_folder_is_refused_while_the_first_one_writes() {
        let folder = std::env::temp_dir().join(format!("rn-export-twice-{}", std::process::id()));
        let first = lock(&folder).unwrap();
        let error = Site::new().export(&folder).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock, "{error}");
        assert!(error.to_string().contains("another export is writing to"), "{error}");
        assert!(!folder.join(REPORT).exists(), "nothing is written");
        drop(first);
        // What a run that was stopped may leave.
        std::fs::write(folder.join(LOCK), "").unwrap();
        Site::new().export(&folder).unwrap();
        Site::new().export(&folder).unwrap();
        std::fs::remove_dir_all(folder).unwrap();
    }

    // L7-F9: a link put there after the export looked for one.
    #[test]
    fn taking_the_folder_does_no_harm_behind_a_link() {
        let outer = std::env::temp_dir().join(format!("rn-export-link-{}", std::process::id()));
        let (folder, elsewhere) = (outer.join("site"), outer.join("elsewhere"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("export.lock"), "mine").unwrap();
        let at = folder.join("_rn");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&elsewhere, &at).unwrap();
        // A junction, which needs no right.
        #[cfg(windows)]
        {
            let mut mklink = std::process::Command::new("cmd");
            let made =
                mklink.args(["/c", "mklink", "/J"]).args([&at, &elsewhere]).output().unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        let taken = lock(&folder).map(drop);
        let kept = std::fs::read_to_string(elsewhere.join("export.lock"));
        assert_eq!(kept.ok().as_deref(), Some("mine"), "the file behind the link is gone");
        let error = taken.expect_err("the folder was taken through a link");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        std::fs::remove_dir_all(outer).unwrap();
    }

    // L7-F9
    #[test]
    fn only_names_below_the_folder_are_files_of_an_export() {
        assert_eq!(contained("/a/b.html"), Some(PathBuf::from("a").join("b.html")));
        for name in [
            "/../x",
            "/a/../../x",
            "/a/./x",
            "//x",
            "/a\\..\\x",
            "/C:/x",
            "/a\nb",
            "/a?b",
            "x",
            "/",
            "/con/index.html",
            "/a/NUL.txt",
        ] {
            assert_eq!(contained(name), None, "{name:?}");
        }
    }
}

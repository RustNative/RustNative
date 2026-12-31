//! The web platform's commands (`PLAN.md` Web milestone J): `build`, `run`,
//! `dev`, and `package` for `web`, and `serve static`, a static host that
//! honours an export's `_headers`.
//!
//! - `rustnative build web --mode client` builds the project's WebAssembly
//!   subtrees (`[web] subtrees` in `rustnative.toml`), then runs the
//!   application with `--export target/web/client`
//!   (`rustnative_web::export::run`), which writes every route, the assets,
//!   `_headers`, the offline files, the sitemap, and the report.
//! - `--mode server` builds the server; `--mode serverless --host lambda`
//!   builds it and stages it as a function runtime's `bootstrap`, and
//!   `--host wagi` builds it for `wasm32-wasip1`.
//! - `rustnative dev web` runs the server behind a development proxy: on
//!   every save it rebuilds and restarts the server, and the open pages
//!   reload with their islands' state kept — or show the build's errors in
//!   an overlay until the next save fixes them.

use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustnative_core::pace::PacedStream;
use rustnative_server::serverless::path;
use serde::{Deserialize, Serialize};

use crate::emulate::write_response;
use crate::error::{Error, Result};
use crate::net;
use crate::project::Project;
use crate::toolchain::cargo;
use crate::watch::{Builds, Watch};

/// The `[web]` table of `rustnative.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfig {
    /// The crates (workspace packages) built for the browser as WebAssembly
    /// subtrees.
    #[serde(default)]
    pub subtrees: Vec<String>,
    /// The address `run` and `dev` serve on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The offline application settings the application reads itself
    /// (`rustnative_server::web::pwa_config`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pwa: Option<serde_json::Value>,
}

/// How a web application is deployed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum WebMode {
    /// Static files: every route rendered at build time.
    Client,
    /// A long-running server.
    Server,
    /// A function per request (`--host lambda` or `--host wagi`).
    Serverless,
}

/// Where a serverless build runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum WebHost {
    /// A function runtime speaking AWS Lambda's runtime API.
    Lambda,
    /// A WebAssembly host speaking WAGI (CGI over WASI), as Spin runs it.
    Wagi,
}

fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
    let what = what.into();
    move |cause| Error::Io { what, cause }
}

fn cargo_in(root: &Path) -> Command {
    let mut command = cargo::command();
    command.current_dir(root);
    command
}

fn web_config(project: &Project) -> WebConfig {
    project.config.web.clone().unwrap_or_default()
}

/// Builds the project's WebAssembly subtrees into `target/web/wasm`; their
/// files, by module name.
///
/// # Errors
///
/// A subtree did not build.
pub fn build_subtrees(project: &Project) -> Result<Vec<(String, PathBuf)>> {
    let target = cargo::target_dir(&project.root)?;
    let staged = target.join("web/wasm");
    std::fs::create_dir_all(&staged).map_err(io("create target/web/wasm"))?;
    let mut built = Vec::new();
    for subtree in &web_config(project).subtrees {
        println!("build: the {subtree} subtree for wasm32-unknown-unknown");
        let mut command = cargo_in(&project.root);
        command.args(["build", "--release", "--target", "wasm32-unknown-unknown", "-p", subtree]);
        cargo::status(&mut command)?;
        let file = target
            .join("wasm32-unknown-unknown/release")
            .join(format!("{}.wasm", subtree.replace('-', "_")));
        let into = staged.join(format!("{subtree}.wasm"));
        crate::files::copy(&file, &into)?;
        built.push((subtree.clone(), into));
    }
    Ok(built)
}

/// `rustnative build web`: what it built.
///
/// # Errors
///
/// A build step failed.
pub fn build(
    project: &Project,
    mode: WebMode,
    host: Option<WebHost>,
    release: bool,
) -> Result<PathBuf> {
    if host.is_some() && mode != WebMode::Serverless {
        return Err(Error::Usage(
            "--host is for `build web --mode serverless` only: leave it out".into(),
        ));
    }
    build_subtrees(project)?;
    let target = cargo::target_dir(&project.root)?;
    let profile = if release { "release" } else { "debug" };
    let name = &project.config.app.name;
    match (mode, host) {
        (WebMode::Client, _) => {
            let folder = target.join("web/client");
            crate::error::clear_directory(&folder)?;
            let mut command = cargo_in(&project.root);
            command.arg("run");
            if release {
                command.arg("--release");
            }
            command.args(["--", "--export"]).arg(&folder);
            // The export writes the modules its site was given
            // (`Site::wasm_module`), each at the address its pages ask for.
            command.env("RUSTNATIVE_WASM_DIR", target.join("web/wasm"));
            cargo::status(&mut command)?;
            println!("build: the static site is in {}", folder.display());
            Ok(folder)
        }
        (WebMode::Server, _) | (WebMode::Serverless, Some(WebHost::Lambda)) => {
            let mut command = cargo_in(&project.root);
            command.arg("build");
            if release {
                command.arg("--release");
            }
            cargo::status(&mut command)?;
            let executable =
                target.join(profile).join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            if mode == WebMode::Server {
                println!("build: the server is {}", executable.display());
                return Ok(executable);
            }
            // A function runtime starts `bootstrap`.
            let folder = target.join("web/lambda");
            std::fs::create_dir_all(&folder).map_err(io("create target/web/lambda"))?;
            let bootstrap = folder.join(format!("bootstrap{}", std::env::consts::EXE_SUFFIX));
            crate::files::copy(&executable, &bootstrap)?;
            println!("build: the function is {}", bootstrap.display());
            Ok(bootstrap)
        }
        (WebMode::Serverless, host) => {
            if host.is_none() {
                return Err(Error::Usage(
                    "serverless builds name their host: --host lambda or --host wagi".into(),
                ));
            }
            let mut command = cargo_in(&project.root);
            command.args(["build", "--release", "--target", "wasm32-wasip1"]);
            cargo::status(&mut command)?;
            let module = target.join("wasm32-wasip1/release").join(format!("{name}.wasm"));
            let folder = target.join("web/wagi");
            std::fs::create_dir_all(&folder).map_err(io("create target/web/wagi"))?;
            let staged = folder.join(format!("{name}.wasm"));
            crate::files::copy(&module, &staged)?;
            println!("build: the WAGI module is {}", staged.display());
            Ok(staged)
        }
    }
}

/// The address `run` and `dev` serve on.
fn address(project: &Project) -> String {
    web_config(project).address.unwrap_or_else(|| "127.0.0.1:3000".to_owned())
}

/// `rustnative run web`.
///
/// # Errors
///
/// The build or the server failed.
pub fn run(project: &Project, release: bool) -> Result<()> {
    build_subtrees(project)?;
    let target = cargo::target_dir(&project.root)?;
    let mut command = cargo_in(&project.root);
    command.arg("run");
    if release {
        command.arg("--release");
    }
    command
        .env("RUSTNATIVE_WEB_ADDR", address(project))
        .env("RUSTNATIVE_WASM_DIR", target.join("web/wasm"));
    println!("run: http://{}", address(project));
    cargo::status(&mut command)
}

/// `rustnative package web`: the server, built for release, with its
/// WebAssembly modules, as one archive.
///
/// # Errors
///
/// The build failed or the archive could not be written.
pub fn package(project: &Project) -> Result<PathBuf> {
    let executable = build(project, WebMode::Server, None, true)?;
    let target = cargo::target_dir(&project.root)?;
    let mut entries = vec![
        crate::package::zip::entry_from(
            &executable,
            &executable
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
        .map_err(io("read the server"))?,
    ];
    for (module, file) in build_subtrees(project)? {
        entries.push(
            crate::package::zip::entry_from(&file, &format!("wasm/{module}.wasm"))
                .map_err(io("read a module"))?,
        );
    }
    let folder = target.join("package/web");
    std::fs::create_dir_all(&folder).map_err(io("create target/package/web"))?;
    let path =
        folder.join(format!("{}-{}.zip", project.config.app.name, project.config.app.version));
    crate::files::write(&path, crate::package::zip::archive(entries)?)?;
    println!("package: {}", path.display());
    Ok(path)
}

// ------------------------------------------------------ the static host ----

/// The headers an export's `_headers` gives `path`: every block whose
/// pattern matches, in order, `! Name` removing an earlier header.
#[must_use]
pub fn headers_for(rules: &str, path: &str) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut applies = false;
    for line in rules.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with(char::is_whitespace) {
            let pattern = line.trim();
            applies = pattern == path
                || pattern.strip_suffix('*').is_some_and(|prefix| path.starts_with(prefix));
            continue;
        }
        if !applies {
            continue;
        }
        let line = line.trim();
        if let Some(name) = line.strip_prefix('!') {
            let name = name.trim().to_ascii_lowercase();
            headers.retain(|(existing, _)| *existing != name);
        } else if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            headers.retain(|(existing, _)| *existing != name);
            headers.push((name, value.trim().to_owned()));
        }
    }
    headers
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("wasm") => "application/wasm",
        Some("webp") => "image/webp",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("ttf") => "font/ttf",
        Some("xml") => "application/xml",
        _ => "application/octet-stream",
    }
}

/// Answers one request against the export in `folder`: the file (a folder
/// is its `index.html`), with the headers `_headers` gives it.
fn answer_static(folder: &Path, rules: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    // An export's paths never hold `\` or `:`; on Windows either would let
    // a path leave the folder (`..\`, `C:`), so they are refused with `..`.
    // Read as the file system will see it: an escape hides nothing.
    let clean = path::decoded(path.split(['?', '#']).next().unwrap_or("/")).filter(|path| {
        !path.contains(['\\', ':', '\0']) && !path.split('/').any(|part| part == "..")
    });
    let Some(clean) = clean else { return (400, Vec::new(), b"bad path".to_vec()) };
    let mut file = folder.join(clean.trim_start_matches('/'));
    if file.is_dir() {
        file = file.join("index.html");
    }
    // Only a file: a device's name (`/CON` on Windows) is not one.
    let body = if file.is_file() { std::fs::read(&file).ok() } else { None };
    let Some(body) = body else {
        return (404, vec![("content-type".into(), "text/plain".into())], b"not found".to_vec());
    };
    let mut headers = vec![("content-type".to_owned(), content_type(&file).to_owned())];
    for (name, value) in headers_for(rules, &clean) {
        headers.retain(|(existing, _)| *existing != name);
        headers.push((name, value));
    }
    (200, headers, body)
}

/// A request's head: its bytes, and the path it asks for.
struct Head {
    bytes: Vec<u8>,
    path: String,
}

impl Head {
    fn read(stream: &PacedStream) -> Option<Self> {
        let bytes = net::read_until(stream, b"\r\n\r\n", net::HEAD_LIMIT, net::HEAD_WITHIN)?;
        let text = String::from_utf8_lossy(&bytes);
        let path = text.lines().next()?.split_whitespace().nth(1)?.to_owned();
        Some(Self { bytes, path })
    }

    /// Every value of the header `name`.
    fn values(&self, name: &str) -> Vec<String> {
        String::from_utf8_lossy(&self.bytes)
            .split("\r\n")
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .filter(|(key, _)| key.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_owned())
            .collect()
    }
}

/// Answers a request whose body, if it has one, was not read.
fn answer_unread(
    stream: &mut PacedStream,
    head: &Head,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) {
    write_response(stream, status, headers, body);
    let sends_nothing = head.values("transfer-encoding").is_empty()
        && head.values("content-length").iter().all(|length| length == "0");
    if !sends_nothing {
        net::drain(stream);
    }
}

/// A request's head asking the server to close the connection after it.
fn close_after(head: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(head);
    let mut out = String::with_capacity(text.len() + 20);
    for line in text.trim_end_matches("\r\n").split("\r\n") {
        if !line.to_ascii_lowercase().starts_with("connection:") {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out.push_str("Connection: close\r\n\r\n");
    out.into_bytes()
}

/// `rustnative serve static <folder>`: serves an export as a static host
/// does, `_headers` included, until the process is stopped (or, with
/// `requests`, after that many requests).
///
/// # Errors
///
/// The address could not be bound, or `_headers` cannot be read.
pub fn serve_static(folder: &Path, address: SocketAddr, requests: Option<usize>) -> Result<()> {
    let listener = TcpListener::bind(address).map_err(io(format!("listen on {address}")))?;
    println!("serve: http://{}", listener.local_addr().unwrap_or(address));
    serve_static_on(&listener, folder, requests)
}

/// [`serve_static`] on an existing listener.
///
/// # Errors
///
/// `_headers` is there and cannot be read.
pub fn serve_static_on(
    listener: &TcpListener,
    folder: &Path,
    requests: Option<usize>,
) -> Result<()> {
    let rules = crate::files::read_if_there(&folder.join("_headers"))?.unwrap_or_default();
    net::serve(listener, requests, |mut stream| {
        if let Some(head) = Head::read(&stream) {
            let (status, headers, body) = answer_static(folder, &rules, &head.path);
            answer_unread(&mut stream, &head, status, &headers, &body);
        }
    });
    Ok(())
}

// ------------------------------------------------------ the dev loop ----

/// The most pages told of a rebuild; the longest-open is dropped first.
const LISTENERS: usize = 64;

/// How long the other pages wait for one that has no room for news, and the
/// bytes a second it must read while they do.
const NEWS_WITHIN: Duration = Duration::from_secs(1);
const NEWS_RATE: u64 = 64 * 1024;

/// What the development proxy tells the open pages.
#[derive(Default)]
struct DevState {
    /// Where the server listens, while it runs.
    backend: Option<SocketAddr>,
    /// Which build that is, as its pages say too; empty while nothing runs.
    build: String,
    /// The last build's errors, while it is broken.
    error: Option<String>,
    /// The pages listening for news (`/_rn/dev`).
    listeners: Vec<PacedStream>,
    /// How many times there has been news, whoever was listening.
    news: u64,
}

fn lock(state: &Mutex<DevState>) -> MutexGuard<'_, DevState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One server-sent event.
fn event(name: &str, data: &str) -> String {
    format!("event: {name}\ndata: {}\n\n", data.replace('\r', "").replace('\n', "\ndata: "))
}

/// Tells every open page. The pages are written to outside the lock, so one
/// that has stopped reading holds up neither the proxy nor its state.
fn announce(state: &Mutex<DevState>, name: &str, data: &str) {
    let message = event(name, data);
    let mut listeners = std::mem::take(&mut lock(state).listeners);
    listeners.retain_mut(|stream| stream.write_all(message.as_bytes()).is_ok());
    // Those that came meanwhile are the newest.
    let mut state = lock(state);
    listeners.append(&mut state.listeners);
    listeners.drain(..listeners.len().saturating_sub(LISTENERS));
    state.listeners = listeners;
}

/// The server answers at `backend`, with `build`: the pages reload.
fn now_running(state: &Mutex<DevState>, backend: SocketAddr, build: &str) {
    {
        let mut state = lock(state);
        state.backend = Some(backend);
        build.clone_into(&mut state.build);
        state.error = None;
        state.news += 1;
    }
    announce(state, "reload", build);
}

/// Something is broken: the pages show `error`. With `stopped` nothing is
/// running either, so nothing more is passed to where the server was.
fn now_broken(state: &Mutex<DevState>, error: &str, stopped: bool) {
    println!("dev: {error}");
    {
        let mut state = lock(state);
        if stopped {
            state.backend = None;
            state.build.clear();
        }
        state.error = Some(error.to_owned());
        state.news += 1;
    }
    announce(state, "error", error);
}

/// The query (and the cookie) that carries the development token.
const TOKEN: &str = "rn-dev";

/// Whom the development proxy answers. It serves an application in
/// development, with its errors and its source paths, so a page of another
/// site must not reach it through the developer's browser, nor another
/// machine without being let in.
struct Gate {
    /// What a visitor has to know, when the address is one that other
    /// machines reach.
    token: Option<String>,
}

/// What the [`Gate`] says of a request.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    /// Pass it on.
    Open,
    /// It brought the token in its address: keep it in a cookie, and go to
    /// this path without it.
    Welcome(String),
    /// Answer `403`, with why.
    Refused(&'static str),
}

impl Gate {
    fn new(public: SocketAddr) -> Result<Self> {
        let token = if public.ip().is_loopback() {
            None
        } else {
            Some(rustnative_core::inspect::new_token().map_err(io("generate the token"))?)
        };
        Ok(Self { token })
    }

    fn admit(&self, head: &Head) -> Entry {
        let hosts = head.values("host");
        let [host] = hosts.as_slice() else { return Entry::Refused("name one host") };
        if let Some(token) = &self.token {
            let known = |given: &str| {
                rustnative_core::secret::constant_time_eq(given.as_bytes(), token.as_bytes())
            };
            let brought = |pair: &str| {
                pair.trim()
                    .split_once('=')
                    .is_some_and(|(name, value)| name == TOKEN && known(value))
            };
            if !head.values("cookie").iter().any(|cookies| cookies.split(';').any(brought)) {
                let (path, query) = head.path.split_once('?').unwrap_or((head.path.as_str(), ""));
                return if brought(query) {
                    // One slash: `//name` would be another site.
                    Entry::Welcome(format!("/{}", path.trim_start_matches('/')))
                } else {
                    Entry::Refused("open the address that `rustnative dev web` printed")
                };
            }
        } else if !net::is_loopback_host(host) {
            return Entry::Refused("the development server answers to localhost only");
        }
        // A browser lets any page open a WebSocket or an event stream to any
        // address, and says which page it was.
        let kept_open = !head.values("upgrade").is_empty() || head.path.starts_with("/_rn/dev");
        let own = |origin: &String| {
            origin
                .split_once("://")
                .is_some_and(|(_, authority)| authority.eq_ignore_ascii_case(host))
        };
        if kept_open && !head.values("origin").iter().all(own) {
            return Entry::Refused("another site's page may not connect here");
        }
        Entry::Open
    }
}

fn proxy(mut client: PacedStream, state: &Mutex<DevState>, gate: &Gate) {
    let Some(head) = Head::read(&client) else { return };
    match gate.admit(&head) {
        Entry::Open => {}
        Entry::Welcome(path) => {
            let token = gate.token.as_deref().unwrap_or_default();
            let cookie = format!("{TOKEN}={token}; Path=/; HttpOnly; SameSite=Lax");
            return answer_unread(
                &mut client,
                &head,
                303,
                &[("location".into(), path), ("set-cookie".into(), cookie)],
                b"",
            );
        }
        Entry::Refused(why) => {
            let plain = [("content-type".to_owned(), "text/plain; charset=utf-8".to_owned())];
            return answer_unread(&mut client, &head, 403, &plain, why.as_bytes());
        }
    }
    if head.path.starts_with("/_rn/dev") {
        return listen(client, state);
    }
    let backend = lock(state).backend;
    let Some(mut upstream) = backend.and_then(|address| net::connect(address).ok()) else {
        let error = lock(state).error.clone();
        let text = error.unwrap_or_else(|| "The server is starting…".to_owned());
        let body = format!(
            "<!doctype html><title>Building</title><pre>{}</pre><p>This page reloads when the server is back.</p>",
            text.replace('&', "&amp;").replace('<', "&lt;")
        );
        return answer_unread(
            &mut client,
            &head,
            503,
            &[
                ("content-type".into(), "text/html; charset=utf-8".into()),
                ("refresh".into(), "1".into()),
            ],
            body.as_bytes(),
        );
    };
    // One request per connection: the proxy reads only a connection's first
    // request, so a kept-alive one would carry the next (`/_rn/dev`, say)
    // past it to the server.
    if upstream.write_all(&close_after(&head.bytes)).is_ok() {
        net::tunnel(&client, &upstream);
    }
}

/// Tells a new page `start`, which build runs and what is broken, then whatever
/// changed while it was being told, outside the lock. A page of another build,
/// one that ended before the page listened, reloads by that. The state is returned still locked
/// once the page knows it, so that no news falls between the last thing told
/// and the page's place among the listeners. `None` when `tell` fails.
fn catch_up(
    state: &Mutex<DevState>,
    start: String,
    mut tell: impl FnMut(&str) -> bool,
) -> Option<MutexGuard<'_, DevState>> {
    let (mut text, mut known) = (start, None);
    loop {
        let now = lock(state);
        if known == Some(now.news) {
            return Some(now);
        }
        if known.is_none() {
            text.push_str(&event("ready", &now.build));
        }
        if let Some(error) = &now.error {
            text.push_str(&event("error", error));
        } else if known.is_some() {
            text.push_str(&event("reload", &now.build));
        }
        known = Some(now.news);
        drop(now);
        if !tell(&text) {
            return None;
        }
        text.clear();
    }
}

/// Keeps `client` among the pages told of each rebuild.
fn listen(client: PacedStream, state: &Mutex<DevState>) {
    let start =
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n"
            .to_owned();
    // An event is a few bytes: a page that has no room for one is gone.
    let Ok(mut client) = client.at_pace(NEWS_WITHIN, NEWS_RATE) else { return };
    let told = catch_up(state, start, |text| client.write_all(text.as_bytes()).is_ok());
    if let Some(mut state) = told {
        if state.listeners.len() >= LISTENERS {
            state.listeners.remove(0);
        }
        state.listeners.push(client);
    }
}

fn free_address() -> Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(io("find a free port"))?;
    listener.local_addr().map_err(io("find a free port"))
}

/// Starts the server that was built, and waits until it answers: the process,
/// where it listens, and what this start of it is called.
///
/// # Errors
///
/// It could not be started, or exited (or said nothing) instead of
/// listening; nothing is left running.
fn start_server(project: &Project) -> Result<(Child, SocketAddr, String)> {
    let backend = free_address()?;
    // The runtime knows such a name by its first four letters.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let build = format!("dev-{:x}", now.as_nanos());
    let target = cargo::target_dir(&project.root)?;
    let executable = target.join("debug").join(format!(
        "{}{}",
        project.config.app.name,
        std::env::consts::EXE_SUFFIX
    ));
    // A copy runs, so the next build can replace the executable (Windows
    // will not overwrite a running one). The last copy has been stopped.
    let running = target.join("web/dev").join(executable.file_name().unwrap_or_default());
    std::fs::create_dir_all(target.join("web/dev")).map_err(io("create target/web/dev"))?;
    crate::files::copy(&executable, &running)?;
    let mut server = Command::new(&running)
        .current_dir(&project.root)
        .env("RUSTNATIVE_WEB_ADDR", backend.to_string())
        .env("RUSTNATIVE_DEV", "1")
        .env("RUSTNATIVE_DEV_BUILD", &build)
        .env("RUSTNATIVE_WASM_DIR", target.join("web/wasm"))
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(io(format!("start {}", executable.display())))?;
    match wait_listening(&mut server, backend) {
        Ok(()) => Ok((server, backend, build)),
        Err(why) => {
            stop_server(server);
            Err(Error::Usage(why))
        }
    }
}

fn stop_server(mut server: Child) {
    #[expect(clippy::let_underscore_must_use, reason = "the child may already have exited")]
    let _ = server.kill();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "only reaps the child; its exit status is not needed here"
    )]
    let _ = server.wait();
}

fn build_for_dev(project: &Project) -> std::result::Result<(), String> {
    build_subtrees(project).map_err(|error| error.to_string())?;
    let output = cargo_in(&project.root)
        .args(["build", "--message-format", "short"])
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stderr);
    let errors: Vec<&str> =
        text.lines().filter(|line| line.contains("error") || line.contains("-->")).collect();
    // Cargo itself can fail without such a line: then all it said.
    let errors = if errors.is_empty() { text.trim().to_owned() } else { errors.join("\n") };
    Err(format!("the build failed\n{errors}"))
}

fn wait_listening(server: &mut Child, address: SocketAddr) -> std::result::Result<(), String> {
    const WITHIN: Duration = Duration::from_secs(60);
    let started = Instant::now();
    while started.elapsed() < WITHIN {
        if let Ok(Some(status)) = server.try_wait() {
            return Err(format!("the server exited as it started ({status})"));
        }
        if TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("the server was not listening on {address} after {}s", WITHIN.as_secs()))
}

/// `rustnative dev web`: the server behind a development proxy at the
/// project's address, rebuilt and restarted on every save; open pages
/// reload with their islands' state, or show the build's errors.
///
/// # Errors
///
/// The proxy's address could not be bound; with `once`, the build or the
/// server's start failed.
pub fn dev(project: &Project, once: bool) -> Result<()> {
    let public: SocketAddr = address(project).parse().map_err(|_| {
        Error::Usage(format!("[web] address {:?} is not an address", address(project)))
    })?;
    let listener = TcpListener::bind(public).map_err(io(format!("listen on {public}")))?;
    let state = Arc::new(Mutex::new(DevState::default()));
    let gate = Gate::new(public)?;
    match &gate.token {
        None => println!("dev: http://{public}"),
        // Reached from other machines, so only by those given the token.
        Some(token) => println!("dev: http://{public}/?{TOKEN}={token}"),
    }
    {
        let state = Arc::clone(&state);
        std::thread::spawn(move || {
            net::serve(&listener, None, |client| proxy(client, &state, &gate));
        });
    }
    let mut server: Option<Child> = None;
    let mut watch = Watch::new(project, Builds::Application);
    loop {
        let outcome = build_for_dev(project).and_then(|()| {
            if let Some(old) = server.take() {
                stop_server(old);
            }
            start_server(project).map_err(|error| error.to_string())
        });
        let failed = match outcome {
            Ok((child, backend, build)) => {
                server = Some(child);
                now_running(&state, backend, &build);
                println!("dev: running");
                None
            }
            Err(error) => {
                now_broken(&state, &error, server.is_none());
                Some(error)
            }
        };
        if once {
            if let Some(server) = server {
                stop_server(server);
            }
            return failed.map_or(Ok(()), |error| Err(Error::Usage(error)));
        }
        loop {
            std::thread::sleep(Duration::from_millis(300));
            if let Some(Ok(Some(status))) = server.as_mut().map(Child::try_wait) {
                server = None;
                now_broken(&state, &format!("the server exited ({status})"), true);
            }
            if watch.saved().is_some() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;
    use crate::net::tests::pair;

    const RULES: &str = "/*\n  Content-Security-Policy: default-src 'self'\n  X-Frame-Options: DENY\n\n/_rn/*\n  Cache-Control: public, max-age=31536000, immutable\n\n/_rn/sw.js\n  ! Cache-Control\n  Cache-Control: no-cache\n\n/game\n  ! Content-Security-Policy\n  Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'\n";

    #[test]
    fn a_forwarded_request_closes_its_connection() {
        let head = b"GET / HTTP/1.1\r\nHost: x\r\nConnection: keep-alive\r\n\r\n";
        assert_eq!(
            String::from_utf8(close_after(head)).unwrap(),
            "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        );
    }

    fn head(text: &str) -> Head {
        let path = text.split_whitespace().nth(1).unwrap().to_owned();
        Head { bytes: format!("{}\r\n\r\n", text.replace('\n', "\r\n")).into_bytes(), path }
    }

    // L10-F18, E5: a page elsewhere cannot use the developer's browser to
    // read the application (DNS rebinding), nor open a socket to it.
    #[test]
    fn the_development_proxy_answers_its_own_pages_only() {
        let gate = Gate { token: None };
        let open = |text: &str| gate.admit(&head(text)) == Entry::Open;
        assert!(open("GET / HTTP/1.1\nHost: localhost:3000"));
        assert!(open("GET / HTTP/1.1\nHost: [::1]:3000"));
        assert!(!open("GET / HTTP/1.1\nHost: evil.example:3000"));
        assert!(!open("GET / HTTP/1.1"), "no host");
        assert!(!open("GET / HTTP/1.1\nHost: localhost\nHost: evil.example"), "two hosts");
        let socket = "GET /live HTTP/1.1\nHost: localhost:3000\nUpgrade: websocket\nOrigin: ";
        assert!(open(&format!("{socket}http://localhost:3000")));
        assert!(!open(&format!("{socket}http://evil.example")));
        assert!(!open(&format!("{socket}http://localhost:4000")), "another application's page");
        assert!(!open(&format!("{socket}null")));
        assert!(!open("GET /_rn/dev HTTP/1.1\nHost: localhost\nOrigin: http://evil.example"));
    }

    // E5: an address other machines reach asks for the token.
    #[test]
    fn a_visitor_from_another_machine_needs_the_token() {
        let gate = Gate::new("0.0.0.0:3000".parse().unwrap()).unwrap();
        let token = gate.token.clone().unwrap();
        let admit = |text: String| gate.admit(&head(&text));
        let host = "Host: 192.168.1.20:3000";
        assert!(matches!(admit(format!("GET / HTTP/1.1\n{host}")), Entry::Refused(_)));
        assert!(matches!(admit("GET / HTTP/1.1\nHost: localhost".into()), Entry::Refused(_)));
        assert!(matches!(admit(format!("GET /?rn-dev=x HTTP/1.1\n{host}")), Entry::Refused(_)));
        assert_eq!(
            admit(format!("GET //evil.example?rn-dev={token} HTTP/1.1\n{host}")),
            Entry::Welcome("/evil.example".into())
        );
        let cookie = format!("GET / HTTP/1.1\n{host}\nCookie: a=b; rn-dev={token}");
        assert_eq!(admit(cookie), Entry::Open);
        assert_eq!(Gate::new("127.0.0.1:3000".parse().unwrap()).unwrap().token, None);
    }

    // L10-F23: a tab that stopped reading holds up neither the other pages
    // nor the proxy's state, and is dropped.
    #[test]
    fn a_stalled_page_does_not_hold_the_development_proxy() {
        let state = Arc::new(Mutex::new(DevState::default()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _stalled = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let server = listener.accept().unwrap().0;
        let mut sockets = server.try_clone().unwrap();
        let piece = vec![b'x'; 64 * 1024];
        listen(PacedStream::new(server).unwrap(), &state);
        // On Unix it is the socket's, and this handle's too; on Windows each
        // handle has its own, and what follows shows that there is one.
        let set = sockets.write_timeout().unwrap();
        if cfg!(unix) {
            assert_eq!(set, Some(NEWS_WITHIN), "the others wait no longer than that");
        }
        for _ in 0..20 {
            // Fill the sockets' buffers, a piece at a time: Windows takes one
            // write of any size whole while there is room for its first byte.
            sockets.set_write_timeout(Some(Duration::from_millis(300))).unwrap();
            while sockets.write(&piece).is_ok() {}
            sockets.set_write_timeout(set).unwrap();
            let announcing = {
                let state = Arc::clone(&state);
                std::thread::spawn(move || announce(&state, "reload", ""))
            };
            // The state can be had, with the page taken out of it, while the
            // page is still being written to.
            let mut free = false;
            while !free && !announcing.is_finished() {
                let taken_out = lock(&state).listeners.is_empty();
                std::thread::sleep(Duration::from_millis(50));
                free = taken_out && !announcing.is_finished();
            }
            announcing.join().unwrap();
            if lock(&state).listeners.is_empty() {
                assert!(free, "held while a page is written to");
                return;
            }
            // The system made room again, and the news went into it.
        }
        panic!("the stalled page is not dropped");
    }

    // A page that connected while a build ended was put on the list after
    // the news had gone round, and never heard it. Of one that ended before it
    // connected it hears by the name of what runs (A24).
    #[test]
    fn news_that_comes_while_a_page_connects_reaches_it() {
        let state = Mutex::new(DevState::default());
        now_running(&state, free_address().unwrap(), "dev-1");
        let mut told = Vec::new();
        let listening = catch_up(&state, "start;".to_owned(), |text| {
            told.push(text.to_owned());
            match told.len() {
                1 => now_broken(&state, "a build error", false),
                2 => now_running(&state, free_address().unwrap(), "dev-2"),
                _ => {}
            }
            true
        });
        assert!(listening.is_some());
        drop(listening);
        assert_eq!(
            told,
            [
                "start;".to_owned() + &event("ready", "dev-1"),
                event("error", "a build error"),
                event("reload", "dev-2")
            ]
        );
        now_broken(&state, "the server exited", true);
        let mut told = String::new();
        drop(catch_up(&state, String::new(), |text| {
            told.push_str(text);
            true
        }));
        assert_eq!(told, event("ready", "") + &event("error", "the server exited"));
        assert!(catch_up(&state, String::new(), |_| false).is_none(), "a page that is gone");
    }

    #[test]
    fn only_the_newest_pages_are_kept_after_an_announcement() {
        let (mut pages, listeners): (Vec<_>, Vec<_>) = (0..=LISTENERS).map(|_| pair()).unzip();
        let state = Mutex::new(DevState { listeners, ..DevState::default() });
        announce(&state, "reload", "");
        assert_eq!(lock(&state).listeners.len(), LISTENERS);
        let mut heard = String::new();
        pages[0].read_to_string(&mut heard).unwrap();
        assert_eq!(heard, event("reload", ""), "told, then the longest-open is dropped");
    }

    // L10-F18: a server that exits as it starts is an error to show, not an
    // address to pass requests to.
    #[test]
    fn a_server_that_exits_as_it_starts_is_not_running() {
        let address = free_address().unwrap();
        let mut server = Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let why = wait_listening(&mut server, address).unwrap_err();
        assert!(why.contains("exited"), "{why}");

        let state = Mutex::new(DevState { backend: Some(address), ..DevState::default() });
        now_broken(&state, "a build error", false);
        assert_eq!(lock(&state).backend, Some(address), "the last build still runs");
        now_broken(&state, &why, true);
        assert_eq!(lock(&state).backend, None);
        now_running(&state, address, "dev-1");
        assert_eq!(lock(&state).error, None);
    }

    #[test]
    fn paths_that_leave_the_folder_are_refused() {
        let folder = std::env::temp_dir();
        for path in [
            "/../x",
            "/a/../../x",
            "/..\\x",
            "/a\\..\\..\\x",
            "/C:/x",
            "/x::$DATA",
            "/%2e%2e/x",
            "/%2E%2E%5Cx",
            "/C%3A/x",
            "/x%00",
            "/x%",
            "/x%2",
            "/x%zz",
            "/x%+1",
            "/%ff",
        ] {
            assert_eq!(answer_static(&folder, "", path).0, 400, "{path}");
        }
    }

    #[test]
    fn headers_follow_the_rules_in_order() {
        let page = headers_for(RULES, "/about");
        assert!(page.contains(&("x-frame-options".into(), "DENY".into())));
        assert!(!page.iter().any(|(name, _)| name == "cache-control"));
        let asset = headers_for(RULES, "/_rn/rn.abc.js");
        assert!(
            asset.contains(&("cache-control".into(), "public, max-age=31536000, immutable".into()))
        );
        let worker = headers_for(RULES, "/_rn/sw.js");
        assert_eq!(worker.iter().filter(|(name, _)| name == "cache-control").count(), 1);
        assert!(worker.contains(&("cache-control".into(), "no-cache".into())));
        let game = headers_for(RULES, "/game");
        assert!(
            game.iter().any(|(name, value)| name == "content-security-policy"
                && value.contains("wasm-unsafe-eval"))
        );
    }

    #[test]
    fn the_static_host_serves_an_export_with_its_headers() {
        let folder = std::env::temp_dir().join(format!("rn-static-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("about")).unwrap();
        std::fs::write(folder.join("index.html"), "<p>home</p>").unwrap();
        std::fs::write(folder.join("about/index.html"), "<p>about</p>").unwrap();
        std::fs::write(folder.join("été 1.html"), "<p>summer</p>").unwrap();
        std::fs::write(folder.join("_headers"), RULES).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let root = folder.clone();
        let server = std::thread::spawn(move || serve_static_on(&listener, &root, Some(6)));
        let get = |path: &str| {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).unwrap();
            let mut text = String::new();
            stream.read_to_string(&mut text).unwrap();
            text
        };
        let about = get("/about");
        assert!(about.starts_with("HTTP/1.1 200") && about.contains("<p>about</p>"), "{about}");
        assert!(about.contains("content-security-policy: default-src 'self'"), "{about}");
        assert!(get("/../secret").starts_with("HTTP/1.1 400"));
        assert!(get("/missing").starts_with("HTTP/1.1 404"));
        // L10-F3: a browser sends a name like this one percent-encoded.
        assert!(get("/%C3%A9t%C3%A9%201.html").contains("<p>summer</p>"));
        assert!(get("/").contains("<p>home</p>"));
        // L10-F3: one that sends a body, which nothing here reads, still
        // gets the answer and not a reset connection.
        let mut stream = TcpStream::connect(address).unwrap();
        let body = vec![b'x'; 8 << 20];
        let head = format!("POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n", body.len());
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        drop(stream);
        server.join().unwrap().unwrap();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&folder);
    }
}

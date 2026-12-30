//! `rustnative dev`: the development loop (`PLAN.md` Milestone 43).
//!
//! The loop builds the application and runs it with inspection on
//! (`RUSTNATIVE_INSPECT`) and in development mode (`RUSTNATIVE_DEV`). It then
//! watches the project and handles each save one of two ways, and says which:
//!
//! - **A token-only `app.css` change** (the values of `@theme` tokens) goes
//!   to the running application, which re-resolves its style. Tokens are
//!   references, not constants (Milestone 58), so nothing is rebuilt.
//! - **Anything else** is rebuilt: Rust, `.rsx`, a utility added or
//!   removed, `Cargo.toml`, `build.rs`, `rustnative.toml`. (A change to
//!   `locales/*.ftl` alone replaces those catalogues in the running
//!   application instead, through inspection's `SetCatalogue`.) If the build
//!   fails, the running application stays and the errors are shown. If it
//!   succeeds:
//!   1. every inspectable component's state is read from the running
//!      application;
//!   2. the application is closed as a person would close it, so persisted
//!      state is flushed and the window's placement saved;
//!   3. the new build is started;
//!   4. the state is written back through each component's
//!      `Component::edit`.
//!
//!   The developer stays where they were. How long this took is printed.
//!
//! With `--remote <addr>` the application runs on another machine, under
//! `rustnative dev-agent`: each build is sent to the agent, which starts
//! it; the state is read and restored over the same inspection protocol,
//! which the agent passes on. The token and the executable are sent as they
//! are, so both ends are loopback addresses, and the way between two
//! machines is an SSH forwarding of that one port.
//!
//! The declared development resources (`[resources]`) are provisioned under
//! `target/rustnative-dev/resources` when absent, and passed to the
//! application.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use rustnative_core::inspect::{Endpoint, Reply, Request, published_endpoint, send_request};
use rustnative_core::pace::PacedStream;
use rustnative_core::secret;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ResourceKind;
use crate::error::{Error, Result};
use crate::net;
use crate::project::Project;
use crate::toolchain::cargo;

/// How long a started application has to publish its inspection endpoint.
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// How often the project is looked at.
const POLL: Duration = Duration::from_millis(250);

/// Whether the application shares this terminal (`rustnative dev tui`):
/// then the loop writes nothing to it while the application runs, and its
/// messages and the build's output go to `target/rustnative-dev/dev.log`.
static TERMINAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn terminal_mode() -> bool {
    TERMINAL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Where the loop writes while a terminal application owns the terminal.
fn log_path(project: &Project) -> PathBuf {
    project.root.join("target").join("rustnative-dev").join("dev.log")
}

/// Reports `message`: on the terminal, or to the log while a terminal
/// application owns it.
fn say(project: &Project, message: &str) {
    if terminal_mode() {
        let path = log_path(project);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a log that cannot be opened is skipped; development goes on"
        )]
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a log that cannot be opened is skipped; development goes on"
            )]
            let _ = writeln!(file, "{message}");
        }
    } else {
        println!("{message}");
    }
}

/// Where the application runs.
#[derive(Debug, Clone)]
pub struct Remote {
    /// The agent's address: a loopback one ([`net::loopback_only`]).
    pub addr: SocketAddr,
    /// The token the agent printed.
    pub token: String,
}

/// What one save needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Only `@theme` token values changed: re-resolve, no rebuild.
    Theme,
    /// Only catalogue files (`locales/*.ftl`) changed: replace them in the
    /// running application, no rebuild (Milestone 46).
    Catalogues,
    /// Anything else: rebuild and restart.
    Rebuild,
}

/// `app.css`'s shape: everything that decides what the build generates.
/// Token values are left out of it, unless the theme is `inline`, whose
/// values are folded in at build time.
fn shape(css: &str) -> Option<Vec<String>> {
    let sheet = rustnative_style::sheet::parse(css).ok()?;
    Some(
        sheet
            .items
            .iter()
            .map(|item| match item {
                rustnative_style::sheet::Item::Theme { inline: false, tokens } => {
                    let names: Vec<&str> = tokens.iter().map(|token| token.name.as_str()).collect();
                    format!("theme {names:?}")
                }
                other => format!("{other:?}"),
            })
            .collect(),
    )
}

/// Whether going from `old` to `new` changes only token values.
#[must_use]
pub fn token_only(old: &str, new: &str) -> bool {
    old != new && matches!((shape(old), shape(new)), (Some(old), Some(new)) if old == new)
}

/// What the saves in `changed` need, given the style file `style` before
/// and after.
#[must_use]
pub fn classify(
    changed: &[PathBuf],
    style: &Path,
    old_css: Option<&str>,
    new_css: Option<&str>,
) -> Change {
    let catalogue = |path: &PathBuf| {
        path.extension().is_some_and(|extension| extension == "ftl")
            && path.parent().and_then(Path::file_name).is_some_and(|folder| folder == "locales")
    };
    if !changed.is_empty() && changed.iter().all(catalogue) {
        return Change::Catalogues;
    }
    let only_css = !changed.is_empty() && changed.iter().all(|path| path == style);
    match (only_css, old_css, new_css) {
        (true, Some(old), Some(new)) if token_only(old, new) => Change::Theme,
        _ => Change::Rebuild,
    }
}

/// The project's style file, where its build reads it (`[style] file`). A
/// `rustnative.toml` that does not parse is a save away from being mended,
/// and the build says what is wrong with it.
fn style_path(root: &Path) -> PathBuf {
    rustnative_build::styles::style_path(root).unwrap_or_else(|_| root.join("app.css"))
}

/// The files the loop watches, with when each last changed: linked files
/// and folders too.
fn walk(directory: &Path, into: &mut BTreeMap<PathBuf, SystemTime>) {
    walk_into(directory, into, &mut BTreeSet::new());
}

/// [`walk`], where `followed` is each folder a link has led to: a second
/// link to it is not followed, nor is one to a folder it is itself in, so a
/// circle of links ends.
fn walk_into(
    directory: &Path,
    into: &mut BTreeMap<PathBuf, SystemTime>,
    followed: &mut BTreeSet<PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let linked = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        let found = if linked { std::fs::metadata(&path) } else { entry.metadata() };
        let Ok(found) = found else { continue };
        if !found.is_dir() {
            if let Ok(modified) = found.modified() {
                into.insert(path, modified);
            }
        } else if !linked || leads_elsewhere(directory, &path, followed) {
            walk_into(&path, into, followed);
        }
    }
}

/// Whether the link `link` in `directory` leads to a folder that is not
/// above it, and that no link has led to before.
fn leads_elsewhere(directory: &Path, link: &Path, followed: &mut BTreeSet<PathBuf>) -> bool {
    let (Ok(here), Ok(target)) =
        (crate::files::canonical(directory), crate::files::canonical(link))
    else {
        return false;
    };
    !here.starts_with(&target) && followed.insert(target)
}

pub(crate) fn scan(root: &Path) -> BTreeMap<PathBuf, SystemTime> {
    let mut files = BTreeMap::new();
    for folder in ["src", "locales"] {
        walk(&root.join(folder), &mut files);
    }
    let named = ["Cargo.toml", "build.rs", crate::config::FILE_NAME].map(|file| root.join(file));
    for path in named.into_iter().chain([style_path(root)]) {
        if let Ok(modified) = std::fs::metadata(&path).and_then(|meta| meta.modified()) {
            files.insert(path, modified);
        }
    }
    files
}

pub(crate) fn changed(
    before: &BTreeMap<PathBuf, SystemTime>,
    after: &BTreeMap<PathBuf, SystemTime>,
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = after
        .iter()
        .filter(|(path, modified)| before.get(*path) != Some(*modified))
        .map(|(path, _)| path.clone())
        .collect();
    paths.extend(before.keys().filter(|path| !after.contains_key(*path)).cloned());
    paths
}

fn executable(project: &Project) -> Result<PathBuf> {
    Ok(cargo::target_dir(&project.root)?.join("debug").join(format!(
        "{}{}",
        project.config.app.name,
        std::env::consts::EXE_SUFFIX
    )))
}

/// The resources the project declares, provisioned: `(name, path)`.
///
/// # Errors
///
/// A seed cannot be read, or its copy written.
pub fn provision(project: &Project) -> Result<Vec<(String, PathBuf)>> {
    let base = project.root.join("target").join("rustnative-dev").join("resources");
    let mut provisioned = Vec::new();
    for (name, resource) in &project.config.resources {
        let path = base.join(name);
        if !path.exists() {
            let io = |cause| Error::Io { what: format!("provision resource `{name}`"), cause };
            match (resource.kind, &resource.seed) {
                (ResourceKind::Directory, None) => std::fs::create_dir_all(&path).map_err(io)?,
                (ResourceKind::Directory, Some(seed)) => {
                    crate::files::copy_tree(seed, &path)?;
                }
                (ResourceKind::File, seed) => {
                    std::fs::create_dir_all(&base).map_err(io)?;
                    match seed {
                        Some(seed) => crate::files::copy(seed, &path)?,
                        None => crate::files::write(&path, [])?,
                    }
                }
            }
            println!("dev: provisioned resource `{name}` at {}", path.display());
        }
        provisioned.push((name.clone(), path));
    }
    Ok(provisioned)
}

fn resource_env(resources: &[(String, PathBuf)]) -> Vec<(String, String)> {
    resources
        .iter()
        .map(|(name, path)| {
            let variable =
                format!("RUSTNATIVE_RESOURCE_{}", name.to_ascii_uppercase().replace('-', "_"));
            (variable, path.display().to_string())
        })
        .collect()
}

/// Waits for process `pid` to publish its inspection endpoint.
fn wait_for_endpoint(pid: u32, mut exited: impl FnMut() -> Option<String>) -> Result<Endpoint> {
    let unread =
        |cause| Error::Io { what: "read the application's inspection endpoint".into(), cause };
    let started = Instant::now();
    loop {
        let other = match published_endpoint(pid) {
            Ok(Some(endpoint)) => return Ok(endpoint),
            Ok(None) => None,
            // Left by an earlier process of this number, which this one is
            // about to replace; or its own, and stays.
            Err(cause) if cause.kind() == std::io::ErrorKind::InvalidData => Some(cause),
            Err(cause) => return Err(unread(cause)),
        };
        if let Some(status) = exited() {
            return Err(Error::Usage(format!(
                "the application exited before it started ({status})"
            )));
        }
        if started.elapsed() > START_TIMEOUT {
            if let Some(cause) = other {
                return Err(unread(cause));
            }
            return Err(Error::Usage(format!(
                "the application did not start within {}s",
                START_TIMEOUT.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn ask(endpoint: &Endpoint, request: &Request) -> Result<Value> {
    match send_request(endpoint, request)
        .map_err(|cause| Error::Io { what: "talk to the running application".into(), cause })?
    {
        Reply::Ok(value) => Ok(value),
        Reply::Error(message) => Err(Error::Usage(format!("the application says: {message}"))),
    }
}

/// Whether an application is there at `endpoint`. One that is only slow to
/// answer is.
fn answers(endpoint: &Endpoint) -> bool {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    send_request(endpoint, &Request::Hello)
        .map_or_else(|error| matches!(error.kind(), TimedOut | WouldBlock), |_| true)
}

/// Every inspectable component's state, by key path.
fn snapshot(endpoint: &Endpoint) -> BTreeMap<String, Value> {
    ask(endpoint, &Request::Components { window: None })
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|component| {
            let state = component.get("state").filter(|state| !state.is_null())?.clone();
            Some((component.get("path")?.as_str()?.to_owned(), state))
        })
        .collect()
}

/// Writes `states` back, field by field. Returns `(restored, refused)`.
fn restore(endpoint: &Endpoint, states: &BTreeMap<String, Value>) -> (usize, usize) {
    let (mut restored, mut refused) = (0, 0);
    for (path, state) in states {
        let Some(fields) = state.as_object() else { continue };
        for (field, value) in fields {
            let request = Request::SetState {
                path: path.clone(),
                field: field.clone(),
                value: value.clone(),
                window: None,
            };
            if ask(endpoint, &request).is_ok() { restored += 1 } else { refused += 1 }
        }
    }
    (restored, refused)
}

/// Where the application runs, and how to start and stop it there.
enum Host {
    Local {
        child: Option<Child>,
        resources: Vec<(String, String)>,
    },
    Remote {
        remote: Remote,
        /// Where the application's inspection is reached here, once one has
        /// been started.
        relay: Option<Relay>,
    },
    /// The attached Android device: the APK reinstalled and the activity
    /// restarted with the inspector attached.
    Android {
        apk: PathBuf,
    },
}

impl Host {
    /// Builds what [`Self::start`] runs.
    fn build(&mut self, project: &Project) -> Result<Duration> {
        let Self::Android { apk } = self else { return build(project) };
        let started = Instant::now();
        let toolchain = crate::package::android::toolchain()?;
        let abis =
            crate::package::android::adb(&toolchain, &["shell", "getprop", "ro.product.cpu.abi"])
                .map(|abi| vec![abi.trim().to_owned()])
                .unwrap_or_default();
        let options = crate::package::android::Options {
            abis,
            ..crate::package::android::Options::default()
        };
        *apk = crate::package::android::build(&project.root, &project.config, &options)?;
        Ok(started.elapsed())
    }

    fn start(&mut self, executable: &Path) -> Result<Endpoint> {
        match self {
            Self::Local { child, resources } => {
                // A copy runs, so the next build can replace the executable
                // (Windows will not overwrite a running one).
                let running = executable
                    .parent()
                    .and_then(Path::parent)
                    .map_or_else(PathBuf::new, Path::to_path_buf)
                    .join("rustnative-dev")
                    .join(executable.file_name().unwrap_or_default());
                std::fs::create_dir_all(running.parent().unwrap_or(Path::new(".")))
                    .map_err(|cause| Error::Io { what: "create rustnative-dev".into(), cause })?;
                crate::files::copy(executable, &running)?;
                let mut process = Command::new(&running)
                    .env(rustnative_core::inspect::INSPECT_VARIABLE, "1")
                    .env(rustnative_core::dev::DEV_VARIABLE, "1")
                    .envs(resources.iter().map(|(key, value)| (key.as_str(), value.as_str())))
                    .spawn()
                    .map_err(|cause| Error::Io {
                        what: format!("start {}", running.display()),
                        cause,
                    })?;
                let pid = process.id();
                let endpoint = wait_for_endpoint(pid, || {
                    process.try_wait().ok().flatten().map(|status| status.to_string())
                });
                match endpoint {
                    Ok(endpoint) => {
                        *child = Some(process);
                        Ok(endpoint)
                    }
                    // Not one the loop can talk to, so not one to leave
                    // running beside the next.
                    Err(error) => {
                        end(&mut process);
                        Err(error)
                    }
                }
            }
            Self::Android { apk } => {
                let toolchain = crate::package::android::toolchain()?;
                crate::package::android::install(&toolchain, apk)?;
                let here = std::env::current_dir().map_err(|cause| Error::Io {
                    what: "find the current directory".into(),
                    cause,
                })?;
                let project = Project::find(&here)?;
                let component = format!(
                    "{}/dev.rustnative.android.RnActivity",
                    crate::package::android::application_id(&project.config, false)?
                );
                crate::package::android::adb(
                    &toolchain,
                    &[
                        "shell",
                        "am",
                        "start",
                        "-W",
                        "-n",
                        &component,
                        "--es",
                        "dev.rustnative.inspect",
                        "1",
                    ],
                )?;
                // The endpoint file is rewritten as the application starts;
                // it is current once it answers.
                let started = Instant::now();
                loop {
                    if let Ok(endpoint) = crate::inspect::android_endpoint() {
                        if ask(&endpoint, &Request::Hello).is_ok() {
                            return Ok(endpoint);
                        }
                    }
                    if started.elapsed() > Duration::from_secs(30) {
                        return Err(Error::Usage(
                            "the application on the device did not start inspectable".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            Self::Remote { remote, relay } => {
                let reply = deploy(remote, executable, &[])?;
                let endpoint = reply.endpoint.ok_or_else(|| {
                    Error::Usage(format!(
                        "the application on {} exited before it started ({})",
                        remote.addr,
                        reply
                            .exited
                            .map_or_else(|| "no status".to_owned(), |code| code.to_string())
                    ))
                })?;
                // The application listens on the agent's own loopback: the
                // agent passes its inspection on, over the one port that
                // reaches the agent.
                let relay = match relay {
                    Some(relay) => relay,
                    None => relay.insert(Relay::open(remote.clone())?),
                };
                relay.port.store(endpoint.addr.port(), Ordering::Relaxed);
                Ok(Endpoint { addr: relay.addr, ..endpoint })
            }
        }
    }

    /// Whether the application inspected at `endpoint` is still running: a
    /// local one by its process, one elsewhere by whether it answers.
    fn is_running(&mut self, endpoint: &Endpoint) -> bool {
        match self {
            Self::Local { child: Some(child), .. } => matches!(child.try_wait(), Ok(None)),
            _ => answers(endpoint),
        }
    }

    /// Asks the application to close; a local one that does not is ended.
    fn stop(&mut self, endpoint: &Endpoint) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the running application may already have exited"
        )]
        let _ = ask(endpoint, &Request::Quit);
        if matches!(self, Self::Android { .. }) {
            // Quitting finishes the activity, flushing state; the process
            // is then stopped so the next start is a fresh one.
            std::thread::sleep(Duration::from_millis(300));
            if let (Ok(toolchain), Ok(here)) =
                (crate::package::android::toolchain(), std::env::current_dir())
            {
                if let Ok(project) = Project::find(&here) {
                    let Ok(package) =
                        crate::package::android::application_id(&project.config, false)
                    else {
                        return;
                    };
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the application may not be running on the device"
                    )]
                    let _ = crate::package::android::adb(
                        &toolchain,
                        &["shell", "am", "force-stop", &package],
                    );
                }
            }
        }
        if let Self::Local { child: Some(child), .. } = self {
            let started = Instant::now();
            while child.try_wait().ok().flatten().is_none() {
                if started.elapsed() > Duration::from_secs(10) {
                    end(child);
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Ends `child` and reaps it.
fn end(child: &mut Child) {
    #[expect(clippy::let_underscore_must_use, reason = "the child may already have exited")]
    let _ = child.kill();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "only reaps the child; its exit status is not needed here"
    )]
    let _ = child.wait();
}

/// How one restart went.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Restart {
    /// From the save being seen to the state being restored.
    pub total_ms: f64,
    /// The build's share of it.
    pub build_ms: f64,
    /// State fields restored.
    pub restored: usize,
    /// State fields the component does not make editable.
    pub refused: usize,
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

fn build(project: &Project) -> Result<Duration> {
    let started = Instant::now();
    if terminal_mode() {
        // The build's output would draw over the application: it goes to
        // the log, and only its outcome is reported.
        let path = log_path(project);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a log that cannot be opened is skipped; development goes on"
        )]
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|cause| Error::Io { what: format!("open {}", path.display()), cause })?;
        let error_log =
            log.try_clone().map_err(|cause| Error::Io { what: "share the log".into(), cause })?;
        cargo::status(
            cargo::command()
                .current_dir(&project.root)
                .args(["build", "--color", "never"])
                .stdin(std::process::Stdio::null())
                .stdout(log)
                .stderr(error_log),
        )?;
        return Ok(started.elapsed());
    }
    crate::diagnostics::run_cargo(&project.root, &["build".to_owned()], &[])?;
    Ok(started.elapsed())
}

/// What the loop is running.
///
/// An application can end by itself at any moment, so nothing here says
/// that one is running unless it has just been looked at
/// ([`Self::has_ended`]).
struct Live {
    /// Where the last one that started is inspected; `None` once it has
    /// been stopped or seen to have ended.
    endpoint: Option<Endpoint>,
    /// The state of the last one that ran, for the next that starts.
    states: BTreeMap<String, Value>,
}

impl Live {
    fn new(endpoint: Endpoint) -> Self {
        Self { endpoint: Some(endpoint), states: BTreeMap::new() }
    }

    /// Stops what is running, keeping its state, and starts the new build.
    /// If that fails nothing is running, and `self` says so.
    fn replace(
        &mut self,
        stop: impl FnOnce(&Endpoint) -> BTreeMap<String, Value>,
        start: impl FnOnce() -> Result<Endpoint>,
    ) -> Result<&Endpoint> {
        if let Some(old) = self.endpoint.take() {
            self.states = stop(&old);
        }
        Ok(self.endpoint.insert(start()?))
    }

    /// Looks at the application with `is_running`; whether it has ended by
    /// itself since the last look. Its state went with it, and that of the
    /// one before is not its own.
    fn has_ended(&mut self, is_running: impl FnOnce(&Endpoint) -> bool) -> bool {
        let ended = self.endpoint.as_ref().is_some_and(|endpoint| !is_running(endpoint));
        if ended {
            self.endpoint = None;
            self.states.clear();
        }
        ended
    }

    /// What is true of the application after something failed, by looking.
    fn after_failure(&mut self, is_running: impl FnOnce(&Endpoint) -> bool) -> &'static str {
        self.has_ended(is_running);
        if self.endpoint.is_some() {
            "the running application is unchanged"
        } else {
            "nothing is running until a save that starts"
        }
    }
}

/// One rebuild and restart, keeping state.
fn restart(project: &Project, host: &mut Host, live: &mut Live, seen: Instant) -> Result<Restart> {
    let build_time = host.build(project)?;
    let executable = executable(project)?;
    let host = std::cell::RefCell::new(host);
    let endpoint = live
        .replace(
            |old| {
                let states = snapshot(old);
                host.borrow_mut().stop(old);
                states
            },
            || host.borrow_mut().start(&executable),
        )?
        .clone();
    let (restored, refused) = restore(&endpoint, &live.states);
    let restart = Restart {
        total_ms: millis(seen.elapsed()),
        build_ms: millis(build_time),
        restored,
        refused,
    };
    let record = project.root.join("target").join("rustnative-dev");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the restart record only informs the next run; a failure to keep it is not fatal"
    )]
    let _ = std::fs::create_dir_all(&record).map(|()| {
        crate::files::write(
            &record.join("last-restart.json"),
            serde_json::to_vec_pretty(&restart).unwrap_or_default(),
        )
    });
    Ok(restart)
}

/// Runs the loop for the project around `here`. With `once`, it makes one
/// restart after start-up — the application's main file saved again —
/// prints how it went as JSON, closes the application, and returns: what
/// the budget harness measures.
pub fn run(
    here: &Path,
    remote: Option<Remote>,
    android: bool,
    terminal: bool,
    once: bool,
) -> Result<()> {
    let project = Project::find(here)?;
    let mut host = match remote {
        _ if android => Host::Android { apk: PathBuf::new() },
        Some(remote) => Host::Remote { remote, relay: None },
        None => Host::Local { child: None, resources: resource_env(&provision(&project)?) },
    };
    println!("dev: building {}", project.config.app.display_name);
    host.build(&project)?;
    if terminal && !once {
        println!(
            "dev: the application takes this terminal; messages go to {} until it exits",
            log_path(&project).display()
        );
    }
    TERMINAL.store(terminal, std::sync::atomic::Ordering::Relaxed);
    let mut live = Live::new(host.start(&executable(&project)?)?);
    say(&project, "dev: running; watching for changes (Ctrl+C to stop)");

    let outcome = watch(&project, &mut host, &mut live, once);
    if let (true, Some(endpoint)) = (outcome.is_err() || once, &live.endpoint) {
        host.stop(endpoint);
    }
    if terminal {
        TERMINAL.store(false, std::sync::atomic::Ordering::Relaxed);
        println!(
            "dev: the application exited; the loop's messages are in {}",
            log_path(&project).display()
        );
    }
    outcome
}

fn watch(project: &Project, host: &mut Host, live: &mut Live, once: bool) -> Result<()> {
    if once {
        let main = ["src/lib.rs", "src/main.rs"]
            .iter()
            .map(|file| project.root.join(file))
            .find(|path| path.is_file())
            .ok_or_else(|| Error::Usage("the project has no src/lib.rs or src/main.rs".into()))?;
        // As newly saved as Cargo can tell, and the file itself untouched.
        std::fs::File::options()
            .write(true)
            .open(&main)
            .and_then(|file| file.set_modified(SystemTime::now()))
            .map_err(|cause| Error::Io { what: format!("touch {}", main.display()), cause })?;
        let outcome = restart(project, host, live, Instant::now())?;
        println!("{}", serde_json::to_string(&outcome).unwrap_or_default());
        return Ok(());
    }

    let mut css = std::fs::read_to_string(style_path(&project.root)).ok();
    let mut files = scan(&project.root);
    loop {
        std::thread::sleep(POLL);
        // A process here can be looked at each time; one elsewhere is asked
        // over the network, so only when a save needs it.
        let local = matches!(host, Host::Local { .. });
        if local && live.has_ended(|endpoint| host.is_running(endpoint)) {
            // A terminal application the person quit ends the loop: the
            // terminal is theirs again.
            if terminal_mode() {
                return Ok(());
            }
            say(project, "dev: the application has ended; the next save starts it");
        }
        let now = scan(&project.root);
        let paths = changed(&files, &now);
        if paths.is_empty() {
            continue;
        }
        let seen = Instant::now();
        if !local && live.has_ended(|endpoint| host.is_running(endpoint)) {
            say(project, "dev: the application has ended");
        }
        // An editor's save can arrive in pieces.
        std::thread::sleep(Duration::from_millis(100));
        files = scan(&project.root);
        let css_path = style_path(&project.root);
        let new_css = std::fs::read_to_string(&css_path).ok();
        let shown =
            |path: &Path| path.strip_prefix(&project.root).unwrap_or(path).display().to_string();
        let change = classify(&paths, &css_path, css.as_deref(), new_css.as_deref());
        match (change, live.endpoint.as_ref()) {
            (Change::Theme, Some(endpoint)) => {
                let applied = ask(
                    endpoint,
                    &Request::SetStyleFile { css: new_css.clone().unwrap_or_default() },
                );
                match applied {
                    Ok(_) => say(
                        project,
                        &format!(
                            "dev: {} changed token values only — applied live in {:.0} ms, no rebuild",
                            shown(&css_path),
                            millis(seen.elapsed())
                        ),
                    ),
                    Err(error) => {
                        let now = live.after_failure(|endpoint| host.is_running(endpoint));
                        say(
                            project,
                            &format!("dev: the theme could not be applied: {error} — {now}"),
                        );
                    }
                }
            }
            (Change::Catalogues, Some(endpoint)) => {
                let mut failed = false;
                for path in &paths {
                    let locale = path.file_stem().map(|stem| stem.to_string_lossy().into_owned());
                    let (Some(locale), Ok(ftl)) = (locale, std::fs::read_to_string(path)) else {
                        continue;
                    };
                    match ask(endpoint, &Request::SetCatalogue { locale: locale.clone(), ftl }) {
                        Ok(_) => say(
                            project,
                            &format!(
                                "dev: locales/{locale}.ftl changed — applied live in {:.0} ms, no rebuild",
                                millis(seen.elapsed())
                            ),
                        ),
                        Err(error) => {
                            failed = true;
                            say(project, &format!("dev: locales/{locale}.ftl: {error}"));
                        }
                    }
                }
                if failed {
                    let now = live.after_failure(|endpoint| host.is_running(endpoint));
                    say(project, &format!("dev: {now}"));
                }
            }
            // With nothing running there is nothing to change in place.
            _ => {
                let names: Vec<String> = paths.iter().map(|path| shown(path)).collect();
                say(project, &format!("dev: {} changed — rebuilding", names.join(", ")));
                match restart(project, host, live, seen) {
                    Ok(done) => say(
                        project,
                        &format!(
                            "dev: restarted in {:.0} ms (build {:.0} ms); state: {} restored, {} not editable",
                            done.total_ms, done.build_ms, done.restored, done.refused
                        ),
                    ),
                    Err(error) => {
                        let now = live.after_failure(|endpoint| host.is_running(endpoint));
                        say(project, &format!("dev: {error} — {now}"));
                    }
                }
            }
        }
        css = new_css;
    }
}

/// `rustnative test --watch`: runs `command` now and again after every save
/// under `src/` or `tests/`. The project is one crate, so a save affects
/// the whole of it.
///
/// # Errors
///
/// Cargo cannot be run at all.
pub fn watch_tests(project: &Project, command: &[String], env: &[(&str, &str)]) -> Result<()> {
    let files = |root: &Path| {
        let mut files = scan(root);
        walk(&root.join("tests"), &mut files);
        files
    };
    let mut seen = files(&project.root);
    loop {
        match crate::diagnostics::run_cargo(&project.root, command, env) {
            Ok(()) => println!("test: passed — watching for changes (Ctrl+C to stop)"),
            Err(error) => println!("test: {error} — watching for changes (Ctrl+C to stop)"),
        }
        loop {
            std::thread::sleep(POLL);
            let now = files(&project.root);
            if !changed(&seen, &now).is_empty() {
                seen = now;
                break;
            }
        }
    }
}

// ----------------------------------------------------------------------
// The agent
// ----------------------------------------------------------------------

/// The format of what the two ends say to each other, but for the
/// [`READY`] between them: each message names it, for the agent's machine
/// may have another version of this tool.
const AGENT_FORMAT: u64 = 1;

/// `body` as one end sends it to the other.
fn message(body: &impl Serialize) -> String {
    #[derive(Serialize)]
    struct Message<'a, T> {
        format: u64,
        #[serde(flatten)]
        body: &'a T,
    }
    serde_json::to_string(&Message { format: AGENT_FORMAT, body }).unwrap_or_default()
}

/// Refuses a `message` of another format, from `whom`.
fn check_message(whom: &'static str, message: &[u8]) -> std::result::Result<(), String> {
    rustnative_core::format::check(whom, message, AGENT_FORMAT)
        .map_err(|error| format!("{error}: run the same version of rustnative on both machines"))
}

#[derive(Serialize, Deserialize)]
struct Deploy {
    token: String,
    name: String,
    size: u64,
    #[serde(default)]
    args: Vec<String>,
}

/// What the agent answers a deployment with.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Deployed {
    /// The started process.
    pub pid: u32,
    /// Its inspection endpoint, reachable from the developer's machine.
    pub endpoint: Option<Endpoint>,
    /// Its exit code, if it exited before publishing one.
    pub exited: Option<i32>,
    /// Why the deployment failed.
    #[serde(default)]
    pub error: Option<String>,
}

/// A connection to the running application's inspection endpoint, through
/// the agent: after the agent's `{"ready":true}`, the bytes are passed on.
#[derive(Serialize, Deserialize)]
struct Relayed {
    token: String,
    /// The endpoint's port: the one the agent gave with the deployment.
    relay: u16,
}

/// What a connection to the agent asks.
#[derive(Deserialize)]
#[serde(untagged)]
enum Asked {
    Relay(Relayed),
    Deploy(Deploy),
}

const READY: &str = r#"{"ready":true}"#;
/// The longest line either end reads.
const LINE_LIMIT: usize = 1 << 20;
/// The largest executable the agent accepts.
const EXECUTABLE_LIMIT: u64 = 4 << 30;
/// How long an executable may take to arrive.
const EXECUTABLE_WITHIN: Duration = Duration::from_secs(600);

/// Connects to the agent and sends `header`: the connection, once the agent
/// says it is ready for what follows.
fn ask_agent(remote: &Remote, header: &impl Serialize) -> Result<PacedStream> {
    let io = |cause| Error::Io { what: format!("reach the agent at {}", remote.addr), cause };
    let stream = net::connect(remote.addr).map_err(io)?;
    net::write_line(&stream, &message(header)).map_err(io)?;
    // The agent answers the header first — ready, or why not — so a refused
    // deployment is not sent at all.
    let line = agent_line(&stream)?;
    if line.trim() != READY {
        return Err(refusal(&read_deployed(&line)?));
    }
    Ok(stream)
}

/// The agent's next line. Starting an application can take it
/// [`START_TIMEOUT`].
fn agent_line(stream: &PacedStream) -> Result<String> {
    net::read_until(stream, b"\n", LINE_LIMIT, START_TIMEOUT * 2)
        .map(|line| String::from_utf8_lossy(&line).into_owned())
        .ok_or_else(|| Error::Usage("the agent closed the connection without an answer".into()))
}

fn read_deployed(line: &str) -> Result<Deployed> {
    check_message("the agent's answer", line.as_bytes()).map_err(Error::Usage)?;
    serde_json::from_str(line).map_err(|error| {
        // It holds the endpoint's token, which serde may quote.
        let why = rustnative_core::log::json_error(&error);
        Error::Usage(format!("the agent's answer is not readable: {why}"))
    })
}

fn refusal(answer: &Deployed) -> Error {
    Error::Usage(format!("the agent says: {}", answer.error.as_deref().unwrap_or("no")))
}

/// Sends `executable` to the agent at `remote` and has it started with
/// `args`.
///
/// # Errors
///
/// The agent cannot be reached, refuses the token, or cannot start it.
pub fn deploy(remote: &Remote, executable: &Path, args: &[String]) -> Result<Deployed> {
    let bytes = std::fs::read(executable)
        .map_err(|cause| Error::Io { what: format!("read {}", executable.display()), cause })?;
    let header = Deploy {
        token: remote.token.clone(),
        name: executable
            .file_name()
            .map_or_else(|| "app".to_owned(), |name| name.to_string_lossy().into_owned()),
        size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        args: args.to_vec(),
    };
    let mut stream = ask_agent(remote, &header)?;
    stream
        .write_all(&bytes)
        .map_err(|cause| Error::Io { what: format!("deploy to {}", remote.addr), cause })?;
    let deployed = read_deployed(&agent_line(&stream)?)?;
    if deployed.error.is_some() { Err(refusal(&deployed)) } else { Ok(deployed) }
}

/// The remote application's inspection endpoint, as an address on this
/// machine: each connection to it is passed through the agent.
struct Relay {
    addr: SocketAddr,
    /// The endpoint's port on the agent's machine, new with each start.
    port: Arc<AtomicU16>,
}

impl Relay {
    fn open(remote: Remote) -> Result<Self> {
        let io = |cause| Error::Io { what: "listen for the remote application".into(), cause };
        let listener = TcpListener::bind("127.0.0.1:0").map_err(io)?;
        let addr = listener.local_addr().map_err(io)?;
        let port = Arc::new(AtomicU16::new(0));
        let current = Arc::clone(&port);
        std::thread::spawn(move || {
            net::serve(&listener, None, |client| {
                let header =
                    Relayed { token: remote.token.clone(), relay: current.load(Ordering::Relaxed) };
                // Refused or gone: the client sees its connection close.
                if let Ok(agent) = ask_agent(&remote, &header) {
                    net::tunnel(&client, &agent);
                }
            });
        });
        Ok(Self { addr, port })
    }
}

/// Runs the agent on `listen`: receives builds, starts them, and passes on
/// connections to their inspection endpoints. It runs what a token holder
/// sends it, and the token is sent as it is, so it listens on loopback only
/// and prints the token once. Builds are written to `rustnative-dev-agent`
/// in this user's own directory ([`secret::user_directory`]), never the
/// shared temporary directory.
///
/// # Errors
///
/// The address is not a loopback one, or cannot be bound.
pub fn agent(listen: SocketAddr, max_deployments: Option<usize>) -> Result<()> {
    net::loopback_only(listen, "--listen")?;
    let listener = TcpListener::bind(listen)
        .map_err(|cause| Error::Io { what: format!("listen on {listen}"), cause })?;
    let addr = listener
        .local_addr()
        .map_err(|cause| Error::Io { what: "read the agent's address".into(), cause })?;
    let token = rustnative_core::inspect::new_token()
        .map_err(|cause| Error::Io { what: "generate the agent's token".into(), cause })?;
    println!("rustnative dev-agent listening on {addr} token {token}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a prompt that cannot be flushed to the terminal is not worth failing the command for"
    )]
    let _ = std::io::stdout().flush();
    let agent = Arc::new(Agent {
        token,
        folder: secret::user_directory("rustnative-dev-agent"),
        running: Mutex::new(None),
    });
    let (answered, deployments) = std::sync::mpsc::channel();
    let serving = Arc::clone(&agent);
    // Its own thread: this one returns after the last deployment, whatever
    // connections are open.
    std::thread::spawn(move || {
        net::serve(&listener, None, |stream| {
            if serving.answer(&stream) == Answered::Deployment {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "no one is counting once the agent is stopping"
                )]
                let _ = answered.send(());
            }
        });
    });
    match max_deployments {
        Some(max) => deployments.iter().take(max).for_each(drop),
        None => deployments.iter().for_each(drop),
    }
    if let Some(running) = agent.running().take() {
        running.stop();
    }
    Ok(())
}

/// The deployment the agent last started, and the file it ran.
struct Running {
    child: Child,
    path: PathBuf,
    /// Where it is inspected.
    endpoint: Option<Endpoint>,
}

impl Running {
    fn stop(mut self) {
        end(&mut self.child);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "there is no caller to tell; a copied executable left in the user's own folder is a stray, not a loss"
        )]
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What a connection to the agent was.
#[derive(Debug, PartialEq, Eq)]
enum Answered {
    /// A deployment, run or refused.
    Deployment,
    /// Anything else.
    Other,
}

struct Agent {
    token: String,
    folder: PathBuf,
    /// Held while a deployment is started, never while one is received.
    running: Mutex<Option<Running>>,
}

impl Agent {
    fn running(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answer(&self, stream: &PacedStream) -> Answered {
        let Some(line) = net::read_until(stream, b"\n", LINE_LIMIT, net::HEAD_WITHIN) else {
            return Answered::Other;
        };
        let asked = check_message("what was sent to it", &line).and_then(|()| {
            serde_json::from_slice::<Asked>(&line)
                .map_err(|_| "the header is not a deployment".to_owned())
        });
        let (kind, outcome) = match asked {
            Ok(Asked::Relay(asked)) => (Answered::Other, self.relay(stream, &asked)),
            Ok(Asked::Deploy(header)) => {
                (Answered::Deployment, self.deploy(stream, &header).map(Some))
            }
            Err(error) => (Answered::Other, Err(error)),
        };
        let reply = match outcome {
            Ok(None) => return kind,
            Ok(Some(deployed)) => deployed,
            Err(error) => Deployed { pid: 0, endpoint: None, exited: None, error: Some(error) },
        };
        if net::write_line(stream, &message(&reply)).is_err() {
            rustnative_core::log::error("warning: the connection closed before it was answered");
        }
        kind
    }

    fn knows(&self, token: &str) -> std::result::Result<(), String> {
        if secret::constant_time_eq(token.as_bytes(), self.token.as_bytes()) {
            Ok(())
        } else {
            Err("wrong token".into())
        }
    }

    /// Passes `stream` on to the running application's inspection endpoint,
    /// and to nothing else on this machine.
    fn relay(
        &self,
        stream: &PacedStream,
        asked: &Relayed,
    ) -> std::result::Result<Option<Deployed>, String> {
        self.knows(&asked.token)?;
        let endpoint = self.running().as_ref().and_then(|running| running.endpoint.clone());
        let addr = endpoint
            .map(|endpoint| endpoint.addr)
            .filter(|addr| addr.port() == asked.relay)
            .ok_or("no application is running there")?;
        let application =
            net::connect(addr).map_err(|error| format!("cannot reach the application: {error}"))?;
        net::write_line(stream, READY).map_err(|error| error.to_string())?;
        net::tunnel(stream, &application);
        Ok(None)
    }

    fn deploy(
        &self,
        stream: &PacedStream,
        header: &Deploy,
    ) -> std::result::Result<Deployed, String> {
        self.knows(&header.token)?;
        if header.size > EXECUTABLE_LIMIT {
            return Err("too large".into());
        }
        net::write_line(stream, READY).map_err(|_| "the connection closed")?;
        let bytes = net::read_body(stream, header.size, EXECUTABLE_WITHIN)
            .ok_or("the executable was cut short")?;
        // Only a file name: the agent writes nowhere but its own folder.
        let name = Path::new(&header.name).file_name().ok_or("no executable name")?;
        let mut running = self.running();
        if let Some(previous) = running.take() {
            previous.stop();
        }
        // The folder is this user's alone (refused otherwise), and the file
        // is new under a name nobody can predict: created, never opened, so
        // no file or link another user put there is written through or run.
        secret::private_directory(&self.folder)
            .map_err(|error| format!("cannot use {}: {error}", self.folder.display()))?;
        let unique = rustnative_core::inspect::new_token()
            .map_err(|error| format!("cannot name the executable: {error}"))?;
        let path = self.folder.join(format!("{unique}-{}", name.to_string_lossy()));
        // Owner-only and runnable where the file system has an execute bit;
        // closed before it is started.
        let started = secret::create_private_executable(&path)
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|error| format!("cannot write {}: {error}", path.display()))
            .and_then(|()| {
                Command::new(&path)
                    .args(&header.args)
                    .env(rustnative_core::inspect::INSPECT_VARIABLE, "1")
                    .env(rustnative_core::dev::DEV_VARIABLE, "1")
                    .spawn()
                    .map_err(|error| format!("cannot start {}: {error}", path.display()))
            });
        let mut child = match started {
            Ok(child) => child,
            Err(error) => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the error being handled is returned; a partial copy left in the user's own folder is a stray, not a loss"
                )]
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        };
        let pid = child.id();
        let mut exited = None;
        let endpoint = wait_for_endpoint(pid, || {
            child.try_wait().ok().flatten().map(|status| {
                exited = status.code();
                status.to_string()
            })
        })
        .ok();
        *running = Some(Running { child, path, endpoint: endpoint.clone() });
        Ok(Deployed { pid, endpoint, exited, error: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // U46's rule: what did not decode is not quoted.
    #[test]
    fn an_unreadable_answer_of_the_agent_is_not_quoted() {
        let answer = r#"{"format":1,"pid":"throwaway token","endpoint":null}"#;
        let error = read_deployed(answer).unwrap_err();
        let error = error.to_string();
        assert!(!error.contains("throwaway"), "{error}");
        assert!(error.contains("Data error at line 1"), "{error}");
    }

    // A program that was killed leaves its file, and its number is given to
    // another one.
    #[test]
    fn an_endpoint_of_another_format_is_waited_out() {
        // No process has this number.
        let pid = u32::MAX - 1;
        let directory = rustnative_core::inspect::endpoint_directory();
        rustnative_core::secret::private_directory(&directory).unwrap();
        let path = directory.join(format!("{pid}.json"));
        let addr = ([127, 0, 0, 1], 1).into();
        let new = Endpoint { addr, token: "new".to_owned(), pid };
        std::fs::write(&path, r#"{"addr":"127.0.0.1:1","token":"old","pid":1}"#).unwrap();
        let found = wait_for_endpoint(pid, || {
            std::fs::write(&path, new.to_file().unwrap()).unwrap();
            None
        });
        std::fs::remove_file(&path).unwrap();
        assert_eq!(found.unwrap(), new);
    }

    // OWED Task 1.9: the agent's machine may have another version of the tool.
    #[test]
    fn the_two_ends_name_their_format_and_refuse_another() {
        let refused = Deployed { pid: 0, endpoint: None, exited: None, error: Some("no".into()) };
        let line = message(&refused);
        assert!(line.starts_with(r#"{"format":1,"#), "{line}");
        assert_eq!(read_deployed(&line).unwrap().error.as_deref(), Some("no"));
        for (other, said) in [
            (line.replace("\"format\":1", "\"format\":2"), "in format 2"),
            (line.replace("\"format\":1,", ""), "names no format"),
        ] {
            let error = read_deployed(&other).unwrap_err().to_string();
            assert!(error.contains(said) && error.contains("the same version"), "{error}");
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut asking = net::connect(listener.local_addr().unwrap()).unwrap();
        let asked = PacedStream::new(listener.accept().unwrap().0).unwrap();
        // The token is right, and is not looked at.
        asking.write_all(b"{\"format\":2,\"token\":\"secret\",\"build\":[]}\n").unwrap();
        let folder = std::env::temp_dir().join("rustnative-agent-of-another-format");
        let agent = Agent { token: "secret".into(), folder, running: Mutex::new(None) };
        assert_eq!(agent.answer(&asked), Answered::Other);
        let answer = read_deployed(&agent_line(&asking).unwrap()).unwrap();
        let error = answer.error.unwrap();
        assert!(error.contains("in format 2") && error.contains("reads format 1"), "{error}");
    }

    const CSS: &str = "@theme {\n  --color-accent: oklch(0.55 0.19 255);\n}\n\n@utility headline {\n  @apply text-lg font-semibold text-accent;\n}\n";

    #[test]
    fn a_token_value_is_live_and_a_utility_is_a_rebuild() {
        let app = Path::new("app.css");
        let css = [PathBuf::from("app.css")];
        let token = CSS.replace("0.55", "0.65");
        assert_eq!(classify(&css, app, Some(CSS), Some(&token)), Change::Theme);
        let utility = format!("{CSS}\n@utility card {{\n  @apply p-4;\n}}\n");
        assert_eq!(classify(&css, app, Some(CSS), Some(&utility)), Change::Rebuild);
        let renamed = CSS.replace("--color-accent", "--color-brand");
        assert_eq!(
            classify(&css, app, Some(CSS), Some(&renamed)),
            Change::Rebuild,
            "a new token name"
        );
        let inline = CSS.replace("@theme {", "@theme inline {");
        let inline_token = inline.replace("0.55", "0.65");
        assert_eq!(
            classify(&css, app, Some(&inline), Some(&inline_token)),
            Change::Rebuild,
            "an inline theme is folded at build time"
        );
        let locales = [PathBuf::from("locales/pl.ftl"), PathBuf::from("locales/ar.ftl")];
        assert_eq!(
            classify(&locales, app, None, None),
            Change::Catalogues,
            "translations are live"
        );
        let mixed = [PathBuf::from("locales/pl.ftl"), PathBuf::from("src/lib.rs")];
        assert_eq!(classify(&mixed, app, None, None), Change::Rebuild);
        let both = [PathBuf::from("app.css"), PathBuf::from("src/lib.rs")];
        assert_eq!(classify(&both, app, Some(CSS), Some(&token)), Change::Rebuild);
        assert_eq!(classify(&css, app, Some(CSS), Some("@theme {")), Change::Rebuild, "unparsable");
    }

    // L10-F29, L10.14: the loop reads the style file the build reads.
    #[test]
    fn the_configured_style_file_is_the_one_watched() {
        let root = std::env::temp_dir().join(format!("rn-dev-style-{}", std::process::id()));
        std::fs::create_dir_all(root.join("style")).unwrap();
        std::fs::write(root.join("app.css"), CSS).unwrap();
        std::fs::write(root.join("style/brand.css"), CSS).unwrap();
        assert!(scan(&root).contains_key(&root.join("app.css")));
        std::fs::write(
            root.join(crate::config::FILE_NAME),
            "[style]\nfile = \"style/brand.css\"\n",
        )
        .unwrap();
        let style = style_path(&root);
        assert_eq!(style, root.join("style/brand.css"));
        let files = scan(&root);
        assert!(files.contains_key(&style) && !files.contains_key(&root.join("app.css")));
        let token = CSS.replace("0.55", "0.65");
        assert_eq!(
            classify(std::slice::from_ref(&style), &style, Some(CSS), Some(&token)),
            Change::Theme
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    // L10-F18: a build that does not start leaves nothing running, and the
    // loop says that; the state waits for the next that does.
    #[test]
    fn a_build_that_does_not_start_leaves_nothing_running() {
        let endpoint = |port| Endpoint {
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            token: String::new(),
            pid: 0,
        };
        let state = BTreeMap::from([("counter".to_owned(), Value::from(5))]);
        let mut live = Live::new(endpoint(1));
        assert!(
            live.after_failure(|_| true).contains("unchanged"),
            "a build failure stops nothing"
        );
        let failed = live.replace(|_| state.clone(), || Err(Error::Usage("no display".into())));
        assert!(failed.is_err());
        assert!(live.after_failure(|_| true).contains("nothing is running"));
        let started = live.replace(|_| unreachable!("nothing to stop"), || Ok(endpoint(2)));
        assert_eq!(started.unwrap().addr.port(), 2);
        assert_eq!(live.states, state);
        // L10-F18 (1): it was closed while the next one was being built,
        // which failed.
        assert!(live.after_failure(|_| false).contains("nothing is running"));
        assert!(live.endpoint.is_none() && live.states.is_empty());
        assert!(!live.has_ended(|_| unreachable!("nothing to look at")), "said once");
    }

    // L10-F18 (1): whether something runs is asked of it, wherever it is.
    #[test]
    fn an_application_that_has_ended_is_not_said_to_be_running() {
        // No process is known: it is asked, and refuses.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let gone = Endpoint {
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            token: String::new(),
            pid: 0,
        };
        let mut device = Host::Android { apk: PathBuf::new() };
        assert!(!device.is_running(&gone));
        // One that accepts and closes, as the agent's relay does for it.
        let relay = TcpListener::bind("127.0.0.1:0").unwrap();
        let relayed = Endpoint { addr: relay.local_addr().unwrap(), ..gone.clone() };
        let closing = std::thread::spawn(move || drop(relay.accept().unwrap()));
        assert!(!device.is_running(&relayed));
        closing.join().unwrap();
        // A local one is its process: this test's own binary, listing
        // nothing and ending.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--list", "no-such-test"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        child.wait().unwrap();
        let mut local = Host::Local { child: Some(child), resources: Vec::new() };
        assert!(!local.is_running(&gone));
    }

    // L10-F14: a linked folder is part of the source, and a circle of links
    // ends.
    #[cfg(unix)]
    #[test]
    fn a_linked_source_folder_is_watched_and_a_circle_ends() {
        let root = std::env::temp_dir().join(format!("rn-dev-links-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        std::fs::write(root.join("shared/a.rs"), "").unwrap();
        let link = |to: &str, at: &str| {
            std::os::unix::fs::symlink(root.join(to), root.join(at)).unwrap();
        };
        link("shared", "src/shared");
        link("", "src/up");
        link("src", "shared/back");
        let files = scan(&root);
        assert!(files.contains_key(&root.join("src/shared/a.rs")), "{files:?}");
        assert!(files.len() < 8, "{files:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn changes_are_what_is_new_modified_or_gone() {
        let now = SystemTime::now();
        let later = now + Duration::from_secs(1);
        let before = BTreeMap::from([(PathBuf::from("a"), now), (PathBuf::from("b"), now)]);
        let after = BTreeMap::from([(PathBuf::from("a"), later), (PathBuf::from("c"), now)]);
        let mut found = changed(&before, &after);
        found.sort();
        assert_eq!(found, [PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c")]);
    }
}

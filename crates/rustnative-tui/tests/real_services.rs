//! The shared service suites (`rustnative_conformance::services`) against
//! the terminal's own services, on a real pseudo-terminal (plan Task 3.10
//! step 2).
//!
//! Each test starts this binary again as a child on a pty (`tests/pty`): the
//! child runs a session and, on a thread beside it, every suite; the parent
//! is the terminal, so the clipboard and the notifications are the ones that
//! arrive in it, never the person's. State and documents go to a folder of
//! the test's own.
//!
//! Unix only: a Windows child's console host stands between it and the
//! parent, and may answer OSC 52 with the person's own clipboard
//! (`OWED.md`).
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod pty;

use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use rustnative_conformance::services::{self as suites, Outcome, SUITES, ServiceHost};
use rustnative_core::{Application, Component, Event, Node, Platform, Services, Size, Window};
use rustnative_tui::TuiPlatform;
use rustnative_tui::decode::base64_decode;

const APP_ID: &str = "dev.rustnative.suites";
/// The variable that names the test's own folder to the child.
const FOLDER: &str = "RUSTNATIVE_TEST_FOLDER";
/// What the terminal's clipboard holds before the application starts.
const COPIED_BEFORE: &str = "copied in another program";

/// The notifications as the terminal wrote them down, and what the suites
/// found.
const SHOWN: &str = "shown";
const FOUND: &str = "found";

// ----------------------------------------------------------------------
// The child
// ----------------------------------------------------------------------

/// The terminal's services, answered by the session that runs beside.
struct Terminal {
    services: Services,
    folder: PathBuf,
    /// Whether the terminal's notifications carry a title and a body as
    /// they were given.
    tells_exactly: bool,
}

struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

impl ServiceHost for Terminal {
    fn services(&self) -> Services {
        self.services.clone()
    }

    /// Waits for the session, which answers through its loop.
    fn block_on<F: Future>(&self, future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        for _ in 0..1_000 {
            if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
                return output;
            }
            std::thread::park_timeout(Duration::from_millis(20));
        }
        panic!("the terminal's service never answered");
    }

    fn document_location(&self) -> Option<String> {
        Some(self.folder.join("conformance.txt").display().to_string())
    }

    fn notifications_shown(&self) -> Option<Vec<(String, String)>> {
        if !self.tells_exactly {
            return None;
        }
        // The terminal answers in the order it was written to, so its answer
        // to a read comes after every notification posted before it.
        let clipboard = Arc::clone(self.services.clipboard()?);
        self.block_on(clipboard.read_text()).expect("the clipboard");
        Some(shown_by_kitty(&std::fs::read_to_string(self.folder.join(SHOWN)).expect("a list")))
    }

    fn notifications_unseen(&self) -> Option<&'static str> {
        let why = "OSC 9 and 777 show a title and a body changed to fit one line; the parent \
                   compares those with what it expects, itself";
        (!self.tells_exactly).then_some(why)
    }
}

/// What kitty shows for the OSC 99 sequences `raw` holds, a line each: the
/// pieces under one identifier are one notification, and one under an
/// identifier already shown takes the place of the one before.
fn shown_by_kitty(raw: &str) -> Vec<(String, String)> {
    let mut shown: Vec<(String, (String, String))> = Vec::new();
    let mut open: Vec<(String, (String, String))> = Vec::new();
    for line in raw.lines() {
        let (metadata, payload) = line.split_once(';').expect("metadata and a payload");
        let value = |key: &str| {
            let pairs = metadata.split(':').filter_map(|pair| pair.split_once('='));
            pairs.filter(|(name, _)| *name == key).map(|(_, value)| value).next_back()
        };
        let id = value("i").unwrap_or_default().to_owned();
        let text = if value("e") == Some("1") {
            String::from_utf8(base64_decode(payload).expect("base64")).expect("UTF-8")
        } else {
            payload.to_owned()
        };
        let at = open.iter().position(|(other, _)| *other == id).unwrap_or_else(|| {
            open.push((id.clone(), Default::default()));
            open.len() - 1
        });
        match value("p").unwrap_or("title") {
            "title" => open[at].1.0.push_str(&text),
            "body" => open[at].1.1.push_str(&text),
            other => panic!("an unexpected part: {other}"),
        }
        if value("d") != Some("0") {
            let done = open.remove(at);
            match shown.iter_mut().find(|(other, _)| *other == id) {
                Some(before) => *before = done,
                None => shown.push(done),
            }
        }
    }
    shown.into_iter().map(|(_, notification)| notification).collect()
}

/// A suite by its name.
type Suite = (&'static str, fn(&Terminal) -> Outcome);

fn run_suites(terminal: &Terminal) {
    let clipboard = Arc::clone(terminal.services.clipboard().expect("a clipboard"));
    let before = terminal.block_on(clipboard.read_text()).expect("the clipboard");
    let mut found = format!("before {before:?}\n");
    let all: [Suite; 9] = [
        ("storage", suites::storage),
        ("clipboard", suites::clipboard),
        ("secure_storage", suites::secure_storage),
        ("state_store", suites::state_store),
        ("documents", suites::documents),
        ("work", suites::work),
        ("http", suites::http),
        ("notifications", suites::notifications),
        ("share", suites::share),
    ];
    for (name, suite) in all {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| suite(terminal)));
        let outcome = outcome.map_or_else(
            |panic| format!("failed: {}", rustnative_core::panic::panic_message(panic.as_ref())),
            |outcome| format!("{outcome:?}"),
        );
        writeln!(found, "{name} {}", outcome.replace('\n', " ")).expect("a string takes it");
    }
    // In one step, so the parent finds all of it or nothing.
    let unfinished = terminal.folder.join("unfinished");
    std::fs::write(&unfinished, found).expect("the findings");
    std::fs::rename(unfinished, terminal.folder.join(FOUND)).expect("the findings");
}

/// Starts the suites once the session runs.
struct Suites(Option<Terminal>);

impl Component for Suites {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(None)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("suites", "the suites run")
    }
    fn update(&mut self, event: Event) {
        if let (Event::WindowResized { .. }, Some(terminal)) = (event, self.0.take()) {
            std::thread::spawn(move || run_suites(&terminal));
        }
    }
}

#[test]
fn child() {
    let Some(scenario) = pty::scenario() else { return };
    let folder = PathBuf::from(std::env::var_os(FOLDER).expect("the test's folder"));
    let channel = rustnative_tui::Channel::new();
    let services = rustnative_tui::services(APP_ID, "Suites", &channel).expect("the services");
    let terminal =
        Terminal { services: services.clone(), folder, tells_exactly: scenario == "kitty" };
    let mut application = Application::with_services(
        Suites(Some(terminal)),
        Window::new("Suites", Size::new(0, 0)),
        services,
    );
    TuiPlatform::new().with_channel(channel).run(&mut application).expect("the run");
}

// ----------------------------------------------------------------------
// The parent
// ----------------------------------------------------------------------

/// A folder of `name`'s own, empty.
fn folder(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("real-services-{name}"));
    if folder.exists() {
        std::fs::remove_dir_all(&folder).expect("the last run's folder");
    }
    std::fs::create_dir_all(&folder).expect("a folder");
    folder
}

/// Runs every suite on a terminal that calls itself by the variables
/// `named`: what each found, and the terminal.
fn suites_on(name: &str, named: &[(&str, &str)]) -> (Vec<String>, pty::Pty) {
    let folder = folder(name);
    let home = folder.to_str().expect("UTF-8");
    let mut set = vec![
        (FOLDER, home),
        ("HOME", home),
        ("XDG_STATE_HOME", home),
        // The answer is waited for, however busy the machine is.
        ("RUSTNATIVE_TUI_CLIPBOARD_MS", "15000"),
    ];
    set.extend_from_slice(named);
    let mut terminal = pty::Pty::spawn_with(name, 60, 16, &set);
    terminal.screen.emulator.set_clipboard(COPIED_BEFORE);
    terminal.screen.notifications_to = Some(folder.join(SHOWN));
    let found = folder.join(FOUND);
    for _ in 0..3_000 {
        if found.exists() || terminal.exited().is_some() {
            break;
        }
        terminal.pump(Duration::from_millis(20));
    }
    let lines = std::fs::read_to_string(&found).unwrap_or_else(|error| {
        panic!("{name}: no findings ({error}):\n{}", terminal.screen.text())
    });
    terminal.send(&[0x03]);
    let status = terminal.wait_exit(Duration::from_secs(20)).expect("Ctrl+C ended it");
    assert!(status.success(), "{status:?}\n{}", terminal.screen.text());
    // Real files, in the folder a terminal application keeps its state in.
    assert!(folder.join(APP_ID).join("state").is_dir());
    assert_eq!(std::fs::read(folder.join("conformance.txt")).expect("the document"), b"final");
    assert_eq!(terminal.screen.emulator.clipboard(), Some("two\nlines"), "the terminal's own");
    (lines.lines().map(str::to_owned).collect(), terminal)
}

/// What every terminal with a clipboard and notifications is to find: each
/// suite by name, and those of services a terminal does not have as not
/// offered.
fn expected() -> Vec<String> {
    let offered = ["clipboard", "state_store", "documents", "notifications"];
    let suites = SUITES.iter().map(|(name, _)| {
        let outcome = if offered.contains(name) { Outcome::Passed } else { Outcome::Unsupported };
        format!("{name} {outcome:?}")
    });
    std::iter::once(format!("before {:?}", Some(COPIED_BEFORE))).chain(suites).collect()
}

// Task 3.10 step 2: in kitty's protocol, which carries any text, so the
// suite sees each notification as it was posted.
#[test]
fn every_service_suite_holds_on_a_real_terminal() {
    let (found, _) = suites_on("kitty", &[("TERM", "xterm-kitty")]);
    assert_eq!(found, expected());
}

// Task 3.10 step 2: OSC 9 and 777 carry one line, so the terminal shows the
// suite's second notification on one, and no word of it is lost.
#[test]
fn a_notification_of_one_line_keeps_every_word() {
    let terminals = [
        (
            "iterm",
            ("TERM_PROGRAM", "iTerm.app"),
            ["Saved: Your note is saved.", "Reminder — ✓: two lines"],
        ),
        (
            "foot",
            ("TERM", "foot"),
            ["notify;Saved;Your note is saved.", "notify;Reminder — ✓;two lines"],
        ),
    ];
    for (name, named, shown) in terminals {
        let (found, terminal) = suites_on(name, &[named]);
        assert_eq!(found, expected(), "{name}");
        assert_eq!(terminal.screen.emulator.notifications(), shown, "{name}");
    }
}

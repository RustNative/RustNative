//! How the run hears that it has to end from outside: the signals that end a
//! process, and the desktop's session ending.
//!
//! # Signals
//!
//! `SIGTERM`, `SIGINT` and `SIGHUP` end the main loop as closing the last
//! window does, so there is one way out and `Terminating` is delivered once.
//! They are heard on a thread of their own, because the GTK thread may be
//! the one that is stuck: a `SIGTERM` or `SIGINT` that comes [`AGAIN`] or
//! more after the first `SIGTERM` or `SIGINT` ends the process at once with
//! 128 + the signal, and a run that has not ended [`EXIT_LIMIT`] after the
//! first signal is ended the same way (review A1).
//!
//! One ending may arrive as several signals: a closing terminal sends
//! `SIGHUP`s while the session's end sends `SIGTERM`, and a wrapper passes on
//! the Ctrl+C that the terminal gave the application already. So a `SIGHUP`
//! never counts, as the first or as the second, and two signals that come
//! together are one: the later one is dropped, and `AGAIN` still counts from
//! the first (re-review R1). The terminal backend has the same rule.
//!
//! A run takes the three signals for as long as it lasts, in place of
//! handlers the application installed itself, and leaves the default ones
//! behind (re-review R7): glib puts the default action back as the last
//! source of a signal goes, whatever was there before. A signal still
//! pending then would end the process, state saved and all, so one of a
//! request the run already had is dropped first. One that glib caught and
//! has not passed on ends nothing: it is a flag of glib's, and goes with the
//! run.
//!
//! # The session
//!
//! Losing the display server is no signal: GDK ends the process with
//! `_exit(1)`, and nothing of ours runs. What comes before it, where the
//! desktop has the Inhibit portal, is that portal's session state: at "about
//! to end" what is written is saved and the portal answered, and at "ending"
//! the run ends (review A2).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gio, glib};

use super::backend::{Work, current, post};
use super::callbacks::callback;
use crate::desktop::held::{Held, Method};
use crate::desktop::portal;

/// How long the run may take to end after a signal asked it to: many times
/// what saving takes on a slow disk.
const EXIT_LIMIT: Duration = Duration::from_secs(30);

/// What lies at least between two signals that a person, or a service
/// manager, sent one after the other because the first did not help.
const AGAIN: Duration = Duration::from_secs(1);

/// The signals that end a process, as far as it can hear them.
const SIGNALS: [i32; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];

/// [`EXIT_LIMIT`], or `RUSTNATIVE_LINUX_EXIT_SECONDS`, from 1.
fn exit_limit() -> Duration {
    std::env::var("RUSTNATIVE_LINUX_EXIT_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map_or(EXIT_LIMIT, Duration::from_secs)
}

/// The signals that end a process, taken as a request to end the run while
/// this is held, up to its final flush. Only for a run that owns the process.
#[derive(Debug)]
pub(crate) struct ExitSignals(Option<Watch>);

#[derive(Debug)]
struct Watch {
    context: glib::MainContext,
    asked: Arc<Mutex<Asked>>,
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl ExitSignals {
    pub(crate) fn watch() -> Self {
        // Without its thread the signals end the process as they always do:
        // the sources go with the context.
        Self(Watch::start().ok())
    }
}

impl Drop for ExitSignals {
    fn drop(&mut self) {
        let Some(watch) = self.0.take() else { return };
        watch.stop.store(true, Ordering::SeqCst);
        watch.context.wakeup();
        // A panic of the thread's was contained and reported in its callback.
        drop(watch.thread.join());
        let asked = *watch.asked.lock().unwrap_or_else(PoisonError::into_inner);
        for signal in SIGNALS {
            if asked.had(signal, Instant::now()) {
                discard_pending(signal);
            }
        }
        // The sources go with it, and glib puts the default actions back.
        drop(watch.context);
    }
}

impl Watch {
    fn start() -> std::io::Result<Self> {
        // A signal the process was started ignoring stays ignored: `nohup`
        // means a closed terminal must not end the application.
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let ignored = ignored_signals(&status);
        let context = glib::MainContext::new();
        let asked = Arc::new(Mutex::new(Asked::default()));
        let generation = current().map(|backend| backend.generation());
        let limit = exit_limit();
        for signal in SIGNALS {
            if (ignored >> (signal - 1)) & 1 != 0 {
                continue;
            }
            let asked = Arc::clone(&asked);
            glib::unix_signal_source_new(
                signal,
                Some("rustnative exit signal"),
                glib::Priority::HIGH,
                callback!(
                    @unbound "exit signal",
                    None,
                    || glib::ControlFlow::Continue,
                    move || {
                        let step = asked
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .hear(signal, Instant::now());
                        match step {
                            Step::Ask => ask_to_end(signal, generation, limit),
                            Step::Wait => {}
                            Step::EndNow => end_process(signal),
                        }
                        glib::ControlFlow::Continue
                    }
                ),
            )
            .attach(Some(&context));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (watched, stopped) = (context.clone(), Arc::clone(&stop));
        let thread =
            std::thread::Builder::new().name("rustnative-signals".to_owned()).spawn(move || {
                let served = watched.with_thread_default(|| {
                    while !stopped.load(Ordering::SeqCst) {
                        watched.iteration(true);
                    }
                });
                super::best_effort(
                    served,
                    "watching for the signals that end the run",
                    "they are ignored until it ends",
                );
            })?;
        Ok(Self { context, asked, stop, thread })
    }
}

/// What a run was asked by signals so far.
#[derive(Debug, Clone, Copy, Default)]
struct Asked {
    any: bool,
    /// When the first `SIGTERM` or `SIGINT` came.
    to_end: Option<Instant>,
}

/// What a signal leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The run is asked to end.
    Ask,
    /// It has been asked.
    Wait,
    /// It was given its time: the process ends.
    EndNow,
}

impl Asked {
    fn hear(&mut self, signal: i32, now: Instant) -> Step {
        if signal != libc::SIGHUP {
            let first = *self.to_end.get_or_insert(now);
            if now.saturating_duration_since(first) >= AGAIN {
                return Step::EndNow;
            }
        }
        if std::mem::replace(&mut self.any, true) { Step::Wait } else { Step::Ask }
    }

    /// Whether `signal`, now, belongs to a request the run already had. A
    /// pending signal does not tell when it was sent: one that waited longer
    /// than [`AGAIN`] counts as a request of its own.
    fn had(mut self, signal: i32, now: Instant) -> bool {
        self.hear(signal, now) == Step::Wait
    }
}

/// Drops `signal` where it is still pending, for every thread: ignoring a
/// signal does that. Its action is put back at once and not left to glib,
/// which keeps it when the application has a source of its own.
fn discard_pending(signal: i32) {
    // SAFETY: a zeroed `sigaction` is a valid one, both outlive the calls,
    // and what is put back is what the first call returned.
    unsafe {
        let mut ignore: libc::sigaction = std::mem::zeroed();
        ignore.sa_sigaction = libc::SIG_IGN;
        let mut action: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(signal, &raw const ignore, &raw mut action) == 0 {
            libc::sigaction(signal, &raw const action, std::ptr::null_mut());
        }
    }
}

/// Asks the run to end, from the watching thread, and gives it `limit`.
fn ask_to_end(signal: i32, generation: Option<u64>, limit: Duration) {
    glib::MainContext::default().invoke_with_priority(
        glib::Priority::HIGH,
        callback!(@unbound "exit request", None, || (), move || {
            let watched = current().filter(|backend| Some(backend.generation()) == generation);
            if let Some(backend) = watched {
                backend.quit();
            }
        }),
    );
    glib::timeout_source_new(
        limit,
        Some("rustnative exit limit"),
        glib::Priority::HIGH,
        callback!(
            @unbound "exit limit",
            None,
            || glib::ControlFlow::Break,
            move || {
                end_process(signal);
                glib::ControlFlow::Break
            }
        ),
    )
    .attach(Some(&glib::MainContext::ref_thread_default()));
}

/// Ends the process as `signal` would, whatever its other threads are doing:
/// an ordinary exit runs handlers that may wait for the stuck one.
fn end_process(signal: i32) {
    // SAFETY: `_exit` takes any status and ends the process.
    unsafe { libc::_exit(128 + signal) }
}

/// The mask of ignored signals (bit `n - 1` is signal `n`) in the text of
/// `/proc/self/status`; none when it does not say.
fn ignored_signals(status: &str) -> u64 {
    status
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .unwrap_or(0)
}

const INHIBIT: &str = "org.freedesktop.portal.Inhibit";
/// The portal's session states: the session may be about to end (the person
/// can still cancel), and it is ending.
const QUERY_END: u32 = 2;
const ENDING: u32 = 3;

/// The Inhibit portal's word on the desktop session, heard while this is
/// held. A desktop without the portal, or with one before its version 2,
/// says nothing. A portal that comes to the bus later (one that is slow to
/// start at a login, or was started again) is asked then (re-review R5).
pub(crate) struct SessionMonitor {
    _heard: gio::SignalSubscription,
    _arrivals: gio::SignalSubscription,
    _monitor: Rc<Monitor>,
}

/// The monitoring session at the portal.
struct Monitor {
    bus: gio::DBusConnection,
    /// Its path, known before the portal answers, so no state is missed.
    path: RefCell<String>,
    /// Itself, once the portal made it.
    session: RefCell<Option<Held>>,
    asking: Cell<bool>,
    /// A portal came to the bus while one was being asked.
    arrived: Cell<bool>,
}

impl Monitor {
    /// Asks the portal for a session, in place of the one there may be. One
    /// request at a time: a portal that arrives during one (the request
    /// itself may start it) is asked again only if that one failed.
    fn ask(self: &Rc<Self>) {
        if self.asking.replace(true) {
            self.arrived.set(true);
            return;
        }
        // Weak: a run that ends meanwhile lets go of the monitor, and a
        // session made too late is closed.
        glib::MainContext::default().spawn_local(Self::ask_until_told(Rc::downgrade(self)));
    }

    async fn ask_until_told(monitor: Weak<Self>) {
        loop {
            let token = portal::token();
            let bus = {
                let Some(monitor) = monitor.upgrade() else { return };
                monitor.arrived.set(false);
                monitor.path.replace(portal::session_path(&monitor.bus, &token));
                monitor.bus.clone()
            };
            let answer = portal::request(INHIBIT, "CreateMonitor", |handle| {
                let options = HashMap::from([
                    ("handle_token".to_owned(), handle.to_variant()),
                    ("session_handle_token".to_owned(), token.to_variant()),
                ]);
                ("", options).to_variant()
            })
            .await;
            let made = if let Ok(portal::Response::Granted(results)) = answer {
                let told = results.get("session_handle").and_then(glib::Variant::str);
                let path =
                    told.map_or_else(|| portal::session_path(&bus, &token), ToOwned::to_owned);
                Some((portal::session(&bus, &path), path))
            } else {
                None
            };
            let Some(monitor) = monitor.upgrade() else { return };
            if let Some((session, path)) = made {
                monitor.path.replace(path);
                drop(monitor.session.replace(Some(session)));
            } else if monitor.arrived.get() {
                continue;
            }
            monitor.asking.set(false);
            return;
        }
    }
}

impl SessionMonitor {
    /// Asks the portal on `bus`. Runs on the GTK thread.
    pub(crate) fn start(bus: &gio::DBusConnection) -> Self {
        let monitor = Rc::new(Monitor {
            bus: bus.clone(),
            path: RefCell::default(),
            session: RefCell::default(),
            asking: Cell::new(false),
            arrived: Cell::new(false),
        });
        let watched = Rc::downgrade(&monitor);
        let heard = bus.subscribe_to_signal(
            Some(portal::PORTAL),
            Some(INHIBIT),
            Some("StateChanged"),
            Some(portal::PATH),
            None,
            gio::DBusSignalFlags::NONE,
            callback!("session state", None, || (), move |signal| {
                type Changed = (glib::variant::ObjectPath, HashMap<String, glib::Variant>);
                let Some(monitor) = watched.upgrade() else { return };
                if let Some((session, state)) = signal.parameters.get::<Changed>() {
                    let state = state.get("session-state").and_then(glib::Variant::get::<u32>);
                    // Another part of the process may watch a session of its
                    // own over this connection, and answers for it.
                    if session.as_str() == monitor.path.borrow().as_str() {
                        match state {
                            Some(QUERY_END) => about_to_end(&monitor.bus, session),
                            Some(ENDING) => super::lifecycle::shutting_down(),
                            _ => {}
                        }
                    }
                }
            }),
        );
        let watched = Rc::downgrade(&monitor);
        let arrivals = bus.subscribe_to_signal(
            Some("org.freedesktop.DBus"),
            Some("org.freedesktop.DBus"),
            Some("NameOwnerChanged"),
            Some("/org/freedesktop/DBus"),
            Some(portal::PORTAL),
            gio::DBusSignalFlags::NONE,
            callback!("session portal owner", None, || (), move |signal| {
                let owner = signal.parameters.child_value(2).get::<String>();
                if owner.is_some_and(|owner| !owner.is_empty()) {
                    if let Some(monitor) = watched.upgrade() {
                        monitor.ask();
                    }
                }
            }),
        );
        monitor.ask();
        Self { _heard: heard, _arrivals: arrivals, _monitor: monitor }
    }
}

/// The session may be about to end: what is written is saved, and the portal
/// told, which waits a second at most. The person may still cancel, so
/// nothing ends and no component hears of it.
fn about_to_end(bus: &gio::DBusConnection, session: glib::variant::ObjectPath) {
    let answer = Held::by_call(
        bus,
        Method {
            service: portal::PORTAL,
            path: portal::PATH,
            interface: INHIBIT,
            name: "QueryEndResponse",
        },
        Some(&(session,).to_variant()),
    );
    if let Some(backend) = current() {
        backend.save_finished();
    }
    // Answered after the flush, or when there is nobody left to save.
    post(Work::Call(Box::new(move |registry| {
        super::lifecycle::flush(registry, "flushing state before the session ends");
        drop(answer);
    })));
}

#[cfg(test)]
mod tests {
    use super::*;

    // Re-review R1: what makes a signal the second one.
    #[test]
    fn signals_that_come_together_are_one_and_a_hangup_never_counts() {
        use libc::{SIGHUP, SIGINT, SIGTERM};
        let start = Instant::now();
        let steps = |signals: &[(i32, u64)]| {
            let mut asked = Asked::default();
            signals
                .iter()
                .map(|(signal, at)| asked.hear(*signal, start + Duration::from_millis(*at)))
                .collect::<Vec<_>>()
        };
        for together in [[SIGHUP, SIGTERM], [SIGTERM, SIGHUP], [SIGTERM, SIGTERM]] {
            let steps = steps(&[(together[0], 0), (together[1], 10)]);
            assert_eq!(steps, [Step::Ask, Step::Wait], "{together:?}");
        }
        assert_eq!(steps(&[(SIGHUP, 0), (SIGTERM, 5_000)]), [Step::Ask, Step::Wait]);
        assert_eq!(steps(&[(SIGTERM, 0), (SIGHUP, 5_000)]), [Step::Ask, Step::Wait]);
        assert_eq!(
            steps(&[(SIGHUP, 0), (SIGINT, 5_000), (SIGINT, 5_300), (SIGINT, 6_100)]),
            [Step::Ask, Step::Wait, Step::Wait, Step::EndNow],
            "Ctrl+C, and again"
        );
    }

    const CHILD: &str = "RUSTNATIVE_SIGNAL_PENDING_AFTER";

    /// Hears the signal named in [`CHILD`], if any, and lets the signals go
    /// while a `SIGTERM` is pending on this thread, which blocks it.
    #[test]
    #[ignore = "the child of the tests below, run by them"]
    fn child_lets_the_signals_go_while_one_is_pending() {
        let after = std::env::var(CHILD).expect("what came before");
        let first = match after.as_str() {
            "hangup" => Some(libc::SIGHUP),
            "termination" => Some(libc::SIGTERM),
            _ => None,
        };
        // SAFETY: a default action; `nohup` may have left it ignored.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_DFL) };
        let signals = ExitSignals::watch();
        let asked = Arc::clone(&signals.0.as_ref().expect("the thread starts").asked);
        if let Some(first) = first {
            // SAFETY: a signal to this thread, which glib handles.
            unsafe { libc::raise(first) };
            while !asked.lock().expect("no panic").any {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if first == Some(libc::SIGTERM) {
            std::thread::sleep(AGAIN + Duration::from_millis(100));
        }
        // SAFETY: a set made here, and this thread's own mask.
        unsafe {
            let mut termination: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut termination);
            libc::sigaddset(&raw mut termination, libc::SIGTERM);
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const termination, std::ptr::null_mut());
            libc::raise(libc::SIGTERM);
            drop(signals);
            println!("let go");
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const termination, std::ptr::null_mut());
        }
        println!("outlived");
    }

    /// How that child ended, and what it said.
    fn pending_after(before: &str) -> (std::process::ExitStatus, String) {
        let child = std::process::Command::new(std::env::current_exe().expect("this binary"))
            .args([
                "gtk::session_end::tests::child_lets_the_signals_go_while_one_is_pending",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, before)
            .output()
            .expect("the child runs");
        let said = String::from_utf8_lossy(&child.stdout).into_owned();
        assert!(said.contains("let go"), "{before}: {:?}\n{said}", child.status);
        (child.status, said)
    }

    // L6-F30, seen in the terminal backend: the second signal of one request,
    // still pending as the run ended, killed the process after it.
    #[test]
    fn a_pending_signal_of_the_same_request_ends_with_the_run() {
        let (status, said) = pending_after("hangup");
        assert_eq!(status.code(), Some(0), "{status:?}\n{said}");
        assert!(said.contains("outlived"), "{said}");
    }

    // What the run was not asked is the application's to hear.
    #[test]
    fn a_pending_signal_that_is_a_request_of_its_own_has_its_default_action() {
        use std::os::unix::process::ExitStatusExt as _;
        for before in ["nothing", "termination"] {
            let (status, said) = pending_after(before);
            assert_eq!(status.signal(), Some(libc::SIGTERM), "{before}: {status:?}\n{said}");
            assert!(!said.contains("outlived"), "{before}: {said}");
        }
    }

    // L6-F30: `nohup` starts the application ignoring SIGHUP, and it stays so.
    #[test]
    fn a_signal_ignored_at_the_start_is_read_from_the_process_status() {
        let status = "Name:\tapp\nSigBlk:\t0000000000000000\nSigIgn:\t0000000000004001\n";
        let ignored = |signal: i32| (ignored_signals(status) >> (signal - 1)) & 1 == 1;
        assert!(ignored(libc::SIGHUP) && ignored(libc::SIGTERM));
        assert!(!ignored(libc::SIGINT));
        assert_eq!(ignored_signals("Name:\tapp\n"), 0);
    }
}

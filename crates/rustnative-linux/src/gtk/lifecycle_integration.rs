//! The process's life against the real loop: logind through a fake on the
//! system bus (`tools/linux-session.sh` makes the private bus both buses),
//! the desktop portal's session state, and real signals, also to a child
//! process whose GTK thread is stuck.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::BufRead as _;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;
use rustnative_core::{
    Application, Component, ComponentContext, Event, Lifecycle, MemoryStateStore, Node, Persisted,
    Platform as _, Services, Size, StateStore as _, Window, WindowId, WindowPresentation,
};

use super::testing::{CHILD_LIMIT, Harness, on_gtk, pump_until};
use crate::desktop::fake_bus::{FakeService, Object};

type Seen = Rc<RefCell<Vec<Lifecycle>>>;

/// A link at which a [`Draft`] panics.
const NOWHERE: &str = "draft://nowhere";

thread_local! {
    /// What to look at from inside the first draft that hears `Suspending`.
    static AT_SUSPENDING: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    /// Whether a draft panics once it has answered.
    static FAILS: Cell<bool> = const { Cell::new(false) };
}

/// Records the lifecycle events it hears, and saves a draft when it may not
/// come back.
struct Draft {
    seen: Seen,
    value: Option<Persisted<u32>>,
}

impl Component for Draft {
    type Props = Seen;
    type Message = ();
    fn new(seen: Seen) -> Self {
        Self { seen, value: None }
    }
    fn props(&self) -> &Seen {
        &self.seen
    }
    fn set_props(&mut self, seen: Seen) {
        self.seen = seen;
    }
    fn view(&self) -> Node {
        Node::label("draft", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let value = context.persisted("value", 0_u32);
        let node = Node::label("draft", value.get().to_string());
        self.value = Some(value);
        node
    }
    fn update(&mut self, event: Event) {
        let nowhere = matches!(&event, Event::DeepLink { url } if url == NOWHERE);
        assert!(!nowhere, "a link it cannot follow");
        // Something the person does, which is not written at once.
        if let (Event::DeepLink { .. }, Some(value)) = (&event, &self.value) {
            value.update(|value| *value += 1);
        }
        if let Event::Lifecycle(lifecycle) = event {
            self.seen.borrow_mut().push(lifecycle);
            if lifecycle == Lifecycle::Suspending
                && let Some(look) = AT_SUSPENDING.take()
            {
                look();
            }
            if let (Lifecycle::Suspending | Lifecycle::Terminating, Some(value)) =
                (lifecycle, &self.value)
            {
                value.update(|value| *value += 1);
            }
            assert!(!FAILS.get(), "the component's own");
        }
    }
}

fn draft(seen: &Seen, store: &MemoryStateStore) -> Application {
    Application::with_services(
        Draft::new(Rc::clone(seen)),
        Window::new("Draft", Size::new(200, 120)),
        Services::default().with_state_store(Arc::new(store.clone())),
    )
}

fn saved(store: &MemoryStateStore) -> Option<String> {
    let bytes = store.load("main#value").expect("a memory store reads")?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// logind, on the bus that is both of the test's buses; `None` (skipped)
/// when the system bus is the machine's own.
pub(super) fn logind() -> Option<FakeService> {
    let system = std::env::var("DBUS_SYSTEM_BUS_ADDRESS").ok();
    if system.is_none() || system != std::env::var("DBUS_SESSION_BUS_ADDRESS").ok() {
        crate::skip::skip("the system bus is not the test's own (tools/linux-session.sh)");
        return None;
    }
    let xml = r#"<node><interface name="org.freedesktop.login1.Manager">
        <method name="Inhibit"><arg type="s" direction="in"/><arg type="s" direction="in"/>
        <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="h" direction="out"/></method>
        <signal name="PrepareForSleep"><arg type="b"/></signal>
        <signal name="PrepareForShutdown"><arg type="b"/></signal>
        </interface></node>"#;
    Some(FakeService::start(
        "org.freedesktop.login1",
        vec![Object {
            path: "/org/freedesktop/login1".into(),
            xml: xml.into(),
            handler: Arc::new(|method, _| Err(format!("no {method} here"))),
        }],
    ))
}

/// logind says the system is about to sleep or shut down (or no longer is).
pub(super) fn prepare(logind: &FakeService, signal: &str, starting: bool) {
    logind.emit(
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        signal,
        (starting,).to_variant(),
    );
}

const SOON: Duration = Duration::from_secs(10);

// L6-F30: the system waits for the state to be written, not the other way.
#[test]
fn the_system_sleeps_only_once_every_window_heard_and_state_is_saved() {
    on_gtk(|| {
        let Some(logind) = logind().map(Rc::new) else { return };
        let (main, second) = (Seen::default(), Seen::default());
        let store = MemoryStateStore::new();
        let mut application = draft(&main, &store);
        application.open_window(
            Draft::new(Rc::clone(&second)),
            Window::new("Second", Size::new(200, 120)),
            None,
        );
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        pump_until("the inhibitor lock", SOON, || logind.locks_held() == 1);
        let arguments = logind.calls_to("Inhibit")[0].parameters.clone();
        let (what, _, _, mode) =
            arguments.get::<(String, String, String, String)>().expect("Inhibit's signature");
        assert_eq!((what.as_str(), mode.as_str()), ("sleep:shutdown", "delay"));

        // Seen from inside: by the time the loop is back here, the lock is
        // gone whichever came first (review A9, re-review R4).
        let held = Rc::new(std::cell::Cell::new(None));
        let (seen, bus) = (Rc::clone(&held), Rc::clone(&logind));
        AT_SUSPENDING.set(Some(Box::new(move || seen.set(Some(bus.locks_held())))));
        prepare(&logind, "PrepareForSleep", true);
        pump_until("the lock to be let go", SOON, || logind.locks_held() == 0);
        assert_eq!(held.get(), Some(1), "the lock is held while a component hears of it");
        assert_eq!(*main.borrow(), [Lifecycle::Suspending]);
        assert_eq!(*second.borrow(), [Lifecycle::Suspending], "every window hears it");
        assert_eq!(saved(&store).as_deref(), Some("1"), "saved before the lock was let go");

        prepare(&logind, "PrepareForSleep", false);
        pump_until("the lock to be taken again", SOON, || logind.locks_held() == 1);
        harness.pump();
        assert_eq!(*main.borrow(), [Lifecycle::Suspending, Lifecycle::Resuming]);
        assert!(!harness.finished());
    });
}

// L6-F30
#[test]
fn a_shutdown_ends_the_run_with_the_lock_held() {
    on_gtk(|| {
        let Some(logind) = logind() else { return };
        let store = MemoryStateStore::new();
        let mut application = draft(&Seen::default(), &store);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        pump_until("the inhibitor lock", SOON, || logind.locks_held() == 1);
        prepare(&logind, "PrepareForShutdown", true);
        pump_until("the run to end", SOON, || harness.finished());
        assert_eq!(
            logind.locks_held(),
            1,
            "whoever ends the run lets the lock go, after its flush"
        );
    });
}

// Review A3: the run is over, and its host carries on.
#[test]
fn a_run_that_is_over_does_not_hold_the_system_awake() {
    on_gtk(|| {
        let Some(logind) = logind() else { return };
        let mut application = draft(&Seen::default(), &MemoryStateStore::new());
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        pump_until("the inhibitor lock", SOON, || logind.locks_held() == 1);
        super::backend::current().expect("the running backend").quit();
        assert!(harness.finished());
        prepare(&logind, "PrepareForSleep", true);
        pump_until("the lock to be let go", SOON, || logind.locks_held() == 0);
        prepare(&logind, "PrepareForSleep", false);
        super::testing::pump_for(Duration::from_millis(200));
        assert_eq!(logind.calls_to("Inhibit").len(), 1, "and it takes no other");
    });
}

// Re-review R2: as above, at a shutdown.
#[test]
fn a_run_that_is_over_does_not_hold_up_a_shutdown() {
    on_gtk(|| {
        let Some(logind) = logind() else { return };
        let mut application = draft(&Seen::default(), &MemoryStateStore::new());
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        pump_until("the inhibitor lock", SOON, || logind.locks_held() == 1);
        super::backend::current().expect("the running backend").quit();
        assert!(harness.finished());
        prepare(&logind, "PrepareForShutdown", true);
        pump_until("the lock to be let go", SOON, || logind.locks_held() == 0);
    });
}

// Re-review R2: nobody is left to hear of a suspend after `close`.
#[test]
fn a_guest_that_was_closed_holds_no_lock_while_its_host_carries_on() {
    on_gtk(|| {
        let Some(logind) = logind() else { return };
        let mut application = draft(&Seen::default(), &MemoryStateStore::new());
        crate::LinuxPlatform::new()
            .with_external(&mut application, |guest| {
                pump_until("the inhibitor lock", SOON, || logind.locks_held() == 1);
                guest.close().expect("a memory store saves");
                pump_until("the lock to be let go", SOON, || logind.locks_held() == 0);
            })
            .expect("external");
    });
}

// Re-review R3: the work a timer posts is discarded once the run is over,
// and the timer's source is gone all the same.
#[test]
fn a_guest_closed_long_after_it_finished_saves_and_does_not_panic() {
    on_gtk(|| {
        let store = MemoryStateStore::new();
        let mut application = draft(&Seen::default(), &store);
        crate::LinuxPlatform::new()
            .with_external(&mut application, |guest| {
                super::backend::post(super::backend::Work::Event(
                    WindowId::PRIMARY,
                    Event::DeepLink { url: "draft://typed".to_owned() },
                ));
                super::backend::current().expect("the running backend").quit();
                super::testing::pump_for(rustnative_core::persistence::SAVE_DELAY * 2);
                assert!(guest.finished());
                guest.close().expect("a memory store saves");
            })
            .expect("external");
        assert_eq!(saved(&store).as_deref(), Some("2"), "what was typed, and the last change");
    });
}

/// A portal that watches the session, at [`MONITORED`] whatever the token.
fn session_portal() -> FakeService {
    let inhibit = r#"<node><interface name="org.freedesktop.portal.Inhibit">
        <method name="CreateMonitor"><arg type="s" direction="in"/><arg type="a{sv}" direction="in"/>
          <arg type="o" direction="out"/></method>
        <method name="QueryEndResponse"><arg type="o" direction="in"/></method>
        <signal name="StateChanged"><arg type="o"/><arg type="a{sv}"/></signal>
        </interface></node>"#;
    let object = |path: &str, xml: &str| Object {
        path: path.into(),
        xml: xml.into(),
        handler: Arc::new(|method, _| {
            if method != "CreateMonitor" {
                return Ok(().to_variant());
            }
            let asked = glib::variant::ObjectPath::try_from(MONITOR_REQUEST);
            Ok((asked.map_err(|_| "a path")?,).to_variant())
        }),
    };
    let closes = |kind: &str| {
        format!(
            r#"<node><interface name="org.freedesktop.portal.{kind}"><method name="Close"/></interface></node>"#
        )
    };
    FakeService::start(
        crate::desktop::portal::PORTAL,
        vec![
            object(crate::desktop::portal::PATH, inhibit),
            object(MONITOR_REQUEST, &closes("Request")),
            object(MONITORED, &closes("Session")),
        ],
    )
}

const MONITOR_REQUEST: &str = "/org/freedesktop/portal/desktop/request/elsewhere/2";
const MONITORED: &str = "/org/freedesktop/portal/desktop/session/elsewhere/2";

fn session_is(portal: &FakeService, session: &str, state: u32) {
    let session = glib::variant::ObjectPath::try_from(session).expect("a path");
    let state = HashMap::from([
        ("screensaver-active".to_owned(), false.to_variant()),
        ("session-state".to_owned(), state.to_variant()),
    ]);
    portal.emit(
        crate::desktop::portal::PATH,
        "org.freedesktop.portal.Inhibit",
        "StateChanged",
        (session, state).to_variant(),
    );
}

// Review A2, L6-F30: a logout is no signal. What was written is on disk
// before the desktop is told that it may go on.
#[test]
fn a_session_about_to_end_waits_for_the_state_and_one_that_ends_ends_the_run() {
    on_gtk(|| {
        let portal = session_portal();
        let seen = Seen::default();
        let store = MemoryStateStore::new();
        let mut application = draft(&seen, &store);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        pump_until("the monitor", SOON, || !portal.calls_to("CreateMonitor").is_empty());
        // The reply, and the subscription it leads to, reach the bus.
        super::testing::pump_for(Duration::from_millis(200));
        let results = HashMap::from([("session_handle".to_owned(), MONITORED.to_variant())]);
        portal.emit(
            MONITOR_REQUEST,
            "org.freedesktop.portal.Request",
            "Response",
            (0_u32, results).to_variant(),
        );
        super::testing::pump_for(Duration::from_millis(100));

        super::backend::post(super::backend::Work::Event(
            WindowId::PRIMARY,
            Event::DeepLink { url: "draft://typed".to_owned() },
        ));
        assert_eq!(saved(&store), None, "not written yet");
        session_is(&portal, "/org/freedesktop/portal/desktop/session/another/1", 3);
        session_is(&portal, MONITORED, 2);
        pump_until("the answer", SOON, || !portal.calls_to("QueryEndResponse").is_empty());
        assert_eq!(saved(&store).as_deref(), Some("1"), "saved before the answer");
        assert!(seen.borrow().is_empty(), "the person may still cancel");
        assert!(!harness.finished(), "nor does another session's end concern it");

        session_is(&portal, MONITORED, 3);
        pump_until("the run to end", SOON, || harness.finished());
        drop(harness);
        pump_until("the monitor to close", SOON, || {
            portal.calls_to("Close").iter().any(|call| call.path == MONITORED)
        });
    });
}

// Re-review R5: slow to start at a login, or started again.
#[test]
fn a_portal_that_comes_to_the_bus_later_is_asked_to_watch_the_session() {
    on_gtk(|| {
        let mut application = draft(&Seen::default(), &MemoryStateStore::new());
        // SAFETY: `application` outlives `harness`, declared after it.
        let _harness = unsafe { Harness::attach(&mut application) };
        for time in ["late", "again"] {
            super::testing::pump_for(Duration::from_millis(300));
            let portal = session_portal();
            pump_until(time, SOON, || !portal.calls_to("CreateMonitor").is_empty());
        }
    });
}

// A slow disk held up a key press for 548 ms in a whole run: on a warning
// that memory is low the state is saved at once, on the GTK thread.
#[test]
fn an_application_hears_that_memory_is_low_and_one_under_test_does_not() {
    fn low_memory() {
        gtk::gio::MemoryMonitor::dup_default()
            .emit_by_name::<()>("low-memory-warning", &[&gtk::gio::MemoryMonitorWarningLevel::Low]);
    }
    on_gtk(|| {
        let warned = |seen: &Seen| seen.borrow().contains(&Lifecycle::LowMemory);
        let seen = Seen::default();
        let mut application = draft(&seen, &MemoryStateStore::new());
        // SAFETY: `application` outlives `running`, declared after it.
        let running = unsafe { super::backend::Backend::attach(&mut application, false) };
        running.enter(super::registry::WindowRegistry::sync).expect("a window");
        low_memory();
        pump_until("the warning", SOON, || warned(&seen));
        drop(running);

        let seen = Seen::default();
        let mut application = draft(&seen, &MemoryStateStore::new());
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        low_memory();
        harness.pump_pending();
        assert!(!warned(&seen), "the machine's memory reached a test");
    });
}

/// A store on a slow disk: each save takes [`Self::SAVE`], and says when it
/// came and what it wrote.
#[derive(Clone, Default)]
struct SlowDisk {
    inner: MemoryStateStore,
    saves: Arc<std::sync::Mutex<Vec<String>>>,
}

impl SlowDisk {
    const SAVE: Duration = Duration::from_millis(400);

    fn saves(&self) -> Vec<String> {
        self.saves.lock().expect("no save panics").clone()
    }
}

impl rustnative_core::StateStore for SlowDisk {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, rustnative_core::ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), rustnative_core::ServiceError> {
        if key == "main#value" {
            std::thread::sleep(Self::SAVE);
            let value = String::from_utf8_lossy(value).into_owned();
            self.saves.lock().expect("no save panics").push(value);
        }
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), rustnative_core::ServiceError> {
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> rustnative_core::StateChange,
    ) -> Result<(), rustnative_core::ServiceError> {
        if key == "main#value" {
            std::thread::sleep(Self::SAVE);
        }
        self.inner.update(key, change)
    }
}

// Re-review, the cost of saving while a person types: no key press waits
// for the disk, and the end of the run does.
#[test]
fn a_slow_disk_holds_up_no_key_press_and_loses_nothing() {
    on_gtk(|| {
        let store = SlowDisk::default();
        let mut application = Application::with_services(
            Draft::new(Seen::default()),
            Window::new("Slow disk", Size::new(200, 120)),
            Services::default().with_state_store(Arc::new(store.clone())),
        );
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let mut slowest = Duration::ZERO;
        let mut typed = 0_u32;
        let mut type_one = || {
            let started = std::time::Instant::now();
            super::backend::post(super::backend::Work::Event(
                WindowId::PRIMARY,
                Event::DeepLink { url: "draft://typed".to_owned() },
            ));
            super::testing::pump_for(Duration::from_millis(20));
            slowest = slowest.max(started.elapsed());
            typed += 1;
        };
        pump_until("two saves", Duration::from_secs(30), || {
            type_one();
            store.saves().len() >= 2
        });
        // The run ends with a save on its way: it waits, and the last value
        // is written last.
        super::testing::pump_for(rustnative_core::persistence::SAVE_DELAY);
        type_one();
        drop(harness);
        application.lifecycle(Lifecycle::Terminating).expect("saved");
        println!("slow disk: {} ms a save, slowest key {slowest:?}", SlowDisk::SAVE.as_millis());
        assert!(slowest < SlowDisk::SAVE / 2, "a key press took {slowest:?}");
        let saves = store.saves();
        let numbers = saves.iter().map(|save| save.parse::<u32>().expect("a number"));
        assert!(numbers.is_sorted(), "an older value came after a newer one: {saves:?}");
        assert_eq!(saves.last(), Some(&(typed + 1).to_string()), "with the change at the end");
    });
}

/// A store that refuses its first two writes, and when each was asked for.
#[derive(Clone, Default)]
struct FullDisk(Arc<std::sync::Mutex<Vec<std::time::Instant>>>);

impl rustnative_core::StateStore for FullDisk {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, rustnative_core::ServiceError> {
        Ok(None)
    }
    fn save(&self, key: &str, _value: &[u8]) -> Result<(), rustnative_core::ServiceError> {
        if key != "main#value" {
            return Ok(());
        }
        let mut asked = self.0.lock().expect("no save panics");
        asked.push(std::time::Instant::now());
        if asked.len() < 3 {
            return Err(rustnative_core::ServiceError::new("the disk is full"));
        }
        Ok(())
    }
    fn remove(&self, _key: &str) -> Result<(), rustnative_core::ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> rustnative_core::StateChange,
    ) -> Result<(), rustnative_core::ServiceError> {
        match change(None) {
            rustnative_core::StateChange::Save(value) => self.save(key, &value),
            _ => Ok(()),
        }
    }
}

// U51k review: a save the store refused waited for a person's next key.
#[test]
fn a_refused_save_is_made_again_after_a_longer_pause_and_no_key() {
    on_gtk(|| {
        let store = FullDisk::default();
        let asked = || store.0.lock().expect("no save panics").clone();
        let mut application = Application::with_services(
            Draft::new(Seen::default()),
            Window::new("Full disk", Size::new(200, 120)),
            Services::default().with_state_store(Arc::new(store.clone())),
        );
        // SAFETY: `application` outlives `harness`, declared after it.
        let _harness = unsafe { Harness::attach(&mut application) };
        super::backend::post(super::backend::Work::Event(
            WindowId::PRIMARY,
            Event::DeepLink { url: "draft://typed".to_owned() },
        ));
        pump_until("the third try", Duration::from_secs(20), || asked().len() >= 3);
        let asked = asked();
        assert!(asked[2] - asked[1] > asked[1] - asked[0], "the pauses do not grow: {asked:?}");
    });
}

// What the disk of this machine takes, printed for the record: run by
// `timing43.sh`, for which `RUSTNATIVE_STATE_DIRECTORY` names a directory on
// the disk to be measured.
#[test]
fn what_a_save_costs_on_this_disk() {
    let directory = std::env::var_os("RUSTNATIVE_STATE_DIRECTORY")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("rustnative-save-{}", std::process::id()));
    let store = crate::FileStateStore::in_directory(&directory).expect("a store");
    let mut took = (0..50)
        .map(|save| {
            let started = std::time::Instant::now();
            store.save(&format!("key{}", save % 5), &[b'x'; 200]).expect("saved");
            started.elapsed()
        })
        .collect::<Vec<_>>();
    std::fs::remove_dir_all(&directory).expect("cleaned up");
    took.sort();
    println!("{}: a save takes {:?}, the slowest {:?}", directory.display(), took[25], took[49]);
    assert!(took[49] < Duration::from_secs(30), "{:?}", took[49]);
}

// Review A2: a display server that goes away gives no warning, and nobody
// has to stop typing for what they typed to be saved.
#[test]
fn what_is_written_without_a_pause_is_saved_all_the_same() {
    on_gtk(|| {
        let store = MemoryStateStore::new();
        let mut application = draft(&Seen::default(), &store);
        // SAFETY: `application` outlives `harness`, declared after it.
        let _harness = unsafe { Harness::attach(&mut application) };
        pump_until("a save between two changes", SOON, || {
            super::testing::pump_for(Duration::from_millis(100));
            super::backend::post(super::backend::Work::Event(
                WindowId::PRIMARY,
                Event::DeepLink { url: "draft://typed".to_owned() },
            ));
            saved(&store).is_some()
        });
    });
}

/// A store that cannot be read.
struct Held(MemoryStateStore);

impl rustnative_core::StateStore for Held {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, rustnative_core::ServiceError> {
        Err(rustnative_core::ServiceError::new("the disk does not answer"))
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), rustnative_core::ServiceError> {
        self.0.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), rustnative_core::ServiceError> {
        self.0.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> rustnative_core::StateChange,
    ) -> Result<(), rustnative_core::ServiceError> {
        self.0.update(key, change)
    }
}

// L3-F17: it was taken for a window that was never placed, and closing wrote
// the default place over the person's.
#[test]
fn a_placement_that_cannot_be_read_is_not_replaced_when_the_window_closes() {
    const KEY: &str = "rust-native/window-placement/primary";
    on_gtk(|| {
        let store = MemoryStateStore::new();
        let place = || store.load(KEY).expect("a memory store reads");
        store.save(KEY, b"260 180 0").expect("a memory store writes");
        let platform = crate::LinuxPlatform::new();
        let mut application = Application::with_services(
            Draft::new(Seen::default()),
            Window::new("Draft", Size::new(200, 120)),
            Services::default().with_state_store(Arc::new(Held(store.clone()))),
        );
        platform.with_external(&mut application, |_| ()).expect("it runs");
        assert_eq!(place().as_deref(), Some(&b"260 180 0"[..]), "what is stored is kept");
        store.remove(KEY).expect("a memory store writes");
        platform.with_external(&mut draft(&Seen::default(), &store), |_| ()).expect("it runs");
        assert!(place().is_some(), "with nothing stored, closing stores it");
    });
}

/// A store that panics over the window's place.
struct Breaks(Arc<std::sync::atomic::AtomicBool>);

impl rustnative_core::StateStore for Breaks {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, rustnative_core::ServiceError> {
        Ok(None)
    }
    fn save(&self, key: &str, _value: &[u8]) -> Result<(), rustnative_core::ServiceError> {
        if key == "rust-native/window-placement/primary" {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            panic!("the store's own, on purpose");
        }
        Ok(())
    }
    fn remove(&self, _key: &str) -> Result<(), rustnative_core::ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> rustnative_core::StateChange,
    ) -> Result<(), rustnative_core::ServiceError> {
        match change(None) {
            rustnative_core::StateChange::Save(value) => self.save(key, &value),
            _ => Ok(()),
        }
    }
}

// Beside L3-F3: the window stayed on the screen, and nothing answered in it.
#[test]
fn a_store_that_panics_over_the_place_of_the_last_window_lets_it_go() {
    on_gtk(|| {
        let asked = Arc::default();
        let mut application = Application::with_services(
            Draft::new(Seen::default()),
            Window::new("Breaks", Size::new(200, 120)),
            Services::default().with_state_store(Arc::new(Breaks(Arc::clone(&asked)))),
        );
        application.set_panic_policy(rustnative_core::PanicPolicy::ReportAndContinue);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("the window");
        assert!(window.is_mapped());
        window.close();
        harness.pump();
        assert!(asked.load(std::sync::atomic::Ordering::SeqCst), "it was asked to keep the place");
        assert!(!window.is_mapped(), "the window is off the screen");
        assert!(harness.finished(), "and the run is over");
        assert!(harness.take_error().is_none(), "a place that is not kept is no error of the run");
    });
}

// The private X server has no window manager, so a window is exactly where
// it was put.
#[test]
fn a_window_opens_where_it_was_closed() {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("needs the private X server (tools/linux-session.sh xvfb)");
        return;
    }
    on_gtk(|| {
        let store = MemoryStateStore::new();
        for (x, y) in [(120, 90), (310, 40)] {
            let place = format!("260 180 0 {x} {y}");
            store
                .save("rust-native/window-placement/primary", place.as_bytes())
                .expect("a memory store writes");
            let mut application = draft(&Seen::default(), &store);
            // SAFETY: `application` outlives `harness`, declared after it.
            let harness = unsafe { Harness::attach(&mut application) };
            let window = harness.gtk_window(WindowId::PRIMARY).expect("the window");
            pump_until("the window to be moved", SOON, || {
                super::lifecycle::x11_position(&window) == Some((x, y))
            });
        }
    });
}

/// Writes down how its window is presented.
struct Presented {
    seen: Rc<RefCell<Vec<WindowPresentation>>>,
}

impl Component for Presented {
    type Props = Rc<RefCell<Vec<WindowPresentation>>>;
    type Message = ();
    fn new(seen: Self::Props) -> Self {
        Self { seen }
    }
    fn props(&self) -> &Self::Props {
        &self.seen
    }
    fn set_props(&mut self, seen: Self::Props) {
        self.seen = seen;
    }
    fn view(&self) -> Node {
        Node::label("presented", "presented")
    }
    fn update(&mut self, event: Event) {
        if let Event::WindowStateChanged { state, .. } = event {
            self.seen.borrow_mut().push(state);
        }
    }
}

// Minimizing a window does not resize it, and only a resize was looked at.
// The private X server has no window manager, so the test says what one
// says: `_NET_WM_STATE` on the window.
#[test]
fn a_window_hears_that_it_is_minimized_and_that_it_is_back() {
    use WindowPresentation::{Maximized, Minimized, Normal};
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("needs the private X server (tools/linux-session.sh xvfb)");
        return;
    }
    on_gtk(|| {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut application = Application::new(
            Presented::new(Rc::clone(&seen)),
            Window::new("Presented", Size::new(240, 120)),
        );
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("the window");
        let hears = |states: &[&std::ffi::CStr], expected: &[WindowPresentation]| {
            seen.borrow_mut().clear();
            super::lifecycle::say_x11_state(&window, states);
            pump_until("the window to hear of its state", SOON, || {
                harness.pump();
                seen.borrow().len() >= expected.len()
            });
            super::testing::pump_for(Duration::from_millis(50));
            // A frame that goes with a maximized window's border resizes it,
            // and a resize tells the state once more.
            let mut heard = seen.borrow().clone();
            heard.dedup();
            assert_eq!(heard, expected, "{states:?}");
        };
        let hidden = c"_NET_WM_STATE_HIDDEN";
        let maximized = [c"_NET_WM_STATE_MAXIMIZED_VERT", c"_NET_WM_STATE_MAXIMIZED_HORZ"];
        hears(&[hidden], &[Minimized]);
        hears(&[], &[Normal]);
        hears(&maximized, &[Maximized]);
        hears(&[maximized[0], maximized[1], hidden], &[Minimized]);
        hears(&maximized, &[Maximized]);
    });
}

// L6-F30: a session ending sends SIGTERM. Without a handler the signal ends
// this process, and with it the test run.
#[test]
fn a_termination_signal_ends_the_run_with_its_state_saved() {
    on_gtk(|| {
        let seen = Seen::default();
        let store = MemoryStateStore::new();
        let application = draft(&seen, &store);
        glib::timeout_add_local_once(
            Duration::from_millis(300),
            crate::gtk::callbacks::callback!("test signal", None, || (), move || {
                let status = std::process::Command::new("kill")
                    .args(["-TERM", &std::process::id().to_string()])
                    .status();
                assert!(status.is_ok_and(|status| status.success()), "kill runs");
            }),
        );
        crate::LinuxPlatform::new().run(application).expect("the run ends cleanly");
        assert_eq!(*seen.borrow(), [Lifecycle::Terminating], "told once");
        assert_eq!(saved(&store).as_deref(), Some("1"), "what it saved in answer is kept");
    });
}

// L3-F4: an application in a host's loop, or in a host's widget tree, ends
// with the host's closure, and is told as one that has its own loop is.
#[test]
fn an_application_run_by_a_host_hears_of_its_end_and_its_draft_is_saved() {
    on_gtk(|| {
        let platform = crate::LinuxPlatform::new();
        for how in ["a host's loop", "a host's widget", "a host that panics", "both panic"] {
            let seen = Seen::default();
            let store = MemoryStateStore::new();
            let mut application = draft(&seen, &store);
            match how {
                "a host's loop" => platform.with_external(&mut application, |_| ()).expect(how),
                "a host's widget" => platform.embed(&mut application, |_| ()).expect(how),
                _ => {
                    // A second panic that left the run's end would end this
                    // process.
                    FAILS.set(how == "both panic");
                    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        platform.with_external(&mut application, |_| panic!("the host's own"))
                    }));
                    FAILS.set(false);
                    let payload = ran.expect_err("the panic is the host's to have");
                    assert_eq!(payload.downcast_ref::<&str>(), Some(&"the host's own"));
                }
            }
            assert_eq!(*seen.borrow(), [Lifecycle::Terminating], "{how}: told once");
            assert_eq!(saved(&store).as_deref(), Some("1"), "{how}: its answer is kept");
        }
    });
}

// Found by reading, in a second pass over the hosts: such a panic unwound
// `run`, and the failure that had ended it was lost.
#[test]
fn a_panic_in_answer_to_the_end_never_unwinds_the_run_and_its_first_failure_stays() {
    on_gtk(|| {
        let platform = crate::LinuxPlatform::new();
        let fail = || {
            let url = NOWHERE.to_owned();
            super::backend::post(super::backend::Work::Event(
                WindowId::PRIMARY,
                Event::DeepLink { url },
            ));
        };
        let hosts = ["a host's loop", "a host's widget", "a host that closes it", "one that asks"];
        for how in ["run"].into_iter().chain(hosts) {
            for (fails, again) in [(true, false), (true, true), (false, true)] {
                let case = format!("{how}, fails: {fails}, panics at the end: {again}");
                let seen = Seen::default();
                let store = MemoryStateStore::new();
                let mut application = draft(&seen, &store);
                FAILS.set(again);
                let run = || match how {
                    "run" => {
                        let options = crate::toolkit::RunOptions {
                            launch_url: fails.then(|| NOWHERE.to_owned()),
                            app_id: None,
                        };
                        if !fails {
                            glib::timeout_add_local_once(
                                Duration::from_millis(100),
                                crate::gtk::callbacks::callback!(
                                    "test quit",
                                    None,
                                    || (),
                                    move || super::backend::current().expect("it runs").quit()
                                ),
                            );
                        }
                        let ready = super::app::prepare(&application, &options)?.expect("alone");
                        let session = crate::desktop::Session::detect();
                        super::app::run_application(&mut application, ready, &options, &session)
                    }
                    "a host's widget" => platform
                        .embed(&mut application, |root| {
                            if fails {
                                fail();
                            }
                            root.take_error()
                        })?
                        .map_or(Ok(()), Err),
                    _ => platform
                        .with_external(&mut application, |guest| {
                            if fails {
                                fail();
                            }
                            // Taken before the end, it is the host's already.
                            let asked = (how == "one that asks").then(|| guest.take_error());
                            if how != "a host's loop" {
                                let closed = guest.close();
                                assert_eq!(closed.is_err(), again, "{case}: {closed:?}");
                            }
                            match asked.flatten() {
                                Some(first) => {
                                    let more = guest.take_error();
                                    assert!(more.is_none(), "{case}: {more:?}");
                                    Some(first)
                                }
                                None => guest.take_error(),
                            }
                        })?
                        .map_or(Ok(()), Err),
                };
                let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
                FAILS.set(false);
                let first = if fails { "a link it cannot follow" } else { "the component's own" };
                let ended = ended.unwrap_or_else(|_| panic!("{case}: unwound"));
                assert!(
                    matches!(&ended, Err(crate::Error::ComponentPanicked { message }) if message == first),
                    "{case}: {ended:?}"
                );
                assert_eq!(*seen.borrow(), [Lifecycle::Terminating], "{case}: told once");
                assert_eq!(saved(&store).as_deref(), Some("1"), "{case}: its answer is kept");
            }
        }
    });
}

/// Shows the link it was opened with.
struct Opened {
    link: String,
}

impl Component for Opened {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { link: "nothing yet".to_owned() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("link", &self.link)
    }
    fn update(&mut self, event: Event) {
        if let Event::DeepLink { url } = event {
            self.link = url;
        }
    }
}

// The first launch's link reached `update` and no window showed it.
#[test]
fn the_link_an_application_is_launched_with_is_shown_in_its_window() {
    on_gtk(|| {
        let shown = Rc::new(RefCell::new(None));
        let mut application =
            Application::new(Opened::new(()), Window::new("Opened", Size::new(200, 120)));
        let read = Rc::clone(&shown);
        // Asked for before the run, so it is answered once the run is up:
        // long after the link was told, and with nothing else that renders.
        glib::timeout_add_local_once(
            Duration::from_millis(500),
            crate::gtk::callbacks::callback!("test read", None, || (), move || {
                super::backend::post(super::backend::Work::Call(Box::new(move |registry| {
                    let label = registry.windows[&WindowId::PRIMARY]
                        .renderer
                        .widget(rustnative_core::NodeId::from_key("link"))
                        .and_then(|widget| {
                            widget.downcast_ref::<gtk::Label>().map(gtk::Label::text)
                        });
                    *read.borrow_mut() = label.map(|text| text.to_string());
                    if let Some(backend) = super::backend::current() {
                        backend.quit();
                    }
                })));
            }),
        );
        let options = crate::toolkit::RunOptions {
            launch_url: Some("notes://open/42".to_owned()),
            app_id: None,
        };
        let session = crate::desktop::Session::detect();
        let ready = super::app::prepare(&application, &options)
            .expect("a start with nothing in its way")
            .expect("no other instance to hand the link to");
        super::app::run_application(&mut application, ready, &options, &session)
            .expect("the run ends cleanly");
        assert_eq!(shown.borrow().as_deref(), Some("notes://open/42"));
    });
}

/// Where the child's GTK thread is stuck: `loop` (in a callback) or `end`
/// (in what it does as the run ends, where `save` only takes its time);
/// `nowhere` keeps writing instead, for
/// the probe of a real session's end ([`writes_until_it_ends`]).
const STUCK_IN: &str = "RUSTNATIVE_STUCK_IN";

/// Says so on standard output, and holds the GTK thread for good.
fn hang() {
    println!("stuck");
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// A component that does something when the run ends.
struct Stuck {
    at_the_end: fn(),
}

impl Component for Stuck {
    type Props = fn();
    type Message = ();
    fn new(at_the_end: fn()) -> Self {
        Self { at_the_end }
    }
    fn props(&self) -> &fn() {
        &self.at_the_end
    }
    fn set_props(&mut self, at_the_end: fn()) {
        self.at_the_end = at_the_end;
    }
    fn view(&self) -> Node {
        Node::label("stuck", "stuck")
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Lifecycle(Lifecycle::Terminating)) {
            (self.at_the_end)();
        }
    }
}

/// Changes a draft five times a second, in a file store in the directory
/// `RUSTNATIVE_STUCK_STORE`, and says what it heard if the run ends: what is
/// on disk after a logout, or after its display server is stopped, is what
/// the backend saved in time.
fn writes_until_it_ends() {
    let directory = std::env::var("RUSTNATIVE_STUCK_STORE").expect("a directory");
    let store = crate::FileStateStore::in_directory(directory).expect("a store");
    let seen = Seen::default();
    let application = Application::with_services(
        Draft::new(Rc::clone(&seen)),
        Window::new("Draft", Size::new(200, 120)),
        Services::default().with_state_store(Arc::new(store)),
    );
    let mut writes = 0_u32;
    glib::timeout_add_local(
        Duration::from_millis(200),
        crate::gtk::callbacks::callback!(
            "test draft",
            None,
            || glib::ControlFlow::Break,
            move || {
                writes += 1;
                println!("wrote {writes}");
                super::backend::post(super::backend::Work::Event(
                    WindowId::PRIMARY,
                    Event::DeepLink { url: "draft://typed".to_owned() },
                ));
                glib::ControlFlow::Continue
            }
        ),
    );
    crate::LinuxPlatform::new().run(application).expect("the run ends cleanly");
    println!("ended: {:?}", seen.borrow());
}

/// The application of [`Child::stuck_in`], in a process of its own.
#[test]
#[ignore = "the child of the tests below, run by them"]
fn child_runs_an_application_that_gets_stuck() {
    let place = std::env::var(STUCK_IN).expect("where to be stuck");
    if place == "nowhere" {
        return on_gtk(writes_until_it_ends);
    }
    on_gtk(move || {
        let at_the_end: fn() = match place.as_str() {
            "end" => hang,
            "save" => || {
                std::thread::sleep(Duration::from_millis(500));
                println!("saved");
            },
            _ => || (),
        };
        let application =
            Application::new(Stuck::new(at_the_end), Window::new("Stuck", Size::new(200, 120)));
        glib::timeout_add_local_once(
            Duration::from_millis(200),
            crate::gtk::callbacks::callback!("test hang", None, || (), move || {
                if place == "loop" {
                    hang();
                }
                println!("running");
            }),
        );
        crate::LinuxPlatform::new().run(application).expect("the run ends cleanly");
    });
}

/// A child process, killed when the test is done with it.
struct Child {
    process: std::process::Child,
    said: std::sync::mpsc::Receiver<String>,
}

impl Drop for Child {
    fn drop(&mut self) {
        drop(self.process.kill());
        drop(self.process.wait());
    }
}

impl Child {
    fn stuck_in(place: &str, limit: &str) -> Self {
        Self::stuck_with(place, limit, &[])
    }

    fn stuck_with(place: &str, limit: &str, environment: &[(&str, &str)]) -> Self {
        let mut process = std::process::Command::new(std::env::current_exe().expect("this binary"))
            .args([
                "gtk::lifecycle_integration::child_runs_an_application_that_gets_stuck",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(STUCK_IN, place)
            .env("RUSTNATIVE_LINUX_EXIT_SECONDS", limit)
            .envs(environment.iter().copied())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("the child starts");
        let lines = std::io::BufReader::new(process.stdout.take().expect("piped")).lines();
        let (saying, said) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            lines.map_while(Result::ok).try_for_each(|line| saying.send(line))
        });
        Self { process, said }
    }

    /// Waits for the line that ends with `word`, at most [`CHILD_LIMIT`];
    /// the test harness's own "running 1 test" is not the application's.
    fn says(&self, word: &str) {
        let until = std::time::Instant::now() + CHILD_LIMIT;
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            match self.said.recv_timeout(left) {
                Ok(line) if line.ends_with(word) => return,
                Ok(_) => {}
                Err(why) => panic!("the child did not say `{word}`: {why}"),
            }
        }
    }

    fn signal(&self, signal: &str) {
        let status = std::process::Command::new("kill")
            .args([signal, &self.process.id().to_string()])
            .status();
        assert!(status.is_ok_and(|status| status.success()), "kill runs");
    }

    /// How the child ends within `limit`; `None` when it does not.
    fn ends_within(&mut self, limit: Duration) -> Option<std::process::ExitStatus> {
        let until = std::time::Instant::now() + limit;
        while std::time::Instant::now() < until {
            if let Some(status) = self.process.try_wait().expect("a child") {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

// Review A1
#[test]
fn a_second_signal_ends_an_application_that_is_stuck() {
    // Its child has a window: `testing::alone_on_the_display`.
    on_gtk(|| {
        let mut child = Child::stuck_in("loop", "600");
        child.says("stuck");
        child.signal("-TERM");
        assert!(child.ends_within(Duration::from_millis(700)).is_none(), "the first one asks");
        child.signal("-HUP");
        assert!(child.ends_within(Duration::from_millis(700)).is_none(), "a hangup only waits");
        child.signal("-TERM");
        let status = child.ends_within(SOON).expect("the second one ends it");
        assert_eq!(status.code(), Some(128 + libc::SIGTERM));
    });
}

// Re-review R1: the terminal that closes and the session that ends, or a
// wrapper that passes on what the terminal sent already.
#[test]
fn one_ending_that_arrives_as_two_signals_still_saves() {
    // Its child has a window: `testing::alone_on_the_display`.
    on_gtk(|| {
        for (first, second) in [("-HUP", "-TERM"), ("-TERM", "-HUP"), ("-TERM", "-TERM")] {
            let mut child = Child::stuck_in("save", "600");
            child.says("running");
            child.signal(first);
            std::thread::sleep(Duration::from_millis(100));
            child.signal(second);
            child.says("saved");
            let status = child.ends_within(SOON).expect("it ends by itself");
            assert_eq!(status.code(), Some(0), "{first} and {second}");
        }
    });
}

// The window's thread waited for the system bus before the first window,
// without a limit.
#[test]
fn an_application_starts_while_the_system_bus_says_nothing() {
    // Its child has a window: `testing::alone_on_the_display`.
    on_gtk(|| {
        let directory = std::env::temp_dir().join(format!("rn-silent-bus-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a directory");
        let socket = directory.join("bus");
        // Connections are taken, and nobody answers on them.
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("a socket");
        let address = format!("unix:path={}", socket.display());
        let child = Child::stuck_with("running", "600", &[("DBUS_SYSTEM_BUS_ADDRESS", &address)]);
        let (send, heard) = std::sync::mpsc::channel();
        let process = child.process.id();
        let limit = std::thread::spawn(move || {
            if heard.recv_timeout(SOON).is_err() {
                // Ends the wait below, and with it the test, as failed.
                drop(
                    std::process::Command::new("kill")
                        .args(["-KILL", &process.to_string()])
                        .status(),
                );
            }
        });
        child.says("running");
        send.send(()).expect("the limit waits");
        limit.join().expect("the limit");
        drop((child, listener));
        std::fs::remove_dir_all(&directory).expect("the directory goes");
    });
}

// Review A1: also in what the application does as it ends.
#[test]
fn an_application_that_does_not_end_after_a_signal_is_ended_at_its_time_limit() {
    // Its child has a window: `testing::alone_on_the_display`.
    on_gtk(|| {
        let mut child = Child::stuck_in("end", "2");
        child.says("running");
        child.signal("-INT");
        child.says("stuck");
        let status = child.ends_within(SOON).expect("the time limit ends it");
        assert_eq!(status.code(), Some(128 + libc::SIGINT));
    });
}

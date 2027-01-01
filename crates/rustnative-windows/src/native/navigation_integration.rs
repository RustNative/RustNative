//! Milestone 30 native integration tests: hidden screens, native tab bars,
//! lifecycle flushing, second-instance deep links, and window placement —
//! against real windows, through the production message loop.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use rustnative_core::persistence::SAVE_DELAY;
use rustnative_core::{
    Application, Clock as _, Component, ComponentContext, Event, KeyCode, LayoutStyle, Lifecycle,
    MemoryStateStore, Node, NodeId, PanicPolicy, Persisted, ServiceError, Services, Size,
    StateChange, StateStore, SystemClock, Window, WindowId,
};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::Controls::TCM_GETITEMRECT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, VK_DELETE, VK_TAB};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetWindowPos, WM_ENDSESSION, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_POWERBROADCAST,
    WM_QUERYENDSESSION,
};

use super::harness::NativeHarness;
use super::lifecycle::saved_placement;
use super::single_instance::{Launch, launch};
use super::test_support::who_has_what;

#[derive(Clone, PartialEq, Default)]
struct Log {
    events: Rc<RefCell<Vec<String>>>,
}

/// Two tabs, each a page with a button; only the selected page is shown.
/// Also persists how many times a tab was chosen, and logs lifecycle
/// events and deep links.
struct Tabbed {
    log: Log,
    selected: usize,
    choices: Option<Persisted<u32>>,
    /// How many lifecycle changes it heard of, counted as it hears them.
    heard: Option<Persisted<u32>>,
}

impl Component for Tabbed {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, selected: 0, choices: None, heard: None }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::label("unused", "")
    }

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.choices = Some(context.persisted("choices", 0u32));
        self.heard = Some(context.persisted("heard", 0u32));
        Node::column(
            "root",
            [
                Node::tab_bar("tabs", ["First", "Second"], self.selected, LayoutStyle::new()),
                Node::column("page-0", [Node::button("button-0", "On the first page")])
                    .hidden(self.selected != 0),
                Node::column("page-1", [Node::button("button-1", "On the second page")])
                    .hidden(self.selected != 1),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        let mut events = self.log.events.borrow_mut();
        match event {
            Event::TabSelected { index, .. } => {
                events.push(format!("tab {index}"));
                self.selected = index;
                if let Some(choices) = &self.choices {
                    choices.update(|count| *count += 1);
                }
            }
            Event::Lifecycle(lifecycle) => {
                events.push(format!("{lifecycle:?}"));
                if let Some(heard) = &self.heard {
                    heard.update(|count| *count += 1);
                }
            }
            Event::DeepLink { url } => events.push(format!("link {url}")),
            _ => {}
        }
    }
}

fn application(log: &Log, store: &(impl StateStore + Clone + 'static)) -> Application {
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    Application::with_services(
        Tabbed::new(log.clone()),
        Window::new("tabs", Size::new(360, 300)),
        services,
    )
}

fn visible(hwnd: HWND) -> bool {
    super::context::window_state(hwnd).1
}

fn rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a live window; `rect` is exclusively borrowed.
    let read = unsafe { GetWindowRect(hwnd, &raw mut rect) } != 0;
    assert!(read, "GetWindowRect on a live window must succeed");
    rect
}

/// Clicks tab `index` of the tab control the way a mouse does: a press and
/// release in the middle of that tab's own rectangle.
fn click_tab(harness: &mut NativeHarness, tabs: HWND, index: usize) {
    let mut item = RECT::default();
    // SAFETY: `tabs` is a live tab control; `item` receives the tab's
    // rectangle in the control's client coordinates.
    let found = unsafe { SendMessageW(tabs, TCM_GETITEMRECT, index, (&raw mut item) as isize) };
    assert!(found != 0, "tab {index} exists");
    let (x, y) = (i32::midpoint(item.left, item.right), i32::midpoint(item.top, item.bottom));
    let point = (isize::try_from(y).unwrap() << 16) | isize::try_from(x).unwrap();
    harness.post(tabs, WM_LBUTTONDOWN, 1, point);
    harness.post(tabs, WM_LBUTTONUP, 0, point);
}

#[test]
fn choosing_a_tab_is_reported_and_only_its_page_is_shown() {
    let log = Log::default();
    let store = MemoryStateStore::new();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs");
    let page_0 = harness.expect_control(WindowId::PRIMARY, "page-0");
    let page_1 = harness.expect_control(WindowId::PRIMARY, "page-1");
    assert!(visible(page_0) && !visible(page_1), "the second page starts hidden");

    click_tab(&mut harness, tabs, 1);

    assert_eq!(*log.events.borrow(), vec!["tab 1".to_owned()]);
    assert_eq!(super::rendering::tabs::selection(tabs), Some(1));
    assert!(!visible(page_0) && visible(page_1), "the pages swapped");
    assert_eq!(
        harness.expect_control(WindowId::PRIMARY, "page-0"),
        page_0,
        "a hidden page is kept, not destroyed"
    );
}

#[test]
fn a_hidden_page_is_skipped_by_tab_traversal() {
    let log = Log::default();
    let store = MemoryStateStore::new();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let hidden_button = harness.expect_control(WindowId::PRIMARY, "button-1");

    // Tab through every stop, twice round.
    let mut reached_hidden = false;
    for _ in 0..6 {
        harness.press_key(WindowId::PRIMARY, u32::from(VK_TAB));
        // SAFETY: `GetFocus` takes no arguments.
        reached_hidden |= unsafe { GetFocus() } == hidden_button;
    }
    assert!(!reached_hidden, "focus never lands on a control nobody can see");
}

/// Rows of buttons; Delete removes the focused one.
struct Rows(Vec<&'static str>);

impl Component for Rows {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(vec!["a", "b", "c", "d"])
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("rows", self.0.iter().map(|key| Node::button(*key, *key)))
    }
    fn update(&mut self, event: Event) {
        if let Event::KeyDown { target: Some(target), key: KeyCode::Delete, .. } = event {
            self.0.retain(|key| target != NodeId::from_key(key));
        }
    }
}

// U36 M9: hosts disagreed on where Tab goes once the focused node is gone.
#[test]
fn tab_after_the_focused_row_was_deleted_goes_to_its_neighbour() {
    let window = Window::new("rows", Size::new(300, 200));
    let mut application = Application::new(Rows::new(()), window);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    // SAFETY: `GetFocus` takes no arguments.
    let focus = || unsafe { GetFocus() };
    for _ in 0..3 {
        harness.press_key(WindowId::PRIMARY, u32::from(VK_TAB));
    }
    assert_eq!(focus(), harness.expect_control(WindowId::PRIMARY, "c"), "{}", who_has_what());
    harness.press_key(WindowId::PRIMARY, u32::from(VK_DELETE));
    assert!(harness.control(WindowId::PRIMARY, "c").is_none(), "the row is gone");
    harness.press_key(WindowId::PRIMARY, u32::from(VK_TAB));
    assert_eq!(focus(), harness.expect_control(WindowId::PRIMARY, "d"), "{}", who_has_what());
}

#[test]
fn ending_the_session_flushes_state_before_the_application_is_told() {
    let log = Log::default();
    let store = MemoryStateStore::new();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs");
    click_tab(&mut harness, tabs, 1);
    assert!(store.keys().iter().all(|key| !key.ends_with("#choices")), "buffered, not written");

    let window = harness.hwnd(WindowId::PRIMARY);
    let answer = harness.send(window, WM_QUERYENDSESSION, 0, 0);

    assert_eq!(answer, 1, "the session may end");
    let key = store.keys().into_iter().find(|key| key.ends_with("#choices")).expect("written");
    assert_eq!(store.load(&key).unwrap().as_deref(), Some(&b"1"[..]));
    // Told only once Windows says the session ends (L6-F23).
    let terminating = format!("{:?}", Lifecycle::Terminating);
    assert!(!log.events.borrow().contains(&terminating), "asked is not ended");
    harness.send(window, WM_ENDSESSION, 1, 0);
    assert!(log.events.borrow().contains(&terminating));
}

#[test]
fn low_memory_flushes_state_before_the_application_is_told() {
    let log = Log::default();
    let store = MemoryStateStore::new();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs");
    click_tab(&mut harness, tabs, 1);

    // What the watcher thread posts when the memory resource notification
    // is signalled; the notification itself cannot be provoked in a test.
    let window = harness.hwnd(WindowId::PRIMARY);
    harness.send(window, super::memory_watch::WM_FRAMEWORK_LOW_MEMORY, 0, 0);

    assert!(store.keys().iter().any(|key| key.ends_with("#choices")), "flushed first");
    assert!(log.events.borrow().contains(&format!("{:?}", Lifecycle::LowMemory)));
}

// Plan task 0.4: what a component writes in answer is on the disk before the
// message returns. Windows may end or suspend the process right after, and
// the idle flush would come too late.
#[test]
fn what_is_written_in_answer_to_a_lifecycle_change_is_flushed_too() {
    let log = Log::default();
    let store = MemoryStateStore::new();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let heard = || {
        let key = store.keys().into_iter().find(|key| key.ends_with("#heard"))?;
        store.load(&key).unwrap()
    };
    let suspend = usize::try_from(PBT_APMSUSPEND).unwrap();
    let resume = usize::try_from(PBT_APMRESUMEAUTOMATIC).unwrap();
    for (nth, (message, wparam)) in [
        (super::memory_watch::WM_FRAMEWORK_LOW_MEMORY, 0),
        (WM_POWERBROADCAST, suspend),
        (WM_POWERBROADCAST, resume),
        (WM_ENDSESSION, 1),
    ]
    .into_iter()
    .enumerate()
    {
        harness.send(window, message, wparam, 0);
        let written = heard().map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let told = log.events.borrow().last().cloned();
        assert_eq!(written, Some((nth + 1).to_string()), "written in answer to {told:?}");
    }
}

/// What the windows of an application heard of its life: each a name, and
/// what it was told.
type Told = Rc<RefCell<Vec<(&'static str, Lifecycle)>>>;

/// Notes what it is told of the application's life, and writes a draft in
/// answer, as one that saves on exit does.
struct Drafting {
    name: &'static str,
    told: Told,
    draft: Option<Persisted<String>>,
    /// Panics once it has answered.
    panics: bool,
}

impl Component for Drafting {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { name: "", told: Told::default(), draft: None, panics: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("name", self.name)
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.draft = Some(context.persisted("draft", String::new()));
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let Event::Lifecycle(lifecycle) = event {
            self.told.borrow_mut().push((self.name, lifecycle));
            if let Some(draft) = &self.draft {
                draft.set(&format!("{lifecycle:?}"));
            }
            assert!(!self.panics, "a component's own, on purpose");
        }
    }
}

/// Only the primary window's components were told that the machine sleeps or
/// that the session ends, and a draft another window saves then was lost
/// (L3-F4). Windows sends both to every top-level window in turn, in an
/// order of its own: each window's root hears it once.
#[test]
fn every_window_hears_that_the_machine_sleeps_or_the_session_ends() {
    let told = Told::default();
    let store = MemoryStateStore::new();
    let of = |name| Drafting { name, told: told.clone(), draft: None, panics: false };
    let window = |name: &'static str| Window::new(name, Size::new(240, 120)).with_state_key(name);
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    let mut application = Application::with_services(of("first"), window("first"), services);
    let second = application.open_window(of("second"), window("second"), None);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let (first, second) = (harness.hwnd(WindowId::PRIMARY), harness.hwnd(second));
    let power = |event: u32| (WM_POWERBROADCAST, usize::try_from(event).unwrap());
    let drafts = || {
        ["first", "second"].map(|name| {
            let bytes = store.load(&format!("{name}#draft")).unwrap().unwrap_or_default();
            String::from_utf8(bytes).unwrap()
        })
    };

    for ((message, wparam), windows, lifecycle) in [
        (power(PBT_APMSUSPEND), [first, second], Lifecycle::Suspending),
        (power(PBT_APMRESUMEAUTOMATIC), [first, second], Lifecycle::Resuming),
        (power(PBT_APMSUSPEND), [second, first], Lifecycle::Suspending),
        ((WM_ENDSESSION, 1), [second, first], Lifecycle::Terminating),
    ] {
        for window in windows {
            harness.send(window, message, wparam, 0);
        }
        assert_eq!(told.take(), [("first", lifecycle), ("second", lifecycle)], "{lifecycle:?}");
        if lifecycle != Lifecycle::Resuming {
            let draft = format!("\"{lifecycle:?}\"");
            assert_eq!(drafts(), [draft.clone(), draft], "what each wrote in answer is kept");
        }
    }
    // The watcher of the machine's memory posts to the primary window alone.
    harness.send(first, super::memory_watch::WM_FRAMEWORK_LOW_MEMORY, 0, 0);
    let low = Lifecycle::LowMemory;
    assert_eq!(told.take(), [("first", low), ("second", low)]);
}

/// A component that panicked in answer to the session's end took the second
/// save from every window (L3-F3): Windows may end the process before the run
/// saves at its own end.
#[test]
fn a_component_that_panics_as_the_session_ends_keeps_no_draft_from_the_disk() {
    let told = Told::default();
    let store = MemoryStateStore::new();
    let of = |name, panics| Drafting { name, told: told.clone(), draft: None, panics };
    let window = |name: &'static str| Window::new(name, Size::new(240, 120)).with_state_key(name);
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    let mut application = Application::with_services(of("first", true), window("first"), services);
    application.open_window(of("second", false), window("second"), None);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    harness.send(harness.hwnd(WindowId::PRIMARY), WM_ENDSESSION, 1, 0);

    let ends = Lifecycle::Terminating;
    assert_eq!(told.take(), [("first", ends), ("second", ends)]);
    for name in ["first", "second"] {
        let draft = store.load(&format!("{name}#draft")).unwrap();
        assert_eq!(draft.as_deref(), Some(&b"\"Terminating\""[..]), "{name}");
    }
}

/// A store that panics at the next write of a key that ends in what it holds.
#[derive(Clone, Default)]
struct Breaks {
    inner: MemoryStateStore,
    next: Arc<Mutex<Option<&'static str>>>,
}

impl Breaks {
    fn write(&self, key: &str) {
        let mut next = self.next.lock().unwrap();
        let breaks = next.is_some_and(|end| key.ends_with(end));
        if breaks {
            *next = None;
        }
        // Not poisoned: the next write asks again.
        drop(next);
        assert!(!breaks, "the store's own, on purpose");
    }
}

impl StateStore for Breaks {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.write(key);
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.write(key);
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.write(key);
        self.inner.update(key, change)
    }
}

// L3-F3, for the store: what it panicked over is written with the next save.
#[test]
fn a_store_that_panics_as_the_session_ends_is_asked_again() {
    let log = Log::default();
    let store = Breaks::default();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs");
    let window = harness.hwnd(WindowId::PRIMARY);
    let refused = |step: &str| {
        let failures = super::win32::failures();
        assert!(
            matches!(&failures[..], [one] if one.contains("flush_state")),
            "{step}: {failures:?}"
        );
    };

    // The session may go on: the timer asks again.
    click_tab(&mut harness, tabs, 1);
    *store.next.lock().unwrap() = Some("#choices");
    harness.send(window, WM_QUERYENDSESSION, 0, 0);
    refused("asked");
    assert_eq!(stored(&store.inner, "main"), None);
    assert!(harness.next_save().is_some(), "it is saved without another event");

    // It ends: the save after the components were told is the last.
    *store.next.lock().unwrap() = Some("#choices");
    harness.send(window, WM_ENDSESSION, 1, 0);
    refused("ended");
    assert_eq!(stored(&store.inner, "main").as_deref(), Some("1"));
    assert!(log.events.borrow().contains(&format!("{:?}", Lifecycle::Terminating)));
}

/// The run did not end where the application goes on after a panic: the store
/// panicked over the window's place, and the rest of its end was left out.
#[test]
fn a_store_that_panics_over_the_place_of_the_last_window_lets_the_run_end() {
    let store = Breaks::default();
    let mut application = application(&Log::default(), &store);
    application.set_panic_policy(PanicPolicy::ReportAndContinue);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    *store.next.lock().unwrap() = Some("window-placement/primary");
    harness.request_close(WindowId::PRIMARY);
    assert_eq!(*store.next.lock().unwrap(), None, "it was asked to keep the place");
    assert!(harness.is_destroyed(WindowId::PRIMARY) && harness.quit_requested());
    let failures = super::win32::failures();
    assert!(
        matches!(&failures[..], [one] if one.contains("save(window placement)")),
        "{failures:?}"
    );
}

/// Pumps, with no event of a person, until `done`.
fn pump_until(
    harness: &mut NativeHarness,
    what: &str,
    mut done: impl FnMut(&NativeHarness) -> bool,
) {
    let started = Instant::now();
    while !done(harness) {
        assert!(started.elapsed() < Duration::from_secs(20), "waited for {what}");
        harness.pump();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn stored(store: &MemoryStateStore, window: &str) -> Option<String> {
    let value = store.load(&format!("{window}#choices")).unwrap()?;
    Some(String::from_utf8(value).unwrap())
}

// U51k second review 10: an application that never rests never saved.
#[test]
fn writes_are_saved_while_the_application_goes_on() {
    let log = Log::default();
    let store = MemoryStateStore::new();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs");
    assert_eq!(harness.next_save(), None, "nothing waits");
    let started = Instant::now();
    for index in [1, 0].into_iter().cycle() {
        click_tab(&mut harness, tabs, index);
        if stored(&store, "main").is_some() {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "every event put the save off");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A store on a disk so slow that a save waits to be let through.
#[derive(Clone)]
struct SlowDisk {
    inner: MemoryStateStore,
    /// Closed until the test lets go of its end.
    gate: Arc<Mutex<mpsc::Receiver<()>>>,
    asked: Arc<AtomicBool>,
    saves: Arc<Mutex<Vec<String>>>,
}

impl SlowDisk {
    fn wait(&self, key: &str) {
        if key.ends_with("#choices") {
            self.asked.store(true, Ordering::SeqCst);
            // An end, so that a window that waits fails the test, and does
            // not hang it.
            let opened = self.gate.lock().unwrap().recv_timeout(Duration::from_secs(5));
            assert!(opened.is_err(), "nothing is sent, the end is dropped");
        }
    }
}

impl StateStore for SlowDisk {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.wait(key);
        if key.ends_with("#choices") {
            self.saves.lock().unwrap().push(String::from_utf8_lossy(value).into_owned());
        }
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.wait(key);
        self.inner.update(key, change)
    }
}

// U43 re-review 1: the idle flush made its writes on the window's thread, so
// a person's next key press waited for the disk.
#[test]
fn a_save_does_not_wait_for_a_slow_disk_and_the_end_of_the_session_does() {
    let log = Log::default();
    let (open, gate) = mpsc::channel();
    let store = SlowDisk {
        inner: MemoryStateStore::new(),
        gate: Arc::new(Mutex::new(gate)),
        asked: Arc::default(),
        saves: Arc::default(),
    };
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs");
    let window = harness.hwnd(WindowId::PRIMARY);
    let saves = || store.saves.lock().unwrap().clone();

    click_tab(&mut harness, tabs, 1);
    pump_until(&mut harness, "the save", |_| store.asked.load(Ordering::SeqCst));
    // Changed again while the first value is on its way.
    click_tab(&mut harness, tabs, 0);
    assert!(saves().is_empty(), "the window waited for the disk");

    drop(open);
    harness.send(window, WM_QUERYENDSESSION, 0, 0);
    assert_eq!(saves(), ["1", "2"], "both are written, the newest last");
}

/// A store that refuses its first write of the count, and how many were
/// asked for.
#[derive(Clone, Default)]
struct FullDisk {
    inner: MemoryStateStore,
    asked: Arc<AtomicUsize>,
}

impl StateStore for FullDisk {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        if key.ends_with("#choices") && self.asked.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(ServiceError::new("the disk is full"));
        }
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.inner.update(key, change)
    }
}

// U51k review: a save the store refused waited for a person's next event.
#[test]
fn a_refused_save_is_made_again_after_a_longer_pause_and_no_event() {
    let log = Log::default();
    let store = FullDisk::default();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs");
    click_tab(&mut harness, tabs, 1);
    pump_until(&mut harness, "the first save", |_| store.asked.load(Ordering::SeqCst) == 1);
    // Its pause is twice the first one.
    pump_until(&mut harness, "a longer pause", |harness| {
        let next = harness.next_save().unwrap_or_default();
        next.saturating_sub(SystemClock.now()) > SAVE_DELAY.mul_f32(1.5)
    });
    pump_until(&mut harness, "the second save", |_| stored(&store.inner, "main").is_some());
    pump_until(&mut harness, "nothing to save", |harness| harness.next_save().is_none());
}

// U51k second review 4: the timer was the window's, and went with it.
#[test]
fn what_a_closed_window_could_not_save_is_saved_without_it() {
    let log = Log::default();
    let store = FullDisk::default();
    let mut application = application(&log, &store);
    let second = application.open_window(
        Tabbed::new(log.clone()),
        Window::new("second", Size::new(360, 300)).with_state_key("second"),
        None,
    );
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(second, "tabs");
    click_tab(&mut harness, tabs, 1);
    harness.request_close(second);
    assert!(harness.is_destroyed(second));
    assert_eq!(store.asked.load(Ordering::SeqCst), 1, "refused as it closed");
    pump_until(&mut harness, "the save", |_| stored(&store.inner, "second").is_some());
}

// U51k second review 4: one that was not set counted as one that is.
#[test]
fn a_timer_that_could_not_be_set_is_asked_for_with_the_next_event() {
    let log = Log::default();
    let store = MemoryStateStore::new();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs");
    super::save_timer::NO_TIMERS.set(true);
    click_tab(&mut harness, tabs, 1);
    super::save_timer::NO_TIMERS.set(false);
    let failures = super::win32::failures();
    assert!(
        !failures.is_empty() && failures.iter().all(|failed| failed.contains("SetTimer(save)"))
    );
    assert_eq!(harness.next_save(), None, "none is armed");
    click_tab(&mut harness, tabs, 0);
    pump_until(&mut harness, "the save", |_| stored(&store, "main").is_some());
}

#[test]
fn a_second_launch_hands_its_link_to_the_first_instance() {
    let log = Log::default();
    let store = MemoryStateStore::new();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    // Claimed under the harness's lock, and released before it (declared
    // after it): the listener is a window, a USER object
    // (`harness::exclusive`).
    let app_id = format!("rust-native-test.{}", std::process::id());
    let Ok(Launch::Instance(_instance)) = launch(&app_id, "") else {
        panic!("this process is the first")
    };

    // What `run_application` does in a second process: hand the URL over.
    let second = launch(&app_id, "myapp://open/7");
    assert!(matches!(second, Ok(Launch::HandedOver)), "the listener was found: {second:?}");
    harness.pump();

    assert!(log.events.borrow().contains(&"link myapp://open/7".to_owned()));
}

/// A store that cannot be read: an antivirus program or a backup holds its
/// files.
#[derive(Clone, Default)]
struct Held(MemoryStateStore);

impl StateStore for Held {
    fn load(&self, _: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Err(ServiceError::new("another program holds the file"))
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.0.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.0.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.0.update(key, change)
    }
}

// L3-F17: it was taken for a window that was never placed, and closing wrote
// the default place over the person's.
#[test]
fn a_placement_that_cannot_be_read_is_not_replaced_when_the_window_closes() {
    let place = |store: &MemoryStateStore| {
        saved_placement(store).map(|(place, _)| (place.left, place.top, place.right, place.bottom))
    };
    let store = MemoryStateStore::new();
    let run = |store: &dyn Fn(&Log) -> Application, at: Option<i32>| {
        let mut application = store(&Log::default());
        // SAFETY: `application` is declared first, so it outlives the harness.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        if let Some(at) = at {
            let window = harness.hwnd(WindowId::PRIMARY);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            // SAFETY: `window` is live; plain values.
            unsafe { SetWindowPos(window, std::ptr::null_mut(), at, at, 420, 330, flags) };
        }
        harness.request_close(WindowId::PRIMARY);
    };
    run(&|log| application(log, &store), Some(140));
    let placed = place(&store).expect("saved when the window closed");
    run(&|log| application(log, &Held(store.clone())), None);
    assert_eq!(place(&store), Some(placed), "what is stored is kept");
    // It can be read again, and the window is moved.
    run(&|log| application(log, &store), Some(90));
    assert_ne!(place(&store), Some(placed));
}

#[test]
fn the_primary_window_reopens_where_it_was_closed() {
    let store = MemoryStateStore::new();
    let placed = {
        let log = Log::default();
        let mut application = application(&log, &store);
        // SAFETY: `application` is declared first, so it outlives the harness.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let window = harness.hwnd(WindowId::PRIMARY);
        // SAFETY: `window` is live; plain values.
        unsafe {
            SetWindowPos(
                window,
                std::ptr::null_mut(),
                140,
                120,
                420,
                330,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        let placed = rect(window);
        harness.request_close(WindowId::PRIMARY);
        placed
    };
    let (saved, maximized) = saved_placement(&store).expect("saved when the window closed");
    assert_eq!(
        (saved.left, saved.top, saved.right, saved.bottom),
        (placed.left, placed.top, placed.right, placed.bottom)
    );
    assert!(!maximized);

    let log = Log::default();
    let mut application = application(&log, &store);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let reopened = rect(harness.hwnd(WindowId::PRIMARY));
    assert_eq!(
        (reopened.left, reopened.top, reopened.right, reopened.bottom),
        (placed.left, placed.top, placed.right, placed.bottom),
        "restored to the same place and size"
    );
}

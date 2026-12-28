//! What a window takes with it when it closes, what every window hears, and
//! the host traits every window reads.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rustnative_core::services::ServiceError;
use rustnative_core::{
    Application, Capability, Component, ComponentContext, Event, Lifecycle, MemoryStateStore,
    MotionPreference, Node, Persisted, PlatformCapabilities, Services, Size, StateChange,
    StateStore, Window, WindowId, keys,
};

/// Writes a persisted value on every click, and records lifecycle events.
struct Saver {
    value: Option<Persisted<u32>>,
    seen: Rc<RefCell<Vec<Lifecycle>>>,
}

impl Component for Saver {
    type Props = Rc<RefCell<Vec<Lifecycle>>>;
    type Message = ();
    fn new(seen: Self::Props) -> Self {
        Self { value: None, seen }
    }
    fn props(&self) -> &Self::Props {
        &self.seen
    }
    fn set_props(&mut self, seen: Self::Props) {
        self.seen = seen;
    }
    fn view(&self) -> Node {
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let value = context.persisted("value", 0u32);
        let node = Node::button("save", value.get().to_string());
        self.value = Some(value);
        node
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => {
                if let Some(value) = &self.value {
                    value.update(|value| *value += 1);
                }
            }
            Event::Lifecycle(lifecycle) => {
                // "Save the draft on exit": the most common reaction.
                if let (Lifecycle::Terminating, Some(value)) = (lifecycle, &self.value) {
                    value.set(&99);
                }
                self.seen.borrow_mut().push(lifecycle);
            }
            _ => {}
        }
    }
}

fn save_button(application: &Application, window: WindowId) -> rustnative_core::NodeId {
    application.view_for(window).expect("open").id()
}

/// A store that refuses writes until told otherwise.
#[derive(Default)]
struct Flaky {
    refuse: AtomicBool,
    saved: Mutex<Vec<String>>,
}

impl StateStore for Flaky {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Ok(None)
    }
    fn save(&self, key: &str, _value: &[u8]) -> Result<(), ServiceError> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err(ServiceError::new("the disk is full"));
        }
        self.saved.lock().expect("lock").push(key.to_owned());
        Ok(())
    }
    fn remove(&self, _key: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        match change(None) {
            StateChange::Save(value) => self.save(key, &value),
            _ => Ok(()),
        }
    }
}

#[test]
fn closing_a_window_flushes_what_it_saved() {
    let store = MemoryStateStore::new();
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut application = Application::with_services(
        Saver::new(seen.clone()),
        Window::new("primary", Size::new(100, 100)),
        services,
    );
    let second = application.open_window(
        Saver::new(seen),
        Window::new("second", Size::new(100, 100)).with_state_key("second"),
        None,
    );
    let button = save_button(&application, second);
    application.dispatch_to_window(second, Event::Click { target: button });
    assert!(application.has_unsaved_state());

    application.close_window(second);
    assert!(!application.has_unsaved_state());
    assert_eq!(store.keys().len(), 1, "the closed window's write reached the store");
}

#[test]
fn a_refused_write_from_a_closed_window_is_retried() {
    let store = Arc::new(Flaky::default());
    store.refuse.store(true, Ordering::SeqCst);
    let services = Services::default().with_state_store(store.clone());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut application = Application::with_services(
        Saver::new(seen.clone()),
        Window::new("primary", Size::new(100, 100)),
        services,
    );
    let second = application.open_window(
        Saver::new(seen),
        Window::new("second", Size::new(100, 100)).with_state_key("second"),
        None,
    );
    let button = save_button(&application, second);
    application.dispatch_to_window(second, Event::Click { target: button });
    application.close_window(second);
    assert!(application.has_unsaved_state(), "kept, not dropped with the tree");

    store.refuse.store(false, Ordering::SeqCst);
    application.flush_state().expect("the store accepts writes again");
    assert!(!application.has_unsaved_state());
    assert_eq!(store.saved.lock().expect("lock").len(), 1);
}

/// A store that keeps what it is given, and refuses all writes for a time.
#[derive(Default)]
struct Refusing {
    refuse: AtomicBool,
    kept: MemoryStateStore,
}

impl Refusing {
    fn asked(&self) -> Result<&MemoryStateStore, ServiceError> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err(ServiceError::new("the disk is full"));
        }
        Ok(&self.kept)
    }
}

impl StateStore for Refusing {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.kept.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.asked()?.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.asked()?.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.asked()?.update(key, change)
    }
}

// L3-RP4: the older value of a closed window was written over the newer one
// of the window opened again under its key.
#[test]
fn a_window_opened_again_goes_on_from_what_the_store_refused() {
    let store = Arc::new(Refusing::default());
    let services = Services::default().with_state_store(store.clone());
    let mut application = Application::with_services(
        Saver::new(Rc::default()),
        Window::new("primary", Size::new(100, 100)),
        services,
    );
    let open = |application: &mut Application| {
        application.open_window(
            Saver::new(Rc::default()),
            Window::new("second", Size::new(100, 100)).with_state_key("second"),
            None,
        )
    };
    let click = |application: &mut Application, window| {
        let button = save_button(application, window);
        application.dispatch_to_window(window, Event::Click { target: button });
    };
    store.refuse.store(true, Ordering::SeqCst);
    // Twice, so what was taken over is refused, kept and taken over too.
    for _ in 0..2 {
        let window = open(&mut application);
        click(&mut application, window);
        application.close_window(window);
        assert!(application.has_unsaved_state());
    }
    let window = open(&mut application);
    let reopened = shown(&application, window);
    click(&mut application, window);
    let newest = shown(&application, window);

    store.refuse.store(false, Ordering::SeqCst);
    application.flush_state().expect("the store accepts writes again");
    assert!(!application.has_unsaved_state());
    let saved = store.kept.load("second#value").unwrap().unwrap();
    assert_eq!(String::from_utf8(saved).unwrap(), newest, "the newest value is the one saved");
    assert_eq!((reopened.as_str(), newest.as_str()), ("2", "3"), "the refused value is shown");
}

/// What the error log was told in this process.
static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

// L3-RP4, beside it: what went wrong in a window went with it.
#[test]
fn a_window_that_closed_is_still_reported() {
    rustnative_core::log::set_error_log(|line| LOGGED.lock().unwrap().push(line.to_owned()));
    let services = Services::default().with_state_store(Arc::new(MemoryStateStore::new()));
    let mut application = Application::with_services(
        Saver::new(Rc::default()),
        Window::new("primary", Size::new(100, 100)),
        services,
    );
    for title in ["Closed first", "Closed second"] {
        let window = Window::new(title, Size::new(100, 100));
        let window = application.open_window(Saver::new(Rc::default()), window, None);
        application.close_window(window);
        let says = format!("`{title}` does not persist");
        let told = LOGGED.lock().unwrap().iter().filter(|line| line.contains(&says)).count();
        assert_eq!(told, 1, "{title}");
    }
    application.flush_state().expect("reported once");
}

#[test]
fn every_window_hears_the_lifecycle() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut application =
        Application::new(Saver::new(seen.clone()), Window::new("primary", Size::new(100, 100)));
    application.open_window(
        Saver::new(seen.clone()),
        Window::new("second", Size::new(100, 100)),
        None,
    );
    application.lifecycle(Lifecycle::LowMemory).expect("no store, nothing to fail");
    assert_eq!(*seen.borrow(), vec![Lifecycle::LowMemory, Lifecycle::LowMemory]);
}

/// Reads reduced motion and the capabilities from the environment.
struct Reader;

impl Component for Reader {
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
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let motion = context.env(&keys::REDUCED_MOTION);
        let clipboard = context.capabilities().supports(Capability::Clipboard);
        Node::label("read", format!("{motion:?} {clipboard}"))
    }
    fn update(&mut self, _event: Event) {}
}

fn read(application: &Application) -> String {
    let Node::Label(label) = application.view() else { panic!("a label") };
    label.text().to_owned()
}

#[test]
fn reduced_motion_is_one_channel() {
    let mut application = Application::new(Reader, Window::new("reader", Size::new(100, 100)));
    application.set_motion_preference(MotionPreference::Reduced);
    assert!(read(&application).starts_with("Reduced"), "the environment follows the preference");
    application.set_environment(&keys::REDUCED_MOTION, MotionPreference::Full);
    assert_eq!(
        application.motion_preference(),
        MotionPreference::Full,
        "the timelines follow the environment"
    );
}

/// Counts its renders, and asks for the preference the short way.
struct Asker(u32);

impl Component for Asker {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.0 += 1;
        Node::label("read", format!("{:?} {}", context.motion_preference(), self.0))
    }
    fn update(&mut self, _event: Event) {}
}

// Task 3.6: `ComponentContext::motion_preference` had a channel of its own,
// which did not render the component again and which one window's own
// setting never reached.
#[test]
fn a_component_that_asks_for_the_motion_preference_follows_it() {
    let mut application = Application::new(Asker(0), Window::new("asker", Size::new(100, 100)));
    assert_eq!(read(&application), "Full 1");
    application.set_motion_preference(MotionPreference::Reduced);
    application.pump_tasks();
    assert_eq!(read(&application), "Reduced 2");
    application.set_window_environment(
        WindowId::PRIMARY,
        &keys::REDUCED_MOTION,
        MotionPreference::Full,
    );
    application.pump_tasks();
    assert_eq!(read(&application), "Full 3");
}

#[test]
fn capabilities_reach_components_through_the_environment() {
    let mut application = Application::new(Reader, Window::new("reader", Size::new(100, 100)));
    assert!(read(&application).ends_with("false"));
    application
        .set_environment(&keys::CAPABILITIES, PlatformCapabilities::new([Capability::Clipboard]));
    assert!(read(&application).ends_with("true"));
}

// L3-F4
#[test]
fn state_written_in_answer_to_terminating_is_saved() {
    let store = MemoryStateStore::new();
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    let mut application = Application::with_services(
        Saver::new(Rc::default()),
        Window::new("primary", Size::new(100, 100)),
        services,
    );
    application.lifecycle(Lifecycle::Terminating).expect("the store accepts writes");
    let saved = store.keys().iter().map(|key| store.load(key).unwrap()).collect::<Vec<_>>();
    assert_eq!(saved, [Some(b"99".to_vec())], "the reaction reached the store");
}

/// Panics at the end.
struct Fails;

impl Component for Fails {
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
        Node::label("fails", "")
    }
    fn update(&mut self, event: Event) {
        assert!(!matches!(event, Event::Lifecycle(_)), "the component's own");
    }
}

// L3-F4: a host's panic ends the run in a destructor, where a second panic
// ends the process, and with it the test run.
#[test]
fn a_component_that_panics_as_a_panic_ends_the_run_keeps_nothing_from_the_others() {
    /// Tells the application that it ends, as a backend's run does.
    struct Run<'a>(&'a mut Application);
    impl Drop for Run<'_> {
        fn drop(&mut self) {
            self.0.lifecycle(Lifecycle::Terminating).expect("the store accepts writes");
        }
    }
    let store = MemoryStateStore::new();
    let mut application = Application::with_services(
        Fails,
        Window::new("primary", Size::new(100, 100)),
        Services::default().with_state_store(Arc::new(store.clone())),
    );
    let seen = Rc::default();
    application.open_window(
        Saver::new(Rc::clone(&seen)),
        Window::new("second", Size::new(100, 100)).with_state_key("second"),
        None,
    );
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _run = Run(&mut application);
        panic!("the host's own");
    }));
    let payload = ran.expect_err("the host panicked");
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"the host's own"));
    assert_eq!(*seen.borrow(), [Lifecycle::Terminating]);
    let saved = store.keys().iter().map(|key| store.load(key).unwrap()).collect::<Vec<_>>();
    assert_eq!(saved, [Some(b"99".to_vec())], "the other window's answer reached the store");
}

/// The value window `window` shows.
fn shown(application: &Application, window: WindowId) -> String {
    let Some(Node::Button(button)) = application.view_for(window) else { panic!("a button") };
    button.text().to_owned()
}

// L3-RP4
#[test]
fn two_windows_of_one_root_type_keep_their_own_state() {
    let store = MemoryStateStore::new();
    let run = |store: &MemoryStateStore| {
        let services = Services::default().with_state_store(Arc::new(store.clone()));
        let mut application = Application::with_services(
            Saver::new(Rc::default()),
            Window::new("primary", Size::new(100, 100)),
            services,
        );
        let second = application.open_window(
            Saver::new(Rc::default()),
            Window::new("second", Size::new(100, 100)).with_state_key("second"),
            None,
        );
        (application, second)
    };
    let (mut first, second) = run(&store);
    for _ in 0..5 {
        let button = save_button(&first, second);
        first.dispatch_to_window(second, Event::Click { target: button });
    }
    let button = save_button(&first, WindowId::PRIMARY);
    first.dispatch_to_window(WindowId::PRIMARY, Event::Click { target: button });
    first.flush_state().unwrap();
    drop(first);
    let (again, second) = run(&store);
    assert_eq!(shown(&again, WindowId::PRIMARY), "1");
    assert_eq!(shown(&again, second), "5");
}

/// [`Saver`] under another name, as after a rename or a move to another
/// module.
struct Renamed(Saver);

impl Component for Renamed {
    type Props = Rc<RefCell<Vec<Lifecycle>>>;
    type Message = ();
    fn new(seen: Self::Props) -> Self {
        Self(Saver::new(seen))
    }
    fn props(&self) -> &Self::Props {
        self.0.props()
    }
    fn set_props(&mut self, seen: Self::Props) {
        self.0.set_props(seen);
    }
    fn view(&self) -> Node {
        self.0.view()
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.0.render(context)
    }
    fn update(&mut self, event: Event) {
        self.0.update(event);
    }
}

// L3-F10
#[test]
fn renaming_the_root_type_keeps_its_state() {
    let store = MemoryStateStore::new();
    let services = || Services::default().with_state_store(Arc::new(store.clone()));
    let window = || Window::new("primary", Size::new(100, 100));
    let mut first = Application::with_services(Saver::new(Rc::default()), window(), services());
    let button = save_button(&first, WindowId::PRIMARY);
    first.dispatch_to_window(WindowId::PRIMARY, Event::Click { target: button });
    first.flush_state().unwrap();
    drop(first);
    let renamed = Application::with_services(Renamed::new(Rc::default()), window(), services());
    assert_eq!(shown(&renamed, WindowId::PRIMARY), "1");
    assert_eq!(store.keys(), ["main#value"], "no type name in the key");
}

// L3-RP4: a second window under a key already open does not share it.
#[test]
fn a_window_whose_key_is_taken_does_not_persist() {
    let store = MemoryStateStore::new();
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    let mut application = Application::with_services(
        Saver::new(Rc::default()),
        Window::new("primary", Size::new(100, 100)),
        services,
    );
    let twin = application.open_window(
        Saver::new(Rc::default()),
        Window::new("twin", Size::new(100, 100)).with_state_key("main"),
        None,
    );
    let button = save_button(&application, twin);
    application.dispatch_to_window(twin, Event::Click { target: button });
    let reported = application.flush_state().unwrap_err().to_string();
    assert!(reported.contains("another open window has its state key"), "{reported}");
    assert!(store.keys().is_empty(), "the twin's value never reached the primary's key");
    application.flush_state().expect("reported once");
}

// Review I5: a secondary window with no key says that it does not persist.
#[test]
fn a_window_without_a_state_key_reports_that_it_does_not_persist() {
    let store = MemoryStateStore::new();
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    let mut application = Application::with_services(
        Saver::new(Rc::default()),
        Window::new("primary", Size::new(100, 100)),
        services,
    );
    application.open_window(
        Saver::new(Rc::default()),
        Window::new("Preferences", Size::new(100, 100)),
        None,
    );
    let reported = application.flush_state().unwrap_err().to_string();
    assert!(reported.contains("`Preferences` does not persist"), "{reported}");
}

// L3-F10 migration, against a frozen key of the old format: the root
// type's name (`std::any::type_name::<Saver>()` in this test crate), then
// the key path.
#[test]
fn state_saved_under_the_root_type_name_is_moved_to_the_window_key() {
    const OLD_KEY: &str = "window_state::Saver#value";
    let store = MemoryStateStore::new();
    store.save(OLD_KEY, b"7").unwrap();
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    let mut application = Application::with_services(
        Saver::new(Rc::default()),
        Window::new("primary", Size::new(100, 100)),
        services,
    );
    assert_eq!(shown(&application, WindowId::PRIMARY), "7", "read from the old key");
    application.flush_state().unwrap();
    assert_eq!(store.keys(), ["main#value"], "moved to the new key");
    assert_eq!(store.load("main#value").unwrap().as_deref(), Some(&b"7"[..]));
}

/// Keeps its window open while there is unsaved work, and quits when told
/// the work may go.
struct Editor {
    windows: Option<rustnative_core::WindowRequests>,
    unsaved: bool,
}

impl Component for Editor {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { windows: None, unsaved: true }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("discard", "Discard")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let Some(windows) = &self.windows else { return };
        match event {
            Event::WindowCloseRequested { window } if self.unsaved => windows.keep_open(window),
            Event::Click { .. } => {
                self.unsaved = false;
                windows.quit();
            }
            _ => {}
        }
    }
}

// L6-F38
#[test]
fn a_component_keeps_its_window_open_until_it_agrees_to_close() {
    let window = || Window::new("editor", Size::new(100, 100));
    let mut application = Application::new(Editor::new(()), window());
    let second = application.open_window(Editor::new(()), window(), None);
    for id in [WindowId::PRIMARY, second] {
        application.dispatch_to_window(id, Event::WindowCloseRequested { window: id });
        assert!(!application.close_answered(id), "unsaved work keeps {id:?} open");
        assert!(application.window_ids().contains(&id));

        let discard = rustnative_core::NodeId::from_key("discard");
        application.dispatch_to_window(id, Event::Click { target: discard });
        assert!(application.take_quit_request(), "the backend is asked to close");
        application.dispatch_to_window(id, Event::WindowCloseRequested { window: id });
        assert!(application.close_answered(id), "nothing keeps {id:?} open now");
    }
    assert_eq!(application.window_ids(), [WindowId::PRIMARY], "the second window has left");
}

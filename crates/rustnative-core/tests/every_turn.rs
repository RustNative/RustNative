//! A panic in one window takes nothing from the others: each has its turn, and
//! so has every step around them (L3-F3). What a store that panics leaves is in
//! `persistence/saving_tests.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use rustnative_core::environment::Locale;
use rustnative_core::layout::LayoutDirection;
use rustnative_core::panic::Turns;
use rustnative_core::scheduler::panic_message;
use rustnative_core::services::ServiceError;
use rustnative_core::{
    Application, Component, ComponentContext, Event, Lifecycle, MemoryStateStore, Node, Persisted,
    Services, Size, StateChange, StateStore, Theme, Window, WindowId, WindowLifecycle, keys,
};

const STORE: &str = "the store failed on purpose";
const ROOT: &str = "a window failed on purpose";

/// A store that panics for the next `panics` keys it is given.
#[derive(Clone, Default)]
struct Breaks {
    inner: MemoryStateStore,
    panics: Arc<Mutex<usize>>,
}

impl Breaks {
    fn turn(&self) {
        let mut left = self.panics.lock().unwrap();
        let panics = *left > 0;
        *left = left.saturating_sub(1);
        // Not poisoned: the next one asks again.
        drop(left);
        assert!(!panics, "{STORE}");
    }

    /// What is stored, in the order of the keys.
    fn stored(&self) -> Vec<String> {
        let mut keys = self.inner.keys();
        keys.sort();
        let read = |key: &String| self.inner.load(key).unwrap().unwrap();
        keys.iter().map(|key| String::from_utf8(read(key)).unwrap()).collect()
    }
}

impl StateStore for Breaks {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.turn();
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.turn();
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.turn();
        self.inner.update(key, change)
    }
}

/// Something every window does.
#[derive(Default, PartialEq)]
struct Doing {
    /// How many of the next ones panic.
    panics: Cell<usize>,
    /// Who did it, and what.
    done: RefCell<Vec<String>>,
}

impl Doing {
    fn turn(&self, what: String) {
        self.done.borrow_mut().push(what);
        let left = self.panics.get();
        self.panics.set(left.saturating_sub(1));
        assert!(left == 0, "{ROOT}");
    }

    /// What was done since the last call, in the order of the names.
    fn take(&self) -> Vec<String> {
        let mut done = self.done.take();
        done.sort();
        done
    }
}

/// What the windows of a test share.
#[derive(Default, PartialEq)]
struct Shared {
    renders: Doing,
    answers: Doing,
}

/// The root of each window: two persisted values, both written on a click and
/// on any change of lifecycle.
struct Root {
    props: (&'static str, Rc<Shared>),
    values: Vec<Persisted<String>>,
}

impl Component for Root {
    type Props = (&'static str, Rc<Shared>);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props, values: Vec::new() }
    }
    fn props(&self) -> &Self::Props {
        &self.props
    }
    fn set_props(&mut self, props: Self::Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let direction = context.env(&keys::LAYOUT_DIRECTION);
        let _locale = context.env(&keys::LOCALE);
        self.props.1.renders.turn(format!("{} {direction:?}", self.props.0));
        self.values = ["draft", "place"].map(|key| context.persisted(key, String::new())).into();
        let shown = self.values.iter().map(Persisted::get).collect::<Vec<_>>();
        Node::button("save", shown.join(", "))
    }
    fn update(&mut self, event: Event) {
        let what = match event {
            Event::Click { .. } => "click".to_owned(),
            Event::Lifecycle(phase) => format!("{phase:?}"),
            Event::WindowLifecycle(phase) => format!("{phase:?}"),
            _ => return,
        };
        for value in &self.values {
            value.set(&format!("{} {what}", self.props.0));
        }
        self.props.1.answers.turn(format!("{} {what}", self.props.0));
    }
}

/// An application with the windows a, b and c.
fn three_windows() -> (Application, [WindowId; 3], Breaks, Rc<Shared>) {
    std::panic::set_hook(Box::new(|info| {
        if !panic_message(info.payload()).ends_with("on purpose") {
            println!("{info}");
        }
    }));
    let (store, shared) = (Breaks::default(), Rc::new(Shared::default()));
    let services = Services::default().with_state_store(Arc::new(store.clone()));
    let window = |name: &str| Window::new(name, Size::new(100, 100)).with_state_key(name);
    let root = |name| Root::new((name, Rc::clone(&shared)));
    let mut application = Application::with_services(root("a"), window("a"), services);
    let b = application.open_window(root("b"), window("b"), None);
    let c = application.open_window(root("c"), window("c"), None);
    shared.renders.take();
    (application, [WindowId::PRIMARY, b, c], store, shared)
}

fn click(application: &mut Application, window: WindowId) {
    let target = application.view_for(window).expect("open").id();
    application.dispatch_to_window(window, Event::Click { target });
}

/// The message of the panic that came out of `run`, if one did.
fn escaped<R>(run: impl FnOnce() -> R) -> Option<String> {
    let outcome = catch_unwind(AssertUnwindSafe(run));
    outcome.err().map(|payload| panic_message(&*payload))
}

/// `values` as they are stored, twice each: a window has two of them.
fn twice(values: &[&str]) -> Vec<String> {
    values.iter().flat_map(|value| [format!("{value:?}"), format!("{value:?}")]).collect()
}

#[test]
fn every_window_is_told_of_the_lifecycle_and_saved_though_one_panics() {
    let (mut application, _, store, shared) = three_windows();
    shared.answers.panics.set(1);
    let told = escaped(|| application.lifecycle(Lifecycle::Terminating));
    assert_eq!(told.as_deref(), Some(ROOT));
    let all = ["a Terminating", "b Terminating", "c Terminating"];
    assert_eq!(shared.answers.take(), all);
    assert_eq!(store.stored(), twice(&all), "what they wrote in answer");
}

#[test]
fn a_store_that_panics_before_the_windows_are_told_keeps_it_from_none() {
    let (mut application, [a, ..], store, shared) = three_windows();
    click(&mut application, a);
    shared.answers.take();
    *store.panics.lock().unwrap() = 1;
    let error = application.lifecycle(Lifecycle::Suspending).unwrap_err();
    assert!(error.to_string().contains(STORE), "{error}");
    let all = ["a Suspending", "b Suspending", "c Suspending"];
    assert_eq!(shared.answers.take(), all);
    assert_eq!(store.stored(), twice(&all));
}

#[test]
fn a_window_that_panics_as_it_is_discarded_is_saved_first() {
    let (mut application, [_, b, _], store, shared) = three_windows();
    shared.answers.panics.set(1);
    let told = escaped(|| application.window_lifecycle(b, WindowLifecycle::Disconnected));
    assert_eq!(told.as_deref(), Some(ROOT));
    assert_eq!(store.stored(), twice(&["b Disconnected"]));
}

#[test]
fn every_window_follows_the_environment_though_the_others_panic() {
    let (mut application, _, _, shared) = three_windows();
    // Each of them, for the order of the windows is not fixed.
    shared.renders.panics.set(3);
    let change = || application.set_environment(&keys::LAYOUT_DIRECTION, LayoutDirection::Rtl);
    assert_eq!(escaped(change).as_deref(), Some(ROOT));
    assert_eq!(shared.renders.take(), ["a Rtl", "b Rtl", "c Rtl"]);
}

#[test]
fn a_locale_brings_its_direction_though_a_window_panics() {
    let (mut application, _, _, shared) = three_windows();
    shared.renders.panics.set(1);
    let arabic = Locale::new("ar");
    assert_eq!(escaped(|| application.set_locale(arabic)).as_deref(), Some(ROOT));
    let last = shared.renders.take().into_iter().filter(|heard| heard.ends_with("Rtl"));
    assert_eq!(last.collect::<Vec<_>>(), ["a Rtl", "b Rtl", "c Rtl"]);
}

#[test]
fn every_window_takes_the_theme_though_the_others_panic() {
    let (mut application, _, _, shared) = three_windows();
    shared.renders.panics.set(3);
    assert_eq!(escaped(|| application.set_theme(Theme::default())).as_deref(), Some(ROOT));
    assert_eq!(shared.renders.take(), ["a Ltr", "b Ltr", "c Ltr"]);
}

/// As a backend does that makes the steps itself: the Windows one.
#[test]
fn steps_of_a_backend_have_their_turns() {
    let made = RefCell::new(Vec::new());
    let step = |name: &'static str, panics: bool| {
        made.borrow_mut().push(name);
        assert!(!panics, "{name}");
        Err(ServiceError::new(name))
    };
    let steps = |panics: bool| {
        let mut turns = Turns::new(None);
        turns.take(|| step("save", panics));
        turns.take(|| step("tell", false));
        turns.take(|| step("save again", panics));
        turns.end("a change of lifecycle")
    };
    assert_eq!(steps(false), Err(ServiceError::new("save")));
    assert_eq!(escaped(|| drop(steps(true))).as_deref(), Some("save"));
    let all = ["save", "tell", "save again"];
    assert_eq!(made.into_inner(), [all, all].concat());
}

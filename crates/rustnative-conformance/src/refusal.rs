//! What a backend owes an application whose start it refuses: to have asked
//! it nothing and told it nothing, and to give it back
//! ([`RunError::Refused`]), so that another platform can run it.
//!
//! A backend's own test makes its start impossible (no display, a terminal
//! that is taken) and hands [`a_refused_start_leaves_it_unstarted`] the run.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use rustnative_core::{
    Application, Component, Event, Node, Platform as _, RunError, Size, Window, WindowId, keys,
};
use rustnative_headless::HeadlessPlatform;

/// Everything asked of the components and told to them, in order.
type Heard = Rc<RefCell<Vec<&'static str>>>;

/// Notes whatever the framework calls it for.
struct Listener(Heard);

impl Component for Listener {
    type Props = Heard;
    type Message = ();
    fn new(heard: Heard) -> Self {
        Self(heard)
    }
    fn props(&self) -> &Heard {
        &self.0
    }
    fn set_props(&mut self, heard: Heard) {
        self.0 = heard;
    }
    fn view(&self) -> Node {
        self.0.borrow_mut().push("view");
        Node::button("shown", "Shown")
    }
    fn update(&mut self, _event: Event) {
        self.0.borrow_mut().push("update");
    }
    fn mounted(&mut self) {
        self.0.borrow_mut().push("mounted");
    }
    fn updated(&mut self) {
        self.0.borrow_mut().push("updated");
    }
    fn unmounted(&mut self) {
        self.0.borrow_mut().push("unmounted");
    }
}

/// An application of two windows, and what they have heard since it was made.
fn application() -> (Application, Heard) {
    let heard = Heard::default();
    let listener = || Listener::new(Rc::clone(&heard));
    let mut application = Application::new(listener(), Window::new("Refused", Size::new(320, 200)));
    application.open_window(listener(), Window::new("Its second", Size::new(200, 100)), None);
    heard.borrow_mut().clear();
    (application, heard)
}

/// What a headless run shows first of `application`, window by window.
fn first_frame(application: Application) -> Vec<(WindowId, String)> {
    let windows = application.window_ids();
    let mut platform = HeadlessPlatform::new();
    let ran = platform.run(application);
    assert!(ran.is_ok(), "a headless run ends by itself: {ran:?}");
    let frame = |id| platform.realized(id).map(|tree| (id, tree.describe()));
    windows.into_iter().filter_map(frame).collect()
}

/// Has `run` start an application, which it must refuse, and returns the
/// error it gave.
///
/// # Panics
///
/// If the start is not refused; if a component of the application was
/// rendered, updated, mounted or unmounted by it, a window closed, or its
/// environment set; or if a headless run of what came back does not show
/// what it shows of an application nobody tried to start.
pub fn a_refused_start_leaves_it_unstarted<E: fmt::Debug>(
    run: impl FnOnce(Application) -> Result<(), RunError<E>>,
) -> E {
    let (application, heard) = application();
    let windows = application.window_ids();
    let ran = run(application);
    assert_eq!(*heard.borrow(), [""; 0], "what a refused start had its components do");
    let Err(RunError::Refused { application, error }) = ran else {
        panic!("the start has to be refused, with the application: {ran:?}");
    };
    assert_eq!(application.window_ids(), windows, "the windows it has");
    let fresh = self::application().0;
    for id in windows {
        assert_eq!(
            application.environment_for(id, &keys::CAPABILITIES),
            fresh.environment_for(id, &keys::CAPABILITIES),
            "it was told what a platform can do that does not run it"
        );
    }
    let shown = first_frame(*application);
    assert!(
        shown.len() == 2 && shown.iter().all(|(_, frame)| frame.contains("\"Shown\"")),
        "both windows show their button: {shown:?}"
    );
    assert_eq!(shown, first_frame(fresh), "its first frame on another platform");
    *error
}

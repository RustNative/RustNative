//! What [`Platform::run`] leaves of the application it is given: a refused
//! start gives it back as it was, for another platform, and one that had
//! begun does not.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use rustnative_core::{
    Application, Component, Event, Node, NodeId, Platform, RunError, Size, Window, WindowId,
};

/// Counts its clicks, and says so when it is gone.
struct Counter {
    clicks: u32,
    gone: Rc<Cell<bool>>,
}

impl Component for Counter {
    type Props = Rc<Cell<bool>>;
    type Message = ();
    fn new(gone: Self::Props) -> Self {
        Self { clicks: 0, gone }
    }
    fn props(&self) -> &Self::Props {
        &self.gone
    }
    fn set_props(&mut self, gone: Self::Props) {
        self.gone = gone;
    }
    fn view(&self) -> Node {
        Node::button("count", format!("{}", self.clicks))
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        self.gone.set(true);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Broken {
    NoDisplay,
    Lost,
}

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoDisplay => "no display",
            Self::Lost => "the display went away",
        })
    }
}

impl std::error::Error for Broken {}

/// Clicks the button once, and then ends as it is told to.
struct Clicks {
    has_display: bool,
    loses_it: bool,
    shown: Option<Node>,
}

impl Clicks {
    fn on(has_display: bool) -> Self {
        Self { has_display, loses_it: false, shown: None }
    }

    fn lose_it(&self) -> Result<(), Broken> {
        if self.loses_it { Err(Broken::Lost) } else { Ok(()) }
    }
}

impl Platform for Clicks {
    type Error = Broken;

    fn run(&mut self, mut application: Application) -> Result<(), RunError<Broken>> {
        if !self.has_display {
            return Err(RunError::refused(application, Broken::NoDisplay));
        }
        application.dispatch(Event::Click { target: NodeId::from_key("count") });
        self.shown = Some(application.view());
        self.lose_it()?;
        Ok(())
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}

fn counter() -> (Application, Rc<Cell<bool>>) {
    let gone = Rc::new(Cell::new(false));
    let window = Window::new("Counter", Size::new(200, 100));
    (Application::new(Counter::new(Rc::clone(&gone)), window), gone)
}

#[test]
fn a_refused_start_gives_the_application_back_for_another_platform() {
    let (mut application, gone) = counter();
    application.dispatch(Event::Click { target: NodeId::from_key("count") });
    let refused = Clicks::on(false).run(application).expect_err("no display");
    assert_eq!(refused.error(), &Broken::NoDisplay);
    assert_eq!(
        (format!("{refused}"), format!("{refused:?}")),
        ("no display".into(), "Refused(NoDisplay)".into())
    );
    let RunError::Refused { application, .. } = refused else { panic!("it had not begun") };
    assert!(!gone.get(), "it is kept");
    assert_eq!(application.window_ids(), [WindowId::PRIMARY]);
    // The same application, state and all, on a platform that starts.
    let mut other = Clicks::on(true);
    other.run(*application).expect("it runs");
    assert_eq!(other.shown, Some(Node::button("count", "2")));
    assert!(gone.get(), "a run that is over leaves nothing");
}

#[test]
fn an_application_that_had_begun_is_not_given_back() {
    let (application, gone) = counter();
    let mut platform = Clicks { loses_it: true, ..Clicks::on(true) };
    // `?` on the platform's own error says so by itself.
    let failed = platform.run(application).expect_err("it broke");
    assert!(matches!(failed, RunError::Failed(Broken::Lost)), "{failed:?}");
    assert!(gone.get());
    assert_eq!(failed.into_error(), Broken::Lost);
}

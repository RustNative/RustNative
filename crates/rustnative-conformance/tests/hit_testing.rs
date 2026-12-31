//! Synthetic input through hit testing and through direct dispatch produce
//! the same render log (`PLAN.md` Task 3.11 step 3): a click found by its
//! window coordinates — in a child component, in a scrolled container —
//! reaches exactly the component, node, and renders that dispatching the
//! host's click sequence (focus, then the click) to that node reaches. A
//! hit test that lands on the wrong node, misses a scroll offset, or loses
//! a child component's scope shows up as a different log.
//!
//! Only clicks are compared. Pointer moves, wheels, gestures and drops found
//! by their position are not.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    ColumnStyle, Component, ComponentContext, Event, LayoutStyle, Node, NodeId, Overflow, Size,
    SizeMode, Window,
};
use rustnative_headless::{HeadlessApp, Query};

#[derive(Clone, Default)]
struct Log(Rc<RefCell<Vec<String>>>);

impl PartialEq for Log {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Log {
    fn push(&self, line: String) {
        self.0.borrow_mut().push(line);
    }
}

fn describe(who: &str, event: &Event) -> Option<String> {
    let key = |target: &NodeId| target.local_key().unwrap_or_default();
    match event {
        Event::Click { target } => Some(format!("{who}: click {}", key(target))),
        Event::FocusGained { target } => Some(format!("{who}: focus {}", key(target))),
        Event::FocusLost { target } => Some(format!("{who}: blur {}", key(target))),
        _ => None,
    }
}

struct Toolbar {
    log: Log,
    clicks: u32,
}

impl Component for Toolbar {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, clicks: 0 }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::row("tools", [Node::button("bold", "Bold"), Node::button("italic", "Italic")])
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.log.push(format!("toolbar: render {}", self.clicks));
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let Some(line) = describe("toolbar", &event) {
            self.log.push(line);
        }
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

struct Panel {
    log: Log,
    clicks: u32,
}

impl Component for Panel {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, clicks: 0 }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.log.push(format!("panel: render {}", self.clicks));
        let rows = (0..30).map(|index| {
            Node::button_with_layout(
                format!("row-{index}"),
                format!("Row {index}"),
                LayoutStyle::new().height(SizeMode::Fixed(32)),
            )
        });
        Node::column(
            "panel",
            [
                context.child_with_props("toolbar", self.log.clone(), Toolbar::new),
                Node::column_with_layout(
                    "list",
                    rows,
                    LayoutStyle::new().height(SizeMode::Fixed(160)),
                    ColumnStyle::new().overflow(Overflow::Scroll),
                ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Some(line) = describe("panel", &event) {
            self.log.push(line);
        }
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

const TARGETS: &[&str] = &["bold", "row-12", "italic", "row-13", "row-12"];

fn launch() -> (HeadlessApp, Log) {
    let log = Log::default();
    let root = log.clone();
    let mut app = HeadlessApp::launch(Window::new("hit", Size::new(320, 320)), move || {
        Panel::new(root.clone())
    });
    // Rows 12 and 13 are visible only once the list is scrolled.
    app.scroll(&Query::key("list"), 480).unwrap();
    log.0.borrow_mut().clear();
    (app, log)
}

/// Clicks every target at its window coordinates, through the hit test.
fn through_hit_testing() -> Vec<String> {
    let (mut app, log) = launch();
    for key in TARGETS {
        let center = app.find(&Query::key(*key)).unwrap().center();
        app.click_point(center).unwrap();
    }
    log.0.borrow().clone()
}

/// Dispatches to every target what a click on it is: focus moves to it,
/// then it is clicked.
fn by_direct_dispatch() -> Vec<String> {
    let (mut app, log) = launch();
    let mut focused: Option<NodeId> = None;
    for key in TARGETS {
        let target = app.find(&Query::key(*key)).unwrap().id;
        if focused != Some(target) {
            if let Some(previous) = focused {
                app.dispatch(Event::FocusLost { target: previous });
            }
            app.dispatch(Event::FocusGained { target });
            focused = Some(target);
        }
        app.dispatch(Event::Click { target });
    }
    log.0.borrow().clone()
}

#[test]
fn hit_testing_and_direct_dispatch_produce_the_same_render_log() {
    let hit = through_hit_testing();
    let direct = by_direct_dispatch();
    // Not vacuous: each path reached both components and rendered.
    for expected in ["toolbar: click bold", "panel: click row-12", "panel: render 3"] {
        assert!(hit.iter().any(|line| line == expected), "`{expected}` in {hit:#?}");
    }
    assert_eq!(hit, direct, "the two paths disagree");
}

//! What the headless backend answers on a host's behalf: its capabilities,
//! the surfaces and the pointer an application asks for, and text put into
//! any field.

#![allow(clippy::unwrap_used, reason = "a failed expectation is the test failing")]

use std::time::Duration;

use rustnative_core::surfaces::SurfaceCommand;
use rustnative_core::{
    Capability, Component, ComponentContext, Control, Event, InputInterest, InputRequest,
    InputRequests, LayoutStyle, Node, PlatformCapabilities, Point, PointerEvent, PointerKind, Size,
    SizeMode, Window, WindowId,
};
use rustnative_headless::{HeadlessApp, HeadlessMeasurer, Query};

/// Shows a copy button only where there is a clipboard, a notes field, and
/// posts a notification when the notes change.
#[derive(Default)]
struct Notes {
    notes: String,
    notify: bool,
}

impl Component for Notes {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if std::mem::take(&mut self.notify) {
            context.services().surfaces().notify("Saved", &self.notes);
        }
        let copy = if context.capabilities().supports(Capability::Clipboard) {
            Node::button("copy", "Copy")
        } else {
            Node::label("copy", "No clipboard here")
        };
        Node::column(
            "root",
            [
                copy,
                Node::control_with_layout(
                    "notes",
                    Control::MultilineText { value: self.notes.clone() },
                    LayoutStyle::new().width(SizeMode::Fixed(200)).height(SizeMode::Fixed(60)),
                ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = event {
            self.notes = value;
            self.notify = true;
        }
    }
}

fn launch() -> HeadlessApp {
    HeadlessApp::launch(Window::new("Notes", Size::new(300, 200)), || Notes::new(()))
}

#[test]
fn components_read_the_capabilities_the_backend_answers() {
    let app = launch();
    assert_eq!(app.find(&Query::key("copy")).expect("copy").kind, rustnative_core::NodeKind::Label);
    let app = app.with_capabilities(PlatformCapabilities::new([Capability::Clipboard]));
    assert_eq!(
        app.find(&Query::key("copy")).expect("copy").kind,
        rustnative_core::NodeKind::Button
    );
}

const RESTARTS: [fn(HeadlessApp) -> HeadlessApp; 3] =
    [HeadlessApp::kill_and_restore, HeadlessApp::terminate_and_relaunch, |app| {
        app.relaunch_with_deep_link("notes://app/items/1")
    }];

/// L4-F2: the next process runs on the host the test set up, whichever way it
/// starts.
#[test]
fn every_restart_keeps_the_capabilities_of_the_host() {
    for (which, restart) in RESTARTS.into_iter().enumerate() {
        let app = launch().with_capabilities(PlatformCapabilities::new([Capability::Clipboard]));
        let kind = restart(app).find(&Query::key("copy")).expect("copy").kind;
        assert_eq!(kind, rustnative_core::NodeKind::Button, "restart {which}");
    }
}

/// L4-F2: a test at a larger text scale was back at the usual one.
#[test]
fn every_restart_keeps_the_text_scale_of_the_host() {
    let height = |app: &HeadlessApp| app.find(&Query::key("copy")).expect("copy").rect.height;
    for (which, restart) in RESTARTS.into_iter().enumerate() {
        let app = launch().with_measurer(HeadlessMeasurer::with_text_scale(2.0));
        let before = height(&app);
        assert!(before > height(&launch()), "the scale shows");
        assert_eq!(height(&restart(app)), before, "restart {which}");
    }
}

#[test]
fn typing_reaches_a_multi_line_field_and_its_surfaces_are_recorded() {
    let mut app = launch();
    app.type_text(&Query::key("notes"), "hi").expect("a multi-line field takes typing");
    let notified = app.take_surface_commands();
    assert!(
        matches!(notified.last(), Some(SurfaceCommand::Notify { body, .. }) if body == "hi"),
        "{notified:?}"
    );
}

#[test]
fn setting_the_text_of_a_multi_line_field_replaces_what_it_held() {
    let mut app = launch();
    let notes = Query::key("notes");
    app.type_text(&notes, "first").expect("a multi-line field takes typing");
    app.take_surface_commands();
    app.set_text(&notes, "one\ntwo").expect("a multi-line field takes a new text");
    let told = app.take_surface_commands();
    assert!(
        matches!(told.as_slice(), [SurfaceCommand::Notify { body, .. }] if body == "one\ntwo"),
        "told once, of the whole text: {told:?}"
    );
    let shown = app.find(&notes).expect("notes").control.as_ref().and_then(Control::text);
    assert_eq!(shown.as_deref(), Some("one\ntwo"));
    // What is typed next goes after it.
    app.type_text(&notes, "!").expect("a multi-line field takes typing");
    let told = app.take_surface_commands();
    assert!(
        matches!(told.as_slice(), [SurfaceCommand::Notify { body, .. }] if body == "one\ntwo!"),
        "{told:?}"
    );
    assert!(app.set_text(&Query::key("copy"), "no").is_err(), "a label takes no text");
}

/// Captures the pointer while it is pressed.
#[derive(Default)]
struct Pad(Option<InputRequests>);

impl Component for Pad {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let size = LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(80));
        Node::label_with_layout("pad", "Pad", size).with_input(InputInterest::new().pointer())
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.0 = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let input = self.0.as_ref().unwrap();
        match event {
            Event::PointerDown { pointer, .. } => {
                input.capture_pointer("pad", pointer.pointer_id());
            }
            Event::PointerUp { pointer, .. } => input.release_pointer("pad", pointer.pointer_id()),
            _ => {}
        }
    }
}

fn pad() -> HeadlessApp {
    HeadlessApp::launch(Window::new("Pad", Size::new(200, 200)), || Pad::new(()))
}

/// Presses the pad with pointer 7, or lets it go; the pad's node.
fn point(app: &mut HeadlessApp, down: bool) -> rustnative_core::NodeId {
    let target = app.find(&Query::key("pad")).unwrap().id;
    let pointer = PointerEvent::new(7, PointerKind::Mouse, Point::new(4, 4), Duration::ZERO);
    app.dispatch(if down {
        Event::PointerDown { target, pointer }
    } else {
        Event::PointerUp { target, pointer }
    });
    target
}

#[test]
fn what_a_component_asks_of_the_pointer_is_recorded_until_it_is_taken() {
    let mut app = pad();
    assert_eq!(app.take_input_requests(), [], "nothing was asked for");
    let node = point(&mut app, true);
    point(&mut app, false);
    let window = WindowId::PRIMARY;
    assert_eq!(
        app.take_input_requests(),
        [
            (window, InputRequest::CapturePointer { node, pointer_id: 7 }),
            (window, InputRequest::ReleasePointer { node, pointer_id: 7 }),
        ],
        "in the order they were made"
    );
    assert_eq!(app.take_input_requests(), [], "taken once");
}

#[test]
fn an_exhaustive_test_that_took_its_input_requests_passes() {
    let mut app = pad().exhaustive();
    point(&mut app, true);
    assert_eq!(app.take_input_requests().len(), 1);
}

#[test]
#[should_panic(expected = "unconsumed input request")]
fn an_input_request_no_one_took_fails_an_exhaustive_test() {
    let mut app = pad().exhaustive();
    point(&mut app, true);
}

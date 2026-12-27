//! Advanced input (Milestone 25) through the component runtime: routing of
//! node-targeted pointer/drag events to the owning component under its own
//! local keys, and deferred input requests carrying framework-wide ids.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use rustnative_core::{
    Application, Component, ComponentContext, DragData, DropEffect, Event, InputInterest,
    InputRequest, InputRequests, Node, NodeId, Point, PointerButton, PointerEvent, PointerKind,
    Rect, Size, TreeSnapshot, Window, WindowId,
};

type Log = Rc<RefCell<Vec<String>>>;

/// A child owning a pointer-interested pad and a drop zone. It captures the
/// pointer on down and accepts file drops.
struct Pad {
    log: Log,
    input: Option<InputRequests>,
}

impl Component for Pad {
    type Props = Log;
    type Message = ();

    fn new(log: Log) -> Self {
        Self { log, input: None }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::column(
            "pad-root",
            [
                Node::column("pad", []).with_input(InputInterest::new().pointer()),
                Node::column("drop", []).with_input(InputInterest::new().drop_target()),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let input = self.input.as_ref().expect("render ran before any event");
        match &event {
            Event::PointerDown { target, pointer } => {
                assert_eq!(*target, NodeId::from_key("pad"), "the component sees its local key");
                input.capture_pointer("pad", pointer.pointer_id());
                self.log.borrow_mut().push(format!("down@{:?}", pointer.position()));
            }
            Event::PointerUp { pointer, .. } => {
                input.release_pointer("pad", pointer.pointer_id());
                input.set_caret_area("pad", Rect::new(pointer.position().x, 2, 1, 14));
                self.log.borrow_mut().push("up".into());
            }
            Event::DragEnter { data, .. } => {
                let accept = !data.files().is_empty();
                input.set_drop_effect(if accept { DropEffect::Copy } else { DropEffect::None });
                self.log.borrow_mut().push("enter".into());
            }
            Event::Drop { data, .. } => {
                self.log.borrow_mut().push(format!("drop {}", data.files().len()));
            }
            _ => {}
        }
    }
}

struct Root {
    log: Log,
}

impl Component for Root {
    type Props = Log;
    type Message = ();

    fn new(log: Log) -> Self {
        Self { log }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let child = context.child_with_props("pad", self.log.clone(), Pad::new);
        Node::column("root", [child])
    }
    fn update(&mut self, event: Event) {
        self.log.borrow_mut().push(format!("root saw {event:?}"));
    }
}

/// The framework-wide id a backend would see for the first node that
/// declares `wanted` interest — exactly how a backend finds it.
fn interested(application: &Application, wanted: fn(InputInterest) -> bool) -> NodeId {
    let snapshot = TreeSnapshot::from_node(&application.view()).unwrap();
    snapshot
        .ordered_nodes()
        .into_iter()
        .find(|node| wanted(node.input))
        .map(|node| node.id)
        .expect("an interested node is realized")
}

fn sample(x: i32) -> PointerEvent {
    PointerEvent::new(0, PointerKind::Mouse, Point::new(x, 4), Duration::from_millis(1))
        .with_button(PointerButton::Primary)
}

#[test]
fn pointer_events_reach_the_owning_child_and_capture_requests_carry_the_global_id() {
    let log = Log::default();
    let mut application =
        Application::new(Root::new(log.clone()), Window::new("t", Size::new(100, 100)));
    let pad = interested(&application, InputInterest::wants_pointer);
    assert_ne!(pad, NodeId::from_key("pad"), "a child's node is scoped, not its raw key");

    assert!(application.dispatch(Event::PointerDown { target: pad, pointer: sample(7) }));
    assert_eq!(log.borrow().as_slice(), ["down@Point { x: 7, y: 4 }"]);
    assert_eq!(
        application.take_input_requests(WindowId::PRIMARY),
        vec![InputRequest::CapturePointer { node: pad, pointer_id: 0 }],
        "the backend receives the id it realized the node under, not the local key"
    );
    assert!(application.take_input_requests(WindowId::PRIMARY).is_empty(), "drained once");

    application.dispatch(Event::PointerUp { target: pad, pointer: sample(9) });
    assert_eq!(
        application.take_input_requests(WindowId::PRIMARY),
        vec![
            InputRequest::ReleasePointer { node: pad, pointer_id: 0 },
            // L6-F66
            InputRequest::SetCaretArea { node: pad, area: Rect::new(9, 2, 1, 14) },
        ]
    );
}

#[test]
fn drag_feedback_and_drop_route_to_the_drop_target_owner() {
    let log = Log::default();
    let mut application =
        Application::new(Root::new(log.clone()), Window::new("t", Size::new(100, 100)));
    let zone = interested(&application, InputInterest::wants_drop);
    let files = DragData::new().with_files([PathBuf::from("a.txt"), PathBuf::from("b.txt")]);

    application.dispatch(Event::DragEnter {
        target: zone,
        data: files.clone(),
        position: Point::new(1, 1),
    });
    assert_eq!(
        application.take_input_requests(WindowId::PRIMARY),
        vec![InputRequest::SetDropEffect(DropEffect::Copy)]
    );
    application.dispatch(Event::Drop { target: zone, data: files, position: Point::new(1, 1) });
    assert_eq!(log.borrow().as_slice(), ["enter", "drop 2"]);
}

#[test]
fn a_pointer_event_for_a_node_that_no_longer_exists_is_not_delivered_anywhere() {
    let log = Log::default();
    let mut application =
        Application::new(Root::new(log.clone()), Window::new("t", Size::new(100, 100)));
    let stale = NodeId::from_key("never-rendered");
    assert!(!application.dispatch(Event::PointerMove { target: stale, pointer: sample(1) }));
    assert!(log.borrow().is_empty(), "stale targeted input must not fall back to the root");
}

#[test]
fn clipboard_changed_routes_to_the_named_window_root() {
    let log = Log::default();
    let mut application =
        Application::new(Root::new(log.clone()), Window::new("t", Size::new(100, 100)));
    let other = WindowId::PRIMARY;
    assert!(application.dispatch(Event::ClipboardChanged { window: other }));
    assert!(log.borrow()[0].starts_with("root saw ClipboardChanged"));
}

/// Buttons in every state a person cannot act on, and one they can.
struct Guarded {
    log: Log,
}

const REMOVE: rustnative_core::command::CommandId =
    rustnative_core::command::CommandId::new("remove");

impl Component for Guarded {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::column(
            "guarded",
            [
                Node::button("disabled", "Delete").disabled(true),
                Node::button("hidden", "Approve").hidden(true),
                Node::column("closed", [Node::button("inside", "Inside")]).hidden(true),
                Node::column("off", [Node::text_input("name", "")]).disabled(true),
                Node::button("bound", "Remove").with_command(REMOVE).disabled(true),
                Node::grid(
                    "form",
                    rustnative_core::GridStyle::default(),
                    rustnative_core::LayoutStyle::new(),
                    [Node::button("in-grid", "Send").disabled(true)],
                ),
                Node::virtual_list(
                    "rows",
                    rustnative_core::VirtualListStyle::new(
                        1,
                        rustnative_core::ItemExtent::Fixed(28),
                    ),
                    [Node::button("in-list", "Open")],
                )
                .hidden(true),
                Node::button("ok", "Ok"),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(rustnative_core::command::Command::new(REMOVE, "Remove"));
        self.view()
    }
    fn update(&mut self, event: Event) {
        let entry = match &event {
            Event::Click { target } => format!("click {target:?}"),
            Event::Command { id } => format!("command {id:?}"),
            Event::TextChanged { .. } => "text".to_owned(),
            Event::AnimationFinished { .. } => "animation".to_owned(),
            _ => return,
        };
        self.log.borrow_mut().push(entry);
    }
}

// L3-F12, L9-F3: the core refuses a person's input at a node that is
// disabled or hidden (itself or through a container), whichever backend or
// wire delivered it; notifications about such a node still arrive.
#[test]
fn input_at_a_disabled_or_hidden_node_never_reaches_update() {
    let log: Log = Rc::default();
    let mut tree = rustnative_core::ComponentTree::new(Guarded::new(Rc::clone(&log)));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a render error is kept in the tree's `last_render_error`, which the test does not inspect"
    )]
    let _ = tree.render();
    // Disabled or hidden directly, through a column, a grid, or a virtual
    // list; bound to a command; or never rendered at all.
    for key in ["disabled", "hidden", "inside", "bound", "in-grid", "in-list", "never-rendered"] {
        tree.dispatch(Event::Click { target: NodeId::from_key(key) });
    }
    tree.dispatch(Event::TextChanged { target: NodeId::from_key("name"), value: "x".into() });
    assert!(log.borrow().is_empty(), "refused: {:?}", log.borrow());

    tree.dispatch(Event::Click { target: NodeId::from_key("ok") });
    assert_eq!(log.borrow().len(), 1, "an enabled, shown node still gets its click");
    tree.dispatch(Event::AnimationFinished {
        target: NodeId::from_key("hidden"),
        property: rustnative_core::AnimatedProperty::Size,
    });
    assert_eq!(log.borrow().len(), 2, "a notification about a hidden node arrives");
}

// L6-F66, U41b: a tree a browser draws had its caret requests dropped.
#[test]
fn a_peer_is_told_the_last_caret_of_the_nodes_it_has_and_no_other_request() {
    use std::collections::BTreeMap;

    use rustnative_core::wire::WireKeys;
    let editor = NodeId::from_key("editor");
    let caret = |node, x| InputRequest::SetCaretArea { node, area: Rect::new(x, 2, 1, 14) };
    let requests = vec![
        caret(editor, 3),
        InputRequest::CapturePointer { node: editor, pointer_id: 1 },
        caret(NodeId::from_key("gone"), 5),
        caret(editor, 9),
    ];
    let mut carets = BTreeMap::new();
    let keys = WireKeys::of(&Node::column("editor", []));
    InputRequest::caret_areas(requests, &keys, &mut carets);
    assert_eq!(carets, BTreeMap::from([("editor".to_owned(), (9, 2, 1, 14))]));
    let keys = WireKeys::of(&Node::column("other", []));
    InputRequest::caret_areas(Vec::new(), &keys, &mut carets);
    assert!(carets.is_empty(), "its node is gone");
}

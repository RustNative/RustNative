//! What is dragged over a window, pinched on a trackpad, and pressed as a
//! shortcut, in a real window.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSPasteboard, NSPasteboardTypeString,
};
use objc2_foundation::{NSArray, NSPoint, NSString, NSURL};
use rustnative_apple::runtime::Pointer;
use rustnative_core::{
    Application, ColumnStyle, Command, CommandId, Component, ComponentContext, DropEffect, Event,
    GesturePhase, InputInterest, InputRequests, KeyCode, KeyModifiers, LayoutStyle, Node, Shortcut,
    Size, SizeMode, Window, WindowId,
};

use super::person;
use super::testing::{Harness, on_main};
use super::view::RnView;

type Log = Rc<RefCell<Vec<String>>>;

const SAVE: CommandId = CommandId::new("save");

/// A tray that takes drops, a board that is pinched, and a command.
struct Desk {
    log: Log,
    input: Option<InputRequests>,
    /// What a drop on the tray does.
    does: DropEffect,
}

impl Component for Desk {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, input: None, does: DropEffect::Copy }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        let size = LayoutStyle::new().width(SizeMode::Fixed(200)).height(SizeMode::Fixed(60));
        let part = |key: &str, children: Vec<Node>, input| {
            Node::column_with_layout(key, children, size, ColumnStyle::new()).with_input(input)
        };
        Node::column(
            "root",
            [
                part(
                    "tray",
                    vec![Node::label("words", "Here")],
                    InputInterest::new().drop_target(),
                ),
                part("board", Vec::new(), InputInterest::new().gestures()),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        context.command(
            Command::new(SAVE, "Save").shortcut(Shortcut::primary(KeyCode::Character('s'))),
        );
        self.view()
    }
    fn update(&mut self, event: Event) {
        let said = match event {
            Event::DragEnter { data, position, .. } => {
                if let Some(input) = &self.input {
                    input.set_drop_effect(self.does);
                }
                format!("enter {:?} at {},{}", data.text(), position.x, position.y)
            }
            Event::DragOver { .. } => "over".to_owned(),
            Event::DragLeave { .. } => "leave".to_owned(),
            Event::Drop { data, .. } => format!("drop {:?} {:?}", data.text(), data.files()),
            Event::Gesture { gesture, .. } => format!("{gesture:?}"),
            Event::Command { id } => format!("command {}", id.name()),
            _ => return,
        };
        self.log.borrow_mut().push(said);
    }
}

#[derive(Debug)]
struct Dragged {
    at: NSPoint,
    board: Retained<NSPasteboard>,
}

define_class!(
    /// A drag as the system tells of one.
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeTestDrag"]
    #[ivars = Dragged]
    struct Drag;

    impl Drag {
        #[unsafe(method(draggingLocation))]
        fn at(&self) -> NSPoint {
            self.ivars().at
        }

        #[unsafe(method_id(draggingPasteboard))]
        fn board(&self) -> Retained<NSPasteboard> {
            self.ivars().board.clone()
        }

        #[unsafe(method(draggingSourceOperationMask))]
        fn allowed(&self) -> NSDragOperation {
            NSDragOperation::Copy | NSDragOperation::Link
        }
    }
);

impl Drag {
    fn of(board: &Retained<NSPasteboard>, at: NSPoint, main: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main).set_ivars(Dragged { at, board: board.clone() });
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), init] }
    }

    fn info(&self) -> &ProtocolObject<dyn NSDraggingInfo> {
        // SAFETY: it has the methods of the protocol that this backend asks
        // for, and is given to nobody else.
        unsafe { &*std::ptr::from_ref(self).cast() }
    }
}

fn desk(test: impl FnOnce(&Harness, &Log, MainThreadMarker) + Send + 'static) {
    desk_that(DropEffect::Copy, |_| (), test);
}

/// A desk whose tray does `does`, once `before` was done to the application.
fn desk_that(
    does: DropEffect,
    before: impl FnOnce(&mut Application) + Send + 'static,
    test: impl FnOnce(&Harness, &Log, MainThreadMarker) + Send + 'static,
) {
    on_main(move |main| {
        let log = Log::default();
        let window = Window::new("Desk", Size::new(320, 200));
        let desk = Desk { does, ..Desk::new(Rc::clone(&log)) };
        let mut application = Application::new(desk, window);
        before(&mut application);
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        test(&harness, &log, main);
    });
}

fn root_of(harness: &Harness) -> Retained<RnView> {
    let window = harness.window(WindowId::PRIMARY).expect("a window");
    window.contentView().and_then(|root| root.downcast().ok()).expect("the framework's view")
}

/// A pasteboard of the test's own with a text on it.
fn words() -> Retained<NSPasteboard> {
    let board = NSPasteboard::pasteboardWithUniqueName();
    // SAFETY: the type is the framework's constant.
    unsafe {
        board.declareTypes_owner(&NSArray::from_slice(&[NSPasteboardTypeString]), None);
        board.setString_forType(&NSString::from_str("words"), NSPasteboardTypeString);
    }
    board
}

fn forget(board: &NSPasteboard) {
    // SAFETY: the method takes nothing and answers nothing.
    unsafe { msg_send![board, releaseGlobally] }
}

#[test]
fn a_drop_does_nothing_that_its_source_does_not_allow() {
    desk_that(
        DropEffect::Move,
        |_| (),
        |harness, log, main| {
            let board = words();
            let tray = harness.outer("tray");
            let at = tray.convertPoint_toView(NSPoint::new(7.0, 9.0), None);
            // (It allows a copy and a link.)
            let drag = Drag::of(&board, at, main);
            assert_eq!(root_of(harness).draggingEntered(drag.info()), NSDragOperation::None);
            assert_eq!(log.take().len(), 1, "the tray was asked");
            forget(&board);
        },
    );
}

#[test]
fn nothing_is_dropped_on_a_window_under_a_dialog() {
    let opens = |application: &mut Application| {
        let window = Window::new("Dialog", Size::new(150, 90));
        application.open_window(Desk::new(Log::default()), window, Some(WindowId::PRIMARY));
    };
    desk_that(DropEffect::Copy, opens, |harness, log, main| {
        let (root, tray) = (root_of(harness), harness.outer("tray"));
        let board = words();
        let at = tray.convertPoint_toView(NSPoint::new(7.0, 9.0), None);
        let drag = Drag::of(&board, at, main);
        assert_eq!(root.draggingEntered(drag.info()), NSDragOperation::None);
        assert!(!root.performDragOperation(drag.info()));
        assert_eq!(log.take(), [""; 0]);
        // A field of the system's would take it by itself: what the mouse is
        // over is not the field.
        let over = root.hitTest(tray.convertPoint_toView(NSPoint::new(7.0, 9.0), Some(&root)));
        let over = over.expect("a view");
        assert!(super::node_of(&over).is_none() && over != tray, "{over:?}");
        let wanted = root.registeredDraggedTypes();
        let taken = over.registeredDraggedTypes();
        assert!(!wanted.is_empty() && wanted.iter().all(|kind| taken.containsObject(&kind)));
        // Nor does the framework ask, were that not there.
        over.removeFromSuperview();
        assert_eq!(root.draggingEntered(drag.info()), NSDragOperation::None);
        assert!(!root.performDragOperation(drag.info()));
        assert_eq!(log.take(), [""; 0]);
        forget(&board);
    });
}

#[test]
fn what_is_dragged_over_a_node_asks_it_and_is_dropped_there() {
    desk(|harness, log, main| {
        let board = words();
        let root = root_of(harness);
        let (tray, other) = (harness.outer("tray"), harness.outer("board"));
        let over = |view: &objc2_app_kit::NSView, at: NSPoint| {
            Drag::of(&board, view.convertPoint_toView(at, None), main)
        };
        let inside = over(&tray, NSPoint::new(7.0, 9.0));
        assert_eq!(root.draggingEntered(inside.info()), NSDragOperation::Copy);
        // Its component says nothing of this one, which refuses it.
        assert_eq!(root.draggingUpdated(inside.info()), NSDragOperation::None);
        let beside = over(&other, NSPoint::new(5.0, 5.0));
        assert_eq!(root.draggingUpdated(beside.info()), NSDragOperation::None);
        assert!(!root.performDragOperation(beside.info()), "nobody takes it there");
        root.draggingEntered(inside.info());
        assert!(root.performDragOperation(inside.info()));
        let enter = "enter Some(\"words\") at 7,9";
        let wanted = [enter, "over", "leave", enter, "drop Some(\"words\") []"];
        assert_eq!(log.take(), wanted);

        // Two files at once, one with a space and another script in its name.
        let paths = ["/tmp/a b 日.txt", "/tmp/c.txt"];
        let urls = paths.map(|path| NSURL::fileURLWithPath(&NSString::from_str(path)));
        board.clearContents();
        assert!(
            board.writeObjects(&NSArray::from_retained_slice(
                &urls.map(ProtocolObject::from_retained)
            ))
        );
        root.draggingEntered(inside.info());
        root.performDragOperation(inside.info());
        let files = paths.map(PathBuf::from);
        assert_eq!(log.take()[1], format!("drop None {files:?}"));
        forget(&board);
    });
}

#[test]
fn a_shortcut_with_the_systems_own_modifier_is_commands() {
    desk(|harness, log, _| {
        let window = harness.window(WindowId::PRIMARY).expect("a window");
        let command = KeyModifiers { meta: true, ..KeyModifiers::default() };
        let control = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        assert!(person::press(&window, KeyCode::Character('s'), control, 0));
        harness.pump();
        assert_eq!(log.take(), [""; 0]);
        assert!(person::press(&window, KeyCode::Character('s'), command, 0));
        harness.pump();
        assert_eq!(log.take(), ["command save"]);
    });
}

// The system makes the events of a trackpad itself; what is made of them is
// given here as `events` reads it off one.
#[test]
fn a_pinch_is_the_nodes_it_began_over() {
    desk(|harness, log, _| {
        let (root, board) = (root_of(harness), harness.outer("board"));
        let NSPoint { x, y } = board.convertPoint_toView(NSPoint::new(20.0, 10.0), Some(&root));
        let pinch = |x: f64, y: f64, phase, by| {
            let pinch = Pointer::Pinch { x, y, phase, by };
            harness.with_registry(|registry| registry.pointer(WindowId::PRIMARY, pinch)).unwrap();
        };
        pinch(x, y, GesturePhase::Began, 0.0);
        pinch(x, y, GesturePhase::Changed, 0.5);
        // The fingers drift off it.
        pinch(x, y - 60.0, GesturePhase::Ended, 1.0);
        pinch(x, y, GesturePhase::Changed, 0.5);
        let seen = log.take();
        assert_eq!(seen.len(), 3, "{seen:?}");
        for (seen, (phase, scale, y)) in
            seen.iter().zip([("Began", "1.0", 10), ("Changed", "1.5", 10), ("Ended", "3.0", -50)])
        {
            let center = format!("Point {{ x: 20, y: {y} }}");
            let all = [phase, scale, &center].iter().all(|part| seen.contains(part));
            assert!(all, "{seen} is not {phase} of {scale} at {center}");
        }
    });
}

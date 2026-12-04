//! Re-entry into the backend while it is already running a callback
//! (L6-F21, plan tasks 0.21 and 6.4, U31).
//!
//! Win32 delivers a *sent* message synchronously, from inside whatever
//! call sent it: a `SetWindowTextW` on an `EDIT` sends `EN_CHANGE` to its
//! parent before it returns, and a component that calls `SendMessageW` sends
//! straight into the window procedure. These tests send such messages from
//! inside a dispatch and check that the backend never runs a second callback
//! against the runtime the first one is using, that what it postpones still
//! arrives, and that what the framework itself wrote never comes back as
//! something the person did.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, ColumnStyle, Component, Event, Lifecycle,
    Node, NodeId, PanicPolicy, Size, Window, WindowId,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_CHAR, WM_COMMAND, WM_ENDSESSION, WM_QUERYENDSESSION, WM_SIZE,
};

use super::harness::NativeHarness;

type Log = Rc<RefCell<Vec<String>>>;

fn size_lparam(width: u16, height: u16) -> LPARAM {
    isize::try_from((u32::from(height) << 16) | u32::from(width)).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// A programmatic write is never a person's edit (L6-F21, U31)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct FieldProps {
    log: Log,
}

struct Field {
    props: FieldProps,
    value: String,
}

impl Component for Field {
    type Props = FieldProps;
    type Message = ();
    fn new(props: FieldProps) -> Self {
        Self { props, value: String::new() }
    }
    fn props(&self) -> &FieldProps {
        &self.props
    }
    fn set_props(&mut self, props: FieldProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::text_input("field", self.value.clone()), Node::button("set", "Set")],
        )
    }
    fn update(&mut self, event: Event) {
        let mut log = self.props.log.borrow_mut();
        match event {
            // A resize writes the field, which is the shape L6-F21 was
            // reproduced with: the write happens inside the `WM_SIZE`
            // handler's render.
            Event::WindowResized { .. } => {
                self.value = "programmatic".to_owned();
                log.push("resized".to_owned());
            }
            Event::WindowStateChanged { .. } => log.push("state".to_owned()),
            Event::Click { .. } => {
                self.value = "by click".to_owned();
                log.push("click".to_owned());
            }
            Event::TextChanged { value, .. } => {
                log.push(format!("text:{value}"));
                self.value = value;
            }
            _ => {}
        }
    }
}

// L6-F21, U31
#[test]
fn a_programmatic_text_write_is_never_reported_and_never_swallows_the_next_keystroke() {
    let log = Log::default();
    let mut application = Application::new(
        Field::new(FieldProps { log: log.clone() }),
        Window::new("field", Size::new(320, 200)),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    log.borrow_mut().clear();

    let window = harness.hwnd(WindowId::PRIMARY);
    harness.send(window, WM_SIZE, 0, size_lparam(300, 180));
    assert_eq!(
        *log.borrow(),
        ["resized", "state"],
        "the write the resize caused is not an edit, and nothing ran inside the resize"
    );
    log.borrow_mut().clear();

    harness.click(WindowId::PRIMARY, "set");
    assert_eq!(*log.borrow(), ["click"], "the click's own write is not an edit either");
    log.borrow_mut().clear();

    // The person's next keystroke is theirs, and arrives.
    let field = harness.expect_control(WindowId::PRIMARY, "field");
    harness.send(field, WM_CHAR, usize::from(b'x'), 1);
    let typed = log.borrow().clone();
    assert_eq!(typed.len(), 1, "one keystroke, one edit: {typed:?}");
    assert!(typed[0].starts_with("text:") && typed[0].contains('x'), "{typed:?}");
}

// ---------------------------------------------------------------------------
// Messages sent during a dispatch never re-enter it (Task 6.4)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct NesterProps {
    depth: Rc<Cell<u32>>,
    deepest: Rc<Cell<u32>>,
    resized: Rc<Cell<u32>>,
    clicks: Rc<Cell<u32>>,
    button: Rc<Cell<isize>>,
}

struct Nester {
    props: NesterProps,
    count: u32,
}

const NESTED_SENDS: u16 = 20;

impl Component for Nester {
    type Props = NesterProps;
    type Message = ();
    fn new(props: NesterProps) -> Self {
        Self { props, count: 0 }
    }
    fn props(&self) -> &NesterProps {
        &self.props
    }
    fn set_props(&mut self, props: NesterProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::button("go", "Go"), Node::label("count", format!("{}", self.count))],
        )
    }
    fn update(&mut self, event: Event) {
        let props = self.props.clone();
        props.depth.set(props.depth.get() + 1);
        props.deepest.set(props.deepest.get().max(props.depth.get()));
        match event {
            Event::WindowResized { .. } => props.resized.set(props.resized.get() + 1),
            Event::Click { .. } => {
                props.clicks.set(props.clicks.get() + 1);
                self.count += 1;
                let root = crate::native_window_handle(WindowId::PRIMARY).unwrap_or(0) as HWND;
                let button = props.button.get();
                for step in 0..NESTED_SENDS {
                    // SAFETY: `root` and `button` are live windows of this
                    // thread; each message carries plain values.
                    unsafe {
                        SendMessageW(root, WM_SIZE, 0, size_lparam(300 + step, 200));
                        // A synthesized click on the button, sent the way
                        // the control itself would.
                        SendMessageW(root, WM_COMMAND, 0, button);
                    }
                }
            }
            _ => {}
        }
        props.depth.set(props.depth.get() - 1);
    }
}

// Task 6.4, L6-F21
#[test]
fn messages_sent_from_inside_a_dispatch_never_reenter_it_and_still_arrive() {
    let props = NesterProps {
        depth: Rc::default(),
        deepest: Rc::default(),
        resized: Rc::default(),
        clicks: Rc::default(),
        button: Rc::default(),
    };
    let mut application =
        Application::new(Nester::new(props.clone()), Window::new("nester", Size::new(320, 200)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    props.button.set(harness.expect_control(WindowId::PRIMARY, "go") as isize);
    props.resized.set(0);

    harness.click(WindowId::PRIMARY, "go");
    assert_eq!(props.deepest.get(), 1, "no callback ran inside another one's dispatch");
    assert_eq!(
        props.resized.get(),
        u32::from(NESTED_SENDS),
        "every resize sent during the dispatch was delivered after it"
    );
    assert_eq!(props.clicks.get(), 1, "a click the application synthesized is not the person's");
    assert!(harness.error_for(WindowId::PRIMARY).is_none());
}

// ---------------------------------------------------------------------------
// Text outside the Basic Multilingual Plane (L6-F22)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct EditorProps {
    log: Log,
}

struct Editor {
    props: EditorProps,
}

impl Component for Editor {
    type Props = EditorProps;
    type Message = ();
    fn new(props: EditorProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &EditorProps {
        &self.props
    }
    fn set_props(&mut self, props: EditorProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::column_with_layout(
                "editor",
                [],
                rustnative_core::LayoutStyle::new()
                    .width(rustnative_core::SizeMode::Fixed(120))
                    .height(rustnative_core::SizeMode::Fixed(30)),
                ColumnStyle::new(),
            )
            .with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true),
            )],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::TextInput { text, .. } => self.props.log.borrow_mut().push(text),
            Event::Lifecycle(lifecycle) => {
                self.props.log.borrow_mut().push(format!("{lifecycle:?}"));
            }
            _ => {}
        }
    }
}

fn editor_application(log: &Log) -> Application {
    Application::new(
        Editor::new(EditorProps { log: log.clone() }),
        Window::new("editor", Size::new(320, 200)),
    )
}

// L6-F22
#[test]
fn a_character_outside_the_bmp_reaches_a_custom_text_target_whole() {
    let log = Log::default();
    let mut application = editor_application(&log);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let editor = harness.expect_control(WindowId::PRIMARY, "editor");
    // SAFETY: a live window of this thread.
    unsafe { SetFocus(editor) };
    harness.post(harness.hwnd(WindowId::PRIMARY), 0, 0, 0);
    log.borrow_mut().clear();

    // U+1F600 arrives as two `WM_CHAR`s, one per UTF-16 surrogate.
    for unit in "😀b".encode_utf16() {
        harness.post(editor, WM_CHAR, usize::from(unit), 1);
    }
    // A low surrogate with no high one before it is not a character.
    harness.post(editor, WM_CHAR, 0xDE00, 1);
    harness.post(editor, WM_CHAR, usize::from(b'c'), 1);
    assert_eq!(*log.borrow(), ["😀", "b", "c"]);
}

// ---------------------------------------------------------------------------
// The session ends only when Windows says it ends (L6-F23)
// ---------------------------------------------------------------------------

// L6-F23
#[test]
fn terminating_is_delivered_when_the_session_ends_not_when_it_is_asked() {
    let log = Log::default();
    let mut application = editor_application(&log);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    log.borrow_mut().clear();

    assert_eq!(harness.send(window, WM_QUERYENDSESSION, 0, 0), 1, "the session may end");
    assert!(log.borrow().is_empty(), "asked, not ended: {:?}", log.borrow());
    // Another application refused: the session goes on.
    harness.send(window, WM_ENDSESSION, 0, 0);
    assert!(log.borrow().is_empty(), "a vetoed shutdown ends nothing: {:?}", log.borrow());
    harness.send(window, WM_ENDSESSION, 1, 0);
    assert_eq!(*log.borrow(), [format!("{:?}", Lifecycle::Terminating)]);
}

// ---------------------------------------------------------------------------
// A render a panic interrupted is not built on (L6-F23)
// ---------------------------------------------------------------------------

struct Grower {
    late: bool,
    clicks: u32,
}

impl Component for Grower {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { late: false, clicks: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children =
            vec![Node::button("add", "Add"), Node::label("clicks", format!("{}", self.clicks))];
        if self.late {
            children.push(Node::label("late", "Late"));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            self.late = true;
            self.clicks += 1;
        }
    }
}

// L6-F23
#[test]
fn a_render_a_contained_panic_interrupted_is_realized_again_whole() {
    let panicked = Rc::new(Cell::new(false));
    let once = panicked.clone();
    crate::clear_mappers();
    crate::register_mapper(
        crate::MapperTarget::Key("late".to_owned()),
        crate::MappedProperty::Text,
        crate::MapperMode::Extend,
        move |_| {
            assert!(once.replace(true), "a mapper panicked in the middle of a render");
        },
    );
    let mut application =
        Application::new(Grower::new(()), Window::new("grow", Size::new(320, 200)));
    application.set_panic_policy(PanicPolicy::ReportAndContinue);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.click(WindowId::PRIMARY, "add");
    assert!(panicked.get(), "the render was interrupted");
    harness.click(WindowId::PRIMARY, "add");
    crate::clear_mappers();
    assert!(
        harness.error_for(WindowId::PRIMARY).is_none(),
        "{:?}",
        harness.error_for(WindowId::PRIMARY)
    );
    assert!(!harness.quit_requested());
    assert!(
        harness.control(WindowId::PRIMARY, "late").is_some(),
        "the interrupted insert is realized"
    );
    let realized = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        runtime.renderer.snapshot.nodes().filter(|node| node.id == NodeId::from_key("late")).count()
    });
    assert_eq!(realized, 1);
}

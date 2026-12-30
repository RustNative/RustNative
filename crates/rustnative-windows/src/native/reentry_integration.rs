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

use rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, ColumnStyle, Component, Event, Lifecycle,
    Node, NodeId, PanicPolicy, Size, Window, WindowId,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, SendMessageW, TranslateMessage,
    WM_CHAR, WM_COMMAND, WM_ENDSESSION, WM_QUERYENDSESSION, WM_SIZE,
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
        ["resized"],
        "the write the resize caused is not an edit, and nothing ran inside the resize"
    );
    log.borrow_mut().clear();

    // The window's state is told where it changed, not with each size.
    let maximized = windows_sys::Win32::UI::WindowsAndMessaging::SIZE_MAXIMIZED as usize;
    for (how, heard) in [(maximized, ["resized", "state"].as_slice()), (maximized, &["resized"])] {
        harness.send(window, WM_SIZE, how, size_lparam(400, 300));
        assert_eq!(*log.borrow(), heard);
        log.borrow_mut().clear();
    }
    harness.send(window, WM_SIZE, 0, size_lparam(300, 180));
    assert_eq!(*log.borrow(), ["resized", "state"], "and as it is given back");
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

/// Clears the registered mappers when a test ends, also when it fails.
struct ClearMappers;

impl Drop for ClearMappers {
    fn drop(&mut self) {
        crate::clear_mappers();
    }
}

/// A text field whose value only a resize sets, and which records every
/// edit reported to it without storing it: a mapper write reported as an
/// edit shows up in the log instead of looping the field against itself.
struct Shown {
    props: FieldProps,
    value: String,
}

impl Component for Shown {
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
        Node::column("root", [Node::text_input("field", self.value.clone())])
    }
    fn update(&mut self, event: Event) {
        let mut log = self.props.log.borrow_mut();
        match event {
            Event::WindowResized { .. } => {
                self.value = "programmatic".to_owned();
                log.push("resized".to_owned());
            }
            Event::WindowStateChanged { .. } => log.push("state".to_owned()),
            Event::TextChanged { value, .. } => log.push(format!("text:{value}")),
            _ => {}
        }
    }
}

/// A text mapper writes the text itself, for the framework: what the control
/// sends about that write is not the person's edit either, whether the
/// mapper replaces the built-in one or extends it (re-review 2, finding 2).
// L6-F21, U31
#[test]
fn a_text_mappers_write_is_never_reported_as_an_edit() {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW;
    crate::clear_mappers();
    let _clear = ClearMappers;
    let write = |context: &crate::MapperContext<'_>, text: String| {
        let text = super::util::wide(text);
        // SAFETY: the mapper is handed a live control's `HWND`; `text`
        // outlives the call.
        unsafe {
            SetWindowTextW(context.hwnd as HWND, text.as_ptr());
        }
    };
    let log = Log::default();
    let mut application = Application::new(
        Shown::new(FieldProps { log: log.clone() }),
        Window::new("mapped", Size::new(320, 200)),
    );
    crate::register_mapper(
        application.ui_thread(),
        crate::MapperTarget::Key("field".into()),
        crate::MappedProperty::Text,
        crate::MapperMode::Replace,
        move |context| write(context, format!("[{}]", context.node.text.as_deref().unwrap_or(""))),
    );
    crate::register_mapper(
        application.ui_thread(),
        crate::MapperTarget::Key("field".into()),
        crate::MappedProperty::Text,
        crate::MapperMode::Extend,
        move |context| {
            let text = super::util::window_text(context.hwnd as HWND);
            write(context, format!("{text}!"));
        },
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let field = harness.expect_control(WindowId::PRIMARY, "field");
    let shown = super::util::window_text(field);
    assert!(shown.starts_with('[') && shown.ends_with("]!"), "both mappers wrote: {shown:?}");
    assert!(
        log.borrow().iter().all(|entry| !entry.starts_with("text:")),
        "the mappers' writes at creation are not edits: {:?}",
        log.borrow()
    );
    log.borrow_mut().clear();

    let window = harness.hwnd(WindowId::PRIMARY);
    harness.send(window, WM_SIZE, 0, size_lparam(300, 180));
    assert_eq!(super::util::window_text(field), "[programmatic]!");
    assert_eq!(*log.borrow(), ["resized"], "the mappers' writes on an update are not edits either");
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
                if self.count > 1 {
                    // Only the person's click sends; the synthesized ones
                    // arrive after it and are counted.
                    props.depth.set(props.depth.get() - 1);
                    return;
                }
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
    assert_eq!(
        props.clicks.get(),
        1 + u32::from(NESTED_SENDS),
        "a click the application synthesized is delivered after the dispatch, never dropped"
    );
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
            ["editor", "other"].map(|key| {
                Node::column_with_layout(
                    key,
                    [],
                    rustnative_core::LayoutStyle::new()
                        .width(rustnative_core::SizeMode::Fixed(120))
                        .height(rustnative_core::SizeMode::Fixed(30)),
                    ColumnStyle::new(),
                )
                .with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true),
                )
            }),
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
    // A high surrogate followed by an ordinary character: the character.
    harness.post(editor, WM_CHAR, 0xD83D, 1);
    harness.post(editor, WM_CHAR, usize::from(b'd'), 1);
    assert_eq!(*log.borrow(), ["😀", "b", "c", "d"]);
    log.borrow_mut().clear();

    // Focus moves between the two halves: the pair is nobody's.
    harness.post(editor, WM_CHAR, 0xD83D, 1);
    let other = harness.expect_control(WindowId::PRIMARY, "other");
    // SAFETY: a live window of this thread.
    unsafe { SetFocus(other) };
    harness.post(harness.hwnd(WindowId::PRIMARY), 0, 0, 0);
    log.borrow_mut().clear();
    harness.post(other, WM_CHAR, 0xDE00, 1);
    harness.post(other, WM_CHAR, usize::from(b'e'), 1);
    assert_eq!(*log.borrow(), ["e"], "half a character never reaches another target");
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
    let mut application =
        Application::new(Grower::new(()), Window::new("grow", Size::new(320, 200)));
    application.set_panic_policy(PanicPolicy::ReportAndContinue);
    crate::register_mapper(
        application.ui_thread(),
        crate::MapperTarget::Key("late".to_owned()),
        crate::MappedProperty::Text,
        crate::MapperMode::Extend,
        move |_| {
            assert!(once.replace(true), "a mapper panicked in the middle of a render");
        },
    );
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

// ---------------------------------------------------------------------------
// Fix round 1: the registry, modal loops, panics, and lent windows
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct CountProps {
    clicks: Rc<Cell<u32>>,
}

struct Counter {
    props: CountProps,
}

impl Component for Counter {
    type Props = CountProps;
    type Message = ();
    fn new(props: CountProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &CountProps {
        &self.props
    }
    fn set_props(&mut self, props: CountProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("root", [Node::button("b", "B")])
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            self.props.clicks.set(self.props.clicks.get() + 1);
        }
    }
}

fn counter_window(title: &str) -> Window {
    Window::new(title, Size::new(320, 200))
}

/// A window that asks to close runs its dispatch, and only then does the
/// registry reconcile the window set: `WindowRegistry::sync` walks every
/// runtime, the closing one included, so it must never run while that
/// runtime is borrowed (`sync` checks this in debug builds).
// L6-F21 (review round 1, finding 1)
#[test]
fn a_window_closing_itself_is_reconciled_after_its_dispatch_ends() {
    let props = CountProps { clicks: Rc::default() };
    let mut application = Application::new(Counter::new(props.clone()), counter_window("primary"));
    let secondary =
        application.open_window(Counter::new(props.clone()), counter_window("secondary"), None);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let hwnd = harness.hwnd(secondary);

    harness.request_close(secondary);
    assert!(harness.is_destroyed(secondary));
    assert!(!NativeHarness::window_exists(hwnd));
    assert!(
        harness.error_for(WindowId::PRIMARY).is_none(),
        "{:?}",
        harness.error_for(WindowId::PRIMARY)
    );
    assert!(harness.error_for(secondary).is_none(), "{:?}", harness.error_for(secondary));
    assert!(!harness.quit_requested());
}

#[derive(Clone, PartialEq)]
struct AskProps {
    depth: Rc<Cell<u32>>,
    deepest: Rc<Cell<u32>>,
    /// The other window's root and button.
    target: Rc<Cell<(isize, isize)>>,
}

/// Runs a modal loop inside `update`, as a component calling `MessageBoxW`
/// does, while a click arrives for another window.
struct Asker {
    props: AskProps,
}

impl Component for Asker {
    type Props = AskProps;
    type Message = ();
    fn new(props: AskProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &AskProps {
        &self.props
    }
    fn set_props(&mut self, props: AskProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("root", [Node::button("ask", "Ask")])
    }
    fn update(&mut self, event: Event) {
        let props = self.props.clone();
        props.depth.set(props.depth.get() + 1);
        props.deepest.set(props.deepest.get().max(props.depth.get()));
        if let Event::Click { .. } = event {
            let (root, button) = props.target.get();
            // SAFETY: `root` and `button` are live windows of this thread;
            // the loop below is an ordinary modal pump.
            unsafe {
                PostMessageW(root as HWND, WM_COMMAND, 0, button);
                let mut message = MSG::default();
                for _ in 0..200 {
                    if PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) == 0 {
                        break;
                    }
                    TranslateMessage(&raw const message);
                    DispatchMessageW(&raw const message);
                }
            }
        }
        props.depth.set(props.depth.get() - 1);
    }
}

// L6-F21 (review round 1, finding 2)
#[test]
fn a_click_in_another_window_during_a_modal_loop_in_update_is_delivered_after_it() {
    let props = AskProps { depth: Rc::default(), deepest: Rc::default(), target: Rc::default() };
    let other = CountProps { clicks: Rc::default() };
    let mut application = Application::new(Asker::new(props.clone()), counter_window("asker"));
    let second =
        application.open_window(Counter::new(other.clone()), counter_window("other"), None);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    props.target.set((harness.hwnd(second) as isize, harness.expect_control(second, "b") as isize));

    harness.click(WindowId::PRIMARY, "ask");
    assert_eq!(props.deepest.get(), 1, "nothing ran inside the modal loop's dispatch");
    assert_eq!(other.clicks.get(), 1, "the click in the other window arrived, after the loop");
}

#[derive(Clone, PartialEq)]
struct DoomedProps {
    resized: Rc<Cell<u32>>,
}

/// Sends itself a resize, then panics, in the same dispatch.
struct Doomed {
    props: DoomedProps,
}

impl Component for Doomed {
    type Props = DoomedProps;
    type Message = ();
    fn new(props: DoomedProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &DoomedProps {
        &self.props
    }
    fn set_props(&mut self, props: DoomedProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("root", [Node::button("go", "Go")])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::WindowResized { .. } => self.props.resized.set(self.props.resized.get() + 1),
            Event::Click { .. } => {
                let root = crate::native_window_handle(WindowId::PRIMARY).unwrap_or(0) as HWND;
                // SAFETY: a live window of this thread; plain values.
                unsafe { SendMessageW(root, WM_SIZE, 0, size_lparam(300, 200)) };
                panic!("a component panicked after sending itself a message");
            }
            _ => {}
        }
    }
}

// L6-F21 (review round 1, finding 6)
#[test]
fn a_fatal_panic_ends_the_run_before_any_postponed_work_reaches_the_application() {
    let props = DoomedProps { resized: Rc::default() };
    let mut application = Application::new(Doomed::new(props.clone()), counter_window("doomed"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    props.resized.set(0);
    harness.click(WindowId::PRIMARY, "go");
    assert!(harness.quit_requested(), "the default policy ends the run");
    assert_eq!(props.resized.get(), 0, "nothing reached the application after its fatal panic");
}

/// Registers a factory for `lent` that lends one static control, made the
/// first time and remembered in `lent`, as an application lends a window it
/// owns.
fn lend_a_window(lent: &Rc<Cell<isize>>) {
    let lent = lent.clone();
    crate::register_foreign("lent", Size::new(60, 20), move |parent| {
        let class = super::util::wide("STATIC");
        // SAFETY: `parent` is the live window the factory is given; the
        // class name outlives the call.
        let hwnd = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                windows_sys::Win32::UI::WindowsAndMessaging::WS_CHILD
                    | windows_sys::Win32::UI::WindowsAndMessaging::WS_VISIBLE,
                0,
                0,
                60,
                20,
                parent,
                std::ptr::null_mut(),
                super::util::module_instance(),
                std::ptr::null(),
            )
        };
        if lent.get() == 0 {
            lent.set(hwnd as isize);
        }
        Some(crate::ForeignControl { hwnd, ownership: crate::Ownership::Borrowed })
    });
}

fn alive(hwnd: isize) -> bool {
    NativeHarness::window_exists(hwnd as HWND)
}

fn destroy(hwnd: isize) {
    // SAFETY: the test's own window; a stale handle makes the call fail.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd as HWND) };
}

fn lent_node() -> Node {
    Node::column(
        "holder",
        [Node::foreign(
            "lent",
            "lent",
            rustnative_core::LayoutStyle::new()
                .width(rustnative_core::SizeMode::Fixed(60))
                .height(rustnative_core::SizeMode::Fixed(20)),
        )],
    )
}

struct LendingGrower {
    late: bool,
}

impl Component for LendingGrower {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { late: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![Node::button("add", "Add"), lent_node()];
        if self.late {
            children.push(Node::label("late", "Late"));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            self.late = true;
        }
    }
}

// L6-F23 (review round 1, finding 3)
#[test]
fn rebuilding_an_interrupted_render_hands_back_the_windows_the_application_lent() {
    let lent = Rc::new(Cell::new(0));
    lend_a_window(&lent);
    let panicked = Rc::new(Cell::new(false));
    let once = panicked.clone();
    crate::clear_mappers();
    let mut application =
        Application::new(LendingGrower::new(()), Window::new("lending", Size::new(320, 200)));
    application.set_panic_policy(PanicPolicy::ReportAndContinue);
    crate::register_mapper(
        application.ui_thread(),
        crate::MapperTarget::Key("late".to_owned()),
        crate::MappedProperty::Text,
        crate::MapperMode::Extend,
        move |_| assert!(once.replace(true), "a mapper panicked in the middle of a render"),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.click(WindowId::PRIMARY, "add");
    harness.click(WindowId::PRIMARY, "add");
    crate::clear_mappers();
    assert!(panicked.get());
    assert!(harness.error_for(WindowId::PRIMARY).is_none());
    let first = lent.get();
    assert!(alive(first), "the lent window survived the rebuild");
    destroy(first);
}

struct SelfDestroyer;

impl Component for SelfDestroyer {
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
        Node::column("root", [Node::button("go", "Go"), lent_node()])
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            let root = crate::native_window_handle(WindowId::PRIMARY).unwrap_or(0) as HWND;
            // SAFETY: the component's own live window.
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(root) };
        }
    }
}

// L6-F21 (review round 1, finding 4)
#[test]
fn a_window_destroyed_inside_a_dispatch_hands_back_the_windows_the_application_lent() {
    let lent = Rc::new(Cell::new(0));
    lend_a_window(&lent);
    let mut application =
        Application::new(SelfDestroyer::new(()), Window::new("self", Size::new(320, 200)));
    application.set_panic_policy(PanicPolicy::ReportAndContinue);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let root = harness.hwnd(WindowId::PRIMARY);
    harness.click(WindowId::PRIMARY, "go");
    assert!(!NativeHarness::window_exists(root));
    let first = lent.get();
    assert!(alive(first), "the lent window outlived the window it was lent to");
    destroy(first);
}

/// Destroys its own window from inside an update, with a surface in it.
struct Presenting {
    surface: Rc<Cell<Option<rustnative_core::SurfaceId>>>,
}

impl Component for Presenting {
    type Props = Rc<Cell<Option<rustnative_core::SurfaceId>>>;
    type Message = ();
    fn new(surface: Self::Props) -> Self {
        Self { surface }
    }
    fn props(&self) -> &Self::Props {
        &self.surface
    }
    fn set_props(&mut self, surface: Self::Props) {
        self.surface = surface;
    }
    fn view(&self) -> Node {
        let size = rustnative_core::LayoutStyle::new()
            .width(rustnative_core::SizeMode::Fixed(60))
            .height(rustnative_core::SizeMode::Fixed(20));
        let holder = Node::column("holder", [Node::native_surface("surface", size)]);
        Node::column("root", [Node::button("go", "Go"), holder])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => {
                let root = crate::native_window_handle(WindowId::PRIMARY).unwrap_or(0) as HWND;
                // SAFETY: the component's own live window.
                unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(root) };
            }
            Event::SurfaceResized { surface, .. } => self.surface.set(Some(surface)),
            _ => {}
        }
    }
}

// L6-F31 (review B3): the runtime that knows the surface was held, so it
// was let go of only after Windows had destroyed it with the window.
#[test]
fn a_window_destroyed_inside_a_dispatch_leaves_a_surface_to_whoever_holds_it() {
    let surface = Rc::new(Cell::new(None));
    let window = Window::new("self", Size::new(320, 200));
    let mut application = Application::new(Presenting::new(Rc::clone(&surface)), window);
    application.set_panic_policy(PanicPolicy::ReportAndContinue);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let root = harness.hwnd(WindowId::PRIMARY);
    let id = surface.get().expect("the surface was laid out");
    let handle = crate::native_surface(id).expect("and can be drawn to");
    harness.click(WindowId::PRIMARY, "go");
    assert!(!NativeHarness::window_exists(root));
    let hwnd = handle.hwnd() as HWND;
    assert!(alive(hwnd as isize), "a thread is rendering to it");
    drop(handle);
    harness.pump();
    assert!(!alive(hwnd as isize), "and it is gone with the last handle");
}

// ---------------------------------------------------------------------------
// Fix round 2: a start that fails leaves nothing behind (review N1)
// ---------------------------------------------------------------------------

/// A window whose first render panics: its one node is made by a foreign
/// factory that panics. (A component's own `view` cannot fail the start:
/// the first render realizes the tree `Application::new` already built.)
struct Broken;

impl Component for Broken {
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
        Node::column(
            "root",
            [Node::foreign(
                "boom",
                "boom",
                rustnative_core::LayoutStyle::new()
                    .width(rustnative_core::SizeMode::Fixed(60))
                    .height(rustnative_core::SizeMode::Fixed(20)),
            )],
        )
    }
    fn update(&mut self, _: Event) {}
}

fn broken_application() -> Application {
    crate::register_foreign("boom", Size::new(60, 20), |_| {
        panic!("the first render panicked");
    });
    Application::new(Broken::new(()), counter_window("broken"))
}

fn no_primary_window_left(what: &str) {
    let orphan = crate::native_window_handle(WindowId::PRIMARY);
    assert!(
        orphan.is_none_or(|hwnd| !alive(hwnd)),
        "{what}: a window outlived the runtime its slot points at"
    );
    assert!(
        super::context::postponed_is_empty(),
        "{what}: work for freed runtimes is still queued"
    );
}

/// Whether a run's loop dispatched its timer.
static TICKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The timer ends the run it fires in.
unsafe extern "system" fn tick(_: HWND, _: u32, _: usize, _: u32) {
    super::message_loop::guarded(
        "test timer",
        std::ptr::null_mut(),
        || (),
        || {
            TICKED.store(true, std::sync::atomic::Ordering::SeqCst);
            // SAFETY: a plain exit code.
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) };
        },
    );
}

/// A framework-owned run on this thread starts and reaches its loop: a
/// `WM_QUIT` left queued would end it before its timer fires.
fn a_run_reaches_its_loop(what: &str) {
    use rustnative_core::Platform as _;
    use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
    TICKED.store(false, std::sync::atomic::Ordering::SeqCst);
    // SAFETY: a thread timer (no window) whose callback is `tick`.
    let timer = unsafe { SetTimer(std::ptr::null_mut(), 0, 20, Some(tick)) };
    assert_ne!(timer, 0, "SetTimer");
    let props = CountProps { clicks: Rc::default() };
    let application = Application::new(Counter::new(props), counter_window("next"));
    let ran = crate::WindowsPlatform::new().run(application);
    // SAFETY: the thread timer made above.
    unsafe { KillTimer(std::ptr::null_mut(), timer) };
    assert!(ran.is_ok(), "{what}: {ran:?}");
    assert!(
        TICKED.load(std::sync::atomic::Ordering::SeqCst),
        "{what}: the next run ended before its loop dispatched anything"
    );
}

/// Started from inside one of the backend's own callbacks, a run is refused,
/// and the work that callback postponed still arrives once it is done
/// (re-review 2, finding 4).
// L6-F21
#[test]
fn a_run_started_inside_a_callback_is_refused_and_leaves_its_queue_alone() {
    use rustnative_core::Platform as _;
    let _lock = super::harness::exclusive();
    let arrived = Rc::new(Cell::new(false));
    let refused = a_refused_start_leaves_it_unstarted(|application| {
        super::context::exclusive(|| {
            let arrived = arrived.clone();
            super::context::when_free("test", std::ptr::null_mut(), move || arrived.set(true));
            crate::WindowsPlatform::new().run(application)
        })
        .expect("nothing held the state")
    });
    assert!(matches!(refused, crate::Error::Reentered), "{refused:?}");
    assert!(arrived.get(), "the refused run dropped the outer callback's queued work");
}

// L6-F21 (re-review 1, N1)
#[test]
fn a_run_or_guest_whose_first_render_panics_leaves_no_window_and_no_work_behind() {
    use rustnative_core::Platform as _;
    let _lock = super::harness::exclusive();

    let application = broken_application();
    let failed = crate::WindowsPlatform::new().run(application);
    assert!(failed.is_err(), "{failed:?}");
    no_primary_window_left("run");
    // Nothing queued during the failed start reached the application in
    // its teardown, to panic again and end the next run (re-review 2,
    // finding 3).
    a_run_reaches_its_loop("after a failed run");

    let mut application = broken_application();
    let failed = crate::WindowsPlatform::new().with_external(&mut application, |_| ());
    assert!(failed.is_err(), "{failed:?}");
    drop(application);
    no_primary_window_left("guest");
    a_run_reaches_its_loop("after a failed guest");

    // The thread runs on cleanly.
    let props = CountProps { clicks: Rc::default() };
    let mut application = Application::new(Counter::new(props), counter_window("after"));
    let primary = crate::WindowsPlatform::new()
        .with_external(&mut application, |guest| {
            let mut message = MSG::default();
            // SAFETY: an ordinary host loop over this thread's queue.
            unsafe {
                while PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if !guest.handle_message(&message).unwrap_or(false) {
                        TranslateMessage(&raw const message);
                        DispatchMessageW(&raw const message);
                    }
                }
            }
            guest.window(WindowId::PRIMARY)
        })
        .expect("a guest after the failed starts");
    assert!(primary.is_some());
    a_run_reaches_its_loop("at the end");
}

// U42 (a): it went on to free the runtimes its windows still pointed at.
#[test]
fn a_run_torn_down_under_a_callbacks_hold_leaves_its_windows_their_state() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindow};

    struct Plain;
    impl Component for Plain {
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
            Node::label("hello", "Hello")
        }
        fn update(&mut self, _: Event) {}
    }

    // Until the window is gone too.
    let _exclusive = super::harness::exclusive();
    // Leaked, as what outlives the harness here still refers to it.
    let application =
        Box::leak(Box::new(Application::new(Plain, Window::new("held", Size::new(200, 100)))));
    // SAFETY: `application` lives for good.
    let harness = unsafe { NativeHarness::attach(application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let ended = super::context::exclusive(|| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(harness)))
    })
    .expect("no callback holds the state");
    assert_eq!(ended.is_err(), cfg!(debug_assertions), "a debug build says so");
    // SAFETY: a handle may be asked about whether or not it is one; the
    // window is this thread's, and what it points at was kept.
    unsafe {
        assert_ne!(IsWindow(window), 0, "it was not destroyed under the hold");
        assert_ne!(DestroyWindow(window), 0, "and can still be, reading its state");
    }
}

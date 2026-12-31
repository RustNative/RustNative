//! Fields that are read only: the keyboard gets to them and their text can be
//! selected and copied, and nothing changes it but the application.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustnative_core::{
    Application, CalendarDate, Component, Control, Event, Node, NodeId, Size, Window, WindowId,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::Controls::{EM_GETSEL, EM_REPLACESEL, EM_SETSEL, EM_UNDO};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    IsWindowEnabled, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CB_SHOWDROPDOWN, EVENT_OBJECT_SELECTION, EVENT_OBJECT_VALUECHANGE, LB_GETTOPINDEX,
    OBJID_CLIENT, WINEVENT_OUTOFCONTEXT, WM_CHAR, WM_CLEAR, WM_COPY, WM_CUT, WM_IME_CHAR,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NULL, WM_PASTE, WM_SETTEXT,
};

use super::harness::NativeHarness;
use super::rendering::native_controls;
use super::util::{focus_window, focused_window, window_text};

/// Every kind of field a person types into.
const FIELDS: [&str; 4] = ["line", "secret", "lines", "number"];

struct Form {
    read_only: Rc<Cell<bool>>,
    texts: [String; 3],
    number: i64,
    clicks: u32,
    log: Rc<RefCell<Vec<Event>>>,
}

impl Component for Form {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        let texts = [(); 3].map(|()| "text".to_owned());
        Self { read_only: Rc::default(), texts, number: 10, clicks: 0, log: Rc::default() }
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        let [line, secret, lines] = &self.texts;
        let nodes = [
            Node::text_input("line", line),
            Node::text_input("secret", secret).masked(true),
            Node::control("lines", Control::MultilineText { value: lines.clone() }),
            Node::control("number", Control::Spinner { value: self.number, min: 10, max: 100 }),
        ];
        let mut nodes = nodes
            .map(|node| {
                let info = node.accessibility().clone().read_only(self.read_only.get());
                node.with_accessibility(info)
            })
            .to_vec();
        nodes.push(Node::button("go", format!("{} clicks", self.clicks)));
        Node::column("root", nodes)
    }

    fn update(&mut self, event: Event) {
        match &event {
            Event::Click { .. } => self.clicks += 1,
            Event::ValueChanged { value, .. } => self.number = *value,
            Event::TextChanged { target, value } => {
                let at = FIELDS.iter().position(|key| *target == NodeId::from_key(key));
                self.texts[at.expect("a field of text")].clone_from(value);
            }
            _ => {}
        }
        self.log.borrow_mut().push(event);
    }
}

fn field(harness: &NativeHarness, key: &str) -> HWND {
    harness.expect_control(WindowId::PRIMARY, key)
}

/// Whether the arrows of the number are there to be used.
fn arrows_work(harness: &NativeHarness) -> bool {
    let arrows = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let number = runtime.renderer.registry.get(NodeId::from_key("number"));
        number.expect("the number is there").told_hwnd()
    });
    assert_ne!(arrows, field(harness, "number"), "a window of their own");
    // SAFETY: a live window of this thread.
    unsafe { IsWindowEnabled(arrows) != 0 }
}

/// Types `text` over all of what `key` shows, with the keyboard there.
fn type_over(harness: &mut NativeHarness, key: &str, text: &str) -> HWND {
    let hwnd = field(harness, key);
    focus_window(hwnd);
    // Nothing is shown on a window station, and what was typed counts there
    // only where the keyboard is known to be: that is seen after a message.
    harness.post(hwnd, WM_NULL, 0, 0);
    harness.send(hwnd, EM_SETSEL, 0, -1);
    type_on(harness, hwnd, text);
    hwnd
}

fn type_on(harness: &mut NativeHarness, hwnd: HWND, text: &str) {
    for unit in text.encode_utf16() {
        harness.post(hwnd, WM_CHAR, usize::from(unit), 0);
    }
}

fn press(harness: &mut NativeHarness, hwnd: HWND, key: u16) {
    harness.post(hwnd, WM_KEYDOWN, usize::from(key), 0);
}

/// Has the form render, as a click on its button does; where nothing is shown,
/// as on a window station, no click counts.
fn render(harness: &mut NativeHarness) {
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        let target = NodeId::from_key("go");
        runtime.dispatch(Event::Click { target }).expect("the form renders");
    });
}

fn changes(log: &RefCell<Vec<Event>>) -> Vec<Event> {
    let changed =
        |event: &Event| matches!(event, Event::TextChanged { .. } | Event::ValueChanged { .. });
    log.take().into_iter().filter(changed).collect()
}

/// A form whose fields a person wrote into, and which are read only after, for
/// undo to have something to undo; and what each field shows.
fn read_only_form(test: impl FnOnce(&mut NativeHarness, &RefCell<Vec<Event>>, &Cell<bool>)) {
    let form = Form::new(());
    let (read_only, log) = (form.read_only.clone(), form.log.clone());
    let mut application = Application::new(form, Window::new("form", Size::new(320, 420)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let harness = &mut harness;
    {
        for key in FIELDS {
            type_over(harness, key, "42");
            let heard = changes(&log);
            let whole = match heard.last() {
                Some(Event::TextChanged { value, .. }) => value == "42",
                Some(Event::ValueChanged { value, .. }) => *value == 42,
                _ => false,
            };
            assert!(whole, "{key}: {heard:?}");
        }
        read_only.set(true);
        render(harness);
        test(harness, &log, &read_only);
    }
}

/// Catches: a field that says it is read only and is not, for a person or for
/// another program; one that no keyboard gets to, or in which nothing can be
/// selected; and a number that offers its arrows, which then do nothing.
#[test]
fn native_nothing_changes_a_field_that_is_read_only() {
    read_only_form(|harness, log, read_only| {
        assert!(!arrows_work(harness), "arrows that change nothing");
        for key in FIELDS {
            let hwnd = field(harness, key);
            focus_window(hwnd);
            harness.pump();
            assert_eq!(focused_window(), hwnd, "{key} takes the keyboard");
            harness.send(hwnd, EM_SETSEL, 0, -1);
            assert_ne!(harness.send(hwnd, EM_GETSEL, 0, 0), 0, "{key}: a selection");
            type_on(harness, hwnd, "7");
            for pressed in [VK_BACK, VK_DELETE, VK_UP] {
                press(harness, hwnd, pressed);
            }
            harness.send(hwnd, WM_IME_CHAR, usize::from(b'8'), 0);
            harness.send(hwnd, WM_CLEAR, 0, 0);
            harness.send(hwnd, EM_UNDO, 0, 0);
            assert_eq!((changes(log), window_text(hwnd)), (vec![], "42".to_owned()), "{key}");
            // Another program's, which Windows lets in.
            let text: Vec<u16> = "9\0".encode_utf16().collect();
            harness.send(hwnd, EM_REPLACESEL, 1, text.as_ptr() as isize);
            // (Of this one a field of several lines tells nobody.)
            if key != "lines" {
                harness.send(hwnd, WM_SETTEXT, 0, text.as_ptr() as isize);
            }
            assert_eq!((changes(log), window_text(hwnd)), (vec![], "42".to_owned()), "{key}");
        }
        read_only.set(false);
        render(harness);
        assert!(arrows_work(harness), "arrows for a number that can be written again");
        for key in FIELDS {
            type_over(harness, key, "43");
            assert!(!changes(log).is_empty(), "{key} can be written again");
        }
    });
}

/// Cut and paste leave it as it is too, and copy works.
#[test]
#[ignore = "opens the clipboard, on a desktop its user's own: run it in a window station of its own; CI runs it with --ignored"]
fn the_clipboard_of_a_station_changes_no_field_that_is_read_only() {
    let _clipboard = crate::services::clipboard::test_lock();
    read_only_form(|harness, log, read_only| {
        read_only.set(false);
        render(harness);
        let line = type_over(harness, "line", "77");
        harness.send(line, EM_SETSEL, 0, -1);
        harness.send(line, WM_COPY, 0, 0);
        // Another text than any field has.
        type_over(harness, "line", "42");
        read_only.set(true);
        render(harness);
        changes(log);
        for key in FIELDS {
            let hwnd = field(harness, key);
            let before = window_text(hwnd);
            focus_window(hwnd);
            // (As in `type_over`.)
            harness.post(hwnd, WM_NULL, 0, 0);
            for message in [WM_PASTE, WM_CUT] {
                harness.send(hwnd, EM_SETSEL, 0, -1);
                harness.send(hwnd, message, 0, 0);
            }
            assert_eq!((changes(log), window_text(hwnd)), (vec![], before), "{key}");
        }
        // Copied from a field that is read only, into one that is not.
        let number = field(harness, "number");
        harness.send(number, EM_SETSEL, 0, -1);
        harness.send(number, WM_COPY, 0, 0);
        read_only.set(false);
        render(harness);
        type_over(harness, "line", "77");
        harness.send(line, EM_SETSEL, 0, -1);
        harness.send(line, WM_PASTE, 0, 0);
        assert_eq!(window_text(line), "42");
    });
}

/// Catches: half a number, which no component heard of, that stays in a field
/// once nobody can end it.
#[test]
fn native_half_a_number_goes_as_its_field_becomes_read_only() {
    read_only_form(|harness, log, read_only| {
        read_only.set(false);
        render(harness);
        let number = type_over(harness, "number", "5");
        assert_eq!((changes(log), window_text(number)), (vec![], "5".to_owned()));
        read_only.set(true);
        render(harness);
        assert_eq!((changes(log), window_text(number)), (vec![], "42".to_owned()));
    });
}

/// Every other control with a value; the component makes nothing of a change.
struct Others {
    read_only: Rc<Cell<bool>>,
    clicks: u32,
    log: Rc<RefCell<Vec<Event>>>,
}

impl Component for Others {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self { read_only: Rc::default(), clicks: 0, log: Rc::default() }
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        let options = || ["a", "b", "c"].map(str::to_owned).to_vec();
        let many = (0..100).map(|item| item.to_string()).collect();
        let date = CalendarDate::new(2026, 5, 7).expect("a date");
        let nodes = [
            Node::checkbox("check", "Check", false),
            Node::radio("one", "One", false),
            Node::toggle("toggle", "Toggle", false),
            Node::slider("slider", 5, 0, 10),
            Node::control("select", Control::Select { options: options(), selected: Some(0) }),
            Node::control("list", Control::ListBox { items: many, selected: Some(0) }),
            Node::date_picker("date", date),
        ];
        let mut nodes = nodes
            .map(|node| {
                let info = node.accessibility().clone().read_only(self.read_only.get());
                node.with_accessibility(info)
            })
            .to_vec();
        nodes.push(Node::button("go", format!("{} clicks", self.clicks)));
        Node::column("root", nodes)
    }

    fn update(&mut self, event: Event) {
        self.clicks += u32::from(matches!(event, Event::Click { .. }));
        self.log.borrow_mut().push(event);
    }
}

fn told(log: &RefCell<Vec<Event>>) -> usize {
    let changed = |event: &Event| {
        matches!(
            event,
            Event::Toggled { .. }
                | Event::ValueChanged { .. }
                | Event::SelectionChanged { .. }
                | Event::DateChanged { .. }
        )
    };
    log.take().iter().filter(|event| changed(event)).count()
}

/// What a control shows, from the control itself.
fn state(hwnd: HWND, key: &str) -> String {
    match key {
        "check" | "one" | "toggle" => native_controls::is_checked(hwnd).to_string(),
        "slider" => native_controls::slider_value(hwnd).to_string(),
        "select" => format!("{:?}", native_controls::selection(hwnd, false)),
        "list" => format!("{:?}", native_controls::selection(hwnd, true)),
        _ => format!("{:?}", native_controls::date(hwnd)),
    }
}

thread_local! {
    /// The windows Windows said have another value or choice.
    static SAID: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn said(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: windows::Win32::Foundation::HWND,
    part: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    super::message_loop::guarded(
        "test listener",
        hwnd.0,
        || (),
        || {
            // (Where the control's scroll bar stands is no value of the control's.)
            let own = matches!(event, EVENT_OBJECT_VALUECHANGE | EVENT_OBJECT_SELECTION);
            if own && part == OBJID_CLIENT {
                SAID.with_borrow_mut(|said| said.push(hwnd.0 as usize));
            }
        },
    );
}

/// What a screen reader hears of this thread's controls, until dropped.
struct Listening(HWINEVENTHOOK);

impl Listening {
    fn new() -> Self {
        let (first, last) = (EVENT_OBJECT_SELECTION, EVENT_OBJECT_VALUECHANGE);
        // SAFETY: no arguments.
        let (process, thread) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
        // SAFETY: `said` has the signature asked for and is called on this
        // thread, as it takes its messages.
        let hook = unsafe {
            SetWinEventHook(first, last, None, Some(said), process, thread, WINEVENT_OUTOFCONTEXT)
        };
        assert!(!hook.is_invalid(), "{}", std::io::Error::last_os_error());
        Self(hook)
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        // SAFETY: the hook is this thread's and is ended once.
        let _ended = unsafe { UnhookWinEvent(self.0) };
    }
}

/// Catches: a control that is read only changed by a person's key, or left
/// showing what they made of it; and one that says the other value before it
/// shows its own again.
#[test]
fn native_nothing_changes_a_control_that_is_read_only() {
    let form = Others::new(());
    let (read_only, log) = (form.read_only.clone(), form.log.clone());
    let mut application = Application::new(form, Window::new("form", Size::new(320, 560)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let harness = &mut harness;
    let keys = [
        ("check", VK_SPACE),
        ("one", VK_SPACE),
        ("toggle", VK_SPACE),
        ("slider", VK_RIGHT),
        ("select", VK_DOWN),
        ("list", VK_DOWN),
        ("date", VK_UP),
    ];
    let _listening = Listening::new();
    for now in [true, false] {
        read_only.set(now);
        harness.click(WindowId::PRIMARY, "go");
        for (key, pressed) in keys {
            let hwnd = field(harness, key);
            focus_window(hwnd);
            harness.pump();
            assert_eq!(focused_window(), hwnd, "{key} takes the keyboard");
            let before = state(hwnd, key);
            told(&log);
            harness.pump();
            SAID.take();
            press(harness, hwnd, pressed);
            harness.post(hwnd, WM_KEYUP, usize::from(pressed), 0);
            harness.pump();
            assert_eq!(told(&log) > 0, !now, "{key}, read only: {now}");
            assert_eq!(state(hwnd, key), before, "{key}, read only: {now}");
            let said = SAID.take().contains(&(hwnd as usize));
            // (A date says nothing.)
            if ["slider", "select", "list"].contains(&key) {
                assert_eq!(said, !now, "{key} says so, read only: {now}");
            }
        }
    }
}

thread_local! {
    /// How many characters got to the control [`reaches`] watches.
    static TYPED: Cell<u32> = const { Cell::new(0) };
}

unsafe extern "system" fn counts_typed(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    super::message_loop::guarded(
        "test subclass",
        hwnd,
        // SAFETY: passes on what this procedure was called with.
        || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) },
        || {
            TYPED.set(TYPED.get() + u32::from(message == WM_CHAR));
            // SAFETY: as above.
            unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
        },
    )
}

/// Whether any of `typed` gets to the control `key`. What Windows makes of one
/// that does is written back at once, so that only a screen reader, or who looks
/// closely, meets it.
fn reaches(harness: &mut NativeHarness, key: &str, typed: &str) -> bool {
    let hwnd = field(harness, key);
    focus_window(hwnd);
    harness.pump();
    TYPED.set(0);
    // SAFETY: a live window of this thread, and a procedure of the signature
    // asked for, which is taken out below.
    assert_ne!(unsafe { SetWindowSubclass(hwnd, Some(counts_typed), 1, 0) }, 0);
    type_on(harness, hwnd, typed);
    harness.pump();
    // SAFETY: as above.
    assert_ne!(unsafe { RemoveWindowSubclass(hwnd, Some(counts_typed), 1) }, 0);
    TYPED.get() > 0
}

/// Catches: a list that is read only and cannot be looked through to its end,
/// or keeps what was chosen in it; and a letter or a digit that chooses, if only
/// until the choice is taken back.
#[test]
fn native_a_list_that_is_read_only_is_looked_through() {
    let form = Others::new(());
    form.read_only.set(true);
    let (read_only, log) = (form.read_only.clone(), form.log.clone());
    let mut application = Application::new(form, Window::new("form", Size::new(320, 560)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let harness = &mut harness;
    let typed = [("select", "b"), ("list", "2"), ("date", "09")];
    for (key, typed) in typed {
        let hwnd = field(harness, key);
        let before = state(hwnd, key);
        assert!(!reaches(harness, key, typed), "{key} gets {typed}");
        assert_eq!((told(&log), state(hwnd, key)), (0, before), "{key}");
    }

    let select = field(harness, "select");
    let chosen = |hwnd| native_controls::selection(hwnd, false);
    harness.send(select, CB_SHOWDROPDOWN, 1, 0);
    for expected in [1, 2] {
        press(harness, select, VK_DOWN);
        harness.pump();
        assert_eq!((told(&log), chosen(select)), (0, Some(expected)), "while it is open");
    }
    harness.send(select, CB_SHOWDROPDOWN, 0, 0);
    harness.pump();
    assert_eq!((told(&log), chosen(select)), (0, Some(0)), "once it is closed");

    let list = field(harness, "list");
    let top = |harness: &mut NativeHarness| harness.send(list, LB_GETTOPINDEX, 0, 0);
    let steps = [(VK_DOWN, 1), (VK_DOWN, 2), (VK_UP, 1), (VK_HOME, 0)];
    for (pressed, expected) in steps {
        press(harness, list, pressed);
        harness.pump();
        assert_eq!(top(harness), expected, "the first entry in sight");
    }
    press(harness, list, VK_END);
    harness.pump();
    assert!(top(harness) > 50, "{}", top(harness));
    harness.post(list, WM_LBUTTONDOWN, 0, 0x0005_0005);
    harness.post(list, WM_LBUTTONUP, 0, 0x0005_0005);
    harness.pump();
    assert!(top(harness) > 50, "a click leaves it where it is");
    assert_eq!((told(&log), state(list, "list")), (0, "Some(0)".to_owned()));

    read_only.set(false);
    render(harness);
    for (key, typed) in typed {
        assert!(reaches(harness, key, typed), "{key} can be changed again");
    }
}

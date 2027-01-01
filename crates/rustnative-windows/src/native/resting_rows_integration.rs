//! What waits for a row of a virtual list when the row leaves: it reaches that
//! row or nobody, never the row that gets its window (`rendering::pool`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::task::Poll;
use std::time::{Duration, Instant};

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, ColumnStyle, Component, ComponentContext,
    Control, Event, InputInterest, ItemExtent, LayoutStyle, Node, NodeId, PointerPhase, Size,
    SizeMode, TaskScope, VirtualListStyle, VirtualRange, Window, WindowId,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{TreeScope_Descendants, UIA_NamePropertyId};
use windows_sys::Win32::Foundation::{HWND, LPARAM, WAIT_TIMEOUT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, SetFocus, VK_SPACE,
};
use windows_sys::Win32::UI::Input::Pointer::POINTER_INFO;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, BM_GETSTATE, GW_CHILD, GW_HWNDNEXT, GetParent, IsChild, IsWindowVisible, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT, SendMessageW,
    WM_APP, WM_COMMAND, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL,
};

use super::context::answering;
use super::guarantees_integration::{host_resources, is_alone, passes_alone};
use super::harness::NativeHarness;
use super::input::ime::WM_IME_STARTCOMPOSITION;
use super::input::pointer::{pointer_capture_changed, touch_or_pen};
use super::input_integration::client_point;
use super::queued_press_integration::{Meanwhile, post};
use super::rendering::pool::something_waits;
use super::uia_integration::{element, with_client};
use super::util::{focused_window, related_window, window_rect};

/// What is done about a press on a control of a row.
#[derive(Default, Clone, Copy, PartialEq)]
enum Answer {
    #[default]
    Nothing,
    /// The row goes.
    Deletes,
    /// The next page is shown.
    Turns,
}

/// What a row is made of.
#[derive(Default, Clone, Copy, PartialEq)]
enum Made {
    #[default]
    OfControls,
    /// The same, and hears of presses itself.
    Hearing,
    /// The same, from the second page on.
    HearingLater,
    /// One control, which is two windows side by side.
    OfTwoWindows,
}

/// One message: what it is, and its two parameters.
type Told = (u32, WPARAM, LPARAM);

/// A list whose rows have a button, a check box and a label that hears of
/// presses each, and which of them were pressed.
#[derive(Default)]
pub(super) struct Rows {
    range: VirtualRange,
    /// The number of the first row; another page has other rows.
    first: usize,
    answer: Answer,
    made: Made,
    gone: Vec<usize>,
    /// Whether the rows of every third page are hidden.
    hides: bool,
    /// Whether the list is gone.
    closed: bool,
    /// Whether the application has something new to show all the time while the
    /// list is there: as soon as it does, the message for the next is posted.
    runs: bool,
    ticks: u32,
    scope: Option<TaskScope>,
    /// How many pages were turned.
    turned: Rc<Cell<usize>>,
    pressed: Rc<RefCell<Vec<String>>>,
    /// What was heard of a press after it went down, and where.
    after: Rc<RefCell<Vec<String>>>,
    /// Happens while the next press is answered.
    meanwhile: Meanwhile,
}

const LIST: usize = 1000;

impl Component for Rows {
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
        let high =
            |height| LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(height));
        let mut children =
            vec![Node::button("next", "Next page"), Node::button("close", "Close or open")];
        if !self.closed {
            let all = (self.first..).filter(|number| !self.gone.contains(number));
            let shown = all.enumerate().take(self.range.last_exclusive).skip(self.range.first);
            let rows = shown.map(|(index, number)| {
                let name = format!("row-{number}");
                if self.made == Made::OfTwoWindows {
                    let count = Control::Spinner { value: 1, min: 0, max: 9 };
                    let hidden = self.hides && self.first / 100 % 3 == 2;
                    return Node::control(name, count).hidden(hidden).with_item_index(index);
                }
                let label = format!("Mark {number}");
                let mark = Control::Checkbox { label, checked: false };
                let row = [
                    Node::button(format!("delete-{number}"), format!("Delete {number}")),
                    Node::control(format!("mark-{number}"), mark),
                    Node::label(format!("note-{number}"), format!("Note {number}"))
                        .with_input(InputInterest::new().pointer()),
                ];
                let input = InputInterest::new();
                let hears =
                    self.made == Made::Hearing || self.made == Made::HearingLater && number >= 100;
                Node::column_with_layout(name, row, high(60), ColumnStyle::new())
                    .with_input(if hears { input.pointer() } else { input })
                    .with_item_index(index)
            });
            let style = VirtualListStyle::new(LIST, ItemExtent::Fixed(60)).overscan(1);
            children.push(Node::virtual_list_with_layout("list", style, high(240), rows));
        }
        if self.runs {
            children.push(Node::label("clock", format!("{} ticks", self.ticks)));
            let percent = u8::try_from(self.ticks % 100).ok();
            children.push(Node::control("bar", Control::Progress { percent }));
        }
        let writes = AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true);
        let editor = Node::column_with_layout("editor", [], high(10), ColumnStyle::new());
        children.push(editor.with_accessibility(writes));
        Node::column("root", children)
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.scope.get_or_insert_with(|| context.task_scope());
        self.view()
    }
    fn message(&mut self, (): ()) {
        self.ticks += 1;
        if !self.closed {
            self.tick();
        }
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { target } if target == NodeId::from_key("next") => self.turn(),
            Event::Composition { .. } => self.turn(),
            Event::Click { target } if target == NodeId::from_key("close") => {
                self.closed = !self.closed;
                if self.runs && !self.closed {
                    self.tick();
                }
            }
            Event::Click { target }
            | Event::Toggled { target, .. }
            | Event::PointerDown { target, .. } => self.press(target),
            Event::PointerMove { target, .. } => self.note("move", target),
            Event::PointerUp { target, .. } => self.note("up", target),
            Event::PointerCancel { target, .. } => self.note("cancel", target),
            _ => return,
        }
        let meanwhile = self.meanwhile.borrow_mut().take();
        if let Some(meanwhile) = meanwhile {
            meanwhile();
        }
    }
}

impl Rows {
    fn press(&mut self, target: NodeId) {
        let key = target.local_key().expect("a control of a row");
        if self.answer == Answer::Deletes {
            let (_, number) = key.split_once('-').expect("a control of a row");
            self.gone.push(number.parse().expect("a row's number"));
        }
        if self.answer == Answer::Turns {
            self.turn();
        }
        self.pressed.borrow_mut().push(key);
    }

    fn note(&self, what: &str, target: NodeId) {
        let key = target.local_key().expect("a control of a row");
        self.after.borrow_mut().push(format!("{what} {key}"));
    }

    fn turn(&mut self) {
        self.first += 100;
        self.turned.set(self.turned.get() + 1);
    }

    fn tick(&self) {
        let mut waited = false;
        let next = std::future::poll_fn(move |context| {
            if std::mem::replace(&mut waited, true) {
                return Poll::Ready(());
            }
            context.waker().wake_by_ref();
            Poll::Pending
        });
        self.scope.as_ref().expect("it was rendered").spawn(next);
    }
}

/// Runs `test` with the window of `rows`.
fn with_rows(rows: Rows, test: impl FnOnce(&mut NativeHarness)) {
    let mut application = Application::new(rows, Window::new("rows", Size::new(320, 340)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    test(&mut harness);
}

fn control(harness: &NativeHarness, key: &str) -> HWND {
    harness.expect_control(WindowId::PRIMARY, key)
}

/// What the button `key` tells its parent of a press: to whom, and what.
pub(super) fn told(harness: &NativeHarness, key: &str) -> (HWND, [Told; 1]) {
    let button = control(harness, key);
    // SAFETY: a live window of this thread. `BN_CLICKED` is 0.
    (unsafe { GetParent(button) }, [(WM_COMMAND, 0, button as LPARAM)])
}

/// Has the next page shown in its turn.
fn post_next(harness: &NativeHarness) {
    let (parent, message) = told(harness, "next");
    post(parent, &message);
}

/// Of no one's: something that waits.
const ANY: u32 = WM_APP + 0x3FF;

/// Shows the next page while something waits, and before that is looked at.
fn next_at_once(harness: &NativeHarness) {
    post(harness.hwnd(WindowId::PRIMARY), &[(ANY, 0, 0)]);
    send_next(harness);
}

/// Shows the next page, and has no message looked at.
fn send_next(harness: &NativeHarness) {
    send_press(harness, "next");
}

/// Presses the button `key`, and has no message looked at.
pub(super) fn send_press(harness: &NativeHarness, key: &str) {
    let (parent, [(message, wparam, lparam)]) = told(harness, key);
    // SAFETY: a live window of this thread, and a message without a pointer.
    unsafe { SendMessageW(parent, message, wparam, lparam) };
}

/// Every window inside the application's.
pub(super) fn windows(harness: &NativeHarness) -> HashSet<isize> {
    let mut all = HashSet::new();
    let mut inside = vec![harness.hwnd(WindowId::PRIMARY)];
    while let Some(window) = inside.pop() {
        let mut child = related_window(window, GW_CHILD);
        while !child.is_null() {
            all.insert(child as isize);
            inside.push(child);
            child = related_window(child, GW_HWNDNEXT);
        }
    }
    all
}

/// The windows of the rows shown, which are numbered from `first` on.
fn rows(harness: &NativeHarness, first: usize) -> Vec<HWND> {
    let row = |number| harness.control(WindowId::PRIMARY, &format!("row-{number}"));
    (first..).map_while(row).collect()
}

/// Whether `hwnd` is `row` or inside it.
fn is_in(row: HWND, hwnd: HWND) -> bool {
    // SAFETY: any handle values.
    row == hwnd || unsafe { IsChild(row, hwnd) != 0 }
}

pub(super) fn is_seen(hwnd: HWND) -> bool {
    // SAFETY: any handle value.
    unsafe { IsWindowVisible(hwnd) != 0 }
}

/// What was pressed by what `press` did to the control `key` of row 2.
fn pressed(
    key: &str,
    answer: Answer,
    press: impl FnOnce(&mut NativeHarness, HWND, &Meanwhile),
) -> Vec<String> {
    let rows = Rows { answer, ..Rows::default() };
    let (pressed, meanwhile) = (rows.pressed.clone(), rows.meanwhile.clone());
    with_rows(rows, |harness| {
        // Once there and back, so that a spare set of windows is there.
        next_at_once(harness);
        harness.pump();
        let key = key.replace('2', "102");
        press(harness, control(harness, &key), &meanwhile);
        harness.pump();
    });
    pressed.take()
}

const DOWN: u32 = WM_LBUTTONDOWN;
const UP: u32 = WM_LBUTTONUP;

// Found by hand: a press on one row's Delete that waited while the page was
// turned deleted the row that had got its window.
#[test]
fn native_presses_waiting_for_a_row_that_went_reach_no_other() {
    let at = client_point(4, 4);
    let space = usize::from(VK_SPACE);
    let mouse = [(DOWN, 1, at), (UP, 0, at)];
    let keys = [(WM_KEYDOWN, space, 0), (WM_KEYUP, space, 0)];
    let click = [(BM_CLICK, 0, 0)];
    let ways: [(&str, &[Told]); 3] =
        [("the mouse", &mouse), ("the space bar", &keys), ("its own click", &click)];
    for key in ["delete-2", "mark-2", "note-2"] {
        let button = key != "note-2";
        for (way, messages) in ways.into_iter().take(if button { 3 } else { 1 }) {
            let waiting = pressed(key, Answer::Nothing, |harness, control, _| {
                post_next(harness);
                post(control, messages);
            });
            assert_eq!(waiting, [""; 0], "{key}: {way}, waiting as the page is turned");
            let three =
                pressed(key, Answer::Deletes, |_, control, _| post(control, &messages.repeat(3)));
            let row = key.replace('2', "102");
            assert_eq!(three, [row], "{key}: {way} three times, the first of which deletes it");
        }
        if !button {
            continue;
        }
        let told_parent = pressed(key, Answer::Nothing, |harness, control, _| {
            post_next(harness);
            // SAFETY: a live window of this thread.
            post(unsafe { GetParent(control) }, &[(WM_COMMAND, 0, control as LPARAM)]);
        });
        assert_eq!(told_parent, [""; 0], "{key}: what it tells its parent, waiting");
        for message in [WM_COMMAND, BM_CLICK] {
            let sent = pressed(key, Answer::Nothing, |harness, control, meanwhile| {
                // SAFETY: a live window of this thread.
                let parent = unsafe { GetParent(control) };
                *meanwhile.borrow_mut() = Some(Box::new(move || {
                    let click = message == BM_CLICK;
                    let (to, told) = if click { (control, 0) } else { (parent, control as LPARAM) };
                    // SAFETY: a live window of this thread, and a message
                    // without a pointer.
                    unsafe { SendMessageW(to, message, 0, told) };
                }));
                post_next(harness);
            });
            assert_eq!(sent, [""; 0], "{key}: {message:#x} sent while the page is turned");
        }
    }
}

// The same, where the press began before the row left.
#[test]
fn native_presses_held_while_the_row_goes_reach_no_other() {
    let at = client_point(4, 4);
    let space = usize::from(VK_SPACE);
    let held = [
        ("the mouse", (DOWN, 1, at), (UP, 0, at)),
        ("the space bar", (WM_KEYDOWN, space, 0), (WM_KEYUP, space, 0)),
    ];
    for key in ["delete-2", "mark-2"] {
        for (way, down, up) in held {
            for keyboard in [true, false] {
                let case = format!("{key}: {way}, and it keeps the keyboard: {keyboard}");
                let mut before = 0;
                let all = pressed(key, Answer::Nothing, |harness, control, _| {
                    harness.post(control, down.0, down.1, down.2);
                    if !keyboard {
                        // Windows takes a space bar for released then.
                        // SAFETY: a live window of this thread.
                        unsafe { SetFocus(harness.hwnd(WindowId::PRIMARY)) };
                        harness.pump();
                        before = usize::from(down.0 == WM_KEYDOWN);
                    }
                    post_next(harness);
                    harness.pump();
                    // SAFETY: takes no arguments.
                    assert!(unsafe { GetCapture() }.is_null(), "{case}: no row has the mouse");
                    // SAFETY: no pointer; a window that is gone gets nothing.
                    unsafe { PostMessageW(control, up.0, up.1, up.2) };
                });
                assert_eq!(all, vec![key.replace('2', "102"); before], "{case}");
            }
        }
    }
}

// The rule: at most one spare set, and no row whose message is not back.
#[test]
fn a_row_is_taken_only_when_what_waited_for_it_is_gone() {
    with_rows(Rows::default(), |harness| {
        let (first, one_set) = (rows(harness, 0), windows(harness));
        assert!(first.len() >= 4, "{} rows", first.len());
        // Two windows of each row's container, and its three controls'.
        let spare = first.len() * 5;

        next_at_once(harness);
        let second = rows(harness, 100);
        assert_eq!(second.len(), first.len());
        assert!(second.iter().all(|row| !first.contains(row)), "what waited has had no turn");
        assert!(first.iter().all(|row| NativeHarness::window_exists(*row) && !is_seen(*row)));
        assert!(second.iter().all(|row| is_seen(*row)));
        assert_eq!(windows(harness).len(), one_set.len() + spare, "one spare set");

        next_at_once(harness);
        let third = rows(harness, 200);
        assert!(third.iter().all(|row| !first.contains(row) && !second.contains(row)));
        assert!(first.iter().all(|row| !NativeHarness::window_exists(*row)), "the oldest go");
        let two_sets = windows(harness);
        assert_eq!(two_sets.len(), one_set.len() + spare, "still one");

        for page in 3..40 {
            harness.pump();
            next_at_once(harness);
            let now = rows(harness, page * 100);
            assert_eq!(now.len(), first.len());
            assert!(now.iter().all(|row| is_seen(*row)));
            assert_eq!(windows(harness), two_sets, "page {page}: no window more, nor another");
        }
    });
}

// Each change waits for its own message: that of the one before is not its.
#[test]
fn a_second_change_waits_for_its_own_message() {
    let rows = Rows::default();
    let pressed = rows.pressed.clone();
    with_rows(rows, |harness| {
        next_at_once(harness);
        // The message of that change waits. Behind it another page, and then a
        // press on a row that leaves before any of them has its turn.
        post_next(harness);
        post(control(harness, "delete-102"), &[(BM_CLICK, 0, 0)]);
        let (parent, message) = told(harness, "delete-103");
        post(parent, &message);
        next_at_once(harness);
        harness.pump();
        assert_ne!(self::rows(harness, 300).len(), 0);
    });
    assert_eq!(pressed.take(), [""; 0]);
}

// A click that is sent gives the window it is for the keyboard, whoever that
// is now.
#[test]
fn a_row_that_rests_keeps_neither_the_keyboard_nor_the_mouse() {
    with_rows(Rows::default(), |harness| {
        let button = control(harness, "delete-2");
        next_at_once(harness);
        // SAFETY: live windows of this thread, and no pointer.
        unsafe {
            SendMessageW(button, BM_CLICK, 0, 0);
            SendMessageW(button, DOWN, 1, client_point(4, 4));
        }
        harness.pump();
        assert_eq!(focused_window(), harness.hwnd(WindowId::PRIMARY));
        // SAFETY: takes no arguments.
        assert!(unsafe { GetCapture() }.is_null());
    });
}

// The same of a press that waits: the person types on where they were, all the
// while. And a control can have the mouse without the keyboard.
#[test]
fn a_press_on_a_row_that_rests_takes_the_keyboard_from_nobody() {
    with_rows(Rows::default(), |harness| {
        let [editor, button, mark] =
            ["editor", "delete-2", "mark-2"].map(|key| control(harness, key));
        // SAFETY: a live window of this thread.
        unsafe { SetFocus(editor) };
        harness.pump();
        post(button, &[(DOWN, 1, client_point(4, 4)), (UP, 0, client_point(4, 4))]);
        // SAFETY: as above.
        unsafe { SetCapture(mark) };
        send_next(harness);
        // SAFETY: takes no arguments.
        assert!(unsafe { GetCapture() }.is_null(), "its row rests");
        harness.pump_seeing(|_, _| assert_eq!(focused_window(), editor));
    });
}

/// A touch or pen contact numbered 7, at `hwnd`.
fn contact(harness: &mut NativeHarness, hwnd: HWND, kind: i32, phase: PointerPhase, flags: u32) {
    contact_of(7, harness, hwnd, kind, phase, flags);
}

/// The same, numbered `id`.
fn contact_of(
    id: u32,
    harness: &mut NativeHarness,
    hwnd: HWND,
    kind: i32,
    phase: PointerPhase,
    flags: u32,
) {
    let info = POINTER_INFO { pointerType: kind, pointerFlags: flags, ..POINTER_INFO::default() };
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        touch_or_pen(runtime, hwnd, id, phase, &info, None);
    });
}

/// Scrolls the list down by a notch, and leaves `behind` waiting meanwhile.
fn notch(harness: &mut NativeHarness, behind: &[Told]) {
    let corner = window_rect(control(harness, "list")).expect("a live window");
    let at = client_point(corner.left + 5, corner.top + 5);
    // A notch down, in the high word.
    let down = usize::from((-120_i16).cast_unsigned()) << 16;
    post(harness.hwnd(WindowId::PRIMARY), &[&[(WM_MOUSEWHEEL, down, at)], behind].concat());
    harness.pump();
}

const TOUCH: i32 = 2;
const PEN: i32 = 3;
/// `POINTER_FLAG_INCONTACT` and `POINTER_FLAG_CANCELED`.
const IN_CONTACT: u32 = 0x4;
const CANCELED: u32 = 0x8000;

// Found in review: Windows gives a contact to the window it began in, also when
// that is another row's by the time the finger is lifted.
#[test]
fn a_finger_that_is_down_as_its_row_goes_is_heard_by_no_other() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum End {
        Lifted,
        Canceled,
        Lost,
    }
    // A note hears of it. What the row on the next page hears of is heard by
    // nobody on this one.
    for (made, key) in [(Made::OfControls, "note"), (Made::HearingLater, "row")] {
        for kind in [TOUCH, PEN] {
            for rests in [false, true] {
                for end in [End::Lifted, End::Canceled, End::Lost] {
                    let case = format!("{key}, {kind}, after a rest: {rests}, {end:?}");
                    let list = Rows { made, ..Rows::default() };
                    let (pressed, after) = (list.pressed.clone(), list.after.clone());
                    with_rows(list, |harness| {
                        let hwnd = control(harness, &format!("{key}-2"));
                        contact(harness, hwnd, kind, PointerPhase::Down, IN_CONTACT);
                        contact(harness, hwnd, kind, PointerPhase::Move, IN_CONTACT);
                        let heard = [format!("{key}-2"), format!("move {key}-2")];
                        let heard = if key == "note" { heard.to_vec() } else { Vec::new() };
                        assert_eq!([pressed.take(), after.take()].concat(), heard, "{case}");
                        if rests {
                            // The page after the next has the windows back.
                            for _ in 0..2 {
                                next_at_once(harness);
                                harness.pump();
                            }
                        } else {
                            harness.click(WindowId::PRIMARY, "next");
                        }
                        let first = if rests { 200 } else { 100 };
                        let now = (first..first + rows(harness, first).len())
                            .map(|row| format!("{key}-{row}"))
                            .find(|now| control(harness, now) == hwnd)
                            .unwrap_or_else(|| panic!("{case}: it is another row's window"));
                        contact(harness, hwnd, kind, PointerPhase::Move, IN_CONTACT);
                        match end {
                            End::Lifted => contact(harness, hwnd, kind, PointerPhase::Up, 0),
                            End::Canceled => {
                                contact(harness, hwnd, kind, PointerPhase::Up, CANCELED);
                            }
                            // Windows lets nobody post this one.
                            End::Lost => harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                                let message = MSG { hwnd, wParam: 7, ..MSG::default() };
                                pointer_capture_changed(runtime, &message);
                            }),
                        }
                        assert_eq!(after.take(), [""; 0], "{case}");
                        // A pen that is only near is the row's it is over.
                        if kind == PEN {
                            contact(harness, hwnd, kind, PointerPhase::Move, 0);
                            assert_eq!(after.take(), [format!("move {now}")], "{case}");
                        }
                        // The next one is this row's own, with the same number.
                        contact(harness, hwnd, kind, PointerPhase::Down, IN_CONTACT);
                        contact(harness, hwnd, kind, PointerPhase::Up, 0);
                        assert_eq!(pressed.take(), std::slice::from_ref(&now), "{case}");
                        assert_eq!(after.take(), [format!("up {now}")], "{case}");
                    });
                }
            }
        }
    }
}

// Its place changes, and what comes of it may be at another window, as where a
// row stays and its window does not.
#[test]
fn a_finger_on_a_row_that_stays_is_heard_by_it_to_the_end() {
    let list = Rows::default();
    let after = list.after.clone();
    with_rows(list, |harness| {
        let [note, other] = ["note-2", "note-3"].map(|key| control(harness, key));
        for at in [note, other] {
            let before = window_rect(note);
            contact(harness, note, TOUCH, PointerPhase::Down, IN_CONTACT);
            notch(harness, &[]);
            assert_eq!(control(harness, "note-2"), note, "the row stays");
            assert_ne!(window_rect(note).map(|rect| rect.top), before.map(|rect| rect.top));
            contact(harness, at, TOUCH, PointerPhase::Move, IN_CONTACT);
            contact(harness, at, TOUCH, PointerPhase::Up, 0);
            assert_eq!(after.take(), ["move note-2", "up note-2"]);
        }
    });
}

#[test]
fn a_second_finger_on_the_new_row_is_heard_as_its_own() {
    let list = Rows::default();
    let (pressed, after) = (list.pressed.clone(), list.after.clone());
    with_rows(list, |harness| {
        let note = control(harness, "note-2");
        contact(harness, note, TOUCH, PointerPhase::Down, IN_CONTACT);
        harness.click(WindowId::PRIMARY, "next");
        assert_eq!(control(harness, "note-102"), note, "another row's window");
        contact_of(8, harness, note, TOUCH, PointerPhase::Down, IN_CONTACT);
        contact(harness, note, TOUCH, PointerPhase::Move, IN_CONTACT);
        contact_of(8, harness, note, TOUCH, PointerPhase::Move, IN_CONTACT);
        contact(harness, note, TOUCH, PointerPhase::Up, 0);
        contact_of(8, harness, note, TOUCH, PointerPhase::Up, 0);
    });
    assert_eq!(pressed.take(), ["note-2", "note-102"]);
    assert_eq!(after.take(), ["move note-102", "up note-102"]);
}

// A finger is down all the time while it scrolls, and says so behind every step.
#[test]
fn a_finger_that_scrolls_a_list_keeps_no_windows() {
    let most = [false, true].map(|finger| {
        let list = Rows::default();
        let after = list.after.clone();
        let mut most = 0;
        with_rows(list, |harness| {
            let note = control(harness, "note-2");
            if finger {
                contact(harness, note, TOUCH, PointerPhase::Down, IN_CONTACT);
            }
            for _ in 0..120 {
                if finger {
                    contact(harness, note, TOUCH, PointerPhase::Move, IN_CONTACT);
                }
                notch(harness, &[(ANY, 0, 0)]);
                most = most.max(windows(harness).len());
            }
            assert!(harness.control(WindowId::PRIMARY, "note-2").is_none(), "far down");
            if finger {
                contact(harness, note, TOUCH, PointerPhase::Up, 0);
            }
        });
        assert!(after.take().iter().all(|heard| heard == "move note-2"), "of its own row");
        most
    });
    assert_eq!(most[0], most[1]);
}

// Without that message nothing would ever be taken back, or too early.
#[test]
fn rows_that_cannot_rest_are_destroyed() {
    with_rows(Rows::default(), |harness| {
        let (before, first) = (windows(harness).len(), rows(harness, 0));
        let window = harness.hwnd(WindowId::PRIMARY);
        // Windows keeps ten thousand for a thread.
        // SAFETY: a live window, and no pointer.
        let full = (0..100_000).any(|_| unsafe { PostMessageW(window, ANY, 0, 0) } == 0);
        assert!(full, "the queue takes no more");
        let (parent, [(message, wparam, lparam)]) = told(harness, "next");
        // SAFETY: as in `send_next`.
        unsafe { SendMessageW(parent, message, wparam, lparam) };
        let failed = super::win32::failures();
        assert!(failed.iter().any(|call| call.contains("PostMessageW(rested)")), "{failed:?}");
        assert!(first.iter().all(|row| !NativeHarness::window_exists(*row)));
        assert_eq!(windows(harness).len(), before, "no spare set");
        let mut message = MSG::default();
        // More than the harness looks at in one go.
        // SAFETY: a message for the call to write into.
        while unsafe { PeekMessageW(&raw mut message, window, ANY, ANY, PM_REMOVE) } != 0 {}
        harness.pump();
        next_at_once(harness);
        assert_eq!(rows(harness, 200).len(), first.len());
    });
}

// Where nothing waits nothing can reach the wrong row, and the first change of
// page costs what any does.
#[test]
fn a_row_is_taken_at_once_where_nothing_waits() {
    with_rows(Rows::default(), |harness| {
        let (first, before) = (rows(harness, 0), windows(harness));
        for page in 1..10 {
            harness.click(WindowId::PRIMARY, "next");
            assert_eq!(rows(harness, page * 100), first, "page {page}: each where it was");
            assert_eq!(windows(harness), before, "page {page}");
        }
    });
}

// What a control does after its answer is for its own row still, though no
// message waits.
#[test]
fn a_press_that_turns_the_page_itself_does_nothing_to_a_new_row() {
    let at = client_point(4, 4);
    let space = usize::from(VK_SPACE);
    let ways: [(&str, &[Told]); 3] = [
        ("the mouse", &[(DOWN, 1, at), (UP, 0, at)]),
        ("the space bar", &[(WM_KEYDOWN, space, 0), (WM_KEYUP, space, 0)]),
        ("its own click", &[(BM_CLICK, 0, 0)]),
    ];
    for (hears, key) in [(false, "delete-2"), (false, "mark-2"), (true, "delete-2")] {
        for (way, messages) in ways.into_iter().take(if hears { 1 } else { 3 }) {
            let case = format!("{key}: {way}, its row hears of it: {hears}");
            let made = if hears { Made::Hearing } else { Made::OfControls };
            let list = Rows { answer: Answer::Turns, made, ..Rows::default() };
            let pressed = list.pressed.clone();
            with_rows(list, |harness| {
                let first = rows(harness, 0);
                let button = control(harness, key);
                // The row hears of a press before the button does.
                for &(message, wparam, lparam) in messages {
                    harness.post(button, message, wparam, lparam);
                }
                let second = rows(harness, 100);
                assert_eq!(second.len(), first.len(), "{case}: one page further");
                assert!(!second.contains(&first[2]), "{case}: the row that was pressed rests");
                assert!(!is_seen(first[2]), "{case}");
                // SAFETY: takes no arguments.
                assert!(unsafe { GetCapture() }.is_null(), "{case}: no row has the mouse");
                let focused = focused_window();
                assert!(!second.iter().any(|row| is_in(*row, focused)), "{case}: nor the keyboard");
                let mark = |number| control(harness, &format!("mark-{number}"));
                for number in 100..100 + second.len() {
                    // SAFETY: a live window of this thread, and no pointer.
                    let state = unsafe { SendMessageW(mark(number), BM_GETSTATE, 0, 0) };
                    assert_eq!(state, 0, "{case}: {number} is neither set, pressed nor focused");
                }
            });
            assert_eq!(pressed.take(), [if hears { "row-2" } else { key }], "{case}");
        }
    }
}

// Each of them alone, and everything else quiet.
#[test]
fn rows_rest_where_something_could_still_be_for_them() {
    /// What shows the next page.
    type Way = fn(&mut NativeHarness, &Meanwhile);
    let ways: [(&str, Way); 7] = [
        ("a message waits", |harness, _| next_at_once(harness)),
        ("another thread has sent one", |harness, _| {
            let window = harness.hwnd(WindowId::PRIMARY) as usize;
            let sender = std::thread::spawn(move || {
                // SAFETY: a window that outlives this thread, and no pointer.
                unsafe { SendMessageW(window as HWND, ANY, 0, 0) };
            });
            let until = Instant::now() + Duration::from_secs(20);
            while !something_waits() {
                assert!(Instant::now() < until, "the message of the other thread");
                std::thread::sleep(Duration::from_millis(1));
            }
            send_next(harness);
            assert!(!sender.is_finished(), "nothing of this takes it");
            while !sender.is_finished() {
                harness.pump();
            }
        }),
        ("inside another answer", |harness, _| answering(|| send_next(harness))),
        ("what an input method says, inside another answer", |harness, _| {
            let editor = control(harness, "editor");
            // SAFETY: a live window of this thread.
            unsafe { SetFocus(editor) };
            harness.pump();
            assert!(!something_waits());
            answering(|| harness.send(editor, WM_IME_STARTCOMPOSITION, 0, 0));
        }),
        ("in work that an answer postponed", |harness, meanwhile| {
            let (parent, [(message, wparam, lparam)]) = told(harness, "next");
            let parent = parent as usize;
            *meanwhile.borrow_mut() = Some(Box::new(move || {
                // SAFETY: as in `send_next`.
                unsafe { SendMessageW(parent as HWND, message, wparam, lparam) };
            }));
            send_next(harness);
        }),
        ("a control of a row has the mouse", |harness, _| {
            harness.post(control(harness, "delete-2"), DOWN, 1, client_point(4, 4));
            // SAFETY: takes no arguments.
            assert!(!unsafe { GetCapture() }.is_null());
            send_next(harness);
        }),
        ("the mouse is captured", |harness, _| {
            // SAFETY: a live window of this thread.
            unsafe { SetCapture(harness.hwnd(WindowId::PRIMARY)) };
            send_next(harness);
            // SAFETY: takes no arguments.
            assert_ne!(unsafe { ReleaseCapture() }, 0);
        }),
    ];
    for (case, next) in ways {
        let list = Rows::default();
        let meanwhile = list.meanwhile.clone();
        with_rows(list, |harness| {
            let first = rows(harness, 0);
            assert!(!something_waits(), "{case}: nothing else does");
            next(harness, &meanwhile);
            let pages = [200, 100].map(|page| rows(harness, page));
            let second = pages.into_iter().find(|rows| !rows.is_empty()).expect("the next page");
            assert_eq!(second.len(), first.len(), "{case}");
            assert!(second.iter().all(|row| !first.contains(row)), "{case}");
        });
    }
}

// A host's loop that empties the queue and waits for what comes then: what we
// have asked about must still wake it.
#[test]
fn a_message_we_asked_about_wakes_a_loop_that_waits_for_new_ones() {
    let rows = Rows::default();
    let meanwhile = rows.meanwhile.clone();
    with_rows(rows, |harness| {
        let window = harness.hwnd(WindowId::PRIMARY);
        let wakes = || {
            // SAFETY: no handles, and no time to wait.
            let answer =
                unsafe { MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 0, QS_ALLINPUT) };
            answer != WAIT_TIMEOUT
        };
        let take = |which| {
            let mut message = MSG::default();
            // SAFETY: a message for the call to write into.
            unsafe { PeekMessageW(&raw mut message, window, which, which, PM_REMOVE) != 0 }
        };
        assert!(!something_waits() && !wakes());
        post(window, &[(ANY, 0, 0), (ANY + 1, 0, 0), (ANY, 0, 0)]);
        for _ in 0..3 {
            assert!(something_waits(), "asked again");
        }
        assert!(wakes(), "a message that came before we asked");
        assert!(take(ANY + 1) && something_waits(), "one is taken past another");
        assert!(take(ANY) && something_waits());
        assert!(take(ANY) && !something_waits());

        // As a component renders, before its rows are asked about.
        let posts = window as usize;
        *meanwhile.borrow_mut() = Some(Box::new(move || post(posts as HWND, &[(ANY, 0, 0)])));
        send_next(harness);
        assert!(wakes(), "one that came during the render");
        assert!(take(ANY));
        harness.pump();
        assert!(!something_waits() && !wakes());
    });
}

// What rests goes with its list.
#[test]
fn a_list_that_goes_takes_the_rows_that_rest_along() {
    with_rows(Rows::default(), |harness| {
        harness.click(WindowId::PRIMARY, "close");
        let without = windows(harness);
        for page in [100, 200] {
            harness.click(WindowId::PRIMARY, "close");
            next_at_once(harness);
            assert_ne!(rows(harness, page).len(), 0);
            harness.click(WindowId::PRIMARY, "close");
            assert_eq!(windows(harness), without);
            // Windows gives their handles to other windows later.
            assert!(
                harness.with_runtime(WindowId::PRIMARY, |runtime| {
                    runtime.renderer.parks_nothing()
                })
            );
        }
    });
}

#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_finds_no_row_that_rests() {
    with_rows(Rows::default(), |harness| {
        for page in 0..3 {
            let window = harness.hwnd(WindowId::PRIMARY) as usize;
            let found = with_client(harness, move |automation| {
                (0..3)
                    .map(|page| page * 100 + 2)
                    .map(|row| {
                        // SAFETY: plain UI Automation client calls, on the element
                        // of a live window.
                        unsafe {
                            let name = VARIANT::from(format!("Delete {row}").as_str());
                            let named = automation
                                .CreatePropertyCondition(UIA_NamePropertyId, &name)
                                .expect("a condition");
                            element(automation, window)
                                .FindAll(TreeScope_Descendants, &named)
                                .and_then(|found| found.Length())
                                .expect("a search")
                        }
                    })
                    .collect::<Vec<_>>()
            });
            let expected: Vec<_> = (0..3).map(|other| i32::from(other == page)).collect();
            assert_eq!(found, expected, "page {page}");
            harness.click(WindowId::PRIMARY, "next");
        }
    });
}

// A control that is made of two windows has no container to hide them both.
#[test]
fn a_row_of_two_windows_rests_and_comes_back_with_both() {
    with_rows(Rows { made: Made::OfTwoWindows, ..Rows::default() }, |harness| {
        let seen = |harness: &NativeHarness| {
            windows(harness).into_iter().filter(|hwnd| is_seen(*hwnd as HWND)).count()
        };
        let (shown, count) = (seen(harness), rows(harness, 0).len());
        assert!(count > 1 && shown >= count * 2, "{shown} windows, {count} rows");
        for page in 1..6 {
            next_at_once(harness);
            assert_eq!(rows(harness, page * 100).len(), count);
            assert_eq!(seen(harness), shown, "page {page}");
            harness.pump();
        }
    });
}

// Its arrows were shown over a page whose rows are hidden.
#[test]
fn a_hidden_row_of_two_windows_gets_neither_of_them_shown() {
    with_rows(Rows { made: Made::OfTwoWindows, hides: true, ..Rows::default() }, |harness| {
        let seen = |harness: &NativeHarness| {
            windows(harness).into_iter().filter(|hwnd| is_seen(*hwnd as HWND)).count()
        };
        let (shown, count) = (seen(harness), rows(harness, 0).len());
        assert!(count > 1 && shown >= count * 2, "{shown} windows, {count} rows");
        // Rows are hidden in windows that were shown, and shown in windows
        // that were hidden, each at once and after a rest.
        for rests in [true, false] {
            let first = if rests { 1 } else { 10 };
            for page in first..first + 9 {
                if rests {
                    next_at_once(harness);
                } else {
                    harness.click(WindowId::PRIMARY, "next");
                }
                assert_eq!(rows(harness, page * 100).len(), count);
                let expected = if page % 3 == 2 { shown - count * 2 } else { shown };
                assert_eq!(seen(harness), expected, "page {page}, after a rest: {rests}");
                harness.pump();
            }
        }
    });
}

#[test]
fn gdi_and_user_objects_of_rows_that_rest_return() {
    passes_alone("native::resting_rows_integration::rows_return_in_a_process_alone");
}

#[test]
fn rows_of_an_application_that_never_rests_are_bounded_and_return() {
    passes_alone("native::resting_rows_integration::busy_rows_return_in_a_process_alone");
}

/// What the test above runs. Not a test of its own.
#[test]
fn busy_rows_return_in_a_process_alone() {
    if !is_alone() {
        return;
    }
    let list = Rows { runs: true, closed: true, ..Rows::default() };
    let turned = list.turned.clone();
    with_rows(list, |harness| {
        let mut turn = |pages| {
            send_press(harness, "close");
            let one_set = windows(harness).len();
            for behind_each_other in [false, true] {
                turns_pages(harness, &turned, pages, one_set, behind_each_other);
            }
            send_press(harness, "close");
            harness.pump();
            let [gdi, user, _] = host_resources();
            [gdi, user]
        };
        turn(10);
        let before = turn(20);
        let after = turn(150);
        assert!(after[0] <= before[0] && after[1] <= before[1], "{before:?}, then {after:?}");
    });
}

/// Turns `pages` pages while the application has something to show all the time,
/// and looks at every window after each message. Where they are turned
/// `behind_each_other`, the next turn is in the queue before the message that
/// the rows of this one wait for, so that none has rested when it comes. The
/// window has `one_set` of windows in it while no row rests.
fn turns_pages(
    harness: &NativeHarness,
    turned: &Cell<usize>,
    pages: usize,
    one_set: usize,
    behind_each_other: bool,
) {
    let case = format!("{pages} pages, behind each other: {behind_each_other}");
    let until = turned.get() + pages;
    let shown = |turned: usize| rows(harness, turned * 100);
    let count = shown(turned.get()).len();
    assert!(count >= 4, "{case}: {count} rows");
    let (most, again) = (Cell::new(0), Cell::new(0));
    // The last page looked at, and the windows of its rows.
    let last = RefCell::new((turned.get(), shown(turned.get())));
    let look = || {
        let now = windows(harness).len();
        assert!(now <= one_set + count * 5, "{case}: {now} windows, and {one_set} without rest");
        most.set(most.get().max(now));
        let (page, before) = &mut *last.borrow_mut();
        if *page != turned.get() {
            *page = turned.get();
            let rows = shown(*page);
            assert_eq!(rows.len(), count, "{case}: page {page}");
            assert!(rows.iter().all(|row| is_seen(*row)), "{case}: page {page}");
            again.set(again.get() + usize::from(rows.iter().any(|row| before.contains(row))));
            *before = rows;
        }
    };
    if behind_each_other {
        for _ in 0..pages {
            post_next(harness);
        }
    }
    while turned.get() < until {
        let next = turned.get() + 1;
        if !behind_each_other {
            post_next(harness);
        }
        NativeHarness::pump_until(false, || {
            look();
            turned.get() >= next
        });
    }
    assert!(most.get() > one_set, "{case}: some rested");
    if behind_each_other {
        assert_eq!(again.get(), 0, "{case}: a page got windows of the one before");
    }
}

/// What the test above runs. Not a test of its own.
#[test]
fn rows_return_in_a_process_alone() {
    if !is_alone() {
        return;
    }
    with_rows(Rows::default(), |harness| {
        let mut lists = |count| {
            for _ in 0..count {
                harness.click(WindowId::PRIMARY, "close");
                for page in 0..6 {
                    next_at_once(harness);
                    // Now and then two before anything has its turn.
                    if page % 3 != 0 {
                        harness.pump();
                    }
                }
                harness.click(WindowId::PRIMARY, "close");
            }
            let [gdi, user, _] = host_resources();
            [gdi, user]
        };
        // Once through, what is made at first use is there.
        lists(1);
        let before = lists(4);
        let after = lists(20);
        assert!(after[0] <= before[0] && after[1] <= before[1], "{before:?}, then {after:?}");
    });
}

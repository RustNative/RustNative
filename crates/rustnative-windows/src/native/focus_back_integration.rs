//! Where the keyboard is once a window has it again: after a dialog over it,
//! after another window, and after it was minimized (`input::focus`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustnative_core::{
    Application, CommandId, Component, ComponentContext, Event, KeyCode, Node, NodeId, Size,
    Window, WindowId, WindowRequests,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetActiveWindow, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GW_ENABLEDPOPUP, GetWindow, MB_OK, MessageBoxW, PostMessageW, SW_MINIMIZE, SW_RESTORE,
    ShowWindow, WM_CHAR, WM_CLOSE, WM_KEYDOWN,
};

use super::context::root_window;
use super::harness::NativeHarness;
use super::test_support::TestWindow;
use super::util::{active_window, focus_window, focused_window};

const FIELDS: [&str; 3] = ["first", "second", "third"];

/// What became of the second field while it had no keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Second {
    There,
    Gone,
    Hidden,
    Disabled,
}

const LOST: [(CommandId, Second); 3] = [
    (CommandId::new("back.gone"), Second::Gone),
    (CommandId::new("back.hidden"), Second::Hidden),
    (CommandId::new("back.disabled"), Second::Disabled),
];

/// The keys that open a dialog, and what kind.
const DIALOGS: [(&str, u16); 4] = [
    ("a window of its own", VK_F1),
    ("a message box", VK_F2),
    ("one of another thread, as the system's pickers are", VK_F3),
    ("one that cannot be shown", VK_F4),
];

/// What a [`Form`] and its test both know.
#[derive(Default)]
struct Shared {
    heard: RefCell<Vec<Event>>,
    /// Where the component puts the keyboard once its message box is closed.
    moves_to: Cell<usize>,
}

/// Three fields, and the keys of [`DIALOGS`]. F5 opens a message box and then
/// moves the keyboard. As a dialog it is the same once more.
struct Form {
    shared: Rc<Shared>,
    second: Second,
    windows: Option<WindowRequests>,
}

impl Form {
    fn with(shared: Rc<Shared>) -> Self {
        Self { shared, second: Second::There, windows: None }
    }
}

/// Shows a message box over `owner` until it is closed.
fn message_box(owner: usize) {
    let text = super::util::wide("Go on?");
    // SAFETY: a live window, and texts that outlive the call.
    unsafe { MessageBoxW(owner as HWND, text.as_ptr(), text.as_ptr(), MB_OK) };
}

fn enable(window: HWND, enabled: bool) {
    // SAFETY: a live window of this thread.
    unsafe { EnableWindow(window, i32::from(enabled)) };
}

impl Component for Form {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self::with(Rc::default())
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        let second = Node::text_input("second", "");
        let second = match self.second {
            Second::There => Some(second),
            Second::Gone => None,
            Second::Hidden => Some(second.hidden(true)),
            Second::Disabled => Some(second.disabled(true)),
        };
        let first = Node::text_input("first", "");
        let fields = [Some(first), second, Some(Node::text_input("third", ""))];
        Node::column("root", fields.into_iter().flatten())
    }

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }

    fn update(&mut self, event: Event) {
        let owner = root_window(focused_window()) as usize;
        match &event {
            Event::KeyDown { key: KeyCode::Function(1), .. } => {
                let window = Window::new("dialog", Size::new(300, 200));
                let windows = self.windows.as_ref().expect("it was rendered");
                windows.open(Self::with(Rc::default()), window, Some(WindowId::PRIMARY));
            }
            Event::KeyDown { key: KeyCode::Function(2), .. } => message_box(owner),
            Event::KeyDown { key: KeyCode::Function(3), .. } => {
                drop(std::thread::spawn(move || message_box(owner)));
            }
            Event::KeyDown { key: KeyCode::Function(4), .. } => {
                enable(owner as HWND, false);
                enable(owner as HWND, true);
            }
            Event::KeyDown { key: KeyCode::Function(5), .. } => {
                message_box(owner);
                focus_window(self.shared.moves_to.get() as HWND);
            }
            Event::Command { id } => {
                if let Some((_, second)) = LOST.iter().find(|(command, _)| command == id) {
                    self.second = *second;
                }
            }
            _ => {}
        }
        self.shared.heard.borrow_mut().push(event);
    }
}

/// Runs `test` with a [`Form`] whose second field has the keyboard, which the
/// component has been told.
fn with_form(test: impl FnOnce(&mut NativeHarness, &Shared)) {
    let shared = Rc::new(Shared::default());
    let form = Form::with(shared.clone());
    let mut application = Application::new(form, Window::new("form", Size::new(300, 200)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    focus_window(harness.expect_control(WindowId::PRIMARY, "second"));
    harness.pump();
    shared.heard.borrow_mut().clear();
    test(&mut harness, &shared);
}

/// Which field of `window` has the keyboard.
fn keyboard(harness: &NativeHarness, window: WindowId) -> Option<&'static str> {
    let at = focused_window();
    FIELDS.into_iter().find(|field| harness.control(window, field) == Some(at))
}

/// The fields a component was told the keyboard came to.
fn gained(shared: &Shared) -> Vec<&'static str> {
    let heard = shared.heard.borrow();
    let field = |event: &Event| match event {
        Event::FocusGained { target } => {
            FIELDS.into_iter().find(|field| NodeId::from_key(field) == *target)
        }
        _ => None,
    };
    heard.iter().filter_map(field).collect()
}

/// Presses `key` where the keyboard is, and goes on until a dialog that it
/// opened is there.
fn open(by_host: bool, key: u16) {
    let at = focused_window();
    let owner = root_window(at);
    // SAFETY: a live window of this thread, and plain values.
    unsafe { PostMessageW(at, WM_KEYDOWN, usize::from(key), 0) };
    NativeHarness::pump_until(by_host, || {
        !super::uia::reachable(owner).enabled && !dialog(owner).is_null()
    });
}

/// The dialog over `owner`; null without one.
fn dialog(owner: HWND) -> HWND {
    // SAFETY: any handle value; answers one that is none with null.
    let over = unsafe { GetWindow(owner, GW_ENABLEDPOPUP) };
    if over == owner { std::ptr::null_mut() } else { over }
}

/// Closes what is over `owner`, as a person does, and goes on until `owner`
/// can be used again.
fn close(harness: &mut NativeHarness, by_host: bool, owner: HWND) {
    // SAFETY: a live window, or one that just closed; plain values.
    unsafe { PostMessageW(dialog(owner), WM_CLOSE, 0, 0) };
    NativeHarness::pump_until(by_host, || super::uia::reachable(owner).enabled);
    harness.pump();
}

/// [`open`] for a dialog whose loop runs inside the key's callback, closed
/// again from outside; the same for every kind.
fn open_and_close(harness: &mut NativeHarness, by_host: bool, key: u16) {
    let at = focused_window();
    let owner = root_window(at) as usize;
    let closer = std::thread::spawn(move || {
        let owner = owner as HWND;
        let mut seen = false;
        for _ in 0..4_000 {
            let behind = !super::uia::reachable(owner).enabled;
            if seen && !behind {
                return true;
            }
            seen |= behind;
            let over = dialog(owner);
            if behind && !over.is_null() {
                // SAFETY: a live window, or one that just closed.
                unsafe { PostMessageW(over, WM_CLOSE, 0, 0) };
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    });
    // SAFETY: a live window of this thread, and plain values.
    unsafe { PostMessageW(at, WM_KEYDOWN, usize::from(key), 0) };
    NativeHarness::pump_until(by_host, || closer.is_finished());
    assert!(closer.join().expect("the closer"), "it opened and closed");
    // One of another thread is gone only after the window can be used.
    NativeHarness::pump_until(by_host, || root_window(focused_window()) as usize == owner);
    harness.pump();
}

/// Catches: the keyboard on the window itself after a dialog, so that a
/// person starts again at the first field.
// U51k review 6.
#[test]
fn native_the_keyboard_is_back_where_it_was_after_any_dialog() {
    for (what, key) in DIALOGS {
        for by_host in [false, true] {
            let case = format!("{what}, in a host's loop: {by_host}");
            with_form(|harness, shared| {
                if key == VK_F4 {
                    let at = focused_window();
                    harness.post(at, WM_KEYDOWN, usize::from(key), 0);
                } else {
                    open_and_close(harness, by_host, key);
                }
                assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("second"), "{case}");
                assert_eq!(gained(shared), ["second"], "{case}: told once");
                harness.post(focused_window(), WM_CHAR, usize::from(b'a'), 0);
                let heard = shared.heard.borrow();
                let typed = |event: &Event| matches!(event, Event::TextChanged { .. });
                assert!(heard.iter().any(typed), "{case}: typed there: {heard:?}");
            });
        }
    }
}

/// Catches: one remembered control for all windows, which a second dialog
/// over the first overwrites.
#[test]
fn native_a_dialog_over_a_dialog_gives_the_keyboard_back_in_each() {
    with_form(|harness, _| {
        let main = harness.hwnd(WindowId::PRIMARY);
        open(false, VK_F1);
        harness.pump();
        let over = harness.live_window_ids().into_iter().find(|id| *id != WindowId::PRIMARY);
        let over = over.expect("the dialog");
        focus_window(harness.expect_control(over, "third"));
        harness.pump();
        for key in [VK_F2, VK_F3] {
            open_and_close(harness, false, key);
            assert_eq!(keyboard(harness, over), Some("third"), "in the dialog");
        }
        close(harness, false, main);
        assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("second"), "in the window");
    });
}

/// Catches: the keyboard given to a control that can no longer use it, and a
/// place for Tab other than after the same loss without a dialog.
#[test]
fn native_a_control_lost_during_a_dialog_leaves_what_it_leaves_without_one() {
    for (command, lost) in LOST {
        let next = |dialog_open: bool| {
            let mut next = None;
            with_form(|harness, shared| {
                let main = harness.hwnd(WindowId::PRIMARY);
                if dialog_open {
                    open(false, VK_F1);
                    harness.pump();
                }
                harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                    runtime.dispatch(Event::Command { id: command }).expect("it renders");
                });
                harness.pump();
                if dialog_open {
                    close(harness, false, main);
                }
                assert_eq!(focused_window(), main, "{lost:?}, dialog: {dialog_open}");
                assert_eq!(gained(shared), [""; 0], "{lost:?}, dialog: {dialog_open}");
                harness.press_key(WindowId::PRIMARY, u32::from(VK_TAB));
                next = keyboard(harness, WindowId::PRIMARY);
            });
            next
        };
        assert_eq!(next(true), next(false), "{lost:?}");
        if lost == Second::Gone {
            assert_eq!(next(true), Some("third"), "its neighbour");
        }
    }
}

/// Catches: the keyboard taken back from where somebody put it as the dialog
/// closed: an accessibility client before the window is active again, or the
/// component once its message box is closed.
#[test]
fn native_who_moves_the_keyboard_as_a_dialog_closes_has_it_there() {
    with_form(|harness, shared| {
        let main = harness.hwnd(WindowId::PRIMARY);
        let over = TestWindow::new_top_level();
        enable(main, false);
        activate(over.hwnd);
        harness.pump();
        enable(main, true);
        focus_window(harness.expect_control(WindowId::PRIMARY, "third"));
        drop(over);
        harness.pump();
        assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("third"), "a client's");
        assert_eq!(gained(shared), ["third"], "and nothing of the other");
    });
    with_form(|harness, shared| {
        let third = harness.expect_control(WindowId::PRIMARY, "third");
        shared.moves_to.set(third as usize);
        open_and_close(harness, false, VK_F5);
        assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("third"), "the component's");
        assert_eq!(gained(shared), ["third"], "and nothing of the other");
    });
    with_form(|harness, shared| {
        let main = harness.hwnd(WindowId::PRIMARY);
        let third = harness.expect_control(WindowId::PRIMARY, "third");
        let other = TestWindow::new_top_level();
        activate(other.hwnd);
        harness.pump();
        harness.with_runtime_mut(WindowId::PRIMARY, |_| {
            activate(main);
            focus_window(third);
        });
        harness.pump();
        assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("third"), "a callback's");
        assert_eq!(gained(shared), ["third"], "and nothing of the other");
    });
}

fn activate(window: HWND) {
    // SAFETY: a live window of this thread.
    unsafe { SetActiveWindow(window) };
}

/// Catches: the keyboard lost by a person who goes to another window and
/// comes back, or taken from that window while it is in front.
// Another program's window cannot be in front on a desktop that is not
// shown, so this is one of ours; Windows sends the window left the same.
#[test]
fn native_a_window_left_and_come_back_to_has_the_keyboard_where_it_was() {
    with_form(|harness, shared| {
        let main = harness.hwnd(WindowId::PRIMARY);
        let other = TestWindow::new_top_level();
        for dialog_open in [false, true] {
            shared.heard.borrow_mut().clear();
            activate(other.hwnd);
            harness.pump();
            if dialog_open {
                // One that opens and closes while another window is in front,
                // in which nothing has the keyboard.
                focus_window(std::ptr::null_mut());
                enable(main, false);
                harness.pump();
                enable(main, true);
                harness.pump();
            }
            assert_eq!(active_window(), other.hwnd, "dialog: {dialog_open}");
            assert_ne!(root_window(focused_window()), main, "dialog: {dialog_open}");
            activate(main);
            harness.pump();
            assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("second"), "{dialog_open}");
            assert_eq!(gained(shared), ["second"], "dialog: {dialog_open}");
        }
        for show in [SW_MINIMIZE, SW_RESTORE] {
            // SAFETY: a live window of this thread.
            unsafe { ShowWindow(main, show) };
            harness.pump();
        }
        assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("second"), "minimized and restored");
    });
}

/// Catches: the place forgotten by a window that is left again before it
/// could give the keyboard back, so that a person finds it on the window
/// itself.
#[test]
fn native_a_window_left_again_at_once_still_knows_where_the_keyboard_was() {
    with_form(|harness, shared| {
        let main = harness.hwnd(WindowId::PRIMARY);
        let other = TestWindow::new_top_level();
        activate(other.hwnd);
        harness.pump();
        // Nothing is given back while a callback runs.
        harness.with_runtime_mut(WindowId::PRIMARY, |_| {
            activate(main);
            assert_eq!(focused_window(), main, "Windows gives it to the window");
            activate(other.hwnd);
        });
        harness.pump();
        assert_eq!(gained(shared), [""; 0], "it is in the other window");
        activate(main);
        harness.pump();
        assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("second"), "come back to");
        assert_eq!(gained(shared), ["second"], "told once");
    });
}

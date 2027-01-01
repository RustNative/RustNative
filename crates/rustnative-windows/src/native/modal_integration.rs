//! More than one dialog over a window (`native::modal`): it is a person's
//! again once the last is gone, in whatever order they go.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustnative_core::{
    Application, CommandId, Component, ComponentContext, Event, Node, Size, Window, WindowId,
    WindowRequests,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetActiveWindow};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, FindWindowW, GW_OWNER, GetWindow, IsWindowVisible, MB_OK, MessageBoxW,
    PostMessageW, SetForegroundWindow, WM_CLOSE, WM_ENABLE, WS_POPUP, WS_VISIBLE,
};

use super::context::{current_thread, root_window, window_state, window_thread};
use super::harness::NativeHarness;
use super::modal::Over;
use super::test_support::{
    OtherProgram, click_where_nobody_is_active, in_front, nobody_came_yet, nobody_is_active, say,
    who_has_what,
};
use super::util::{active_window, enable_window, focus_window, focused_window, wide};

/// What a [`Field`] opens windows with, once it was rendered.
#[derive(Clone, Default)]
struct Requests(Rc<RefCell<Option<WindowRequests>>>);

impl PartialEq for Requests {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// One field, and what opens windows.
struct Field {
    requests: Requests,
}

impl Component for Field {
    type Props = Requests;
    type Message = ();

    fn new(requests: Requests) -> Self {
        Self { requests }
    }

    fn props(&self) -> &Requests {
        &self.requests
    }

    fn set_props(&mut self, requests: Requests) {
        self.requests = requests;
    }

    fn view(&self) -> Node {
        Node::text_input("field", "")
    }

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        *self.requests.0.borrow_mut() = Some(context.windows());
        self.view()
    }

    fn update(&mut self, _: Event) {}
}

/// Runs `test` with a [`Field`] that has the keyboard, and its window.
fn with_field(test: impl FnOnce(&mut NativeHarness, &Requests, HWND)) {
    let requests = Requests::default();
    let window = Window::new("under", Size::new(300, 200));
    let mut application = Application::new(Field::new(requests.clone()), window);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    nobody_came_yet();
    focus_window(harness.expect_control(WindowId::PRIMARY, "field"));
    harness.pump();
    let main = harness.hwnd(WindowId::PRIMARY);
    test(&mut harness, &requests, main);
}

/// Has the application open a window over `parent`, whose field gets the
/// keyboard.
fn open(harness: &mut NativeHarness, requests: &Requests, parent: Option<WindowId>) -> WindowId {
    let before = harness.live_window_ids();
    let window = Window::new("over", Size::new(300, 200));
    let field = Field::new(Requests::default());
    requests.0.borrow().as_ref().expect("it was rendered").open(field, window, parent);
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        let id = CommandId::new("anything");
        runtime.dispatch(Event::Command { id }).expect("the window opens");
    });
    harness.pump();
    let opened = harness.live_window_ids().into_iter().find(|id| !before.contains(id));
    let opened = opened.expect("a window more");
    focus_window(harness.expect_control(opened, "field"));
    harness.pump();
    opened
}

/// The window is the person's again, and the keyboard where it was, once they
/// have clicked it where nobody is active.
fn assert_back(harness: &mut NativeHarness, main: HWND, case: &str) {
    assert!(window_state(main).0, "{case}: the last is gone");
    click_where_nobody_is_active(harness, main);
    let field = harness.expect_control(WindowId::PRIMARY, "field");
    let state = who_has_what();
    assert_eq!(focused_window(), field, "{case}: the keyboard; {state}, main {main:?}");
}

/// Catches: a window that a person can use while a dialog is still over it,
/// as the first to close gave it back.
#[test]
fn native_two_dialogs_give_the_window_back_with_the_last() {
    for (newest_first, behind) in [(true, false), (false, false), (true, true), (false, true)] {
        with_field(|harness, requests, main| {
            let _other = behind.then(OtherProgram::new);
            let case = format!("newest first: {newest_first}, behind another: {behind}");
            let mut open = [(); 2].map(|()| open(harness, requests, Some(WindowId::PRIMARY)));
            if newest_first {
                open.reverse();
            }
            let [first, last] = open;
            harness.request_close(first);
            assert!(!window_state(main).0, "{case}: one is still open");
            let other = harness.hwnd(last);
            assert_eq!(root_window(focused_window()), other, "{case}: the keyboard is in it");
            harness.request_close(last);
            assert_back(harness, main, &case);
        });
    }
}

/// Two windows of ours, neither over the other: a dialog opens over one of them
/// and closes, with the person in one of them before. Returns the field they
/// were in, and the window that has the keyboard then.
fn around_a_dialog(
    harness: &mut NativeHarness,
    requests: &Requests,
    over_main: bool,
    in_main: bool,
) -> (HWND, HWND) {
    let beside = open(harness, requests, None);
    let [parent, theirs] =
        [over_main, in_main].map(|main| if main { WindowId::PRIMARY } else { beside });
    let was = harness.expect_control(theirs, "field");
    focus_window(was);
    harness.pump();
    let dialog = open(harness, requests, Some(parent));
    harness.request_close(dialog);
    (was, focused_window())
}

/// Not a test that can be red: as
/// `native_says_where_the_keyboard_is_after_a_dialog_on_a_shown_desktop`, with
/// two windows of ours. Where no desktop is shown it goes to the window that
/// the dialog was not over, whoever had it.
// `OWED.md`, "A dialog of ours over one of two windows".
#[test]
fn native_says_which_of_two_windows_has_the_keyboard_after_a_dialog() {
    let (_, ci) = super::harness::where_the_tests_run();
    for (over_main, in_main) in [(true, false), (false, true), (true, true), (false, false)] {
        with_field(|harness, requests, main| {
            if ci {
                // Nobody is at that desktop to have their window taken away.
                // SAFETY: a live window of this thread.
                unsafe { SetForegroundWindow(main) };
                harness.pump();
            }
            let (was, is) = around_a_dialog(harness, requests, over_main, in_main);
            let front = match window_thread(in_front()) {
                0 => "nobody",
                thread if thread == current_thread() => "this program",
                _ => "another program",
            };
            let name = |main: bool| if main { "the first" } else { "the second" };
            say(&format!(
                "keyboard after a dialog: of two windows of ours, over {}, the keyboard before in \
                 {}: {}; {front} is in front, {}",
                name(over_main),
                name(in_main),
                if was == is { "right" } else { "wrong" },
                who_has_what()
            ));
        });
    }
}

/// A message box on a thread of its own, as the system's pickers are.
struct SystemDialog {
    thread: JoinHandle<()>,
    hwnd: HWND,
}

impl SystemDialog {
    /// Opens one over `owner`; `counted` as this crate opens a picker, or not,
    /// as the application may open one itself.
    fn open(harness: &mut NativeHarness, owner: HWND, counted: bool) -> Self {
        static OPENED: AtomicUsize = AtomicUsize::new(0);
        let title = wide(format!("a dialog {}", OPENED.fetch_add(1, Ordering::Relaxed)));
        let (over, named) = (owner as usize, title.clone());
        let thread = std::thread::spawn(move || {
            let _over = counted.then(|| Over::system(over as HWND));
            // SAFETY: a live window, and texts that outlive the call.
            unsafe { MessageBoxW(over as HWND, named.as_ptr(), named.as_ptr(), MB_OK) };
        });
        let find = || {
            // SAFETY: a text that outlives the call; any handle value.
            unsafe {
                let found = FindWindowW(std::ptr::null(), title.as_ptr());
                if IsWindowVisible(found) != 0 { found } else { std::ptr::null_mut() }
            }
        };
        NativeHarness::pump_until(false, || !find().is_null());
        harness.pump();
        Self { thread, hwnd: find() }
    }

    /// Goes on until it is the active window, as it is when a person answers
    /// it.
    fn wait_until_active(&self, harness: &mut NativeHarness, main: HWND, case: &str) {
        let limit = Instant::now() + Duration::from_secs(3);
        let is_active = || active_window() == self.hwnd;
        NativeHarness::pump_until(false, || {
            is_active() || nobody_is_active() || Instant::now() >= limit
        });
        click_where_nobody_is_active(harness, self.hwnd);
        let keyboard = focused_window();
        let there = format!("the keyboard: {keyboard:?}, main: {main:?}");
        assert_eq!(active_window(), self.hwnd, "{case}: the box; {there}");
    }

    /// Closes it as a person does.
    fn close(self, harness: &mut NativeHarness) {
        // SAFETY: a live window, and plain values.
        unsafe { PostMessageW(self.hwnd, WM_CLOSE, 0, 0) };
        NativeHarness::pump_until(false, || self.thread.is_finished());
        self.thread.join().expect("the dialog's thread");
        harness.pump();
    }
}

/// Catches: the same with a dialog of the system's, which enables the window
/// as it closes though ours is open; or found it disabled and leaves it so,
/// for good.
#[test]
fn native_a_dialog_of_the_system_and_one_of_ours_give_the_window_back_with_the_last() {
    // One that is not counted is known only where it was open first.
    for (counted, system_first) in [(true, true), (true, false), (false, true)] {
        let ends = [(true, false), (false, false), (true, true), (false, true)];
        for (system_ends_first, behind) in ends {
            with_field(|harness, requests, main| {
                let _other = behind.then(OtherProgram::new);
                let case = format!(
                    "counted: {counted}, the system's opens first: {system_first}, \
                     and closes first: {system_ends_first}, behind another: {behind}"
                );
                let parent = Some(WindowId::PRIMARY);
                let (system, ours) = if system_first {
                    let system = SystemDialog::open(harness, main, counted);
                    (system, open(harness, requests, parent))
                } else {
                    let ours = open(harness, requests, parent);
                    (SystemDialog::open(harness, main, counted), ours)
                };
                assert!(!window_state(main).0, "{case}: both are open");
                if system_ends_first {
                    system.close(harness);
                    assert!(!window_state(main).0, "{case}: ours is still open");
                    let over = harness.hwnd(ours);
                    assert_eq!(root_window(focused_window()), over, "{case}: the keyboard");
                    harness.request_close(ours);
                } else {
                    harness.request_close(ours);
                    assert!(!window_state(main).0, "{case}: the system's is still open");
                    assert_ne!(active_window(), main, "{case}: the active one");
                    system.wait_until_active(harness, main, &case);
                    system.close(harness);
                }
                assert_back(harness, main, &case);
            });
        }
    }
}

/// Catches: the window disabled once more until the only dialog, one of the
/// system's, is gone. It enables the window first, or Windows makes another
/// program's the active one. (Which is in front shows on no desktop but the
/// person's.)
#[test]
fn native_a_dialog_of_the_system_enables_the_window_before_it_is_gone() {
    with_field(|harness, _, main| {
        let over = Over::system(main);
        enable_window(main, false);
        enable_window(main, true);
        assert!(window_state(main).0, "the dialog is still there");
        drop(over);
        harness.pump();
        assert_back(harness, main, "it is gone");
    });
}

/// Catches: a window disabled for good, as a dialog that opened before the
/// end of the last one was handled took it for disabled by somebody else.
#[test]
fn native_a_dialog_opened_as_the_last_one_goes_gives_the_window_back() {
    for ours in [false, true] {
        with_field(|harness, _, main| {
            let first = Over::system(main);
            enable_window(main, false);
            // It leaves the window disabled, and its message waits.
            drop(first);
            let second = if ours { Over::window(main) } else { Over::system(main) };
            harness.pump();
            assert!(!window_state(main).0, "ours: {ours}: the second is open");
            drop(second);
            harness.pump();
            assert_back(harness, main, &format!("ours: {ours}"));
        });
    }
}

thread_local! {
    /// Whether [`opens_and_closes`] is still to have a dialog.
    static OPENS: Cell<bool> = const { Cell::new(false) };
}

/// Has a dialog of the system's open as the window is enabled, before the
/// window hears of it, and close before the enabling returns: as one on
/// another thread can that fails at once.
unsafe extern "system" fn opens_and_closes(
    hwnd: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    _data: usize,
) -> isize {
    let opens = message == WM_ENABLE && wparam != 0 && OPENS.replace(false);
    let _over = opens.then(|| Over::system(hwnd));
    // SAFETY: the message unchanged, to the next procedure of the chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Catches: a window disabled for good by a dialog that opened and closed
/// while the window was given back from the one before it.
// Found by a model of the counting.
#[test]
fn native_a_dialog_as_short_as_the_giving_back_gives_the_window_back_too() {
    with_field(|harness, _, main| {
        // SAFETY: a live window of this thread, and a procedure that outlives
        // it.
        let watched = unsafe { SetWindowSubclass(main, Some(opens_and_closes), 1, 0) };
        assert_ne!(watched, 0);
        let first = Over::system(main);
        enable_window(main, false);
        OPENS.set(true);
        drop(first);
        harness.pump();
        assert!(!OPENS.get(), "it was open meanwhile");
        assert_back(harness, main, "both are gone");
    });
}

/// Catches: a window given back under a dialog that is not counted, by the
/// last of two that are.
#[test]
fn native_two_dialogs_over_one_that_is_not_counted_leave_the_window_to_it() {
    with_field(|harness, _, main| {
        enable_window(main, false);
        let [first, second] = [(); 2].map(|()| Over::window(main));
        for over in [first, second] {
            drop(over);
            harness.pump();
            assert!(!window_state(main).0, "the one that is not counted is open");
        }
        enable_window(main, true);
        harness.pump();
        assert_back(harness, main, "it is gone too");
    });
}

/// Catches: a window disabled for good by a dialog whose thread ended before
/// it closed.
#[test]
fn native_a_thread_that_ends_with_its_dialog_open_gives_the_window_back() {
    for ours_too in [false, true] {
        with_field(|harness, requests, main| {
            let owner = main as usize;
            let thread = std::thread::spawn(move || {
                let owner = owner as HWND;
                let _over = Over::system(owner);
                let class = wide("STATIC");
                // SAFETY: a class of the system's, a live owner, and a text
                // that outlives the call; the window goes with this thread.
                unsafe {
                    EnableWindow(owner, 0);
                    let (none, no_menu) = (std::ptr::null_mut(), std::ptr::null_mut());
                    CreateWindowExW(
                        0,
                        class.as_ptr(),
                        class.as_ptr(),
                        WS_POPUP | WS_VISIBLE,
                        10,
                        10,
                        100,
                        50,
                        owner,
                        no_menu,
                        none,
                        std::ptr::null(),
                    );
                }
                std::panic::resume_unwind(Box::new("the dialog fails"));
            });
            NativeHarness::pump_until(false, || !window_state(main).0 || thread.is_finished());
            let ours = ours_too.then(|| open(harness, requests, Some(WindowId::PRIMARY)));
            NativeHarness::pump_until(false, || thread.is_finished());
            thread.join().expect_err("it failed");
            harness.pump();
            if let Some(ours) = ours {
                assert!(!window_state(main).0, "ours is still open");
                harness.request_close(ours);
            }
            // Whom Windows makes active after a dialog that died is its own
            // choice; on a desktop of its own nobody.
            if active_window().is_null() {
                // SAFETY: a live window of this thread.
                unsafe { SetActiveWindow(main) };
                harness.pump();
            }
            assert_back(harness, main, &format!("one of ours: {ours_too}"));
        });
    }
}

/// Catches: a run that ends with an error because a dialog was asked for over
/// a window that has closed.
#[test]
fn native_a_dialog_over_a_window_that_closed_opens_without_it() {
    with_field(|harness, requests, main| {
        let gone = open(harness, requests, None);
        harness.request_close(gone);
        let over = open(harness, requests, Some(gone));
        // SAFETY: a live window.
        let owner = unsafe { GetWindow(harness.hwnd(over), GW_OWNER) };
        assert!(owner.is_null(), "over nothing");
        assert!(window_state(main).0, "the other window is the person's");
        assert_eq!(harness.error_for(over), None);
    });
}

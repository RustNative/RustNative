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
    CreateWindowExW, FindWindowW, GW_ENABLEDPOPUP, GW_OWNER, GetWindow, IsWindowVisible, MB_OK,
    MessageBoxW, PostMessageW, SW_HIDE, SW_MINIMIZE, SendMessageW, SetForegroundWindow, ShowWindow,
    WM_CLOSE, WM_ENABLE, WM_SETFOCUS, WS_CHILD, WS_POPUP, WS_VISIBLE,
};

use super::context::{current_thread, root_window, window_state, window_thread, with_runtime};
use super::harness::NativeHarness;
use super::modal::Over;
use super::test_support::{
    OtherProgram, TestWindow, another_program_shows, behind_another_program, come_back, in_front,
    nobody_came_yet, say, who_has_what,
};
use super::util::{
    active_window, destroy_window, enable_window, focus_window, focused_window, wide,
};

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
    come_back(&mut harness, main);
    test(&mut harness, &requests, main);
}

/// Has what the application was asked for come about.
fn dispatch_anything(harness: &mut NativeHarness) {
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        let id = CommandId::new("anything");
        runtime.dispatch(Event::Command { id }).expect("it comes about");
    });
}

/// Has the application open a window over `parent`, whose field gets the
/// keyboard.
fn open(harness: &mut NativeHarness, requests: &Requests, parent: Option<WindowId>) -> WindowId {
    let before = harness.live_window_ids();
    let window = Window::new("over", Size::new(300, 200));
    let field = Field::new(Requests::default());
    requests.0.borrow().as_ref().expect("it was rendered").open(field, window, parent);
    dispatch_anything(harness);
    harness.pump();
    let opened = harness.live_window_ids().into_iter().find(|id| !before.contains(id));
    let opened = opened.expect("a window more");
    focus_window(harness.expect_control(opened, "field"));
    harness.pump();
    opened
}

/// The window is the person's again, and the keyboard where it was; if another
/// program came in front, once they have come back.
fn assert_back(harness: &mut NativeHarness, main: HWND, case: &str) {
    assert!(window_state(main).0, "{case}: the last is gone");
    come_back(harness, main);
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
/// were in, and the window that has the keyboard then. `meanwhile` is told the
/// dialog, and the window that it is not over.
fn around_a_dialog(
    harness: &mut NativeHarness,
    requests: &Requests,
    over_main: bool,
    in_main: bool,
    meanwhile: impl FnOnce(&mut NativeHarness, WindowId, WindowId),
) -> (HWND, HWND) {
    let beside = open(harness, requests, None);
    let [parent, other, theirs] =
        [over_main, !over_main, in_main].map(|main| if main { WindowId::PRIMARY } else { beside });
    let was = harness.expect_control(theirs, "field");
    focus_window(was);
    harness.pump();
    let dialog = open(harness, requests, Some(parent));
    meanwhile(harness, dialog, other);
    harness.request_close(dialog);
    (was, focused_window())
}

/// Not a test that can be red: as
/// `native_says_where_the_keyboard_is_after_a_dialog_on_a_shown_desktop`, with
/// two windows of ours.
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
            let (was, is) = around_a_dialog(harness, requests, over_main, in_main, |_, _, _| {});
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

/// Catches: the person moved to another window of this program by a dialog that
/// closes, whichever of the two it was over; and, as they went to the other one
/// and back with it open, anywhere but where they were as it opened.
#[test]
fn native_a_dialog_over_one_of_two_windows_gives_the_keyboard_to_whoever_had_it() {
    let rows = [(true, false), (false, true), (true, true), (false, false)];
    for (over_main, in_main) in rows {
        for (foreign, visits) in [(false, false), (true, false), (false, true), (true, true)] {
            with_field(|harness, requests, _| {
                let _other = foreign.then(OtherProgram::new);
                let goes = |harness: &mut NativeHarness, dialog, other| {
                    for window in [other, dialog].into_iter().filter(|_| visits) {
                        focus_window(harness.expect_control(window, "field"));
                        harness.pump();
                    }
                };
                let (was, _) = around_a_dialog(harness, requests, over_main, in_main, goes);
                // (Only if another came in front by itself meanwhile.)
                come_back(harness, root_window(was));
                let state = who_has_what();
                let case = format!(
                    "over the first: {over_main}, in the first: {in_main}, another program: \
                     {foreign}, to the other one and back: {visits}"
                );
                assert_eq!(focused_window(), was, "{case}: {state}");
            });
        }
    }
}

/// What became of the window the person was in, with the dialog open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Since {
    Closed,
    /// As by a dialog of its own.
    Disabled,
    Hidden,
    Minimized,
    /// It went, and its handle is another window of ours by now.
    AnothersHandle,
    /// The same with a window that is none of ours.
    AnothersHandleOfAStranger,
    /// It went, and its handle is a window of another program's by now.
    AnotherProgramsHandle,
}

/// Catches: the keyboard nowhere, or in a window the person never was in, where
/// the one they were in is gone as the dialog closes: the one it is over has
/// it.
#[test]
fn native_a_dialog_gives_the_keyboard_to_the_window_under_it_where_the_other_is_gone() {
    let all = [
        Since::Closed,
        Since::Disabled,
        Since::Hidden,
        Since::Minimized,
        Since::AnothersHandle,
        Since::AnothersHandleOfAStranger,
        Since::AnotherProgramsHandle,
    ];
    for since in all {
        with_field(|harness, requests, main| {
            let other = OtherProgram::new();
            let stranger = TestWindow::new_top_level();
            let third = open(harness, requests, None);
            let beside = open(harness, requests, None);
            if since == Since::AnothersHandleOfAStranger {
                // SAFETY: a live window of this thread.
                unsafe { SetActiveWindow(stranger.hwnd) };
            }
            let dialog = open(harness, requests, Some(WindowId::PRIMARY));
            let [third, was, over] = [third, beside, dialog].map(|id| harness.hwnd(id));
            match since {
                Since::Closed => harness.request_close(beside),
                Since::Disabled => enable_window(was, false),
                // SAFETY: a live window of this thread.
                Since::Hidden => drop(unsafe { ShowWindow(was, SW_HIDE) }),
                // SAFETY: as above.
                Since::Minimized => drop(unsafe { ShowWindow(was, SW_MINIMIZE) }),
                Since::AnothersHandle
                | Since::AnothersHandleOfAStranger
                | Since::AnotherProgramsHandle => {
                    let theirs = since == Since::AnotherProgramsHandle;
                    let reused = if theirs { other.hwnd() } else { third };
                    harness.with_runtime_mut(dialog, |runtime| {
                        runtime.over.as_mut().expect("a dialog").reuse_handle_before(reused);
                    });
                }
            }
            focus_window(harness.expect_control(dialog, "field"));
            harness.pump();
            assert_eq!(active_window(), over, "{since:?}: {}", who_has_what());
            harness.request_close(dialog);
            assert_back(harness, main, &format!("{since:?}"));
        });
    }
}

/// Catches: a dialog that remembers one that went before it, and so does not
/// know where the person was: each opens over the same window with the one
/// before it still there, as the steps of an assistant do. And one that closes
/// first though it opened last, and gives the keyboard to another than that.
#[test]
fn native_dialogs_one_after_the_other_give_the_keyboard_to_whoever_had_it_first() {
    for (destroyed, foreign) in [(false, false), (false, true), (true, false), (true, true)] {
        with_field(|harness, requests, _| {
            let _other = foreign.then(OtherProgram::new);
            let case = format!("destroyed by another: {destroyed}, another program: {foreign}");
            let beside = open(harness, requests, None);
            let was = harness.expect_control(beside, "field");
            let over = Some(WindowId::PRIMARY);
            let mut last = open(harness, requests, over);
            for step in 0..2 {
                let next = open(harness, requests, over);
                let gone = harness.hwnd(last);
                if destroyed {
                    assert!(destroy_window(gone), "{case}: {step}");
                    harness.pump();
                } else {
                    harness.request_close(last);
                }
                assert!(!NativeHarness::window_exists(gone), "{case}: {step} went");
                last = next;
                come_back(harness, harness.hwnd(last));
                assert_eq!(active_window(), harness.hwnd(last), "{case}: {step} in the next");
            }
            let upper = open(harness, requests, over);
            harness.request_close(upper);
            let field = harness.expect_control(last, "field");
            come_back(harness, harness.hwnd(last));
            assert_eq!(focused_window(), field, "{case}: the last first: {}", who_has_what());
            harness.request_close(last);
            come_back(harness, harness.hwnd(beside));
            assert_eq!(focused_window(), was, "{case}: {}", who_has_what());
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
        let left_alone = || active_window().is_null() && another_program_shows();
        NativeHarness::pump_until(false, || is_active() || left_alone() || Instant::now() >= limit);
        if left_alone() {
            // Windows leaves nobody active here where another program's window
            // shows (`OWED.md`): the person clicks the box.
            // SAFETY: a live window, whose thread shares its state with this.
            unsafe { SetActiveWindow(self.hwnd) };
            harness.pump();
        }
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

/// How a dialog of ours goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Goes {
    ByThePerson,
    ByTheComponent,
    /// It is over another of ours, which stays.
    OverAnother,
}

/// Catches: nobody the active window and the keyboard nowhere after a dialog
/// of ours, where a window of another program shows, in front or not: a person
/// had to click before they could type. No one comes back here.
#[test]
fn native_a_dialog_of_ours_leaves_the_window_it_was_over_active() {
    let places = ["no window", "one above", "one right behind"];
    for goes in [Goes::ByThePerson, Goes::ByTheComponent, Goes::OverAnother] {
        for place in places {
            with_field(|harness, requests, main| {
                let other = (place != places[0]).then(OtherProgram::new);
                if let Some(other) = other.as_ref().filter(|_| place == places[2]) {
                    other.go_behind(main);
                }
                harness.pump();
                come_back(harness, main);
                let case = format!("{goes:?}, {place} of another program's");
                let under = if goes == Goes::OverAnother {
                    open(harness, requests, Some(WindowId::PRIMARY))
                } else {
                    WindowId::PRIMARY
                };
                let over = open(harness, requests, Some(under));
                if goes == Goes::ByTheComponent {
                    requests.0.borrow().as_ref().expect("it was rendered").close(over);
                    dispatch_anything(harness);
                    harness.pump();
                } else {
                    harness.request_close(over);
                }
                let left = harness.hwnd(under);
                let field = harness.expect_control(under, "field");
                // (Only if another came in front by itself meanwhile.)
                come_back(harness, left);
                assert_eq!(active_window(), left, "{case}: {}", who_has_what());
                assert_eq!(focused_window(), field, "{case}: {}", who_has_what());
                assert_eq!(window_state(main).0, under == WindowId::PRIMARY, "{case}");
            });
        }
    }
}

/// Catches: a person taken from where they are by a dialog that closes there:
/// from another program, or from another window of this one.
#[test]
fn native_a_dialog_that_closes_elsewhere_takes_nobody_from_where_they_are() {
    with_field(|harness, requests, main| {
        let other = OtherProgram::new();
        let over = open(harness, requests, Some(WindowId::PRIMARY));
        other.come_in_front(harness);
        harness.request_close(over);
        assert!(behind_another_program(), "still there: {}", who_has_what());
        assert_back(harness, main, "come back from it");
    });
    with_field(|harness, requests, main| {
        let other = OtherProgram::new();
        let lower = open(harness, requests, Some(WindowId::PRIMARY));
        open(harness, requests, Some(lower));
        other.come_in_front(harness);
        harness.request_close(lower);
        assert!(behind_another_program(), "with one over it: {}", who_has_what());
        assert_back(harness, main, "come back from it, with one over it");
    });
    with_field(|harness, requests, main| {
        let over = open(harness, requests, Some(WindowId::PRIMARY));
        let elsewhere = open(harness, requests, None);
        let hwnd = harness.hwnd(elsewhere);
        // (Here and below only if another came in front by itself meanwhile.)
        come_back(harness, hwnd);
        assert_eq!(active_window(), hwnd, "{}", who_has_what());
        harness.request_close(over);
        assert!(window_state(main).0, "it is usable");
        come_back(harness, hwnd);
        assert_eq!(active_window(), hwnd, "{}", who_has_what());
        let field = harness.expect_control(elsewhere, "field");
        assert_eq!(focused_window(), field, "{}", who_has_what());
    });
}

/// What keeps the window under a dialog from being a person's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unusable {
    Minimized,
    Hidden,
    /// Disabled by a dialog of the system's.
    Disabled,
}

/// Catches: a window made the active one as a dialog over it goes, though no
/// person can go on in it. Another program's window shows, so that Windows
/// chooses none by itself, unless this program is in front: what it chooses
/// then was never measured, as no program is in front where no desktop is
/// shown, and is said, not judged.
#[test]
fn native_a_dialog_that_goes_activates_no_window_that_takes_nobody() {
    for why in [Unusable::Minimized, Unusable::Hidden, Unusable::Disabled] {
        with_field(|harness, requests, main| {
            let _other = OtherProgram::new();
            let over = open(harness, requests, Some(WindowId::PRIMARY));
            let above = harness.hwnd(over);
            let _system = (why == Unusable::Disabled).then(|| Over::system(main));
            match why {
                // SAFETY: a live window of this thread.
                Unusable::Minimized => drop(unsafe { ShowWindow(main, SW_MINIMIZE) }),
                // SAFETY: as above.
                Unusable::Hidden => drop(unsafe { ShowWindow(main, SW_HIDE) }),
                Unusable::Disabled => {}
            }
            // SAFETY: a live window of this thread.
            unsafe { SetActiveWindow(above) };
            assert_eq!(active_window(), above, "{why:?}: {}", who_has_what());
            let ours_in_front = window_thread(in_front()) == current_thread();
            harness.request_close(over);
            assert!(!NativeHarness::window_exists(above), "{why:?}: it went");
            if ours_in_front {
                let state = who_has_what();
                say(&format!("a dialog over {main:?} went, {why:?}, this in front: {state}"));
            } else {
                assert!(active_window().is_null(), "{why:?}: {}", who_has_what());
            }
        });
    }
}

/// Catches: nobody the active window after the application closed a dialog
/// that another is over, which goes with it. Which of the two is asked first is
/// a map's order, so each is here.
#[test]
fn native_two_nested_dialogs_closed_by_the_application_give_the_window_back() {
    let all = [(true, true), (true, false), (false, true), (false, false)];
    for (place, (lower_first, in_main)) in
        [false, true].into_iter().flat_map(|place| all.map(|how| (place, how)))
    {
        with_field(|harness, requests, main| {
            let _other = place.then(OtherProgram::new);
            let case = format!(
                "the lower first: {lower_first}, another program: {place}, from the window under \
                 them: {in_main}"
            );
            let beside = open(harness, requests, None);
            let from = if in_main { WindowId::PRIMARY } else { beside };
            let was = harness.expect_control(from, "field");
            focus_window(was);
            harness.pump();
            let lower = open(harness, requests, Some(WindowId::PRIMARY));
            let upper = open(harness, requests, Some(lower));
            let [below, above] = [lower, upper].map(|id| harness.hwnd(id));
            // (Only if another came in front by itself meanwhile.)
            come_back(harness, above);
            assert_eq!(active_window(), above, "{case}: {}", who_has_what());
            requests.0.borrow().as_ref().expect("it was rendered").close(lower);
            // Not by the harness, which would handle what this posts.
            with_runtime(main, |runtime| {
                runtime.dispatch(Event::Command { id: CommandId::new("anything") })
            })
            .expect("it is free")
            .expect("it comes about");
            for hwnd in [below, above] {
                assert!(NativeHarness::window_exists(hwnd), "{case}: its message waits");
            }
            // SAFETY: a live window of this thread, and its message, before
            // the ones that wait.
            unsafe { SendMessageW(if lower_first { below } else { above }, WM_CLOSE, 0, 0) };
            harness.pump();
            for hwnd in [below, above] {
                assert!(!NativeHarness::window_exists(hwnd), "{case}: it went");
            }
            assert!(window_state(main).0, "{case}: the last is gone");
            come_back(harness, root_window(was));
            assert_eq!(focused_window(), was, "{case}: {}", who_has_what());
        });
    }
}

/// Catches: the keyboard taken from a dialog of the system's, on a thread of
/// its own, as the one of ours that it is over goes: it stays open.
#[test]
fn native_a_dialog_of_the_system_keeps_the_keyboard_as_ours_under_it_goes() {
    for foreign in [false, true] {
        with_field(|harness, requests, _| {
            let _other = foreign.then(OtherProgram::new);
            let case = format!("another program: {foreign}");
            let ours = open(harness, requests, Some(WindowId::PRIMARY));
            let over = harness.hwnd(ours);
            let system = SystemDialog::open(harness, over, true);
            system.wait_until_active(harness, over, &case);
            let had = focused_window();
            harness.request_close(ours);
            assert!(!NativeHarness::window_exists(over), "{case}: it went");
            // (Only if another came in front by itself meanwhile.)
            come_back(harness, system.hwnd);
            assert_eq!(active_window(), system.hwnd, "{case}: {}", who_has_what());
            assert_eq!(focused_window(), had, "{case}: {}", who_has_what());
            system.close(harness);
        });
    }
}

/// Catches: the person taken out of a window of ours that is over a message box
/// of another thread's, as the dialog of ours under that box goes: both stay.
#[test]
fn native_a_window_over_a_box_of_another_threads_keeps_the_keyboard() {
    for foreign in [false, true] {
        with_field(|harness, requests, _| {
            let _other = foreign.then(OtherProgram::new);
            let ours = open(harness, requests, Some(WindowId::PRIMARY));
            let over = harness.hwnd(ours);
            let system = SystemDialog::open(harness, over, false);
            let top = a_popup_over(system.hwnd);
            focus_window(top);
            harness.pump();
            assert_eq!(focused_window(), top, "{}", who_has_what());
            harness.request_close(ours);
            assert!(!NativeHarness::window_exists(over), "it went");
            // (Only if another came in front by itself meanwhile.)
            come_back(harness, top);
            assert_eq!(focused_window(), top, "another program: {foreign}: {}", who_has_what());
            assert!(destroy_window(top), "the one over it");
            system.close(harness);
        });
    }
}

/// A window over `owner`, which shows and takes the keyboard itself: none of
/// this crate's.
fn a_popup_over(owner: HWND) -> HWND {
    let edit = wide("EDIT");
    let (none, no_menu) = (std::ptr::null_mut(), std::ptr::null_mut());
    let style = WS_POPUP | WS_VISIBLE;
    // SAFETY: a class of the system's and a text that outlive the call; a live
    // owner.
    let hwnd = unsafe {
        let nothing = std::ptr::null();
        CreateWindowExW(
            0,
            edit.as_ptr(),
            nothing,
            style,
            9,
            9,
            60,
            20,
            owner,
            no_menu,
            none,
            nothing.cast(),
        )
    };
    assert!(!hwnd.is_null(), "a popup");
    hwnd
}

/// Passes the keyboard on to what had it, as the system's dialogs and other
/// toolkits do in their windows.
unsafe extern "system" fn passes_it_on(
    hwnd: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    field: usize,
) -> isize {
    // SAFETY: the message unchanged, to the next procedure of the chain.
    let answer = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if message == WM_SETFOCUS {
        focus_window(field as HWND);
    }
    answer
}

/// Who has the keyboard in a host's window as a dialog of ours opens there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Had {
    Ours,
    /// A field of the host's beside ours.
    TheHost,
    /// A popup over the host's window.
    ThePopup,
}

/// Catches: the same where the application is in a host's window, which
/// passes the keyboard on; the keyboard given to the application's field though
/// the host had it there or in a popup, or to that popup though ours had it;
/// and the person taken to the host's window though another dialog is still
/// over the application in it.
#[test]
fn native_a_dialog_in_a_hosts_window_gives_that_back() {
    let all = [
        (Had::Ours, false, false),
        (Had::TheHost, false, false),
        (Had::Ours, true, false),
        (Had::ThePopup, true, false),
        (Had::Ours, false, true),
    ];
    for (foreign, (who, popup, covered)) in
        [false, true].into_iter().flat_map(|foreign| all.map(|how| (foreign, how)))
    {
        let case = format!(
            "another program: {foreign}, had it: {who:?}, a popup of the host's: {popup}, another \
             dialog over ours: {covered}"
        );
        let host = TestWindow::new_top_level();
        let edit = wide("EDIT");
        // SAFETY: a class of the system's and a text that outlive the call, in
        // a live window.
        let theirs = unsafe {
            let (none, no_menu) = (std::ptr::null_mut(), std::ptr::null_mut());
            let (class, style) = (edit.as_ptr(), WS_CHILD | WS_VISIBLE);
            let nothing = std::ptr::null();
            CreateWindowExW(
                0,
                class,
                nothing,
                style,
                0,
                0,
                50,
                20,
                host.hwnd,
                no_menu,
                none,
                nothing.cast(),
            )
        };
        // (It goes with the host's window.)
        let popup = if popup { a_popup_over(host.hwnd) } else { std::ptr::null_mut() };
        let requests = Requests::default();
        let mut application = Application::new(
            Field::new(requests.clone()),
            Window::new("root", Size::new(200, 100)),
        );
        let _other = foreign.then(OtherProgram::new);
        nobody_came_yet();
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |root| {
                let ours = with_runtime(root.hwnd(), |runtime| {
                    let field = rustnative_core::NodeId::from_key("field");
                    runtime.renderer.registry.get(field).expect("the field").hwnd()
                })
                .expect("it is free");
                let settled = || {
                    let limit = Instant::now() + Duration::from_millis(80);
                    NativeHarness::pump_until(true, || Instant::now() >= limit);
                };
                let activate = |window: HWND| {
                    // SAFETY: a live window of this thread.
                    unsafe { SetActiveWindow(window) };
                    settled();
                };
                let close = |dialog: HWND| {
                    activate(dialog);
                    assert_eq!(active_window(), dialog, "{case}: {}", who_has_what());
                    // SAFETY: a live window, and plain values.
                    unsafe { PostMessageW(dialog, WM_CLOSE, 0, 0) };
                    settled();
                    assert!(!NativeHarness::window_exists(dialog), "{case}: it went");
                };
                let open = || {
                    let before = super::runtime::windows_beside(root.hwnd());
                    let window = Window::new("over", Size::new(300, 200));
                    let windows = requests.0.borrow().as_ref().expect("it was rendered").clone();
                    let field = Field::new(Requests::default());
                    windows.open(field, window, Some(WindowId::PRIMARY));
                    with_runtime(root.hwnd(), |runtime| {
                        runtime.dispatch(Event::Command { id: CommandId::new("anything") })
                    })
                    .expect("it is free")
                    .expect("the dialog opens");
                    settled();
                    let now = super::runtime::windows_beside(root.hwnd());
                    now.into_iter().find(|window| !before.contains(window)).expect("a dialog")
                };
                // The other window may have come in front as it was made.
                settled();
                activate(host.hwnd);
                let (had, inside) = match who {
                    Had::Ours => (ours, ours),
                    Had::TheHost => (theirs, theirs),
                    Had::ThePopup => (popup, ours),
                };
                // SAFETY: a live window of this thread, and a procedure that
                // outlives it.
                let passes =
                    unsafe { SetWindowSubclass(host.hwnd, Some(passes_it_on), 1, inside as usize) };
                assert_ne!(passes, 0);
                focus_window(had);
                settled();
                assert_eq!(focused_window(), had, "{case}: {}", who_has_what());
                let over = open();
                let second = covered.then(open);
                close(over);
                if let Some(second) = second {
                    assert_ne!(active_window(), host.hwnd, "{case}: {}", who_has_what());
                    close(second);
                }
                let state = who_has_what();
                let names = format!(
                    "host {:?}, its field {theirs:?}, its popup {popup:?}, ours {ours:?}",
                    host.hwnd
                );
                assert_eq!(focused_window(), had, "{case}: {state}; {names}");
                let active = if who == Had::ThePopup { popup } else { host.hwnd };
                assert_eq!(active_window(), active, "{case}: {state}; {names}");
            })
            .expect("it runs");
    }
}

/// Catches: a window of another thread's made the active one, as an
/// application in a host's window there closes its dialog, and the closing
/// held up until that thread has time. (Not judged with this program in front:
/// Windows itself may make the host's window the active one then.)
#[test]
fn native_a_dialog_in_another_threads_window_leaves_that_alone() {
    let _lock = super::harness::exclusive();
    let (host, _foreign) = (OtherProgram::new(), OtherProgram::new());
    let requests = Requests::default();
    let mut application =
        Application::new(Field::new(requests.clone()), Window::new("root", Size::new(200, 100)));
    let window = Window::new("over", Size::new(300, 200));
    application.open_window(Field::new(Requests::default()), window, Some(WindowId::PRIMARY));
    crate::WindowsPlatform::new()
        .embed(host.hwnd(), &mut application, |_| {
            let limit = Instant::now() + Duration::from_millis(150);
            NativeHarness::pump_until(true, || Instant::now() >= limit);
            // SAFETY: a live window; any handle value.
            let over = unsafe { GetWindow(host.hwnd(), GW_ENABLEDPOPUP) };
            assert!(!over.is_null() && over != host.hwnd(), "the dialog");
            // SAFETY: a live window of this thread.
            unsafe { SetActiveWindow(over) };
            assert_eq!(active_window(), over, "{}", who_has_what());
            let ours = [current_thread(), window_thread(host.hwnd())];
            let ours_in_front = ours.contains(&window_thread(in_front()));
            if !ours_in_front {
                host.fall_asleep();
            }
            // SAFETY: a live window of this thread; the message its button sends.
            unsafe { SendMessageW(over, WM_CLOSE, 0, 0) };
            assert!(!NativeHarness::window_exists(over), "it went");
            if ours_in_front {
                let (state, host) = (who_has_what(), host.hwnd());
                say(&format!("a dialog over another thread's {host:?} went, in front: {state}"));
                return;
            }
            assert!(host.is_asleep(), "it was not waited for");
            host.wake_up();
            assert_ne!(active_window(), host.hwnd(), "{}", who_has_what());
        })
        .expect("it runs");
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
            let second = if ours { Over::window(main, None) } else { Over::system(main) };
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
        let [first, second] = [(); 2].map(|()| Over::window(main, None));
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

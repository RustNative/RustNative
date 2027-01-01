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
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GW_ENABLEDPOPUP, GetForegroundWindow, GetWindow, MB_OK, MessageBoxW, PostMessageW, SW_MINIMIZE,
    SW_RESTORE, SetForegroundWindow, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_CHAR, WM_CLOSE,
    WM_ENABLE, WM_KEYDOWN,
};

use super::context::{root_window, with_runtime};
use super::harness::NativeHarness;
use super::input::sync_focus;
use super::test_support::{
    OtherProgram, TestWindow, behind_another_program, come_back, in_front, nobody_came_yet, say,
    who_has_what,
};
use super::util::{active_window, focus_window, focused_window, loword};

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
    /// What it does once as it hears of the second field, and the dialog that
    /// this is about.
    answer: Cell<Answer>,
    dialog: Cell<Option<WindowId>>,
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
            Event::FocusGained { target } if *target == NodeId::from_key("second") => {
                let windows = self.windows.as_ref().expect("it was rendered");
                match self.shared.answer.take() {
                    Answer::Nothing => {}
                    Answer::Opens => {
                        let window = Window::new("dialog", Size::new(300, 200));
                        windows.open(Self::with(Rc::default()), window, Some(WindowId::PRIMARY));
                    }
                    Answer::Closes => windows.close(self.shared.dialog.get().expect("a dialog")),
                    Answer::Asks => message_box(owner),
                }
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
    nobody_came_yet();
    focus_window(harness.expect_control(WindowId::PRIMARY, "second"));
    harness.pump();
    let main = harness.hwnd(WindowId::PRIMARY);
    come_back(&mut harness, main);
    shared.heard.borrow_mut().clear();
    test(&mut harness, &shared);
}

/// Whether another program's window is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Other {
    Not,
    /// As its window came, over this program's.
    Above,
    /// Right behind this program's window.
    Behind,
    /// The person went there and came back.
    Visited,
}

const OTHERS: [Other; 4] = [Other::Not, Other::Above, Other::Behind, Other::Visited];

impl Other {
    /// Has it there, with the person in this program and the keyboard in the
    /// second field: a new window may have taken both, where one is shown.
    fn program(self, harness: &mut NativeHarness, shared: &Shared) -> Option<OtherProgram> {
        let other = (self != Self::Not).then(OtherProgram::new)?;
        match self {
            Self::Behind => other.go_behind(harness.hwnd(WindowId::PRIMARY)),
            Self::Visited => other.come_in_front(harness),
            Self::Not | Self::Above => {}
        }
        harness.pump();
        come_back(harness, harness.hwnd(WindowId::PRIMARY));
        assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("second"), "{}", who_has_what());
        shared.heard.borrow_mut().clear();
        Some(other)
    }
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

/// What a component was told of the keyboard, in this order.
fn told(shared: &Shared) -> Vec<&'static str> {
    let second = NodeId::from_key("second");
    let heard = shared.heard.borrow();
    let told = |event: &Event| match event {
        Event::FocusLost { target } if *target == second => Some("lost"),
        Event::FocusGained { target } if *target == second => Some("gained"),
        Event::FocusLost { .. } | Event::FocusGained { .. } => Some("of another field"),
        _ => None,
    };
    heard.iter().filter_map(told).collect()
}

thread_local! {
    /// How often Windows made a window with [`counts_activations`] the active
    /// one.
    static ACTIVATED: Cell<usize> = const { Cell::new(0) };
}

unsafe extern "system" fn counts_activations(
    hwnd: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    _data: usize,
) -> isize {
    if message == WM_ACTIVATE && u32::from(loword(wparam)) != WA_INACTIVE {
        ACTIVATED.set(ACTIVATED.get() + 1);
    }
    // SAFETY: the message unchanged, to the next procedure of the chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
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

/// Closes what is over `owner`, and goes on until the person has come back to
/// `owner`: from another program too, if they went there with it open.
fn close(harness: &mut NativeHarness, by_host: bool, owner: HWND) {
    let elsewhere = behind_another_program();
    // SAFETY: a live window, or one that just closed; plain values.
    unsafe { PostMessageW(dialog(owner), WM_CLOSE, 0, 0) };
    NativeHarness::pump_until(by_host, || super::uia::reachable(owner).enabled);
    harness.pump();
    assert!(!elsewhere || behind_another_program(), "taken there: {}", who_has_what());
    come_back(harness, owner);
}

/// [`open`] for a dialog whose loop runs inside the key's callback, closed
/// again from outside; the same for every kind. Returns the window it was over.
fn opened_and_closed(by_host: bool, key: u16) -> HWND {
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
    owner as HWND
}

/// [`opened_and_closed`], until the window has the keyboard again: by itself,
/// or as the person comes back to it if another program came in front.
fn open_and_close(harness: &mut NativeHarness, by_host: bool, key: u16) {
    let owner = opened_and_closed(by_host, key);
    // One of another thread is gone only after the window can be used.
    NativeHarness::pump_until(by_host, || {
        root_window(focused_window()) == owner
            || dialog(owner).is_null() && behind_another_program()
    });
    harness.pump();
    come_back(harness, owner);
}

/// Catches: the keyboard on the window itself after a dialog, so that a
/// person starts again at the first field; nowhere at all, where another
/// program's window shows; and not where it was for a person who went to that
/// program and comes back. And a component told that the keyboard came to a
/// field it never left.
// U51k review 6; red on CI, where another program most likely has a window.
#[test]
fn native_the_keyboard_is_back_where_it_was_after_any_dialog() {
    for (what, key) in DIALOGS {
        for (by_host, other) in [false, true].into_iter().flat_map(|by| OTHERS.map(|o| (by, o))) {
            let case = format!("{what}, in a host's loop: {by_host}, another program: {other:?}");
            with_form(|harness, shared| {
                let program = other.program(harness, shared);
                let main = harness.hwnd(WindowId::PRIMARY);
                // SAFETY: a live window of this thread, and a procedure that
                // outlives it.
                let counts = unsafe { SetWindowSubclass(main, Some(counts_activations), 1, 0) };
                assert_ne!(counts, 0);
                ACTIVATED.set(0);
                if key == VK_F4 {
                    let at = focused_window();
                    harness.post(at, WM_KEYDOWN, usize::from(key), 0);
                } else {
                    open_and_close(harness, by_host, key);
                }
                // (Only if another came in front by itself meanwhile.)
                come_back(harness, main);
                let at = keyboard(harness, WindowId::PRIMARY);
                assert_eq!(at, Some("second"), "{case}: {}", who_has_what());
                if let Some(program) = &program {
                    program.come_in_front(harness);
                    assert_eq!(keyboard(harness, WindowId::PRIMARY), None, "{case}: not taken");
                    come_back(harness, main);
                }
                let at = keyboard(harness, WindowId::PRIMARY);
                assert_eq!(at, Some("second"), "{case}, and back: {}", who_has_what());
                let told = told(shared);
                let times = told.len().div_ceil(2).max(1);
                assert_eq!(
                    told,
                    ["lost", "gained"].repeat(times),
                    "{case}: told in turn: {}",
                    who_has_what()
                );
                // A window that was never left has it back as it is enabled.
                let most = ACTIVATED.get() + usize::from(key == VK_F4);
                let state = who_has_what();
                assert!(times <= most, "{case}: told {times} times, {most} at most: {state}");
                if in_front().is_null() {
                    // Nobody comes or goes by themselves here.
                    let times_left = 1 + usize::from(program.is_some());
                    assert_eq!(times, times_left, "{case}: told as often as left: {state}");
                }
                harness.post(focused_window(), WM_CHAR, usize::from(b'a'), 0);
                let heard = shared.heard.borrow();
                let typed = |event: &Event| matches!(event, Event::TextChanged { .. });
                assert!(heard.iter().any(typed), "{case}: typed there: {heard:?}");
            });
        }
    }
}

/// Not a test that can be red: it says, past what the runner captures, where
/// the keyboard is after each dialog on a desktop that is shown, with this
/// program in front if Windows allows that, and before anybody helps. The
/// other tests cannot know: where no desktop is shown, no program is in front.
// `FIXED.md`, "The keyboard was nowhere after a dialog of ours", has what it said.
#[test]
fn native_says_where_the_keyboard_is_after_a_dialog_on_a_shown_desktop() {
    let say = |what: &str| say(&format!("keyboard after a dialog: {what}"));
    let (_, ci) = super::harness::where_the_tests_run();
    for (behind, (what, key)) in [false, true].into_iter().flat_map(|b| DIALOGS.map(|d| (b, d))) {
        let mut shown = true;
        with_form(|harness, shared| {
            let main = harness.hwnd(WindowId::PRIMARY);
            let other = behind.then(OtherProgram::new);
            if let Some(other) = &other {
                other.go_behind(main);
            }
            if ci {
                // Nobody is at that desktop to have their window taken away.
                // SAFETY: a live window of this thread.
                unsafe { SetForegroundWindow(main) };
            }
            harness.pump();
            let in_front = || {
                // SAFETY: no arguments.
                let front = unsafe { GetForegroundWindow() };
                match front {
                    _ if front.is_null() => "nobody",
                    _ if front == main => "this program",
                    _ => "another program",
                }
            };
            shown = in_front() != "nobody";
            if !shown {
                return;
            }
            let before = format!("before, {} is in front, {}", in_front(), who_has_what());
            shared.heard.borrow_mut().clear();
            if keyboard(harness, WindowId::PRIMARY) != Some("second") {
                say(&format!("{what}: not measured, the keyboard was not there: {before}"));
                return;
            }
            if key == VK_F4 {
                harness.post(focused_window(), WM_KEYDOWN, usize::from(key), 0);
            } else {
                opened_and_closed(false, key);
            }
            for _ in 0..30 {
                harness.pump();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            say(&format!(
                "{what}, another program's window right behind: {behind}: {before}; after, {} is \
                 in front, {}, which is the field {:?}; told {:?}",
                in_front(),
                who_has_what(),
                keyboard(harness, WindowId::PRIMARY),
                told(shared)
            ));
        });
        if !shown {
            say("NOTHING WAS MEASURED: no program is in front on a desktop that is not shown");
            return;
        }
    }
}

/// What the component does as it hears that the keyboard is in the second
/// field again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Answer {
    #[default]
    Nothing,
    /// Opens a window over its own.
    Opens,
    /// Closes the dialog that is closing.
    Closes,
    /// Shows a message box, whose loop runs inside the answer.
    Asks,
}

/// Has the component told of the keyboard before the activation returns, as
/// any loop that runs in there does.
unsafe extern "system" fn tells_at_once(
    hwnd: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    _data: usize,
) -> isize {
    super::message_loop::guarded(
        "test subclass",
        hwnd,
        || 0,
        || {
            // SAFETY: the message unchanged, to the next procedure of the chain.
            let answer = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
            if message == WM_ACTIVATE && u32::from(loword(wparam)) != WA_INACTIVE {
                with_runtime(hwnd, sync_focus).expect("nothing is borrowed");
            }
            answer
        },
    )
}

/// Catches: the window made the active one while something is borrowed, and a
/// component that opens or closes a window as it hears of that, with the
/// dialog still there, harming the closing under way.
#[test]
fn native_a_component_may_answer_while_the_dialog_still_closes() {
    for answer in [Answer::Opens, Answer::Closes, Answer::Asks] {
        for other in [Other::Not, Other::Behind] {
            let case = format!("{answer:?}, another program: {other:?}");
            with_form(|harness, shared| {
                let _program = other.program(harness, shared);
                let main = harness.hwnd(WindowId::PRIMARY);
                open(false, VK_F1);
                harness.pump();
                let first =
                    harness.live_window_ids().into_iter().find(|id| *id != WindowId::PRIMARY);
                let first = first.expect("the dialog");
                let gone = harness.hwnd(first);
                // SAFETY: a live window of this thread, and a procedure that
                // outlives it.
                let tells = unsafe { SetWindowSubclass(main, Some(tells_at_once), 1, 0) };
                assert_ne!(tells, 0);
                shared.dialog.set(Some(first));
                shared.answer.set(answer);
                let closer = (answer == Answer::Asks).then(|| {
                    let (owner, first) = (main as usize, gone as usize);
                    std::thread::spawn(move || {
                        for _ in 0..4_000 {
                            let over = dialog(owner as HWND);
                            if !over.is_null() && over as usize != first {
                                // SAFETY: a live window, or one that just closed.
                                unsafe { PostMessageW(over, WM_CLOSE, 0, 0) };
                                return true;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        false
                    })
                });
                harness.request_close(first);
                assert_eq!(shared.answer.get(), Answer::Nothing, "{case}: it answered");
                if let Some(closer) = closer {
                    assert!(closer.join().expect("the closer"), "{case}: it asked");
                }
                assert!(!NativeHarness::window_exists(gone), "{case}: the dialog went");
                let left = harness.live_window_ids();
                if answer == Answer::Opens {
                    let second = left.into_iter().find(|id| *id != WindowId::PRIMARY);
                    let second = second.expect("the other dialog");
                    let over = harness.hwnd(second);
                    // (Only if another came in front by itself meanwhile.)
                    come_back(harness, over);
                    assert_eq!(active_window(), over, "{case}: {}", who_has_what());
                    assert!(!super::uia::reachable(main).enabled, "{case}: behind it");
                    harness.request_close(second);
                } else {
                    assert_eq!(left, [WindowId::PRIMARY], "{case}");
                }
                if answer == Answer::Asks {
                    // Windows leaves nobody active after a message box that
                    // opens while a window is made the active one (`OWED.md`).
                    activate(main);
                    harness.pump();
                }
                come_back(harness, main);
                let at = keyboard(harness, WindowId::PRIMARY);
                assert_eq!(at, Some("second"), "{case}: {}", who_has_what());
                let told = told(shared);
                assert_eq!(told, ["lost", "gained"].repeat(told.len().div_ceil(2)), "{case}");
                assert_eq!(harness.error_for(WindowId::PRIMARY), None, "{case}");
            });
        }
    }
}

/// Catches: one remembered control for all windows, which a second dialog
/// over the first overwrites.
#[test]
fn native_a_dialog_over_a_dialog_gives_the_keyboard_back_in_each() {
    for other in OTHERS {
        with_form(|harness, shared| {
            let program = other.program(harness, shared);
            let main = harness.hwnd(WindowId::PRIMARY);
            open(false, VK_F1);
            harness.pump();
            let over = harness.live_window_ids().into_iter().find(|id| *id != WindowId::PRIMARY);
            let over = over.expect("the dialog");
            focus_window(harness.expect_control(over, "third"));
            harness.pump();
            for key in [VK_F2, VK_F3] {
                open_and_close(harness, false, key);
                let at = keyboard(harness, over);
                let state = who_has_what();
                assert_eq!(at, Some("third"), "in the dialog, another program: {other:?}: {state}");
            }
            if let Some(program) = program.as_ref().filter(|_| other == Other::Visited) {
                program.come_in_front(harness);
            }
            close(harness, false, main);
            let at = keyboard(harness, WindowId::PRIMARY);
            assert_eq!(
                at,
                Some("second"),
                "in the window, another program: {other:?}: {}",
                who_has_what()
            );
        });
    }
}

/// Catches: the keyboard given to a control that can no longer use it, and a
/// place for Tab other than after the same loss without a dialog.
#[test]
fn native_a_control_lost_during_a_dialog_leaves_what_it_leaves_without_one() {
    for (command, lost) in LOST {
        let next = |dialog_open: bool, other: Other| {
            let mut next = None;
            let case = format!("{lost:?}, dialog: {dialog_open}, another program: {other:?}");
            with_form(|harness, shared| {
                let program = other.program(harness, shared);
                let main = harness.hwnd(WindowId::PRIMARY);
                if dialog_open {
                    open(false, VK_F1);
                    harness.pump();
                }
                harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                    runtime.dispatch(Event::Command { id: command }).expect("it renders");
                });
                harness.pump();
                if let Some(program) = program.as_ref().filter(|_| other == Other::Visited) {
                    program.come_in_front(harness);
                }
                if dialog_open {
                    close(harness, false, main);
                }
                assert_eq!(focused_window(), main, "{case}: {}", who_has_what());
                assert_eq!(gained(shared), [""; 0], "{case}: {}", who_has_what());
                harness.press_key(WindowId::PRIMARY, u32::from(VK_TAB));
                next = keyboard(harness, WindowId::PRIMARY);
            });
            next
        };
        let without = next(false, Other::Not);
        for other in OTHERS {
            assert_eq!(next(true, other), without, "{lost:?}, another program: {other:?}");
        }
        if lost == Second::Gone {
            assert_eq!(without, Some("third"), "its neighbour");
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
        let at = keyboard(harness, WindowId::PRIMARY);
        assert_eq!(at, Some("second"), "come back to: {}", who_has_what());
        assert_eq!(gained(shared), ["second"], "told once");
    });
}

/// Ends a message in a window that is disabled and was not told so yet, as the
/// loop does while a dialog of another thread opens.
unsafe extern "system" fn ends_a_message_first(
    hwnd: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    _data: usize,
) -> isize {
    if message == WM_ENABLE && wparam == 0 {
        with_runtime(hwnd, sync_focus).expect("it is free");
    }
    // SAFETY: the message unchanged, to the next procedure of the chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Catches: the field forgotten where a message ends between a dialog of
/// another thread disabling the window and the window being told: the keyboard
/// was taken for an accessibility client's doing. The place overwritten by such
/// a client, and the keyboard given to a field that can no longer have it.
// Found in the trace of two tests that were red now and then.
#[test]
fn native_a_message_that_ends_as_a_dialog_opens_leaves_the_keyboard_its_place() {
    let kinds = LOST.map(|(command, _)| Some(command));
    for lost in [None].into_iter().chain(kinds) {
        for before in ["second", "third", ""] {
            let case = format!("{lost:?}, before: {before:?}");
            with_form(|harness, shared| {
                let main = harness.hwnd(WindowId::PRIMARY);
                let other = TestWindow::new_top_level();
                // SAFETY: a live window of this thread, and a procedure that
                // outlives it.
                let ends = unsafe { SetWindowSubclass(main, Some(ends_a_message_first), 1, 0) };
                assert_ne!(ends, 0);
                // Nothing is remembered of the other window's opening.
                activate(main);
                harness.pump();
                assert_eq!(keyboard(harness, WindowId::PRIMARY), Some("second"), "{case}");
                harness.with_runtime(WindowId::PRIMARY, |runtime| {
                    assert!(runtime.input.kept.is_none(), "{case}");
                });
                if before.is_empty() {
                    focus_window(main);
                    harness.pump();
                } else {
                    // The component is not told of the third yet.
                    focus_window(harness.expect_control(WindowId::PRIMARY, before));
                }
                shared.heard.borrow_mut().clear();
                enable(main, false);
                assert_ne!(root_window(focused_window()), main, "{case}: behind the dialog");
                activate(other.hwnd);
                harness.pump();
                if let Some(id) = lost {
                    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                        runtime.dispatch(Event::Command { id }).expect("it renders");
                    });
                }
                // As an accessibility client can.
                activate(main);
                assert_eq!(focused_window(), main, "{case}: on the window itself");
                harness.post(main, WM_KEYDOWN, usize::from(b'A'), 0);
                assert_ne!(focused_window(), main, "{case}: taken from it again");
                activate(other.hwnd);
                harness.pump();
                enable(main, true);
                activate(main);
                harness.pump();
                let gone = before == "second" && lost.is_some();
                let right = Some(before).filter(|field| !field.is_empty() && !gone);
                assert_eq!(keyboard(harness, WindowId::PRIMARY), right, "{case}");
                assert_eq!(gained(shared), Vec::from_iter(right), "{case}: told once");
            });
        }
    }
}

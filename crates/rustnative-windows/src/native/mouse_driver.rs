//! What a mouse does to a control of ours, for the shared suites: the messages
//! Windows sends for it, to the control's own window. The mouse itself stays
//! where it is.

use std::fmt;

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP};

use super::harness::NativeHarness;
use super::input_integration::client_point;
use super::test_support::who_has_what;

/// Who had the mouse, and which window had what.
struct Met {
    mouse: HWND,
    others: String,
}

impl Met {
    fn now() -> Self {
        // SAFETY: no arguments.
        Self { mouse: unsafe { GetCapture() }, others: who_has_what() }
    }
}

impl fmt::Display for Met {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the mouse {:?}, {}", self.mouse, self.others)
    }
}

/// What a press met once the control had handled it, and what its release met
/// just before the control was given it.
pub(super) struct Press {
    control: HWND,
    pressed: Option<Met>,
    released: Option<Met>,
}

impl Press {
    /// Whether Windows took the mouse from the control in between, as it does
    /// when another window comes to the front. A control gives no click then.
    fn taken_back(&self) -> bool {
        let had_it = |met: &Option<Met>| met.as_ref().map(|met| met.mouse == self.control);
        had_it(&self.pressed) == Some(true) && had_it(&self.released) == Some(false)
    }
}

impl fmt::Display for Press {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let met = |met: &Option<Met>| met.as_ref().map_or("never".to_owned(), Met::to_string);
        let (pressed, released) = (met(&self.pressed), met(&self.released));
        write!(f, "{:?} pressed: {pressed}; released: {released}", self.control)
    }
}

/// The `messages` of one press, all in the queue before any is handled: a move
/// of the real mouse comes after them then, and cannot take the press away, or
/// what is dragged elsewhere, in between.
pub(super) fn press(
    harness: &mut NativeHarness,
    control: HWND,
    messages: &[(u32, WPARAM, LPARAM)],
) -> Press {
    for &(message, wparam, lparam) in messages {
        // SAFETY: a live window of this thread; no mouse message carries a
        // pointer.
        let posted = unsafe { PostMessageW(control, message, wparam, lparam) };
        assert!(posted != 0, "message {message:#x} is in the queue");
    }
    let mut press = Press { control, pressed: None, released: None };
    harness.pump_seeing(|message, handled| {
        if message.hwnd == control {
            match (message.message, handled) {
                (WM_LBUTTONDOWN, true) => press.pressed = Some(Met::now()),
                (WM_LBUTTONUP, false) => press.released = Some(Met::now()),
                _ => {}
            }
        }
    });
    press
}

/// A click at (`x`, `y`) of `control`. A press that Windows itself took back
/// is made once more, and once only; one that the control had whole is not,
/// whatever came of it.
pub(super) fn click(harness: &mut NativeHarness, control: HWND, x: i32, y: i32) -> Press {
    let at = client_point(x, y);
    let messages = [(WM_LBUTTONDOWN, 1, at), (WM_LBUTTONUP, 0, at)];
    let first = press(harness, control, &messages);
    if !first.taken_back() {
        return first;
    }
    eprintln!("Windows took a press back, so it is made once more: {first}");
    press(harness, control, &messages)
}

mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use rustnative_core::{Application, Component, Control, Event, Node, Size, Window, WindowId};
    use windows_sys::Win32::Foundation::LRESULT;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendNotifyMessageW, WM_CANCELMODE, WM_MOUSEMOVE,
    };

    use super::*;

    /// A radio button that is on once it was chosen.
    struct Choice(Rc<Cell<bool>>);

    impl Component for Choice {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self(Rc::default())
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            let radio = Control::Radio { label: "Choose".to_owned(), selected: self.0.get() };
            Node::column("root", [Node::control("radio", radio)])
        }
        fn update(&mut self, event: Event) {
            if let Event::Toggled { on, .. } = event {
                self.0.set(on);
            }
        }
    }

    /// What happens to a press once the control has handled it.
    #[derive(Clone, Copy, PartialEq)]
    enum Then {
        /// The real mouse is seen to move, elsewhere in the window.
        Moves,
        /// Windows takes the mouse away.
        Taken,
        /// The control has all of it, and does nothing.
        Ignored,
    }

    thread_local! {
        /// What happens, to how many presses yet, and how many there were.
        static PLAN: Cell<(Then, u32, u32)> = const { Cell::new((Then::Moves, 0, 0)) };
    }

    unsafe extern "system" fn planned(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        crate::native::message_loop::guarded(
            "test subclass",
            hwnd,
            // SAFETY: passes on what this procedure was called with.
            || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) },
            || {
                let (then, left, presses) = PLAN.get();
                if message == WM_LBUTTONUP && then == Then::Ignored {
                    // SAFETY: no arguments; this thread's own capture.
                    unsafe { ReleaseCapture() };
                    return 0;
                }
                // SAFETY: as above.
                let answer = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
                if message == WM_LBUTTONDOWN {
                    PLAN.set((then, left.saturating_sub(1), presses + 1));
                    if left > 0 {
                        happens(then, hwnd);
                    }
                }
                answer
            },
        )
    }

    fn happens(then: Then, hwnd: HWND) {
        match then {
            Then::Moves => {
                // SAFETY: a live window of this thread, and plain values.
                unsafe { PostMessageW(hwnd, WM_MOUSEMOVE, 1, client_point(-5, -5)) };
            }
            // From outside, so that it is there as the next message is taken.
            Then::Taken => {
                let hwnd = hwnd as usize;
                let sent = std::thread::spawn(move || {
                    // SAFETY: a live window, and a message without arguments.
                    unsafe { SendNotifyMessageW(hwnd as HWND, WM_CANCELMODE, 0, 0) }
                });
                assert_ne!(sent.join().expect("it was sent"), 0);
            }
            Then::Ignored => {}
        }
    }

    /// Whether a click turned the radio button on where `then` happens to its
    /// first `times` presses, how many presses it had, and what the last met.
    fn clicked(then: Then, times: u32) -> (bool, u32, Press) {
        let on = Rc::new(Cell::new(false));
        let window = Window::new("choice", Size::new(240, 120));
        let mut application = Application::new(Choice(on.clone()), window);
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let radio = harness.expect_control(WindowId::PRIMARY, "radio");
        PLAN.set((then, times, 0));
        // SAFETY: a live window of this thread, and a procedure of the
        // signature asked for, which goes with the window.
        assert_ne!(unsafe { SetWindowSubclass(radio, Some(planned), 1, 0) }, 0);
        let press = click(&mut harness, radio, 8, 8);
        (on.get(), PLAN.get().2, press)
    }

    // CI's Windows job 163974205111: a radio button did not change by one
    // click of the shared read-only suite.
    #[test]
    fn a_move_of_the_real_mouse_takes_no_press_of_the_suites_away() {
        let (on, presses, press) = clicked(Then::Moves, 1);
        assert!(on, "{press}");
        assert_eq!(presses, 1);
    }

    #[test]
    fn a_press_that_windows_took_back_is_made_once_more_and_no_oftener() {
        let (on, presses, press) = clicked(Then::Taken, 1);
        assert_eq!((on, presses), (true, 2), "{press}");
        let (on, presses, press) = clicked(Then::Taken, 2);
        assert_eq!((on, presses), (false, 2), "{press}");
        assert!(press.taken_back(), "and says so: {press}");
    }

    #[test]
    fn a_control_that_ignores_a_whole_click_is_not_clicked_again() {
        let (on, presses, press) = clicked(Then::Ignored, 0);
        assert_eq!((on, presses), (false, 1), "{press}");
        assert!(!press.taken_back(), "{press}");
    }
}

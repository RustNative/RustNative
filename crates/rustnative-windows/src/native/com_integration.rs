//! What becomes of a call into an object of the window's thread, as what ran
//! there ends.
//!
//! A client's questions to UI Automation are such calls: they wait in the
//! queue of the thread's own COM window until it is pumped. One that was lost
//! there left every later window of the thread without its providers.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Component, Event, Lifecycle, Node,
    Platform as _, Size, Window,
};
use windows::Win32::Foundation::{E_INVALIDARG, LRESULT};
use windows::Win32::System::Com::IPersist;
use windows::core::{AgileReference, GUID, Result as ComResult};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowExW, FindWindowW, IsWindow, MSG, PM_NOREMOVE, PM_REMOVE,
    PeekMessageW, PostMessageW, PostThreadMessageW, WM_APP, WM_CLOSE,
};

use super::harness::{NativeHarness, com_window, exclusive};
use super::uia::UIA_E_ELEMENTNOTAVAILABLE;
use crate::ffi::Apartment;

const ANSWER: GUID = GUID::from_u128(0x6f2c_41d8_9b1e_4c53_8a07_31d5_e2f4_90ab);
/// Far more than an answer takes, and never waited for in full unless it is
/// lost.
const LONG: Duration = Duration::from_secs(20);

#[allow(
    clippy::ref_as_ptr,
    clippy::inline_always,
    reason = "`windows::core::implement` generates this module's COM plumbing"
)]
mod object {
    use windows::Win32::System::Com::{IPersist, IPersist_Impl};
    use windows::core::{GUID, Result};

    use crate::native::message_loop::guarded_com;

    /// An object of one thread: a call from another one goes through the
    /// queue of this one.
    #[windows::core::implement(IPersist, Agile = false)]
    pub(super) struct Here;

    impl IPersist_Impl for Here_Impl {
        fn GetClassID(&self) -> Result<GUID> {
            // Of no window, and it cannot panic.
            guarded_com("IPersist::GetClassID", 0, || Ok(super::ANSWER))
        }
    }
}

/// Another thread's call into an object of this one, which waits in this
/// thread's queue as this returns.
fn a_call_that_waits() -> Receiver<ComResult<GUID>> {
    let here: IPersist = object::Here.into();
    let here = AgileReference::new(&here).expect("a reference for another thread");
    let (ready, resolved) = channel();
    let (answer, answers) = channel();
    std::thread::spawn(move || {
        let _com = Apartment::any().expect("COM on the caller's thread");
        let here = here.resolve().expect("the object, seen from another thread");
        ready.send(()).expect("somebody waits for it");
        // SAFETY: a live object, called through its proxy.
        drop(answer.send(unsafe { here.GetClassID() }));
    });
    let window = com_window().expect("COM is on this thread");
    let begun = Instant::now();
    let mut message = MSG::default();
    // What resolving it asks of this thread is answered; the call is not.
    while resolved.try_recv().is_err() {
        assert!(begun.elapsed() < LONG, "the caller never had the object");
        // SAFETY: a writable message, from a window of this thread's own.
        unsafe {
            if PeekMessageW(&raw mut message, window, 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&raw const message);
            }
        }
        std::thread::yield_now();
    }
    // SAFETY: as above; the message stays where it is.
    while unsafe { PeekMessageW(&raw mut message, window, 0, 0, PM_NOREMOVE) } == 0 {
        assert!(begun.elapsed() < LONG, "the call never came");
        std::thread::yield_now();
    }
    answers
}

struct Still;

impl Component for Still {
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
        Node::label("only", "")
    }
    fn update(&mut self, _: Event) {}
}

// The harness threw such a call away with the rest of the queue, and the
// windows of the next ones on its thread had no providers. What is not COM's
// goes as before: nothing is to run once the harness is over.
#[test]
fn a_call_that_waits_as_a_harness_ends_is_answered_and_nothing_else_is() {
    let other = super::test_support::TestWindow::new();
    let mut application = Application::new(Still, Window::new("harness", Size::new(200, 100)));
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let left = a_call_that_waits();
    // SAFETY: a live window of this thread, which would be gone if it had this.
    assert_ne!(unsafe { PostMessageW(other.hwnd, WM_CLOSE, 0, 0) }, 0);
    drop(harness);
    // SAFETY: any value may be asked about.
    assert_ne!(unsafe { IsWindow(other.hwnd) }, 0, "what was another's was dispatched");
    let answer = left.recv_timeout(LONG).expect("an answer");
    assert_eq!(answer.expect("the object was still there"), ANSWER);
}

// A question that comes once a harness is over is not for it to answer, and
// was lost with COM.
#[test]
fn com_is_on_the_thread_of_a_test_until_the_thread_ends() {
    for _ in 0..2 {
        let mut application = Application::new(Still, Window::new("harness", Size::new(200, 100)));
        // SAFETY: `application` outlives the harness.
        drop(unsafe { NativeHarness::attach(&mut application) });
        assert!(com_window().is_some(), "the harness took COM along");
    }
}

// The next harness on the thread waits for its turn, and whoever has the turn
// may wait for the client that asks: both stood until the client gave up.
#[test]
fn a_call_is_answered_while_its_thread_waits_for_its_turn_and_nothing_else_is() {
    let mut application = Application::new(Still, Window::new("harness", Size::new(200, 100)));
    // SAFETY: `application` outlives the harness.
    drop(unsafe { NativeHarness::attach(&mut application) });
    let (taken, turn) = channel();
    let (client, asks) = channel::<Receiver<ComResult<GUID>>>();
    let other = std::thread::spawn(move || {
        let _exclusive = exclusive();
        taken.send(()).expect("somebody waits for it");
        asks.recv().expect("the call").recv_timeout(LONG)
    });
    turn.recv().expect("the other's turn");
    client.send(a_call_that_waits()).expect("somebody waits for it");
    // SAFETY: plain values, for this thread's own queue, which it has.
    assert_ne!(unsafe { PostThreadMessageW(super::context::current_thread(), WM_APP, 0, 0) }, 0);
    let _exclusive = exclusive();
    let mut message = MSG::default();
    // SAFETY: a writable message.
    let left =
        unsafe { PeekMessageW(&raw mut message, std::ptr::null_mut(), WM_APP, WM_APP, PM_REMOVE) };
    assert_ne!(left, 0, "what is not COM's was taken from the queue");
    let answer = other.join().expect("the other thread").expect("an answer in its turn");
    assert_eq!(answer.expect("the object was still there"), ANSWER);
}

/// Has its providers refused so many times as it hears of its end.
struct Refused(usize);

impl Component for Refused {
    type Props = usize;
    type Message = ();
    fn new(times: usize) -> Self {
        Self(times)
    }
    fn props(&self) -> &usize {
        &self.0
    }
    fn set_props(&mut self, times: usize) {
        self.0 = times;
    }
    fn view(&self) -> Node {
        Node::label("only", "on the screen")
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Label).name(OURS))
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Lifecycle(Lifecycle::Terminating)) {
            // That of a question whose client is gone.
            super::uia::tell_refused(LRESULT(UIA_E_ELEMENTNOTAVAILABLE.0 as isize));
            for _ in 0..self.0 {
                super::uia::tell_refused(LRESULT(E_INVALIDARG.0 as isize));
            }
        }
    }
}

const OURS: &str = "a name of ours";

/// A whole run of a window called `title`, which a client asks for the name
/// of what is in it, again and again until it closes. The first answer, and
/// what the run told.
fn a_run_with_a_client(title: &str, refused: usize) -> (String, Vec<String>) {
    let class = crate::ffi::wide_string(super::WINDOW_CLASS_NAME);
    let wide = crate::ffi::wide_string(title);
    let person = std::thread::spawn(move || {
        super::uia_integration::client(|automation| {
            let begun = Instant::now();
            let (window, label) = loop {
                assert!(begun.elapsed() < LONG, "no window of the run's");
                // SAFETY: two strings that outlive the calls, and any window.
                let found = unsafe {
                    let window = FindWindowW(class.as_ptr(), wide.as_ptr());
                    let none = std::ptr::null();
                    (window, FindWindowExW(window, std::ptr::null_mut(), none, none))
                };
                if !found.0.is_null() && !found.1.is_null() {
                    break found;
                }
                std::thread::yield_now();
            };
            // SAFETY: windows that were just there, and elements of them.
            let ask = || unsafe {
                automation
                    .ElementFromHandle(windows::Win32::Foundation::HWND(label.cast()))?
                    .CurrentName()
            };
            let first = ask().expect("the name of what is in the window");
            // SAFETY: the window of a run that nobody else closes.
            unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
            while ask().is_ok() && begun.elapsed() < LONG {}
            first.to_string()
        })
    });
    super::win32::failures();
    let application = Application::new(Refused(refused), Window::new(title, Size::new(200, 100)));
    crate::WindowsPlatform::new().run(application).expect("the run");
    (person.join().expect("the client's thread"), super::win32::failures())
}

// What the documentation of `WindowsPlatform` says of more than one run, with
// a client that asks as each of them ends.
#[test]
fn each_run_on_a_thread_of_its_own_has_our_descriptions_and_tells_nothing() {
    let _exclusive = exclusive();
    for title in ["the first of two runs", "the second of two runs"] {
        let run = std::thread::spawn(move || a_run_with_a_client(title, 0));
        let (name, told) = run.join().expect("the run's thread");
        assert_eq!((name.as_str(), told), (OURS, Vec::new()), "{title}");
    }
}

// A provider that Windows refused was refused in silence: the control was
// there, and a screen reader had nothing of the application's.
#[test]
fn a_run_tells_once_that_windows_refuses_its_descriptions() {
    let _exclusive = exclusive();
    std::thread::spawn(|| {
        for title in ["a run that is refused", "another one that is"] {
            let (_, told) = a_run_with_a_client(title, 3);
            let [line] = told.as_slice() else { panic!("not once: {told:#?}") };
            assert!(line.contains("run it on a thread of its own"), "{line}");
            assert!(!line.contains(title) && !line.contains(OURS), "the application's: {line}");
        }
    })
    .join()
    .expect("the thread of both runs");
}

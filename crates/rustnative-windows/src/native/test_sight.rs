//! What is seen of a test's windows: Windows decides that by what else is on
//! the desktop, which is a person's or CI's and not the test's.

use std::cell::Cell;
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::System::StationsAndDesktops::GetThreadDesktop;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, EnumThreadWindows, GA_PARENT, GetClassNameW, GetForegroundWindow,
    GetWindowThreadProcessId, HTTRANSPARENT, SendMessageW, WM_NCHITTEST, WS_EX_NOACTIVATE,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE, WindowFromPoint,
};

use super::context::{ancestor, window_state};
use super::input::pointer::deepest_child_at;

/// What a window answers that lets the mouse through.
const LETS_THROUGH: isize = HTTRANSPARENT as isize;

thread_local! {
    /// Whether what covers this thread's windows counts, as for a person.
    pub(crate) static COVERS_COUNT: Cell<bool> = const { Cell::new(false) };
}

/// A window over `rect` of the screen, in front of all, that is not this
/// thread's, as another program's is.
pub(crate) struct Cover(Option<(Sender<()>, JoinHandle<()>)>);

impl Cover {
    pub(crate) fn new(rect: RECT) -> Self {
        let (end, ended) = channel::<()>();
        let (tell, told) = channel();
        let thread = std::thread::spawn(move || {
            let class = super::util::wide("STATIC");
            // SAFETY: a class of the system's, whose name outlives the call,
            // and plain values. The window goes with this thread.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                    class.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP | WS_VISIBLE,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    super::util::module_instance(),
                    std::ptr::null(),
                )
            };
            tell.send(!hwnd.is_null()).expect("the test waits");
            assert!(ended.recv().is_err(), "until the other end is dropped");
        });
        assert_eq!(told.recv(), Ok(true), "a window of another thread");
        Self(Some((end, thread)))
    }
}

impl Drop for Cover {
    fn drop(&mut self) {
        if let Some((end, thread)) = self.0.take() {
            drop(end);
            let went_on = thread.join().is_ok();
            assert!(went_on || std::thread::panicking(), "the other thread");
        }
    }
}

/// What `WindowFromPoint` answers where `deepest` is the innermost window of
/// `top` there: not what is in a disabled window, nor a disabled control or
/// one that lets the mouse through, as a label does, but what that is in.
/// (Windows answers a sibling behind such a one first, if one is there. No
/// test needs that.)
fn as_windows_answers(top: HWND, deepest: HWND) -> HWND {
    if !window_state(top).0 {
        return top;
    }
    let outward = |hwnd: &HWND| (*hwnd != top).then(|| ancestor(*hwnd, GA_PARENT));
    let disabled =
        std::iter::successors(Some(deepest), outward).filter(|hwnd| !window_state(*hwnd).0).last();
    let mut answer = disabled.map_or(deepest, |hwnd| ancestor(hwnd, GA_PARENT));
    // SAFETY: a window of this thread, and plain values.
    while answer != top && unsafe { SendMessageW(answer, WM_NCHITTEST, 0, 0) } == LETS_THROUGH {
        answer = ancestor(answer, GA_PARENT);
    }
    answer
}

/// `seen`, which Windows says is seen at `point` of the screen; but where that
/// is not this thread's, what this thread has there under it, if anything.
/// Windows opens a test's window behind those of the program that is in use,
/// as one may be on CI's runner. A test that sets [`COVERS_COUNT`] gets `seen`.
pub(crate) fn unless_covered(seen: HWND, point: POINT) -> HWND {
    unsafe extern "system" fn first(hwnd: HWND, search: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: the pointer handed to `EnumThreadWindows` below, which
        // calls this before it returns; nothing else uses it meanwhile.
        let (point, found) = unsafe { &mut *(search as *mut (POINT, HWND)) };
        let inside = super::util::window_rect(hwnd).is_some_and(|rect| {
            (rect.left..rect.right).contains(&point.x) && (rect.top..rect.bottom).contains(&point.y)
        });
        if inside && window_state(hwnd).1 {
            *found = as_windows_answers(hwnd, deepest_child_at(hwnd, *point));
        }
        i32::from(found.is_null())
    }

    if COVERS_COUNT.get() {
        return seen;
    }
    let mut search: (POINT, HWND) = (point, std::ptr::null_mut());
    // SAFETY: any handle value, and no process asked for; `first` is given
    // `search`, which outlives the call. That says only whether it was
    // stopped.
    unsafe {
        let thread = GetCurrentThreadId();
        if GetWindowThreadProcessId(seen, std::ptr::null_mut()) == thread {
            return seen;
        }
        EnumThreadWindows(thread, Some(first), (&raw mut search) as LPARAM);
    }
    if search.1.is_null() { seen } else { search.1 }
}

/// A window for the message of an assertion: its class and whose it is, and no
/// more, as the title of another program's may be a person's.
pub(crate) fn told(hwnd: HWND) -> String {
    let mut name = [0_u16; 64];
    // SAFETY: any handle value, and a buffer of the length passed.
    let (length, thread, ours) = unsafe {
        let length = GetClassNameW(hwnd, name.as_mut_ptr(), 64);
        let thread = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
        (usize::try_from(length).unwrap_or(0), thread, GetCurrentThreadId())
    };
    let class = String::from_utf16_lossy(&name[..length]);
    let whose = if thread == ours { "the test's" } else { "another's" };
    if hwnd.is_null() { "none".to_owned() } else { format!("{class:?}, {whose}") }
}

/// What a test met that Windows decides, for the message of an assertion: the
/// window in front, the one seen at `point`, and the desktop.
pub(crate) fn met_at(point: POINT) -> String {
    // SAFETY: no pointers; the desktop's handle is the thread's and is not
    // closed.
    let (front, seen, desktop) = unsafe {
        (GetForegroundWindow(), WindowFromPoint(point), GetThreadDesktop(GetCurrentThreadId()))
    };
    let desktop = super::harness::station_name(desktop);
    let (front, seen, POINT { x, y }) = (told(front), told(seen), point);
    format!("in front: {front}; seen at {x},{y}: {seen}; desktop: {desktop:?}")
}

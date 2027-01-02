//! Test-only support for creating throwaway real `HWND`s.
//!
//! Every test that needs a live window handle to exercise real Win32
//! behavior (not just data-structure logic) goes through
//! [`message_only_window`]: a **message-only window** (`HWND_MESSAGE` as
//! its parent — see Microsoft's documentation on message-only windows)
//! never has any on-screen presence and needs no display driver, so these
//! tests run the same way whether or not a display is attached — including
//! under Wine's "null" graphics driver, not only under a real display or
//! Xvfb. That matters because it means these tests are meaningfully
//! stronger than the crate's pre-existing single unit test
//! (`platform::tests::capabilities_only_advertise_realized_backend_features`,
//! which doesn't touch `native` at all): they exercise real `HWND`
//! lifetime, real `GetWindowLongPtrW`/`SetWindowLongPtrW` round-trips, and
//! real registry bookkeeping against handles Win32 itself issued, not
//! against hand-constructed test doubles.
//!
//! Each call registers its own uniquely named window class (via an atomic
//! counter) rather than reusing [`super::WINDOW_CLASS_NAME`]/
//! [`super::CONTAINER_CLASS_NAME`]: Rust's test harness runs tests in one
//! process, often concurrently, and `RegisterClassW` fails
//! (`ERROR_CLASS_ALREADY_EXISTS`) on a second registration of the same
//! class name — a per-test unique name sidesteps that instead of requiring
//! tests to coordinate a single shared registration.

use std::cell::Cell;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    RemoveVectoredExceptionHandler, RtlCaptureStackBackTrace, SEM_FAILCRITICALERRORS,
    SEM_NOGPFAULTERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW,
};
use windows_sys::Win32::System::StationsAndDesktops::GetThreadDesktop;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDNEXT, GW_OWNER,
    GetForegroundWindow, GetMessageW, GetTopWindow, GetWindow, GetWindowThreadProcessId,
    HWND_MESSAGE, IsWindowVisible, MSG, PostThreadMessageW, RegisterClassW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WM_APP, WM_QUIT, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};

use super::context::{current_thread, window_thread};
use super::harness::NativeHarness;
use super::test_sight::told;
use super::util::{active_window, focus_window, focused_window, module_instance, wide};

static CLASS_COUNTER: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn minimal_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    // SAFETY: forwarding every message to the default window procedure is
    // always valid; this test double implements no custom behavior.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// A throwaway, message-only `HWND` that is destroyed when this guard is
/// dropped, so a test cannot leak a window handle even if it panics after
/// creating one (`DestroyWindow` on drop; failure there is intentionally
/// ignored, matching [`super::registry::NativeObject::destroy`]'s own
/// "nothing left to report the failure to" reasoning for shutdown-path
/// cleanup).
pub(crate) struct TestWindow {
    pub(crate) hwnd: HWND,
    /// The harness lock, held from before the window exists until after it
    /// is destroyed, so a test that counts USER objects never sees it (M2).
    _exclusive: super::harness::Exclusive,
}

impl TestWindow {
    /// Creates a new message-only window with a freshly registered,
    /// uniquely named window class.
    ///
    /// # Panics
    ///
    /// Panics if class registration or window creation fails — both are
    /// treated as test infrastructure failures, not conditions under test.
    pub(crate) fn new() -> Self {
        Self::create(HWND_MESSAGE, 0)
    }

    /// Creates a visible, ordinary top-level window — for tests that need
    /// a window that can be *activated* (which a message-only window never
    /// can), such as a second window taking activation away from one under
    /// test.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub(crate) fn new_top_level() -> Self {
        Self::create(std::ptr::null_mut(), WS_VISIBLE)
    }

    /// Creates a message-only window of this crate's own top-level class —
    /// for tests of code that must recognize this crate's windows (and only
    /// them). Its `WM_NCCREATE` receives no runtime, so its slot starts
    /// null.
    ///
    /// # Panics
    ///
    /// As [`Self::new`], or if the crate's window classes cannot be
    /// registered.
    pub(crate) fn top_level_class() -> Self {
        let exclusive = super::harness::exclusive();
        super::message_loop::register_window_classes(module_instance())
            .expect("registering this backend's window classes");
        let class_name = wide(super::WINDOW_CLASS_NAME);
        // SAFETY: the class was registered just above; `class_name`
        // outlives the call; `HWND_MESSAGE` makes a message-only window; a
        // null `lpParam` is what `window_proc`'s `WM_NCCREATE` handles as
        // "no runtime".
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                module_instance(),
                std::ptr::null_mut(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed for a top-level-class test window");
        Self { hwnd, _exclusive: exclusive }
    }

    fn create(parent: HWND, extra_style: u32) -> Self {
        let exclusive = super::harness::exclusive();
        let class_name = wide(format!(
            "rustnative-test-window-{}",
            CLASS_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let instance = module_instance();
        let class = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(minimal_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        // SAFETY: `class` is a fully initialized `WNDCLASSW` with a
        // process-unique `lpszClassName` (via `CLASS_COUNTER`), so this
        // cannot collide with any other registration in this test binary.
        let atom = unsafe { RegisterClassW(&raw const class) };
        assert_ne!(atom, 0, "RegisterClassW failed for a test-only window class");

        // SAFETY: `class_name` was just registered above and outlives
        // this call; `HWND_MESSAGE` is Win32's documented sentinel parent
        // for a message-only window, which requires no display driver.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW | extra_style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                parent,
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed for a test-only message-only window");
        Self { hwnd, _exclusive: exclusive }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: `self.hwnd` was created by `Self::new` above and is not
        // shared with anything else; destroying it on drop is exactly the
        // ordinary RAII cleanup every other native window owner in this
        // crate performs.
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

/// A window that is not this thread's, as another program's are: while one is
/// there, above this program's or below, Windows makes no window of this
/// thread the active one as it destroys the one that is, unless the program is
/// in front. So it most likely is on CI's runner.
///
/// Not measured: this program in front, and another one's window right behind
/// it. None is ever in front on a desktop that is not shown (`OWED.md`).
/// Where one is shown, this one may come in front, or not, whenever Windows
/// decides so: a test that needs to know has it [`Self::come_in_front`].
///
/// Made while a harness is, which holds the lock.
pub(crate) struct OtherProgram {
    thread: Option<std::thread::JoinHandle<()>>,
    id: u32,
    hwnd: HWND,
    asleep: Arc<AtomicBool>,
}

/// How long an [`OtherProgram`] answers nothing once it was put to sleep, if
/// nobody has it [`OtherProgram::wake_up`]: far longer than what a test does
/// meanwhile, on a busy machine too.
const ASLEEP: Duration = Duration::from_secs(30);

impl OtherProgram {
    pub(crate) fn new() -> Self {
        let (tell, told) = std::sync::mpsc::channel();
        let asleep = Arc::new(AtomicBool::new(false));
        let sleeps = asleep.clone();
        let thread = std::thread::spawn(move || {
            let class = wide("STATIC");
            // SAFETY: a class of the system's and a text that outlive the
            // call; the window goes with this thread.
            let hwnd = unsafe {
                let (none, no_menu) = (std::ptr::null_mut(), std::ptr::null_mut());
                let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
                let (text, nothing) = (class.as_ptr(), std::ptr::null());
                CreateWindowExW(0, text, text, style, 0, 0, 400, 300, none, no_menu, none, nothing)
            };
            assert!(!hwnd.is_null(), "a window of another thread");
            // SAFETY: no arguments.
            let id = unsafe { GetCurrentThreadId() };
            tell.send((id, hwnd as usize)).expect("the test waits");
            let mut message = MSG::default();
            // SAFETY: a writable message; this thread's windows have the
            // system's own procedures.
            while unsafe { GetMessageW(&raw mut message, std::ptr::null_mut(), 0, 0) } > 0 {
                if message.hwnd.is_null() && message.message == WM_APP {
                    let until = Instant::now() + ASLEEP;
                    sleeps.store(true, Ordering::SeqCst);
                    while sleeps.load(Ordering::SeqCst) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    sleeps.store(false, Ordering::SeqCst);
                }
                // SAFETY: a message just taken off this thread's queue.
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::DispatchMessageW(
                        &raw const message,
                    )
                };
            }
        });
        let (id, hwnd) = told.recv().expect("the window is there");
        assert!(another_program_shows(), "it shows");
        Self { thread: Some(thread), id, hwnd: hwnd as HWND, asleep }
    }

    /// Has the person go to it, if they are in this program: this thread's
    /// window is told that it is no longer the active one, and the keyboard is
    /// nowhere here, until they [`come_back`].
    pub(crate) fn come_in_front(&self, harness: &mut NativeHarness) {
        harness.pump();
        let (window, field) = (active_window(), focused_window());
        if window.is_null() {
            return;
        }
        // Only a thread's own window can be made the active one, so the two
        // share their state for a moment.
        // SAFETY: two threads that have windows, and live windows of theirs.
        unsafe {
            assert_ne!(AttachThreadInput(self.id, GetCurrentThreadId(), 1), 0, "joined");
            // That alone made the other window the active one, and told nobody.
            SetActiveWindow(window);
            focus_window(field);
            harness.pump();
            SetActiveWindow(self.hwnd);
            harness.pump();
            assert_ne!(AttachThreadInput(self.id, GetCurrentThreadId(), 0), 0, "parted");
        }
        harness.pump();
        MADE_TO_COME.set(true);
        assert!(behind_another_program(), "it is in front: {}", who_has_what());
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Has it answer nothing from now on, until it is to [`Self::wake_up`].
    pub(crate) fn fall_asleep(&self) {
        // SAFETY: plain values; the thread has a queue, as it has a window.
        assert_ne!(unsafe { PostThreadMessageW(self.id, WM_APP, 0, 0) }, 0, "told to");
        while !self.is_asleep() {
            std::thread::yield_now();
        }
    }

    pub(crate) fn is_asleep(&self) -> bool {
        self.asleep.load(Ordering::SeqCst)
    }

    pub(crate) fn wake_up(&self) {
        self.asleep.store(false, Ordering::SeqCst);
    }

    /// Puts it right behind `window`, where nothing of it is active.
    pub(crate) fn go_behind(&self, window: HWND) {
        let as_it_is = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        // SAFETY: two live windows, and plain values.
        let moved = unsafe { SetWindowPos(self.hwnd, window, 0, 0, 0, 0, as_it_is) };
        assert_ne!(moved, 0, "behind");
    }
}

impl Drop for OtherProgram {
    fn drop(&mut self) {
        self.wake_up();
        // SAFETY: plain values; the thread has a queue, as it has a window.
        unsafe { PostThreadMessageW(self.id, WM_QUIT, 0, 0) };
        let ended = self.thread.take().map(std::thread::JoinHandle::join);
        assert!(!matches!(ended, Some(Err(_))) || std::thread::panicking(), "it went on");
    }
}

/// Whether a window over nothing, and not of this thread, shows here.
pub(crate) fn another_program_shows() -> bool {
    // SAFETY: no arguments but null, the desktop.
    let mut at = unsafe { GetTopWindow(std::ptr::null_mut()) };
    // SAFETY: any handle values; one that is none is answered with null.
    unsafe {
        while !at.is_null() {
            let thread = GetWindowThreadProcessId(at, std::ptr::null_mut());
            let over = GetWindow(at, GW_OWNER);
            if thread != GetCurrentThreadId() && over.is_null() && IsWindowVisible(at) != 0 {
                return true;
            }
            at = GetWindow(at, GW_HWNDNEXT);
        }
    }
    false
}

thread_local! {
    /// What was in front as the test began, or as the person last came back.
    static WAS_IN_FRONT: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    /// Whether the test had another program come in front since: where no
    /// desktop is shown, Windows knows of none that is.
    static MADE_TO_COME: Cell<bool> = const { Cell::new(false) };
    /// How often [`come_back`] did something in this test.
    static CAME_BACK: Cell<usize> = const { Cell::new(0) };
}

/// The window in front, of whatever program; null where no desktop is shown.
pub(crate) fn in_front() -> HWND {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow() }
}

/// From here on [`behind_another_program`] knows whether one came in front:
/// for a test that has the person where it wants them.
pub(crate) fn nobody_came_yet() {
    WAS_IN_FRONT.set(in_front());
    MADE_TO_COME.set(false);
    CAME_BACK.set(0);
}

/// Whether another program came in front since the test began or the person
/// came back, and this thread has no active window for that reason. One that
/// only shows is none, nor one that was in front all the time: a thread that
/// lost its active window then lost it by its own doing.
pub(crate) fn behind_another_program() -> bool {
    let front = in_front();
    let came =
        !front.is_null() && front != WAS_IN_FRONT.get() && window_thread(front) != current_thread();
    active_window().is_null() && (MADE_TO_COME.get() || came)
}

/// Writes `what` past what the runner captures, into the log of a green run
/// too: for what a test finds and cannot judge.
pub(crate) fn say(what: &str) {
    std::io::stderr().write_all(format!("{what}\n").as_bytes()).expect("the log");
}

/// Which window has what, for the message of a test that is red on a machine
/// nobody can look at. One in front that is another's and of a class of ours
/// is another test's.
pub(crate) fn who_has_what() -> String {
    // SAFETY: no arguments, and this thread; neither handle is to be closed.
    let (front, desktop) =
        unsafe { (GetForegroundWindow(), GetThreadDesktop(GetCurrentThreadId())) };
    format!(
        "in front {front:?} ({}), active {:?}, the keyboard {:?} ({}), another program's window \
         shows: {}, came back from one {} times, desktop {:?}",
        told(front),
        active_window(),
        focused_window(),
        told(focused_window()),
        another_program_shows(),
        CAME_BACK.get(),
        super::harness::station_name(desktop).ok(),
    )
}

/// Comes back to `window` as a person does, if another program came in front
/// ([`behind_another_program`]), and only then: Windows makes the window active
/// and gives it the keyboard.
pub(crate) fn come_back(harness: &mut NativeHarness, window: HWND) {
    if behind_another_program() {
        // SAFETY: a live window.
        unsafe { SetActiveWindow(window) };
        harness.pump();
        WAS_IN_FRONT.set(in_front());
        MADE_TO_COME.set(false);
        CAME_BACK.set(CAME_BACK.get() + 1);
    }
}

/// M2: a test window holds the USER-object lock from creation to drop, so
/// another thread's harness or counting test waits for it.
#[test]
fn a_test_window_holds_the_user_object_lock() {
    let window = TestWindow::new();
    assert!(super::harness::TURNS.is_taken(), "another thread could take the lock");
    drop(window);
}

// As where a test forgets its window for what it tests to destroy. Else every
// test after it waits for ten minutes, and gives up.
#[test]
fn a_turn_that_is_forgotten_ends_with_its_thread() {
    const NAME: &str = "the one that forgets";
    let forgets = std::thread::Builder::new().name(NAME.to_owned());
    let forgets = forgets.spawn(|| {
        std::mem::forget(super::harness::exclusive());
        super::harness::TURNS.has_in_line(NAME)
    });
    assert!(forgets.expect("a thread").join().expect("it forgets"), "it had its turn");
    assert!(!super::harness::TURNS.has_in_line(NAME), "it has its turn for good");
}

/// Whether Application Verifier watches this process: its library is loaded
/// before any of the program's own then, and never otherwise.
pub(crate) fn under_application_verifier() -> bool {
    // SAFETY: a NUL-terminated name.
    !unsafe { GetModuleHandleW(windows_sys::w!("verifier.dll")) }.is_null()
}

/// While one is there, a fault of this process says on its standard error
/// where it was before the process ends: for a machine without a debugger.
/// Each frame has its module, the place in it, and the module's time stamp
/// and size, by which Microsoft's symbol server knows it.
///
/// One at a time: what the program is doing is said for the whole process.
pub(crate) struct FaultTeller(*mut core::ffi::c_void);

/// What [`FaultTeller::doing`] said last.
static DOING: std::sync::Mutex<&str> = std::sync::Mutex::new("nothing yet");

impl FaultTeller {
    pub(crate) fn new() -> Self {
        // SAFETY: a handler that lives as long as the program; dropping this
        // value removes it.
        Self(unsafe { AddVectoredExceptionHandler(1, Some(tell_fault)) })
    }

    /// Says what the program does next.
    #[expect(clippy::unused_self, reason = "said while there is one to tell it")]
    pub(crate) fn doing(&self, what: &'static str) {
        *DOING.lock().expect("nobody panics with it") = what;
    }
}

impl Drop for FaultTeller {
    fn drop(&mut self) {
        // SAFETY: what adding the handler gave, removed once.
        unsafe { RemoveVectoredExceptionHandler(self.0) };
    }
}

/// Tells an error of Windows' own (`0xC...`), and leaves it to whoever
/// handles it. No lock is waited for and nothing allocated before the frames
/// are out: the fault may be in the allocator.
unsafe extern "system" fn tell_fault(fault: *mut EXCEPTION_POINTERS) -> i32 {
    static TELLING: AtomicBool = AtomicBool::new(false);
    // SAFETY: Windows passes a record that lives for the call.
    let record = unsafe { &*(*fault).ExceptionRecord };
    let code = record.ExceptionCode.cast_unsigned();
    if code >> 28 != 0xC || TELLING.swap(true, Ordering::AcqRel) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let mut out = std::io::stderr();
    let doing = DOING.try_lock().map_or("something", |doing| *doing);
    let [how, address, ..] = record.ExceptionInformation;
    let mut said = writeln!(out, "\nfault 0x{code:08X} ({how}, {address:#x}) while {doing}");
    let mut frames = [std::ptr::null_mut(); 62];
    // SAFETY: room for as many frames as is said.
    let count =
        unsafe { RtlCaptureStackBackTrace(0, 62, frames.as_mut_ptr(), std::ptr::null_mut()) };
    let frames = frames.iter().take(usize::from(count));
    for frame in std::iter::once(&record.ExceptionAddress).chain(frames) {
        said = said.and_then(|()| tell_frame(&mut out, *frame));
    }
    // With names, if the fault leaves that much standing.
    said = said.and_then(|()| writeln!(out, "{}", std::backtrace::Backtrace::force_capture()));
    drop(said);
    TELLING.store(false, Ordering::Release);
    EXCEPTION_CONTINUE_SEARCH
}

/// One line for the code at `address`.
fn tell_frame(out: &mut impl Write, address: *const core::ffi::c_void) -> std::io::Result<()> {
    const HOW: u32 =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let mut module = std::ptr::null_mut();
    // SAFETY: by `HOW` the name is an address, which need not be code.
    if unsafe { GetModuleHandleExW(HOW, address.cast(), &raw mut module) } == 0 {
        return writeln!(out, "  {address:p} in no module");
    }
    let mut name = [0_u16; 260];
    // SAFETY: a buffer of the length passed.
    let length = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), 260) };
    let name = name.get(..usize::try_from(length).unwrap_or(0)).unwrap_or_default();
    let start = name.iter().rposition(|unit| *unit == u16::from(b'\\')).map_or(0, |at| at + 1);
    let base = module.cast_const().cast::<u8>();
    // SAFETY: a loaded module begins with its headers: where the second one
    // is, then in it the time stamp and the size.
    let (stamp, size) = unsafe {
        let headers = base.add(base.add(0x3C).cast::<u32>().read_unaligned() as usize);
        let field = |at: usize| headers.add(at).cast::<u32>().read_unaligned();
        (field(8), field(80))
    };
    write!(out, "  ")?;
    for unit in char::decode_utf16(name[start..].iter().copied()) {
        write!(out, "{}", unit.unwrap_or(char::REPLACEMENT_CHARACTER))?;
    }
    let offset = address.addr() - base.addr();
    writeln!(out, "+{offset:#x} (stamp {stamp:08X}, size {size:x})")
}

/// Only does something as the child of the test below.
#[test]
fn child_faults_and_says_where() {
    if std::env::var_os("RUSTNATIVE_TEST_FAULT").is_none() {
        return;
    }
    // SAFETY: numbers; no box and no report for a fault that is wanted.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    let teller = FaultTeller::new();
    teller.doing("reading address 16");
    // SAFETY: none; this reads where nothing is, to raise the fault.
    std::hint::black_box(unsafe { std::ptr::without_provenance::<u8>(16).read_volatile() });
}

/// Catches: a fault on a machine nobody can look at that leaves its code
/// alone, and one that is swallowed by who tells it.
#[test]
fn a_fault_says_where_it_was() {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["native::test_support::child_faults_and_says_where", "--exact"])
        .env("RUSTNATIVE_TEST_FAULT", "1")
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(0xC000_0005_u32.cast_signed()), "{child:?}");
    let said = String::from_utf8_lossy(&child.stderr);
    let begin = "fault 0xC0000005 (0, 0x10) while reading address 16";
    let mut lines = said.lines().skip_while(|line| *line != begin).skip(1);
    let place = lines.next().unwrap_or_default();
    assert!(place.starts_with("  rustnative_windows-") && place.contains(".exe+0x"), "{said}");
    assert!(place.contains(" (stamp "), "{said}");
    assert!(lines.any(|line| line.contains("child_faults_and_says_where")), "{said}");
}

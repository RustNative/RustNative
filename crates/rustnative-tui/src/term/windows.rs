//! The process's terminal on Windows: the console API in virtual-terminal
//! mode (`PLAN.md` Milestone 38, "the Windows console API in
//! virtual-terminal mode").
//!
//! Input is read as console input records. With
//! `ENABLE_VIRTUAL_TERMINAL_INPUT`, the console (conhost, or `ConPTY` under
//! Windows Terminal) translates keys, mouse reports, and paste into the same
//! VT sequences a Unix terminal sends, so one decoder serves both; window
//! size records are resize notifications, and focus records are
//! [`Readiness::focus`], beside the input rather than in it: one can arrive
//! in the middle of a paste (L6-F53). Output is UTF-8 with
//! `ENABLE_VIRTUAL_TERMINAL_PROCESSING`.
//!
//! # Restoration
//!
//! The input and output modes and code pages are saved first and restored
//! by [`restore_now`] — from `Drop`, the panic hook, and the console control
//! handler (Ctrl+Break, the window closing, logoff, shutdown), which runs on
//! a thread of its own: it signals the loop, gives it a moment to end
//! cleanly, and restores whatever is left before Windows ends the process.
//!
//! # Handles
//!
//! The wake event is made once per process and never closed, so neither
//! that thread nor a waker can signal a handle that was closed and now
//! names something else (L6-F45). No test shows that: it rests on the event
//! staying open. The console's own handles are used by
//! restoration alone besides this value, and [`super::Hold::settle`] waits
//! for it before they are closed.

use std::io;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, WriteFile,
};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO,
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, DISABLE_NEWLINE_AUTO_RETURN,
    ENABLE_EXTENDED_FLAGS, ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT, FOCUS_EVENT, GetConsoleCP,
    GetConsoleMode, GetConsoleOutputCP, GetConsoleScreenBufferInfo, GetNumberOfConsoleInputEvents,
    INPUT_RECORD, KEY_EVENT, ReadConsoleInputW, SetConsoleCP, SetConsoleCtrlHandler,
    SetConsoleMode, SetConsoleOutputCP, WINDOW_BUFFER_SIZE_EVENT,
};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

use super::{Claim, HOLD, Pushes, Readiness, Signal, Terminal, Waker};

const CP_UTF8: u32 = 65_001;

static INPUT: AtomicUsize = AtomicUsize::new(0);
static OUTPUT: AtomicUsize = AtomicUsize::new(0);
/// The wake event, for the process's lifetime once made.
static WAKE: AtomicUsize = AtomicUsize::new(0);
static SAVED_INPUT_MODE: AtomicU32 = AtomicU32::new(0);
static SAVED_OUTPUT_MODE: AtomicU32 = AtomicU32::new(0);
static SAVED_INPUT_CP: AtomicU32 = AtomicU32::new(0);
static SAVED_OUTPUT_CP: AtomicU32 = AtomicU32::new(0);
/// Control events not yet seen by the loop: bit 0 terminate, bit 1 hang up.
static PENDING: AtomicU32 = AtomicU32::new(0);

fn handle(value: &AtomicUsize) -> HANDLE {
    value.load(Ordering::Acquire) as HANDLE
}

/// The person's locale (`GetUserDefaultLocaleName`), which the windowed
/// backend feeds too.
pub(crate) fn system_locale() -> Option<rustnative_core::Locale> {
    let mut buffer = [0_u16; 85];
    // SAFETY: `buffer` holds `LOCALE_NAME_MAX_LENGTH` (85) wide characters.
    let length = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), 85) };
    let name = buffer.get(..usize::try_from(length).ok()?.saturating_sub(1))?;
    (!name.is_empty()).then(|| rustnative_core::Locale::new(String::from_utf16_lossy(name)))
}

/// Puts the console back as it was found, once; later calls do nothing
/// until it is taken again.
pub(crate) fn restore_now() {
    HOLD.give_back(|sequences| {
        let (input, output) = (handle(&INPUT), handle(&OUTPUT));
        // What needs nothing from the console first: writing waits for one
        // that is stalled (a selection being made). The sequences are ASCII,
        // the same in every code page. Input stays virtual-terminal until
        // they are written: without it Windows 11's console keeps the mouse
        // sequences to itself, and the terminal goes on reporting the mouse.
        // SAFETY: the handles are the console's, opened by
        // `ProcessTerminal::open` and closed only after this has run
        // (`Hold::settle`).
        unsafe {
            let saved = SAVED_INPUT_MODE.load(Ordering::Acquire);
            SetConsoleMode(input, saved | ENABLE_VIRTUAL_TERMINAL_INPUT);
            SetConsoleOutputCP(SAVED_OUTPUT_CP.load(Ordering::Acquire));
            SetConsoleCP(SAVED_INPUT_CP.load(Ordering::Acquire));
        }
        for sequence in sequences {
            if write_some(output, sequence.as_bytes()).is_err() {
                break;
            }
        }
        // Last: the console reads the sequences in the session's mode.
        // SAFETY: as above.
        unsafe {
            SetConsoleMode(input, SAVED_INPUT_MODE.load(Ordering::Acquire));
            SetConsoleMode(output, SAVED_OUTPUT_MODE.load(Ordering::Acquire));
        }
    });
}

/// Writes what the console takes of `bytes` at once, and returns how much.
fn write_some(output: HANDLE, bytes: &[u8]) -> io::Result<usize> {
    let mut written = 0_u32;
    // SAFETY: a console output handle its caller keeps open, and a slice of
    // its stated length.
    let ok = unsafe {
        WriteFile(
            output,
            bytes.as_ptr(),
            u32::try_from(bytes.len()).unwrap_or(0),
            &raw mut written,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(written as usize) }
}

/// Makes the wake event if this process has none yet. Called with the
/// claim held, so by one thread at a time.
fn make_wake_event() -> io::Result<()> {
    if !handle(&WAKE).is_null() {
        return Ok(());
    }
    // SAFETY: no attributes, auto-reset, unsignalled, unnamed.
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    WAKE.store(event as usize, Ordering::Release);
    Ok(())
}

/// Ends the loop's wait, from any thread.
fn wake() {
    // SAFETY: called only once a terminal was opened, so the event exists,
    // and it is never closed.
    unsafe { SetEvent(handle(&WAKE)) };
}

unsafe extern "system" fn on_control(event: u32) -> windows_sys::core::BOOL {
    guarded(|| control(event))
}

/// Runs the console control handler's body on the thread Windows starts
/// for it: an ordinary thread, so a panic (in `restore_now`, say) is caught
/// rather than unwinding into Windows' frame; the event still counts as
/// handled.
fn guarded(body: impl FnOnce() -> windows_sys::core::BOOL) -> windows_sys::core::BOOL {
    rustnative_core::panic::guarded("on_control", false, body).unwrap_or(1)
}

fn control(event: u32) -> windows_sys::core::BOOL {
    let bit = match event {
        // With processed input off Ctrl+C arrives as a key; this is only
        // reached through `GenerateConsoleCtrlEvent`.
        CTRL_C_EVENT | CTRL_BREAK_EVENT => 1,
        _ => 2,
    };
    PENDING.fetch_or(bit, Ordering::AcqRel);
    wake();
    if event == CTRL_CLOSE_EVENT || bit == 2 {
        // Windows ends the process when this returns (after about five
        // seconds at most): let the loop end and restore, then make sure.
        let started = Instant::now();
        while HOLD.is_held() && started.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        crate::guard::restore();
    }
    1
}

fn open_console(name: &str) -> io::Result<OwnedHandle> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a NUL-terminated wide string; no security attributes or
    // template.
    let opened = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if opened == INVALID_HANDLE_VALUE || opened.is_null() {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no console: {name} could not be opened ({})", io::Error::last_os_error()),
        ))
    } else {
        // SAFETY: just opened, and owned by nothing else.
        Ok(unsafe { OwnedHandle::from_raw_handle(opened) })
    }
}

/// The process's console, in virtual-terminal raw mode while this value
/// lives.
#[derive(Debug)]
pub struct ProcessTerminal {
    input: OwnedHandle,
    output: OwnedHandle,
    high_surrogate: Option<u16>,
    /// Last: another session may open the console once this one's handles
    /// are closed.
    _claim: Claim,
}

impl ProcessTerminal {
    pub(crate) fn open() -> io::Result<Self> {
        let claim = Claim::take()?;
        let input = match open_console("CONIN$") {
            Ok(input) => input,
            // A GUI-subsystem binary (one that is also a desktop
            // application) has no console of its own: it uses the console
            // of the process that started it, as a console program would.
            Err(first) => {
                // SAFETY: attaching to the parent's console has no
                // preconditions; failure is reported by its result.
                if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
                    return Err(first);
                }
                open_console("CONIN$")?
            }
        };
        let output = open_console("CONOUT$")?;
        let (mut input_mode, mut output_mode): (CONSOLE_MODE, CONSOLE_MODE) = (0, 0);
        // SAFETY: valid console handles; the modes are written.
        let ok = unsafe {
            GetConsoleMode(input.as_raw_handle(), &raw mut input_mode) != 0
                && GetConsoleMode(output.as_raw_handle(), &raw mut output_mode) != 0
        };
        if !ok {
            return Err(io::Error::last_os_error());
        }
        make_wake_event()?;
        SAVED_INPUT_MODE.store(input_mode, Ordering::Release);
        SAVED_OUTPUT_MODE.store(output_mode, Ordering::Release);
        // SAFETY: reading the code pages has no preconditions.
        SAVED_INPUT_CP.store(unsafe { GetConsoleCP() }, Ordering::Release);
        // SAFETY: as above.
        SAVED_OUTPUT_CP.store(unsafe { GetConsoleOutputCP() }, Ordering::Release);
        INPUT.store(input.as_raw_handle() as usize, Ordering::Release);
        OUTPUT.store(output.as_raw_handle() as usize, Ordering::Release);
        PENDING.store(0, Ordering::Release);
        crate::guard::install_panic_hook();
        let mut terminal = Self { input, output, high_surrogate: None, _claim: claim };
        terminal.retake()?;
        // SAFETY: a handler that lives as long as the process.
        unsafe { SetConsoleCtrlHandler(Some(on_control), 1) };
        Ok(terminal)
    }

    /// The console's virtual-terminal raw mode.
    fn set_raw_mode(&self) -> io::Result<()> {
        // SAFETY: valid console handles and documented mode bits.
        unsafe {
            let raw_output = SAVED_OUTPUT_MODE.load(Ordering::Acquire)
                | ENABLE_PROCESSED_OUTPUT
                | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                | DISABLE_NEWLINE_AUTO_RETURN;
            if SetConsoleMode(self.output.as_raw_handle(), raw_output) == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "this console does not process virtual-terminal sequences (Windows 10 1607 or later is needed)",
                ));
            }
            // Line input, echo, processed input (Ctrl+C as a signal), mouse
            // records, and quick edit are all off: input is VT sequences.
            let raw_input =
                ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT | ENABLE_EXTENDED_FLAGS;
            if SetConsoleMode(self.input.as_raw_handle(), raw_input) == 0 {
                return Err(io::Error::last_os_error());
            }
            SetConsoleOutputCP(CP_UTF8);
            SetConsoleCP(CP_UTF8);
        }
        Ok(())
    }

    /// The console's current input mode, for tests that read it back.
    #[must_use]
    pub fn input_mode(&self) -> Option<u32> {
        let mut mode = 0;
        // SAFETY: a valid console handle.
        (unsafe { GetConsoleMode(self.input.as_raw_handle(), &raw mut mode) } != 0).then_some(mode)
    }

    /// One UTF-16 unit of a key held for `repeat` presses: a surrogate waits
    /// for its other half, and the whole character is what repeats.
    fn push_unit(&mut self, unit: u16, repeat: u16, into: &mut Vec<u8>) {
        if (0xD800..0xDC00).contains(&unit) {
            self.high_surrogate = Some(unit);
            return;
        }
        let units: Vec<u16> = match self.high_surrogate.take() {
            Some(high) if (0xDC00..0xE000).contains(&unit) => vec![high, unit],
            _ => vec![unit],
        };
        for character in char::decode_utf16(units) {
            let mut buffer = [0_u8; 4];
            let encoded = character.unwrap_or('\u{FFFD}').encode_utf8(&mut buffer).as_bytes();
            for _ in 0..repeat.max(1) {
                into.extend_from_slice(encoded);
            }
        }
    }

    fn read_records(&mut self, readiness: &mut Readiness) -> io::Result<()> {
        loop {
            let mut count = 0_u32;
            // SAFETY: a valid console input handle.
            if unsafe { GetNumberOfConsoleInputEvents(self.input.as_raw_handle(), &raw mut count) }
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                return Ok(());
            }
            let mut records: Vec<INPUT_RECORD> =
                vec![INPUT_RECORD::default(); count.min(512) as usize];
            let mut read = 0_u32;
            // SAFETY: the buffer holds `records.len()` records.
            let ok = unsafe {
                ReadConsoleInputW(
                    self.input.as_raw_handle(),
                    records.as_mut_ptr(),
                    u32::try_from(records.len()).unwrap_or(0),
                    &raw mut read,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            for record in &records[..read as usize] {
                match u32::from(record.EventType) {
                    KEY_EVENT => {
                        // SAFETY: the record's type says which union field is set.
                        let key = unsafe { record.Event.KeyEvent };
                        // SAFETY: as above.
                        let unit = unsafe { key.uChar.UnicodeChar };
                        if key.bKeyDown != 0 && unit != 0 {
                            self.push_unit(unit, key.wRepeatCount, &mut readiness.input);
                        }
                    }
                    WINDOW_BUFFER_SIZE_EVENT => readiness.resized = true,
                    FOCUS_EVENT => {
                        // SAFETY: as above.
                        let focus = unsafe { record.Event.FocusEvent };
                        readiness.focus = Some(focus.bSetFocus != 0);
                    }
                    _ => {}
                }
            }
        }
    }
}

impl super::sealed::Sealed for ProcessTerminal {}

impl Terminal for ProcessTerminal {
    fn size(&self) -> (u16, u16) {
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        // SAFETY: a valid console output handle; `info` is written.
        if unsafe { GetConsoleScreenBufferInfo(self.output.as_raw_handle(), &raw mut info) } == 0 {
            return (80, 25);
        }
        let window = info.srWindow;
        let columns =
            u16::try_from(i32::from(window.Right) - i32::from(window.Left) + 1).unwrap_or(80);
        let rows =
            u16::try_from(i32::from(window.Bottom) - i32::from(window.Top) + 1).unwrap_or(25);
        (columns.max(1), rows.max(1))
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut offset = 0;
        while offset < bytes.len() {
            let chunk = &bytes[offset..bytes.len().min(offset + (1 << 20))];
            let written = write_some(self.output.as_raw_handle(), chunk)?;
            offset += written;
            if written == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "the console accepted nothing",
                ));
            }
        }
        Ok(())
    }

    fn wait(&mut self, timeout: Option<Duration>) -> io::Result<Readiness> {
        let mut readiness = Readiness::default();
        let handles = [self.input.as_raw_handle(), handle(&WAKE)];
        let milliseconds = timeout.map_or(u32::MAX, |timeout| {
            u32::try_from(timeout.as_millis().max(u128::from(!timeout.is_zero())))
                .unwrap_or(u32::MAX - 1)
        });
        // SAFETY: two valid handles.
        let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, milliseconds) };
        if result == WAIT_OBJECT_0 + 1 {
            readiness.woken = true;
        }
        // Records may be waiting whichever handle woke the wait.
        self.read_records(&mut readiness)?;
        let pending = PENDING.swap(0, Ordering::AcqRel);
        if pending & 1 != 0 {
            readiness.signals.push(Signal::Terminate);
            readiness.woken = false;
        }
        if pending & 2 != 0 {
            readiness.signals.push(Signal::Hangup);
            readiness.woken = false;
        }
        Ok(readiness)
    }

    fn waker(&self) -> Waker {
        Arc::new(wake)
    }

    fn pushes(&self) -> &Pushes {
        &HOLD.pushes
    }

    fn restore(&mut self) {
        crate::guard::restore();
    }

    fn is_held(&self) -> bool {
        super::is_taken()
    }

    fn was_reported_on(&mut self) -> bool {
        crate::guard::take_reported()
    }

    /// Raw mode, with restoration armed first, so a failure from here on is
    /// restored.
    fn retake(&mut self) -> io::Result<()> {
        HOLD.arm();
        self.set_raw_mode()
    }

    fn is_windows_console(&self) -> bool {
        true
    }

    fn name(&self) -> String {
        if std::env::var_os("WT_SESSION").is_some() {
            "Windows Terminal".to_owned()
        } else {
            std::env::var("TERM").unwrap_or_else(|_| "Windows console".to_owned())
        }
    }
}

impl Drop for ProcessTerminal {
    fn drop(&mut self) {
        self.restore();
        // SAFETY: removing the handler this value added.
        unsafe { SetConsoleCtrlHandler(Some(on_control), 0) };
        // One on the handler's thread still uses the handles closed next.
        HOLD.settle();
    }
}

/// Opens `url` with what the person chose for its scheme.
pub(crate) fn shell_execute(url: &str) -> Result<(), rustnative_core::ServiceError> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |text: &str| text.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (operation, file) = (wide("open"), wide(url));
    // SAFETY: NUL-terminated wide strings; no window, parameters, or
    // directory.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 are success (the documented convention).
    if result as isize > 32 {
        Ok(())
    } else {
        Err(rustnative_core::ServiceError::new(format!(
            "ShellExecute could not open the URL (code {})",
            result as isize
        )))
    }
}

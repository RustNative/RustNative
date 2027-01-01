//! The terminal backend on a real terminal driver (`docs/superpowers/plans/
//! 2026-10-13-terminal-milestone-38.md`, Phase 1's acceptance tests).
//!
//! Each test starts this binary again as a child on a pseudo-terminal
//! (`tests/pty`), running one scenario with [`TuiPlatform`], and plays the
//! terminal in the parent. On Unix the bytes cross the kernel's terminal
//! driver; on Windows, the console host behind `ConPTY`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod pty;

use std::sync::Arc;
use std::time::Duration;

use rustnative_core::{
    Application, Component, ComponentContext, Event, KeyCode, KeyModifiers, Node, NodeId,
    PanicPolicy, Platform, ServiceError, Services, Size, StateChange, StateStore, Window,
};
use rustnative_tui::TuiPlatform;

const WAIT: Duration = Duration::from_secs(20);

// ----------------------------------------------------------------------
// The child
// ----------------------------------------------------------------------

/// Shows a greeting, the window size, and the last key and text it got.
struct Probe {
    greeting: &'static str,
    size: Size,
    key: String,
    text: String,
    /// What the next render does wrong.
    fault: Fault,
}

/// A way a run ends by itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    /// `P` typed.
    Panic,
    /// `D` typed: two nodes with one identity.
    Duplicate,
    /// Nothing wrong: it asks to end as soon as it is shown a size.
    #[cfg(any(target_os = "linux", windows))]
    Quit,
}

impl Component for Probe {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self {
            greeting: "hello pty",
            size: Size::new(0, 0),
            key: "none".into(),
            text: String::new(),
            fault: Fault::None,
        }
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        assert!(self.fault != Fault::Panic, "a render panicked on purpose");
        Node::column(
            "root",
            [
                Node::label("hello", self.greeting),
                Node::label(
                    "size",
                    format!("size {}x{}", self.size.width / 8, self.size.height / 16),
                ),
                Node::label("key", format!("key [{}]", self.key)),
                Node::label("text", format!("text [{}]", self.text)),
                Node::label("mode", format!("mode [{}]", terminal_state())),
                Node::button(if self.fault == Fault::Duplicate { "hello" } else { "boom" }, "Boom"),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        match event {
            Event::WindowResized { size, .. } => {
                self.size = size;
                #[cfg(any(target_os = "linux", windows))]
                if self.fault == Fault::Quit {
                    // Once: one request is enough.
                    self.fault = Fault::None;
                    quit();
                }
            }
            Event::KeyDown { key, modifiers, .. } => {
                if key == KeyCode::Character('z') {
                    rustnative_core::log::error("an error while the screen was taken");
                }
                self.key = format!(
                    "{key:?}{}{}{}",
                    if modifiers.shift { " shift" } else { "" },
                    if modifiers.alt { " alt" } else { "" },
                    if modifiers.ctrl { " ctrl" } else { "" }
                );
            }
            Event::TextInput { text, .. } if text == "P" => self.fault = Fault::Panic,
            Event::TextInput { text, .. }
                if GIVEN_BACK.contains(&text.as_str()) || REPORTED.contains(&text.as_str()) =>
            {
                caught(&text);
                self.text.push_str(&text);
            }
            #[cfg(unix)]
            Event::TextInput { text, .. } if text == "W" => {
                rustnative_tui::guard::restore();
                println!("AWAY");
                unread(Duration::from_millis(500));
                self.text.push_str(&text);
            }
            Event::TextInput { text, .. } if text == "D" => self.fault = Fault::Duplicate,
            Event::TextInput { text, .. } => self.text.push_str(&text),
            Event::Click { target } if target == NodeId::from_key("boom") => {
                if std::env::args().any(|argument| argument.ends_with("=stuck")) {
                    // A component that never returns: only a second signal
                    // ends the process.
                    std::thread::sleep(Duration::from_secs(60));
                }
                if std::env::args().any(|argument| argument.ends_with("=looping")) {
                    println!("LOOPING");
                    loop {
                        std::hint::spin_loop();
                    }
                }
                panic!("a component panicked on purpose");
            }
            _ => {}
        }
    }
}

/// Typed, each has the terminal given back under a run that goes on: a panic
/// caught with `catch_unwind`, and the application's own
/// [`rustnative_tui::guard::restore`].
const GIVEN_BACK: [&str; 2] = ["C", "R"];

/// Typed, each has a panic reported on the application's screen, which stays
/// its own: one caught by the guard of generated bindings, and another
/// thread's.
const REPORTED: [&str; 2] = ["G", "T"];

fn caught(how: &str) {
    match how {
        "C" => {
            let caught = std::panic::catch_unwind(|| panic!("caught by the application"));
            assert!(caught.is_err());
        }
        "G" => {
            let status = rustnative_interop::runtime::guard(|| panic!("caught by the guard"));
            assert_eq!(status, rustnative_interop::runtime::status::PANICKED);
        }
        "T" => {
            let thread = std::thread::spawn(|| panic!("caught by the join"));
            assert!(thread.join().is_err());
        }
        _ => {
            rustnative_tui::guard::restore();
            println!("shown by another program");
        }
    }
}

#[cfg(unix)]
fn terminal_state() -> String {
    // SAFETY: reading the terminal's mode into a zeroed termios.
    let flags = unsafe {
        let mut termios: libc::termios = std::mem::zeroed();
        libc::tcgetattr(0, &raw mut termios);
        termios.c_lflag
    };
    format!("icanon={} echo={}", flags & libc::ICANON != 0, flags & libc::ECHO != 0)
}

#[cfg(windows)]
fn terminal_state() -> String {
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    let (mut input, mut output) = (0, 0);
    // SAFETY: the console's standard handles and written modes.
    unsafe {
        GetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), &raw mut input);
        GetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), &raw mut output);
    }
    format!("in={input:#x} out={output:#x}")
}

/// A screen filled with one letter, another for every key, under how many
/// keys there were.
struct Flood {
    keys: usize,
    cells: usize,
}

impl Component for Flood {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { keys: 0, cells: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let letter = char::from(b'a' + u8::try_from(self.keys % 26).unwrap_or(0));
        Node::column(
            "root",
            [
                Node::label("keys", format!("keys {}.", self.keys)),
                Node::label("fill", letter.to_string().repeat(self.cells)),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::WindowResized { size, .. } => {
                self.cells = usize::try_from(size.width / 8 * (size.height / 16)).unwrap_or(0);
            }
            Event::TextInput { .. } => self.keys += 1,
            _ => {}
        }
    }
}

/// A store that refuses every write.
struct Full;

impl StateStore for Full {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Ok(None)
    }
    fn save(&self, _key: &str, _value: &[u8]) -> Result<(), ServiceError> {
        Err(ServiceError::new("the disk is full"))
    }
    fn remove(&self, _key: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        update(self, key, change)
    }
}

/// `StateStore::update` for a store that holds nothing: what the change
/// saves is written with `save`.
fn update(
    store: &dyn StateStore,
    key: &str,
    change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
) -> Result<(), ServiceError> {
    match change(None) {
        StateChange::Save(value) => store.save(key, &value),
        _ => Ok(()),
    }
}

/// A store that takes a write only once `!` is typed.
#[cfg(unix)]
struct Slow;

#[cfg(unix)]
impl StateStore for Slow {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Ok(None)
    }
    fn save(&self, _key: &str, _value: &[u8]) -> Result<(), ServiceError> {
        use std::io::Read as _;
        println!("SAVING");
        let mut byte = [0];
        while byte != *b"!" {
            std::io::stdin().read_exact(&mut byte).expect("a byte typed");
        }
        println!("SAVED");
        Ok(())
    }
    fn remove(&self, _key: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        update(self, key, change)
    }
}

/// [`Probe`]'s greeting, with something to save.
struct Saving;

impl Component for Saving {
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
        Node::label("hello", "hello pty")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.persisted("value", 0_u32).set(&1);
        self.view()
    }
    fn update(&mut self, _event: Event) {}
}

/// The descriptors (on Windows, handles) this process has open.
#[cfg(target_os = "linux")]
fn open_handles() -> usize {
    std::fs::read_dir("/proc/self/fd").expect("the descriptors").count()
}

#[cfg(windows)]
fn open_handles() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0;
    // SAFETY: the pseudo-handle of this process and a written count.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &raw mut count) };
    usize::try_from(count).unwrap_or(0)
}

/// Has this process end its run as a person or the system does: a normal
/// quit, nobody typing at the right moment.
#[cfg(target_os = "linux")]
fn quit() {
    // SAFETY: a signal to this process, which handles it.
    unsafe { libc::raise(libc::SIGTERM) };
}

/// Has this process end its run as a person does: Ctrl+C, put into the
/// console's input.
#[cfg(windows)]
fn quit() {
    use windows_sys::Win32::System::Console::{
        GetStdHandle, INPUT_RECORD, INPUT_RECORD_0, KEY_EVENT, KEY_EVENT_RECORD,
        KEY_EVENT_RECORD_0, LEFT_CTRL_PRESSED, STD_INPUT_HANDLE, WriteConsoleInputW,
    };
    let key = KEY_EVENT_RECORD {
        bKeyDown: 1,
        wRepeatCount: 1,
        wVirtualKeyCode: u16::from(b'C'),
        wVirtualScanCode: 0,
        uChar: KEY_EVENT_RECORD_0 { UnicodeChar: 0x03 },
        dwControlKeyState: LEFT_CTRL_PRESSED,
    };
    let event_type = u16::try_from(KEY_EVENT).expect("a small number");
    let record = INPUT_RECORD { EventType: event_type, Event: INPUT_RECORD_0 { KeyEvent: key } };
    let mut written = 0;
    // SAFETY: the console's input handle, one record, and a written count.
    let ok = unsafe {
        WriteConsoleInputW(GetStdHandle(STD_INPUT_HANDLE), &raw const record, 1, &raw mut written)
    };
    assert!(ok != 0 && written == 1, "{}", std::io::Error::last_os_error());
}

/// Takes the terminal and gives it back a hundred times, and says what that
/// left behind. Each run ends itself, by turns on a tree that cannot be
/// realized and with a normal quit.
#[cfg(any(target_os = "linux", windows))]
fn cycles() {
    let state = terminal_state();
    let mut before = 0;
    for cycle in 1..=110 {
        if cycle == 11 {
            // What the first runs leave once for the whole process is made.
            before = open_handles();
        }
        let quits = cycle % 2 == 0;
        let fault = if quits { Fault::Quit } else { Fault::Duplicate };
        let root = Probe { fault, ..Probe::new(()) };
        let application = Application::new(root, Window::new("Probe", Size::new(0, 0)));
        let ended = TuiPlatform::new().run(application);
        let as_asked = match &ended {
            Ok(()) => quits,
            Err(error) => {
                !quits
                    && matches!(
                        error,
                        rustnative_core::RunError::Failed(rustnative_tui::TuiError::Tree(_))
                    )
            }
        };
        assert!(as_asked, "run {cycle}: {ended:?}");
        assert_eq!(terminal_state(), state, "the mode is back after run {cycle}");
    }
    println!("HANDLES {before} {}.", open_handles());
}

/// A termination before the terminal is given back and taken again, and one
/// after it.
#[cfg(unix)]
fn retaken() {
    use rustnative_tui::term::Terminal as _;
    let mut terminal = rustnative_tui::term::open().expect("a terminal");
    // SAFETY: a signal to this process, which handles it.
    unsafe { libc::raise(libc::SIGTERM) };
    terminal.restore();
    terminal.retake().expect("taken again");
    unread(Duration::from_millis(1_500));
    // SAFETY: as above.
    unsafe { libc::raise(libc::SIGTERM) };
    println!("SURVIVED");
}

/// A session during which `signals` came, each heard, and a `SIGTERM` that
/// is still pending when the session closes.
#[cfg(unix)]
fn left_pending(signals: &[i32], wait: Duration) {
    let terminal = rustnative_tui::term::open().expect("a terminal");
    for signal in signals {
        // SAFETY: a signal to this process, which handles it.
        unsafe { libc::raise(*signal) };
    }
    unread(wait);
    // SAFETY: a set made here, and this thread's own mask.
    unsafe {
        let mut termination: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut termination);
        libc::sigaddset(&raw mut termination, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &raw const termination, std::ptr::null_mut());
        libc::raise(libc::SIGTERM);
        drop(terminal);
        println!("CLOSED");
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const termination, std::ptr::null_mut());
    }
    println!("OUTLIVED");
}

/// A second signal while the terminal is given back, stuck: it takes nothing
/// at all.
#[cfg(target_os = "linux")]
fn given_back() {
    use rustnative_tui::term::Terminal as _;
    let mut terminal = rustnative_tui::term::open().expect("a terminal");
    // SAFETY: a signal to this process, which handles it.
    unsafe { libc::raise(libc::SIGTERM) };
    // A byte at a time, or there is room left for a short sequence. The last
    // one waits a second, so the next signal is a second request.
    while terminal.write(b"x").is_ok() {}
    std::thread::spawn(|| {
        unread(Duration::from_millis(300));
        // SAFETY: as above.
        unsafe { libc::raise(libc::SIGTERM) };
    });
    terminal.restore();
    println!("SURVIVED");
}

/// A session that was hung up and closed, and one after it, both outlived by
/// the process, longer than the bound its parent set.
#[cfg(target_os = "linux")]
fn hung_up() {
    let terminal = rustnative_tui::term::open().expect("a terminal");
    // SAFETY: a signal to this process, which handles it.
    unsafe { libc::raise(libc::SIGHUP) };
    drop(terminal);
    let terminal = rustnative_tui::term::open().expect("a terminal again");
    unread(Duration::from_millis(2_500));
    drop(terminal);
    println!("OUTLIVED");
}

/// A shell with job control and one job, [`Probe`]: takes the terminal back
/// when the job stops, says how it finds it, and continues the job at the
/// next line.
#[cfg(unix)]
fn shell() {
    use std::os::unix::process::CommandExt as _;
    let mut command = std::process::Command::new(std::env::current_exe().expect("this binary"));
    command.args(pty::child_arguments("probe"));
    // SAFETY: plain libc calls on this process, which is a scenario's own,
    // and async-signal-safe ones in the child before it runs the binary.
    let job = unsafe {
        // A shell hands the terminal over from the background.
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        command.pre_exec(|| {
            if libc::setpgid(0, 0) < 0 || libc::tcsetpgrp(0, libc::getpid()) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::signal(libc::SIGTTOU, libc::SIG_DFL);
            Ok(())
        });
        #[allow(clippy::zombie_processes, reason = "`waitpid` below, which reports stops too")]
        let child = command.spawn().expect("start the job");
        i32::try_from(child.id()).expect("a process id")
    };
    for stops in 1.. {
        let mut status = 0;
        // SAFETY: waiting for this process's child, and taking the terminal
        // it had.
        unsafe {
            libc::waitpid(job, &raw mut status, libc::WUNTRACED);
            libc::tcsetpgrp(0, libc::getpgrp());
        }
        if !libc::WIFSTOPPED(status) {
            break;
        }
        println!("STOPPED {stops} {}.", terminal_state());
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).expect("a line");
        // SAFETY: handing the terminal to this process's own job.
        unsafe {
            libc::tcsetpgrp(0, job);
            libc::kill(-job, libc::SIGCONT);
        }
    }
    println!("SHELL {}.", terminal_state());
}

/// The variable that has the child keep crash reports, in the folder it
/// names.
const CRASHES: &str = "RUSTNATIVE_TEST_CRASHES";

/// The child: runs its scenario, then reports how it left the terminal.
#[test]
fn child() {
    let Some(scenario) = pty::scenario() else { return };
    if let Some(folder) = std::env::var_os(CRASHES) {
        rustnative_core::crash::install_in(folder.into(), "1.0.0").expect("keep crash reports");
    }
    match scenario.as_str() {
        #[cfg(any(target_os = "linux", windows))]
        "cycles" => return cycles(),
        #[cfg(unix)]
        "retaken" => return retaken(),
        // The bound on a second request is by time, and only where one
        // `SIGTERM` came before: a hang-up needs no clock.
        #[cfg(unix)]
        "pending-again" => return left_pending(&[libc::SIGHUP], Duration::ZERO),
        #[cfg(unix)]
        "pending-first" => return left_pending(&[], Duration::ZERO),
        #[cfg(unix)]
        "pending-later" => {
            return left_pending(&[libc::SIGTERM], Duration::from_millis(1_100));
        }
        #[cfg(target_os = "linux")]
        "given-back" => return given_back(),
        #[cfg(target_os = "linux")]
        "hung-up" => return hung_up(),
        #[cfg(unix)]
        "shell" => return shell(),
        _ => {}
    }
    println!("BEFORE {}", terminal_state());
    println!(
        "SESSION {}",
        if std::env::var_os("SSH_CONNECTION").is_some() { "ssh" } else { "local" }
    );
    if scenario == "raw-panic" {
        // A panic outside every boundary, with the terminal held: only the
        // panic hook stands between it and a ruined terminal.
        let mut terminal = rustnative_tui::term::open().expect("a terminal");
        rustnative_tui::term::Terminal::write(
            &mut terminal,
            b"\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?2004hheld",
        )
        .expect("write");
        std::thread::sleep(Duration::from_millis(300));
        panic!("raw panic with the terminal held");
    }
    let mut first = Ok(());
    let mut probe = Probe::new(());
    if scenario == "twice" {
        // A program that hands the terminal to a screen, takes it back,
        // and hands it over again. The first outcome joins the last line:
        // ConPTY repaints over anything printed between the two.
        let application = Application::new(Probe::new(()), Window::new("Probe", Size::new(0, 0)));
        first = TuiPlatform::new().run(application);
        probe.greeting = "hello again";
    }
    let window = Window::new("Probe", Size::new(0, 0));
    let mut application = match scenario.as_str() {
        "flood" => Application::new(Flood::new(()), window),
        "unsaved" => Application::with_services(
            Saving,
            window,
            Services::default().with_state_store(Arc::new(Full)),
        ),
        #[cfg(unix)]
        "slow-save" => Application::with_services(
            Saving,
            window,
            Services::default().with_state_store(Arc::new(Slow)),
        ),
        _ => Application::new(probe, window),
    };
    if scenario == "contained" {
        application.set_panic_policy(PanicPolicy::ReportAndContinue);
    }
    let outcome = first.and(TuiPlatform::new().run(application));
    println!("AFTER {}", terminal_state());
    match outcome {
        Ok(()) => println!("RESULT ok"),
        Err(error) => println!("RESULT err {error}"),
    }
}

// ----------------------------------------------------------------------
// The parent
// ----------------------------------------------------------------------

/// Everything a session turns on is off again, and the shell's screen is
/// back.
fn assert_restored(terminal: &pty::Pty) {
    let emulator = &terminal.screen.emulator;
    assert!(
        !emulator.on_alternate_screen(),
        "left the alternate screen:\n{}",
        terminal.screen.text()
    );
    assert!(emulator.mode(25), "the cursor is shown again");
    assert!(emulator.mode(7), "autowrap is back on");
    for mode in [1000, 1002, 1003, 1006, 1004, 2004, 2026] {
        assert!(
            !emulator.mode(mode) || set_by_host(terminal, mode),
            "mode {mode} was turned off; the pty's output began {:?}",
            String::from_utf8_lossy(
                &terminal.screen.output[..terminal.screen.output.len().min(300)]
            )
        );
    }
    assert_eq!(emulator.kitty_flags(), 0);
}

/// Whether the pty itself turned `mode` on before the child's first line:
/// newer `ConPTY` asks its own terminal for focus reports (`?1004h`) when it
/// starts, and that mode is the host's, not one a session left behind.
fn set_by_host(terminal: &pty::Pty, mode: u16) -> bool {
    let output = String::from_utf8_lossy(&terminal.screen.output);
    let before = output.split_once("BEFORE").map_or(&*output, |(before, _)| before);
    cfg!(windows) && before.contains(&format!("\x1b[?{mode}h"))
}

#[cfg(unix)]
fn assert_cooked(terminal: &pty::Pty) {
    let flags = terminal.local_flags();
    assert!(
        flags & libc::ICANON != 0 && flags & libc::ECHO != 0,
        "the terminal is back in cooked mode"
    );
}

/// The BEFORE and AFTER lines the child printed agree.
fn assert_same_mode(terminal: &pty::Pty) {
    // From everything written, not the screen: the line may have scrolled
    // away by the time the application is done.
    let text = String::from_utf8_lossy(&terminal.screen.output).into_owned();
    let after_marker = |marker: &str| {
        text.split(marker)
            .nth(1)
            .and_then(|rest| rest.split(['\r', '\n', '\u{1b}']).next())
            .map(str::trim)
    };
    let (before, after) = (after_marker("BEFORE "), after_marker("AFTER "));
    assert!(
        before.is_some() && before == after,
        "the mode was restored: {before:?} → {after:?}\n{text}"
    );
}

fn start(columns: u16, rows: u16) -> pty::Pty {
    let mut terminal = pty::Pty::spawn("probe", columns, rows);
    assert!(
        terminal.wait_for("hello pty", WAIT),
        "the application started:\n{}",
        terminal.screen.text()
    );
    terminal
}

#[test]
fn a_session_takes_the_terminal_and_gives_it_back() {
    let mut terminal = start(60, 16);
    terminal.pump(Duration::from_millis(300));
    assert!(terminal.screen.emulator.mode(2004), "bracketed paste is on");
    assert!(terminal.screen.emulator.mode(1004), "focus reporting is on");
    if cfg!(unix) {
        assert!(terminal.screen.emulator.on_alternate_screen());
        assert!(terminal.screen.emulator.mode(1006), "SGR mouse is on");
        assert!(!terminal.screen.emulator.mode(7), "autowrap is off while it runs");
    }
    terminal.send(&[0x03]); // Ctrl+C: close
    let status = terminal.wait_exit(WAIT);
    assert!(status.is_some(), "Ctrl+C ended it");
    assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    assert_restored(&terminal);
    assert_same_mode(&terminal);
    #[cfg(unix)]
    assert_cooked(&terminal);
}

// U36 R6: an error was written into the screen the application draws.
#[test]
fn an_error_waits_until_the_terminal_is_given_back() {
    const ERROR: &str = "an error while the screen was taken";
    let mut terminal = start(60, 16);
    terminal.send(b"z");
    assert!(terminal.wait_for("Character('z')", WAIT), "{}", terminal.screen.text());
    terminal.pump(Duration::from_millis(300));
    assert!(!String::from_utf8_lossy(&terminal.screen.output).contains(ERROR));
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    assert!(terminal.screen.text().contains(ERROR), "{}", terminal.screen.text());
}

#[test]
fn a_panic_restores_the_terminal() {
    let mut terminal = start(60, 16);
    terminal.send(b"\t\r"); // focus Boom, press it
    assert!(
        terminal.wait_exit(WAIT).is_some(),
        "the panic ended the run:\n{}",
        terminal.screen.text()
    );
    assert!(terminal.wait_for("RESULT err", WAIT), "{}", terminal.screen.text());
    assert!(
        terminal.screen.text().contains("panicked on purpose"),
        "the report shows on the restored screen"
    );
    assert_restored(&terminal);
    assert_same_mode(&terminal);
    #[cfg(unix)]
    assert_cooked(&terminal);
}

/// The mode the child showed last, from its `mode [...]` label.
fn shown_mode(terminal: &pty::Pty) -> Option<String> {
    let text = terminal.screen.text();
    let (_, rest) = text.rsplit_once("mode [")?;
    Some(rest.split_once(']')?.0.to_owned())
}

// L6-F1: the verify6 assertion — after a panic the policy contains, the
// terminal is as the session set it, and a key arrives without Enter.
#[test]
fn a_contained_panic_leaves_the_terminal_raw() {
    let mut terminal = pty::Pty::spawn("contained", 60, 16);
    assert!(terminal.wait_for("hello pty", WAIT), "{}", terminal.screen.text());
    terminal.pump(Duration::from_millis(300));
    let before = shown_mode(&terminal).expect("the mode is shown");
    terminal.send(b"\t\r"); // focus Boom, press it: the policy continues
    terminal.pump(Duration::from_millis(500));
    terminal.send(b"x");
    assert!(
        terminal.wait_for("text [x]", WAIT),
        "the key reached the application without Enter:\n{}",
        terminal.screen.text()
    );
    assert_eq!(shown_mode(&terminal), Some(before), "the console mode is unchanged");
    #[cfg(unix)]
    assert_eq!(terminal.local_flags() & (libc::ICANON | libc::ECHO), 0, "still raw");
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    assert_restored(&terminal);
    assert_same_mode(&terminal);
}

// The review of L6-F1's repair: what was typed while the terminal was given back
// was thrown away as it was taken again, the start of a paste too.
#[cfg(unix)]
#[test]
fn what_was_typed_while_the_terminal_was_given_back_is_read() {
    let mut terminal = start(60, 16);
    terminal.pump(Duration::from_millis(300));
    terminal.send(b"W");
    assert!(terminal.wait_for("AWAY", WAIT), "{}", terminal.screen.text());
    terminal.send(b"xy");
    assert!(terminal.wait_for("text [Wxy]", WAIT), "{}", terminal.screen.text());
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert_same_mode(&terminal);
    assert_cooked(&terminal);
}

// L6-F1, P1: the panic hook gave the terminal back for a panic the
// application caught itself, and nothing took it again: the keys waited for
// Enter and the frames were drawn on the shell's screen.
#[test]
fn a_terminal_given_back_under_a_run_that_goes_on_is_taken_again() {
    let left = ["caught by the application", "shown by another program"];
    let mut terminal = start(60, 16);
    terminal.pump(Duration::from_millis(300));
    let before = shown_mode(&terminal).expect("the mode is shown");
    let mut typed = String::new();
    for (how, left) in GIVEN_BACK.iter().zip(left) {
        terminal.send(how.as_bytes());
        typed.push_str(how);
        let shown = format!("text [{typed}]");
        assert!(terminal.wait_for(&shown, WAIT), "{how}:\n{}", terminal.screen.text());
        terminal.pump(Duration::from_millis(300));
        // Without Enter, and drawn where the application draws.
        terminal.send(b"x");
        typed.push('x');
        let shown = format!("text [{typed}]");
        assert!(terminal.wait_for(&shown, WAIT), "{how}:\n{}", terminal.screen.text());
        assert_eq!(shown_mode(&terminal), Some(before.clone()), "{how}: the mode is unchanged");
        if cfg!(unix) {
            let emulator = &terminal.screen.emulator;
            assert!(emulator.on_alternate_screen(), "{how}: the application's own screen");
            for mode in [1004, 1006, 2004] {
                assert!(emulator.mode(mode), "{how}: mode {mode} is on again");
            }
            let screen = emulator.screen().text();
            assert!(screen.contains("hello pty") && screen.contains(&shown), "{how}:\n{screen}");
            assert!(!screen.contains(left), "{how}: drawn over:\n{screen}");
            assert!(emulator.main_screen().text().contains(left), "{how}: kept for the shell");
        }
        #[cfg(unix)]
        assert_eq!(terminal.local_flags() & (libc::ICANON | libc::ECHO), 0, "{how}: raw");
    }
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    assert!(terminal.screen.text().contains("caught by the application"), "it can be read");
    assert_restored(&terminal);
    assert_same_mode(&terminal);
    #[cfg(unix)]
    assert_cooked(&terminal);
}

// Found by the test above: once the guard said that it contains a panic, the
// terminal was not given back, and the report stayed on the application's
// screen, over what it had drawn.
#[test]
fn a_report_printed_on_the_applications_screen_is_drawn_over() {
    let mut terminal = start(60, 16);
    terminal.pump(Duration::from_millis(300));
    let mut typed = String::new();
    for how in REPORTED {
        let before = terminal.screen.text();
        terminal.send(how.as_bytes());
        let was = format!("text [{typed}]");
        typed.push_str(how);
        let shown = format!("text [{typed}]");
        assert!(terminal.wait_for(&shown, WAIT), "{how}:\n{}", terminal.screen.text());
        let rest = |screen: &str| -> Vec<String> {
            let lines = screen.lines().map(str::trim).filter(|line| !line.starts_with("key ["));
            lines.map(str::to_owned).collect()
        };
        let expected = rest(&before.replace(&was, &shown));
        // Each waits for output, and 50 ms at most.
        for _ in 0..200 {
            if rest(&terminal.screen.text()) == expected {
                break;
            }
            terminal.pump(Duration::from_millis(50));
        }
        let screen = terminal.screen.text();
        assert_eq!(rest(&screen), expected, "{how}:\n{screen}");
        if cfg!(unix) {
            assert!(terminal.screen.emulator.on_alternate_screen(), "{how}: its own screen");
        }
    }
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    assert_restored(&terminal);
    assert_same_mode(&terminal);
}

#[test]
fn a_panic_outside_every_boundary_restores_the_terminal() {
    let mut terminal = pty::Pty::spawn("raw-panic", 60, 16);
    assert!(terminal.wait_for("held", WAIT), "{}", terminal.screen.text());
    assert!(terminal.wait_exit(WAIT).is_some());
    assert!(
        terminal.wait_for("raw panic with the terminal held", WAIT),
        "{}",
        terminal.screen.text()
    );
    assert_restored(&terminal);
    #[cfg(unix)]
    assert_cooked(&terminal);
}

/// Runs `scenario` with crash capture on: `drive` is the person at the
/// terminal until the run ends. The reports it left.
#[cfg(unix)]
fn reports_of(
    scenario: &str,
    drive: impl FnOnce(&mut pty::Pty),
) -> Vec<rustnative_core::crash::CrashReport> {
    static RUNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let folder =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("terminal-crashes-{run}"));
    if folder.exists() {
        std::fs::remove_dir_all(&folder).expect("the last run's reports");
    }
    let set = [(CRASHES, folder.to_str().expect("UTF-8"))];
    let mut terminal = pty::Pty::spawn_with(scenario, 60, 16, &set);
    drive(&mut terminal);
    assert!(terminal.wait_exit(WAIT).is_some(), "it ended:\n{}", terminal.screen.text());
    assert_restored(&terminal);
    rustnative_core::crash::reports(&folder)
}

// Plan 6.1 step 3: panics the policy contains, one after the other in the
// terminal's own callback, are one diagnostic, and the run goes on.
#[cfg(unix)]
#[test]
fn contained_panics_in_a_callback_leave_one_bounded_report() {
    let reports = reports_of("contained", |terminal| {
        assert!(terminal.wait_for("hello pty", WAIT), "{}", terminal.screen.text());
        terminal.send(b"\t"); // focus Boom
        for typed in ["text [x]", "text [xx]", "text [xxx]"] {
            terminal.send(b"\rx"); // press it, and the run goes on
            assert!(terminal.wait_for(typed, WAIT), "{typed}: {}", terminal.screen.text());
        }
        terminal.send(&[0x03]);
        assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    });
    assert_eq!(reports.len(), 1, "three panics within the interval, one report: {reports:#?}");
    assert!(reports[0].contained && reports[0].dump.is_none(), "{:#?}", reports[0]);
    let expected = "panicked in the terminal loop: a component panicked on purpose";
    assert!(reports[0].message.contains(expected), "{:#?}", reports[0]);
}

// Plan 6.1 step 3: a panic that ends the run is one crash report, whether
// an event, a render, or nothing the session guards raised it. A render that
// panics again as the application is told of the end (finding 4 of the hosts'
// second pass) is reported as what it is: it ended nothing.
#[cfg(unix)]
#[test]
fn a_panic_that_ends_the_run_leaves_one_crash_report() {
    for (scenario, shown, typed, message, again) in [
        (
            "probe",
            "hello pty",
            &b"\t\r"[..],
            "the terminal loop: a component panicked on purpose",
            0,
        ),
        ("probe", "hello pty", b"P", "the terminal loop: a render panicked on purpose", 1),
        ("raw-panic", "held", b"", "raw panic with the terminal held", 0),
    ] {
        let reports = reports_of(scenario, |terminal| {
            assert!(terminal.wait_for(shown, WAIT), "{}", terminal.screen.text());
            terminal.send(typed);
        });
        let (contained, crashes): (Vec<_>, Vec<_>) =
            reports.into_iter().partition(|report| report.contained);
        assert_eq!(crashes.len(), 1, "{message}: {crashes:#?}");
        assert!(crashes[0].message.contains(message), "{:#?}", crashes[0]);
        assert_eq!(contained.len(), again, "{message}: {contained:#?}");
        assert!(contained.iter().all(|report| report.message.contains("the end of the run")));
    }
}

#[test]
fn a_resize_is_followed() {
    let mut terminal = start(60, 16);
    assert!(terminal.wait_for("size 60x16", WAIT), "{}", terminal.screen.text());
    terminal.resize(72, 20);
    assert!(terminal.wait_for("size 72x20", WAIT), "{}", terminal.screen.text());
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert_restored(&terminal);
}

/// Every key the terminal reports reaches the application as the portable
/// key, with its modifiers — through the real driver (and, on Windows,
/// through the console's own translation to input records and back).
#[test]
fn every_key_the_terminal_reports_is_decoded() {
    let mut terminal = start(70, 16);
    let none = KeyModifiers::default();
    let shift = KeyModifiers { shift: true, ..none };
    let ctrl = KeyModifiers { ctrl: true, ..none };
    let alt = KeyModifiers { alt: true, ..none };
    let cases: Vec<(KeyCode, KeyModifiers, &str)> = vec![
        (KeyCode::ArrowUp, none, "ArrowUp"),
        (KeyCode::ArrowDown, none, "ArrowDown"),
        (KeyCode::ArrowLeft, none, "ArrowLeft"),
        (KeyCode::ArrowRight, none, "ArrowRight"),
        (KeyCode::ArrowRight, ctrl, "ArrowRight ctrl"),
        (KeyCode::ArrowLeft, shift, "ArrowLeft shift"),
        (KeyCode::Home, none, "Home"),
        (KeyCode::End, none, "End"),
        (KeyCode::PageUp, none, "PageUp"),
        (KeyCode::PageDown, none, "PageDown"),
        (KeyCode::Insert, none, "Insert"),
        (KeyCode::Delete, none, "Delete"),
        (KeyCode::Delete, ctrl, "Delete ctrl"),
        (KeyCode::Backspace, none, "Backspace"),
        (KeyCode::Enter, none, "Enter"),
        (KeyCode::Escape, none, "Escape"),
        (KeyCode::Function(1), none, "Function(1)"),
        (KeyCode::Function(4), none, "Function(4)"),
        (KeyCode::Function(5), none, "Function(5)"),
        (KeyCode::Function(12), none, "Function(12)"),
        (KeyCode::Character('a'), ctrl, "Character('a') ctrl"),
        (KeyCode::Character('x'), alt, "Character('x') alt"),
        (KeyCode::Character('q'), none, "Character('q')"),
    ];
    for (key, modifiers, shown) in cases {
        terminal.send(&rustnative_tui::harness::key_bytes(key, modifiers));
        let expected = format!("key [{shown}]");
        assert!(
            terminal.wait_for(&expected, WAIT),
            "{key:?} {modifiers:?} reached the application as {expected}:\n{}",
            terminal.screen.text()
        );
    }
    terminal.send("é日".as_bytes());
    assert!(
        terminal.wait_for("text [qé日]", WAIT),
        "text arrives whole:\n{}",
        terminal.screen.text()
    );
    terminal.send(b"\x1b[200~pasted\x1b[201~");
    assert!(terminal.wait_for("text [qé日pasted]", WAIT), "{}", terminal.screen.text());
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert_restored(&terminal);
}

#[cfg(unix)]
#[test]
fn a_terminating_signal_ends_the_run_cleanly() {
    let mut terminal = start(60, 16);
    terminal.kill(libc::SIGTERM);
    assert!(terminal.wait_exit(WAIT).is_some(), "SIGTERM ended it");
    assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    assert_restored(&terminal);
    assert_cooked(&terminal);
}

#[cfg(unix)]
#[test]
fn a_second_signal_restores_a_stuck_application() {
    let mut terminal = pty::Pty::spawn("stuck", 60, 16);
    assert!(terminal.wait_for("hello pty", WAIT), "{}", terminal.screen.text());
    terminal.send(b"\t\r"); // the component now sleeps in `update`
    std::thread::sleep(Duration::from_millis(500));
    terminal.kill(libc::SIGTERM);
    std::thread::sleep(Duration::from_millis(1_500));
    terminal.kill(libc::SIGTERM);
    let status = terminal.wait_exit(WAIT).expect("the second signal ended it");
    assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{status:?}");
    assert_restored(&terminal);
    assert_cooked(&terminal);
}

/// `SIGTSTP` gives the terminal back (cooked mode, the shell's screen) and
/// stops; continuing retakes it and redraws. The child here is alone in its
/// session — an orphaned process group, where POSIX discards stop signals —
/// so it is not actually stopped, and what is checked is the sequence: the
/// restoration written, then the session's modes and a full frame again.
#[cfg(unix)]
#[test]
fn a_stop_gives_the_terminal_back_and_retakes_it() {
    let mut terminal = start(60, 16);
    terminal.pump(Duration::from_millis(300));
    let mark = terminal.screen.output.len();
    terminal.kill(libc::SIGTSTP);
    let started = std::time::Instant::now();
    let retaken = loop {
        terminal.pump(Duration::from_millis(20));
        let after = String::from_utf8_lossy(&terminal.screen.output[mark..]).into_owned();
        let left = after.find("\x1b[?1049l");
        let back =
            left.and_then(|at| after.get(at..)?.find("\x1b[?1049h").map(|offset| at + offset));
        if let (Some(_), Some(_)) = (left, back) {
            // Retaken, the screen was cleared and drawn again in full.
            let shown = terminal.screen.emulator.screen().text().contains("hello pty");
            if shown || started.elapsed() > WAIT {
                break shown;
            }
        }
        assert!(started.elapsed() < WAIT * 2, "no give-back and retake in {after:?}");
    };
    assert!(
        retaken,
        "the screen was redrawn after retaking it: {:?}",
        String::from_utf8_lossy(&terminal.screen.output[mark..])
    );
    assert!(terminal.screen.emulator.on_alternate_screen());
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert_restored(&terminal);
    assert_cooked(&terminal);
}

#[cfg(windows)]
#[test]
fn closing_the_console_ends_the_run() {
    let mut terminal = start(60, 16);
    terminal.close_console();
    assert!(terminal.wait_exit(WAIT).is_some(), "closing the console ended the application");
}

/// The same application on a terminal reached over SSH
/// (`tools/tui-session.sh ssh`, which starts a private `sshd` and names it
/// in `RUSTNATIVE_TUI_SSH`): the child runs on the pty `sshd` allocates, its
/// questions and input cross the SSH channel, and a resize here reaches it
/// as the SSH window-change it becomes.
#[cfg(unix)]
#[test]
#[ignore = "needs an SSH server: tools/tui-session.sh ssh"]
fn over_ssh() {
    let Ok(target) = std::env::var("RUSTNATIVE_TUI_SSH") else {
        panic!("RUSTNATIVE_TUI_SSH names the server: run tools/tui-session.sh ssh");
    };
    let mut terminal = pty::Pty::spawn_over_ssh(&target, "probe", 70, 16);
    assert!(terminal.wait_for("hello pty", WAIT), "{}", terminal.screen.text());
    assert!(terminal.screen.text().contains("SESSION ssh"), "the far side knows it is remote");
    assert!(terminal.screen.emulator.on_alternate_screen());
    for (bytes, shown) in [
        (b"\x1b[1;5C".as_slice(), "key [ArrowRight ctrl]"),
        (b"\x1bOP".as_slice(), "key [Function(1)]"),
        (b"\x1b[3~".as_slice(), "key [Delete]"),
    ] {
        terminal.send(bytes);
        assert!(terminal.wait_for(shown, WAIT), "{shown}:\n{}", terminal.screen.text());
    }
    terminal.send("é日".as_bytes());
    terminal.send(b"\x1b[200~over ssh\x1b[201~");
    assert!(terminal.wait_for("text [é日over ssh]", WAIT), "{}", terminal.screen.text());
    terminal.resize(72, 20);
    assert!(terminal.wait_for("size 72x20", WAIT), "{}", terminal.screen.text());
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    assert_restored(&terminal);
    assert_same_mode(&terminal);
}

// The first run draws its screen once more when the terminal has answered, or
// has not in time. That was taken for the second run's picture, and the second
// Ctrl+C was sent to the first run: the second waits for its own text.
#[test]
fn the_terminal_can_be_taken_again_after_it_was_given_back() {
    let mut terminal = pty::Pty::spawn("twice", 60, 16);
    for greeting in ["hello pty", "hello again"] {
        until(&mut terminal, greeting, |terminal| terminal.screen.text().contains(greeting));
        terminal.send(&[0x03]);
    }
    let ended = terminal.wait_exit(WAIT).is_some();
    assert!(ended, "it ended:\n{}\n{:?}", terminal.screen.text(), output(&terminal));
    assert!(terminal.wait_for("RESULT ok", WAIT), "{}", terminal.screen.text());
    assert_restored(&terminal);
}

/// Everything the child wrote so far.
fn output(terminal: &pty::Pty) -> String {
    String::from_utf8_lossy(&terminal.screen.output).into_owned()
}

/// Pumps until `done`, or fails naming `what`: a thousand waits of at most
/// 20 ms, so nothing here reads the clock.
fn until(terminal: &mut pty::Pty, what: &str, done: impl Fn(&pty::Pty) -> bool) {
    for _ in 0..1_000 {
        if done(terminal) {
            return;
        }
        terminal.pump(Duration::from_millis(20));
    }
    panic!("never {what}:\n{}\n{:?}", terminal.screen.text(), output(terminal));
}

// U17, L6-F3, L6-F35: each way a run ends, on a real terminal. The exits
// with a test of their own above (Ctrl+C, a component's panic, a panic
// outside every boundary, SIGTERM, a second signal, a closed console) are
// not repeated.
#[test]
fn every_way_a_run_ends_gives_the_terminal_back() {
    let typed: [(&[u8], &str); 2] = [
        (b"P", "RESULT err a component panicked: a render panicked on purpose"),
        (b"D", "RESULT err the rendered tree cannot be realized"),
    ];
    for (keys, result) in typed {
        let mut terminal = start(80, 16);
        terminal.send(keys);
        until(&mut terminal, result, |terminal| output(terminal).contains(result));
        assert!(terminal.wait_exit(WAIT).is_some());
        assert_restored(&terminal);
        assert_same_mode(&terminal);
    }
    #[cfg(unix)]
    for signal in [libc::SIGHUP, libc::SIGQUIT, libc::SIGINT] {
        let mut terminal = start(80, 16);
        terminal.kill(signal);
        until(&mut terminal, "ended by a signal", |terminal| {
            output(terminal).contains("RESULT ok")
        });
        assert!(terminal.wait_exit(WAIT).is_some());
        assert_restored(&terminal);
        assert_same_mode(&terminal);
        assert_cooked(&terminal);
    }
}

// L6-F8: a save that failed at a signal or at the end was dropped. It is
// said once the terminal is back, not over the application's screen.
#[test]
fn a_state_that_was_not_saved_is_said_on_the_shells_screen() {
    let mut terminal = pty::Pty::spawn("unsaved", 100, 16);
    assert!(terminal.wait_for("hello pty", WAIT), "{}", terminal.screen.text());
    #[cfg(unix)]
    terminal.kill(libc::SIGTERM);
    #[cfg(windows)]
    terminal.send(&[0x03]);
    until(&mut terminal, "the loss returned", |terminal| {
        output(terminal).contains("RESULT err the final state was not saved")
    });
    assert!(terminal.wait_exit(WAIT).is_some());
    #[cfg(unix)]
    {
        let shell = terminal.screen.emulator.main_screen().text();
        assert!(shell.contains("state was not saved (Terminating)"), "said there:\n{shell}");
    }
    assert_restored(&terminal);
}

// Plan 6.3, U17: nothing is left open, and the mode is the same after each.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_hundred_runs_leave_no_handle_open_and_the_mode_as_it_was() {
    let mut terminal = pty::Pty::spawn("cycles", 60, 16);
    until(&mut terminal, "done", |terminal| output(terminal).contains("HANDLES "));
    assert!(terminal.wait_exit(WAIT).is_some());
    let said = output(&terminal);
    let counts: Vec<&str> = said
        .split("HANDLES ")
        .nth(1)
        .and_then(|rest| rest.split('.').next())
        .map(|counts| counts.split(' ').collect())
        .unwrap_or_default();
    assert!(counts.len() == 2 && counts[0] == counts[1], "before and after: {counts:?}");
    assert_restored(&terminal);
}

// U45 review, R8: taking the terminal back after a stop forgot the signal
// before it, so a stuck application needed a third.
#[cfg(unix)]
#[test]
fn a_termination_before_a_stop_still_counts_after_it() {
    let mut terminal = pty::Pty::spawn("retaken", 60, 16);
    let status = terminal.wait_exit(WAIT).expect("the second signal ended it");
    assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{status:?}\n{}", output(&terminal));
    assert_restored(&terminal);
    assert_cooked(&terminal);
}

// U45 review, probe 5: closing a terminal hangs a job up twice (its shell,
// and the kernel once the shell is gone), and the second ended the
// application in the middle of saving.
#[cfg(unix)]
#[test]
fn a_second_hangup_lets_a_slow_save_finish() {
    let mut terminal = pty::Pty::spawn("slow-save", 80, 16);
    assert!(terminal.wait_for("hello pty", WAIT), "{}", terminal.screen.text());
    terminal.kill(libc::SIGHUP);
    until(&mut terminal, "saving", |terminal| output(terminal).contains("SAVING"));
    // The save takes a while, well inside the bound, and long enough for
    // another `SIGTERM` to be a second request.
    for _ in 0..75 {
        terminal.pump(Duration::from_millis(20));
    }
    terminal.kill(libc::SIGHUP);
    terminal.until_signals_arrived(WAIT);
    // One for each save there may be, and a newline for a terminal already
    // in cooked mode.
    terminal.send(b"!!!!\n");
    let status = terminal.wait_exit(WAIT).expect("it ended");
    assert_eq!(status.code(), Some(0), "{status:?}\n{}", output(&terminal));
    assert!(output(&terminal).contains("SAVED"), "{}", output(&terminal));
    assert!(output(&terminal).contains("RESULT ok"), "{}", output(&terminal));
    assert_restored(&terminal);
    assert_cooked(&terminal);
}

// U43 review A, R1: a wrapper forwards the signal its child got from the
// process group too, and the second ended the application while it saved.
// Two different ones, as two of one kind may be delivered as one.
#[cfg(unix)]
#[test]
fn one_request_to_end_that_arrives_twice_lets_the_save_finish() {
    let mut terminal = pty::Pty::spawn("slow-save", 80, 16);
    assert!(terminal.wait_for("hello pty", WAIT), "{}", terminal.screen.text());
    terminal.kill(libc::SIGINT);
    terminal.kill(libc::SIGTERM);
    until(&mut terminal, "saving", |terminal| output(terminal).contains("SAVING"));
    terminal.until_signals_arrived(WAIT);
    terminal.send(b"!!!!\n");
    let status = terminal.wait_exit(WAIT).expect("it ended");
    assert_eq!(status.code(), Some(0), "{status:?}\n{}", output(&terminal));
    assert!(output(&terminal).contains("SAVED"), "{}", output(&terminal));
    assert!(output(&terminal).contains("RESULT ok"), "{}", output(&terminal));
    assert_restored(&terminal);
    assert_cooked(&terminal);
}

// Seen under load: the second of two signals was still pending when the run
// had ended, and killed the process after it, state saved and all.
#[cfg(unix)]
#[test]
fn a_pending_signal_of_the_same_request_ends_with_the_session() {
    let mut terminal = pty::Pty::spawn("pending-again", 60, 16);
    let status = terminal.wait_exit(WAIT).expect("it ended");
    assert_eq!(status.code(), Some(0), "{status:?}\n{}", output(&terminal));
    assert!(output(&terminal).contains("OUTLIVED"), "{}", output(&terminal));
}

// What the session was not asked is the application's to hear.
#[cfg(unix)]
#[test]
fn a_pending_signal_that_is_a_request_of_its_own_reaches_the_application() {
    use std::os::unix::process::ExitStatusExt as _;
    for scenario in ["pending-first", "pending-later"] {
        let mut terminal = pty::Pty::spawn(scenario, 60, 16);
        let status = terminal.wait_exit(WAIT).expect("it ended");
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{scenario}: {status:?}");
        assert!(output(&terminal).contains("CLOSED"), "{}", output(&terminal));
        assert!(!output(&terminal).contains("OUTLIVED"), "{}", output(&terminal));
    }
}

// U45 re-review 1, N1: a component that never returned kept the process
// alive, at full speed, long after its terminal's window was closed.
#[cfg(target_os = "linux")]
#[test]
fn a_stuck_application_does_not_outlive_its_closed_terminal() {
    let bound = &[("RUSTNATIVE_TUI_HANGUP_SECONDS", "2")];
    let mut terminal = pty::Pty::spawn_with("looping", 60, 16, bound);
    assert!(terminal.wait_for("hello pty", WAIT), "{}", terminal.screen.text());
    terminal.send(b"\t\r");
    until(&mut terminal, "looping", |terminal| output(terminal).contains("LOOPING"));
    terminal.hang_up();
    let status = terminal.wait_exit(WAIT).expect("it ended");
    assert_eq!(status.code(), Some(128 + libc::SIGHUP), "{status:?}");
}

// U45 re-review 1, N1: the bound is the session's that was hung up, not the
// process's, nor the next session's.
#[cfg(target_os = "linux")]
#[test]
fn a_session_that_closed_after_a_hangup_leaves_the_process_alone() {
    let bound = &[("RUSTNATIVE_TUI_HANGUP_SECONDS", "1")];
    let mut terminal = pty::Pty::spawn_with("hung-up", 60, 16, bound);
    let status = terminal.wait_exit(WAIT).expect("it ended by itself");
    assert_eq!(status.code(), Some(0), "{status:?}\n{}", output(&terminal));
    assert!(output(&terminal).contains("OUTLIVED"), "{}", output(&terminal));
}

/// Types `keys` letters into `flood`, one a frame, and reads nothing: every
/// one is a screenful, and the terminal soon takes no more.
#[cfg(target_os = "linux")]
fn stall(terminal: &mut pty::Pty, keys: usize) {
    for _ in 0..keys {
        terminal.send(b"x");
        unread(Duration::from_millis(40));
    }
}

/// Lets the child run for `duration`, reading nothing it writes.
#[cfg(unix)]
fn unread(duration: Duration) {
    std::thread::sleep(duration);
}

// U45 review, R1 (probe 2): a second signal while the first one's give-back
// was writing to a stalled terminal ended the process with the shell's
// terminal still raw. (That the descriptor is blocking again cannot be seen
// from here: the flag is on the child's own opening of it.)
#[cfg(target_os = "linux")]
#[test]
fn a_second_signal_while_the_terminal_is_given_back_leaves_it_cooked() {
    let mut terminal = pty::Pty::spawn("given-back", 60, 16);
    let status = (0..1_000).find_map(|_| {
        unread(Duration::from_millis(20));
        terminal.exited()
    });
    let status = status.expect("the second signal ended it");
    assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{status:?}");
    assert_cooked(&terminal);
}

// L6-F49, L6-F50: with a shell's job control and a terminal that has the
// kitty keyboard, each stop pushed twice and popped once, so the shell got
// keys it could not read.
#[cfg(unix)]
#[test]
fn a_stopped_job_leaves_the_shell_its_own_keyboard_and_title() {
    use rustnative_tui::emulator::{Answers, Emulator};
    use rustnative_tui::encode::seq;

    let mut terminal = pty::Pty::spawn("shell", 80, 16);
    let answers = Answers { kitty_keyboard: true, ..Answers::modern() };
    terminal.screen.emulator = Emulator::new(80, 16, answers);
    // The shell's own flags, which are not the session's.
    terminal.screen.emulator.feed(b"\x1b[>2u");
    let held = |terminal: &pty::Pty, push: &str, pop: &str| {
        let written = output(terminal);
        (written.matches(push).count(), written.matches(pop).count())
    };
    let keys = |terminal: &pty::Pty| held(terminal, seq::KITTY_KEYS_ON, seq::KITTY_KEYS_OFF);
    let title = |terminal: &pty::Pty| held(terminal, seq::PUSH_TITLE, seq::POP_TITLE);
    until(&mut terminal, "started", |terminal| {
        keys(terminal) == (1, 0) && terminal.screen.text().contains("hello pty")
    });
    for stop in 1..=4 {
        // By turns Ctrl+Z, which the session answers, and SIGSTOP, which
        // nothing can.
        let asked = stop % 2 == 1;
        if asked {
            terminal.send(&[0x1a]);
        } else {
            terminal.kill_foreground(libc::SIGSTOP);
        }
        let marker = format!("STOPPED {stop} ");
        until(&mut terminal, "stopped", |terminal| output(terminal).contains(&marker));
        if asked {
            let cooked = format!("STOPPED {stop} icanon=true echo=true.");
            until(&mut terminal, "cooked", |terminal| output(terminal).contains(&cooked));
            assert_eq!(terminal.screen.emulator.kitty_flags(), 2, "the shell's keys");
            assert!(!terminal.screen.emulator.on_alternate_screen());
        }
        let before = keys(&terminal).0;
        terminal.send(b"\n");
        // Taken again in balance, however often: a handler on another
        // thread can report the continuation once more.
        let retaken = |(pushed, popped): (usize, usize)| pushed > before && pushed == popped + 1;
        until(&mut terminal, "continued", |terminal| {
            retaken(keys(terminal))
                && retaken(title(terminal))
                && terminal.screen.emulator.on_alternate_screen()
                && terminal.screen.emulator.screen().text().contains("hello pty")
        });
    }
    terminal.send(&[0x03]);
    until(&mut terminal, "ended", |terminal| {
        output(terminal).contains("SHELL icanon=true echo=true.")
    });
    for (pushed, popped) in [keys(&terminal), title(&terminal)] {
        assert!(pushed >= 5 && pushed == popped, "{pushed} pushed, {popped} popped");
    }
    assert_eq!(terminal.screen.emulator.kitty_flags(), 2);
    terminal.screen.emulator.feed(seq::KITTY_KEYS_OFF.as_bytes());
    assert!(terminal.wait_exit(WAIT).is_some());
    assert_restored(&terminal);
}

// Plan 6.7: output for a terminal that stops reading is not queued: a write
// waits, and the keys typed meanwhile become one frame. The bound allows 128 KiB
// for what the kernel holds, so a few frames too many would pass.
#[cfg(target_os = "linux")]
#[test]
fn a_stalled_terminal_is_owed_at_most_two_frames() {
    const KEYS: usize = 60;
    let mut terminal = pty::Pty::spawn("flood", 200, 50);
    until(&mut terminal, "filled", |terminal| {
        terminal.screen.emulator.screen().text().contains("aaaaaaaa")
    });
    terminal.send(b"x");
    let mark = terminal.screen.output.len();
    until(&mut terminal, "drawn again", |terminal| {
        terminal.screen.emulator.screen().text().contains("keys 1.")
    });
    let frame = terminal.screen.output.len() - mark;
    assert!(frame > 5_000, "a frame is the whole screen: {frame} bytes");
    let mark = terminal.screen.output.len();
    stall(&mut terminal, KEYS - 1);
    let last = format!("keys {KEYS}.");
    until(&mut terminal, "caught up", |terminal| {
        terminal.screen.emulator.screen().text().contains(&last)
    });
    // What the kernel holds for a pty, twice over, and two frames: the one
    // that was being written, and the one with everything since. Queued, it
    // would be sixty.
    let owed = terminal.screen.output.len() - mark;
    assert!(owed <= 2 * 65_536 + 2 * frame, "{owed} bytes, at {frame} a frame");
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(WAIT).is_some());
    assert_restored(&terminal);
}

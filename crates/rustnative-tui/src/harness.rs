//! The synthetic terminal and the harness that drives it (`PLAN.md`
//! Milestone 38: "a deterministic harness that drives a synthetic terminal
//! of a given size and asserts the resulting cell grid"; one of Milestone
//! 45's headless test backends).
//!
//! The harness runs the real [`Session`] — the same loop the platform
//! runs — against a [`SyntheticTerminal`] whose screen is a VT emulator fed
//! the bytes the session actually writes. Input goes in as the bytes a
//! terminal would send (a key's escape sequence, an SGR mouse report, a
//! bracketed paste), so the decoder is exercised too. Time is virtual: a
//! [`ManualExecutor`] runs every task and delay, and frames, the Escape
//! timeout, and the probe's deadline come due only when [`TuiHarness::advance`]
//! moves the clock.
//!
//! ```
//! use rustnative_core::{Component, Event, Node, NodeId, Size, Window};
//! use rustnative_tui::TuiHarness;
//!
//! struct Counter(u32);
//! impl Component for Counter {
//!     type Props = ();
//!     type Message = ();
//!     fn new((): ()) -> Self { Self(0) }
//!     fn props(&self) -> &() { &() }
//!     fn set_props(&mut self, (): ()) {}
//!     fn view(&self) -> Node {
//!         Node::column("root", [
//!             Node::label("count", format!("Count: {}", self.0)),
//!             Node::button("more", "More"),
//!         ])
//!     }
//!     fn update(&mut self, event: Event) {
//!         if matches!(event, Event::Click { target } if target == NodeId::from_key("more")) {
//!             self.0 += 1;
//!         }
//!     }
//! }
//!
//! let mut terminal = TuiHarness::launch(Window::new("Counter", Size::new(0, 0)), 40, 10, || Counter::new(()));
//! terminal.click_key("more");
//! assert!(terminal.text().contains("Count: 1"));
//! terminal.press_tab();
//! terminal.press_enter();
//! assert!(terminal.text().contains("Count: 2"));
//! # let _ = rustnative_core::rsx! { <Label key="x" text="x" /> };
//! ```

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rustnative_core::{
    Application, Component, Executor, KeyCode, KeyModifiers, ManualExecutor, MemoryStateStore,
    NodeId, Services, StateStore, Theme, Window, WindowId,
};

use crate::emulator::{Answers, Emulator};
use crate::grid::Grid;
use crate::model::{RealizedNode, TuiModel};
use crate::services::{Channel, Osc52Clipboard, TerminalSystem};
use crate::session::{Session, SessionStats, TuiConfig};
use crate::term::{Pushes, Readiness, Signal, Terminal, Waker};

#[derive(Debug)]
struct State {
    emulator: Emulator,
    input: VecDeque<u8>,
    resized: bool,
    signals: Vec<Signal>,
    woken: bool,
    written: Vec<u8>,
    /// Bytes trimmed from the front of `written` since the last take.
    dropped: usize,
    /// A focus change to report beside the input, as the Windows console
    /// does.
    focus: Option<bool>,
    /// Whether the terminal is given back.
    given_back: bool,
    /// How often it was written to or waited on since.
    misused: usize,
    /// How many stops [`Terminal::suspend`] made.
    stops: usize,
    name: String,
}

impl State {
    /// Takes output in.
    fn feed(&mut self, bytes: &[u8]) {
        self.written.extend_from_slice(bytes);
        // Trimmed in halves, so a write moves O(1) bytes amortized.
        if self.written.len() > 2 * WRITTEN_LIMIT {
            let excess = self.written.len() - WRITTEN_LIMIT;
            self.written.drain(..excess);
            self.dropped += excess;
        }
        self.emulator.feed(bytes);
        let replies = self.emulator.take_replies();
        self.input.extend(replies);
    }
}

/// The most output [`SyntheticTerminal::take_written`] keeps between two
/// calls.
pub const WRITTEN_LIMIT: usize = 1 << 20;

/// A terminal that exists only in memory: a VT emulator for output, a queue
/// for input.
#[derive(Debug, Clone)]
pub struct SyntheticTerminal {
    state: Arc<Mutex<State>>,
    pushes: Arc<Pushes>,
}

impl SyntheticTerminal {
    /// A terminal of `columns` × `rows`, answering questions as `answers`.
    #[must_use]
    pub fn new(columns: u16, rows: u16, answers: Answers) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                emulator: Emulator::new(columns, rows, answers),
                input: VecDeque::new(),
                resized: false,
                signals: Vec::new(),
                woken: false,
                written: Vec::new(),
                dropped: 0,
                focus: None,
                given_back: false,
                misused: 0,
                stops: 0,
                name: "synthetic".to_owned(),
            })),
            pushes: Arc::new(Pushes::new()),
        }
    }

    /// Queues bytes as the terminal would send them.
    pub fn send(&self, bytes: &[u8]) {
        self.state.lock().input.extend(bytes);
    }

    /// Resizes it, as a person dragging its window would.
    pub fn resize(&self, columns: u16, rows: u16) {
        let mut state = self.state.lock();
        state.emulator.resize(columns, rows);
        state.resized = true;
    }

    /// Delivers `signal`.
    pub fn signal(&self, signal: Signal) {
        self.state.lock().signals.push(signal);
    }

    /// Reports that the terminal gained or lost the focus beside the input,
    /// as the Windows console does.
    pub fn report_focus(&self, gained: bool) {
        self.state.lock().focus = Some(gained);
    }

    /// Whether the session has given the terminal back.
    #[must_use]
    pub fn is_given_back(&self) -> bool {
        self.state.lock().given_back
    }

    /// How many times the session wrote to the terminal, or waited on it,
    /// while it was given back: what then stands on the shell's screen, or
    /// waits for Enter.
    #[must_use]
    pub fn uses_while_given_back(&self) -> usize {
        self.state.lock().misused
    }

    /// Takes what the terminal has sent and the session has not read, as
    /// another program in front of it would.
    #[must_use]
    pub fn take_input(&self) -> Vec<u8> {
        self.state.lock().input.drain(..).collect()
    }

    /// How many times the session stopped the process.
    #[must_use]
    pub fn stops(&self) -> usize {
        self.state.lock().stops
    }

    /// Runs `f` over the emulator.
    pub fn with_emulator<R>(&self, f: impl FnOnce(&mut Emulator) -> R) -> R {
        f(&mut self.state.lock().emulator)
    }

    /// Takes the bytes written since the last call — at most the last
    /// [`WRITTEN_LIMIT`] of them: a session that runs for hours without
    /// asking keeps a window of its output, not all of it (U32). See
    /// [`Self::take_written_counted`] for how many were left out.
    #[must_use]
    pub fn take_written(&self) -> Vec<u8> {
        self.take_written_counted().0
    }

    /// [`Self::take_written`], and how many bytes written before what it
    /// returns were left out to keep within [`WRITTEN_LIMIT`]: zero unless
    /// the take spans more than that, so a measure of the output (bytes a
    /// key, say) can refuse a truncated take rather than understate it.
    #[must_use]
    pub fn take_written_counted(&self) -> (Vec<u8>, usize) {
        let mut state = self.state.lock();
        let mut written = std::mem::take(&mut state.written);
        let mut dropped = std::mem::take(&mut state.dropped);
        if let Some(excess) = written.len().checked_sub(WRITTEN_LIMIT) {
            written.drain(..excess);
            dropped += excess;
        }
        (written, dropped)
    }
}

impl crate::term::sealed::Sealed for SyntheticTerminal {}

impl Terminal for SyntheticTerminal {
    fn size(&self) -> (u16, u16) {
        let state = self.state.lock();
        let screen = state.emulator.screen();
        (screen.columns(), screen.rows())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock();
        state.misused += usize::from(state.given_back);
        state.feed(bytes);
        Ok(())
    }

    fn wait(&mut self, _timeout: Option<Duration>) -> io::Result<Readiness> {
        let mut state = self.state.lock();
        state.misused += usize::from(state.given_back);
        Ok(Readiness {
            input: state.input.drain(..).collect(),
            focus: state.focus.take(),
            resized: std::mem::take(&mut state.resized),
            signals: std::mem::take(&mut state.signals),
            woken: std::mem::take(&mut state.woken),
        })
    }

    fn waker(&self) -> Waker {
        let state = Arc::clone(&self.state);
        Arc::new(move || state.lock().woken = true)
    }

    fn pushes(&self) -> &Pushes {
        &self.pushes
    }

    fn restore(&mut self) {
        let mut state = self.state.lock();
        if std::mem::replace(&mut state.given_back, true) {
            return;
        }
        for sequence in self.pushes.take_restore() {
            state.feed(sequence.as_bytes());
        }
    }

    fn is_held(&self) -> bool {
        !self.state.lock().given_back
    }

    fn retake(&mut self) -> io::Result<()> {
        self.state.lock().given_back = false;
        Ok(())
    }

    /// Given back and taken again at once: nothing stops here, and the test
    /// asks how often it would have.
    fn suspend(&mut self) -> io::Result<()> {
        self.restore();
        self.state.lock().stops += 1;
        self.retake()
    }

    fn name(&self) -> String {
        self.state.lock().name.clone()
    }
}

/// The bytes an xterm-compatible terminal sends for `key` with
/// `modifiers` (with no kitty protocol in force): the traditional ones
/// where they say it all, `modifyOtherKeys`' where they would drop a
/// modifier, and kitty's codes for F21 and up, which have no others.
///
/// # Panics
///
/// If no terminal sends such a key: a function key past F35, or a modified
/// character outside the Basic Multilingual Plane.
#[must_use]
pub fn key_bytes(key: KeyCode, modifiers: KeyModifiers) -> Vec<u8> {
    let code = 1
        + u8::from(modifiers.shift)
        + 2 * u8::from(modifiers.alt)
        + 4 * u8::from(modifiers.ctrl)
        + 8 * u8::from(modifiers.meta);
    let csi = |final_byte: char| {
        if code == 1 { format!("\x1b[{final_byte}") } else { format!("\x1b[1;{code}{final_byte}") }
    };
    let tilde = |number: u8| {
        if code == 1 { format!("\x1b[{number}~") } else { format!("\x1b[{number};{code}~") }
    };
    let alt =
        |bytes: Vec<u8>| if modifiers.alt { [b"\x1b".as_slice(), &bytes].concat() } else { bytes };
    // `modifyOtherKeys`.
    let other = |number: u16| format!("\x1b[27;{code};{number}~");
    let (shift, ctrl) = (modifiers.shift, modifiers.ctrl);
    // What the traditional bytes cannot say of a key that types.
    let shifted = shift || modifiers.meta;
    let modified = shifted || ctrl;
    let text = match key {
        KeyCode::ArrowUp => csi('A'),
        KeyCode::ArrowDown => csi('B'),
        KeyCode::ArrowRight => csi('C'),
        KeyCode::ArrowLeft => csi('D'),
        KeyCode::Home => csi('H'),
        KeyCode::End => csi('F'),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::Function(n @ 1..=4) => {
            let final_byte = char::from(b'P' + n - 1);
            if code == 1 {
                format!("\x1bO{final_byte}")
            } else {
                format!("\x1b[1;{code}{final_byte}")
            }
        }
        KeyCode::Function(n @ 5..=20) => tilde(match n {
            5 => 15,
            6..=10 => n + 11,
            11..=14 => n + 12,
            15..=16 => n + 13,
            _ => n + 14,
        }),
        KeyCode::Function(n @ 21..=35) => format!("\x1b[{};{code}u", 57_363 + u16::from(n)),
        KeyCode::Tab if code == 2 => "\x1b[Z".to_owned(),
        KeyCode::Tab if shift => csi('Z'),
        KeyCode::Tab if modified => other(9),
        KeyCode::Tab => return alt(b"\t".to_vec()),
        KeyCode::Enter if modified => other(13),
        KeyCode::Enter => return alt(b"\r".to_vec()),
        KeyCode::Escape if modified => other(27),
        KeyCode::Escape => return alt(b"\x1b".to_vec()),
        KeyCode::Backspace if shifted => other(127),
        KeyCode::Backspace if ctrl => return alt(vec![0x08]),
        KeyCode::Backspace => return alt(vec![0x7F]),
        KeyCode::Space if shifted => other(32),
        KeyCode::Space if ctrl => return alt(vec![0]),
        KeyCode::Space => return alt(b" ".to_vec()),
        KeyCode::Character(c) if ctrl && !shifted && c.is_ascii_alphabetic() => {
            return alt(vec![u8::try_from(c.to_ascii_lowercase()).unwrap_or(b'a') - b'a' + 1]);
        }
        KeyCode::Character(c) => {
            // Shift alone is said by the capital it types.
            let typed = if shift { c.to_uppercase().next().unwrap_or(c) } else { c };
            if !modifiers.meta && !ctrl && shift == typed.is_uppercase() {
                return alt(typed.to_string().into_bytes());
            }
            if code == 1 {
                // A capital with no Shift said (Caps Lock).
                return c.to_string().into_bytes();
            }
            match u16::try_from(u32::from(c)) {
                Ok(number) => other(number),
                Err(_) => fail(&Failure::NoBytes(key, modifiers)),
            }
        }
        _ => fail(&Failure::NoBytes(key, modifiers)),
    };
    text.into_bytes()
}

/// A terminal application on a synthetic terminal, driven as a person
/// drives one.
pub struct TuiHarness {
    session: Session<SyntheticTerminal>,
    terminal: SyntheticTerminal,
    executor: ManualExecutor,
    state: Arc<MemoryStateStore>,
}

impl std::fmt::Debug for TuiHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TuiHarness").field("stats", &self.session.stats()).finish_non_exhaustive()
    }
}

impl TuiHarness {
    /// Launches `root()` in a `columns` × `rows` terminal that answers like
    /// a modern one ([`Answers::modern`]).
    pub fn launch<C, F>(window: Window, columns: u16, rows: u16, root: F) -> Self
    where
        C: Component,
        F: FnOnce() -> C,
    {
        Self::launch_with(window, columns, rows, Answers::modern(), Theme::default(), root)
    }

    /// Launches against a terminal answering as `answers`, with `theme`.
    pub fn launch_with<C, F>(
        window: Window,
        columns: u16,
        rows: u16,
        answers: Answers,
        theme: Theme,
        root: F,
    ) -> Self
    where
        C: Component,
        F: FnOnce() -> C,
    {
        let terminal = SyntheticTerminal::new(columns, rows, answers);
        let executor = ManualExecutor::new();
        let channel = Channel::new();
        let state = Arc::new(MemoryStateStore::new());
        let services = Services::default()
            .with_clock(Arc::new(executor.clone()))
            .with_clipboard(Arc::new(Osc52Clipboard::new(Arc::clone(&channel))))
            .with_system(Arc::new(TerminalSystem::new(Arc::clone(&channel), "harness")))
            .with_state_store(Arc::clone(&state) as Arc<dyn StateStore>);
        let app = Application::with_executor(
            root(),
            window,
            services,
            theme,
            Arc::new(executor.clone()) as Arc<dyn Executor>,
        );
        let config = TuiConfig { suspend_key: false, ..TuiConfig::default() };
        // The same environment on every machine: a true-colour xterm, no
        // locale, no reduced motion.
        let environment = crate::color::DetectInput {
            vars: vec![
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
            ],
            windows_vt: false,
        };
        let mut session = Session::with_environment(
            terminal.clone(),
            app,
            Arc::new(executor.clone()),
            config,
            channel,
            &environment,
        );
        session.start();
        let mut harness = Self { session, terminal, executor, state };
        harness.settle();
        // A terminal that answers nothing is waited for until the deadline.
        if harness.session.is_probing() {
            harness.advance(crate::probe::deadline());
        }
        harness
    }

    /// Runs everything that is ready and writes the frame it leads to —
    /// what the loop does between two inputs.
    ///
    /// A task on the window's thread that keeps waking itself while nothing
    /// changes is busy, not unsettled: after 20 such rounds settling stops
    /// and leaves it running.
    ///
    /// # Panics
    ///
    /// When the application is still changing after 100 rounds, or has
    /// components that keep each other stale (named): a harness that stopped
    /// quietly would make it look settled (L7, as L4-F4).
    pub fn settle(&mut self) {
        let mut busy = 0;
        for _ in 0..100 {
            let before = self.session.changes();
            self.executor.run_until_stalled();
            self.session.step(Some(Duration::ZERO));
            self.executor.run_until_stalled();
            self.session.after_input();
            if self.session.is_finished() {
                return;
            }
            // Frames are paced in real use; here every settled change is
            // drawn, so a test sees the screen its input led to. What was
            // drawn can have set off more, which another round looks for.
            let changed = self.session.changes() != before;
            self.session.frame_if_dirty();
            // A pump runs passes within its budget (L3-F22): a task still
            // ready after it waits for the next round. A task that is only
            // waiting (a sleep, a ticker) is quiet: `run_until_stalled` has
            // run whatever could run (R3).
            let read = self.terminal.state.lock().input.is_empty();
            if changed || !read || self.session.is_dirty() {
                busy = 0;
                continue;
            }
            busy += 1;
            if !self.session.application().has_ready_tasks() || busy >= 20 {
                return self.assert_rendered();
            }
        }
        fail(&Failure::Unsettled("still changing after 100 rounds".to_owned()))
    }

    /// Fails if a window's components were left waiting to render.
    fn assert_rendered(&self) {
        let app = self.session.application();
        for id in app.window_ids() {
            let tree = app.components_for(id);
            if let Some(error) = tree.and_then(rustnative_core::ComponentTree::unsettled) {
                fail(&Failure::Unsettled(error.to_string()));
            }
        }
    }

    /// Moves virtual time forward by `duration` in frame-sized steps,
    /// running what comes due, then settles.
    pub fn advance(&mut self, duration: Duration) {
        let step = Duration::from_millis(10);
        let mut left = duration;
        while !left.is_zero() {
            let now = left.min(step);
            self.executor.advance(now);
            left -= now;
            self.session.after_input();
            self.executor.run_until_stalled();
        }
        self.settle();
    }

    /// Sends raw bytes as the terminal would, and settles.
    pub fn send(&mut self, bytes: &[u8]) {
        self.terminal.send(bytes);
        self.settle();
    }

    /// Presses `key` with `modifiers`.
    pub fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) {
        self.send(&key_bytes(key, modifiers));
        // A lone Escape waits for its timeout, as on a real terminal.
        if self.session_has_pending_escape() {
            self.advance(crate::decode::ESCAPE_TIMEOUT + Duration::from_millis(1));
        }
    }

    fn session_has_pending_escape(&self) -> bool {
        self.session.has_pending_input()
    }

    /// Presses Tab.
    pub fn press_tab(&mut self) {
        self.press(KeyCode::Tab, KeyModifiers::default());
    }

    /// Presses Enter.
    pub fn press_enter(&mut self) {
        self.press(KeyCode::Enter, KeyModifiers::default());
    }

    /// Types `text`, a character at a time.
    pub fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            let mut buffer = [0_u8; 4];
            self.send(character.encode_utf8(&mut buffer).as_bytes());
        }
    }

    /// Pastes `text` (bracketed).
    pub fn paste(&mut self, text: &str) {
        self.send(format!("\x1b[200~{text}\x1b[201~").as_bytes());
    }

    /// Clicks cell (`column`, `row`) with the primary button.
    pub fn click(&mut self, column: u16, row: u16) {
        self.send(
            format!("\x1b[<0;{};{}M\x1b[<0;{};{}m", column + 1, row + 1, column + 1, row + 1)
                .as_bytes(),
        );
    }

    /// Drags with the primary button from one cell to another.
    pub fn drag(&mut self, from: (u16, u16), to: (u16, u16)) {
        self.send(format!("\x1b[<0;{};{}M", from.0 + 1, from.1 + 1).as_bytes());
        self.send(format!("\x1b[<32;{};{}M", to.0 + 1, to.1 + 1).as_bytes());
        self.send(format!("\x1b[<0;{};{}m", to.0 + 1, to.1 + 1).as_bytes());
    }

    /// Moves the pointer to a cell with no button held.
    pub fn hover(&mut self, column: u16, row: u16) {
        self.send(format!("\x1b[<35;{};{}M", column + 1, row + 1).as_bytes());
    }

    /// Turns the wheel one notch over a cell: `down` toward the end.
    pub fn wheel(&mut self, column: u16, row: u16, down: bool) {
        let code = if down { 65 } else { 64 };
        self.send(format!("\x1b[<{code};{};{}M", column + 1, row + 1).as_bytes());
    }

    /// Clicks the centre of the node keyed `key` in the shown window.
    ///
    /// # Panics
    ///
    /// If no shown node has that key, or none of its cells is on the
    /// screen (it is scrolled out of view, say).
    pub fn click_key(&mut self, key: &str) {
        let node = self.node(key).unwrap_or_else(|| fail(&Failure::NoNode(key.to_owned())));
        let cells = node.visible_cells.intersect(&self.screen().bounds());
        let centre =
            (u16::try_from(cells.x + cells.width / 2), u16::try_from(cells.y + cells.height / 2));
        match centre {
            (Ok(column), Ok(row)) if !cells.is_empty() => self.click(column, row),
            _ => fail(&Failure::NotVisible(key.to_owned())),
        }
    }

    /// Resizes the terminal.
    pub fn resize(&mut self, columns: u16, rows: u16) {
        self.terminal.resize(columns, rows);
        self.settle();
    }

    /// Delivers `signal`.
    pub fn signal(&mut self, signal: Signal) {
        self.terminal.signal(signal);
        self.settle();
    }

    /// The session.
    #[must_use]
    pub const fn session(&self) -> &Session<SyntheticTerminal> {
        &self.session
    }

    /// The session, mutably.
    pub fn session_mut(&mut self) -> &mut Session<SyntheticTerminal> {
        &mut self.session
    }

    /// The synthetic terminal.
    #[must_use]
    pub const fn terminal(&self) -> &SyntheticTerminal {
        &self.terminal
    }

    /// The executor.
    #[must_use]
    pub const fn executor(&self) -> &ManualExecutor {
        &self.executor
    }

    /// The state store.
    #[must_use]
    pub fn state_store(&self) -> &MemoryStateStore {
        &self.state
    }

    /// The application.
    #[must_use]
    pub const fn application(&self) -> &Application {
        self.session.application()
    }

    /// The application, mutably (then [`Self::settle`]).
    pub fn application_mut(&mut self) -> &mut Application {
        self.session.application_mut()
    }

    /// What the terminal shows: the emulated screen.
    #[must_use]
    pub fn screen(&self) -> Grid {
        self.terminal.with_emulator(|emulator| emulator.screen().clone())
    }

    /// The screen's text, trailing blanks trimmed.
    #[must_use]
    pub fn text(&self) -> String {
        self.screen().text()
    }

    /// The cursor's cell, and whether it is shown.
    #[must_use]
    pub fn cursor(&self) -> ((i32, i32), bool) {
        self.terminal.with_emulator(|emulator| (emulator.cursor(), emulator.mode(25)))
    }

    /// The model of the shown window.
    ///
    /// # Panics
    ///
    /// If no window is shown.
    #[must_use]
    pub fn model(&self) -> &TuiModel {
        let id = self.session.shown_window().unwrap_or(WindowId::PRIMARY);
        self.session.model(id).unwrap_or_else(|| fail(&Failure::NotRealized(id)))
    }

    /// The shown node keyed `key`.
    #[must_use]
    pub fn node(&self, key: &str) -> Option<RealizedNode> {
        let id = NodeId::from_key(key);
        self.model().nodes().find(|node| node.id == id || node.key.as_deref() == Some(key)).cloned()
    }

    /// The focused node's key.
    #[must_use]
    pub fn focused_key(&self) -> Option<String> {
        self.model().focused().and_then(|id| self.model().get(id)).and_then(|node| node.key.clone())
    }

    /// Counters.
    #[must_use]
    pub const fn stats(&self) -> SessionStats {
        self.session.stats()
    }

    /// Bytes written since the last call (at most the last
    /// [`WRITTEN_LIMIT`]; see [`SyntheticTerminal::take_written`]).
    pub fn take_written(&mut self) -> Vec<u8> {
        self.terminal.take_written()
    }

    /// [`Self::take_written`], and how many bytes before it were left out
    /// (see [`SyntheticTerminal::take_written_counted`]).
    pub fn take_written_counted(&mut self) -> (Vec<u8>, usize) {
        self.terminal.take_written_counted()
    }

    /// A stable description of the screen for a golden file: the text, and
    /// a line per row naming which cells are reversed (`R`), bold (`B`),
    /// underlined (`U`), or faint (`F`).
    #[must_use]
    pub fn golden(&self) -> String {
        use std::fmt::Write as _;

        use crate::grid::Attrs;
        let screen = self.screen();
        let mut out = String::new();
        for y in 0..screen.rows() {
            let text = screen.row_text(y);
            let marks: String = screen
                .row(y)
                .iter()
                .filter(|cell| !cell.is_continuation())
                .map(|cell| {
                    let attrs = cell.style.attrs;
                    if attrs.has(Attrs::REVERSE) {
                        'R'
                    } else if attrs.has(Attrs::BOLD) {
                        'B'
                    } else if attrs.has(Attrs::UNDERLINE) {
                        'U'
                    } else if attrs.has(Attrs::DIM) {
                        'F'
                    } else {
                        ' '
                    }
                })
                .collect();
            let marks = marks.trim_end();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(out, "{text}");
            if !marks.is_empty() {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "formatting into a `String` cannot fail"
                )]
                let _ = writeln!(out, "~{marks}");
            }
        }
        while out.ends_with("\n\n") {
            out.pop();
        }
        let ((x, y), shown) = self.cursor();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = writeln!(out, "cursor {x},{y}{}", if shown { " shown" } else { "" });
        out
    }
}

/// What the harness fails a test for. Each is a panic, raised in one place
/// ([`fail`]), so every failure the harness reports reads the same way.
#[derive(Debug)]
enum Failure {
    /// [`TuiHarness::settle`] gave up, and why.
    Unsettled(String),
    /// No shown node has this key.
    NoNode(String),
    /// The node with this key has no cell on the screen.
    NotVisible(String),
    /// No terminal sends this key with these modifiers.
    NoBytes(KeyCode, KeyModifiers),
    /// This window has no model.
    NotRealized(WindowId),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsettled(why) => write!(f, "the application did not settle: {why}"),
            Self::NoNode(key) => write!(f, "no node keyed `{key}` is shown"),
            Self::NotVisible(key) => {
                write!(f, "the node keyed `{key}` has no cell on the screen to click")
            }
            Self::NoBytes(key, modifiers) => {
                write!(f, "no terminal sends {key:?} with {modifiers:?}")
            }
            Self::NotRealized(id) => write!(f, "window {id:?} is not realized"),
        }
    }
}

/// Fails the test with `failure`.
#[track_caller]
fn fail(failure: &Failure) -> ! {
    panic!("{failure}")
}

#[cfg(test)]
mod tests {
    use rustnative_core::{ComponentContext, Event, Node, Size, Store};

    use super::*;

    // L6-F46: Ctrl was dropped on every character but a letter, Meta on all
    // of them, and a high function key overflowed.
    #[test]
    fn a_key_the_harness_presses_is_the_key_the_decoder_reads() {
        let keys = [
            KeyCode::Character('a'),
            KeyCode::Character('/'),
            KeyCode::Character('1'),
            KeyCode::Character('é'),
            KeyCode::Space,
            KeyCode::Tab,
            KeyCode::Enter,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::ArrowLeft,
            KeyCode::Home,
        ]
        .into_iter()
        .chain((1..=35).map(KeyCode::Function));
        for key in keys {
            for bits in 0..16_u8 {
                let modifiers = KeyModifiers {
                    shift: bits & 1 != 0,
                    alt: bits & 2 != 0,
                    ctrl: bits & 4 != 0,
                    meta: bits & 8 != 0,
                };
                let bytes = key_bytes(key, modifiers);
                let mut decoder = crate::decode::Decoder::new();
                let mut events = decoder.feed(&bytes);
                events.extend(decoder.flush());
                let [crate::decode::InputEvent::Key(read)] = events.as_slice() else {
                    panic!("{key:?} {modifiers:?}: {bytes:?} decoded to {events:?}");
                };
                assert_eq!(read.modifiers, modifiers, "{key:?}: {bytes:?}");
                let same = match (key, read.code) {
                    (KeyCode::Character(sent), KeyCode::Character(read)) => {
                        sent.to_lowercase().eq(read.to_lowercase())
                    }
                    (sent, read) => sent == read,
                };
                assert!(same, "{key:?} {modifiers:?} was read as {:?}", read.code);
            }
        }
    }

    #[test]
    #[should_panic(expected = "no terminal sends Function(242)")]
    fn a_key_no_terminal_sends_fails() {
        drop(key_bytes(KeyCode::Function(242), KeyModifiers::default()));
    }

    /// Goes on for ever: each render starts a task that finishes at once and
    /// renders again, or, if it is `stale`, changes what it has read.
    struct Restless {
        ticks: Store<u32>,
        stale: bool,
    }

    impl Component for Restless {
        type Props = bool;
        type Message = ();
        fn new(stale: bool) -> Self {
            Self { ticks: Store::new("ticks", 0), stale }
        }
        fn props(&self) -> &bool {
            &self.stale
        }
        fn set_props(&mut self, stale: bool) {
            self.stale = stale;
        }
        fn view(&self) -> Node {
            Node::label("restless", "restless")
        }
        fn update(&mut self, _: Event) {}
        fn message(&mut self, (): ()) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            if self.stale {
                let ticks = context.select(&self.ticks, |ticks| *ticks);
                self.ticks.set(ticks + 1);
            } else {
                context.spawn(async {});
            }
            self.view()
        }
    }

    // L6-F46: it looked for a change after it had drawn it, and so took one
    // that renders in every round for settled in the first.
    #[test]
    #[should_panic(expected = "did not settle: still changing after 100 rounds")]
    fn an_application_that_never_rests_does_not_settle() {
        let window = Window::new("restless", Size::new(100, 100));
        drop(TuiHarness::launch(window, 20, 5, || Restless::new(false)));
    }

    #[test]
    #[should_panic(expected = "did not settle: rendering did not settle: component `main`")]
    fn components_that_keep_each_other_stale_are_named() {
        let window = Window::new("stale", Size::new(100, 100));
        drop(TuiHarness::launch(window, 20, 5, || Restless::new(true)));
    }

    /// Shows a count, and fails once, when it is 1, if it `fails`.
    struct Counts {
        count: Store<u32>,
        fails: bool,
    }

    impl Component for Counts {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { count: Store::new("count", 0), fails: false }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::label("count", "count")
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let count = context.select(&self.count, |count| *count);
            let fails = count == 1 && std::mem::take(&mut self.fails);
            assert!(!fails, "the render failed");
            Node::label("count", format!("count {count}"))
        }
    }

    // The review of `Session::changes`: a panic ends a pump at its window, so
    // what the windows after it have to do is still undone.
    #[test]
    fn a_pump_that_a_panic_cut_short_is_not_a_quiet_one() {
        let count = Store::new("count", 0);
        let counts = |fails| Counts { count: count.clone(), fails };
        let window = |title: &str| Window::new(title, Size::new(100, 100));
        let mut terminal = TuiHarness::launch(window("first"), 20, 5, || counts(true));
        let app = terminal.application_mut();
        app.set_panic_policy(rustnative_core::PanicPolicy::ReportAndContinue);
        app.open_window(counts(false), window("second"), None);
        terminal.settle();
        assert!(terminal.text().contains("count 0"), "{}", terminal.text());
        count.set(1);
        let before = terminal.session.changes();
        terminal.session.after_input();
        assert_ne!(terminal.session.changes(), before, "the second has not run");
        terminal.settle();
        assert!(terminal.text().contains("count 1"), "{}", terminal.text());
    }

    // U32: every byte the session wrote stayed in memory until a test took
    // it, so a harness driven for hours (the soak app's `tui-churn`) grew
    // by a frame's output every frame.
    #[test]
    fn the_output_kept_between_takes_is_bounded() {
        let mut terminal = SyntheticTerminal::new(10, 2, Answers::modern());
        let chunk = [b'x'; 4096];
        for _ in 0..(3 * WRITTEN_LIMIT / chunk.len()) {
            terminal.write(&chunk).expect("an in-memory write succeeds");
        }
        assert!(terminal.state.lock().written.len() <= 2 * WRITTEN_LIMIT);
        let (kept, dropped) = terminal.take_written_counted();
        assert_eq!(kept.len(), WRITTEN_LIMIT);
        // U32 fix round 1 (review F-9): what was left out is told, not silent.
        assert_eq!(dropped, 2 * WRITTEN_LIMIT, "3 MiB written, 1 MiB kept");
        terminal.write(b"after").expect("an in-memory write succeeds");
        assert_eq!(terminal.take_written_counted(), (b"after".to_vec(), 0), "a take starts again");
    }
}

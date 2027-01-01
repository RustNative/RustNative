//! The loop, independent of where its terminal is (`PLAN.md` Milestone 38,
//! "scheduling and redraw").
//!
//! One thread, input and redraw decoupled:
//!
//! ```text
//! wait        input, a resize, a signal, a task's wake, or the next
//!   │         deadline (a frame, the Escape timeout, the probe, a read)
//!   ▼
//! input       decoded into keys, paste, mouse, focus, and probe answers;
//!   │         each becomes host behaviour (focus, editing, activation)
//!   │         and the portable events it implies, dispatched in order
//!   ▼
//! tasks       completed tasks delivered; inspection requests answered
//!   ▼
//! frame       at most one per frame interval (30 Hz), only when something
//!             changed: realize, paint, and write the damage
//!   ▼
//! save        what the application persisted and is due, on a thread: no
//!             key waits for the disk (`Application::save_when_due`)
//! ```
//!
//! [`Session`] is used by [`crate::TuiPlatform`] on the process's own
//! terminal and by [`crate::TuiHarness`] on a synthetic one, so what the
//! tests drive is the loop that runs.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustnative_core::{
    AnimatedProperty, AnimatedValue, AnimationOwner, AnimationRequest, Application, Capability,
    Clock, ColorScheme, Control, Event, KeyCode, Lifecycle, Locale, MotionPreference, NodeId,
    NodeKind, PanicAction, PanicReport, PlatformCapabilities, Point, PointerButton, PointerButtons,
    PointerEvent, PointerKind, Scalar, Size, Theme, Timeline, TransitionRequest, TreeError,
    WheelDelta, WindowId,
};
use rustnative_drawlist::GridMapping;

use crate::color::{ColorDepth, DetectInput};
use crate::decode::{
    Decoder, ESCAPE_TIMEOUT, InputEvent, Key, KeyKind, Mouse, MouseButton, MouseKind, Reply,
};
use crate::edit;
use crate::encode::{Encoder, seq, write_diff, write_full};
use crate::grid::Grid;
use crate::measure::TuiMeasurer;
use crate::model::{RealizedNode, TuiModel};
use crate::paint::{self, CursorSpot, PaintContext};
use crate::probe::{self, ClipboardSupport, TerminalProfile};
use crate::services::{Channel, PASTE_TIMEOUT, Read};
use crate::term::{Pushed, Readiness, Signal, Terminal};
use crate::width::Width;

/// The default frame interval: 30 frames a second.
pub const FRAME_INTERVAL: Duration = Duration::from_millis(33);

/// Lines a wheel notch scrolls.
pub const WHEEL_LINES: i32 = 3;

/// How the session behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "independent switches, each documented")]
pub struct TuiConfig {
    /// Logical pixels per cell.
    pub mapping: GridMapping,
    /// The shortest time between two frames.
    pub frame_interval: Duration,
    /// Whether mouse reporting is requested.
    pub mouse: bool,
    /// Whether the session takes the alternate screen (and leaves the
    /// shell's screen as it was).
    pub alternate_screen: bool,
    /// Whether Ctrl+Z suspends (Unix job control), unless a command takes
    /// it.
    pub suspend_key: bool,
    /// Whether the terminal is asked what it supports at startup.
    pub probe: bool,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            mapping: GridMapping::new(8, 16),
            frame_interval: FRAME_INTERVAL,
            mouse: true,
            alternate_screen: true,
            suspend_key: cfg!(unix),
            probe: true,
        }
    }
}

impl TuiConfig {
    /// The defaults, overridden by the environment: `RUSTNATIVE_TUI_FPS`
    /// (frames a second, 1–240) and `RUSTNATIVE_TUI_MOUSE=0`.
    #[must_use]
    pub fn from_env() -> Self {
        let mut config = Self::default();
        if let Some(fps) =
            std::env::var("RUSTNATIVE_TUI_FPS").ok().and_then(|value| value.parse::<u64>().ok())
        {
            config.frame_interval = Duration::from_millis(1000 / fps.clamp(1, 240));
        }
        if std::env::var("RUSTNATIVE_TUI_MOUSE").is_ok_and(|value| value == "0") {
            config.mouse = false;
        }
        config
    }
}

/// Counters a budget or a test reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionStats {
    /// Bytes written to the terminal.
    pub bytes_written: u64,
    /// Frames written.
    pub frames: u64,
    /// Frames that redrew everything.
    pub full_redraws: u64,
    /// Cells written.
    pub cells_written: u64,
}

/// Why a session ended badly. New reasons may be added, so a `match` on it
/// needs a wildcard arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum SessionError {
    /// The terminal failed. One that is gone is no failure: the run ends in
    /// order.
    Io(io::Error),
    /// The application panicked and the policy said to stop.
    ComponentPanicked(String),
    /// What the application rendered cannot be realized: two of its nodes
    /// share an identity, or it nests too deep.
    Tree(TreeError),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "the terminal failed: {error}"),
            Self::ComponentPanicked(message) => write!(f, "a component panicked: {message}"),
            Self::Tree(error) => write!(f, "the rendered tree cannot be realized: {error}"),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Tree(error) => Some(error),
            Self::ComponentPanicked(_) => None,
        }
    }
}

impl From<io::Error> for SessionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The capabilities a terminal session realizes, given what the terminal
/// answered (`PLAN.md` Milestone 38's list; `docs/tui.md`).
#[doc(hidden)]
#[must_use]
pub fn capabilities_for(profile: &TerminalProfile) -> PlatformCapabilities {
    let mut set = vec![
        Capability::CommandShortcuts,
        Capability::StatePersistence,
        Capability::Lifecycle,
        Capability::RightToLeft,
        Capability::Animations,
        Capability::ReducedMotionPreference,
        Capability::CustomDrawing,
        Capability::Storage,
    ];
    if profile.clipboard != ClipboardSupport::None {
        set.push(Capability::Clipboard);
    }
    if profile.notifications.is_some() {
        set.push(Capability::Notifications);
    }
    if crate::services::url_opener(profile.remote).is_some() {
        set.push(Capability::UrlLaunch);
    }
    if profile.reports_hover() {
        set.push(Capability::Hover);
    }
    PlatformCapabilities::new(set)
}

#[derive(Debug, Clone, Copy)]
struct Press {
    window: WindowId,
    node: NodeId,
    button: MouseButton,
    /// The control the press was given to: a drag is its, wherever the focus
    /// is by then.
    widget: Option<NodeId>,
}

/// A running terminal application.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags of one loop, each documented where it is set"
)]
pub struct Session<T: Terminal> {
    pub(crate) terminal: T,
    pub(crate) app: Application,
    clock: Arc<dyn Clock>,
    config: TuiConfig,
    decoder: Decoder,
    pending_since: Option<Duration>,
    encoder: Encoder,
    profile: TerminalProfile,
    probe_until: Option<Duration>,
    width: Width,
    models: HashMap<WindowId, TuiModel>,
    stack: Vec<WindowId>,
    shown: Grid,
    full_redraw: bool,
    dirty: bool,
    /// Whether the last frame failed. Nothing is drawn again until
    /// something changes: the same frame would fail the same way.
    failed: bool,
    last_frame: Option<Duration>,
    /// When the application is to be asked again to save.
    next_save: Option<Duration>,
    timelines: HashMap<WindowId, Timeline>,
    animated: HashMap<WindowId, HashMap<(NodeId, AnimatedProperty), AnimatedValue>>,
    channel: Arc<Channel>,
    press: Option<Press>,
    pointer_capture: Option<(NodeId, u32)>,
    /// Where a component wants the focus, in which window, and where it was.
    focus_requests: HashMap<WindowId, (NodeId, Option<NodeId>)>,
    pastes: Vec<(WindowId, NodeId, Arc<Read>)>,
    stats: SessionStats,
    /// How often a pump changed what the application shows.
    changes: u64,
    /// The nodes something was to move before they were realized.
    awaited: Vec<(WindowId, NodeId)>,
    quit: bool,
    /// Whether the application was told that the run ends.
    told_end: bool,
    failure: Option<SessionError>,
    entered: bool,
    motion: MotionPreference,
    cursor: Option<CursorSpot>,
    baseline: Theme,
    titles: HashMap<WindowId, String>,
    capabilities: PlatformCapabilities,
    last_press_column: Option<i32>,
    locale: Option<Locale>,
}

fn reduced_motion_from(input: &DetectInput) -> MotionPreference {
    let set = |name: &str| {
        input.vars.iter().any(|(key, value)| key == name && !value.is_empty() && value != "0")
    };
    if set("NO_MOTION") || set("RUSTNATIVE_REDUCED_MOTION") {
        MotionPreference::Reduced
    } else {
        MotionPreference::Full
    }
}

/// The locale's name as POSIX finds it: the first of the three variables
/// that is set to anything, also where that asks for no language (`C`).
fn locale_name(input: &DetectInput) -> Option<&str> {
    ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|name| {
        let (_, value) = input.vars.iter().find(|(key, _)| key == name)?;
        (!value.is_empty()).then_some(value.as_str())
    })
}

fn locale_from(input: &DetectInput) -> Option<Locale> {
    locale_name(input).and_then(Locale::from_posix)
}

impl<T: Terminal> Session<T> {
    /// A session running `app` on `terminal`, timed by `clock`, in the
    /// process's environment.
    pub fn new(
        terminal: T,
        app: Application,
        clock: Arc<dyn Clock>,
        config: TuiConfig,
        channel: Arc<Channel>,
    ) -> Self {
        let input = DetectInput::from_process(terminal.is_windows_console());
        let mut session = Self::with_environment(terminal, app, clock, config, channel, &input);
        // Not before: how wide the console draws a character is not the
        // person's language.
        if locale_name(&input).is_none() {
            session.locale = crate::term::system_locale();
        }
        session
    }

    /// A session that reads `input` for everything the environment
    /// decides — colour depth, the terminal's identity, reduced motion, the
    /// locale — instead of the process's (what makes the harness the same on
    /// every machine).
    pub fn with_environment(
        terminal: T,
        app: Application,
        clock: Arc<dyn Clock>,
        config: TuiConfig,
        channel: Arc<Channel>,
        input: &DetectInput,
    ) -> Self {
        let profile = TerminalProfile::from_environment(input, terminal.name());
        let locale = locale_from(input);
        let width = Width::for_locale(locale.as_ref().map_or("", Locale::tag));
        let (columns, rows) = terminal.size();
        let capabilities = capabilities_for(&profile);
        channel.set_profile(profile.clone());
        channel.set_waker(terminal.waker());
        Self {
            terminal,
            app,
            clock,
            config,
            decoder: Decoder::new(),
            pending_since: None,
            encoder: Encoder::new(),
            profile,
            probe_until: None,
            width,
            models: HashMap::new(),
            stack: Vec::new(),
            shown: Grid::new(columns, rows),
            full_redraw: true,
            dirty: true,
            failed: false,
            last_frame: None,
            next_save: None,
            timelines: HashMap::new(),
            animated: HashMap::new(),
            channel,
            press: None,
            pointer_capture: None,
            focus_requests: HashMap::new(),
            pastes: Vec::new(),
            stats: SessionStats::default(),
            changes: 0,
            awaited: Vec::new(),
            quit: false,
            told_end: false,
            failure: None,
            entered: false,
            motion: reduced_motion_from(input),
            locale,
            cursor: None,
            baseline: Theme::default(),
            titles: HashMap::new(),
            capabilities,
            last_press_column: None,
        }
    }

    /// Overrides the colour depth detection found (a test of a depth).
    pub fn set_color_depth(&mut self, depth: ColorDepth) {
        self.profile.color_depth = depth;
        self.full_redraw = true;
        self.dirty = true;
    }

    /// Overrides the motion preference (a test of reduced motion).
    pub fn set_motion_preference(&mut self, motion: MotionPreference) {
        self.motion = motion;
        self.app.set_motion_preference(motion);
        for timeline in self.timelines.values_mut() {
            timeline.set_motion_preference(motion);
        }
        self.dirty = true;
    }

    /// The application.
    pub const fn application(&self) -> &Application {
        &self.app
    }

    /// The application, mutably.
    pub fn application_mut(&mut self) -> &mut Application {
        // Whatever the caller changes, the next frame draws.
        self.dirty = true;
        &mut self.app
    }

    /// The terminal.
    pub const fn terminal(&self) -> &T {
        &self.terminal
    }

    /// The terminal, mutably.
    pub const fn terminal_mut(&mut self) -> &mut T {
        &mut self.terminal
    }

    /// What is known about the terminal.
    #[doc(hidden)]
    pub const fn profile(&self) -> &TerminalProfile {
        &self.profile
    }

    /// The capabilities advertised now.
    pub const fn capabilities(&self) -> &PlatformCapabilities {
        &self.capabilities
    }

    /// Counters.
    pub const fn stats(&self) -> SessionStats {
        self.stats
    }

    /// The window shown (the top of the stack).
    pub fn shown_window(&self) -> Option<WindowId> {
        self.stack.last().copied()
    }

    /// The realized model of window `id`.
    pub fn model(&self, id: WindowId) -> Option<&TuiModel> {
        self.models.get(&id)
    }

    /// Every realized window.
    pub const fn models(&self) -> &HashMap<WindowId, TuiModel> {
        &self.models
    }

    /// The grid on screen.
    pub const fn shown_grid(&self) -> &Grid {
        &self.shown
    }

    /// The cell size.
    pub const fn mapping(&self) -> GridMapping {
        self.config.mapping
    }

    /// The width rules.
    pub const fn width(&self) -> Width {
        self.width
    }

    /// The services' channel.
    pub fn channel(&self) -> &Arc<Channel> {
        &self.channel
    }

    /// How often a pump changed what the application shows: a wake alone
    /// has a frame drawn too, but is no change.
    pub(crate) const fn changes(&self) -> u64 {
        self.changes
    }

    /// Whether the session has ended.
    pub const fn is_finished(&self) -> bool {
        self.quit
    }

    /// Whether something changed that the next frame will draw.
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Whether the terminal's answers are still awaited.
    pub const fn is_probing(&self) -> bool {
        self.probe_until.is_some()
    }

    /// Whether input bytes wait for the rest of a sequence (a lone `ESC`)
    /// or a bracketed paste is open, or may still come for one that was taken
    /// for a key.
    pub const fn has_pending_input(&self) -> bool {
        self.pending_since.is_some()
    }

    /// Writes a frame now if anything changed, regardless of pacing.
    pub fn frame_if_dirty(&mut self) {
        if !self.quit && self.dirty {
            self.frame();
        }
    }

    /// Takes the failure that ended the session, if one did.
    pub fn take_failure(&mut self) -> Option<SessionError> {
        self.failure.take()
    }

    fn now(&self) -> Duration {
        self.clock.now()
    }

    fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if !self.held() {
            return;
        }
        self.stats.bytes_written += bytes.len() as u64;
        if let Err(error) = self.terminal.write(bytes) {
            self.terminal_failed(error);
        }
    }

    /// Ends the run for what the terminal answered: in order if it is gone,
    /// as at a hang-up, of which the signal may still be on its way, and else
    /// by a failure.
    fn terminal_failed(&mut self, error: io::Error) {
        if error.raw_os_error().is_some_and(|code| crate::term::GONE.contains(&code)) {
            // Not `end`, as in `fail`: the application itself may have
            // written. `finish` tells it.
            self.quit = true;
        } else {
            self.fail(SessionError::Io(error));
        }
    }

    pub(crate) fn fail(&mut self, error: SessionError) {
        if self.failure.is_none() {
            self.failure = Some(error);
        }
        // Not `end`: this answers a panic, or a terminal or a tree that is
        // broken, also from inside a lifecycle handler. `finish` tells the
        // application, once nothing of it runs any more.
        self.quit = true;
    }

    /// Ends the run and tells the application, which saves its state: once,
    /// whatever else asks for the end.
    fn end(&mut self) {
        if self.quit {
            return;
        }
        self.quit = true;
        self.tell_end();
    }

    /// Tells the application that the run ends, once.
    fn tell_end(&mut self) {
        if !std::mem::replace(&mut self.told_end, true) {
            self.lifecycle(Lifecycle::Terminating);
        }
    }

    /// Pushes `entry` onto the terminal's stack, once however often it is
    /// asked for: what gives the terminal back pops exactly what this
    /// recorded.
    fn push(&mut self, entry: Pushed) {
        // Before it is recorded: what is recorded is popped.
        if !self.held() {
            return;
        }
        if let Some(sequence) = self.terminal.pushes().record(entry) {
            self.write(sequence.as_bytes());
        }
    }

    /// Sets the modes a session runs in, on a terminal just taken or taken
    /// again; and asks it what it is while that is not known, for whoever
    /// had it meanwhile may have read the answers.
    fn enter(&mut self) {
        self.entered = true;
        self.push(Pushed::Title);
        let mut out = String::new();
        if self.config.alternate_screen {
            out.push_str(seq::ENTER_ALT_SCREEN);
        }
        out.push_str(seq::HIDE_CURSOR);
        out.push_str(seq::AUTOWRAP_OFF);
        out.push_str(seq::PASTE_ON);
        out.push_str(seq::FOCUS_ON);
        if self.config.mouse {
            out.push_str(seq::MOUSE_ON);
        }
        self.write(out.as_bytes());
        // Each screen has its own stack of keyboard flags: pushed on the
        // one the session draws on.
        if self.profile.kitty_keyboard {
            self.push(Pushed::KittyKeys);
        }
        // Giving the terminal back gave its title back too.
        self.titles.clear();
        self.encoder.invalidate();
        if self.probe_until.is_some() {
            self.probe_until = Some(self.now() + probe::deadline());
            self.write(probe::questions().as_bytes());
        }
    }

    /// Takes the terminal: the modes, the probe, the first size, the
    /// environment, and the wakes. Called once before the first step.
    pub fn start(&mut self) {
        self.contained(Self::begin);
    }

    fn begin(&mut self) {
        // It says itself where it listens, or why it does not.
        drop(self.app.enable_inspection_from_env());
        self.probe_until = self.config.probe.then(|| self.now() + probe::deadline());
        self.enter();
        self.app.set_motion_preference(self.motion);
        if let Some(locale) = self.locale.clone() {
            self.app.set_locale(locale);
        }
        self.app.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities.clone());
        self.resized();
        self.sync_windows();
        self.dirty = true;
    }

    fn sync_windows(&mut self) {
        let open = self.app.window_ids();
        let before = self.stack.len();
        self.stack.retain(|id| open.contains(id));
        if self.stack.len() != before {
            // The window beneath is shown again, all of it.
            self.full_redraw = true;
            self.dirty = true;
        }
        let mut new: Vec<WindowId> =
            open.iter().copied().filter(|id| !self.stack.contains(id)).collect();
        new.sort_by_key(|id| id.get());
        let waker = self.terminal.waker();
        let size = self.window_size();
        for id in new {
            self.stack.push(id);
            if let Some(scheduler) = self.app.scheduler_for(id) {
                // Woken or resumed, the loop goes back through its wait,
                // which reads input before it pumps again (L3-F22).
                let wake = Arc::clone(&waker);
                let resume = Arc::clone(&waker);
                // The pipe coalesces and never refuses.
                scheduler.set_host(rustnative_core::HostWake::new(
                    move || wake(),
                    move || {
                        resume();
                        rustnative_core::Resumed::Queued
                    },
                ));
            }
            let mut timeline = Timeline::new();
            timeline.set_motion_preference(self.motion);
            self.timelines.insert(id, timeline);
            self.full_redraw = true;
            self.dispatch(id, Event::WindowResized { window: id, size });
        }
        self.models.retain(|id, _| open.contains(id));
        self.timelines.retain(|id, _| open.contains(id));
        self.animated.retain(|id, _| open.contains(id));
        if self.stack.is_empty() {
            self.end();
        }
    }

    fn window_size(&self) -> Size {
        let (columns, rows) = self.terminal.size();
        self.config.mapping.logical_size(columns, rows)
    }

    /// Takes the terminal's size and draws all of it again. A window hears of
    /// it where it is not the size it was last told, which its state keeps: a
    /// stop, or a terminal that only says so again, changes none. One that is
    /// not on the stack yet hears it when it comes there.
    fn resized(&mut self) {
        let (columns, rows) = self.terminal.size();
        self.shown.resize(columns, rows);
        self.full_redraw = true;
        self.dirty = true;
        let size = self.config.mapping.logical_size(columns, rows);
        for id in self.stack.clone() {
            let told = self.app.window_state(id).map(rustnative_core::WindowState::size);
            if told.is_some_and(|told| told != size) {
                self.dispatch(id, Event::WindowResized { window: id, size });
            }
        }
    }

    /// When the loop must wake next, from now: a frame due, the Escape
    /// timeout, the probe's deadline, a save, or a clipboard read's.
    #[must_use]
    pub fn next_timeout(&self) -> Option<Duration> {
        let now = self.now();
        let mut due: Option<Duration> = None;
        let mut consider = |at: Duration| due = Some(due.map_or(at, |due| due.min(at)));
        if self.wants_frame() {
            consider(self.last_frame.map_or(now, |last| last + self.config.frame_interval));
        }
        if let (Some(since), Some(timeout)) = (self.pending_since, self.decoder.pending_timeout()) {
            consider(since + timeout);
        }
        if let Some(until) = self.probe_until {
            consider(until);
        }
        if let Some(due) = self.next_save {
            consider(due);
        }
        if let Some(deadline) = self.channel.next_read_deadline() {
            let left = deadline.saturating_duration_since(Instant::now());
            consider(now + left);
        }
        due.map(|due| due.saturating_sub(now))
    }

    /// Whether there is a frame to draw: something changed, or moves by
    /// itself and could be drawn the last time.
    fn wants_frame(&self) -> bool {
        self.dirty || (!self.failed && self.animating())
    }

    fn animating(&self) -> bool {
        self.timelines.values().any(Timeline::is_active) || self.indeterminate_progress_shown()
    }

    fn indeterminate_progress_shown(&self) -> bool {
        self.motion == MotionPreference::Full
            && self
                .shown_window()
                .and_then(|id| self.models.get(&id))
                .is_some_and(TuiModel::indeterminate_shown)
    }

    /// One turn of the loop: wait (at most `limit`), handle what happened,
    /// run tasks, and write a frame if one is due.
    pub fn step(&mut self, limit: Option<Duration>) {
        if !self.held() {
            return;
        }
        let timeout = match (self.next_timeout(), limit) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match self.terminal.wait(timeout) {
            Ok(readiness) => self.handle(readiness),
            Err(error) => self.terminal_failed(error),
        }
        self.after_input();
    }

    /// Handles what a wait found.
    #[doc(hidden)]
    pub fn handle(&mut self, readiness: Readiness) {
        if readiness.resized {
            self.contained(Self::resized);
        }
        for signal in readiness.signals {
            self.contained(|session| session.signal(signal));
        }
        if let Some(gained) = readiness.focus {
            self.inputs(vec![InputEvent::Focus(gained)]);
        }
        if !readiness.input.is_empty() {
            let events = self.decoder.feed(&readiness.input);
            self.pending_since = self.decoder.has_pending().then(|| self.now());
            self.inputs(events);
        }
        if readiness.woken {
            self.dirty = true;
        }
    }

    /// Delivers decoded input, each event inside the panic boundary by
    /// itself: a key that panics does not lose the ones after it.
    fn inputs(&mut self, events: Vec<InputEvent>) {
        for event in events {
            self.contained(|session| session.input(event));
        }
    }

    /// Everything after input: the Escape timeout, the probe's deadline,
    /// tasks, inspection, queued service output, the frame, and the save.
    pub fn after_input(&mut self) {
        let now = self.now();
        let timeout = self.decoder.pending_timeout().unwrap_or(ESCAPE_TIMEOUT);
        if self.pending_since.is_some_and(|since| now >= since + timeout) {
            let events = self.decoder.flush();
            // The rest of what was taken for a key may still come.
            self.pending_since =
                self.pending_since.filter(|_| self.decoder.pending_timeout().is_some());
            self.inputs(events);
        }
        if self.probe_until.is_some_and(|until| now >= until) {
            self.contained(Self::finish_probe);
        }
        self.channel.expire_reads(Instant::now());
        self.pastes.retain(|(_, _, read)| read.ended().is_none());
        self.pump();
        let outbox = self.channel.take_outbox();
        self.write(&outbox);
        if self.quit {
            return;
        }
        let due = self.last_frame.is_none_or(|last| now >= last + self.config.frame_interval);
        if self.wants_frame() && due {
            self.frame();
        }
        // An ended session saves in `finish`, and never after it.
        if self.entered && !self.quit {
            self.contained(Self::save_when_due);
        }
    }

    /// Saves what waits long enough, and has the loop wake for the next time
    /// ([`rustnative_core::Application::save_when_due`]).
    fn save_when_due(&mut self) {
        let now = self.now();
        self.next_save = self.app.save_when_due(now);
    }

    fn finish_probe(&mut self) {
        self.probe_until = None;
        self.channel.set_profile(self.profile.clone());
        self.capabilities = capabilities_for(&self.profile);
        self.app.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities.clone());
        if let Some(dark) = self.profile.dark_background() {
            self.app.set_environment(
                &rustnative_core::keys::COLOR_SCHEME,
                if dark { ColorScheme::Dark } else { ColorScheme::Light },
            );
        }
        // The probe can change the depth's answer, the scheme, and whether
        // frames are synchronized: everything is redrawn once.
        self.full_redraw = true;
        self.dirty = true;
    }

    fn signal(&mut self, signal: Signal) {
        match signal {
            Signal::Terminate | Signal::Hangup => self.end(),
            Signal::Suspend => self.suspend(),
            // The run has ended: `finish` gives the terminal back.
            Signal::Continue if self.quit => {}
            // Continued after a stop this session did not make (`SIGSTOP`
            // cannot be caught): the shell may have changed anything, so the
            // terminal is given back, which pops what was pushed, and taken
            // again.
            Signal::Continue => {
                self.terminal.restore();
                let taken = self.terminal.retake();
                self.resume(taken);
            }
        }
    }

    /// Stops the process until it is continued; not once the run has ended,
    /// for the application was told so.
    fn suspend(&mut self) {
        if self.quit {
            return;
        }
        self.lifecycle(Lifecycle::Suspending);
        let taken = self.terminal.suspend();
        self.resume(taken);
    }

    /// Goes on after a stop, on a terminal `taken` again: whatever it shows
    /// now is replaced, at the size it has now.
    fn resume(&mut self, taken: io::Result<()>) {
        if let Err(error) = taken {
            self.terminal_failed(error);
            return;
        }
        self.enter();
        self.resized();
        self.lifecycle(Lifecycle::Resuming);
    }

    /// Takes the terminal again if it was given back while the run goes on:
    /// by the panic hook, which cannot know that the application catches a
    /// panic itself (`catch_unwind`), or by the application
    /// ([`crate::guard::restore`]). Every write, every push and every wait
    /// asks this first, so no caller has to say what it caught; everything
    /// is drawn again, over what was written meanwhile, and over the report
    /// of a panic that left the terminal held. Returns whether the session
    /// holds the terminal: not once the run has ended, or if it could not
    /// be taken.
    fn held(&mut self) -> bool {
        if self.terminal.is_held() {
            if self.terminal.was_reported_on() {
                self.redraw();
            }
            return true;
        }
        if self.quit || !self.entered {
            return false;
        }
        if let Err(error) = self.terminal.retake() {
            self.terminal_failed(error);
            return false;
        }
        self.enter();
        self.full_redraw = true;
        self.dirty = true;
        true
    }

    /// Reports `transition` to the application, which saves its state
    /// around it. A save that failed is said; it stays queued, and
    /// [`Self::finish`] tries it again and returns its error.
    fn lifecycle(&mut self, transition: Lifecycle) {
        if let Err(error) = self.app.lifecycle(transition) {
            rustnative_core::log::error(&format!(
                "rustnative-tui: state was not saved ({transition:?}): {error}"
            ));
        }
    }

    // ------------------------------------------------------------------
    // The panic boundary
    // ------------------------------------------------------------------

    /// Runs `f` inside the panic boundary: a panic in it — a component's,
    /// layout's, a painter's, a service's — is answered by the application's
    /// policy, and `None` returned. Everything the loop does runs in here.
    fn contained<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        let window = self.shown_window().unwrap_or(WindowId::PRIMARY);
        self.contained_in(window, f)
    }

    /// [`Self::contained`], for a panic that is `window`'s. Inside another
    /// one, this one's answer is the one that counts: a panic it will not
    /// contain is not taken for a contained one (`panic::guarded`).
    fn contained_in<R>(&mut self, window: WindowId, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        // What has failed runs none of the application any more: one key is
        // several events, and the one after a panic would panic again.
        if self.failure.is_some() {
            return None;
        }
        let contains = self.contains_panics_in(window);
        match rustnative_core::panic::guarded("the terminal loop", contains, || f(&mut *self)) {
            Ok(value) => Some(value),
            Err(panicked) => {
                self.panicked(window, panicked.message);
                None
            }
        }
    }

    /// Runs `pump` for every window but the `panicked`, each inside its own
    /// panic boundary: whether any changed. One that panics joins them, and
    /// the windows after it have their turn all the same: the wake that
    /// brought this pump was theirs too, and none follows it.
    fn pump_windows(
        &mut self,
        pump: fn(&mut Application, WindowId) -> bool,
        panicked: &mut Vec<WindowId>,
    ) -> bool {
        let mut changed = false;
        for id in self.app.window_ids() {
            if panicked.contains(&id) {
                continue;
            }
            let pumped = self.contained_in(id, |session| pump(&mut session.app, id));
            if pumped.is_none() {
                panicked.push(id);
            }
            changed |= pumped.unwrap_or(true);
        }
        changed
    }

    fn dispatch(&mut self, window: WindowId, event: Event) {
        self.contained_in(window, |session| session.app.dispatch_to_window(window, event));
        self.dirty = true;
    }

    /// Whether the panic policy keeps the session running after a panic in
    /// `window` — decided before the call, so the panic hook knows whether
    /// to hand the terminal back (L6-F1).
    fn contains_panics_in(&self, window: WindowId) -> bool {
        let report = PanicReport { message: String::new(), window };
        self.app.handle_component_panic(&report) != PanicAction::Terminate
    }

    fn panicked(&mut self, window: WindowId, message: String) {
        let report = PanicReport { message: message.clone(), window };
        match self.app.handle_component_panic(&report) {
            PanicAction::Terminate => self.fail(SessionError::ComponentPanicked(message)),
            // The run goes on: the next frame is drawn whole, over anything
            // the panic's report printed.
            // A close that closes nothing (the primary window) ends the run.
            PanicAction::CloseWindow(target) if !self.app.close_window(target) => {
                self.fail(SessionError::ComponentPanicked(message));
            }
            PanicAction::CloseWindow(_) => {
                self.sync_windows();
                self.redraw();
            }
            _ => self.redraw(),
        }
    }

    /// Has the next frame drawn whole, whatever the screen shows now: over
    /// every report there is, too, so none of them asks for another frame.
    fn redraw(&mut self) {
        self.terminal.was_reported_on();
        self.encoder.invalidate();
        self.full_redraw = true;
        self.dirty = true;
    }

    /// Reports every window's resume run: the loop's wait has drained the
    /// wake pipe, every resume byte with it, so the pump about to run is the
    /// continuation they asked for (R2).
    fn report_resumes(&self) {
        for id in self.app.window_ids() {
            self.app.resume_fired_for(id);
        }
    }

    fn pump(&mut self) {
        self.report_resumes();
        // Not pumped again before the next wake: each pass could panic.
        let mut panicked = Vec::new();
        for _ in 0..64 {
            let changed = self.pump_windows(Application::pump_tasks_for, &mut panicked)
                || self.pump_windows(Application::pump_deferred_for, &mut panicked);
            let inspected = self.contained(|session| {
                let backend = crate::inspect::TuiInspect::new(
                    &session.models,
                    &session.capabilities,
                    session.config.mapping,
                );
                session.app.poll_inspection(&backend)
            });
            let outcome = inspected.map(|inspected| changed || inspected);
            // A panic there ends the pump with windows left to run.
            self.changes += u64::from(outcome != Some(false));
            match outcome {
                // Tasks still ready after a pump: its resume has woken the
                // terminal, so the loop reads input before the next one.
                Some(true) if self.app.has_ready_tasks() => {
                    self.dirty = true;
                    break;
                }
                Some(true) => self.dirty = true,
                Some(false) | None => break,
            }
        }
        if self.app.window_ids().len() != self.stack.len()
            || self.app.window_ids().iter().any(|id| !self.stack.contains(id))
        {
            self.contained(Self::sync_windows);
        }
        self.answer_requests();
        self.answer_quit();
    }

    /// Closes the primary window as a person would when a component asked
    /// for the end (`WindowRequests::quit`): that window's component can still
    /// keep it open.
    fn answer_quit(&mut self) {
        if self.quit || self.failure.is_some() {
            return;
        }
        if self.app.take_quit_request() {
            self.contained(|session| session.close(WindowId::PRIMARY));
        }
    }

    /// Does what components asked the host for since the last time.
    fn answer_requests(&mut self) {
        self.contained(Self::collect_requests);
        let mut asked = std::mem::take(&mut self.focus_requests);
        // The person does not work in another window; and where they are and
        // what they go to is among what the component shows now, not in the
        // last frame, where a node that is gone still has the focus.
        let shown = self.shown_window();
        let Some((window, (node, from))) = shown.and_then(|id| asked.remove_entry(&id)) else {
            return;
        };
        if matches!(
            self.contained_in(window, |session| session.realize_and_animate(window)),
            Some(Ok(()))
        ) && self.top() == Some((window, from))
            && self.models.get(&window).is_some_and(|model| model.is_shown(node))
        {
            self.move_focus(window, Some(node), false);
        }
    }

    fn collect_requests(&mut self) {
        let now = self.now();
        for id in self.app.window_ids() {
            for request in self.app.take_input_requests(id) {
                match request {
                    rustnative_core::InputRequest::CapturePointer { node, pointer_id } => {
                        self.pointer_capture = Some((node, pointer_id));
                    }
                    rustnative_core::InputRequest::ReleasePointer { .. } => {
                        self.pointer_capture = None;
                    }
                    rustnative_core::InputRequest::SetCaretArea { node, area } => {
                        let model = self.models.entry(id).or_default();
                        self.dirty |= model.set_caret_area(node, area);
                    }
                    rustnative_core::InputRequest::Focus { node, from } => {
                        self.focus_requests.insert(id, (node, from));
                    }
                    _ => {}
                }
            }
            let requests = self.app.take_animation_requests(id);
            if requests.is_empty() {
                continue;
            }
            self.dirty = true;
            let model = self.models.get(&id);
            let timeline = self.timelines.entry(id).or_default();
            let overrides = self.animated.entry(id).or_default();
            for request in requests {
                match request {
                    AnimationRequest::Start { node, animation, owner } => {
                        if model.is_none_or(|model| model.get(node).is_none()) {
                            self.awaited.push((id, node));
                        }
                        let current = model.and_then(|model| {
                            current_value(model, &self.app, node, animation.property())
                        });
                        timeline.start(
                            node,
                            &animation,
                            AnimationOwner::Component(owner),
                            current,
                            now,
                        );
                    }
                    AnimationRequest::Cancel { node, property } => {
                        if let Some(running) = timeline.running_id(node, property)
                            && let Some(frame) = timeline.cancel(running)
                        {
                            apply_frame(overrides, &frame);
                        }
                    }
                    AnimationRequest::CancelOwner(owner) => {
                        for frame in timeline.cancel_owner(AnimationOwner::Component(owner)) {
                            apply_frame(overrides, &frame);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Realizing and drawing
    // ------------------------------------------------------------------

    /// Runs `f` for every window, each inside its own panic boundary, so a
    /// panic laying one out is not another's. `None` as soon as one
    /// panicked, or has a tree that cannot be realized (L6-F35): that ends
    /// the session, as on every backend, rather than leaving a screen that
    /// no longer follows the application.
    fn realize_each(&mut self, f: fn(&mut Self, WindowId) -> Result<(), TreeError>) -> Option<()> {
        for id in self.app.window_ids() {
            if let Err(error) = self.contained_in(id, |session| f(session, id))? {
                self.fail(SessionError::Tree(error));
                return None;
            }
        }
        Some(())
    }

    /// Ends what moves on a node that is not there, which is told to nobody:
    /// it would have frames drawn for nothing.
    fn forget_animations(&mut self, id: WindowId, node: NodeId) {
        if let Some(timeline) = self.timelines.get_mut(&id) {
            timeline.forget(node);
        }
        if let Some(values) = self.animated.get_mut(&id) {
            values.retain(|(animated, _), _| *animated != node);
        }
    }

    /// Realizes window `id`'s view, and ends what moves on the nodes that
    /// are gone.
    fn realize(&mut self, id: WindowId) -> Result<(), TreeError> {
        let (Some(view), Some(state)) = (self.app.view_for(id), self.app.window_state(id)) else {
            return Ok(());
        };
        let size = state.size();
        let theme = self.app.theme().clone();
        let direction = self.app.layout_direction(id);
        let safe = self.app.environment_for(id, &rustnative_core::keys::SAFE_AREA);
        let mapping = self.config.mapping;
        let measurer = TuiMeasurer::new(mapping, self.width);
        let model = self.models.entry(id).or_default();
        model.realize(&view, &theme, size, &measurer, mapping, direction, safe)?;
        for node in model.removed().clone() {
            self.forget_animations(id, node);
        }
        Ok(())
    }

    /// [`Self::realize`], and the transitions it starts.
    fn realize_and_animate(&mut self, id: WindowId) -> Result<(), TreeError> {
        self.realize(id)?;
        let now = self.now();
        let theme = self.app.theme().clone();
        let Some(model) = self.models.get(&id) else { return Ok(()) };
        // What the realization replaced, against what replaced it: the
        // nodes realized again, not the tree (L3-F30).
        let before = transitioned_values(model.replaced().iter(), &theme);
        let after = transitioned_values(
            model.replaced().iter().filter_map(|old| model.get(old.id)),
            &theme,
        );
        let timeline = self.timelines.entry(id).or_default();
        for ((node, property), (to, transition)) in &after {
            if let Some((from, _)) = before.get(&(*node, *property))
                && from != to
            {
                let held = self.animated.entry(id).or_default();
                let request = TransitionRequest {
                    node: *node,
                    property: *property,
                    from: held.get(&(*node, *property)).copied().unwrap_or(*from),
                    to: *to,
                    transition: *transition,
                };
                if let Some(frame) = timeline.request(&request, now) {
                    apply_frame(held, &frame);
                }
            }
        }
        Ok(())
    }

    /// Reports the laid-out sizes window `id`'s components read; whether
    /// that rendered anything.
    fn report_sizes(&mut self, id: WindowId) -> bool {
        let Some(model) = self.models.get(&id) else { return false };
        let sizes: Vec<_> = self
            .app
            .watched_nodes(id)
            .into_iter()
            .filter_map(|node| Some((node, model.get(node)?.rect.size())))
            .collect();
        self.app.report_sizes(id, sizes)
    }

    /// Realizes every window, and tells each what that laid out: ranges of
    /// its virtual lists and sizes it reads, which can render more. `None`
    /// when what failed would fail again: there is no frame. A message whose
    /// handler panicked is gone, and the frame goes on without it.
    fn realize_all(&mut self) -> Option<()> {
        rustnative_core::perf::realized();
        self.realize_each(Self::realize_and_animate)?;
        for _ in 0..4 {
            let mut reported = false;
            for id in self.app.window_ids() {
                let ranges =
                    self.models.get_mut(&id).map(TuiModel::range_changes).unwrap_or_default();
                reported |= !ranges.is_empty();
                reported |= self.contained_in(id, |session| session.report_sizes(id))?;
                for (target, range) in ranges {
                    self.dispatch(id, Event::VisibleRangeChanged { target, range });
                }
            }
            if !reported {
                break;
            }
            // One pump: what it leaves ready resumes through the loop
            // (M5); the frame below needs only what the reports changed.
            self.report_resumes();
            self.pump_windows(Application::pump_tasks_for, &mut Vec::new());
            self.realize_each(Self::realize_and_animate)?;
        }
        for (id, node) in std::mem::take(&mut self.awaited) {
            if self.models.get(&id).is_none_or(|model| model.get(node).is_none()) {
                self.forget_animations(id, node);
            }
        }
        Some(())
    }

    fn tick_animations(&mut self) {
        let now = self.now();
        let mut finished = Vec::new();
        for (id, timeline) in &mut self.timelines {
            if !timeline.is_active() {
                continue;
            }
            let output = timeline.tick(now);
            let overrides = self.animated.entry(*id).or_default();
            for frame in &output.frames {
                apply_frame(overrides, frame);
            }
            for done in output.finished {
                if matches!(done.owner, AnimationOwner::Component(_)) {
                    finished.push((*id, done.node, done.property));
                }
            }
        }
        for (window, target, property) in finished {
            self.dispatch(window, Event::AnimationFinished { target, property });
        }
    }

    /// Writes a frame now: realize, paint, and the damage.
    pub fn frame(&mut self) {
        let windows = self.stack.len();
        self.failed = self.compose().is_none();
        if self.failed {
            // What it had put together is not written, and `failed` holds
            // the next one back until another event, or now if the window
            // was closed for this.
            drop(self.encoder.take());
            self.last_frame = Some(self.now());
            self.dirty = self.stack.len() != windows;
        }
        // What the frame reported can have rendered, and asked for more: a
        // caret's place, an animation. Taken now, it is drawn next, not
        // after the next event. A frame that failed waits for that event,
        // or one that asks and fails each time would never rest.
        if !self.failed {
            self.answer_requests();
        }
        // It can ask for the end too.
        self.answer_quit();
    }

    /// The steps of a frame, each inside the panic boundary of the window
    /// it is for; `None` when one failed.
    fn compose(&mut self) -> Option<()> {
        self.contained(Self::tick_animations)?;
        self.realize_all()?;
        // A handler can have ended the run, and the terminal is given back.
        if self.failure.is_some() {
            return None;
        }
        self.contained(Self::draw)
    }

    fn draw(&mut self) {
        let now = self.now();
        let (columns, rows) = self.terminal.size();
        if self.shown.columns() != columns || self.shown.rows() != rows {
            self.shown.resize(columns, rows);
            self.full_redraw = true;
        }
        let mut next = Grid::new(columns, rows);
        let top = self.shown_window();
        let title =
            top.and_then(|id| self.app.window_for(id)).map(|window| window.title().to_owned());
        let mut cursor = None;
        if let Some(id) = top {
            let overrides = self.animated.get(&id).cloned().unwrap_or_default();
            let animated = move |node: NodeId, property: AnimatedProperty| {
                overrides.get(&(node, property)).copied()
            };
            let context = PaintContext {
                theme: &self.app.theme().clone(),
                baseline: &self.baseline,
                mapping: self.config.mapping,
                width: self.width,
                background: self.profile.background,
                now,
                reduced_motion: self.motion == MotionPreference::Reduced,
                has_color: self.profile.color_depth != ColorDepth::None,
                animated: &animated,
            };
            if let Some(model) = self.models.get_mut(&id) {
                let values = self.animated.get(&id);
                model.set_animated_opacity(values.into_iter().flatten().filter_map(
                    |((node, _), value)| match value {
                        AnimatedValue::Scalar(opacity) => Some((*node, opacity.get())),
                        _ => None,
                    },
                ));
                cursor = paint::paint_window(model, &mut next, &context);
            }
            // The inspector's overlay, when one turned it on, over the
            // application (`PLAN.md` Milestone 44).
            // Every node's window rectangle is a walk of the whole tree, so
            // it is taken only while an overlay is shown (L3-F30): with
            // none, an empty map answers whether one is.
            let overlay = self.app.overlay_draw_list(id, &HashMap::new()).and_then(|_| {
                let rects = crate::inspect::TuiInspect::new(
                    &self.models,
                    &self.capabilities,
                    self.config.mapping,
                )
                .window_rects(id);
                self.app.overlay_draw_list(id, &rects)
            });
            if let Some(overlay) = overlay {
                paint::paint_overlay(&mut next, &overlay, &context);
            }
        }
        // This frame covers what was reported while it was made. A frame of
        // its own for that would be reported on as well, and so on for ever.
        if self.terminal.was_reported_on() {
            self.encoder.invalidate();
            self.full_redraw = true;
        }
        let depth = self.profile.color_depth;
        let sync = self.profile.synchronized_output();
        if sync {
            self.encoder.raw(seq::BEGIN_SYNC);
        }
        if let (Some(id), Some(title)) = (top, title)
            && self.titles.get(&id) != Some(&title)
        {
            self.titles.clear();
            self.titles.insert(id, title.clone());
            self.encoder.raw(&seq::title(&title));
        }
        let cells = if self.full_redraw {
            self.stats.full_redraws += 1;
            write_full(&mut self.encoder, &next, depth)
        } else {
            write_diff(&mut self.encoder, &self.shown, &next, depth)
        };
        self.stats.cells_written += cells as u64;
        let cursor_changed = cursor != self.cursor || cells > 0 || self.full_redraw;
        if cursor_changed {
            match cursor {
                Some(spot) => {
                    self.encoder.move_to(spot.x, spot.y);
                    self.encoder.raw(if spot.visible {
                        seq::SHOW_CURSOR
                    } else {
                        seq::HIDE_CURSOR
                    });
                }
                None => self.encoder.raw(seq::HIDE_CURSOR),
            }
        }
        if sync {
            self.encoder.raw(seq::END_SYNC);
        }
        let bytes = self.encoder.take();
        self.cursor = cursor;
        self.shown = next;
        // Before the write: a terminal that was given back while this frame
        // was made is taken again there, and the next frame is whole.
        self.full_redraw = false;
        self.dirty = false;
        self.write(&bytes);
        self.last_frame = Some(now);
        self.stats.frames += 1;
        rustnative_core::perf::frame();
    }

    /// Ends the session: the application told, unless it was, state flushed,
    /// the terminal given back.
    ///
    /// # Errors
    ///
    /// The final state flush failed: what the application last saved did
    /// not reach its store. The terminal is given back either way, after the
    /// flush: a host that ends the process once it has its terminal back (a
    /// closing Windows console) must not cut the save short.
    pub fn finish(&mut self) -> Result<(), rustnative_core::ServiceError> {
        if !std::mem::take(&mut self.entered) {
            return Ok(());
        }
        self.next_save = None;
        // A run that failed has told nobody yet. The failure stays the reason
        // the run ended, whatever comes of this. After a panic, which gave the
        // terminal back, one here ends nothing and is no second crash: what
        // could not render may be asked to once more.
        let ended = matches!(self.failure, Some(SessionError::ComponentPanicked(_)));
        if let Err(panicked) =
            rustnative_core::panic::guarded("the end of the run", ended, || self.tell_end())
        {
            self.fail(SessionError::ComponentPanicked(panicked.message));
        }
        let flushed =
            rustnative_core::panic::guarded("the final save", false, || self.app.flush_state());
        self.terminal.restore();
        flushed.unwrap_or_else(|panicked| {
            self.fail(SessionError::ComponentPanicked(panicked.message));
            Ok(())
        })
    }

    // ------------------------------------------------------------------
    // Input: host behaviour, then portable events
    // ------------------------------------------------------------------

    fn input(&mut self, event: InputEvent) {
        // What came in the same read as the end, a shortcut too.
        if self.quit {
            return;
        }
        match event {
            InputEvent::Reply(reply) => self.reply(&reply),
            InputEvent::Key(key) => self.key(&key),
            InputEvent::Paste(text) => self.paste(&text),
            InputEvent::Mouse(mouse) => self.mouse(mouse),
            InputEvent::Focus(_) => self.dirty = true,
        }
    }

    fn reply(&mut self, reply: &Reply) {
        if let Reply::Clipboard(text) = &reply {
            let refused = self.channel.is_refusal(text);
            let own = refused.then(|| self.channel.local_clipboard()).flatten();
            self.channel.clipboard_reply(text);
            let (answered, waiting) = std::mem::take(&mut self.pastes)
                .into_iter()
                .partition(|(_, _, read)| read.ended().is_some());
            self.pastes = waiting;
            for (window, target, _) in answered {
                self.insert_into(window, target, own.as_deref().unwrap_or(text));
            }
            // It says nothing of whether the terminal can be read.
            if refused {
                return;
            }
        }
        let before = self.profile.clone();
        self.profile.accept(reply);
        // At once, not when the probe ends: a slow terminal answers after
        // its deadline too.
        if matches!(reply, Reply::KittyKeyboard(_)) {
            self.push(Pushed::KittyKeys);
        }
        // A clipboard's answer is to a read, not to the probe.
        let late = self.probe_until.is_none()
            && !matches!(reply, Reply::Clipboard(_))
            && self.profile != before;
        if late || (matches!(reply, Reply::PrimaryAttributes(_)) && self.probe_until.is_some()) {
            self.finish_probe();
        }
    }

    fn top(&self) -> Option<(WindowId, Option<NodeId>)> {
        let id = self.shown_window()?;
        Some((id, self.models.get(&id).and_then(TuiModel::focused)))
    }

    /// Moves `window`'s focus to `next`, and scrolls what it is in, in that
    /// window, until it is seen. Not for what is `pressed`: that is seen
    /// already, and must not move from under the pointer.
    fn move_focus(&mut self, window: WindowId, next: Option<NodeId>, pressed: bool) {
        let Some(model) = self.models.get_mut(&window) else { return };
        let previous = model.focused();
        if previous == next {
            return;
        }
        model.set_focused(next);
        if let Some(previous) = previous {
            self.dispatch(window, Event::FocusLost { target: previous });
        }
        if let Some(next) = next {
            self.dispatch(window, Event::FocusGained { target: next });
        }
        if pressed {
            return;
        }
        if let Some(model) = self.models.get_mut(&window) {
            // After the events, which may have moved the focus back.
            let moved = model.focused() != previous;
            if moved && model.focused().is_some_and(|focused| model.reveal(focused)) {
                self.dirty = true;
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "the host's key handling, in the order hosts apply it"
    )]
    fn key(&mut self, key: &Key) {
        if key.kind == KeyKind::Release {
            if let Some((window, focused)) = self.top() {
                self.dispatch(
                    window,
                    Event::KeyUp { target: focused, key: key.code, modifiers: key.modifiers },
                );
            }
            return;
        }
        let Some((window, focused)) = self.top() else { return };
        // An open select's list takes its keys first.
        if let Some(target) = focused
            && self.models.get(&window).is_some_and(|model| model.widget(target).open)
            && self.popup_key(window, target, key)
        {
            return;
        }
        let modifiers = key.modifiers;
        if key.code == KeyCode::Tab && !modifiers.ctrl && !modifiers.alt {
            let next = self.models.get(&window).and_then(|model| model.next_focus(modifiers.shift));
            self.move_focus(window, next, false);
            return;
        }
        // Few terminals say that a press is a repeat, and none that sends
        // Enter as it always was: there a key held on is pressed again.
        let repeated = key.kind == KeyKind::Repeat;
        let taken = if repeated {
            self.app.repeat_shortcut(window, key.code, modifiers, focused)
        } else {
            self.app.handle_shortcut(window, key.code, modifiers, focused)
        };
        if taken {
            self.dirty = true;
            return;
        }
        let (target, key_code) = (focused, key.code);
        self.dispatch(window, Event::KeyDown { target, key: key_code, modifiers, repeated });
        let handled = focused.is_some_and(|target| self.widget_key(window, target, key));
        if !handled {
            if let Some(text) = &key.text
                && !modifiers.ctrl
                && !modifiers.alt
                && !modifiers.meta
                && text != "\t"
            {
                self.dispatch(window, Event::TextInput { target: focused, text: text.clone() });
            }
            let ctrl_only = modifiers.ctrl && !modifiers.alt && !modifiers.shift && !modifiers.meta;
            match key.code {
                KeyCode::Character('c') if ctrl_only => {
                    if let Some(shown) = self.shown_window() {
                        self.close(shown);
                    }
                }
                KeyCode::Character('z') if ctrl_only && self.config.suspend_key => self.suspend(),
                KeyCode::PageUp | KeyCode::PageDown => {
                    let sign = if key.code == KeyCode::PageDown { 1 } else { -1 };
                    if let Some(target) = focused {
                        let page = self.models.get(&window).and_then(|model| {
                            let scroller = model.scroller(target, true, sign)?;
                            Some((scroller, model.get(scroller)?.rect.height))
                        });
                        if let Some((scroller, height)) = page {
                            self.scroll_node(
                                window,
                                scroller,
                                0,
                                sign * (height - self.cell_height()).max(self.cell_height()),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        // The key was the end: `Terminating` is the last thing told.
        if self.quit {
            return;
        }
        let focused = self.models.get(&window).and_then(TuiModel::focused);
        self.dispatch(window, Event::KeyUp { target: focused, key: key.code, modifiers });
    }

    fn cell_height(&self) -> i32 {
        i32::try_from(self.config.mapping.unit_height()).unwrap_or(16)
    }

    /// Asks window `window` to close, and closes it unless its component
    /// kept it open (`WindowRequests::keep_open`). Without the primary one
    /// the run ends. Once it has, nothing is asked again: a second Ctrl+C
    /// can come in the same read.
    fn close(&mut self, window: WindowId) {
        if self.quit {
            return;
        }
        self.dispatch(window, Event::WindowCloseRequested { window });
        if self.failure.is_some() || !self.app.close_answered(window) {
            return;
        }
        if window == WindowId::PRIMARY {
            self.end();
        } else {
            self.sync_windows();
        }
    }

    /// Has the focused control do what `key` asks of it: once for each
    /// press, as on every host, for a repeated one may send or delete again.
    /// A terminal that does not say that a key repeats presses it again.
    fn activate(&mut self, window: WindowId, key: &Key, event: Event) {
        if key.kind != KeyKind::Repeat {
            self.dispatch(window, event);
        }
    }

    /// The focused widget's own keys; returns whether it used the key.
    #[allow(clippy::too_many_lines, reason = "one arm per widget")]
    fn widget_key(&mut self, window: WindowId, target: NodeId, key: &Key) -> bool {
        let Some(node) = self.models.get(&window).and_then(|model| model.get(target)).cloned()
        else {
            return false;
        };
        if !self.interactable(window, target) {
            return false;
        }
        let activate = matches!(key.code, KeyCode::Enter | KeyCode::Space)
            && !key.modifiers.ctrl
            && !key.modifiers.alt;
        let step = |code: KeyCode| match code {
            KeyCode::ArrowLeft | KeyCode::ArrowDown => Some(-1),
            KeyCode::ArrowRight | KeyCode::ArrowUp => Some(1),
            _ => None,
        };
        if node.is_text_field() {
            let multiline = node.kind != NodeKind::TextInput;
            let columns = usize::try_from(node.cells.width.max(1)).unwrap_or(1);
            let value =
                self.models.get(&window).map(|model| model.value(target)).unwrap_or_default();
            let Some(model) = self.models.get_mut(&window) else { return false };
            let before = model.widget(target);
            let mut widget = before;
            let mut outcome = if node.masked {
                edit::masked_key(&value, &mut widget.edit, key, columns, self.width)
            } else {
                edit::key(&value, &mut widget.edit, key, multiline, columns, self.width)
            };
            // A read-only field is read: the caret moves, and its text is
            // selected and copied. A key that would edit it is used up.
            if node.accessibility.is_read_only() && (outcome.value.is_some() || outcome.paste) {
                widget = before;
                outcome = edit::Outcome { handled: true, ..edit::Outcome::default() };
            }
            *model.widget_mut(target) = widget;
            if let Some(copied) = &outcome.copied {
                self.channel.copy(copied);
            }
            if outcome.paste {
                if self.profile.clipboard == ClipboardSupport::ReadWrite {
                    let read = self.channel.read_clipboard(PASTE_TIMEOUT);
                    self.pastes.push((window, target, read));
                } else if let Some(text) = self.channel.local_clipboard() {
                    self.insert_into(window, target, &text);
                }
            }
            if let Some(next) = outcome.value {
                if let Some(model) = self.models.get_mut(&window) {
                    model.set_value(target, next.clone());
                }
                self.dispatch(window, Event::TextChanged { target, value: next });
            }
            self.dirty = true;
            return outcome.handled || outcome.paste;
        }
        match (&node.kind, &node.control) {
            (NodeKind::Button, _) if activate => {
                self.activate(window, key, Event::Click { target });
                true
            }
            (NodeKind::TabBar, _) => {
                let Some(tabs) = &node.tabs else { return false };
                let count = tabs.labels().len();
                let next = match key.code {
                    KeyCode::ArrowLeft => tabs.selected().checked_sub(1).or(count.checked_sub(1)),
                    KeyCode::ArrowRight => Some((tabs.selected() + 1) % count.max(1)),
                    KeyCode::Home => Some(0),
                    KeyCode::End => count.checked_sub(1),
                    _ => None,
                };
                match next {
                    Some(index) if index < count => {
                        self.dispatch(window, Event::TabSelected { target, index });
                        true
                    }
                    _ => false,
                }
            }
            (_, Some(Control::Checkbox { checked, .. })) if activate => {
                self.activate(window, key, Event::Toggled { target, on: !checked });
                true
            }
            (_, Some(Control::Toggle { on, .. })) if activate => {
                self.activate(window, key, Event::Toggled { target, on: !on });
                true
            }
            (_, Some(Control::Radio { .. })) if activate => {
                self.activate(window, key, Event::Toggled { target, on: true });
                true
            }
            (NodeKind::Button, _) | (_, Some(Control::Radio { .. })) => {
                use KeyCode::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
                if !matches!(key.code, ArrowDown | ArrowLeft | ArrowRight | ArrowUp) {
                    return false;
                }
                // Among what the component shows now, which the key can have
                // changed since the last frame.
                if !matches!(
                    self.contained_in(window, |session| session.realize_and_animate(window)),
                    Some(Ok(()))
                ) {
                    return false;
                }
                let model = self.models.get(&window);
                let next =
                    model.and_then(|model| model.next_in_group(target, key.code, key.modifiers));
                // Nor behind a dialog that the component opened on the key.
                let next = next.filter(|_| !self.application().has_dialog(window));
                let Some((next, chosen)) = next else { return false };
                self.move_focus(window, Some(next), false);
                // Nor behind one that it opened as this got the focus.
                if let Some(chosen) = chosen.filter(|_| !self.application().has_dialog(window)) {
                    self.dispatch(window, chosen);
                }
                true
            }
            (_, Some(Control::Link { .. })) if key.code == KeyCode::Enter => {
                self.activate(window, key, Event::Click { target });
                true
            }
            (
                _,
                Some(Control::Slider { value, min, max } | Control::Spinner { value, min, max }),
            ) => {
                let page = paint::page(*min, *max);
                let moved = |by| paint::moved(*min, *max, *value, by);
                let next = match key.code {
                    KeyCode::Home => Some(*min),
                    KeyCode::End => Some(*max),
                    KeyCode::PageUp => Some(moved(page)),
                    KeyCode::PageDown => Some(moved(-page)),
                    code => step(code).map(moved),
                };
                match next {
                    Some(next) => {
                        if next != *value {
                            self.dispatch(window, Event::ValueChanged { target, value: next });
                        }
                        true
                    }
                    None => false,
                }
            }
            (_, Some(Control::Select { options, selected })) => {
                let count = options.len();
                if activate || (key.code == KeyCode::ArrowDown && key.modifiers.alt) {
                    if key.kind != KeyKind::Repeat {
                        self.open_select(window, target, *selected);
                    }
                    return true;
                }
                let next = match key.code {
                    KeyCode::ArrowUp => selected.map_or(Some(0), |index| index.checked_sub(1)),
                    KeyCode::ArrowDown => {
                        Some(selected.map_or(0, |index| (index + 1).min(count.saturating_sub(1))))
                    }
                    KeyCode::Home => Some(0),
                    KeyCode::End => count.checked_sub(1),
                    _ => return false,
                };
                if let Some(index) =
                    next.filter(|index| *index < count && Some(*index) != *selected)
                {
                    self.dispatch(window, Event::SelectionChanged { target, index: Some(index) });
                }
                true
            }
            (_, Some(Control::ListBox { items, selected })) => {
                let count = items.len();
                let rows = usize::try_from(node.cells.height.max(1)).unwrap_or(1);
                let cursor = self
                    .models
                    .get(&window)
                    .and_then(|model| model.widget(target).cursor)
                    .or(*selected);
                let moved = match key.code {
                    KeyCode::ArrowUp => Some(cursor.map_or(0, |c| c.saturating_sub(1))),
                    KeyCode::ArrowDown => {
                        Some(cursor.map_or(0, |c| (c + 1).min(count.saturating_sub(1))))
                    }
                    KeyCode::PageUp => Some(cursor.map_or(0, |c| c.saturating_sub(rows))),
                    KeyCode::PageDown => {
                        Some(cursor.map_or(0, |c| (c + rows).min(count.saturating_sub(1))))
                    }
                    KeyCode::Home => Some(0),
                    KeyCode::End => count.checked_sub(1),
                    KeyCode::Space | KeyCode::Enter => {
                        if let Some(index) = cursor.filter(|index| *index < count)
                            && Some(index) != *selected
                        {
                            self.dispatch(
                                window,
                                Event::SelectionChanged { target, index: Some(index) },
                            );
                        }
                        return true;
                    }
                    _ => return false,
                };
                if let Some(index) = moved.filter(|index| *index < count) {
                    if let Some(model) = self.models.get_mut(&window) {
                        model.move_list_cursor(target, index);
                    }
                    // Moving the cursor selects, as a native single-choice
                    // list does.
                    if Some(index) != *selected {
                        self.dispatch(
                            window,
                            Event::SelectionChanged { target, index: Some(index) },
                        );
                    }
                }
                self.dirty = true;
                true
            }
            (_, Some(Control::DatePicker { date })) => {
                let Some(model) = self.models.get_mut(&window) else { return false };
                let widget = model.widget_mut(target);
                match key.code {
                    KeyCode::ArrowLeft => widget.segment = widget.segment.saturating_sub(1),
                    KeyCode::ArrowRight => widget.segment = (widget.segment + 1).min(2),
                    KeyCode::ArrowUp | KeyCode::ArrowDown => {
                        let delta: i32 = if key.code == KeyCode::ArrowUp { 1 } else { -1 };
                        let (mut year, mut month, mut day) =
                            (date.year(), i32::from(date.month()), i32::from(date.day()));
                        match widget.segment {
                            0 => year += delta,
                            1 => month = (month - 1 + delta).rem_euclid(12) + 1,
                            _ => day += delta,
                        }
                        let next = (1..=4)
                            .find_map(|back| {
                                let day = if widget.segment == 2 { day } else { day - back + 1 };
                                rustnative_core::CalendarDate::new(
                                    year.clamp(1, 9999),
                                    u8::try_from(month).unwrap_or(1),
                                    u8::try_from(day.clamp(1, 31)).unwrap_or(1),
                                )
                            })
                            .or_else(|| {
                                // Past the month's last day: wrap to the first.
                                rustnative_core::CalendarDate::new(
                                    year.clamp(1, 9999),
                                    u8::try_from(month).unwrap_or(1),
                                    1,
                                )
                            });
                        if let Some(next) = next.filter(|next| next != date) {
                            self.dispatch(window, Event::DateChanged { target, date: next });
                        }
                    }
                    _ => return false,
                }
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    /// Opens a select's list, which is there to choose from: a read-only
    /// one has none.
    fn open_select(&mut self, window: WindowId, target: NodeId, selected: Option<usize>) {
        if self.is_read_only(window, target) {
            return;
        }
        if let Some(model) = self.models.get_mut(&window) {
            let widget = model.widget_mut(target);
            widget.open = true;
            widget.cursor = selected.or(Some(0));
        }
        self.dirty = true;
    }

    fn popup_key(&mut self, window: WindowId, target: NodeId, key: &Key) -> bool {
        let Some(node) = self.models.get(&window).and_then(|model| model.get(target)).cloned()
        else {
            return false;
        };
        let Some(Control::Select { options, selected }) = &node.control else { return false };
        let count = options.len();
        let Some(model) = self.models.get_mut(&window) else { return false };
        let widget = model.widget_mut(target);
        let cursor = widget.cursor.or(*selected).unwrap_or(0);
        self.dirty = true;
        match key.code {
            KeyCode::Escape => widget.open = false,
            KeyCode::ArrowUp => widget.cursor = Some(cursor.saturating_sub(1)),
            KeyCode::ArrowDown => widget.cursor = Some((cursor + 1).min(count.saturating_sub(1))),
            KeyCode::Home => widget.cursor = Some(0),
            KeyCode::End => widget.cursor = count.checked_sub(1),
            KeyCode::PageUp => widget.cursor = Some(cursor.saturating_sub(8)),
            KeyCode::PageDown => widget.cursor = Some((cursor + 8).min(count.saturating_sub(1))),
            // The one that opened the list, held on, chooses nothing.
            KeyCode::Enter | KeyCode::Space if key.kind == KeyKind::Repeat => {}
            KeyCode::Enter | KeyCode::Space => {
                widget.open = false;
                if cursor < count && Some(cursor) != *selected {
                    self.dispatch(window, Event::SelectionChanged { target, index: Some(cursor) });
                }
            }
            KeyCode::Tab => {
                widget.open = false;
                return false;
            }
            _ => return true,
        }
        true
    }

    fn insert_into(&mut self, window: WindowId, target: NodeId, text: &str) {
        let Some(model) = self.models.get_mut(&window) else { return };
        let Some(node) = model.get(target).cloned() else { return };
        // It may have become read-only since the paste was asked for.
        if !node.is_text_field()
            || !model.is_interactable(target)
            || node.accessibility.is_read_only()
        {
            return;
        }
        let value = model.value(target);
        let mut widget = model.widget(target);
        let next = edit::insert(&value, &mut widget.edit, text, node.kind != NodeKind::TextInput);
        *model.widget_mut(target) = widget;
        model.set_value(target, next.clone());
        self.dispatch(window, Event::TextChanged { target, value: next });
    }

    fn paste(&mut self, text: &str) {
        let Some((window, focused)) = self.top() else { return };
        let field = focused.filter(|target| {
            self.models
                .get(&window)
                .and_then(|model| model.get(*target))
                .is_some_and(super::model::RealizedNode::is_text_field)
        });
        match field {
            Some(target) => self.insert_into(window, target, text),
            None => {
                self.dispatch(window, Event::TextInput { target: focused, text: text.to_owned() });
            }
        }
    }

    /// Scrolls `node` to show what is `dx` to the right and `dy` further
    /// down.
    fn scroll_node(&mut self, window: WindowId, node: NodeId, dx: i32, dy: i32) {
        let Some(model) = self.models.get_mut(&window) else { return };
        let Some((current, direction)) = model.get(node).map(|node| (node.scroll, node.direction))
        else {
            return;
        };
        // A viewport change only: no render (`PLAN.md` 2.10); the next
        // frame places the content and reports a virtual list's range.
        if model.scroll_to(node, current.dragged_by(Point::new(-dx, -dy), direction)) {
            self.dirty = true;
        }
    }

    fn pointer_event(
        &self,
        window: WindowId,
        target: NodeId,
        mouse: &Mouse,
        button: Option<PointerButton>,
    ) -> Option<PointerEvent> {
        let model = self.models.get(&window)?;
        let node = model.get(target)?;
        let point = self.config.mapping.unit_center(i32::from(mouse.column), i32::from(mouse.row));
        // A drag goes on over a node that was scrolled far away.
        let local = Point::new(
            point.x.saturating_sub(node.window_rect.x),
            point.y.saturating_sub(node.window_rect.y),
        );
        let mut event = PointerEvent::new(1, PointerKind::Mouse, local, self.now())
            .with_modifiers(mouse.modifiers);
        if let Some(button) = button {
            event = event.with_button(button).with_buttons(PointerButtons::none().with(button));
        }
        if let Some(list) = &node.draw_list {
            let region = list.hit_test(
                f32::from(i16::try_from(local.x).unwrap_or(i16::MAX)),
                f32::from(i16::try_from(local.y).unwrap_or(i16::MAX)),
            );
            event = event.with_region(region);
        }
        Some(event)
    }

    #[allow(clippy::too_many_lines, reason = "press, drag, release, motion, and wheel")]
    fn mouse(&mut self, mouse: Mouse) {
        let Some(window) = self.shown_window() else { return };
        let (x, y) = (i32::from(mouse.column), i32::from(mouse.row));
        let button = |button: MouseButton| match button {
            MouseButton::Left => Some(PointerButton::Primary),
            MouseButton::Right => Some(PointerButton::Secondary),
            MouseButton::Middle => Some(PointerButton::Middle),
            MouseButton::Other(8) => Some(PointerButton::Back),
            MouseButton::Other(9) => Some(PointerButton::Forward),
            MouseButton::Other(_) => None,
        };
        // An open select's list is hit first.
        if let Some(focused) = self.models.get(&window).and_then(TuiModel::focused)
            && self.models.get(&window).is_some_and(|model| model.widget(focused).open)
            && let MouseKind::Down(_) | MouseKind::Wheel(..) = mouse.kind
            && self.popup_mouse(window, focused, &mouse)
        {
            return;
        }
        let hit = self.models.get(&window).and_then(|model| model.hit_test(x, y));
        match mouse.kind {
            MouseKind::Wheel(dx, dy) => {
                let Some(hit) = hit else { return };
                let vertical = dy != 0;
                let sign = i32::from(if vertical { dy } else { dx });
                let wheel_target = self.models.get(&window).and_then(|model| {
                    model
                        .ancestry(hit)
                        .into_iter()
                        .find(|id| model.get(*id).is_some_and(|node| node.input.wants_wheel()))
                });
                if let Some(target) = wheel_target {
                    let delta = WheelDelta::Lines {
                        x: i32::from(dx) * WheelDelta::DETENT,
                        y: -i32::from(dy) * WheelDelta::DETENT,
                    };
                    self.dispatch(window, Event::Wheel { target, delta });
                }
                // A list box scrolls its items; anything else its nearest
                // scrolling container.
                let list = self.models.get(&window).and_then(|model| {
                    let node = model.get(hit)?;
                    matches!(node.control, Some(Control::ListBox { .. })).then_some(hit)
                });
                if let Some(list) = list {
                    if let Some(model) = self.models.get_mut(&window) {
                        model.scroll_list(list, if sign > 0 { 3 } else { -3 });
                    }
                    self.dirty = true;
                    return;
                }
                let scroller =
                    self.models.get(&window).and_then(|model| model.scroller(hit, vertical, sign));
                if let Some(scroller) = scroller {
                    let amount = WHEEL_LINES * sign;
                    let (dx, dy) = if vertical {
                        (0, amount * self.cell_height())
                    } else {
                        (amount * i32::try_from(self.config.mapping.unit_width()).unwrap_or(8), 0)
                    };
                    self.scroll_node(window, scroller, dx, dy);
                }
            }
            MouseKind::Down(pressed) => {
                let Some(target) = hit else {
                    self.close_popups(window);
                    return;
                };
                if !self.interactable(window, target) {
                    return;
                }
                self.close_popups(window);
                // Focus moves to the nearest focusable node from the hit up.
                let focus = self.models.get(&window).and_then(|model| {
                    model.ancestry(target).into_iter().find(|id| {
                        model
                            .get(*id)
                            .is_some_and(|node| node.accessibility.is_focusable() && !node.disabled)
                    })
                });
                if pressed == MouseButton::Left
                    && let Some(focus) = focus
                {
                    self.move_focus(window, Some(focus), true);
                }
                let widget = (pressed == MouseButton::Left).then_some(focus.unwrap_or(target));
                self.press = Some(Press { window, node: target, button: pressed, widget });
                self.last_press_column = Some(x);
                if let Some(model) = self.models.get_mut(&window) {
                    model.set_pressed(Some(target));
                }
                if let Some(pointer) = self.pointer_target(window, target).and_then(|node| {
                    self.pointer_event(window, node, &mouse, button(pressed))
                        .map(|event| (node, event))
                }) {
                    self.dispatch(
                        window,
                        Event::PointerDown { target: pointer.0, pointer: pointer.1 },
                    );
                }
                if let Some(widget) = widget {
                    self.press_widget(window, widget, x, y, false);
                }
                self.dirty = true;
            }
            MouseKind::Drag(held) => {
                let Some(press) = self.press else { return };
                let window = press.window;
                let target = self.pointer_capture.map_or(press.node, |(node, _)| node);
                if let Some(pointer) = self.pointer_target(window, target).and_then(|node| {
                    self.pointer_event(window, node, &mouse, button(held))
                        .map(|event| (node, event))
                }) {
                    self.dispatch(
                        window,
                        Event::PointerMove { target: pointer.0, pointer: pointer.1 },
                    );
                }
                if let Some(widget) = press.widget.filter(|_| held == MouseButton::Left) {
                    self.press_widget(window, widget, x, y, true);
                }
            }
            MouseKind::Up(_) => {
                let Some(press) = self.press.take() else { return };
                if let Some(model) = self.models.get_mut(&press.window) {
                    model.set_pressed(None);
                }
                let target = self.pointer_capture.map_or(press.node, |(node, _)| node);
                if let Some(pointer) = self.pointer_target(press.window, target).and_then(|node| {
                    self.pointer_event(press.window, node, &mouse, button(press.button))
                        .map(|event| (node, event))
                }) {
                    self.dispatch(
                        press.window,
                        Event::PointerUp { target: pointer.0, pointer: pointer.1 },
                    );
                }
                self.pointer_capture = None;
                // A click: pressed and released over the same control.
                if press.button == MouseButton::Left && press.window == window {
                    let over = hit.is_some_and(|hit| {
                        hit == press.node
                            || self
                                .models
                                .get(&window)
                                .is_some_and(|model| model.ancestry(hit).contains(&press.node))
                    });
                    if over {
                        self.release_widget(window, press.node);
                    }
                }
                self.dirty = true;
            }
            MouseKind::Move => {
                let hover = hit.and_then(|hit| self.pointer_target(window, hit)).or(hit);
                let previous = self.models.get(&window).and_then(TuiModel::hovered);
                if hover != previous {
                    if let Some(model) = self.models.get_mut(&window) {
                        model.set_hovered(hover);
                    }
                    if let Some(previous) = previous.filter(|id| self.wants_pointer(window, *id)) {
                        self.dispatch(window, Event::PointerLeave { target: previous });
                    }
                    if let Some(next) = hover.filter(|id| self.wants_pointer(window, *id)) {
                        self.dispatch(window, Event::PointerEnter { target: next });
                    }
                    self.dirty = true;
                }
                if let Some(target) = hit.and_then(|hit| self.pointer_target(window, hit))
                    && let Some(event) = self.pointer_event(window, target, &mouse, None)
                {
                    self.dispatch(window, Event::PointerMove { target, pointer: event });
                }
            }
        }
    }

    fn interactable(&self, window: WindowId, id: NodeId) -> bool {
        self.models.get(&window).is_some_and(|model| model.is_interactable(id))
    }

    /// Whether `id` is a control a person reads and does not change
    /// ([`rustnative_core::AccessibilityInfo::read_only`]).
    fn is_read_only(&self, window: WindowId, id: NodeId) -> bool {
        self.models
            .get(&window)
            .and_then(|model| model.get(id))
            .is_some_and(|node| node.accessibility.is_read_only())
    }

    fn wants_pointer(&self, window: WindowId, id: NodeId) -> bool {
        self.models
            .get(&window)
            .and_then(|model| model.get(id))
            .is_some_and(|node| node.input.wants_pointer())
    }

    /// The nearest node from `id` up with pointer interest.
    fn pointer_target(&self, window: WindowId, id: NodeId) -> Option<NodeId> {
        let model = self.models.get(&window)?;
        model
            .ancestry(id)
            .into_iter()
            .find(|candidate| model.get(*candidate).is_some_and(|node| node.input.wants_pointer()))
    }

    fn close_popups(&mut self, window: WindowId) {
        if let Some(model) = self.models.get_mut(&window)
            && let Some(focused) = model.focused()
            && model.widget(focused).open
        {
            model.widget_mut(focused).open = false;
            self.dirty = true;
        }
    }

    fn popup_mouse(&mut self, window: WindowId, select: NodeId, mouse: &Mouse) -> bool {
        let Some(node) = self.models.get(&window).and_then(|model| model.get(select)).cloned()
        else {
            return false;
        };
        let Some(Control::Select { options, selected }) = &node.control else { return false };
        let frame = paint::popup_frame(&node, options, self.shown.bounds(), self.width);
        let (x, y) = (i32::from(mouse.column), i32::from(mouse.row));
        if !frame.contains(x, y) {
            self.close_popups(window);
            // A press outside closes the list and is not delivered further
            // when it lands on the select itself.
            return node.visible_cells.contains(x, y);
        }
        let rows = usize::try_from(frame.height - 2).unwrap_or(0);
        let Some(model) = self.models.get_mut(&window) else { return true };
        let widget = model.widget_mut(select);
        let cursor = widget.cursor.or(*selected).unwrap_or(0);
        let first = paint::popup_first(options.len(), cursor, rows);
        match mouse.kind {
            MouseKind::Wheel(_, dy) => {
                widget.cursor = Some(if dy > 0 {
                    (cursor + 1).min(options.len().saturating_sub(1))
                } else {
                    cursor.saturating_sub(1)
                });
            }
            _ => {
                if y > frame.y && y < frame.bottom() - 1 {
                    let index = first + usize::try_from(y - frame.y - 1).unwrap_or(0);
                    widget.open = false;
                    if index < options.len() && Some(index) != *selected {
                        self.dispatch(
                            window,
                            Event::SelectionChanged { target: select, index: Some(index) },
                        );
                    }
                }
            }
        }
        self.dirty = true;
        true
    }

    /// What a press (or, with `drag`, a drag) at cell (`x`, `y`) does to
    /// widget `target`.
    fn press_widget(&mut self, window: WindowId, target: NodeId, x: i32, y: i32, drag: bool) {
        let Some(node) = self.models.get(&window).and_then(|model| model.get(target)).cloned()
        else {
            return;
        };
        if !self.interactable(window, target) {
            return;
        }
        let column = x.saturating_sub(node.cells.x);
        let row = y.saturating_sub(node.cells.y);
        if node.is_text_field() {
            let multiline = node.kind != NodeKind::TextInput;
            let value =
                self.models.get(&window).map(|model| model.value(target)).unwrap_or_default();
            let columns = usize::try_from(node.cells.width.max(1)).unwrap_or(1);
            let Some(model) = self.models.get_mut(&window) else { return };
            let widget = model.widget_mut(target);
            let shown = node.masked.then(|| rustnative_core::TreeNode::marks(&value));
            let shown = shown.as_deref().unwrap_or(&value);
            let lines = edit::visual_lines(shown, columns, self.width, multiline);
            let (line, column) = if multiline {
                (
                    widget.edit.scroll + usize::try_from(row.max(0)).unwrap_or(0),
                    usize::try_from(column.max(0)).unwrap_or(0),
                )
            } else {
                (0, widget.edit.scroll + usize::try_from(column.max(0)).unwrap_or(0))
            };
            let mut offset = edit::offset_at(shown, &lines, column, line, self.width);
            if node.masked {
                offset = edit::unmasked_offset(&value, offset);
            }
            widget.edit.caret = offset;
            if !drag {
                widget.edit.anchor = offset;
            }
            widget.edit.clamp(&value);
            self.dirty = true;
            return;
        }
        match &node.control {
            Some(Control::Slider { value, min, max }) => {
                let next = paint::slider_value_at(&node, *min, *max, column);
                if next != *value {
                    self.dispatch(window, Event::ValueChanged { target, value: next });
                }
            }
            Some(Control::ListBox { items, selected }) if !drag => {
                let first = self.models.get(&window).map_or(0, |model| model.list_first(target));
                let index = first + usize::try_from(row.max(0)).unwrap_or(0);
                if index < items.len() {
                    if let Some(model) = self.models.get_mut(&window) {
                        model.move_list_cursor(target, index);
                    }
                    if Some(index) != *selected {
                        self.dispatch(
                            window,
                            Event::SelectionChanged { target, index: Some(index) },
                        );
                    }
                }
            }
            Some(Control::DatePicker { .. }) if !drag => {
                let segment = match column {
                    ..=4 => 0,
                    5..=7 => 1,
                    _ => 2,
                };
                if let Some(model) = self.models.get_mut(&window) {
                    model.widget_mut(target).segment = segment;
                }
                self.dirty = true;
            }
            _ => {}
        }
        if node.kind == NodeKind::TabBar
            && !drag
            && let Some(tabs) = &node.tabs
        {
            let spans = paint::tab_spans(tabs.labels(), self.width);
            if let Some(index) =
                spans.iter().position(|(start, end)| column >= *start && column < *end)
                && index != tabs.selected()
            {
                self.dispatch(window, Event::TabSelected { target, index });
            }
        }
    }

    /// What a click (press and release over it) does to `target`.
    fn release_widget(&mut self, window: WindowId, target: NodeId) {
        let Some(node) = self.models.get(&window).and_then(|model| {
            model
                .ancestry(target)
                .into_iter()
                .filter_map(|id| model.get(id))
                .find(|node| {
                    (node.kind == NodeKind::Button || node.control.is_some())
                        && model.is_interactable(node.id)
                })
                .cloned()
        }) else {
            return;
        };
        let target = node.id;
        match (&node.kind, &node.control) {
            (NodeKind::Button, _) | (_, Some(Control::Link { .. })) => {
                self.dispatch(window, Event::Click { target });
            }
            (_, Some(Control::Checkbox { checked, .. })) => {
                self.dispatch(window, Event::Toggled { target, on: !checked });
            }
            (_, Some(Control::Toggle { on, .. })) => {
                self.dispatch(window, Event::Toggled { target, on: !on });
            }
            (_, Some(Control::Radio { .. })) => {
                self.dispatch(window, Event::Toggled { target, on: true });
            }
            (_, Some(Control::Select { selected, .. })) => {
                self.open_select(window, target, *selected);
            }
            (_, Some(Control::Spinner { value, min, max })) => {
                // `<` and the value's left half step down; the rest up.
                let drawn = i32::try_from(paint::spinner_digits(*min, *max)).unwrap_or(1) + 4;
                let half = node.cells.x + drawn / 2;
                let pressed_left = self.last_press_column(window).is_some_and(|x| x < half);
                let next = paint::moved(*min, *max, *value, if pressed_left { -1 } else { 1 });
                if next != *value {
                    self.dispatch(window, Event::ValueChanged { target, value: next });
                }
            }
            _ => {}
        }
    }

    fn last_press_column(&self, _window: WindowId) -> Option<i32> {
        self.last_press_column
    }
}

fn apply_frame(
    overrides: &mut HashMap<(NodeId, AnimatedProperty), AnimatedValue>,
    frame: &rustnative_core::Frame,
) {
    match frame.value {
        Some(value) => {
            overrides.insert((frame.node, frame.property), value);
        }
        None => {
            overrides.remove(&(frame.node, frame.property));
        }
    }
}

/// The value a property has in the rendered tree — what an animation
/// starts from when it names no start.
fn current_value(
    model: &TuiModel,
    app: &Application,
    node: NodeId,
    property: AnimatedProperty,
) -> Option<AnimatedValue> {
    let node = model.get(node)?;
    let theme = app.theme();
    let resolved =
        theme.resolve(node.kind, rustnative_core::ControlState::Normal, &node.style_override);
    match property {
        AnimatedProperty::Opacity => Some(AnimatedValue::Scalar(Scalar::new(node.opacity))),
        AnimatedProperty::Background => {
            resolved.properties().background_override().map(AnimatedValue::Color)
        }
        AnimatedProperty::Foreground => {
            resolved.properties().foreground_override().map(AnimatedValue::Color)
        }
        _ => None,
    }
}

/// Each transitioned property a cell can show (opacity and colours), with
/// its rendered value and transition.
fn transitioned_values<'a>(
    nodes: impl Iterator<Item = &'a RealizedNode>,
    theme: &Theme,
) -> HashMap<(NodeId, AnimatedProperty), (AnimatedValue, rustnative_core::Transition)> {
    let mut out = HashMap::new();
    for node in nodes {
        for transition in &node.transitions {
            let resolved = theme.resolve(
                node.kind,
                rustnative_core::ControlState::Normal,
                &node.style_override,
            );
            let value = match transition.property {
                AnimatedProperty::Opacity => Some(AnimatedValue::Scalar(Scalar::new(node.opacity))),
                AnimatedProperty::Background => {
                    resolved.properties().background_override().map(AnimatedValue::Color)
                }
                AnimatedProperty::Foreground => {
                    resolved.properties().foreground_override().map(AnimatedValue::Color)
                }
                // Position and size cannot move by less than a cell, so
                // they change in one step.
                _ => None,
            };
            if let Some(value) = value {
                out.insert((node.id, transition.property), (value, transition.transition));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use rustnative_core::persistence::SAVE_DELAY;
    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, Application, Callback, Component, ComponentContext,
        Control, Event, Lifecycle, Locale, ManualExecutor, Node, NodeId, PanicPolicy, Rect,
        ServiceError, Services, Size, StateChange, StateStore, Window, WindowId,
    };

    use super::{Session, SessionError, TuiConfig, locale_from};
    use crate::emulator::Answers;
    use crate::encode::seq;
    use crate::fault::{self, Step};
    use crate::harness::SyntheticTerminal;
    use crate::probe::ClipboardSupport;
    use crate::services::Channel;
    use crate::term::{Pushes, Readiness, Signal, Terminal, Waker};

    /// What a [`Store`] does with a write.
    #[derive(Clone, Copy)]
    enum Write {
        Take,
        Refuse,
        Panic,
    }

    struct Store {
        write: Mutex<Write>,
        asked: AtomicUsize,
        saved: AtomicUsize,
    }

    impl Store {
        fn new(write: Write) -> Arc<Self> {
            Arc::new(Self {
                write: Mutex::new(write),
                asked: AtomicUsize::new(0),
                saved: AtomicUsize::new(0),
            })
        }
        fn asked(&self) -> usize {
            self.asked.load(Ordering::Relaxed)
        }
        fn saves(&self) -> usize {
            self.saved.load(Ordering::Relaxed)
        }
        fn write(&self) -> Result<(), ServiceError> {
            let write = *self.write.lock().unwrap();
            self.asked.fetch_add(1, Ordering::Relaxed);
            match write {
                Write::Take => {
                    self.saved.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                }
                Write::Refuse => Err(ServiceError::new("the disk is full")),
                Write::Panic => panic!("the store panicked"),
            }
        }
    }

    impl StateStore for Store {
        fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            Ok(None)
        }
        fn save(&self, _key: &str, _value: &[u8]) -> Result<(), ServiceError> {
            self.write()
        }
        fn remove(&self, _key: &str) -> Result<(), ServiceError> {
            Ok(())
        }
        fn update(
            &self,
            _key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            match change(None) {
                StateChange::Save(_) => self.write(),
                _ => Ok(()),
            }
        }
    }

    /// A disk that answers no write until the test lets go of its end of the
    /// gate, and what was written.
    struct SlowDisk {
        gate: Mutex<mpsc::Receiver<()>>,
        saved: Mutex<Vec<String>>,
    }

    impl StateStore for SlowDisk {
        fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            Ok(None)
        }
        fn save(&self, _key: &str, value: &[u8]) -> Result<(), ServiceError> {
            // An end, so that a loop that waits fails the test, and does not
            // hang it.
            let opened = self.gate.lock().unwrap().recv_timeout(Duration::from_secs(5));
            assert!(opened.is_err(), "nothing is sent, the end is dropped");
            self.saved.lock().unwrap().push(String::from_utf8_lossy(value).into_owned());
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
            match change(None) {
                StateChange::Save(value) => self.save(key, &value),
                _ => Ok(()),
            }
        }
    }

    /// Saves and shows the text typed as soon as it renders (beside a
    /// progress bar that never rests, if it is `busy`), and counts how often
    /// it was resumed.
    #[derive(Default)]
    struct Saving {
        busy: bool,
        typed: String,
        resumed: Rc<Cell<usize>>,
    }

    impl Component for Saving {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self::default()
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::label("unused", "")
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            context.persisted("value", String::new()).set(&format!("<{}>", self.typed));
            let typed = Node::label("typed", format!("typed <{}>", self.typed));
            let bar = Node::control("busy", Control::Progress { percent: None });
            Node::column("root", [typed].into_iter().chain(self.busy.then_some(bar)))
        }
        fn update(&mut self, event: Event) {
            match event {
                Event::TextInput { text, .. } => self.typed = text,
                Event::Lifecycle(Lifecycle::Resuming) => self.resumed.set(self.resumed.get() + 1),
                _ => {}
            }
        }
    }

    /// Panics once it is told the size it was laid out at, and says whether
    /// that was taken for a contained panic.
    struct Measured {
        contained: Rc<Cell<Option<bool>>>,
    }

    impl Component for Measured {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { contained: Rc::default() }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::label("box", "box")
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            if context.container_classes("box").is_some() {
                self.contained.set(Some(rustnative_core::panic::is_contained()));
                panic!("the primary window panicked");
            }
            self.view()
        }
        fn update(&mut self, _event: Event) {}
    }

    /// A text target that knows only once it is laid out where its caret is,
    /// or, if it `quits`, that it is done.
    struct LaidOut {
        quits: bool,
    }

    impl Component for LaidOut {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { quits: false }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::label("editor", "editor").with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true),
            )
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            if context.container_classes("editor").is_some() {
                if self.quits {
                    context.windows().quit();
                } else {
                    context.input().set_caret_area("editor", Rect::new(24, 0, 1, 16));
                }
            }
            self.view()
        }
        fn update(&mut self, _event: Event) {}
    }

    /// Has the terminal given back, once, where `at` says, as the panic hook
    /// does for a panic the application catches itself.
    struct GivesBack {
        terminal: SyntheticTerminal,
        at: Option<Moment>,
        typed: usize,
    }

    /// Where an application's own code runs in the loop's turn.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Moment {
        /// In answer to the first size, as the run begins.
        Start,
        /// In answer to an event, before a frame.
        Update,
        /// In the render a frame begins with.
        Render,
        /// In that of a later frame, which draws only what changed.
        Later,
        /// In the render that a frame's own layout asks for, after it.
        LaidOut,
        /// There too, and the render then panics: that frame is not drawn.
        Failing,
    }

    impl GivesBack {
        fn at(terminal: &SyntheticTerminal, at: Option<Moment>) -> Self {
            Self { terminal: terminal.clone(), at, typed: 0 }
        }

        fn reached(&mut self, moment: Moment) {
            if self.at == Some(moment) {
                self.at = None;
                self.terminal.restore();
            }
        }
    }

    impl Component for GivesBack {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self::at(&SyntheticTerminal::new(1, 1, Answers::silent()), None)
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            let typed = Node::label("typed", format!("typed {}", self.typed));
            Node::column("root", [Node::label("kept", "it goes on"), typed])
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            self.reached(Moment::Render);
            if self.typed > 0 {
                self.reached(Moment::Later);
            }
            if context.container_classes("kept").is_some() {
                self.reached(Moment::LaidOut);
                if self.at == Some(Moment::Failing) {
                    self.reached(Moment::Failing);
                    panic!("the render failed");
                }
            }
            self.view()
        }
        fn update(&mut self, event: Event) {
            match event {
                Event::WindowResized { .. } => self.reached(Moment::Start),
                Event::TextInput { .. } => {
                    self.typed += 1;
                    self.reached(Moment::Update);
                }
                _ => {}
            }
        }
    }

    /// The synthetic terminal, panicking at a write of `fuse`, once or (when
    /// `lasting`) each time: a panic at the far end of a frame, past layout
    /// and painting, where the application runs none of its code.
    struct Breaking {
        inner: SyntheticTerminal,
        fuse: Rc<RefCell<Option<&'static str>>>,
        lasting: bool,
        panics: Rc<Cell<usize>>,
        /// Whether it cannot be taken again.
        refuses: bool,
        /// Whether a panic was reported on it, as the hook notes.
        reported: Rc<Cell<bool>>,
        /// Whether each frame has one reported that something in it catches.
        catches: bool,
    }

    impl Breaking {
        fn new(inner: &SyntheticTerminal, fuse: &'static str) -> Self {
            let fuse = Rc::new(RefCell::new(Some(fuse)));
            Self {
                inner: inner.clone(),
                fuse,
                lasting: false,
                panics: Rc::default(),
                refuses: false,
                reported: Rc::default(),
                catches: false,
            }
        }
    }

    impl crate::term::sealed::Sealed for Breaking {}

    impl Terminal for Breaking {
        fn size(&self) -> (u16, u16) {
            // Asked as a frame begins.
            self.reported.set(self.reported.get() || self.catches);
            self.inner.size()
        }
        fn was_reported_on(&mut self) -> bool {
            self.reported.take()
        }
        fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
            let blown = self
                .fuse
                .borrow()
                .is_some_and(|fuse| String::from_utf8_lossy(bytes).contains(fuse));
            if blown {
                if !self.lasting {
                    self.fuse.take();
                }
                self.panics.set(self.panics.get() + 1);
                self.reported.set(true);
                panic!("the frame panicked");
            }
            self.inner.write(bytes)
        }
        fn wait(&mut self, timeout: Option<Duration>) -> io::Result<Readiness> {
            self.inner.wait(timeout)
        }
        fn waker(&self) -> Waker {
            self.inner.waker()
        }
        fn pushes(&self) -> &Pushes {
            self.inner.pushes()
        }
        fn restore(&mut self) {
            self.inner.restore();
        }
        fn is_held(&self) -> bool {
            self.inner.is_held()
        }
        fn retake(&mut self) -> io::Result<()> {
            // Armed first, as the process's own is.
            self.inner.retake()?;
            if self.refuses { Err(io::Error::other("the terminal is gone")) } else { Ok(()) }
        }
    }

    fn session<T: Terminal, S: StateStore + 'static>(
        terminal: T,
        component: impl Component,
        store: &Arc<S>,
        probe: bool,
    ) -> Session<T> {
        let executor = ManualExecutor::new();
        let services = Services::default()
            .with_clock(Arc::new(executor.clone()))
            .with_state_store(Arc::<S>::clone(store));
        let app = Application::with_services(
            component,
            Window::new("saving", Size::new(40, 10)),
            services,
        );
        let environment = crate::color::DetectInput { vars: Vec::new(), windows_vt: false };
        let config = TuiConfig { suspend_key: false, probe, ..TuiConfig::default() };
        Session::with_environment(
            terminal,
            app,
            Arc::new(executor),
            config,
            Channel::new(),
            &environment,
        )
    }

    /// Handles what arrived, and draws what it changed.
    fn turn<T: Terminal>(session: &mut Session<T>) {
        session.step(Some(Duration::ZERO));
        session.frame_if_dirty();
    }

    // U45 review of the rebase, L1: what a frame's own render asked for
    // waited for the next event.
    #[test]
    fn a_caret_named_once_laid_out_is_where_the_cursor_goes_at_once() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let mut session = session(terminal.clone(), LaidOut::new(()), &store, false);
        session.start();
        session.realize(WindowId::PRIMARY).expect("a tree that can be realized");
        session.move_focus(WindowId::PRIMARY, Some(NodeId::from_key("editor")), false);
        turn(&mut session);
        assert_eq!(terminal.with_emulator(|emulator| emulator.cursor()), (3, 0));
        let frames = session.stats().frames;
        for _ in 0..3 {
            turn(&mut session);
        }
        assert_eq!(session.stats().frames, frames, "the loop rests");
        assert_eq!(session.next_timeout(), None);
    }

    // L6-F1, P1: wherever the application's code gives the terminal back, the
    // session takes it again before it writes to it or waits on it.
    #[test]
    fn a_terminal_that_was_given_back_is_neither_written_to_nor_waited_on() {
        for moment in [
            Moment::Start,
            Moment::Update,
            Moment::Render,
            Moment::Later,
            Moment::LaidOut,
            Moment::Failing,
        ] {
            let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
            let store = Store::new(Write::Take);
            let root = GivesBack::at(&terminal, Some(moment));
            let mut session = session(terminal.clone(), root, &store, false);
            session.application_mut().set_panic_policy(PanicPolicy::ReportAndContinue);
            session.start();
            for _ in 0..2 {
                turn(&mut session);
                terminal.send(b"x");
            }
            turn(&mut session);
            assert_eq!(terminal.uses_while_given_back(), 0, "{moment:?}");
            terminal.with_emulator(|emulator| {
                assert!(emulator.on_alternate_screen(), "{moment:?}");
                assert!(emulator.screen().text().contains("it goes on"), "{moment:?}");
                assert_eq!(emulator.main_screen().text().trim(), "", "{moment:?}");
            });
            session.finish().expect("the final save");
            assert!(terminal.is_given_back(), "{moment:?}: given back at the end");
        }
    }

    // The review of the repair above: one read can hold several events, and
    // the answer after the key that gave the terminal back pushed the kitty
    // flags onto the shell's stack.
    #[test]
    fn an_event_after_the_one_that_gave_the_terminal_back_finds_it_taken() {
        let terminal = kitty();
        let store = Store::new(Write::Take);
        let root = GivesBack::at(&terminal, Some(Moment::Update));
        let mut session = session(terminal.clone(), root, &store, false);
        session.start();
        turn(&mut session);
        terminal.send(b"x\x1b[?0u");
        turn(&mut session);
        assert_eq!(terminal.uses_while_given_back(), 0);
        assert!(!terminal.is_given_back());
        assert_ne!(flags(&terminal), 2, "pushed");
        session.finish().expect("the final save");
        assert_eq!(flags(&terminal), 2, "popped: the entry before is on top");
    }

    // What is pushed is recorded, and what is recorded is popped: on a
    // terminal that could not be taken again, the shell's own entry was.
    #[test]
    fn a_terminal_that_cannot_be_taken_again_keeps_the_entry_before() {
        let terminal = kitty();
        let store = Store::new(Write::Take);
        let root = GivesBack::at(&terminal, Some(Moment::Update));
        let refusing = Breaking { refuses: true, ..Breaking::new(&terminal, "never written") };
        let mut session = session(refusing, root, &store, false);
        session.start();
        turn(&mut session);
        terminal.send(b"x\x1b[?0u");
        turn(&mut session);
        assert!(matches!(session.take_failure(), Some(SessionError::Io(_))));
        session.finish().expect("the final save");
        assert_eq!(terminal.uses_while_given_back(), 0);
        assert_eq!(flags(&terminal), 2, "nothing was pushed, so nothing is popped");
        let main = terminal.with_emulator(|emulator| emulator.main_screen().text());
        assert_eq!(main.trim(), "", "nor drawn beside the shell");
    }

    // What a service had queued is written after the event.
    #[test]
    fn a_copy_queued_as_the_terminal_was_given_back_goes_to_it_taken() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let root = GivesBack::at(&terminal, Some(Moment::Update));
        let mut session = session(terminal.clone(), root, &store, false);
        session.start();
        turn(&mut session);
        let mut profile = session.profile().clone();
        profile.clipboard = ClipboardSupport::Write;
        session.channel().set_profile(profile);
        assert!(session.channel().copy("copied"));
        terminal.send(b"x");
        turn(&mut session);
        assert_eq!(terminal.uses_while_given_back(), 0);
        assert_eq!(
            terminal.with_emulator(|emulator| emulator.clipboard().map(str::to_owned)).as_deref(),
            Some("copied")
        );
    }

    // The same review: given back as the run began, whoever had the terminal
    // read its answers, and the whole run went on as on one that has none.
    #[test]
    fn a_terminal_given_back_before_it_answered_is_asked_again() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let root = GivesBack::at(&terminal, Some(Moment::Start));
        let mut session = session(terminal.clone(), root, &store, true);
        session.start();
        assert!(terminal.is_given_back() && session.is_probing());
        drop(terminal.take_input());
        turn(&mut session);
        turn(&mut session);
        assert_eq!(terminal.uses_while_given_back(), 0);
        assert!(!session.is_probing(), "answered");
        assert_eq!(session.profile().dark_background(), Some(true));
    }

    // Finding 19 of the terminal's review: on a slow link what the terminal
    // answered after the deadline was noted, and nobody was told.
    #[test]
    fn an_answer_after_the_deadline_counts_as_one_before_it() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::silent());
        let store = Store::new(Write::Take);
        let mut session = session(terminal.clone(), Saving::default(), &store, true);
        session.start();
        session.finish_probe();
        turn(&mut session);
        let scheme = |session: &Session<_>| {
            let tree = session.application().components_for(WindowId::PRIMARY).expect("open");
            tree.environment(&rustnative_core::keys::COLOR_SCHEME)
        };
        let light = rustnative_core::ColorScheme::Light;
        assert!(!session.capabilities().supports(rustnative_core::Capability::Clipboard));
        assert!(!session.channel().copy("before"), "it is not known to take a copy");
        terminal.send(b"\x1b]11;rgb:0000/0000/0000\x07");
        turn(&mut session);
        assert_ne!(scheme(&session), light);
        terminal.send(b"\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[?62;22;52c");
        turn(&mut session);
        assert_eq!(scheme(&session), light);
        assert!(session.capabilities().supports(rustnative_core::Capability::Clipboard));
        assert!(session.channel().copy("after"), "nor was the service told");
        // What it says is drawn from the start once, and not for the same again.
        let cleared = || String::from_utf8_lossy(&terminal.take_written()).contains(seq::CLEAR);
        assert!(cleared());
        terminal.send(b"\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[?62;22;52c");
        turn(&mut session);
        assert!(!cleared());
    }

    // `LANG=C.UTF-8`, a container's, was the locale `C`.
    #[test]
    fn a_name_that_asks_for_no_language_is_no_locale() {
        let locale = |vars: &[(&str, &str)]| {
            let vars = vars.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect();
            locale_from(&crate::color::DetectInput { vars, windows_vt: false })
        };
        assert_eq!(locale(&[("LANG", "C.UTF-8")]), None);
        assert_eq!(locale(&[("LC_ALL", ""), ("LANG", "ar_EG.UTF-8")]), Some(Locale::new("ar-EG")));
        assert_eq!(locale(&[("LANG", "sr_RS@latin")]), Some(Locale::new("sr-Latn-RS")));
        // Finding 22 of the terminal's review: a variable that asks for no
        // language was passed over for one that counts for less.
        for none in ["C", "POSIX", "C.UTF-8"] {
            assert_eq!(locale(&[("LC_ALL", none), ("LANG", "de_DE.UTF-8")]), None, "{none}");
            let messages = [("LC_MESSAGES", none), ("LANG", "de_DE.UTF-8")];
            assert_eq!(locale(&messages), None, "{none}");
        }
    }

    // U45 review of the rebase, L3.
    #[test]
    fn a_quit_asked_for_during_a_frame_ends_the_run_with_it() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let mut session = session(terminal, LaidOut { quits: true }, &store, false);
        session.start();
        turn(&mut session);
        assert!(session.is_finished());
        assert!(session.take_failure().is_none());
    }

    // U22 review item 5: the final flush's failure reaches the caller, and
    // the terminal is given back all the same.
    #[test]
    fn a_failed_final_flush_is_returned_and_the_terminal_restored() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Refuse);
        let mut session = session(terminal.clone(), Saving::default(), &store, false);
        session.start();
        drop(terminal.take_written());
        let error = session.finish().expect_err("the store refused the final save");
        assert!(error.to_string().contains("the disk is full"), "{error}");
        let written = String::from_utf8_lossy(&terminal.take_written()).into_owned();
        assert!(written.contains(seq::RESTORE), "the terminal is given back: {written:?}");
        session.finish().expect("a finished session has nothing left to flush");
    }

    // U51 A33: nothing was saved while a person worked, so a process that was
    // killed lost all of it; and a save must not keep a key waiting.
    #[test]
    fn state_is_saved_while_a_person_works_and_no_key_waits_for_the_disk() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let (open, gate) = mpsc::channel();
        let store = Arc::new(SlowDisk { gate: Mutex::new(gate), saved: Mutex::default() });
        let saved = || store.saved.lock().unwrap().clone();
        let mut session = session(terminal.clone(), Saving::default(), &store, false);
        let clock = ManualExecutor::new();
        session.clock = Arc::new(clock.clone());
        session.start();
        turn(&mut session);
        assert_eq!(session.next_timeout(), Some(SAVE_DELAY), "the loop wakes to save");
        clock.advance(SAVE_DELAY);
        turn(&mut session);
        assert!(saved().is_empty(), "the loop waited for the disk");

        // Changed again while the first value is on its way.
        terminal.send(b"a");
        turn(&mut session);
        let shown = terminal.with_emulator(|emulator| emulator.screen().text());
        assert!(shown.contains("typed <a>"), "{shown}");
        clock.advance(SAVE_DELAY);
        turn(&mut session);
        assert!(saved().is_empty(), "the loop waited for the disk");
        assert_eq!(session.next_timeout(), Some(SAVE_DELAY), "and asks again");

        drop(open);
        session.finish().expect("saved");
        assert_eq!(saved(), ["\"<>\"", "\"<a>\""], "both are written, the newest last");
    }

    // U51k review: a save the store refused waited for a person's next key.
    #[test]
    fn a_refused_save_is_made_again_with_growing_pauses_and_no_event() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Refuse);
        let mut session = session(terminal, Saving::default(), &store, false);
        let clock = ManualExecutor::new();
        session.clock = Arc::new(clock.clone());
        session.start();
        turn(&mut session);
        let mut asked = Vec::new();
        let started = Instant::now();
        while asked.len() < 5 {
            assert!(started.elapsed() < Duration::from_secs(20), "{asked:?}");
            let wait = session.next_timeout().expect("the loop wakes to save");
            clock.advance(wait);
            let before = store.asked();
            turn(&mut session);
            // A save that is due starts a thread, which asks in its own time;
            // a look at what became of one asks nothing.
            let turned = Instant::now();
            while store.asked() == before && turned.elapsed() < Duration::from_millis(200) {
                std::thread::yield_now();
            }
            if store.asked() > before {
                asked.push(clock.now());
            }
        }
        let pauses =
            asked.windows(2).map(|pair| pair[1].saturating_sub(pair[0])).collect::<Vec<_>>();
        assert!(pauses.windows(2).all(|pair| pair[1] > pair[0]), "{pauses:?}");

        *store.write.lock().unwrap() = Write::Take;
        while session.next_timeout().is_some() {
            assert!(started.elapsed() < Duration::from_secs(20), "it is never done");
            clock.advance(SAVE_DELAY);
            turn(&mut session);
        }
        assert_eq!(store.saves(), 1, "nothing is left to save");
    }

    // U51 A33: the end of a session is its last save, also of what a store
    // refused.
    #[test]
    fn a_session_that_ended_saves_nothing_more() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Refuse);
        let mut session = session(terminal, Saving::default(), &store, false);
        session.start();
        turn(&mut session);
        assert_eq!(session.next_timeout(), Some(SAVE_DELAY));
        drop(session.finish().expect_err("the store refused the final save"));
        assert!(session.application().has_unsaved_state());
        assert_eq!(session.next_timeout(), None, "no save is due");
        session.after_input();
        assert_eq!(session.next_timeout(), None, "and none becomes due");
    }

    // An answer whose end was lost on the way took every key with it.
    #[test]
    fn ctrl_c_ends_the_run_while_an_answer_is_open() {
        for answer in ["\x1b]11;rgb:0000/", "\x1b]52;c;aGVs", "\x1bP1$r", "\x1bO"] {
            let terminal = SyntheticTerminal::new(40, 10, Answers::silent());
            let store = Store::new(Write::Take);
            let mut session = session(terminal.clone(), Saving::default(), &store, false);
            session.start();
            terminal.send(answer.as_bytes());
            turn(&mut session);
            assert!(!session.is_finished(), "{answer:?}");
            terminal.send(b"\x03");
            turn(&mut session);
            assert!(session.is_finished(), "{answer:?}");
        }
    }

    // L6-F3: a panic in a frame left `run`, so nothing was saved.
    #[test]
    fn a_frame_that_panics_ends_the_run_with_state_saved() {
        let inner = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let terminal = Breaking::new(&inner, "Q");
        let mut session = session(terminal, Saving::default(), &store, false);
        session.start();
        turn(&mut session);
        assert!(!session.is_finished());
        inner.send(b"Q");
        turn(&mut session);
        assert!(session.is_finished(), "the default policy ends the application");
        session.finish().expect("the state was saved");
        assert!(store.saves() > 0, "the state was saved");
        assert!(inner.is_given_back());
        assert!(
            matches!(
                session.take_failure(),
                Some(SessionError::ComponentPanicked(message)) if message == "the frame panicked"
            ),
            "the panic is why it ended"
        );
    }

    /// Keeps a draft only once it is told that the run ends, and hears
    /// itself told; `P` panics its render, `D` gives two nodes one key.
    struct Drafting {
        heard: Rc<RefCell<Vec<Lifecycle>>>,
        typed: String,
        /// Whether hearing of the end panics too.
        panics: bool,
    }

    impl Component for Drafting {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { heard: Rc::default(), typed: String::new(), panics: false }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            assert!(self.typed != "P", "the render panicked");
            let other = if self.typed == "D" { "typed" } else { "other" };
            let labels = ["typed", other].map(|key| Node::label(key, format!("<{}>", self.typed)));
            Node::column("root", labels)
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let ended = self.heard.borrow().last() == Some(&Lifecycle::Terminating);
            let draft = context.persisted("draft", String::new());
            if ended {
                draft.set(&"kept".to_owned());
            }
            self.view()
        }
        fn update(&mut self, event: Event) {
            match event {
                Event::TextInput { text, .. } => self.typed = text,
                Event::Lifecycle(lifecycle) => {
                    self.heard.borrow_mut().push(lifecycle);
                    assert!(!self.panics, "the end panicked");
                    self.typed.clear();
                }
                _ => {}
            }
        }
    }

    // Finding 4 of the hosts' second pass: a run that failed ended without a
    // word, so what a component saves only on `Terminating` was lost, though
    // Windows and GTK tell it there too.
    #[test]
    fn a_run_that_ends_by_a_failure_tells_the_application_once_and_saves() {
        for (key, failure) in [("P", "the render panicked"), ("D", "DuplicateNodeId")] {
            for panics in [false, true] {
                let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
                let store = Store::new(Write::Take);
                let component = Drafting { panics, ..Drafting::new(()) };
                let heard = Rc::clone(&component.heard);
                let mut session = session(terminal.clone(), component, &store, false);
                session.start();
                turn(&mut session);
                terminal.send(key.as_bytes());
                turn(&mut session);
                assert!(session.is_finished(), "{key}");
                session.finish().expect("the state was saved");
                assert_eq!(*heard.borrow(), [Lifecycle::Terminating], "{key}: told once");
                assert_eq!(store.saves() > 0, !panics, "{key}: what it kept then is saved");
                assert!(terminal.is_given_back(), "{key}");
                let error = match session.take_failure() {
                    Some(SessionError::ComponentPanicked(message)) => message,
                    Some(SessionError::Tree(error)) => format!("{error:?}"),
                    other => panic!("{key}: {other:?}"),
                };
                assert!(error.contains(failure), "{key}: the first failure is why: {error}");
                session.finish().expect("nothing is left");
                assert_eq!(heard.borrow().len(), 1, "{key}: and not again");
            }
        }
    }

    /// The synthetic terminal, gone once `gone` is set: what is done with it
    /// fails with the system's `error`.
    struct Going {
        inner: SyntheticTerminal,
        gone: Rc<Cell<bool>>,
        error: i32,
    }

    impl Going {
        fn answer(&self) -> io::Result<()> {
            if self.gone.get() { Err(io::Error::from_raw_os_error(self.error)) } else { Ok(()) }
        }
    }

    impl crate::term::sealed::Sealed for Going {}

    impl Terminal for Going {
        fn size(&self) -> (u16, u16) {
            self.inner.size()
        }
        fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.answer()?;
            self.inner.write(bytes)
        }
        fn wait(&mut self, timeout: Option<Duration>) -> io::Result<Readiness> {
            self.answer()?;
            self.inner.wait(timeout)
        }
        fn waker(&self) -> Waker {
            self.inner.waker()
        }
        fn pushes(&self) -> &Pushes {
            self.inner.pushes()
        }
        fn restore(&mut self) {
            self.inner.restore();
        }
        fn is_held(&self) -> bool {
            self.inner.is_held()
        }
        fn retake(&mut self) -> io::Result<()> {
            self.answer()?;
            self.inner.retake()
        }
    }

    // Finding 8 of the hosts' second pass: a window closed while a frame was
    // on its way was a failure, and one closed a moment later a normal end.
    #[test]
    fn a_terminal_that_goes_away_ends_the_run_in_order_wherever_it_is_noticed() {
        // Not one that means it is gone: the disk is full.
        const FULL: i32 = 28;
        type Notice = fn(&mut Session<Going>);
        let notices: [(&str, Notice); 3] = [
            ("a frame", |session| {
                session.redraw();
                session.frame_if_dirty();
            }),
            ("a wait", |session| session.step(Some(Duration::ZERO))),
            ("a continuation", |session| session.signal(Signal::Continue)),
        ];
        for error in crate::term::GONE.into_iter().chain([FULL]) {
            for (at, notice) in notices {
                let inner = SyntheticTerminal::new(40, 10, Answers::modern());
                let gone = Rc::new(Cell::new(false));
                let terminal = Going { inner, gone: Rc::clone(&gone), error };
                let store = Store::new(Write::Take);
                let component = Drafting::new(());
                let heard = Rc::clone(&component.heard);
                let mut session = session(terminal, component, &store, false);
                session.start();
                turn(&mut session);
                gone.set(true);
                notice(&mut session);
                assert!(session.is_finished(), "{at}: {error}");
                session.finish().expect("the state was saved");
                assert_eq!(*heard.borrow(), [Lifecycle::Terminating], "{at}: {error}: told once");
                assert!(store.saves() > 0, "{at}: {error}");
                let failure = session.take_failure();
                assert_eq!(failure.is_some(), error == FULL, "{at}: {error}: {failure:?}");
            }
        }
    }

    // L6-F3: one the policy survives costs that frame, and the next is
    // drawn whole.
    #[test]
    fn a_contained_panic_in_a_frame_is_drawn_over_by_the_next() {
        let inner = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let terminal = Breaking::new(&inner, "Q");
        let mut session = session(terminal, Saving::default(), &store, false);
        session.application_mut().set_panic_policy(PanicPolicy::ReportAndContinue);
        session.start();
        turn(&mut session);
        inner.send(b"Q");
        turn(&mut session);
        assert!(!session.is_finished());
        assert!(!session.is_dirty(), "the frame that failed is not tried again and again");
        inner.with_emulator(|emulator| emulator.feed(b"\x1b[H\x1b[2Jthe panic's report"));
        inner.send(b"R");
        turn(&mut session);
        let shown = inner.with_emulator(|emulator| emulator.screen().text());
        assert!(shown.contains("typed <R>") && !shown.contains("report"), "{shown}");
    }

    // L6-F3: the tests above panic in a render and in the terminal's write;
    // a panic in the steps between the two ends the run by default as well.
    #[test]
    fn a_panic_in_layout_measuring_or_painting_ends_the_run_with_state_saved() {
        for step in [Step::Layout, Step::Measure, Step::Paint] {
            let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
            let store = Store::new(Write::Take);
            let mut session = session(terminal.clone(), Saving::default(), &store, false);
            session.start();
            turn(&mut session);
            assert!(!session.is_finished(), "{step:?}");
            fault::arm(step, "typed <Q>");
            terminal.send(b"Q");
            turn(&mut session);
            assert!(!fault::is_armed(), "{step:?} is not reached");
            assert!(session.is_finished(), "{step:?}: the default policy ends the application");
            session.finish().expect("the state was saved");
            assert!(store.saves() > 0, "{step:?}");
            assert!(terminal.is_given_back(), "{step:?}");
            let failure = session.take_failure();
            assert!(
                matches!(&failure, Some(SessionError::ComponentPanicked(message))
                    if *message == format!("{step:?} panicked")),
                "{failure:?}"
            );
        }
    }

    // U45 review, R5: with something moving on the screen, a frame that
    // went on failing was tried again at every tick.
    #[test]
    fn a_frame_that_goes_on_panicking_waits_for_something_to_change() {
        let inner = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let terminal = Breaking { lasting: true, ..Breaking::new(&inner, "Q") };
        let panics = Rc::clone(&terminal.panics);
        let component = Saving { busy: true, ..Saving::default() };
        let mut session = session(terminal, component, &store, false);
        let clock = ManualExecutor::new();
        session.clock = Arc::new(clock.clone());
        session.application_mut().set_panic_policy(PanicPolicy::ReportAndContinue);
        session.start();
        turn(&mut session);
        assert!(session.wants_frame(), "the progress bar moves");
        inner.send(b"Q");
        turn(&mut session);
        assert_eq!(panics.get(), 1);
        for _ in 0..50 {
            clock.advance(Duration::from_millis(100));
            turn(&mut session);
        }
        assert_eq!(panics.get(), 1, "nothing changed, so the same frame is not tried again");
        inner.send(b"R");
        turn(&mut session);
        let shown = inner.with_emulator(|emulator| emulator.screen().text());
        assert!(shown.contains("typed <R>"), "{shown}");
        assert!(session.wants_frame(), "and the progress bar moves again");
    }

    // The review of tui-reported: a frame in which a panic is caught each time
    // (a painter that calls a binding) is drawn whole once, not at every tick.
    #[test]
    fn a_frame_covers_what_was_reported_while_it_was_made() {
        let inner = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let terminal = Breaking { catches: true, ..Breaking::new(&inner, "never") };
        let reported = Rc::clone(&terminal.reported);
        let mut session = session(terminal, Saving::default(), &store, false);
        session.start();
        turn(&mut session);
        let (frames, whole) = (session.stats().frames, session.stats().full_redraws);
        for _ in 0..50 {
            turn(&mut session);
        }
        assert_eq!(session.stats().frames, frames, "nothing changed");
        inner.send(b"x");
        turn(&mut session);
        let shown = inner.with_emulator(|emulator| emulator.screen().text());
        assert!(shown.contains("typed <x>"), "{shown}");
        let stats = session.stats();
        assert_eq!((stats.frames, stats.full_redraws), (frames + 1, whole + 1));
        assert!(!reported.get(), "and nothing is left to cover");
        // One made between two frames has a frame of its own.
        reported.set(true);
        turn(&mut session);
        assert_eq!(session.stats().full_redraws, whole + 2);
    }

    // U45 review, R3: whatever window panicked in a frame, the one on top
    // was blamed: closed for it, and the frame tried again.
    #[test]
    fn a_panic_in_a_window_beneath_is_not_the_top_windows() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let contained = Rc::new(Cell::new(None));
        let component = Measured { contained: Rc::clone(&contained) };
        let mut session = session(terminal, component, &store, false);
        let app = session.application_mut();
        app.set_panic_policy(PanicPolicy::CloseWindow);
        let top = app.open_window(Saving::default(), Window::new("top", Size::new(40, 10)), None);
        session.start();
        assert_eq!(session.shown_window(), Some(top));
        turn(&mut session);
        assert_eq!(contained.get(), Some(false), "the primary window's panic ends the run");
        assert!(session.is_finished());
        assert!(session.application().window_ids().contains(&top), "the other one did nothing");
        assert!(matches!(
            session.take_failure(),
            Some(SessionError::ComponentPanicked(message))
                if message == "the primary window panicked"
        ));
    }

    /// Counts what its tasks tell it, or panics at it.
    struct Told {
        panics: bool,
        count: Rc<Cell<usize>>,
        tell: Rc<RefCell<Option<Callback<()>>>>,
    }

    impl Component for Told {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { panics: false, count: Rc::default(), tell: Rc::default() }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::label("told", format!("told {}", self.count.get()))
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            *self.tell.borrow_mut() = Some(context.callback());
            self.view()
        }
        fn update(&mut self, _event: Event) {}
        fn message(&mut self, (): ()) {
            self.count.set(self.count.get() + 1);
            assert!(!self.panics, "the result could not be used");
        }
    }

    // Finding 20 of the terminal's review: the pump ended at the window that
    // panicked, and the wake of those after it was already taken, so what
    // their tasks had sent waited for the next key.
    #[test]
    fn a_contained_panic_in_one_window_holds_up_no_other() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        // Whichever of the two is pumped first.
        for primary_panics in [true, false] {
            let made = |panics| {
                let root = Told { panics, ..Told::new(()) };
                let (told, tell) = (Rc::clone(&root.count), Rc::clone(&root.tell));
                (root, told, tell)
            };
            let (first, first_told, tell_first) = made(primary_panics);
            let (second, second_told, tell_second) = made(!primary_panics);
            let mut session = session(terminal.clone(), first, &store, false);
            let app = session.application_mut();
            app.set_panic_policy(PanicPolicy::ReportAndContinue);
            app.open_window(second, Window::new("second", Size::new(40, 10)), None);
            session.start();
            turn(&mut session);
            for tell in [&tell_first, &tell_second] {
                tell.borrow().as_ref().expect("rendered").send(());
            }
            session.step(Some(Duration::ZERO));
            assert_eq!((first_told.get(), second_told.get()), (1, 1), "{primary_panics}");
            assert!(!session.is_finished());
            session.finish().expect("the final save");
        }
    }

    // L6-F3: no application code runs in these steps, so only a fault put
    // there shows it. The window beneath is a session's like any other: it
    // takes what is typed next, and draws.
    #[test]
    fn a_panic_in_layout_measuring_or_painting_stays_in_its_window() {
        for step in [Step::Layout, Step::Measure, Step::Paint] {
            for (policy, closes) in
                [(PanicPolicy::CloseWindow, true), (PanicPolicy::ReportAndContinue, false)]
            {
                let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
                let store = Store::new(Write::Take);
                let mut session = session(terminal.clone(), Saving::default(), &store, false);
                let app = session.application_mut();
                app.set_panic_policy(policy);
                let window = Window::new("top", Size::new(40, 10)).with_state_key("top");
                let top = app.open_window(Saving::default(), window, None);
                session.start();
                turn(&mut session);
                let shown = || terminal.with_emulator(|emulator| emulator.screen().text());
                terminal.send(b"P");
                turn(&mut session);
                assert!(shown().contains("typed <P>"), "{step:?}: {}", shown());

                fault::arm(step, "typed <Q>");
                terminal.send(b"Q");
                turn(&mut session);
                assert!(!fault::is_armed(), "{step:?} is not reached");
                assert!(
                    closes || !session.is_dirty(),
                    "{step:?}: the frame that failed is not tried again"
                );
                turn(&mut session);
                assert!(!session.is_finished() && !terminal.is_given_back(), "{step:?}");
                let open = session.application().window_ids();
                assert!(open.contains(&WindowId::PRIMARY), "{step:?}");
                assert_eq!(open.contains(&top), !closes, "{step:?} {policy:?}");
                if closes {
                    assert!(shown().contains("typed <>"), "{step:?}: {}", shown());
                }
                terminal.send(b"R");
                turn(&mut session);
                assert!(shown().contains("typed <R>"), "{step:?} {policy:?}: {}", shown());
                session.finish().expect("the final save");
            }
        }
    }

    // The window that is laid out answers for it, not the one on top.
    #[test]
    fn a_panic_laying_out_a_window_beneath_is_not_the_top_windows() {
        for step in [Step::Layout, Step::Measure] {
            let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
            let store = Store::new(Write::Take);
            let mut session = session(terminal, Saving::default(), &store, false);
            let app = session.application_mut();
            app.set_panic_policy(PanicPolicy::CloseWindow);
            let window = Window::new("top", Size::new(40, 10));
            let top = app.open_window(Saving::default(), window, None);
            session.start();
            turn(&mut session);
            fault::arm(step, "typed <Q>");
            let typed = Event::TextInput { target: None, text: "Q".to_owned() };
            session.dispatch(WindowId::PRIMARY, typed);
            turn(&mut session);
            assert!(!fault::is_armed(), "{step:?} is not reached");
            assert!(session.is_finished(), "{step:?}: closing the primary window ends the run");
            assert!(session.application().window_ids().contains(&top), "{step:?}");
        }
    }

    // U45 review, R4: a boundary that will not contain a panic, inside one
    // that would, had its panic taken for contained: the terminal was not
    // given back before the report, nor the crash recorded as fatal.
    #[test]
    fn the_nearest_window_decides_whether_a_panic_is_contained() {
        let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
        let store = Store::new(Write::Take);
        let mut session = session(terminal, Saving::default(), &store, false);
        let app = session.application_mut();
        app.set_panic_policy(PanicPolicy::CloseWindow);
        let top = app.open_window(Saving::default(), Window::new("top", Size::new(40, 10)), None);
        let contained = |_: &mut Session<_>| rustnative_core::panic::is_contained();
        assert_eq!(session.contained_in(top, contained), Some(true));
        assert_eq!(
            session.contained_in(top, |session| session.contained_in(WindowId::PRIMARY, contained)),
            Some(Some(false))
        );
    }

    // L6-F3, L6-F8: a service that panics while the state is saved, at the
    // end and at a signal. The state was not saved, which is what is said
    // (U51k third review 2).
    #[test]
    fn a_save_that_panics_still_gives_the_terminal_back() {
        for signalled in [false, true] {
            let terminal = SyntheticTerminal::new(40, 10, Answers::modern());
            let store = Store::new(Write::Panic);
            let mut session = session(terminal.clone(), Saving::default(), &store, false);
            session.start();
            turn(&mut session);
            if signalled {
                terminal.signal(Signal::Terminate);
                turn(&mut session);
                assert!(session.is_finished(), "a signal ends the run whatever saving did");
            }
            let error = session.finish().expect_err("the store panicked at the final save");
            assert!(error.to_string().contains("the store panicked"), "{signalled}: {error}");
            assert!(terminal.is_given_back());
            assert!(session.take_failure().is_none(), "signalled: {signalled}");
            assert!(session.application().has_unsaved_state());
        }
    }

    /// Whether what ran before still has its own keyboard flags on top.
    fn flags(terminal: &SyntheticTerminal) -> u16 {
        terminal.with_emulator(|emulator| emulator.kitty_flags())
    }

    fn kitty() -> SyntheticTerminal {
        let answers = Answers { kitty_keyboard: true, ..Answers::modern() };
        let terminal = SyntheticTerminal::new(40, 10, answers);
        // The program before had pushed its own.
        terminal.with_emulator(|emulator| emulator.feed(b"\x1b[>2u"));
        terminal
    }

    // L6-F49: the protocol was never switched on, and its pop took the
    // entry of whatever ran before.
    #[test]
    fn the_kitty_keyboard_is_pushed_once_answered_and_popped_once() {
        let store = Store::new(Write::Take);
        for probe in [true, false] {
            let terminal = kitty();
            let mut session = session(terminal.clone(), Saving::default(), &store, probe);
            session.start();
            turn(&mut session);
            assert_eq!(flags(&terminal) != 2, probe, "on exactly when the terminal said it can");
            session.finish().expect("saved");
            assert_eq!(flags(&terminal), 2, "the entry before is on top again; probed: {probe}");
        }
    }

    // L6-F50: each stop pushed twice and resumed twice.
    #[test]
    fn stops_and_continuations_leave_the_terminals_stacks_as_they_were() {
        let terminal = kitty();
        let store = Store::new(Write::Take);
        let resumed = Rc::new(Cell::new(0));
        let component = Saving { resumed: Rc::clone(&resumed), ..Saving::default() };
        let mut session = session(terminal.clone(), component, &store, true);
        session.start();
        turn(&mut session);
        let held = flags(&terminal);
        for cycle in 1..=6 {
            // By turns Ctrl+Z's way, and `kill -STOP`'s, which only the
            // continuation tells of.
            terminal.signal(if cycle % 2 == 0 { Signal::Suspend } else { Signal::Continue });
            turn(&mut session);
            assert_eq!(resumed.get(), cycle, "resumed once a cycle");
            assert_eq!(flags(&terminal), held);
            let shown = terminal.with_emulator(|emulator| emulator.screen().text());
            assert!(shown.contains("typed <>"), "drawn again: {shown}");
        }
        session.finish().expect("saved");
        let written = String::from_utf8_lossy(&terminal.take_written()).into_owned();
        for (push, pop) in
            [(seq::PUSH_TITLE, seq::POP_TITLE), (seq::KITTY_KEYS_ON, seq::KITTY_KEYS_OFF)]
        {
            assert_eq!(written.matches(push).count(), 7, "{push:?}");
            assert_eq!(written.matches(pop).count(), 7, "{pop:?}");
        }
        assert_eq!(flags(&terminal), 2);
    }
}

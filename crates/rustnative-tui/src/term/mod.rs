//! The terminal itself: the seam between the session and the host's I/O.
//!
//! A [`Terminal`] is what the session loop talks to. Two kinds implement
//! it: the process's own terminal ([`open`] — `termios` on Unix, the
//! console API on Windows) and the synthetic terminal the tests drive
//! (`crate::harness`). Everything above this seam is the same for both.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use crate::encode::seq;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::ProcessTerminal;
#[cfg(windows)]
pub use windows::ProcessTerminal;

#[cfg(unix)]
pub(crate) use unix::restore_now;
#[cfg(windows)]
pub(crate) use windows::{restore_now, shell_execute, system_locale};

/// The person's locale as the system says it, where it says more than the
/// environment's variables: nothing on Unix, whose variables are the answer.
#[cfg(unix)]
pub(crate) const fn system_locale() -> Option<rustnative_core::Locale> {
    None
}

/// Something the host told the process, other than input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Signal {
    /// Asked to end politely (`SIGTERM`, `SIGINT` from outside, `SIGQUIT`,
    /// Ctrl+Break, logoff, shutdown).
    Terminate,
    /// The terminal went away (`SIGHUP`, the console window closed): end
    /// now; nobody sees the screen.
    Hangup,
    /// Asked to stop (`SIGTSTP` from outside): restore the terminal and
    /// stop until continued.
    Suspend,
    /// Continued after a stop (`SIGCONT`): retake the terminal and redraw.
    Continue,
}

/// What [`Terminal::wait`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Readiness {
    /// Input bytes, in order: only what the terminal sent, so nothing a
    /// host reports beside the stream can land inside a paste or a
    /// sequence.
    pub input: Vec<u8>,
    /// Whether the terminal gained (`true`) or lost the focus, on a host
    /// that reports it beside the input (the Windows console). A Unix
    /// terminal reports it in the stream, which the decoder reads.
    pub focus: Option<bool>,
    /// Whether the terminal's size changed.
    pub resized: bool,
    /// Signals delivered.
    pub signals: Vec<Signal>,
    /// Whether [`Terminal::waker`] was called.
    pub woken: bool,
}

impl Readiness {
    /// Whether nothing happened (the wait timed out).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.input.is_empty()
            && self.focus.is_none()
            && !self.resized
            && self.signals.is_empty()
            && !self.woken
    }
}

/// Wakes a waiting terminal from any thread.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Something a session pushes onto a stack the terminal keeps, shared with
/// whatever ran before it: only what was pushed may be popped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Pushed {
    /// The window title (xterm's title stack).
    Title,
    /// The kitty keyboard protocol's flags.
    KittyKeys,
}

/// The entries a session has pushed and not popped yet.
///
/// Atomics, so the restoration that pops them can run in a signal handler,
/// a panic hook, or on another thread, and each entry is popped once
/// however many of those run.
#[derive(Debug, Default)]
pub struct Pushes {
    title: AtomicBool,
    kitty_keys: AtomicBool,
}

impl Pushes {
    /// Nothing pushed.
    #[must_use]
    pub const fn new() -> Self {
        Self { title: AtomicBool::new(false), kitty_keys: AtomicBool::new(false) }
    }

    /// Records that `entry` is about to be pushed, and returns what to
    /// write: nothing when it is pushed already.
    #[must_use]
    pub fn record(&self, entry: Pushed) -> Option<&'static str> {
        let (held, sequence) = match entry {
            Pushed::Title => (&self.title, seq::PUSH_TITLE),
            Pushed::KittyKeys => (&self.kitty_keys, seq::KITTY_KEYS_ON),
        };
        (!held.swap(true, Ordering::AcqRel)).then_some(sequence)
    }

    /// What gives the terminal back, in order: the pops of exactly what was
    /// recorded, which is then forgotten, around [`seq::RESTORE`].
    /// Async-signal-safe.
    #[must_use]
    pub fn take_restore(&self) -> [&'static str; 3] {
        let pop = |held: &AtomicBool, sequence| {
            if held.swap(false, Ordering::AcqRel) { sequence } else { "" }
        };
        [
            // Before the alternate screen is left: each screen has its own
            // stack of keyboard flags.
            pop(&self.kitty_keys, seq::KITTY_KEYS_OFF),
            seq::RESTORE,
            pop(&self.title, seq::POP_TITLE),
        ]
    }
}

/// The process's hold on its one terminal, the same on both hosts: who may
/// take it, whether there is something to give back, and whether that is
/// happening now.
#[derive(Debug)]
struct Hold {
    /// Whether a [`ProcessTerminal`] lives (or is being opened).
    claimed: AtomicBool,
    /// Whether the terminal is changed and its state saved.
    armed: AtomicBool,
    /// How many threads are giving it back.
    restoring: AtomicU32,
    pushes: Pushes,
}

static HOLD: Hold = Hold {
    claimed: AtomicBool::new(false),
    armed: AtomicBool::new(false),
    restoring: AtomicU32::new(0),
    pushes: Pushes::new(),
};

/// Whether the terminal is taken now: between arming and giving back.
pub(crate) fn is_taken() -> bool {
    HOLD.armed.load(Ordering::Acquire)
}

/// The claim of the one [`ProcessTerminal`] there can be, given up when
/// dropped: that value's last field, so it goes after what it guards.
#[derive(Debug)]
struct Claim(());

impl Claim {
    fn take() -> io::Result<Self> {
        if HOLD.claimed.swap(true, Ordering::AcqRel) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the terminal is already in use by a session",
            ));
        }
        Ok(Self(()))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        HOLD.claimed.store(false, Ordering::Release);
    }
}

impl Hold {
    /// Arms restoration: the state is saved, and the terminal is about to
    /// change. Not beside a give-back another thread is in the middle of:
    /// that one would then put the old mode over the new one, and the
    /// terminal look taken.
    fn arm(&self) {
        self.settle();
        self.armed.store(true, Ordering::Release);
    }

    /// Runs `restore` with the sequences to write if the terminal is armed,
    /// and disarms it: once, however many threads ask. Async-signal-safe if
    /// `restore` is.
    fn give_back(&self, restore: impl FnOnce([&'static str; 3])) {
        self.using(|| {
            if self.armed.swap(false, Ordering::AcqRel) {
                restore(self.pushes.take_restore());
            }
        });
    }

    /// Runs `f`, which uses the terminal's handles: [`Self::settle`] waits
    /// for it. Async-signal-safe if `f` is.
    ///
    /// Sequentially consistent with `settle` and the word a host publishes
    /// its handle in: either `f` finds the handle taken back, or the thread
    /// that took it back waits.
    fn using(&self, f: impl FnOnce()) {
        self.restoring.fetch_add(1, Ordering::SeqCst);
        f();
        self.restoring.fetch_sub(1, Ordering::SeqCst);
    }

    /// Whether a give-back is owed or in the middle.
    #[cfg(windows)]
    fn is_held(&self) -> bool {
        self.armed.load(Ordering::Acquire) || self.restoring.load(Ordering::SeqCst) > 0
    }

    /// Waits for a give-back another thread is in the middle of, which
    /// still uses the terminal's handles: called before they are closed,
    /// and before the terminal is taken again.
    fn settle(&self) {
        while self.restoring.load(Ordering::SeqCst) > 0 {
            std::thread::yield_now();
        }
    }
}

pub(crate) mod sealed {
    /// What [`super::Terminal`] is implemented for.
    pub trait Sealed {}
}

/// A terminal the session runs on.
///
/// Sealed: there are the process's own ([`open`]) and the synthetic one
/// ([`crate::harness`]).
pub trait Terminal: sealed::Sealed {
    /// Columns and rows.
    fn size(&self) -> (u16, u16);

    /// Writes `bytes` and flushes them.
    ///
    /// # Errors
    ///
    /// The terminal is gone.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()>;

    /// Waits up to `timeout` (`None`: indefinitely) for input, a resize, a
    /// signal, or a wake, and returns what happened.
    ///
    /// # Errors
    ///
    /// The terminal is gone.
    fn wait(&mut self, timeout: Option<Duration>) -> io::Result<Readiness>;

    /// A handle that ends a [`Self::wait`] early, callable from any thread
    /// and at any time, also after this terminal is gone.
    fn waker(&self) -> Waker;

    /// The entries pushed onto the terminal's own stacks, which the session
    /// records and [`Self::restore`] pops.
    fn pushes(&self) -> &Pushes;

    /// Gives the terminal back as it was found: every mode the session set,
    /// and exactly the entries it pushed. Nothing when it was given back
    /// already.
    fn restore(&mut self);

    /// Whether the terminal is taken: not before it was, nor since it was
    /// given back, by [`Self::restore`] or by anything else in the process.
    fn is_held(&self) -> bool;

    /// Takes the terminal again after [`Self::restore`]; the session then
    /// sets its modes again.
    ///
    /// # Errors
    ///
    /// The terminal is gone.
    fn retake(&mut self) -> io::Result<()>;

    /// Whether a panic was reported on the screen while the session drew on
    /// it, since this was last asked: the frame after that is drawn whole.
    /// Never, by default: only the process's own terminal has a panic hook.
    fn was_reported_on(&mut self) -> bool {
        false
    }

    /// Gives the terminal back to the shell ([`Self::restore`]) and stops
    /// the process until it is continued; returns once it is, with the
    /// terminal taken again. A no-op where the host has no job control.
    ///
    /// # Errors
    ///
    /// The terminal could not be retaken.
    fn suspend(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// Whether this is the Windows console in virtual-terminal mode (for
    /// colour detection).
    fn is_windows_console(&self) -> bool {
        false
    }

    /// The terminal's name for diagnostics (`TERM`, or the console).
    fn name(&self) -> String {
        std::env::var("TERM").unwrap_or_else(|_| "unknown".to_owned())
    }
}

/// Opens the process's own terminal in raw mode, with restoration armed
/// (`crate::guard`): the controlling terminal on Unix (`/dev/tty`, so it
/// works with standard input and output redirected), the console on Windows
/// (`CONIN$`/`CONOUT$`).
///
/// # Errors
///
/// There is no terminal (the process runs detached, or under a service
/// manager), or it refuses raw mode or virtual-terminal processing.
pub fn open() -> io::Result<ProcessTerminal> {
    ProcessTerminal::open()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted;
    use rustnative_core::Platform as _;

    use super::*;
    use crate::{TuiError, TuiPlatform};

    // The review of L6-F1's repair: taken again beside a thread that was still
    // giving it back, the terminal got the old mode last, and looked taken.
    #[test]
    fn a_terminal_is_taken_again_after_it_was_given_back_whole() {
        let hold = Hold {
            claimed: AtomicBool::new(false),
            armed: AtomicBool::new(true),
            restoring: AtomicU32::new(0),
            pushes: Pushes::new(),
        };
        let (begun, was_begun) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (taken, was_taken) = mpsc::channel();
        std::thread::scope(|scope| {
            let hold = &hold;
            scope.spawn(move || {
                hold.give_back(|_| {
                    begun.send(()).unwrap();
                    released.recv().unwrap();
                });
            });
            was_begun.recv().unwrap();
            scope.spawn(move || {
                hold.arm();
                taken.send(()).unwrap();
            });
            let early = was_taken.recv_timeout(Duration::from_millis(200));
            release.send(()).unwrap();
            assert!(early.is_err(), "taken in the middle of a give-back");
            was_taken.recv().unwrap();
        });
        assert!(hold.armed.load(Ordering::Acquire));
    }

    #[test]
    fn a_run_that_gets_no_terminal_gives_the_application_back() {
        let _held = Claim::take().expect("no other test here opens the terminal");
        let refused =
            a_refused_start_leaves_it_unstarted(|application| TuiPlatform::new().run(application));
        let TuiError::Terminal(error) = refused else { panic!("{refused:?}") };
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }
}

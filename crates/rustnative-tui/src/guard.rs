//! Terminal restoration (`PLAN.md` Milestone 38: "a crashed application
//! must not leave a terminal unusable"; Milestone 39's teardown policy).
//!
//! Restoration is armed by [`crate::term::open`] *before* the terminal is
//! changed and the first escape sequence is written, and it runs, once, on
//! whichever of these comes first (once, whichever threads they come on, and
//! again only after the terminal was taken again):
//!
//! | Path | How |
//! |---|---|
//! | normal exit, and every failure `TuiPlatform::run` returns | the session's end, and the terminal's `Drop` after it |
//! | a panic that ends the run | a panic hook installed once and chained to the hook before it, so the report prints on the restored screen |
//! | `SIGTERM`, `SIGINT`, `SIGQUIT`, `SIGHUP` | the loop ends cleanly (flushing state) and drops the terminal; a second one of the first three, a second or more after the first, while it is stuck, also in giving the terminal back, restores from the signal handler and exits with `128 + signal` (sooner, it is the first one arriving twice, and is ignored); a session still open 30 s after a `SIGHUP` is ended the same way |
//! | `SIGTSTP` | restored, stopped, and retaken on `SIGCONT` with a full redraw |
//! | `SIGCONT` with no stop of ours before it (`SIGSTOP` can be neither caught nor announced) | restored to forget what was pushed, then retaken, so nothing is pushed twice |
//! | Ctrl+Break, the console closing, logoff, shutdown (Windows) | the control handler tells the loop, waits up to three seconds for it, then restores itself |
//!
//! What is restored: the `termios` mode (or the console's input and output
//! modes and code pages), and every mode the session set — the alternate
//! screen, cursor visibility and shape, autowrap, mouse reporting, focus
//! reporting, bracketed paste, a frame left open by synchronized output, and
//! the SGR state. The kitty keyboard flags and the window title are on stacks
//! the terminal shares with what ran before, so each is popped exactly when
//! this session pushed it ([`crate::term::Pushes`]).
//!
//! A panic the application survives restores nothing (L6-F1): one a
//! boundary or the session contains under the [`rustnative_core::PanicPolicy`]
//! ([`rustnative_core::panic::is_contained`]), and one on a thread other
//! than the one holding the terminal, which ends that thread, not the run.
//! The session draws its next frame whole, over whatever the report
//! printed, also when none of its own catches saw the panic; that of a
//! thread nothing waits for stays until the next key or wake. Under
//! `panic = "abort"` every panic ends the process, so every panic restores.
//!
//! A panic the application catches itself with `catch_unwind` looks to the
//! hook like one that ends the run, so the terminal is given back. The run
//! goes on, and takes it again before it writes or waits (`Session::held`).
//! The guard of generated bindings says that it contains a panic.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, PoisonError};
use std::thread::ThreadId;

use rustnative_core::{Restoration, TeardownPolicy};

static HOOK: Once = Once::new();

/// The thread that took the terminal last.
static HOLDER: Mutex<Option<ThreadId>> = Mutex::new(None);

/// Whether the hook reported a panic while a session drew on the screen.
static REPORTED: AtomicBool = AtomicBool::new(false);

/// Installs the panic hook that restores the terminal, chained to the hook
/// already installed (the core's crash capture, the test harness's, or the
/// default), once per process; and records the calling thread as the one
/// holding the terminal.
pub(crate) fn install_panic_hook() {
    *HOLDER.lock().unwrap_or_else(PoisonError::into_inner) = Some(std::thread::current().id());
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if ends_the_run() {
                restore();
            }
            previous(info);
            if crate::term::is_taken() {
                REPORTED.store(true, Ordering::Release);
            }
        }));
    });
}

/// Whether a panic was reported since this was last asked, on the screen the
/// session draws on: contained by a boundary in the tree or the guard of
/// generated bindings, or another thread's.
pub(crate) fn take_reported() -> bool {
    REPORTED.swap(false, Ordering::AcqRel)
}

/// Whether the panic being raised on this thread ends the run that holds
/// the terminal.
fn ends_the_run() -> bool {
    if cfg!(panic = "abort") {
        return true;
    }
    let holder = *HOLDER.lock().unwrap_or_else(PoisonError::into_inner);
    !rustnative_core::panic::is_contained() && holder == Some(std::thread::current().id())
}

/// Restores the terminal now, if a session holds it — what an application
/// calls before it hands the terminal to another program itself. A session
/// that goes on takes it again once the handler that called this returns;
/// called on another thread than the session's, when the session next wakes,
/// draws or writes, which nothing here holds off. Safe to call any number of
/// times, from any thread. What the framework had to say meanwhile is written
/// then ([`rustnative_core::log`]).
pub fn restore() {
    // With the lock held: a line said meanwhile waits until the screen is
    // back, rather than be written to the one that goes away.
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    crate::term::restore_now();
    let (lines, more) = std::mem::take(&mut *kept);
    drop(kept);
    for line in lines {
        rustnative_core::log::standard_error(&line);
    }
    if more > 0 {
        rustnative_core::log::standard_error(&format!("rustnative-tui: and {more} more errors"));
    }
}

/// The most lines kept while a session holds the terminal; the rest are
/// counted.
const KEPT_LINES: usize = 1_000;

/// The error log's lines since the terminal was taken, and how many more
/// there were.
static KEPT: Mutex<(Vec<String>, usize)> = Mutex::new((Vec::new(), 0));

/// The error log of a terminal application: kept while the application
/// draws on the screen, which a line would write over. Lost when a second
/// signal ends a stuck application: its handler may not take a lock.
pub(crate) fn log(line: &str) {
    // Asked with the lock held: a line kept here is seen by the
    // [`restore`] that gives it back.
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if !crate::term::is_taken() {
        drop(kept);
        rustnative_core::log::standard_error(line);
    } else if kept.0.len() < KEPT_LINES {
        kept.0.push(line.to_owned());
    } else {
        kept.1 += 1;
    }
}

/// What this backend restores, on normal exit and on panic (Milestone 39):
/// the terminal itself, the cursor, mouse reporting (the terminal's form of
/// pointer capture), every timer and frame it started, the signal and
/// console handlers it registered, and persisted state.
#[must_use]
pub fn teardown_policy() -> TeardownPolicy {
    TeardownPolicy::new([
        Restoration::Terminal,
        Restoration::Cursor,
        Restoration::PointerCapture,
        Restoration::Timers,
        Restoration::Registrations,
        Restoration::PersistedState,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_restores_the_terminal() {
        let policy = teardown_policy();
        assert!(policy.restores(Restoration::Terminal));
        assert!(policy.restores(Restoration::PersistedState));
        assert!(
            !policy.restores(Restoration::FullScreen),
            "a terminal has no full-screen mode to leave"
        );
        // With no session, restoring is a no-op, however often.
        restore();
        restore();
    }
}

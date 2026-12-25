//! What an application does when a component panics.
//!
//! # Why this is a policy rather than a fixed behavior
//!
//! The standards audit's P2.33 finding is that this framework had two
//! inconsistent halves of an answer: the Windows backend catches panics at
//! its `WNDPROC` boundary (correct — unwinding across an `extern "system"`
//! frame is undefined behavior), while the core could still panic straight
//! through an `assert!` or `expect()`; and the caught half had exactly one
//! hard-coded response, terminate the application.
//!
//! > The production architecture should have a consistent application-level
//! > error/panic policy. [...] The policy should be configurable by the
//! > host.
//!
//! It should be configurable because the right answer is genuinely
//! different per application, and a framework cannot know which:
//!
//! - An editor with unsaved work would rather keep the window open on a
//!   panic in one panel than take the document down with it.
//! - A kiosk or a safety-adjacent tool wants the opposite: a component in an
//!   unknown state is a reason to stop, loudly and immediately.
//! - A test harness wants to observe the panic and keep going.
//!
//! # What a panic does and does not mean here
//!
//! A caught panic leaves the panicking component's own state arbitrary —
//! `update` may have mutated half its fields before unwinding. Every policy
//! other than [`PanicPolicy::Terminate`] is therefore a deliberate trade:
//! the application keeps running with one component whose invariants may not
//! hold. [`PanicPolicy::CloseWindow`] is the middle ground that bounds the
//! damage to a window whose whole tree can be discarded, which is why it is
//! the one this crate recommends for applications that do not want to exit.
//!
//! This is a policy about *panics*, which are bugs. Ordinary recoverable
//! failures are `Result`s — see [`crate::component::RenderError`] for where
//! this crate draws that line.

use std::cell::Cell;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use crate::identity::WindowId;

thread_local! {
    /// How many containing [`catch`]es this thread is inside.
    static CONTAINING: Cell<usize> = const { Cell::new(0) };
    /// Whether the innermost catch leaves the report to whoever receives
    /// the panic ([`catch_deferred`]): 1 or 0.
    static DEFERRING: Cell<usize> = const { Cell::new(0) };
    /// The innermost host callback this thread is running ([`guarded`]),
    /// and whether it contains a panic.
    static ENTRY: Cell<Option<(&'static str, bool)>> = const { Cell::new(None) };
    /// Whether the unwind on this thread is a [`WorkDropped`]'s
    /// ([`is_cancelling`]).
    static CANCELLING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f`, catching a panic it raises.
///
/// `contains` is the caller's promise about what it will do with a caught
/// panic: handle it and carry on (an error boundary that shows its
/// fallback, a backend whose [`PanicPolicy`] keeps the application
/// running), or pass it on towards the end of the process. While `f` runs
/// under a containing catch, [`is_contained`] is true for the panic hooks:
/// crash capture writes a bounded, rate-limited non-fatal report rather
/// than a fatal one, and a terminal backend leaves the terminal as the
/// running application has it.
///
/// A catch that only cleans up and resumes the unwind uses
/// `std::panic::catch_unwind` itself, not this.
///
/// # Errors
///
/// The panic's payload, when `f` panicked.
pub fn catch<R>(contains: bool, f: impl FnOnce() -> R) -> std::thread::Result<R> {
    catch_as(contains, false, f)
}

/// [`catch`] around each poll of `work`: for whoever runs a future and
/// carries on after its panic (a job queue, a server's request). It leaves
/// [`is_contained`] as it is, so a panic is reported as it would be under a
/// catch of the runtime's.
///
/// # Errors
///
/// The panic's payload, when `work` panicked; [`is_cancellation`] tells
/// dropped offloaded work from a panic.
pub async fn catch_async<F: Future>(work: F) -> std::thread::Result<F::Output> {
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(|context| match catch(false, || work.as_mut().poll(context)) {
        Ok(poll) => poll.map(Ok),
        Err(payload) => std::task::Poll::Ready(Err(payload)),
    })
    .await
}

/// [`catch`], with this catch's own report mode: a catch nested in a task's
/// poll (a boundary, a host callback) owns the report of a panic it
/// catches, so it is never left waiting for a delivery that will not come.
fn catch_as<R>(contains: bool, deferred: bool, f: impl FnOnce() -> R) -> std::thread::Result<R> {
    let outer = DEFERRING.with(|depth| depth.replace(usize::from(deferred)));
    if contains {
        CONTAINING.with(|depth| depth.set(depth.get() + 1));
    }
    let cancelling = CANCELLING.with(|cancelling| cancelling.replace(false));
    let outcome = catch_unwind(AssertUnwindSafe(f));
    // Still so only if this ran in a destructor of that same unwind.
    CANCELLING.with(|current| current.set(cancelling && std::thread::panicking()));
    if contains {
        CONTAINING.with(|depth| depth.set(depth.get() - 1));
    }
    DEFERRING.with(|depth| depth.set(outer));
    outcome
}

/// Whether a panic raised on this thread now will be contained — for a
/// panic hook, which runs before any `catch_unwind` returns. See [`catch`].
///
/// Always false when panics abort: nothing can catch one then.
#[must_use]
pub fn is_contained() -> bool {
    !cfg!(panic = "abort") && CONTAINING.with(Cell::get) > 0
}

/// [`catch`] for a panic whose fate is decided where it is delivered — a
/// task's, which reaches its component later and is contained there or
/// not. The panic is contained while it unwinds ([`is_contained`]), but
/// crash capture only prepares its report, and the receiver writes it
/// once, contained or not ([`crate::crash`]).
pub(crate) fn catch_deferred<R>(f: impl FnOnce() -> R) -> std::thread::Result<R> {
    catch_as(true, true, f)
}

/// Whether a panic raised on this thread now is reported where it is
/// delivered ([`catch_deferred`]).
pub(crate) fn is_deferred() -> bool {
    !cfg!(panic = "abort") && DEFERRING.with(Cell::get) > 0
}

/// Runs the body of a host callback — a window procedure, a COM or JNI
/// method, a GTK signal handler, a looper callback — that the operating
/// system or a virtual machine called into Rust with: the one entry every
/// backend's callbacks go through, so a panic never unwinds into the
/// host's frames, where it aborts the process.
///
/// `contains` is [`catch`]'s: whether the backend's [`PanicPolicy`] keeps
/// the application running after a panic here, decided before `f` runs so
/// crash capture records the panic once, as what it is. `entry` names the
/// callback in that record.
///
/// # Errors
///
/// The panic's message, when `f` panicked; the caller applies its policy
/// and returns the host's fallback (`DefWindowProcW`, a COM error, a JNI
/// zero).
///
/// The decision is final for the callback's extent: a containing catch
/// around it (a task's poll that sent the message) does not make a panic
/// it will not contain look contained.
pub fn guarded<R>(entry: &'static str, contains: bool, f: impl FnOnce() -> R) -> Result<R, String> {
    let outer = ENTRY.with(|current| current.replace(Some((entry, contains))));
    let containing = CONTAINING.with(|depth| depth.replace(0));
    let outcome = catch(contains, f);
    CONTAINING.with(|depth| depth.set(containing));
    ENTRY.with(|current| current.set(outer));
    outcome.map_err(|payload| panic_message(payload.as_ref()))
}

/// The text of a panic payload.
#[must_use]
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .or_else(|| payload.downcast_ref::<WorkDropped>().map(|_| WorkDropped::MESSAGE.to_owned()))
        .unwrap_or_else(|| "a panic with a non-string payload".to_owned())
}

/// The payload an [`Offloaded`](crate::scheduler::Offloaded) unwinds
/// with when its work was dropped before it ran to completion: refused by
/// an executor that had ended, or dropped by its shutdown. A cancellation,
/// not a crash: raised with [`std::panic::resume_unwind`], so no panic hook
/// runs, and a task's own catch settles the task with nothing delivered.
/// An awaiter nothing catches reads [`Self::MESSAGE`] from it
/// ([`panic_message`]). Defined here, not in the scheduler, so that
/// `panic_message` names it without a reference down the module map.
///
/// Where panics abort (`wasm32-unknown-unknown`), `resume_unwind` aborts
/// too, so a dropped offload there ends the module instead of cancelling a
/// task; not reachable today, since the island never shuts its executor
/// down (V6).
#[derive(Debug)]
pub(crate) struct WorkDropped;

impl WorkDropped {
    pub(crate) const MESSAGE: &'static str =
        "offloaded work was dropped before it ran to completion";
}

/// Unwinds with a `payload` that was caught, saying whether it is a
/// cancellation ([`is_cancelling`]).
pub(crate) fn resume(payload: Box<dyn std::any::Any + Send>) -> ! {
    CANCELLING.with(|cancelling| cancelling.set(payload.is::<WorkDropped>()));
    resume_unwind(payload)
}

/// The cancellation this thread unwound with was caught, by something other
/// than [`catch`].
pub(crate) fn cancelled() {
    CANCELLING.with(|cancelling| cancelling.set(false));
}

/// Whether this thread unwinds because offloaded work was dropped before it
/// ran to completion ([`Offloaded`](crate::scheduler::Offloaded)): a
/// cancellation, which a destructor that reports panics leaves out.
///
/// It is reliable where [`catch`] or [`catch_async`] ends the unwind. After
/// anything else took one (`std::panic::catch_unwind`, a bare Tokio task), a
/// panic outside every [`catch`] on that thread reads as a cancellation too.
#[must_use]
pub fn is_cancelling() -> bool {
    std::thread::panicking() && CANCELLING.with(Cell::get)
}

/// Whether a caught `payload` is [`is_cancelling`]'s cancellation, not a
/// panic.
#[must_use]
pub fn is_cancellation(payload: &(dyn std::any::Any + Send)) -> bool {
    payload.is::<WorkDropped>()
}

/// The host callback a panic raised on this thread now escapes from, when
/// it runs inside [`guarded`] — for crash capture's report.
#[must_use]
pub fn entry() -> Option<&'static str> {
    ENTRY.with(Cell::get).map(|(entry, _)| entry)
}

/// Whether the innermost [`guarded`] host callback this thread is running
/// contains a panic — what a callback nested in it (a message sent from
/// inside it) inherits instead of asking its policy again. `None` outside
/// every host callback.
#[must_use]
pub fn entry_contains() -> Option<bool> {
    ENTRY.with(Cell::get).map(|(_, contains)| contains)
}

/// How an application responds to a component panic caught at a platform
/// boundary.
///
/// # Example
///
/// ```
/// use rustnative_core::{PanicAction, PanicPolicy, PanicReport, WindowId};
///
/// let report = PanicReport {
///     message: "index out of bounds".to_owned(),
///     window: WindowId::PRIMARY,
/// };
///
/// // The default ends the application, whatever else is open.
/// assert_eq!(PanicPolicy::default(), PanicPolicy::Terminate);
/// assert_eq!(PanicPolicy::Terminate.resolve(&report, true), PanicAction::Terminate);
///
/// // `CloseWindow` bounds the damage to one window, but never to the
/// // primary one, whose closing ends the application...
/// assert_eq!(PanicPolicy::CloseWindow.resolve(&report, true), PanicAction::Terminate);
/// // ...and will not close the last one and leave a loop with nothing to show.
/// assert_eq!(PanicPolicy::CloseWindow.resolve(&report, false), PanicAction::Terminate);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum PanicPolicy {
    /// End the application, surfacing the panic as the failure of
    /// `Platform::run`.
    ///
    /// The default, because it is the only response that cannot leave an
    /// application running on state whose invariants a panic already
    /// disproved. An application that has weighed that trade opts into a
    /// different policy explicitly.
    #[default]
    Terminate,
    /// Close the window whose callback panicked and keep the application
    /// running, provided another window remains open.
    ///
    /// Bounds the damage to one window's component tree, which is discarded
    /// wholesale rather than resumed. It degrades to [`Self::Terminate`]
    /// when there is no window to close it for: the panicking window is the
    /// last one open, it is the primary window (which cannot close on its
    /// own: closing it ends the application), or the backend cannot tell
    /// which window the panicking callback served (a service's or a
    /// toolkit's callback with no window).
    CloseWindow,
    /// Report the panic and continue with the component tree as it stands.
    ///
    /// The weakest policy: the panicking component keeps running with
    /// whatever state it had when it unwound. Appropriate for a development
    /// build or a test harness that wants to observe a panic without losing
    /// the session, and rarely appropriate for a shipped application.
    ReportAndContinue,
}

/// A component panic, as handed to the application's [`PanicPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanicReport {
    /// The panic's own message, where it carried one.
    pub message: String,
    /// The window whose callback the panic escaped from.
    pub window: WindowId,
}

impl fmt::Display for PanicReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "component panic in window {}: {}", self.window.get(), self.message)
    }
}

/// What a platform backend should actually do, once a [`PanicPolicy`] has
/// been applied to a specific [`PanicReport`].
///
/// A backend matches on this rather than on the policy itself, because the
/// decision depends on application state the policy alone does not capture
/// — whether closing this window would leave any window open at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PanicAction {
    /// Stop the event loop and surface the panic as an error.
    Terminate,
    /// Close this one window; the event loop continues.
    CloseWindow(WindowId),
    /// Do nothing beyond having caught the panic.
    Continue,
}

impl PanicPolicy {
    /// Resolves this policy against a specific panic.
    ///
    /// `other_windows_remain` is what stops [`Self::CloseWindow`] from
    /// closing the last window and leaving an application with a running
    /// event loop and nothing to show.
    #[must_use]
    pub const fn resolve(self, report: &PanicReport, other_windows_remain: bool) -> PanicAction {
        match self {
            Self::Terminate => PanicAction::Terminate,
            Self::CloseWindow => {
                // The primary window cannot be closed on its own
                // (`Application::close_window`): closing it ends the
                // application.
                if other_windows_remain && report.window.get() != WindowId::PRIMARY.get() {
                    PanicAction::CloseWindow(report.window)
                } else {
                    PanicAction::Terminate
                }
            }
            Self::ReportAndContinue => PanicAction::Continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> PanicReport {
        PanicReport { message: "boom".to_owned(), window: WindowId::PRIMARY }
    }

    #[test]
    fn the_default_policy_terminates() {
        assert_eq!(PanicPolicy::default(), PanicPolicy::Terminate);
        assert_eq!(PanicPolicy::default().resolve(&report(), true), PanicAction::Terminate);
    }

    fn secondary() -> WindowId {
        WindowId::next(&mut 1)
    }

    #[test]
    fn close_window_closes_only_the_panicking_window() {
        let report = PanicReport { message: "boom".to_owned(), window: secondary() };
        assert_eq!(
            PanicPolicy::CloseWindow.resolve(&report, true),
            PanicAction::CloseWindow(secondary())
        );
    }

    // U07 re-review 2, finding 1: the primary window cannot be closed, so
    // a panic in it under `CloseWindow` ends the application rather than
    // being answered with a close that does nothing.
    #[test]
    fn close_window_terminates_when_the_primary_window_panics() {
        assert_eq!(PanicPolicy::CloseWindow.resolve(&report(), true), PanicAction::Terminate);
    }

    // U48: a destructor can tell dropped offloaded work from a panic.
    #[test]
    fn an_unwind_reads_as_a_cancellation_only_while_it_is_one() {
        struct Look<'a>(&'a Cell<Option<bool>>);
        impl Drop for Look<'_> {
            fn drop(&mut self) {
                // Nor does a catch in a destructor change what it reads.
                assert!(catch(true, is_cancelling).is_ok());
                self.0.set(Some(is_cancelling()));
            }
        }
        let read = |unwind: fn()| {
            let seen = Cell::new(None);
            let caught = catch(true, || {
                let _look = Look(&seen);
                unwind();
            });
            assert!(caught.is_err());
            seen.get()
        };
        assert_eq!(read(|| resume(Box::new(WorkDropped))), Some(true));
        assert_eq!(read(|| panic!("a mistake")), Some(false), "a panic after a cancellation");
        assert!(!is_cancelling());
    }

    // U07 re-review 2, finding 2 (N2): a host callback's own decision
    // holds for its extent.
    #[test]
    fn a_callback_that_will_not_contain_is_not_contained_inside_a_containing_catch() {
        let inner = catch_deferred(|| guarded("inner", false, is_contained));
        assert!(matches!(inner, Ok(Ok(false))), "{inner:?}");
    }

    #[test]
    fn a_nested_callback_inherits_a_containing_decision() {
        let nested = guarded("outer", true, || {
            let inherited = entry_contains().unwrap_or(false);
            guarded("inner", inherited, is_contained)
        });
        assert!(matches!(nested, Ok(Ok(true))), "{nested:?}");
    }

    #[test]
    fn a_callback_restores_what_it_masked_even_after_a_panic() {
        assert_eq!(entry_contains(), None, "outside every callback");
        assert_eq!(guarded("outer", false, entry_contains), Ok(Some(false)));
        // The panic prints through the default hook: swapping the hook
        // would race the other tests of this process.
        let around = catch(true, || {
            let caught = guarded("inner", false, || -> () { panic!("a panic on purpose") });
            (caught.is_err(), is_contained(), entry_contains())
        });
        assert!(matches!(around, Ok((true, true, None))), "{around:?}");
        assert!(!is_contained());
        assert_eq!(entry_contains(), None);
    }

    #[test]
    fn close_window_terminates_rather_than_closing_the_last_window() {
        assert_eq!(
            PanicPolicy::CloseWindow.resolve(&report(), false),
            PanicAction::Terminate,
            "an application with no windows left has nothing to continue with"
        );
    }

    #[test]
    fn report_and_continue_does_nothing_either_way() {
        assert_eq!(PanicPolicy::ReportAndContinue.resolve(&report(), true), PanicAction::Continue);
        assert_eq!(PanicPolicy::ReportAndContinue.resolve(&report(), false), PanicAction::Continue);
    }

    #[test]
    fn a_report_renders_the_window_and_the_message() {
        let rendered = report().to_string();
        assert!(rendered.contains("boom"));
        assert!(rendered.contains("window 0"));
    }
}

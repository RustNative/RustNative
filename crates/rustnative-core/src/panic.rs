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

use rustnative_i18n::panicking;
pub use rustnative_i18n::panicking::Caught;
use std::fmt;
use std::sync::OnceLock;

use crate::identity::WindowId;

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
/// The panic, when `f` panicked. It can be dropped without a look at it
/// ([`Caught`]).
pub fn catch<R>(contains: bool, f: impl FnOnce() -> R) -> Result<R, Caught> {
    panicking::catch(contains, false, f).map_err(told)
}

/// `caught`, of which the error log is told should its payload panic too.
fn told(caught: Caught) -> Caught {
    panicking::report_with(|message| {
        crate::log::error(&format!(
            "rustnative-core: what a panic was raised with failed as it was dropped: {message}"
        ));
    });
    caught
}

/// [`catch`] around each poll of `work`: for whoever runs a future and
/// carries on after its panic (a job queue, a server's request). It leaves
/// [`is_contained`] as it is, so a panic is reported as it would be under a
/// catch of the runtime's.
///
/// Work dropped before its first poll is dropped in a catch too: its panic
/// goes to the error log.
///
/// # Errors
///
/// The panic, when `work` panicked; [`is_cancellation`] tells
/// dropped offloaded work from a panic.
pub fn catch_async<F: Future>(work: F) -> impl Future<Output = Result<F::Output, Caught>> {
    // On the heap before the future is made: an `async fn` would hold `work`
    // itself until its first poll, and whoever spawns it moves that about.
    let mut work = Kept::new("a future", Box::pin(work));
    async move {
        let outcome =
            std::future::poll_fn(|context| match catch(false, || work.as_mut().poll(context)) {
                Ok(poll) => poll.map(Ok),
                Err(payload) => std::task::Poll::Ready(Err(payload)),
            })
            .await;
        // What it held is dropped as a part of it.
        let output = outcome.map(|output| Kept::new("a future's output", output))?;
        match work.release(false) {
            Some(payload) => Err(payload),
            None => Ok(output.into_inner()),
        }
    }
}

/// Whether a panic raised on this thread now will be contained — for a
/// panic hook, which runs before any `catch_unwind` returns. See [`catch`].
///
/// Always false when panics abort: nothing can catch one then.
#[must_use]
pub fn is_contained() -> bool {
    panicking::is_contained()
}

/// [`catch`] for a panic whose fate is decided where it is delivered — a
/// task's, which reaches its component later and is contained there or
/// not. The panic is contained while it unwinds ([`is_contained`]), but
/// crash capture only prepares its report, and the receiver writes it
/// once, contained or not ([`crate::crash`]).
pub(crate) fn catch_deferred<R>(f: impl FnOnce() -> R) -> Result<R, Caught> {
    panicking::catch(true, true, f).map_err(told)
}

/// Whether a panic raised on this thread now is reported where it is
/// delivered ([`catch_deferred`]).
pub(crate) fn is_deferred() -> bool {
    panicking::is_deferred()
}

/// What writes the report of a deferred panic ([`settle_with`]).
static SETTLE: OnceLock<fn(&str, bool)> = OnceLock::new();

/// Has `settle` write the reports of panics under [`catch_deferred`], as
/// [`crate::crash`] does once it captures them. Once: a later call changes
/// nothing.
pub(crate) fn settle_with(settle: fn(&str, bool)) {
    SETTLE.get_or_init(|| settle);
}

/// Has the report of the deferred panic that says `payload` written, as one
/// that was `contained` or not. For a receiver that [`crate::crash`] itself
/// builds on, such as the scheduler. Nothing while no crash is captured.
pub(crate) fn settle_deferred(payload: &str, contained: bool) {
    if let Some(settle) = SETTLE.get() {
        settle(payload, contained);
    }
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
pub fn guarded<R>(
    entry: &'static str,
    contains: bool,
    f: impl FnOnce() -> R,
) -> Result<R, Panicked> {
    panicking::guarded(entry, Some(contains), f)
        .map_err(|caught| Panicked { message: spend(told(caught)) })
}

/// A value of the application's that the runtime holds — a component, a
/// message, a future, a closure — whose drop is the application's code, and
/// so can panic.
///
/// Let out of a destructor, that panic would skip whatever the runtime had
/// still to do there, and end the process if the thread was unwinding
/// already. So wherever a `Kept` is dropped, its value is dropped in a catch
/// of its own and a panic is written to the error log, as `what` it was: by
/// then nobody waits for the value. Whoever has someone to tell uses
/// [`Self::release`]: a component's own drop fails the component.
///
/// One thing is out of reach: a value of whose own fields two panic as it is
/// dropped ends the process before any catch can see it. That is Rust's rule
/// for every value.
pub(crate) struct Kept<T> {
    what: &'static str,
    /// `None` once it was released.
    value: Option<T>,
}

impl<T> Kept<T> {
    pub(crate) const fn new(what: &'static str, value: T) -> Self {
        Self { what, value: Some(value) }
    }

    /// The value, for code of the application's to take over.
    pub(crate) fn into_inner(mut self) -> T {
        self.value.take().unwrap_or_else(|| used_after_release(self.what))
    }

    /// The value, left out from here on, for a catch other than
    /// [`Self::release`]'s.
    pub(crate) const fn take(&mut self) -> Option<T> {
        self.value.take()
    }

    /// Drops the value now, and returns the panic of its drop. `contains` is
    /// [`catch`]'s. The value cannot be used after this.
    pub(crate) fn release(&mut self, contains: bool) -> Option<Caught> {
        let value = self.take()?;
        catch(contains, || drop(value)).err()
    }
}

/// The runtime's own mistake: what [`Kept::release`] dropped was asked for.
#[cold]
fn used_after_release(what: &str) -> ! {
    unreachable!("{what} was released")
}

impl<T> std::ops::Deref for Kept<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value.as_ref().unwrap_or_else(|| used_after_release(self.what))
    }
}

impl<T> std::ops::DerefMut for Kept<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value.as_mut().unwrap_or_else(|| used_after_release(self.what))
    }
}

impl<T> Drop for Kept<T> {
    fn drop(&mut self) {
        if let Some(payload) = self.release(true) {
            let message = spend(payload);
            let what = self.what;
            crate::log::error(&format!("rustnative-core: the drop of {what} failed: {message}"));
        }
    }
}

/// The message of a caught panic nobody passes on.
#[expect(clippy::needless_pass_by_value, reason = "the panic ends here")]
pub(crate) fn spend(payload: Caught) -> String {
    panic_message(&*payload)
}

/// What `look`, the application's code that describes `what` to whoever
/// inspects it, answers; `None` if it panics, which is written to the error
/// log.
pub(crate) fn seen<R>(what: &str, look: impl FnOnce() -> R) -> Option<R> {
    let looked = catch(true, look);
    looked
        .map_err(|payload| {
            let message = spend(payload);
            crate::log::error(&format!("rustnative-core: inspecting {what} failed: {message}"));
        })
        .ok()
}

/// Ends what was done with `what`, which went on after each of `failures`:
/// the first panic goes on, and the others are written to the error log. So
/// is the first where this thread unwinds already, as in a destructor that
/// another panic runs: a second one let out there would end the process.
pub(crate) fn conclude(what: &str, failures: impl IntoIterator<Item = Caught>) {
    let mut failures = failures.into_iter();
    let first = if std::thread::panicking() { None } else { failures.next() };
    for payload in failures {
        let message = spend(payload);
        crate::log::error(&format!("rustnative-core: {what} failed further: {message}"));
    }
    if let Some(payload) = first {
        payload.resume();
    }
}

/// Work of several parts, each of which gets its turn whatever became of
/// those before it.
///
/// Not part of the promised interface: it is public for the framework's own
/// crates, so that a backend that saves, tells its windows and saves again
/// does it as [`crate::Application`] does.
#[doc(hidden)]
#[derive(Debug)]
#[must_use = "a panic of a part goes on only in `end`"]
pub struct Turns<E> {
    failures: Vec<Caught>,
    first_error: Option<E>,
}

impl<E: fmt::Display> Turns<E> {
    /// With what went wrong before the first turn.
    pub fn new(first_error: Option<E>) -> Self {
        Self { failures: Vec::new(), first_error }
    }

    /// Gives `part` its turn.
    pub fn take(&mut self, part: impl FnOnce() -> Result<(), E>) {
        match catch(false, part) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                self.first_error.get_or_insert(error);
            }
            Err(payload) => self.failures.push(payload),
        }
    }

    /// Ends the parts of `what`.
    ///
    /// # Errors
    ///
    /// The first error of a part.
    ///
    /// # Panics
    ///
    /// Where a part panicked, its first panic goes on, unless this thread
    /// unwinds already; the other panics and the first error are written to
    /// the error log, as nobody is left to return them to.
    pub fn end(self, what: &str) -> Result<(), E> {
        if let (Some(error), false) = (&self.first_error, self.failures.is_empty()) {
            crate::log::error(&format!("rustnative-core: {what} failed too: {error}"));
        }
        conclude(what, self.failures);
        self.first_error.map_or(Ok(()), Err)
    }
}

/// A host callback panicked ([`guarded`]). Its `Display` is the panic's
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Panicked {
    /// The panic's message ([`panic_message`]).
    pub message: String,
}

impl std::fmt::Display for Panicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Panicked {}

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
pub(crate) fn resume(payload: Caught) -> ! {
    panicking::set_cancelling(payload.is::<WorkDropped>());
    payload.resume()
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
    panicking::is_cancelling()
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
    panicking::entry().map(|(entry, _)| entry)
}

/// Whether the innermost [`guarded`] host callback this thread is running
/// contains a panic — what a callback nested in it (a message sent from
/// inside it) inherits instead of asking its policy again. `None` outside
/// every host callback, and in a call into an exported library
/// (`rustnative_interop`) that none is around: that contains its own panics,
/// and says nothing of the policy.
#[must_use]
pub fn entry_contains() -> Option<bool> {
    panicking::entry().and_then(|(_, contains)| contains)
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
    use std::cell::Cell;

    use super::*;

    fn report() -> PanicReport {
        PanicReport { message: "boom".to_owned(), window: WindowId::PRIMARY }
    }

    #[test]
    fn the_default_policy_terminates() {
        assert_eq!(PanicPolicy::default(), PanicPolicy::Terminate);
        assert_eq!(PanicPolicy::default().resolve(&report(), true), PanicAction::Terminate);
    }

    #[test]
    fn a_panic_after_any_await_is_caught() {
        use std::task::{Context, Poll, Waker};

        for at in 0..3 {
            let mut caught = std::pin::pin!(catch_async(async move {
                for step in 0..3 {
                    assert!(step != at, "at {step}");
                    let mut waited = false;
                    std::future::poll_fn(|_| {
                        if std::mem::replace(&mut waited, true) {
                            Poll::Ready(())
                        } else {
                            Poll::Pending
                        }
                    })
                    .await;
                }
            }));
            let mut context = Context::from_waker(Waker::noop());
            for _ in 0..at {
                assert!(caught.as_mut().poll(&mut context).is_pending());
            }
            let Poll::Ready(Err(payload)) = caught.as_mut().poll(&mut context) else {
                panic!("nothing caught at {at}");
            };
            assert_eq!(panic_message(&*payload), format!("at {at}"));
        }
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
        assert_eq!(
            read(|| resume(Caught::from(Box::new(WorkDropped) as Box<dyn std::any::Any + Send>))),
            Some(true)
        );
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
            let said = caught.map_err(|panicked| panicked.to_string());
            (said == Err("a panic on purpose".to_owned()), is_contained(), entry_contains())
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

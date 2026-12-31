//! What a panic on this thread is running under. Not about messages, and not
//! for applications: it is here because this is the one crate with no
//! dependencies that `rustnative_core` already has, so `rustnative_core::panic`
//! and `rustnative_interop::runtime::guard` can share one catch, and one mark
//! that core's panic hook reads, without interop taking core with it.
//! `rustnative_core::panic` documents what each of these means.

use std::any::Any;
use std::cell::Cell;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::OnceLock;

/// Who is told of a payload's own panic ([`report_with`]).
static REPORT: OnceLock<fn(&str)> = OnceLock::new();

/// Has `report` told the message of each panic that the drop of a [`Caught`]
/// ends, which only the panic hook knows of otherwise. Once: a later call
/// changes nothing.
pub fn report_with(report: fn(&str)) {
    REPORT.get_or_init(|| report);
}

thread_local! {
    /// How many containing catches this thread is inside.
    static CONTAINING: Cell<usize> = const { Cell::new(0) };
    /// Whether the innermost catch leaves the report to whoever receives
    /// the panic.
    static DEFERRING: Cell<bool> = const { Cell::new(false) };
    /// The innermost callback this thread is running ([`guarded`]), and
    /// whether the application's policy contains a panic there.
    static ENTRY: Cell<Option<(&'static str, Option<bool>)>> = const { Cell::new(None) };
    /// Whether the unwind on this thread is a cancellation's.
    static CANCELLING: Cell<bool> = const { Cell::new(false) };
}

/// A panic that was caught: what it was raised with, which it derefs to.
///
/// That is a value of whoever panicked (`std::panic::panic_any`), and its
/// drop can panic too. Dropped as the bare box that `std::panic::catch_unwind`
/// returns, it would throw that second panic at whoever caught the first,
/// and end the process where the thread unwinds already or the caller is not
/// Rust. So a `Caught` drops it in a catch of its own, whether the panic was
/// looked at or not; the second panic is reported like any other, by the panic
/// hook and to [`report_with`], and goes no further.
///
/// A `Caught` is itself `Any`: a function that takes the payload, such as
/// `rustnative_core::panic::panic_message`, is given `&*caught`. With
/// `&caught` it compiles too, and finds no message.
pub struct Caught(
    /// `None` once it was given away.
    Option<Box<dyn Any + Send>>,
);

impl Caught {
    /// Lets the panic go on ([`std::panic::resume_unwind`]).
    pub fn resume(self) -> ! {
        resume_unwind(self.into_payload())
    }

    /// The payload itself. From here on its drop is the caller's: it can
    /// panic, and nothing catches that any more.
    #[must_use]
    pub fn into_payload(mut self) -> Box<dyn Any + Send> {
        self.0.take().unwrap_or_else(|| Box::new(()))
    }
}

impl From<Box<dyn Any + Send>> for Caught {
    fn from(payload: Box<dyn Any + Send>) -> Self {
        Self(Some(payload))
    }
}

impl std::ops::Deref for Caught {
    type Target = dyn Any + Send;

    fn deref(&self) -> &Self::Target {
        self.0.as_deref().unwrap_or(&())
    }
}

impl Caught {
    fn text(&self) -> &str {
        let text = self.downcast_ref::<&str>().copied();
        let text = text.or_else(|| self.downcast_ref::<String>().map(String::as_str));
        text.unwrap_or("a payload that is no text")
    }
}

impl fmt::Debug for Caught {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Caught").field(&self.text()).finish()
    }
}

impl Drop for Caught {
    fn drop(&mut self) {
        let Some(payload) = self.0.take() else { return };
        if let Err(another) = catch(true, false, || drop(payload)) {
            if let Some(report) = REPORT.get() {
                std::mem::forget(catch(true, false, || report(another.text())));
            }
            // A payload whose drop panics with a payload: dropping that one
            // too could go on for good.
            std::mem::forget(another);
        }
    }
}

/// Runs `f`, catching a panic it raises, with this catch's own report mode:
/// a catch nested in another owns the report of a panic it catches.
///
/// # Errors
///
/// The panic, when `f` panicked.
pub fn catch<R>(contains: bool, deferred: bool, f: impl FnOnce() -> R) -> Result<R, Caught> {
    let outer = DEFERRING.with(|deferring| deferring.replace(deferred));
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
    DEFERRING.with(|deferring| deferring.set(outer));
    outcome.map_err(Caught::from)
}

/// Runs the body of a callback from outside Rust, named `entry`. Whether it
/// contains a panic is decided here alone, whatever catch is around it.
///
/// `policy` is what the application's panic policy says. `None` is for a
/// catch that contains a panic itself without having asked: a callback
/// nested in it goes by the decision around it, if there is one, or asks.
///
/// # Errors
///
/// The panic, when `f` panicked.
pub fn guarded<R>(
    entry: &'static str,
    policy: Option<bool>,
    f: impl FnOnce() -> R,
) -> Result<R, Caught> {
    let outer = ENTRY.with(Cell::get);
    let decided = policy.or_else(|| outer.and_then(|(_, decided)| decided));
    ENTRY.with(|current| current.set(Some((entry, decided))));
    let containing = CONTAINING.with(|depth| depth.replace(0));
    let outcome = catch(policy.unwrap_or(true), false, f);
    CONTAINING.with(|depth| depth.set(containing));
    ENTRY.with(|current| current.set(outer));
    outcome
}

/// Whether a panic raised on this thread now will be contained.
#[must_use]
pub fn is_contained() -> bool {
    !cfg!(panic = "abort") && CONTAINING.with(Cell::get) > 0
}

/// Whether a panic raised on this thread now is reported where it is
/// delivered.
#[must_use]
pub fn is_deferred() -> bool {
    !cfg!(panic = "abort") && DEFERRING.with(Cell::get)
}

/// The callback this thread is running, and whether the application's policy
/// contains a panic there: `None` when it has not been asked.
#[must_use]
pub fn entry() -> Option<(&'static str, Option<bool>)> {
    ENTRY.with(Cell::get)
}

/// Notes whether the unwind that begins, or has ended, is a cancellation's.
pub fn set_cancelling(cancelling: bool) {
    CANCELLING.with(|current| current.set(cancelling));
}

/// Whether this thread unwinds for a cancellation.
#[must_use]
pub fn is_cancelling() -> bool {
    std::thread::panicking() && CANCELLING.with(Cell::get)
}

#[cfg(test)]
mod tests {
    use std::panic::panic_any;

    use super::*;

    thread_local! {
        static DROPPED: Cell<usize> = const { Cell::new(0) };
        /// What [`report_with`]'s function was told on this thread.
        static TOLD: Cell<Option<String>> = const { Cell::new(None) };
        /// What [`Asks`] was answered.
        static ANSWERED: Cell<Option<bool>> = const { Cell::new(None) };
    }

    /// Asks in its drop whether the thread unwinds for a cancellation.
    struct Asks;

    impl Drop for Asks {
        fn drop(&mut self) {
            ANSWERED.set(Some(is_cancelling()));
        }
    }

    /// A payload whose drop panics, with one that does the same as often as
    /// it says.
    struct Bomb(usize);

    impl Drop for Bomb {
        fn drop(&mut self) {
            DROPPED.with(|dropped| dropped.set(dropped.get() + 1));
            assert!(self.0 > 0, "the payload's own drop");
            panic_any(Self(self.0 - 1));
        }
    }

    fn bomb(more: usize) -> Caught {
        let caught: Result<(), Caught> = catch(true, false, || panic_any(Bomb(more)));
        caught.expect_err("it panicked")
    }

    #[test]
    fn a_caught_panic_can_be_dropped_whatever_its_payload_does() {
        drop(bomb(0));
        assert_eq!(DROPPED.take(), 1);
        drop(bomb(1));
        assert_eq!(DROPPED.take(), 1, "the payload of the second panic is let go of");
        assert!(!is_contained());
    }

    #[test]
    fn a_caught_panic_can_be_dropped_while_another_unwinds() {
        struct Catches;
        impl Drop for Catches {
            fn drop(&mut self) {
                drop(bomb(0));
            }
        }
        let outer = catch(true, false, || {
            let _catches = Catches;
            panic!("the first one");
        });
        assert_eq!(
            outer.err().and_then(|caught| caught.downcast_ref().copied()),
            Some("the first one")
        );
        assert_eq!(DROPPED.take(), 1);
    }

    #[test]
    fn a_caught_panic_goes_on_as_it_was() {
        let caught: Result<(), Caught> = catch(false, false, || panic_any(7_u8));
        let caught = caught.expect_err("it panicked");
        assert!(caught.is::<u8>());
        let again: Result<(), Caught> = catch(false, false, || caught.resume());
        let again = again.expect_err("it goes on");
        assert_eq!(again.into_payload().downcast_ref(), Some(&7_u8));
    }

    #[test]
    fn a_caught_panic_shows_its_text() {
        let text = |caught: Result<(), Caught>| format!("{:?}", caught.unwrap_err());
        assert_eq!(text(catch(true, false, || panic!("plain"))), "Caught(\"plain\")");
        assert_eq!(text(catch(true, false, || panic!("{} text", 1))), "Caught(\"1 text\")");
        assert_eq!(
            text(catch(true, false, || panic_any(7_u8))),
            "Caught(\"a payload that is no text\")"
        );
    }

    #[test]
    fn a_payloads_own_panic_is_told_to_the_report() {
        report_with(|text| TOLD.set(Some(text.to_owned())));
        report_with(|_| TOLD.set(Some("a second report".to_owned())));
        drop(bomb(0));
        assert_eq!(TOLD.take().as_deref(), Some("the payload's own drop"));
    }

    #[test]
    fn a_thread_knows_what_it_is_running_under() {
        let here = || (is_contained(), is_deferred(), entry());
        let caught = |contains, deferred| catch(contains, deferred, here).expect("no panic");
        assert_eq!(here(), (false, false, None));
        assert_eq!(caught(true, false), (true, false, None));
        assert_eq!(caught(false, true), (false, true, None));
        // The innermost decides, and what it asked nobody the one around it.
        let inner = || guarded("inner", None, here).expect("no panic");
        assert_eq!(inner(), (true, false, Some(("inner", None))));
        for policy in [true, false] {
            let outer = guarded("outer", Some(policy), || (here(), inner())).expect("no panic");
            assert_eq!(outer.0, (policy, false, Some(("outer", Some(policy)))));
            assert_eq!(outer.1, (true, false, Some(("inner", Some(policy)))));
        }
        assert_eq!(here(), (false, false, None));
    }

    #[test]
    fn a_cancellation_is_one_only_while_it_unwinds() {
        let asked_in_a_panic = |cancelling| {
            let caught: Result<(), Caught> = catch(true, false, || {
                let _asks = Asks;
                set_cancelling(cancelling);
                panic!("on the way out");
            });
            assert!(caught.is_err() && !is_cancelling());
            ANSWERED.take()
        };
        assert_eq!(asked_in_a_panic(true), Some(true));
        assert_eq!(asked_in_a_panic(false), Some(false));
        // One that never came to unwind is over with the next catch.
        set_cancelling(true);
        assert!(!is_cancelling());
        assert!(catch(true, false, || ()).is_ok());
        let _ended = catch_unwind(|| {
            let _asks = Asks;
            panic!("another");
        });
        assert_eq!(ANSWERED.take(), Some(false));
    }
}

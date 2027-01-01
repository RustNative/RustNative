//! Explicit classification of Win32 return values.
//!
//! Almost every Win32 function returns something, and almost none of those
//! returns mean the same thing. Before this module existed, this backend
//! made the "does this return value matter?" decision *implicitly*, by
//! either writing `if unsafe { Foo(..) } == 0 { return Err(..) }` or by
//! discarding the value with no statement of why — and a discarded value
//! reads identically whether the author decided the failure is
//! unreportable, decided the return isn't a status code at all, or simply
//! never considered it. That ambiguity is the standards audit's P2.31
//! finding ("several Win32 return values are ignored ... each ignored
//! result should be deliberate").
//!
//! The four functions here are the vocabulary that makes the decision
//! explicit at the call site. They are deliberately *not* a safety
//! abstraction — every one of them takes an already-evaluated value, so
//! the `unsafe` call itself still stands, with its own `SAFETY` comment,
//! next to the classification.
//!
//! | Wrapper | Meaning |
//! |---|---|
//! | [`must_succeed`] | Failure is a real error the caller must propagate. |
//! | [`best_effort`] | Failure is survivable; the UI degrades but stays correct. |
//! | [`informational`] | The return is data (a previous value, a count), not a status. |
//! | [`ignored_by_contract`] | Microsoft documents the return as meaningless in this call's context. |

use std::collections::BTreeSet;
use std::sync::Mutex;

use crate::Error;

/// The call must succeed: a failure is a genuine error and is converted
/// into [`Error::windows_api`] (which snapshots `GetLastError` on the
/// calling thread, so this must be invoked immediately after the failing
/// call, before anything else can overwrite the thread-local code).
///
/// `succeeded` is the caller's own reading of the API's documented success
/// condition — `!handle.is_null()`, `result != 0`, `hresult >= 0`, and so
/// on — because that condition differs per function and is not something
/// this helper can infer from a bare integer.
pub(crate) fn must_succeed(succeeded: bool, operation: &'static str) -> Result<(), Error> {
    if succeeded { Ok(()) } else { Err(Error::windows_api(operation)) }
}

/// The call is expected to succeed, but a failure is survivable: the UI
/// degrades (a control does not repaint, a style is not applied) without
/// becoming *incorrect*, and there is a good reason not to fail the whole
/// operation around it.
///
/// The same in every build (L6-F29): a failure is said once for each call
/// site in the error log, and the application goes on. It used to be a
/// `debug_assert!`, which ended a development run over a full disk and,
/// inside a COM method, the process. This crate's own tests still fail over
/// one: the harness asks for [`failures`] when it is dropped. `reason` is
/// why this particular call is survivable.
#[track_caller]
pub(crate) fn best_effort(succeeded: bool, operation: &'static str, reason: &'static str) {
    if !succeeded {
        failed(operation, reason, std::panic::Location::caller());
    }
}

#[cold]
fn failed(operation: &str, reason: &str, site: &'static std::panic::Location<'static>) {
    static SAID: Mutex<BTreeSet<&std::panic::Location<'static>>> = Mutex::new(BTreeSet::new());
    let error = std::io::Error::last_os_error();
    #[cfg(test)]
    FAILURES.with(|failures| failures.borrow_mut().push(format!("{operation}: {error} ({site})")));
    if SAID.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(site) {
        rustnative_core::log::error(&format!(
            "rustnative: Win32 {operation} failed ({error}); {reason} ({site})"
        ));
    }
}

/// Writes `line` to the error log, of a failure that its caller tells no more
/// than it should. Tests have it from [`failures`] as well.
pub(crate) fn tell(line: &str) {
    #[cfg(test)]
    FAILURES.with(|failures| failures.borrow_mut().push(line.to_owned()));
    rustnative_core::log::error(line);
}

#[cfg(test)]
thread_local! {
    static FAILURES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What failed on this thread's best-effort paths since the last call.
#[cfg(test)]
pub(crate) fn failures() -> Vec<String> {
    FAILURES.with(std::cell::RefCell::take)
}

/// The return value is *data*, not a status code — a previously set value,
/// a count, a handle the caller does not adopt — and this call site has no
/// use for it.
///
/// Naming it is what distinguishes "read and deliberately unused" from
/// "never looked at". Common examples in this crate are
/// `SetWindowLongPtrW` (returns the *previous* value) and `SendMessageW`
/// for messages documented to return nothing meaningful.
#[inline]
pub(crate) fn informational<T>(value: T) {
    drop(value);
}

/// Microsoft's documentation states the return value carries no meaning
/// for this call's specific context, so there is nothing to check.
///
/// The canonical example is `ShowWindow`, whose return reports the
/// window's *previous* visibility rather than whether the call worked, so
/// treating it as a status code would be actively wrong.
#[inline]
pub(crate) fn ignored_by_contract<T>(value: T) {
    drop(value);
}

#[cfg(test)]
mod tests {
    // L6-F29: it ended a debug build and not a release one.
    #[test]
    fn a_best_effort_that_fails_is_recorded_and_survived() {
        super::failures();
        super::best_effort(true, "A", "never said");
        for _ in 0..2 {
            super::best_effort(false, "B", "said once");
        }
        let failures = super::failures();
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(failures.iter().all(|failure| failure.starts_with("B: ")), "{failures:?}");
        assert!(super::failures().is_empty(), "taken");
    }
}

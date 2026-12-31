//! Skips that CI makes fatal (L11-F2). A test that needs part of a desktop
//! session (a session bus, a keyring daemon, generated locales, a private X
//! server) skips where the machine lacks it; the CI jobs that provide all of
//! them set `RUSTNATIVE_SESSION_REQUIRED`, so a runner image that lost one
//! fails the test instead of passing it unrun.

use std::cell::RefCell;

/// Prints why the calling test is skipped.
///
/// # Panics
///
/// `RUSTNATIVE_SESSION_REQUIRED` is set.
pub(crate) fn skip(reason: &str) {
    may_skip(reason, std::env::var_os("RUSTNATIVE_SESSION_REQUIRED").is_some());
    say(reason);
}

/// Whether the calling test may write the clipboard of its display; if not,
/// says that it, or the part of it that would, is skipped. On a person's own
/// desktop the clipboard is theirs.
///
/// # Panics
///
/// As [`skip`].
pub(crate) fn clipboard_or_skip() -> bool {
    let may = std::env::var("RUSTNATIVE_CLIPBOARD_TESTS").as_deref() == Ok("1");
    if !may {
        skip(
            "it overwrites the display's clipboard, so it runs only with \
             RUSTNATIVE_CLIPBOARD_TESTS=1 (tools/linux-session.sh sets it for a server of its own)",
        );
    }
    may
}

/// Fails where no skip is allowed. It says nothing itself: the gate takes
/// each line of a skip for a test that did not run.
fn may_skip(reason: &str, required: bool) {
    assert!(!required, "the session is required (RUSTNATIVE_SESSION_REQUIRED), but {reason}");
}

/// Says that the calling test, or a part of it, was skipped, also in a run
/// that shows no output of the tests that pass: the gate names each at its
/// end (`tools/gate/instruments.sh`).
pub(crate) fn say(reason: &str) {
    use std::io::Write as _;
    // At once: the test harness writes between the pieces of a `writeln!`, and
    // the gate finds only a whole line.
    let line = format!("\nskipped {}: {reason}\n", test());
    let said = std::io::stderr().write_all(line.as_bytes());
    assert!(said.is_ok(), "stderr takes a line");
}

thread_local! {
    /// The test this thread works for, where it is not the test's own.
    static WORKS_FOR: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The name of the calling test: that of its thread, or the one given to
/// [`on_behalf_of`].
pub(crate) fn test() -> String {
    let other = WORKS_FOR.with_borrow(Clone::clone);
    other.unwrap_or_else(|| std::thread::current().name().unwrap_or("a test").to_owned())
}

/// Runs `body` on a thread that several tests share, for `test`.
pub(crate) fn on_behalf_of<R>(test: String, body: impl FnOnce() -> R) -> R {
    /// Also where `body` panics.
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            WORKS_FOR.set(None);
        }
    }
    WORKS_FOR.set(Some(test));
    let _done = Done;
    body()
}

#[cfg(test)]
mod tests {
    use super::{may_skip, on_behalf_of, test};

    #[test]
    fn a_shared_thread_has_the_name_of_the_test_it_works_for() {
        let shared = std::thread::Builder::new().name("shared".to_owned());
        let worker = shared.spawn(|| {
            let during = on_behalf_of("a_test".to_owned(), test);
            let panicked = std::panic::catch_unwind(|| {
                on_behalf_of("another".to_owned(), || std::panic::resume_unwind(Box::new(())))
            });
            (during, panicked.is_err(), test())
        });
        let names = worker.expect("a thread").join().expect("it ends");
        assert_eq!(names, ("a_test".to_owned(), true, "shared".to_owned()));
    }

    #[test]
    #[should_panic(expected = "the session is required")]
    fn a_required_session_that_is_missing_fails_instead_of_skipping() {
        may_skip("no session bus", true);
    }

    #[test]
    fn a_missing_session_skips_when_not_required() {
        may_skip("no session bus", false);
    }
}

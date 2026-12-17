//! Skips that CI makes fatal (L11-F2). A test that needs part of a desktop
//! session (a session bus, a keyring daemon, generated locales, a private X
//! server) skips where the machine lacks it; the CI jobs that provide all of
//! them set `RUSTNATIVE_SESSION_REQUIRED`, so a runner image that lost one
//! fails the test instead of passing it unrun.

/// Prints why the calling test is skipped.
///
/// # Panics
///
/// `RUSTNATIVE_SESSION_REQUIRED` is set.
pub(crate) fn skip(reason: &str) {
    skip_unless(reason, std::env::var_os("RUSTNATIVE_SESSION_REQUIRED").is_some());
}

fn skip_unless(reason: &str, required: bool) {
    assert!(!required, "the session is required (RUSTNATIVE_SESSION_REQUIRED), but {reason}");
    eprintln!("skipped: {reason}");
}

#[cfg(test)]
mod tests {
    use super::skip_unless;

    #[test]
    #[should_panic(expected = "the session is required")]
    fn a_required_session_that_is_missing_fails_instead_of_skipping() {
        skip_unless("no session bus", true);
    }

    #[test]
    fn a_missing_session_skips_when_not_required() {
        skip_unless("no session bus", false);
    }
}

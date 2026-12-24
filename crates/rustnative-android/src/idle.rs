//! The idle pass, split from the JNI registry (S2) and built without the
//! Android `cfg` so its tests run on the host.

use crate::Error;

/// One idle pass over `windows` (S2): every window's resume is reported
/// before any is pumped, and if a pump unwinds or fails, `ask_again` asks
/// for the next idle callback, so the windows not yet pumped are not left
/// waiting for a wake of their own.
pub(crate) fn idle_pass<S, W: Copy>(
    state: &mut S,
    windows: &[W],
    mut report: impl FnMut(&mut S, W),
    mut pump: impl FnMut(&mut S, W) -> Result<(), Error>,
    ask_again: impl FnOnce(),
) -> Result<(), Error> {
    /// Calls the closure it holds when dropped holding one.
    struct AskAgain<F: FnOnce()>(Option<F>);
    impl<F: FnOnce()> Drop for AskAgain<F> {
        fn drop(&mut self) {
            if let Some(ask) = self.0.take() {
                ask();
            }
        }
    }
    for &window in windows {
        report(state, window);
    }
    let mut again = AskAgain(Some(ask_again));
    for &window in windows {
        pump(state, window)?;
    }
    // Every window was pumped: whatever is still ready asked for itself.
    again.0 = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::idle_pass;

    /// S2: a window's pump that unwinds leaves every window reported and
    /// the next idle callback asked for, so the window after it is pumped.
    #[test]
    fn an_idle_pass_that_unwinds_reports_every_window_and_asks_again() {
        let mut log: Vec<String> = Vec::new();
        let asked = std::cell::Cell::new(false);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            idle_pass(
                &mut log,
                &[1, 2],
                |log: &mut Vec<String>, window: i32| log.push(format!("report {window}")),
                |log: &mut Vec<String>, window: i32| {
                    log.push(format!("pump {window}"));
                    assert!(window != 1, "window 1's render panicked");
                    Ok(())
                },
                || asked.set(true),
            )
        }));
        assert!(unwound.is_err(), "the pump unwound");
        assert_eq!(log, ["report 1", "report 2", "pump 1"]);
        assert!(asked.get(), "the next idle callback was asked for");
    }

    /// A pass that pumps every window leaves the asking to the pumps.
    #[test]
    fn an_idle_pass_that_finishes_does_not_ask_again() {
        let mut log: Vec<String> = Vec::new();
        let asked = std::cell::Cell::new(false);
        let result = idle_pass(
            &mut log,
            &[1, 2],
            |log: &mut Vec<String>, window: i32| log.push(format!("report {window}")),
            |log: &mut Vec<String>, window: i32| {
                log.push(format!("pump {window}"));
                Ok(())
            },
            || asked.set(true),
        );
        assert!(result.is_ok());
        assert_eq!(log, ["report 1", "report 2", "pump 1", "pump 2"]);
        assert!(!asked.get(), "no extra idle callback");
    }
}

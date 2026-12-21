//! Where a backend's conformance driver cannot reach an input category yet
//! (L4-F8): each gap is a row here, and the same row in
//! `docs/conformance/divergences.md` (the `divergences` test keeps the two
//! equal).
//!
//! A suite whose driver answers [`crate::host::Unsupported`] stops — with a
//! line on standard error — only when its gap is declared here; an
//! undeclared gap fails the suite. A suite that runs to the end on a backend
//! whose gap is still declared fails too, so the table cannot keep claiming
//! a gap that has closed.

/// One declared gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    /// The backend, as its [`crate::host::ConformanceHost::name`] answers.
    pub backend: &'static str,
    /// The suite in [`crate::suites`] that cannot run there.
    pub suite: &'static str,
    /// Why, and what would close it.
    pub reason: &'static str,
}

/// Every declared gap, by backend and then suite.
pub const GAPS: &[Gap] = &[
    Gap {
        backend: "android",
        suite: "a_close_request_reaches_the_root",
        reason: "the device harness has no way to finish the activity as the system's back or recents gesture does",
    },
    Gap {
        backend: "android",
        suite: "a_composition_commits_into_the_field",
        reason: "the device harness cannot drive the system input method; it needs an InputConnection driver",
    },
    Gap {
        backend: "android",
        suite: "a_drag_reports_its_movement",
        reason: "the device harness injects no MotionEvent sequences yet",
    },
    Gap {
        backend: "android",
        suite: "a_lifecycle_change_reaches_the_root",
        reason: "the device harness cannot move the activity through onPause and onResume",
    },
    Gap {
        backend: "android",
        suite: "a_paste_inserts_into_the_field",
        reason: "the device harness does not drive the system clipboard",
    },
    Gap {
        backend: "android",
        suite: "a_resize_reaches_the_window_width",
        reason: "the device harness cannot resize the activity's window (multi-window needs the system)",
    },
    Gap {
        backend: "android",
        suite: "a_shortcut_reaches_its_command_before_the_focused_field",
        reason: "the device harness injects no KeyEvents yet",
    },
    Gap {
        backend: "android",
        suite: "an_accessibility_invoke_reaches_the_node",
        reason: "the device harness does not call performAccessibilityAction yet",
    },
    Gap {
        backend: "android",
        suite: "hovering_enters_the_node",
        reason: "the device harness injects no hover MotionEvents yet",
    },
    Gap {
        backend: "android",
        suite: "tab_moves_focus_in_order",
        reason: "the device harness injects no KeyEvents yet",
    },
    Gap {
        backend: "linux",
        suite: "a_close_request_reaches_the_root",
        reason: "the GTK harness does not emit close-request on the window yet",
    },
    Gap {
        backend: "linux",
        suite: "a_composition_commits_into_the_field",
        reason: "the GTK harness cannot drive a GtkIMContext",
    },
    Gap {
        backend: "linux",
        suite: "a_drag_reports_its_movement",
        reason: "the GTK harness synthesizes no GdkEvents (GTK 4 offers no public way to inject them)",
    },
    Gap {
        backend: "linux",
        suite: "a_lifecycle_change_reaches_the_root",
        reason: "a desktop session raises no suspend or resume a harness can trigger",
    },
    Gap {
        backend: "linux",
        suite: "a_paste_inserts_into_the_field",
        reason: "the GTK harness does not drive the display server's clipboard",
    },
    Gap {
        backend: "linux",
        suite: "a_resize_reaches_the_window_width",
        reason: "the GTK harness does not resize its window under a display server yet",
    },
    Gap {
        backend: "linux",
        suite: "a_shortcut_reaches_its_command_before_the_focused_field",
        reason: "the GTK harness synthesizes no key events (GTK 4 offers no public way to inject them)",
    },
    Gap {
        backend: "linux",
        suite: "an_accessibility_invoke_reaches_the_node",
        reason: "the GTK harness does not drive AT-SPI actions yet",
    },
    Gap {
        backend: "linux",
        suite: "hovering_enters_the_node",
        reason: "the GTK harness synthesizes no motion events (GTK 4 offers no public way to inject them)",
    },
    Gap {
        backend: "linux",
        suite: "tab_moves_focus_in_order",
        reason: "the GTK harness synthesizes no key events (GTK 4 offers no public way to inject them)",
    },
    Gap {
        backend: "terminal",
        suite: "a_close_request_reaches_the_root",
        reason: "a terminal window's close button hangs up the session (SIGHUP), which ends the process rather than asking",
    },
    Gap {
        backend: "terminal",
        suite: "a_composition_commits_into_the_field",
        reason: "a terminal's input method composes outside the application and sends only committed text",
    },
    Gap {
        backend: "terminal",
        suite: "a_lifecycle_change_reaches_the_root",
        reason: "the synthetic terminal raises no lifecycle transition for job control yet",
    },
    Gap {
        backend: "terminal",
        suite: "an_accessibility_invoke_reaches_the_node",
        reason: "a terminal exposes no accessibility tree to assistive technology",
    },
    Gap {
        backend: "windows",
        suite: "a_composition_commits_into_the_field",
        reason: "the native harness cannot drive an IME composition (WM_IME_* needs a real input context)",
    },
    Gap {
        backend: "windows",
        suite: "a_drag_reports_its_movement",
        reason: "the native harness posts no mouse button and move sequences yet",
    },
    Gap {
        backend: "windows",
        suite: "a_lifecycle_change_reaches_the_root",
        reason: "the native harness cannot raise a suspend or resume (WM_POWERBROADCAST) yet",
    },
    Gap {
        backend: "windows",
        suite: "a_paste_inserts_into_the_field",
        reason: "the native harness does not drive the system clipboard (WM_PASTE needs clipboard ownership)",
    },
    Gap {
        backend: "windows",
        suite: "a_resize_reaches_the_window_width",
        reason: "the native harness does not resize its window yet",
    },
    Gap {
        backend: "windows",
        suite: "an_accessibility_invoke_reaches_the_node",
        reason: "the native harness does not call UI Automation's Invoke pattern yet",
    },
    Gap {
        backend: "windows",
        suite: "hovering_enters_the_node",
        reason: "the native harness posts no WM_MOUSEMOVE yet",
    },
];

/// Whether `suite` is declared as a gap on `backend`.
#[must_use]
pub fn declared(backend: &str, suite: &str) -> bool {
    GAPS.iter().any(|gap| gap.backend == backend && gap.suite == suite)
}

/// A suite's driver answered [`crate::host::Unsupported`] on `backend`.
///
/// # Panics
///
/// The gap is not declared in [`GAPS`].
pub(crate) fn unreachable(backend: &str, suite: &str) {
    assert!(
        declared(backend, suite),
        "{backend}: the driver cannot run `{suite}`, and that gap is not declared in \
         rustnative_conformance::gaps (and docs/conformance/divergences.md)"
    );
    eprintln!("{backend}: `{suite}` not run: a declared driver gap");
}

/// A suite ran to the end on `backend`.
///
/// # Panics
///
/// Its gap is still declared in [`GAPS`].
pub(crate) fn reached(backend: &str, suite: &str) {
    assert!(
        !declared(backend, suite),
        "{backend}: `{suite}` ran, but rustnative_conformance::gaps still declares it a gap: \
         remove the row (and its line in docs/conformance/divergences.md)"
    );
}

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

/// Why a backend's driver cannot reach a category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The platform offers no way to drive it from a test: what the
    /// backend's users do there cannot be reproduced by a harness.
    Platform,
    /// The harness could drive it and does not yet: work owed, counted by
    /// [`UNWRITTEN`] so the number can only fall.
    Unwritten,
}

/// One declared gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    /// The backend, as its [`crate::host::ConformanceHost::name`] answers.
    pub backend: &'static str,
    /// The suite in [`crate::suites`] that cannot run there.
    pub suite: &'static str,
    /// Whether the platform or the harness is the obstacle.
    pub kind: Kind,
    /// Why, and what would close it.
    pub reason: &'static str,
}

/// How many gaps are [`Kind::Unwritten`]: `tests/divergences.rs` fails when
/// the table holds a different number, so closing one lowers this and
/// opening one is a visible change to it (U38 fix round 1).
pub const UNWRITTEN: usize = 4;

/// Every declared gap, by backend and then suite.
pub const GAPS: &[Gap] = &[
    Gap {
        backend: "android",
        suite: "a_close_request_reaches_the_root",
        kind: Kind::Platform,
        reason: "Android does not ask an activity before it finishes; the system's back is the navigation command (`BACK`), not a close request",
    },
    Gap {
        backend: "android",
        suite: "a_resize_reaches_the_window_width",
        kind: Kind::Platform,
        reason: "an activity's window takes the size the system gives it; only the system's multi-window mode resizes it",
    },
    Gap {
        backend: "linux",
        suite: "a_composition_commits_into_the_field",
        kind: Kind::Unwritten,
        reason: "the field is a GtkEntry, whose input-method context is private to its GtkText; driving it needs a test input-method module loaded through GTK_IM_MODULE",
    },
    Gap {
        backend: "linux",
        suite: "a_paste_inserts_into_the_field",
        kind: Kind::Unwritten,
        reason: "a paste reads the display's clipboard, which under WSLg is the Windows session's; it needs the private X server (RUSTNATIVE_PRIVATE_X) as a condition the gap table can express",
    },
    Gap {
        backend: "linux",
        suite: "a_resize_reaches_the_window_width",
        kind: Kind::Unwritten,
        reason: "GTK 4 has no call to resize a mapped window; it needs the X server driven directly (xdotool under the private X server), as a condition the gap table can express",
    },
    Gap {
        backend: "terminal",
        suite: "a_close_request_reaches_the_root",
        kind: Kind::Platform,
        reason: "a terminal window's close button hangs up the session (SIGHUP), which ends the process rather than asking",
    },
    Gap {
        backend: "terminal",
        suite: "a_composition_commits_into_the_field",
        kind: Kind::Platform,
        reason: "a terminal's input method composes outside the application and sends only committed text",
    },
    Gap {
        backend: "terminal",
        suite: "an_accessibility_invoke_reaches_the_node",
        kind: Kind::Platform,
        reason: "a terminal exposes no accessibility tree to assistive technology",
    },
    Gap {
        backend: "windows",
        suite: "a_composition_commits_into_the_field",
        kind: Kind::Platform,
        reason: "an IME composition needs an installed input method, which the test machine need not have; WM_IME_COMPOSITION carries no text of its own",
    },
    Gap {
        backend: "windows",
        suite: "a_paste_inserts_into_the_field",
        kind: Kind::Unwritten,
        reason: "WM_PASTE reads the system clipboard, which is the session's; the harness must save every format on it and put them back, or own a clipboard of its own",
    },
    Gap {
        backend: "windows",
        suite: "hovering_enters_the_node",
        kind: Kind::Platform,
        reason: "Windows decides hover from where the real cursor is (WM_MOUSELEAVE tracking), which an unattended test does not own; native_pointer_hover_follows_the_real_cursor covers it on an interactive desktop",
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

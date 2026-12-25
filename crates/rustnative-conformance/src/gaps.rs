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
    /// The harness could drive it and does not yet: work owed, with a line
    /// in OWED.md saying what the driver needs.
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

/// Every declared gap, by backend and then suite.
///
/// `tests/divergences.rs` pins the whole table, kinds included, so a new
/// gap of either kind, or a row moved from one kind to the other, is a
/// visible change to that test (U38 re-review 1, R2).
pub const GAPS: &[Gap] = &[
    Gap {
        backend: "android",
        suite: "a_close_request_reaches_the_root",
        kind: Kind::Platform,
        reason: "Android does not ask an activity before it finishes; the system's back is the navigation command (`BACK`), not a close request",
    },
    Gap {
        backend: "android",
        suite: "a_drag_reports_its_movement",
        kind: Kind::Unwritten,
        reason: "the driver must enter through RnPointer: a mouse MotionEvent (SOURCE_MOUSE) dispatched to the activity's window, not the pointer route below it; unverified until a device run",
    },
    Gap {
        backend: "android",
        suite: "a_lifecycle_change_reaches_the_root",
        kind: Kind::Unwritten,
        reason: "the driver must enter through RnActivity's onPause and onResume, which only the system calls; it needs the activity paused and resumed from outside (`am` from the device-test host)",
    },
    Gap {
        backend: "android",
        suite: "a_resize_reaches_the_window_width",
        kind: Kind::Unwritten,
        reason: "RnLayout.onSizeChanged reports every size change, so laying the root out at another size, or rotating the activity, drives it; the driver is not written",
    },
    Gap {
        backend: "android",
        suite: "hovering_enters_the_node",
        kind: Kind::Unwritten,
        reason: "the driver must enter through RnPointer: an ACTION_HOVER_MOVE MotionEvent (SOURCE_MOUSE) through dispatchGenericMotionEvent, not the pointer route below it; unverified until a device run",
    },
    Gap {
        backend: "linux",
        suite: "a_composition_commits_into_the_field",
        kind: Kind::Unwritten,
        reason: "the field is a GtkEntry, whose input-method context is private to its GtkText; driving it needs a test input-method module loaded through GTK_IM_MODULE",
    },
    Gap {
        backend: "linux",
        suite: "a_lifecycle_change_reaches_the_root",
        kind: Kind::Unwritten,
        reason: "logind's PrepareForSleep arrives on the system bus; the driver must emit it there (a private system bus with a logind stand-in), not call the handler below it",
    },
    Gap {
        backend: "linux",
        suite: "a_paste_inserts_into_the_field",
        kind: Kind::Unwritten,
        reason: "the suites run on the private X server, whose clipboard the test can own; the driver must own the CLIPBOARD selection and send Ctrl+V through XTest, and is not written",
    },
    Gap {
        backend: "linux",
        suite: "a_resize_reaches_the_window_width",
        kind: Kind::Unwritten,
        reason: "GTK 4 has no call to resize a mapped window; the driver must resize the X window itself (xdotool windowsize on the private X server), and is not written",
    },
    Gap {
        backend: "terminal",
        suite: "a_composition_commits_into_the_field",
        kind: Kind::Platform,
        reason: "a terminal's input method composes outside the application and sends only committed text",
    },
    Gap {
        backend: "terminal",
        suite: "a_focus_move_commits_what_was_composed",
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
        backend: "terminal",
        suite: "animation_frames_render_nothing",
        kind: Kind::Platform,
        reason: "the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there",
    },
    Gap {
        backend: "terminal",
        suite: "composed_text_arrives_once",
        kind: Kind::Platform,
        reason: "a terminal's input method composes outside the application and sends only committed text",
    },
    Gap {
        backend: "terminal",
        suite: "reduced_motion_arrives_at_once",
        kind: Kind::Platform,
        reason: "the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there",
    },
    Gap {
        backend: "terminal",
        suite: "reduced_motion_ends_what_is_moving",
        kind: Kind::Platform,
        reason: "the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there",
    },
    Gap {
        backend: "windows",
        suite: "a_composition_commits_into_the_field",
        kind: Kind::Unwritten,
        reason: "an IME composition needs an input method installed for the test (a text-services test IME); WM_IME_COMPOSITION carries no text of its own",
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
        kind: Kind::Unwritten,
        reason: "Windows decides hover from where the real cursor is (WM_MOUSELEAVE tracking); a driver must move it with SendInput, which needs an interactive desktop the test owns; native_pointer_hover_follows_the_real_cursor covers it there",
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

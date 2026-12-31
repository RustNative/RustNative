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

use crate::host::Means;
use crate::suites::read_only::Kind as Control;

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
        suite: "a_composition_commits_into_the_field",
        kind: Kind::Platform,
        reason: "an Android keyboard composes every word it types, and the field reports each step as its text (`TextWatcher`): holding the change back until the commit would keep live text from the component",
    },
    Gap {
        backend: "android",
        suite: "a_held_enter_or_space_acts_once",
        kind: Kind::Unwritten,
        reason: "the driver has no `hold`: press the key with `RnActivity`'s own events, whose `getRepeatCount` counts the repeats, as `strike` in `device_tests/input.rs` does",
    },
    Gap {
        backend: "android",
        suite: "a_key_that_is_held_down_says_so",
        kind: Kind::Unwritten,
        reason: "the driver has no `hold` (`a_held_enter_or_space_acts_once`)",
    },
    Gap {
        backend: "android",
        suite: "an_arrow_key_follows_what_its_component_did",
        kind: Kind::Platform,
        reason: "Android moves the focus itself, by place and without choosing, among radio buttons as among any views (`arrows_choose_among_radio_buttons`)",
    },
    Gap {
        backend: "android",
        suite: "arrows_choose_among_radio_buttons",
        kind: Kind::Platform,
        reason: "Android moves the focus itself, by place and without choosing, among radio buttons as among any views (its own `RadioGroup` does too), and chooses with Enter or a tap",
    },
    Gap {
        backend: "android",
        suite: "arrows_go_along_tabs_and_tools",
        kind: Kind::Platform,
        reason: "Android moves the focus itself, by place and without choosing, among the buttons of a bar as among any views, each a stop of Tab (`arrows_choose_among_radio_buttons`)",
    },
    Gap {
        backend: "android",
        suite: "arrows_stay_among_the_rows_in_view",
        kind: Kind::Platform,
        reason: "Android moves the focus itself, by place and without choosing, among radio buttons as among any views (`arrows_choose_among_radio_buttons`)",
    },
    Gap {
        backend: "linux",
        suite: "a_held_enter_or_space_acts_once",
        kind: Kind::Unwritten,
        reason: "the driver has no `hold`: keep the key down with `xdotool keydown` until the X server has repeated it three times",
    },
    Gap {
        backend: "linux",
        suite: "a_key_that_is_held_down_says_so",
        kind: Kind::Unwritten,
        reason: "the driver has no `hold` (`a_held_enter_or_space_acts_once`)",
    },
    Gap {
        backend: "terminal",
        suite: "a_composition_commits_into_the_field",
        kind: Kind::Platform,
        reason: "a terminal's input method composes outside the application and sends only committed text",
    },
    Gap {
        backend: "terminal",
        suite: "a_disabled_or_hidden_node_takes_no_accessibility_action",
        kind: Kind::Platform,
        reason: "a terminal exposes no accessibility tree to assistive technology",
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
        suite: "assistive_technology_is_told_what_is_read_only",
        kind: Kind::Platform,
        reason: "a terminal exposes no accessibility tree to assistive technology",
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
        suite: "a_held_enter_or_space_acts_once",
        kind: Kind::Unwritten,
        reason: "the driver has no `hold`: send `WM_KEYDOWN` again with bit 30 of `lParam` set, as Windows does for a key that is held down",
    },
    Gap {
        backend: "windows",
        suite: "a_key_that_is_held_down_says_so",
        kind: Kind::Unwritten,
        reason: "the driver has no `hold` (`a_held_enter_or_space_acts_once`)",
    },
];

/// One step of the reference session
/// ([`crate::suites::the_reference_session_leaves_the_same_trace`]) at which a
/// backend lets the component hear something else than headless: by design, or
/// until it is mended where the reason says that it is owed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Difference {
    /// The backend, as its [`crate::host::ConformanceHost::name`] answers.
    pub backend: &'static str,
    /// The step, by its name in the script.
    pub step: &'static str,
    /// What the component hears there, line by line.
    pub heard: &'static [&'static str],
    /// How often it renders there.
    pub renders: u32,
    /// Why the host does so.
    pub reason: &'static str,
}

/// Every declared difference of the reference session, by backend and then in
/// the script's order. Mirrored by `docs/conformance/divergences.md` and
/// pinned by `tests/divergences.rs`, as [`GAPS`] is.
pub const DIFFERENCES: &[Difference] = &[
    Difference {
        backend: "android",
        step: "cancel",
        heard: &["Click cancel"],
        renders: 1,
        reason: "a tap or a mouse click gives a button no focus on Android, so what had it keeps it and the component hears the click alone",
    },
    Difference {
        backend: "android",
        step: "save",
        heard: &["Click save"],
        renders: 1,
        reason: "a tap or a mouse click gives a button no focus on Android, so what had it keeps it and the component hears the click alone",
    },
    Difference {
        backend: "linux",
        step: "tab to the name",
        heard: &[],
        renders: 0,
        reason: "every tab of the strip is a button of its own and a stop of Tab; on the other hosts the strip is one stop (owed: OWED.md)",
    },
    Difference {
        backend: "linux",
        step: "type the name",
        heard: &[
            "FocusLost sections",
            "FocusGained name-input",
            "TextChanged name-input A",
            "TextChanged name-input Al",
        ],
        renders: 4,
        reason: "the field gets the keyboard only now, as Tab was still among the tabs before (owed: OWED.md)",
    },
    Difference {
        backend: "terminal",
        step: "type the name",
        heard: &[
            "KeyDown name-input Character('A')",
            "TextChanged name-input A",
            "KeyUp name-input Character('A')",
            "KeyDown name-input Character('l')",
            "TextChanged name-input Al",
            "KeyUp name-input Character('l')",
        ],
        renders: 6,
        reason: "the terminal's driver types with keys, which are told beside the text; the other drivers put the text into the field without its keys",
    },
    Difference {
        backend: "terminal",
        step: "type the address",
        heard: &[
            "KeyDown email-input Character('a')",
            "TextChanged email-input a",
            "KeyUp email-input Character('a')",
            "KeyDown email-input Character('@')",
            "TextChanged email-input a@",
            "KeyUp email-input Character('@')",
            "KeyDown email-input Character('b')",
            "TextChanged email-input a@b",
            "KeyUp email-input Character('b')",
        ],
        renders: 9,
        reason: "the terminal's driver types with keys, which are told beside the text; the other drivers put the text into the field without its keys",
    },
    Difference {
        backend: "terminal",
        step: "close",
        heard: &["KeyDown save Character('c')", "WindowCloseRequested"],
        renders: 2,
        reason: "a terminal's window is closed with a key, Ctrl+C, which is told first; the other hosts close it without one",
    },
];

/// A means a backend's driver does not have, of those the read-only suites try
/// on a kind of control ([`Control::means`], and assistive technology).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingMeans {
    /// The backend, as its [`crate::host::ConformanceHost::name`] answers.
    pub backend: &'static str,
    /// The means.
    pub means: Means,
    /// The kinds of control it does not change there.
    pub controls: &'static [Control],
    /// Whether the platform or the harness is the obstacle.
    pub kind: Kind,
    /// Why, and what would close it.
    pub reason: &'static str,
}

/// Every means that is missing. What is not here has to work, and what works
/// must not be here: a click or a paste that changes a read-only control on a
/// host whose driver has none is seen by nobody.
pub const MEANS: &[MissingMeans] = &[
    MissingMeans {
        backend: "linux",
        means: Means::Assistive,
        controls: &[Control::Checkbox, Control::Radio],
        kind: Kind::Platform,
        reason: "GTK offers a client no action of a `GtkCheckButton`, which both are (asked of GTK 4.22 alone; a `GtkSwitch` and a button have one)",
    },
    MissingMeans {
        backend: "linux",
        means: Means::Assistive,
        controls: &[Control::Select, Control::Date],
        kind: Kind::Platform,
        reason: "GTK gives a client no way to choose in a `GtkDropDown` or a `GtkCalendar`: in the open list it can move only the mark, not the choice, and in the calendar it can turn the pages, but choose no day",
    },
    MissingMeans {
        backend: "terminal",
        means: Means::InputMethod,
        controls: &[Control::Text, Control::Masked, Control::Multiline],
        kind: Kind::Platform,
        reason: "a terminal's input method composes outside the application and sends only committed text",
    },
    MissingMeans {
        backend: "terminal",
        means: Means::Pointer,
        controls: &[Control::Date],
        kind: Kind::Platform,
        reason: "the date is drawn as text: a press chooses its year, month or day, and only a key changes that",
    },
    MissingMeans {
        backend: "windows",
        means: Means::InputMethod,
        controls: &[Control::Masked],
        kind: Kind::Platform,
        reason: "Windows gives a password field no input method (`ImmGetContext` has none for it), so that nothing composed is shown or kept; its keyboard on the screen sends keys",
    },
];

/// Whether [`MEANS`] says that `backend`'s driver changes no `control` by
/// `means`.
#[must_use]
pub fn lacks(backend: &str, control: Control, means: Means) -> bool {
    MEANS
        .iter()
        .any(|gap| gap.backend == backend && gap.means == means && gap.controls.contains(&control))
}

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

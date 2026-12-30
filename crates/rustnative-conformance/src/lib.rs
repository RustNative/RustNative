//! The conformance suites (`PLAN.md` Milestone 41; every guarantee and
//! its test is listed in `docs/guarantees.md`):
//!
//! - **syntax equivalence** — every node kind and every modifier written
//!   three ways, with the builder syntax, with markup in `rsx!`, and with
//!   markup in a `.rsx` file, and asserted to produce equal `Node` values
//!   (`tests/syntax_equivalence.rs`); a case added to one spelling and not
//!   the others fails the suite, the only mechanism that keeps two
//!   authoring surfaces equal over years (2.9);
//! - **style equivalence** (`tests/style_equivalence.rs`, 2.14);
//! - **the behavioural guarantees** ([`suites`]) — the transient fast path,
//!   batching, scope-bound cancellation, native-object lifetime — written
//!   once over a [`host::ConformanceHost`] and run on every backend: the
//!   headless backend in `tests/guarantees.rs`, Windows in its own test
//!   module over its native harness;
//! - **the input suites** (also [`suites`]) — Tab order, shortcuts, resize,
//!   lifecycle, close, hover, drag, composition, paste, accessibility
//!   actions — one per input category the driver ([`host::Driver`]) offers
//!   (L4-F8), and one that a disabled or hidden node takes none; a backend that cannot deliver one declares it in [`gaps`],
//!   mirrored by `docs/conformance/divergences.md`;
//! - **geometry** (also [`suites`]) — padding, margins, gap and heights,
//!   read from the host's own objects (L4-F10);
//! - **read-only controls** ([`suites::read_only`]) — for every kind of
//!   control with a value, what a person can and cannot do with a read-only
//!   one;
//! - **mutant hosts** ([`mutants`]) — a faulty host per suite, or several,
//!   each of which its suite must fail, and one per driver action that does
//!   nothing, which some suite must notice (`tests/mutant_hosts.rs`);
//! - **layout conformance** (`tests/layout_conformance.rs`);
//! - **random walks** ([`walk`]) — random trees one after another, for a
//!   backend's own test that each leaves every native object as a fresh
//!   window has it;
//! - **random nests** ([`nests`]) — containers in one another, for a
//!   backend's own test that the focus is seen as fully as they allow;
//! - **host keys** ([`host_keys`]) — every environment key a backend's host
//!   feeds, seen by a component in one of its real windows; on the headless
//!   backend in `tests/host_keys.rs`;
//! - **a refused start** ([`refusal`]) — an application a backend cannot
//!   start is given back unstarted, and runs on another; called by each
//!   backend's own test of a start it refuses;
//! - **service contracts** ([`services`]) — what every implementation of a
//!   core service promises, run against the core's fakes in
//!   `tests/services_fake.rs`;
//! - **certificate pins** ([`certificates`]) — what a backend that enforces
//!   them makes of a server's certificate: a pin names its public key;
//! - **large pictures** ([`pictures`]) — what a backend that decodes with its
//!   system's decoder makes of a small file that declares a huge picture.
//!
//! # Migration (layer-solidity U38)
//!
//! A backend that implements [`host::Driver`] outside this workspace needs
//! these changes:
//!
//! - **`Driver::scroll_offset(&self, key) -> i32` is required.** Return how
//!   far the container `key` is scrolled down, read back from the host's
//!   own scroll object (a scroll view's offset, an adjustment's value), in
//!   the host's units. Do not return what the driver last asked for: the
//!   scrolling suite checks that the host moved, and an echo hides a host
//!   that ignores the scroll. The suites compare an offset only with the
//!   same host's earlier offsets, so any unit is fine.
//! - **New driver methods, all defaulted:** `press`, `focused`, `resize`,
//!   `lifecycle`, `request_close`, `hover`, `drag`, `compose`, `paste` and
//!   `accessibility_action`. Each default answers [`host::Unsupported`],
//!   and so does an implementation for an input its host cannot take (a
//!   lifecycle transition other than suspend and resume, say).
//! - **An unsupported input must be declared.** A suite that meets
//!   [`host::Unsupported`] stops only when its backend and suite are listed
//!   in [`gaps::GAPS`]; otherwise it fails. A suite that runs to the end
//!   while its gap is still listed fails too, so remove the row when you
//!   implement the method. A gap names its [`gaps::Kind`]: `Platform` when
//!   no test can drive the input there, `Unwritten` when the driver could
//!   and does not yet. `tests/divergences.rs` pins the whole table, so a
//!   new gap of either kind is a visible change.
//! - **Each suite runs its script exactly once.** `ConformanceHost::run`
//!   must call the script it is given once; a host that skips it, or runs
//!   it twice, fails every suite.
//! - **[`suites::NAMES`]** lists every suite in [`suites::all`] by name,
//!   for gap tables and reports.
//!
//! # Migration (read-only controls)
//!
//! - **New driver methods, all defaulted** to [`host::Unsupported`]:
//!   `change` (a person's change of any control with a value, by one of
//!   [`host::Means`]), `shown`, `copied` and `told_read_only`.
//! - **New suites:** `a_read_only_control_takes_no_change`,
//!   `a_read_only_field_can_be_copied_from` and
//!   `assistive_technology_is_told_what_is_read_only`, each over every
//!   [`suites::read_only::Kind`]. Implement the methods, or declare a gap
//!   for each suite; one of the [`host::Means`] a driver cannot do goes into
//!   [`gaps::MEANS`].
//!
//! # Migration (layer-solidity U36)
//!
//! - **New driver methods, all defaulted** to [`host::Unsupported`]:
//!   `set_motion` (the person's reduced-motion setting), `top` (where a node
//!   is drawn now, in the host's units) and `input_method` (one step an input
//!   method reports, for the named node).
//! - **New suites:** `reduced_motion_arrives_at_once`,
//!   `reduced_motion_ends_what_is_moving`, `animation_frames_render_nothing`,
//!   `composed_text_arrives_once` and `a_focus_move_commits_what_was_composed`.
//!   Implement the methods, or declare a gap for each suite.
//! - **`a_composition_commits_into_the_field`** also fails a host whose native
//!   field reports the composition, or its text as typed, beside the change.
//!
//! # Migration (layer-solidity U51)
//!
//! - **`Driver::request_close` returns `Result<bool, Unsupported>`** (was
//!   `Result<(), Unsupported>`): whether the window is closed after the
//!   request. Read it from the host, not from what was asked.
//! - **New suite:** `a_refused_close_keeps_the_window`. A window whose
//!   component calls `WindowRequests::keep_open` must stay open and take
//!   input, and close at the next request nothing refuses.
//!   `a_close_request_reaches_the_root` now also fails a host that leaves
//!   the window open when nothing refused.
//! - **[`gaps::GAPS`] is shorter:** Windows' drivers compose, paste and hover,
//!   and GTK's composes, so [`gaps::declared`] answers `false` for
//!   `a_composition_commits_into_the_field` on `windows` and `linux`, and for
//!   `a_paste_inserts_into_the_field` and `hovering_enters_the_node` on
//!   `windows`. A backend of your own under one of those names has to run
//!   the suites; only the terminal's rows are left.
//!
//! # Migration (2026-12, hosts)
//!
//! - **New driver methods, both defaulted** to [`host::Unsupported`]:
//!   `offer` (an input given to a node whatever its state) and `frame`
//!   (where the host's object for a node lies).
//! - **New suites:** `a_disabled_or_hidden_node_takes_no_input`,
//!   `a_disabled_or_hidden_node_takes_no_accessibility_action` and
//!   `padding_margin_gap_and_height_place_the_nodes`. Implement the methods,
//!   or declare a gap for each suite.
//! - **[`services::all`]** runs every service suite against one host and
//!   takes the ones to leave out, each with its reason; **[`host_keys`]**
//!   checks a backend's list of environment keys against what arrives.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod builder_cases;
pub mod certificates;
pub mod gaps;
pub mod host;
pub mod host_keys;
pub mod macro_cases;
pub mod mutants;
pub mod nests;
pub mod pictures;
pub mod reference;
pub mod refusal;
pub mod services;
pub mod suites;
pub mod syntax;
pub mod walk;

rustnative_core::rsx_mod!(
    /// The `.rsx` spelling of every case (`src/markup_file.rsx`).
    pub markup_file
);

// L3-F47: the macro could not name a `.rsx` file in a directory.
#[cfg(test)]
rustnative_core::rsx_mod!(label in "nested");

#[cfg(test)]
#[test]
fn a_markup_file_in_a_directory_is_a_module() {
    assert_eq!(label::view(), rustnative_core::Node::label("nested", "From a directory"));
}

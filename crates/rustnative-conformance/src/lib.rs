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
//!   (L4-F8); a backend that cannot deliver one declares it in [`gaps`],
//!   mirrored by `docs/conformance/divergences.md`;
//! - **mutant hosts** ([`mutants`]) — one faulty host per suite, each of
//!   which its suite must fail, and one per driver action that does
//!   nothing, which some suite must notice (`tests/mutant_hosts.rs`);
//! - **layout conformance** (`tests/layout_conformance.rs`);
//! - **service contracts** ([`services`]) — what every implementation of a
//!   core service promises, run against the core's fakes in
//!   `tests/services_fake.rs`.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod builder_cases;
pub mod gaps;
pub mod host;
pub mod macro_cases;
pub mod mutants;
pub mod reference;
pub mod services;
pub mod suites;
pub mod syntax;

rustnative_core::rsx_mod!(
    /// The `.rsx` spelling of every case (`src/markup_file.rsx`).
    pub markup_file
);

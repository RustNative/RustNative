//! The headless reference backend.
//!
//! `PLAN.md` 2.13 caps what can be verified at the hardware in front of the
//! project. A headless backend lifts most of that cap for everything above
//! the realization layer (Milestone 45): it realizes the tree into an
//! inspectable model — through the same [`rustnative_core::TreeSnapshot`]
//! and [`rustnative_core::TreeDiff`] a native backend consumes, laid out with
//! deterministic metrics ([`HeadlessMeasurer`]) — and drives it with
//! synthetic input that travels the real input path.
//!
//! It is a backend in its own right, not a mock: it implements
//! [`rustnative_core::Platform`] ([`HeadlessPlatform`]), answers capabilities
//! honestly, and is the second backend the conformance suites of
//! Milestone 41 run against.
//!
//! | Item | For |
//! |---|---|
//! | [`HeadlessApp`] | driving an application: click, type, tab, scroll, advance time, restart |
//! | [`Query`] | finding nodes by role, accessible name, text, or label (`C60`) |
//! | [`HeadlessTree`] | the realized model, and its golden description |
//! | [`assert_golden!`] | comparing realized output against a reviewed file |
//! | [`MockHttp`] | scripted HTTP with expectations, checked by exhaustive mode (`C11`) |
//! | [`HeadlessPlatform`] | running an [`rustnative_core::Application`] with no host at all |
//!
//! # Migration (layer-solidity U02)
//!
//! The driver no longer passes over what it could not do:
//!
//! - [`HeadlessApp::lifecycle`] and [`HeadlessApp::window_lifecycle`] return
//!   the flush's `Result`; a caller that ignored it now handles it.
//! - [`HeadlessApp::click`] toggles a check box, switch, or radio button,
//!   activates a link, and refuses a control a click does not operate.
//! - [`HeadlessApp::settle`] panics when the application does not settle,
//!   and realizing a tree with a duplicate key panics.
//! - [`preview_goldens`] no longer writes a missing golden: bless it with
//!   `RUSTNATIVE_BLESS=1`.
//! - The realized model is built from the diff's operations, and in debug
//!   builds checked against the snapshot after every realization.
//!
//! # Migration (layer-solidity U20c)
//!
//! `RealizedNode::scroll` is a [`rustnative_core::ScrollOffset`] and
//! `scroll_range` a [`rustnative_core::ContentSize`], both `u64`; the new
//! field `origin` is where a long virtual list's items' `rect`s count from.
//! `window_rect` is where a node shows, as before. An offset counts from the
//! content's start, which is the right edge from right to left, and
//! [`HeadlessApp::scroll_by`] scrolls sideways too. `RealizedNode` has
//! another new field, `direction`.
//!
//! # Migration (layer-solidity U36)
//!
//! Animations run, on the virtual clock:
//!
//! - A transition or an [`rustnative_core::AnimationRequest`] is drawn frame
//!   by frame, [`FRAME`] apart, while [`HeadlessApp::advance`] moves time,
//!   and its component hears `Event::AnimationFinished` when it ends. A test
//!   that counted renders or events over an `advance` may see that one more.
//!   The realized tree is where each node ends, as before;
//!   [`HeadlessApp::drawn_rect`] is where it is drawn now.
//! - With reduced motion on, what would animate ends on the next frame.
//! - After the focused node is removed, `tab` goes to its neighbour, not to
//!   the first control ([`HeadlessTree::next_focus`]).
//!
//! # Migration (layer-solidity U51)
//!
//! The radio buttons that one container holds are one stop in
//! [`HeadlessTree::tab_order`] and for [`HeadlessApp::press`]ed Tab, at the
//! chosen one; a test that went from one to the next by Tab presses an arrow
//! key, which chooses it too.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod animation;
mod app;
mod golden;
mod inspect;
mod measure;
mod platform;
mod query;
mod services;
mod tree;

pub use animation::FRAME;
pub use app::{BUSY_ROUNDS, HeadlessApp, STATE_FLUSH_DELAY};
pub use golden::{check_golden, diff, preview_goldens};
pub use inspect::HeadlessInspect;
pub use measure::HeadlessMeasurer;
pub use platform::HeadlessPlatform;
pub use query::{Found, Query, QueryError};
pub use services::{AnchoredShare, MockHttp, RecordingSystem};
pub use tree::{HeadlessTree, RealizationStats, RealizedNode};

//! The terminal backend (`PLAN.md` Milestone 38).
//!
//! A terminal is a real host with real conventions (`PLAN.md` 2.3): its
//! host object is the cell grid, with its own colour depth and text
//! attributes, its key and mouse protocols, its resize notifications, its
//! alternate screen and cursor, and — where it has one — its clipboard
//! sequence. This crate realizes the same application model there: the
//! same components, state, layout, identity, and events as every other
//! backend, with one small, honestly answered capability set.
//!
//! | Item | For |
//! |---|---|
//! | [`TuiPlatform`] | running an [`rustnative_core::Application`] in the process's terminal |
//! | [`services()`], [`Channel`] | the terminal's services (OSC 52 clipboard, notifications, state files) |
//! | [`TuiHarness`] | driving an application on a synthetic terminal and asserting its screen |
//! | [`Width`] | Unicode display width: what text takes in cells |
//! | [`guard`] | restoration on exit, signal, and panic |
//! | [`rustnative_style::TUI`], [`rustnative_style::TUI_UNITS`] | the style table and unit mapping |
//!
//! Lower layers are public for hosts and tests that need them: the input
//! [`decode`]r, the output [`encode`]r and cell [`grid`], the VT
//! [`emulator`] the harness asserts through, the [`term`]inal seam, the
//! terminal [`probe`], the realized [`model`], and the widget [`paint`]er.
//!
//! The guide is `docs/tui.md`.
//!
//! # Migration
//!
//! Since U51: the radio buttons that one container holds are one stop for Tab,
//! at the chosen one, and the arrow keys go from one to the next and choose it.
//! Tab stopped at each, and the arrows did nothing.
//!
//! And persisted state is saved 1.5 s after it changed, on a thread,
//! while the session goes on. A `StateStore` of your own is called there
//! too, no longer only from the session's thread at a stop or the end. A
//! save it refuses is made again after ever longer pauses, up to 49.5 s.
//!
//! Since U45, for an application:
//!
//! - A tree that cannot be realized (two nodes with one identity) ends the
//!   run with [`TuiError::Tree`]; the screen used to stay as it was, in
//!   silence. Give each node its own key.
//! - A column that scrolls down keeps its last column of cells for its
//!   scroll bar, so its content is one cell narrower.
//!   A row with `Overflow::Scroll` does so only while its content is higher
//!   than it.
//! - Items measured or inserted above a virtual list's viewport no longer
//!   move it: its scroll offset changes instead.
//! - A second `SIGHUP` no longer ends the process while state is being
//!   saved; a second `SIGTERM`, `SIGINT`, or `SIGQUIT` still does, from a
//!   second after the first: sooner, it is one request that arrived twice,
//!   and is ignored. A session still open 30 s after the first `SIGHUP` is
//!   ended, by a thread the terminal starts
//!   (`RUSTNATIVE_TUI_HANGUP_SECONDS`).
//! - A tab in text is one blank cell, in drawing and in the caret's steps.
//! - A list box scrolls to its selection only when the selection changes.
//! - A masked text input (`Node::masked`) shows a mark for each character,
//!   gives nothing to the clipboard, and moves and deletes by its ends where
//!   another field does by word.
//! - A component that answers `WindowCloseRequested` with
//!   `WindowRequests::keep_open` keeps its window, also from Ctrl+C, and
//!   `WindowRequests::quit` ends the run.
//! - `InputRequests::set_caret_area` puts the terminal's cursor, unseen, at
//!   the caret a component draws itself.
//!
//! For a test that uses the harness:
//!
//! - [`harness::key_bytes`] and [`TuiHarness::press`] fail for a key no
//!   terminal sends, and [`TuiHarness::click_key`] for a node with no cell
//!   on the screen; both used to do something else, or nothing.
//! - `Channel::notifications` is gone: ask the
//!   [`emulator`](emulator::Emulator::notifications) what arrived.
//! - [`emulator::Answers`] has a new field, `refused`.
//!
//! For a host with its own [`term::Terminal`]:
//!
//! - `pushes`, `restore`, and `retake` are required. [`encode::seq::RESTORE`]
//!   no longer pops the title and the keyboard: `restore` pops what
//!   [`term::Pushes`] says was pushed, once.
//! - [`term::Readiness`] reports focus in its own field, never as bytes
//!   among the input.
//! - [`model::TuiModel::realize`] returns `Result<bool, TreeError>`,
//!   [`session::SessionError`] is `#[non_exhaustive]` with a new variant,
//!   `RealizedNode::is_interactable` is
//!   [`model::TuiModel::is_interactable`], and `paint::list_first` is
//!   [`model::TuiModel::list_first`].
//! - [`model::TuiModel::scroll_to`] and [`model::TuiModel::reveal`] move the
//!   content at once, not at the next realization.
//! - [`model::RealizedNode`] has a new field, `masked`; the `text` of such a
//!   node is its marks, and [`model::TuiModel::value`] the secret.
//! - [`decode::Decoder`] drops a sequence too long to hold up to its end,
//!   and waits [`decode::PASTE_TIMEOUT`] for the rest of an OSC or DCS
//!   string that can be a reply.
//!
//! Since the U22 fix round, the end of a session reports a lost final
//! state flush instead of dropping it:
//!
//! - [`session::Session::finish`] returns `Result<(), ServiceError>`. The
//!   terminal is given back either way; handle or log the error
//!   (`session.finish()?`, or `if let Err(error) = session.finish() { .. }`).
//! - [`TuiError`] has a new variant, [`TuiError::State`], which
//!   [`TuiPlatform::run`](rustnative_core::Platform::run) returns when the run otherwise succeeded, and is
//!   `#[non_exhaustive]`: an exhaustive `match` on it needs a `_ =>` arm.
//!
//! Since `tui-hosts`, a host's own [`term::Terminal`] says whether it is
//! taken, [`term::Terminal::is_held`], which has no default: a session that
//! goes on after its terminal was given back takes it again by the answer.
//! One that passes the calls on to another terminal passes
//! [`term::Terminal::was_reported_on`] on too, which has a default.
//!
//! Since U20c, [`model::RealizedNode`]'s `scroll` and `scroll_range`, and
//! what [`model::TuiModel::scroll_to`] takes, are
//! [`rustnative_core::ScrollOffset`] and [`rustnative_core::ContentSize`]
//! (`u64`), and its new field `origin` is where a long virtual list's items'
//! `rect`s count from. A sideways offset counts from the content's start: the
//! right edge, right to left. [`model::TuiModel::scroller`]'s sideways `sign`
//! is a side of the screen, as before.
//!
//! Since U36, [`model`] has no focus model of its own: Tab's order and where
//! it goes on from are `rustnative_core::FocusPlace` and
//! `TreeSnapshot::next_focus`. What the framework writes to its error log
//! while a session holds the terminal is written once it is given back.
//!
//! Since U51c, a container inside another scrolls only with
//! `Overflow::Scroll`, as on every host: one with any other overflow
//! scrolled too where its content was longer than it. The outermost one
//! still does, whatever its overflow, for a person cannot always make a
//! terminal larger.
//!
//! Since U51, [`TuiPlatform::with_app_id`] returns a `Result`, as
//! `AppIdentity::new` does: add `?`. It, [`services()`] and
//! [`services::state_directory`] take a reverse domain name
//! (`com.example.notes`) and nothing else.
//!
//! # Migration (2026-12, typed errors)
//!
//! [`TuiError`] and [`session::SessionError`] answer `source()` with the error they
//! hold.
#![deny(missing_docs)]

pub mod color;
#[doc(hidden)]
pub mod decode;
#[doc(hidden)]
pub mod edit;
pub mod emulator;
pub mod encode;
#[cfg(test)]
mod fault;
pub mod grid;
pub mod guard;
pub mod harness;
#[cfg(test)]
mod injected;
pub mod inspect;
pub mod measure;
pub mod model;
pub mod paint;
mod platform;
#[doc(hidden)]
pub mod probe;
pub mod services;
pub mod session;
mod signal;
#[doc(hidden)]
pub mod term;
pub mod width;

pub use color::ColorDepth;
pub use harness::{SyntheticTerminal, TuiHarness, WRITTEN_LIMIT};
pub use inspect::TuiInspect;
pub use measure::TuiMeasurer;
pub use platform::{TuiError, TuiPlatform};
pub use services::{Channel, Osc52Clipboard, TerminalSystem, services};
pub use session::{Session, SessionStats, TuiConfig};
pub use signal::Signal;
pub use width::Width;

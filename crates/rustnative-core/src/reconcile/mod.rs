//! Declarative-tree → resolved-tree reconciliation: snapshotting and
//! diffing (see `snapshot` and `diff`), keyboard traversal (`focus`),
//! and whose doing a change of a text was (`typing`).

mod diff;
mod focus;
mod incremental;
mod snapshot;
mod typing;

#[cfg(test)]
pub(crate) use diff::WORK;
pub(crate) use diff::only_text_can_move;
pub(crate) use diff::tally;
pub use diff::{TreeDiff, TreeOp};
pub use focus::FocusPlace;
pub use snapshot::{TreeNode, TreeSnapshot};
pub use typing::Typing;

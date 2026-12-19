//! Declarative-tree → resolved-tree reconciliation: snapshotting and
//! diffing. See `snapshot` and `diff`.

mod diff;
mod incremental;
mod snapshot;

#[cfg(test)]
pub(crate) use diff::WORK;
pub(crate) use diff::only_text_can_move;
pub(crate) use diff::tally;
pub use diff::{TreeDiff, TreeOp};
pub use snapshot::{TreeNode, TreeSnapshot};

//! Which nodes read the other way since a host last placed them.

use std::collections::HashMap;

use super::LayoutDirection;
use crate::identity::NodeId;
use crate::reconcile::{TreeDiff, TreeOp, TreeSnapshot};

/// The effective direction of every node a host has realized: what a host
/// that realizes only what changed asks which nodes to place again, and to
/// tell their direction again.
///
/// A node's direction decides how what is drawn inside it reads, and its
/// parent's decides where it lies, so a node comes back when either changed.
/// Layout does not say so: a container that turns round without changing size
/// leaves the rectangles inside it as they were
/// ([`LayoutResult::rects`](super::LayoutResult::rects) count from the start).
///
/// <!-- single-syntax: the example is about what a host asks of a realized tree, whichever syntax built it -->
///
/// ```
/// use rustnative_core::layout::Directions;
/// use rustnative_core::{
///     ColumnStyle, LayoutDirection, LayoutStyle, Node, NodeId, TreeSnapshot,
/// };
///
/// let view = |direction| {
///     let label = Node::label("label", "Inherits it");
///     let style = LayoutStyle::new().direction(direction);
///     Node::column("root", [Node::column_with_layout("box", [label], style, ColumnStyle::new())])
/// };
/// let (mut snapshot, mut directions) = (TreeSnapshot::default(), Directions::default());
/// let mut turned = |direction| {
///     let diff = snapshot.update(&view(direction), None).expect("a tree");
///     directions.note(&diff);
///     directions.settle(&snapshot, LayoutDirection::Ltr)
/// };
/// assert_eq!(turned(LayoutDirection::Ltr).len(), 3, "all of them are new");
/// let found = turned(LayoutDirection::Rtl);
/// assert!(found.contains(&(NodeId::from_key("label"), LayoutDirection::Rtl)));
/// assert_eq!(found.len(), 2, "the root is as it was");
/// ```
#[derive(Debug, Clone, Default)]
pub struct Directions {
    base: LayoutDirection,
    /// Each node's parent's direction (the window's, for the root), and its
    /// own.
    known: HashMap<NodeId, (LayoutDirection, LayoutDirection)>,
    /// Where a direction may have changed since [`Self::settle`].
    pending: Vec<NodeId>,
}

impl Directions {
    /// Takes in what `diff` may have turned: call it for every diff applied.
    pub fn note(&mut self, diff: &TreeDiff) {
        for operation in diff.operations() {
            match operation {
                TreeOp::Remove(node) => {
                    self.known.remove(&node.id);
                }
                // Its object is a new one, whatever the last one was told.
                TreeOp::Insert(node) => {
                    self.known.remove(&node.id);
                    self.pending.push(node.id);
                }
                TreeOp::Move { id, .. } => self.pending.push(*id),
                TreeOp::Update(node) => {
                    let before = diff.previous(node.id).and_then(|old| old.layout.direction);
                    if before != node.layout.direction {
                        self.pending.push(node.id);
                    }
                }
            }
        }
    }

    /// Takes in that the host made the object of `id` anew, which an update
    /// may ask of it: the new one was told nothing, and what was inside the
    /// old one lies in it now. [`Self::settle`] gives them all again.
    pub fn replaced(&mut self, snapshot: &TreeSnapshot, id: NodeId) {
        for id in std::iter::once(id).chain(snapshot.child_ids(id).iter().copied()) {
            self.known.remove(&id);
            self.pending.push(id);
        }
    }

    /// Every node of `snapshot` whose own effective direction, or its
    /// parent's, is another than at the last call, or whose object is a new
    /// one, with its own; `base` is the window's direction. Visits only
    /// those and where they begin: a
    /// node that has a direction of its own, or that changed parents within
    /// one direction, ends the search.
    #[must_use]
    pub fn settle(
        &mut self,
        snapshot: &TreeSnapshot,
        base: LayoutDirection,
    ) -> Vec<(NodeId, LayoutDirection)> {
        if std::mem::replace(&mut self.base, base) != base {
            self.pending.extend(snapshot.root().map(|root| root.id));
        }
        let mut turned = Vec::new();
        for id in std::mem::take(&mut self.pending) {
            let Some(node) = snapshot.get(id) else { continue };
            let around = node
                .parent
                .map_or(base, |parent| super::LayoutResult::direction_of(snapshot, base, parent));
            let mut stack = vec![(id, around)];
            while let Some((id, around)) = stack.pop() {
                crate::perf::visit(1);
                let Some(node) = snapshot.get(id) else { continue };
                let own = node.layout.direction.unwrap_or(around);
                let before = self.known.insert(id, (around, own));
                if before == Some((around, own)) {
                    continue;
                }
                turned.push((id, own));
                if before.is_none_or(|(_, before)| before != own) {
                    stack.extend(snapshot.child_ids(id).iter().map(|child| (*child, own)));
                }
            }
        }
        turned
    }
}

#[cfg(test)]
mod tests {
    use super::LayoutDirection::{Ltr, Rtl};
    use super::*;
    use crate::layout::{ColumnStyle, LayoutStyle};
    use crate::node::Node;

    const KEYS: [&str; 15] = [
        "root",
        "box",
        "child",
        "inner",
        "inner-leaf",
        "other",
        "other-leaf",
        "beside",
        "a",
        "b",
        "c",
        "moving",
        "leaf",
        "own",
        "own-leaf",
    ];

    struct Tree(TreeSnapshot, Directions);

    impl Tree {
        /// What turned, by key and in the order of the keys.
        fn turned(&mut self, view: &Node, base: LayoutDirection) -> Vec<(String, LayoutDirection)> {
            let diff = self.0.update(view, None).expect("a tree");
            self.1.note(&diff);
            let turned = self.1.settle(&self.0, base);
            for node in self.0.nodes() {
                let own = super::super::LayoutResult::direction_of(&self.0, base, node.id);
                assert_eq!(self.1.known[&node.id].1, own);
            }
            assert_eq!(self.1.known.len(), self.0.nodes().count(), "none that is gone");
            let key = |id| KEYS.iter().find(|key| NodeId::from_key(key) == id).expect("a key");
            let mut turned: Vec<_> =
                turned.into_iter().map(|(id, own)| ((*key(id)).to_owned(), own)).collect();
            turned.sort_by(|a, b| a.0.cmp(&b.0));
            turned
        }
    }

    fn within(key: &str, own: Option<LayoutDirection>, children: Vec<Node>) -> Node {
        let mut style = LayoutStyle::new();
        style.direction = own;
        Node::column_with_layout(key, children, style, ColumnStyle::new())
    }

    fn leaf(key: &str) -> Node {
        within(key, None, vec![])
    }

    /// `box` with a child, a grandchild under `inner`, which inherits, and
    /// one under `other`, which has a direction of its own.
    fn view(own: Option<LayoutDirection>, other: LayoutDirection) -> Node {
        let inner = within("inner", None, vec![leaf("inner-leaf")]);
        let other = within("other", Some(other), vec![leaf("other-leaf")]);
        let turning = within("box", own, vec![leaf("child"), inner, other]);
        within("root", None, vec![turning, leaf("beside")])
    }

    fn all(keys: &[&str], own: LayoutDirection) -> Vec<(String, LayoutDirection)> {
        keys.iter().map(|key| ((*key).to_owned(), own)).collect()
    }

    #[test]
    fn a_container_that_turns_takes_with_it_what_inherits_from_it() {
        for base in [Ltr, Rtl] {
            for other in [Ltr, Rtl] {
                let mut tree = Tree(TreeSnapshot::default(), Directions::default());
                assert_eq!(tree.turned(&view(Some(Ltr), other), base).len(), 8, "all are new");
                for to in [Rtl, Ltr, Rtl] {
                    let mut wanted = all(&["box", "child", "inner", "inner-leaf"], to);
                    // It lies elsewhere, and reads as it did; its own child
                    // does neither.
                    wanted.push(("other".to_owned(), other));
                    assert_eq!(tree.turned(&view(Some(to), other), base), wanted);
                    assert_eq!(tree.turned(&view(Some(to), other), base), [], "once");
                }
                // Inheriting what it already is turns nothing.
                tree.turned(&view(Some(base), other), base);
                assert_eq!(tree.turned(&view(None, other), base), []);
            }
        }
    }

    // Review of U20c: an object made anew was told nothing of its direction.
    #[test]
    fn what_a_host_made_anew_is_told_again_with_what_lies_in_it() {
        let mut tree = Tree(TreeSnapshot::default(), Directions::default());
        let view = view(Some(Rtl), Ltr);
        tree.turned(&view, Ltr);
        tree.1.replaced(&tree.0, NodeId::from_key("box"));
        let mut wanted = all(&["box", "child", "inner", "other"], Rtl);
        wanted[3].1 = Ltr;
        assert_eq!(tree.turned(&view, Ltr), wanted, "not what lies deeper");
        tree.1.replaced(&tree.0, NodeId::from_key("child"));
        assert_eq!(tree.turned(&view, Ltr), all(&["child"], Rtl));
        assert_eq!(tree.turned(&view, Ltr), [], "once");
    }

    #[test]
    fn a_window_that_turns_takes_with_it_what_inherits_from_it() {
        let mut tree = Tree(TreeSnapshot::default(), Directions::default());
        let view = view(Some(Rtl), Ltr);
        tree.turned(&view, Ltr);
        for base in [Rtl, Ltr] {
            let turned = tree.turned(&view, base);
            let keys: Vec<_> = turned.iter().map(|(key, own)| (key.as_str(), *own)).collect();
            assert_eq!(keys, [("beside", base), ("box", Rtl), ("root", base)]);
        }
    }

    #[test]
    fn a_node_that_changes_parents_reads_as_the_new_one_does() {
        let mut tree = Tree(TreeSnapshot::default(), Directions::default());
        let view = |at: usize| {
            let mut places = [vec![], vec![], vec![]];
            places[at] = vec![
                within("moving", None, vec![leaf("leaf")]),
                within("own", Some(Ltr), vec![leaf("own-leaf")]),
            ];
            let [a, b, c] = places;
            within(
                "root",
                None,
                vec![within("a", None, a), within("b", None, b), within("c", Some(Rtl), c)],
            )
        };
        tree.turned(&view(0), Ltr);
        assert_eq!(tree.turned(&view(1), Ltr), [], "another parent, the same direction");
        for (at, to) in [(2, Rtl), (0, Ltr)] {
            let mut wanted = all(&["leaf", "moving"], to);
            wanted.push(("own".to_owned(), Ltr));
            assert_eq!(tree.turned(&view(at), Ltr), wanted);
        }
    }
}

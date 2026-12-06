//! Bringing a snapshot up to date with the next tree by visiting only what
//! changed (L3-F30).
//!
//! A container's children are shared between the trees a component runtime
//! assembles (see [`crate::node::Column`]): a component that did not render
//! again hands back the very child list it handed back last time. A
//! snapshot keeps each container's child list as it last saw it, so when
//! the next tree's list is the same allocation, nothing below that
//! container can have changed, and the whole subtree is skipped. Holding
//! the list is also what makes the comparison sound: an allocation the
//! snapshot still holds cannot be freed and reused for a different list,
//! and a list two holders share is copied, never changed in place, when one
//! of them changes it.
//!
//! What is visited is the path to each change and the siblings along it,
//! plus the changed subtrees themselves; the result is exactly what
//! [`TreeSnapshot::from_node`] and [`TreeDiff::between`] would give, which
//! `tests/property_tests.rs` checks over random edits.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::diff::{Change, TreeDiff, TreeOp, classify, longest_in_order, tally};
use super::snapshot::{TreeNode, TreeSnapshot, place_in_list};
use crate::identity::NodeId;
use crate::node::{Node, TreeError};
use crate::style::Theme;

/// What one visited node contributes to an update.
struct Visit<'a> {
    node: &'a Node,
    parent: Option<NodeId>,
    index: usize,
    depth: usize,
    /// The item count of the virtual list `parent` is, if it is one.
    list_count: Option<usize>,
}

impl TreeSnapshot {
    /// Brings this snapshot up to date with `root`, returning the
    /// operations that turn the old one into the new one.
    ///
    /// The result is the same as building
    /// [`TreeSnapshot::from_node_with_theme`] (or [`TreeSnapshot::from_node`]
    /// for `theme: None`) and diffing with [`TreeDiff::between`], but only
    /// the subtrees whose shared child lists changed are visited: an
    /// update after one component re-rendered costs the path to its output
    /// and the siblings along that path, not the whole tree. A different
    /// theme or a different root rebuilds the snapshot from scratch.
    ///
    /// On an error the snapshot is left as it was.
    ///
    /// ```
    /// use rustnative_core::{Node, NodeId, TreeOp, TreeSnapshot};
    ///
    /// // single-syntax: the example is about updating a snapshot, not about writing a tree.
    /// let rows = |text: &str| Node::column("root", [Node::label("a", text), Node::label("b", "same")]);
    /// let mut snapshot = TreeSnapshot::from_node(&rows("one"))?;
    /// let diff = snapshot.update(&rows("two"), None)?;
    /// assert!(matches!(&diff.operations()[..], [TreeOp::Update(node)] if node.id == NodeId::from_key("a")));
    /// assert_eq!(snapshot, TreeSnapshot::from_node(&rows("two"))?);
    /// # Ok::<(), rustnative_core::TreeError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// The errors of [`TreeSnapshot::from_node`]: a duplicate node id or a
    /// tree deeper than [`Node::MAX_DEPTH`].
    pub fn update(&mut self, root: &Node, theme: Option<&Theme>) -> Result<TreeDiff, TreeError> {
        let old_root = self.children.get(&None).and_then(|roots| roots.first()).copied();
        if self.mapped || self.theme.as_ref() != theme || old_root != Some(root.id()) {
            let next = match theme {
                Some(theme) => Self::from_node_with_theme(root, theme)?,
                None => Self::from_node(root)?,
            };
            let diff = TreeDiff::between(self, &next);
            *self = next;
            return Ok(diff);
        }

        // Phase one: find what changed, changing nothing, so an error
        // leaves the snapshot as it was.
        let mut fresh: Vec<(TreeNode, usize)> = Vec::new();
        let mut visited: HashSet<NodeId> = HashSet::new();
        let mut lists: Vec<(NodeId, Arc<Vec<Node>>, Vec<NodeId>)> = Vec::new();
        let mut updates = Vec::new();
        let mut geometry = false;
        let mut pending =
            vec![Visit { node: root, parent: None, index: 0, depth: 0, list_count: None }];
        while let Some(Visit { node, parent, index, depth, list_count }) = pending.pop() {
            tally(1);
            let id = node.id();
            if depth >= Node::MAX_DEPTH {
                return Err(TreeError::TooDeep { limit: Node::MAX_DEPTH });
            }
            if !visited.insert(id) {
                return Err(TreeError::DuplicateNodeId(id));
            }
            let mut next = TreeNode::from_node(node, parent, index);
            if let Some(theme) = theme {
                next.resolve_style(theme);
            }
            if let Some(count) = list_count {
                place_in_list(&mut next, count);
            }
            let old = self.nodes.get(&id);
            let mut descend = true;
            if let Some(old) = old {
                match classify(old, &next) {
                    Change::None => {}
                    change => {
                        geometry |= change == Change::Geometry;
                        updates.push(next.clone());
                    }
                }
                // Same list, same place in the tree, and the same item
                // count for its items to announce: nothing below changed.
                let same_list = match (node.child_list(), self.sources.get(&id)) {
                    (Some(list), Some(seen)) => Arc::ptr_eq(list, seen),
                    (None, None) => true,
                    _ => false,
                };
                descend = !same_list
                    || self.depths.get(&id) != Some(&depth)
                    || old.virtualization.map(|style| style.item_count)
                        != next.virtualization.map(|style| style.item_count);
            }
            if descend {
                if let Some(list) = node.child_list() {
                    let count = next.virtualization.map(|style| style.item_count);
                    lists.push((id, Arc::clone(list), list.iter().map(Node::id).collect()));
                    for (index, child) in list.iter().enumerate().rev() {
                        pending.push(Visit {
                            node: child,
                            parent: Some(id),
                            index,
                            depth: depth + 1,
                            list_count: count,
                        });
                    }
                }
            }
            fresh.push((next, depth));
        }

        // A container whose list was looked at may have dropped children;
        // they and whatever under them was not met again are gone. A node
        // met again elsewhere was moved there, and its old place must be in
        // a list that was looked at, or it would be in the tree twice.
        let relisted: HashSet<NodeId> = lists.iter().map(|(id, _, _)| *id).collect();
        let mut removed: Vec<NodeId> = Vec::new();
        let mut gone: Vec<NodeId> = lists
            .iter()
            .flat_map(|(id, _, _)| self.children.get(&Some(*id)).into_iter().flatten().copied())
            .filter(|child| !visited.contains(child))
            .collect();
        while let Some(id) = gone.pop() {
            tally(1);
            removed.push(id);
            gone.extend(
                self.children
                    .get(&Some(id))
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|child| !visited.contains(child)),
            );
        }
        let removed_set: HashSet<NodeId> = removed.iter().copied().collect();
        for (node, _) in &fresh {
            let Some(old) = self.nodes.get(&node.id) else { continue };
            if old.parent != node.parent {
                let freed = old.parent.is_none_or(|parent| {
                    relisted.contains(&parent) || removed_set.contains(&parent)
                });
                if !freed {
                    return Err(TreeError::DuplicateNodeId(node.id));
                }
            }
        }

        // Phase two: apply.
        let mut removals = removed
            .iter()
            .filter_map(|id| self.nodes.remove(id).map(|node| (node, self.depths.remove(id))))
            .collect::<Vec<_>>();
        for id in &removed {
            self.sources.remove(id);
            self.children.remove(&Some(*id));
        }
        removals.sort_by_key(|(_, depth)| std::cmp::Reverse(*depth));

        let mut moves = Vec::new();
        for (id, _, children) in &lists {
            let kept = children
                .iter()
                .filter_map(|child| {
                    let old = self.nodes.get(child).filter(|old| old.parent == Some(*id))?;
                    Some((*child, old.index))
                })
                .collect::<Vec<_>>();
            let order = kept.iter().map(|(_, index)| *index).collect::<Vec<_>>();
            for ((child, _), stays) in kept.iter().zip(longest_in_order(&order)) {
                if !stays {
                    moves.push(*child);
                }
            }
        }
        let mut inserts = Vec::new();
        for (node, _) in &fresh {
            match self.nodes.get(&node.id) {
                None => inserts.push(node.clone()),
                Some(old) if old.parent != node.parent => moves.push(node.id),
                Some(_) => {}
            }
        }
        let depth_of: HashMap<NodeId, usize> =
            fresh.iter().map(|(node, depth)| (node.id, *depth)).collect();
        inserts.sort_by_key(|node| depth_of.get(&node.id).copied().unwrap_or(0));

        for (id, list, children) in lists {
            self.sources.insert(id, list);
            self.children.insert(Some(id), children);
        }
        // A moved node's old list was looked at again (checked above), so
        // the lists just written no longer name it there.
        let mut placed: HashMap<NodeId, (Option<NodeId>, usize)> = HashMap::new();
        for (node, depth) in fresh {
            self.depths.insert(node.id, depth);
            placed.insert(node.id, (node.parent, node.index));
            self.nodes.insert(node.id, node);
        }

        let layout_dirty =
            geometry || !removals.is_empty() || !inserts.is_empty() || !moves.is_empty();
        let mut operations: Vec<TreeOp> =
            removals.into_iter().map(|(node, _)| TreeOp::Remove(node)).collect();
        operations.extend(inserts.into_iter().map(TreeOp::Insert));
        operations.extend(updates.into_iter().map(TreeOp::Update));
        operations.extend(moves.into_iter().filter_map(|id| {
            let (parent, index) = placed.get(&id)?;
            Some(TreeOp::Move { id, parent: *parent, index: *index })
        }));
        Ok(TreeDiff::new(operations, layout_dirty))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconcile::WORK;

    /// A tree `depth` levels deep with `width` children per container,
    /// rows and columns alternating, every key its path.
    pub(crate) fn balanced(depth: u32, width: usize, path: &str) -> Node {
        if depth == 0 {
            return Node::label(path, "same");
        }
        let children =
            (0..width).map(|index| balanced(depth - 1, width, &format!("{path}.{index}")));
        if depth % 2 == 0 { Node::row(path, children) } else { Node::column(path, children) }
    }

    /// `node` with the leaf at `path` given new text, sharing every
    /// subtree off that path — what a component runtime hands over after
    /// one leaf's component rendered again.
    pub(crate) fn with_leaf_changed(node: &Node, path: &[usize], key: &str) -> Node {
        let Some((first, rest)) = path.split_first() else {
            // As long as before: a change whose geometry stays put, like a
            // counter ticking. A change that resizes the leaf also moves
            // whatever shares space with it, and that is laid out again.
            return Node::label(key, "SAME");
        };
        let mut copy = node.clone();
        let child = &mut copy.child_nodes_mut()[*first];
        *child = with_leaf_changed(child, rest, &format!("{key}.{first}"));
        copy
    }

    /// Steps of snapshot, diff, and layout work for one changed leaf in a
    /// balanced tree `depth` levels deep, ten children wide.
    fn update_work(depth: u32) -> usize {
        use crate::layout::{DefaultIntrinsicMeasurer, LayoutCache, LayoutEngine, Size};

        let before = balanced(depth, 10, "n");
        let path = vec![3; depth as usize];
        let after = with_leaf_changed(&before, &path, "n");
        let mut snapshot = TreeSnapshot::from_node(&before).unwrap();
        let (engine, size, extents) = (LayoutEngine::new(), Size::new(4000, 3000), HashMap::new());
        let mut cache = LayoutCache::default();
        engine.relayout(&mut cache, &snapshot, size, &DefaultIntrinsicMeasurer, &extents, None);
        WORK.with(|work| work.set(0));
        let diff = snapshot.update(&after, None).unwrap();
        engine.relayout(
            &mut cache,
            &snapshot,
            size,
            &DefaultIntrinsicMeasurer,
            &extents,
            Some(&diff),
        );
        let work = WORK.with(std::cell::Cell::get);
        assert_eq!(diff.operations().len(), 1, "{:?}", diff.operations());
        assert_eq!(snapshot, TreeSnapshot::from_node(&after).unwrap());
        let full = engine.layout_result_with(&snapshot, size, &DefaultIntrinsicMeasurer, &extents);
        assert_eq!(cache.result(), &full);
        work
    }

    /// L3.0.4 (L3-F30): one changed leaf among about 10^4 nodes costs at
    /// most the budgeted ratio more snapshot, diff, and layout work than among about
    /// 10^3 — the cost follows the change, not the tree. Counted in steps
    /// of work, not time.
    #[test]
    fn one_changed_leaf_costs_the_same_in_a_tree_ten_times_larger() {
        let budget = include_str!("../../../../budgets/core.toml");
        let max: f64 = budget
            .lines()
            .find(|line| line.starts_with("update_ratio_1e4_1e3"))
            .and_then(|line| line.split("max = ").nth(1))
            .and_then(|rest| rest.split([',', ' ', '}']).next())
            .and_then(|max| max.parse().ok())
            .expect("budgets/core.toml has update_ratio_1e4_1e3 = { max = N, ... }");
        let (small, large) = (update_work(3), update_work(4));
        #[allow(clippy::cast_precision_loss, reason = "step counts far below 2^52")]
        let ratio = large as f64 / small as f64;
        assert!(ratio <= max, "10^3: {small} steps, 10^4: {large} steps (budget x{max})");
    }

    #[test]
    fn an_update_that_would_fail_leaves_the_snapshot_as_it_was() {
        let before = Node::column("root", [Node::label("a", "a"), Node::label("b", "b")]);
        let mut snapshot = TreeSnapshot::from_node(&before).unwrap();
        let duplicate = Node::column("root", [Node::label("a", "a"), Node::label("a", "again")]);
        assert_eq!(
            snapshot.update(&duplicate, None),
            Err(TreeError::DuplicateNodeId(NodeId::from_key("a")))
        );
        assert_eq!(snapshot, TreeSnapshot::from_node(&before).unwrap());
    }
}

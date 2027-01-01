//! Bringing a snapshot up to date with the next tree by visiting only what
//! changed (L3-F30).
//!
//! A container's children are shared between the trees a component runtime
//! assembles (see [`crate::Children`]): a component that did not render
//! again hands back the very child list it handed back last time. A
//! snapshot keeps each container's child list as it last saw it, so when
//! the next tree's list is the same one, nothing below that container can
//! have changed, and the whole subtree is skipped. Holding the list is also
//! what makes the comparison sound: a list the snapshot still holds cannot
//! be freed and its address reused for a different one, and a list two
//! holders share is copied, never changed in place, when one of them
//! changes it.
//!
//! What is visited is the path to each change and the siblings along it,
//! plus the changed subtrees themselves — and where a list was made from
//! the one seen by replacing some children (see `Children::changed_from`),
//! only the children in the chunks it does not share with that one, rather
//! than every sibling; the result is exactly what
//! [`TreeSnapshot::from_node`] and [`TreeDiff::between`] would give, which
//! `tests/property_tests.rs` checks over random edits.

use std::collections::{HashMap, HashSet};

use super::diff::{Change, TreeDiff, TreeOp, classify, longest_in_order, tally};
use super::snapshot::{TreeNode, TreeSnapshot, map_node, next_generation, place_in_list};

/// A length mapping: its key, then how horizontal and vertical lengths map.
type Mapping<'a> = (u64, &'a dyn Fn(i32) -> i32, &'a dyn Fn(i32) -> i32);
use crate::identity::NodeId;
use crate::node::{Children, Node, TreeError};
use crate::style::Theme;

/// A container whose list an update looked at: its list (`None` for one
/// that is no longer a container) and its children now.
type Relisted = (NodeId, Option<Children>, Vec<NodeId>);

/// What one visited node contributes to an update.
struct Visit<'a> {
    node: &'a Node,
    parent: Option<NodeId>,
    index: usize,
    depth: usize,
    /// Whether `parent` is disabled.
    disabled: bool,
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
        self.update_with(root, theme, None)
    }

    /// [`Self::update`] for a host whose lengths are mapped at its
    /// boundary (a terminal's whole cells, see [`Self::map_lengths`]):
    /// each node visited is mapped by `horizontal` and `vertical`, as
    /// `map_lengths` would map it. `key` names the mapping — when it
    /// differs from the last update's, every node is mapped anew.
    ///
    /// # Errors
    ///
    /// Those of [`Self::update`].
    pub fn update_mapped(
        &mut self,
        root: &Node,
        theme: Option<&Theme>,
        key: u64,
        horizontal: &dyn Fn(i32) -> i32,
        vertical: &dyn Fn(i32) -> i32,
    ) -> Result<TreeDiff, TreeError> {
        self.update_with(root, theme, Some((key, horizontal, vertical)))
    }

    fn update_with(
        &mut self,
        root: &Node,
        theme: Option<&Theme>,
        mapping: Option<Mapping<'_>>,
    ) -> Result<TreeDiff, TreeError> {
        let old_root = self.children.get(&None).and_then(|roots| roots.first()).copied();
        let key = mapping.map(|(key, _, _)| key);
        if self.mapped
            || self.mapping != key
            || self.theme.as_ref() != theme
            || old_root != Some(root.id())
        {
            let mut next = match theme {
                Some(theme) => Self::from_node_with_theme(root, theme)?,
                None => Self::from_node(root)?,
            };
            if let Some((_, horizontal, vertical)) = mapping {
                for node in next.nodes.values_mut() {
                    map_node(node, horizontal, vertical);
                }
            }
            next.mapping = key;
            let diff = TreeDiff::between(self, &next);
            *self = next;
            return Ok(diff);
        }

        // Phase one: find what changed, changing nothing, so an error
        // leaves the snapshot as it was.
        let mut fresh: Vec<(TreeNode, usize)> = Vec::new();
        let mut visited: HashSet<NodeId> = HashSet::new();
        // Each container whose list was looked at: its list (None for one
        // that is no longer a container) and its children now.
        let mut lists: Vec<Relisted> = Vec::new();
        // Each container whose list changed only at some children, which
        // alone were visited: its list now, its children unchanged.
        let mut resourced: Vec<(NodeId, Children)> = Vec::new();
        let mut updates = Vec::new();
        let mut replaced = HashMap::new();
        let mut geometry = false;
        let mut pending = vec![Visit {
            node: root,
            parent: None,
            index: 0,
            depth: 0,
            disabled: false,
            list_count: None,
        }];
        while let Some(Visit { node, parent, index, depth, disabled, list_count }) = pending.pop() {
            tally(1);
            let id = node.id();
            if depth >= Node::MAX_DEPTH {
                return Err(TreeError::TooDeep { limit: Node::MAX_DEPTH });
            }
            if !visited.insert(id) {
                return Err(TreeError::DuplicateNodeId(id));
            }
            let mut next = TreeNode::from_node(node, parent, index, disabled);
            if let Some(theme) = theme {
                next.resolve_style(theme);
            }
            if let Some(count) = list_count {
                place_in_list(&mut next, count);
            }
            if let Some((_, horizontal, vertical)) = mapping {
                map_node(&mut next, horizontal, vertical);
            }
            let old = self.nodes.get(&id);
            let mut descend = true;
            let mut only = None;
            if let Some(old) = old {
                match classify(old, &next) {
                    Change::None => {}
                    change => {
                        geometry |= change == Change::Geometry;
                        updates.push(next.clone());
                        replaced.insert(id, old.clone());
                    }
                }
                // Same list, same place in the tree, and the same item
                // count and disabled state for what is inside to take from
                // it: nothing below changed.
                let same_list = match (node.child_list(), self.sources.get(&id)) {
                    (Some(list), Some(seen)) => list.same(seen),
                    (None, None) => true,
                    _ => false,
                };
                let same_place = self.depths.get(&id) == Some(&depth)
                    && old.disabled == next.disabled
                    && old.virtualization.map(|style| style.item_count)
                        == next.virtualization.map(|style| style.item_count);
                descend = !same_list || !same_place;
                // A list made from the one seen by replacing some children,
                // each keeping its id: only the chunks it does not share
                // with that one are visited, so a container costs its
                // changed children, not all it has.
                if descend && same_place {
                    only = changed_in_place(node, self.sources.get(&id));
                }
            }
            if descend {
                // A container that became a leaf under the same id has no
                // children now: its old ones are swept like any dropped.
                if node.child_list().is_none() && self.sources.contains_key(&id) {
                    lists.push((id, None, Vec::new()));
                }
                if let Some(list) = node.child_list() {
                    let count = next.virtualization.map(|style| style.item_count);
                    let indices = if let Some(changed) = only {
                        resourced.push((id, list.clone()));
                        changed
                    } else {
                        lists.push((id, Some(list.clone()), list.iter().map(Node::id).collect()));
                        (0..list.len()).collect()
                    };
                    for index in indices.into_iter().rev() {
                        pending.push(Visit {
                            node: &list[index],
                            parent: Some(id),
                            index,
                            depth: depth + 1,
                            disabled: next.disabled,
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
        let removed = self.swept(&lists, &visited);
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
        for (node, _) in &removals {
            self.count_shared(node.shared_id, -1);
        }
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
        // What a moved node was, for a backend that needs where it came from.
        for id in &moves {
            if let Some(old) = self.nodes.get(id) {
                replaced.entry(*id).or_insert_with(|| old.clone());
            }
        }
        let depth_of: HashMap<NodeId, usize> =
            fresh.iter().map(|(node, depth)| (node.id, *depth)).collect();
        inserts.sort_by_key(|node| depth_of.get(&node.id).copied().unwrap_or(0));

        for (id, list) in resourced {
            self.sources.insert(id, list);
        }
        for (id, list, children) in lists {
            if let Some(list) = list {
                self.sources.insert(id, list);
                self.children.insert(Some(id), children);
            } else {
                self.sources.remove(&id);
                self.children.remove(&Some(id));
            }
        }
        // A moved node's old list was looked at again (checked above), so
        // the lists just written no longer name it there.
        let mut placed: HashMap<NodeId, (Option<NodeId>, usize)> = HashMap::new();
        for (node, depth) in fresh {
            self.depths.insert(node.id, depth);
            placed.insert(node.id, (node.parent, node.index));
            self.count_shared(node.shared_id, 1);
            if let Some(old) = self.nodes.insert(node.id, node) {
                self.count_shared(old.shared_id, -1);
            }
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
        let from = self.generation;
        self.generation = next_generation();
        Ok(TreeDiff::new(operations, layout_dirty, (from, self.generation), replaced))
    }
}

impl TreeSnapshot {
    /// The old children of each container in `lists` not met again, and
    /// whatever under them was not met again either: what is gone.
    fn swept(&self, lists: &[Relisted], visited: &HashSet<NodeId>) -> Vec<NodeId> {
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
        removed
    }
}

/// The children of `node` that may differ from `seen`, the list the
/// snapshot holds for it, when each kept its id: only those need a visit.
fn changed_in_place(node: &Node, seen: Option<&Children>) -> Option<Vec<usize>> {
    let (list, seen) = (node.child_list()?, seen?);
    list.changed_from(seen, crate::reconcile::tally).filter(|changed| {
        changed.iter().all(|index| list.get(*index).map(Node::id) == seen.get(*index).map(Node::id))
    })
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
        if depth.is_multiple_of(2) {
            Node::row(path, children)
        } else {
            Node::column(path, children)
        }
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
        let child = copy.child_node_mut(*first).unwrap();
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

    /// L3-F30, the core pipeline's share of L3.0.4 (the end-to-end budget,
    /// through the component runtime and a backend, is `rustnative-headless`'s
    /// `one_click_costs_the_same_in_a_window_ten_times_larger`): one changed
    /// leaf among about 10^4 nodes costs at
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
        // Of two levels the second is half of the way, but no tenth of the tree.
        let max = if cfg!(miri) { 2.0 } else { max };
        let (small, large) = if cfg!(miri) {
            (update_work(1), update_work(2))
        } else {
            (update_work(3), update_work(4))
        };
        #[allow(clippy::cast_precision_loss, reason = "step counts far below 2^52")]
        let ratio = large as f64 / small as f64;
        assert!(ratio <= max, "{small} steps, {large} in a level more (budget x{max})");
    }

    /// Steps of snapshot, diff, and layout work for one leaf of a flat
    /// list of `width` given new text of the same size, changed in place
    /// as the component runtime splices a re-rendered child.
    fn wide_update_work(width: usize) -> usize {
        use crate::layout::{DefaultIntrinsicMeasurer, LayoutCache, LayoutEngine, Size};

        let before =
            Node::column("list", (0..width).map(|index| Node::label(format!("r{index}"), "same")));
        let mut after = before.clone();
        *after.child_node_mut(3).unwrap() = Node::label("r3", "SAME");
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

    /// One leaf changed in place in a flat list ten times wider costs the
    /// same snapshot, diff, and layout work: a container's width is not
    /// the change's cost (U20b re-review 4).
    #[test]
    fn one_changed_leaf_costs_the_same_in_a_list_ten_times_wider() {
        let width = if cfg!(miri) { 18 } else { 1_000 };
        let (small, large) = (wide_update_work(width), wide_update_work(10 * width));
        assert!(
            large <= small + small / 2,
            "{width} wide: {small} steps, ten times that: {large} steps"
        );
    }

    #[test]
    fn a_mapped_update_equals_a_fresh_snapshot_mapped_whole() {
        use crate::layout::{LayoutStyle, SizeMode};
        let cells = |x: i32| (x + 4) / 8 * 8;
        let rows = |y: i32| (y + 8) / 16 * 16;
        let view = |width: u32| {
            Node::column(
                "root",
                [
                    Node::label_with_layout(
                        "a",
                        "a",
                        LayoutStyle::new().width(SizeMode::Fixed(width)),
                    ),
                    Node::label("b", "b"),
                ],
            )
        };
        let mut snapshot = TreeSnapshot::from_node(&view(13)).unwrap();
        snapshot.update_mapped(&view(13), None, 1, &cells, &rows).unwrap();
        let diff = snapshot.update_mapped(&view(29), None, 1, &cells, &rows).unwrap();
        let mut full = TreeSnapshot::from_node(&view(29)).unwrap();
        full.map_lengths(cells, rows);
        assert_eq!(snapshot, full);
        assert!(diff.operations().iter().all(|op| matches!(op, TreeOp::Update(_))));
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

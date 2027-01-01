//! A container's children as a persistent sequence (L3-F30).
//!
//! The trees a component runtime assembles share every subtree that did not
//! change, and a snapshot holds the lists it saw, so a container's list is
//! almost always shared when one of its children is replaced. A flat list
//! would then be copied whole, and a click in a list ten times wider would
//! cost ten times as much. Here the list is a tree of small chunks: changing
//! one child copies the chunks on the path to it — at most [`WIDTH`]
//! entries per level — and shares the rest, and two lists made from each
//! other can be compared chunk by chunk, skipping every chunk they share.
//!
//! A list's shape follows from its length alone (every chunk is full but
//! the last at each level), and no operation changes a list's length
//! except emptying it, so two lists of the same length line up chunk for
//! chunk.

use std::sync::Arc;

use super::Node;

/// The most nodes a leaf chunk holds, and the most chunks a branch holds.
const WIDTH: usize = 16;

#[derive(Clone)]
enum Chunk {
    Leaf(Vec<Node>),
    /// Its length, and its chunks: all full but the last.
    Branch(usize, Vec<Arc<Chunk>>),
}

impl Chunk {
    fn len(&self) -> usize {
        match self {
            Self::Leaf(nodes) => nodes.len(),
            Self::Branch(len, _) => *len,
        }
    }

    /// How many entries copying this chunk copies.
    fn width(&self) -> usize {
        match self {
            Self::Leaf(nodes) => nodes.len(),
            Self::Branch(_, chunks) => chunks.len(),
        }
    }
}

/// A container's children (see [`crate::Column::children`]).
///
/// Cloning is constant-time: the clone shares the children until one of
/// the two is changed, and then only the part of the list on the path to
/// the changed child is copied, so the trees a component runtime assembles
/// from cached outputs share every subtree that did not change, whatever
/// a list's width (L3-F30). Read it like a slice: by index, with
/// [`Children::get`], or with [`Children::iter`].
///
/// Migration: [`crate::Column::children`] and [`crate::Row::children`]
/// returned `&[Node]` before this type; they return `&Children` now.
/// Indexing, `len`, `is_empty`, `get`, `first`, `last`, `iter` and
/// `for child in children` read as they did; code that needs a slice
/// takes [`Children::to_vec`].
#[derive(Clone, Default)]
pub struct Children {
    root: Option<Arc<Chunk>>,
}

/// The empty list a leaf's children read as.
pub(super) static EMPTY: Children = Children { root: None };

impl Children {
    /// How many children there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |root| root.len())
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// The child at `index`, if there is one.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Node> {
        let (leaf, at) = self.leaf_at(index)?;
        leaf.get(at)
    }

    /// The first child.
    #[must_use]
    pub fn first(&self) -> Option<&Node> {
        self.get(0)
    }

    /// The last child.
    #[must_use]
    pub fn last(&self) -> Option<&Node> {
        self.get(self.len().checked_sub(1)?)
    }

    /// The children in order.
    #[must_use]
    pub fn iter(&self) -> ChildrenIter<'_> {
        ChildrenIter { children: self, front: 0, back: self.len(), front_leaf: &[], back_leaf: &[] }
    }

    /// The children, copied into a vector.
    #[must_use]
    pub fn to_vec(&self) -> Vec<Node> {
        self.iter().cloned().collect()
    }

    /// The leaf holding `index`, and where in it the child is.
    fn leaf_at(&self, mut index: usize) -> Option<(&[Node], usize)> {
        let mut chunk = self.root.as_deref()?;
        if index >= chunk.len() {
            return None;
        }
        loop {
            match chunk {
                Chunk::Leaf(nodes) => return Some((nodes, index)),
                Chunk::Branch(_, chunks) => {
                    let span = chunks[0].len();
                    chunk = &chunks[index / span];
                    index %= span;
                }
            }
        }
    }

    /// The child at `index`, mutably: the chunks on the path to it are
    /// copied first where another list shares them, and nothing else is.
    pub(crate) fn get_mut(&mut self, mut index: usize) -> Option<&mut Node> {
        let root = self.root.as_mut()?;
        if index >= root.len() {
            return None;
        }
        let mut chunk = unshare(root);
        loop {
            match chunk {
                Chunk::Leaf(nodes) => return nodes.get_mut(index),
                Chunk::Branch(_, chunks) => {
                    let span = chunks[0].len();
                    let at = index / span;
                    index %= span;
                    chunk = unshare(&mut chunks[at]);
                }
            }
        }
    }

    /// Every child, mutably, in order: the whole list is copied first
    /// where another list shares it.
    pub(crate) fn each_mut(&mut self) -> std::vec::IntoIter<&mut Node> {
        let mut nodes = Vec::with_capacity(self.len());
        let mut pending: Vec<&mut Chunk> = self.root.as_mut().map(unshare).into_iter().collect();
        while let Some(chunk) = pending.pop() {
            match chunk {
                Chunk::Leaf(leaf) => nodes.extend(leaf.iter_mut()),
                Chunk::Branch(_, chunks) => pending.extend(chunks.iter_mut().rev().map(unshare)),
            }
        }
        nodes.into_iter()
    }

    /// Removes every child.
    pub(crate) fn clear(&mut self) {
        self.root = None;
    }

    /// Whether `self` and `other` are the same list — one shared, not two
    /// equal — so nothing in either can differ from the other.
    pub(crate) fn same(&self, other: &Self) -> bool {
        match (&self.root, &other.root) {
            (Some(one), Some(other)) => Arc::ptr_eq(one, other),
            (None, None) => true,
            _ => false,
        }
    }

    /// The indices of the children that may differ from `seen`'s, found by
    /// comparing the two lists chunk by chunk and skipping each chunk they
    /// share: when this list was made from `seen` by replacing some
    /// children, that is those children's chunks, not the whole list.
    /// `None` when the lengths differ (the lists do not line up). Calls
    /// `compared` with the entries of each chunk it reads, so the caller
    /// can count the work.
    ///
    /// Sound because whoever passes `seen` holds it: a chunk `seen` holds
    /// cannot be freed and its address reused, and a chunk two lists share
    /// is copied, never changed in place, when one of them changes it.
    pub(crate) fn changed_from(
        &self,
        seen: &Self,
        mut compared: impl FnMut(usize),
    ) -> Option<Vec<usize>> {
        if self.len() != seen.len() {
            return None;
        }
        let mut changed = Vec::new();
        let mut pending = match (&self.root, &seen.root) {
            (Some(one), Some(other)) => vec![(one, other, 0)],
            _ => Vec::new(),
        };
        while let Some((now, then, offset)) = pending.pop() {
            if Arc::ptr_eq(now, then) {
                continue;
            }
            compared(now.width());
            match (&**now, &**then) {
                (Chunk::Leaf(nodes), Chunk::Leaf(_)) => {
                    changed.extend(offset..offset + nodes.len());
                }
                (Chunk::Branch(_, now), Chunk::Branch(_, then)) if now.len() == then.len() => {
                    let span = now[0].len();
                    pending.extend(
                        now.iter()
                            .zip(then)
                            .enumerate()
                            .map(|(at, (now, then))| (now, then, offset + at * span)),
                    );
                }
                _ => return None,
            }
        }
        changed.sort_unstable();
        Some(changed)
    }

    /// The children of a list this one held the last reference to, leaving
    /// it empty; nothing of a part another list still shares. What lets a
    /// container drop a tree of any depth without recursing (L3-F8).
    pub(crate) fn take_unshared(&mut self) -> Vec<Node> {
        let mut nodes = Vec::new();
        let mut pending: Vec<Arc<Chunk>> = self.root.take().into_iter().collect();
        while let Some(chunk) = pending.pop() {
            match Arc::try_unwrap(chunk) {
                Ok(Chunk::Leaf(leaf)) => nodes.extend(leaf),
                Ok(Chunk::Branch(_, chunks)) => pending.extend(chunks),
                Err(_shared) => {}
            }
        }
        nodes
    }
}

/// `chunk`, copied first if another list shares it. The copy is counted as
/// visits (`crate::perf::visit`), one per entry copied, so a witness that
/// counts visits sees a copy that grows with a list's width (L3-F30).
fn unshare(chunk: &mut Arc<Chunk>) -> &mut Chunk {
    if Arc::get_mut(chunk).is_none() {
        crate::perf::visit(chunk.width());
    }
    Arc::make_mut(chunk)
}

impl From<Vec<Node>> for Children {
    fn from(nodes: Vec<Node>) -> Self {
        if nodes.is_empty() {
            return Self::default();
        }
        if nodes.len() <= WIDTH {
            return Self { root: Some(Arc::new(Chunk::Leaf(nodes))) };
        }
        let mut level = Vec::with_capacity(nodes.len().div_ceil(WIDTH));
        let mut nodes = nodes.into_iter().peekable();
        while nodes.peek().is_some() {
            level.push(Arc::new(Chunk::Leaf(nodes.by_ref().take(WIDTH).collect())));
        }
        while level.len() > 1 {
            let mut chunks = level.into_iter().peekable();
            let mut next = Vec::new();
            while chunks.peek().is_some() {
                let group: Vec<Arc<Chunk>> = chunks.by_ref().take(WIDTH).collect();
                let len = group.iter().map(|chunk| chunk.len()).sum();
                next.push(Arc::new(Chunk::Branch(len, group)));
            }
            level = next;
        }
        Self { root: level.pop() }
    }
}

impl FromIterator<Node> for Children {
    fn from_iter<I: IntoIterator<Item = Node>>(nodes: I) -> Self {
        Self::from(nodes.into_iter().collect::<Vec<_>>())
    }
}

impl std::ops::Index<usize> for Children {
    type Output = Node;

    /// Panics, as a slice does, when `index` is out of bounds.
    fn index(&self, index: usize) -> &Node {
        // Out of bounds, an empty slice does the panicking.
        let (leaf, at) = self.leaf_at(index).unwrap_or((&[], index));
        &leaf[at]
    }
}

impl PartialEq for Children {
    fn eq(&self, other: &Self) -> bool {
        // Two that are the same list are asked too, where that is a question
        // about what is in it.
        (self.same(other) && !super::notes_content())
            || (self.len() == other.len() && self.iter().eq(other.iter()))
    }
}

impl Eq for Children {}

impl std::fmt::Debug for Children {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'a> IntoIterator for &'a Children {
    type Item = &'a Node;
    type IntoIter = ChildrenIter<'a>;

    fn into_iter(self) -> ChildrenIter<'a> {
        self.iter()
    }
}

/// The children of a [`Children`] in order (see [`Children::iter`]).
#[derive(Clone)]
pub struct ChildrenIter<'a> {
    children: &'a Children,
    /// The next index from the front, and one past the next from the back.
    front: usize,
    back: usize,
    /// What remains of the leaf `front` is in, and of the one before
    /// `back`: each is read only while its index is in `front..back`.
    front_leaf: &'a [Node],
    back_leaf: &'a [Node],
}

impl<'a> Iterator for ChildrenIter<'a> {
    type Item = &'a Node;

    fn next(&mut self) -> Option<&'a Node> {
        if self.front >= self.back {
            return None;
        }
        if self.front_leaf.is_empty() {
            let (leaf, at) = self.children.leaf_at(self.front)?;
            self.front_leaf = &leaf[at..];
        }
        let (node, rest) = self.front_leaf.split_first()?;
        self.front_leaf = rest;
        self.front += 1;
        Some(node)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.back - self.front;
        (len, Some(len))
    }
}

impl DoubleEndedIterator for ChildrenIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.front >= self.back {
            return None;
        }
        if self.back_leaf.is_empty() {
            let (leaf, at) = self.children.leaf_at(self.back - 1)?;
            self.back_leaf = &leaf[..=at];
        }
        let (node, rest) = self.back_leaf.split_last()?;
        self.back_leaf = rest;
        self.back -= 1;
        Some(node)
    }
}

impl ExactSizeIterator for ChildrenIter<'_> {}

impl std::iter::FusedIterator for ChildrenIter<'_> {}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(count: usize) -> Vec<Node> {
        (0..count).map(|index| Node::label(format!("n{index}"), "x")).collect()
    }

    #[test]
    fn a_list_reads_back_as_it_was_built_at_every_length() {
        // The last has one level of chunks more, and for Miri too many nodes.
        let counts = [0, 1, 15, 16, 17, 255, 256, 257, 4_097];
        for &count in &counts[..counts.len() - usize::from(cfg!(miri))] {
            let nodes = labels(count);
            let children = Children::from(nodes.clone());
            assert_eq!(children.len(), count);
            assert!(children.iter().eq(nodes.iter()), "{count} in order");
            assert!(children.iter().rev().eq(nodes.iter().rev()), "{count} in reverse");
            for (index, node) in nodes.iter().enumerate() {
                assert_eq!(&children[index], node);
            }
            assert!(children.get(count).is_none());
            // Read from both ends at once, meeting in the middle.
            let mut both = children.iter();
            let mut seen = 0;
            while let (Some(_), Some(_)) = (both.next(), both.next_back()) {
                seen += 2;
            }
            assert!(seen == count || seen + 1 == count, "{seen} of {count}");
        }
    }

    #[test]
    fn changing_one_child_of_a_shared_list_copies_a_path_and_shows_only_its_chunk() {
        let (count, at) = if cfg!(miri) { (300, 123) } else { (10_000, 4_321) };
        let key = format!("n{at}");
        let before = Children::from(labels(count));
        let mut after = before.clone();
        let _before = crate::perf::take_visits();
        *after.get_mut(at).unwrap() = Node::label(key.clone(), "y");
        let copied = crate::perf::take_visits();
        // A leaf and one chunk per branch level, not all the nodes.
        assert!(!cfg!(debug_assertions) || (copied > 0 && copied <= 4 * WIDTH), "{copied}");
        assert_eq!(before[at], Node::label(key, "x"), "the shared list is unchanged");
        let changed = after.changed_from(&before, |_| {}).unwrap();
        assert!(changed.contains(&at) && changed.len() <= WIDTH, "{changed:?}");
        assert_eq!(after.changed_from(&after.clone(), |_| {}), Some(Vec::new()));
        assert_eq!(Children::from(labels(3)).changed_from(&before, |_| {}), None);
    }

    #[test]
    #[should_panic(expected = "index out of bounds")]
    fn indexing_past_the_end_panics_as_a_slice_does() {
        let children = Children::from(labels(300));
        let _past = &children[300];
    }

    #[test]
    fn every_child_mutably_is_every_child_in_order() {
        let mut children = Children::from(labels(300));
        let shared = children.clone();
        for (index, node) in children.each_mut().enumerate() {
            *node = Node::label(format!("m{index}"), "z");
        }
        for index in 0..300 {
            assert_eq!(children[index], Node::label(format!("m{index}"), "z"));
            assert_eq!(shared[index], Node::label(format!("n{index}"), "x"));
        }
    }
}

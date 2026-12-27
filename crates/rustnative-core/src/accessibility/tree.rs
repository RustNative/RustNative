//! The accessible projection of one rendered tree.
//!
//! [`AccessibilityTree`] answers the questions every backend's
//! accessibility bridge asks, once and portably, instead of each backend
//! re-deriving them from the raw [`TreeSnapshot`]:
//!
//! - **Which nodes are elements at all.** A node with
//!   [`AccessibilityRole::None`] is structure, not semantics: its children
//!   are presented as children of its nearest exposed ancestor, which is how
//!   every platform accessibility API treats a role-less container.
//! - **What a node is called.** [`AccessibilityTree::name_of`] applies the
//!   standard precedence (the same one WAI-ARIA's accessible-name
//!   computation uses): an explicit name, then the text of the node it is
//!   labelled by, then its own visible text.
//! - **What its relationships point at.** Only targets present in this
//!   render resolve; a dangling relationship is dropped rather than exposed
//!   as a reference to nothing.

use std::collections::HashMap;

use super::{AccessibilityInfo, AccessibilityRole, LiveRegion};
use crate::identity::NodeId;
use crate::node::NodeKind;
use crate::reconcile::TreeSnapshot;

/// A relationship kind, for [`AccessibilityTree::resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Relation {
    /// The node whose text labels this one.
    LabelledBy,
    /// Nodes whose text describes this one.
    DescribedBy,
    /// Nodes this one controls.
    Controls,
}

/// One exposed element of an [`AccessibilityTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleNode {
    /// The node's identity.
    pub id: NodeId,
    /// Its accessibility metadata.
    pub info: AccessibilityInfo,
    /// Its nearest *exposed* ancestor, or `None` at the top.
    pub parent: Option<NodeId>,
    /// Its visible text, if it has any.
    pub text: Option<String>,
    /// Whether it is disabled, itself or by a container it is in.
    pub disabled: bool,
}

/// The accessible projection of a [`TreeSnapshot`]. See the module
/// documentation.
///
/// # Example
///
/// ```
/// use rustnative_core::{
///     AccessibilityInfo, AccessibilityRole, AccessibilityTree, Node, NodeId, TreeSnapshot,
/// };
///
/// let tree = Node::column(
///     "form",
///     [
///         Node::label("caption", "Email address"),
///         Node::text_input("email", "").with_accessibility(
///             AccessibilityInfo::new(AccessibilityRole::TextInput)
///                 .labelled_by("caption")
///                 .focusable(true),
///         ),
///     ],
/// )
/// // A purely structural container: not an element of its own.
/// .with_accessibility(AccessibilityInfo::new(AccessibilityRole::None));
///
/// let snapshot = TreeSnapshot::from_node(&tree)?;
/// let accessible = AccessibilityTree::from_snapshot(&snapshot);
///
/// // The field is named by its label's text...
/// assert_eq!(accessible.name_of(NodeId::from_key("email")).as_deref(), Some("Email address"));
/// // ...and, with the column flattened away, both are top-level elements.
/// assert_eq!(accessible.roots().count(), 2);
///
/// // The same tree in markup:
/// let field = AccessibilityInfo::new(AccessibilityRole::TextInput).labelled_by("caption").focusable(true);
/// let markup = rustnative_core::rsx! {
///     <Column key="form" accessibility={AccessibilityInfo::new(AccessibilityRole::None)}>
///         <Label key="caption" text="Email address" />
///         <TextInput key="email" value="" accessibility={field} />
///     </Column>
/// };
/// assert_eq!(markup, tree);
/// # Ok::<(), rustnative_core::TreeError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccessibilityTree {
    nodes: HashMap<NodeId, AccessibleNode>,
    children: HashMap<Option<NodeId>, Vec<NodeId>>,
}

impl AccessibilityTree {
    /// Projects `snapshot`.
    #[must_use]
    pub fn from_snapshot(snapshot: &TreeSnapshot) -> Self {
        let mut tree = Self::default();
        // Preorder, so every node's exposed ancestor is resolved before it.
        let mut exposed_parent: HashMap<NodeId, Option<NodeId>> = HashMap::new();
        // A hidden node and everything inside it are not there for anyone:
        // not on screen, so not to assistive technology either.
        let mut hidden = std::collections::HashSet::new();
        for node in snapshot.ordered_nodes() {
            if node.hidden || node.parent.is_some_and(|parent| hidden.contains(&parent)) {
                hidden.insert(node.id);
                continue;
            }
            let inherited =
                node.parent.and_then(|parent| exposed_parent.get(&parent).copied()).flatten();
            let exposed = node.accessibility.role() != AccessibilityRole::None;
            // What this node's own children see as their exposed parent.
            exposed_parent.insert(node.id, if exposed { Some(node.id) } else { inherited });
            if !exposed {
                continue;
            }
            tree.children.entry(inherited).or_default().push(node.id);
            tree.nodes.insert(
                node.id,
                AccessibleNode {
                    id: node.id,
                    info: node.accessibility.clone(),
                    parent: inherited,
                    text: node.told_text().map(str::to_owned),
                    disabled: node.disabled,
                },
            );
        }
        tree
    }

    /// Brings this projection up to date with `snapshot`, which `diff`
    /// just brought to its current state (L3-F30): a node updated in place —
    /// exposed or not as before, hidden or not as before, under the same
    /// parent — has its element refreshed; every other node an operation
    /// touched is projected again with its subtree, and the element list of
    /// its nearest exposed ancestor is rebuilt; nothing else is visited.
    /// The result equals [`Self::from_snapshot`] of `snapshot`.
    pub fn update(&mut self, snapshot: &TreeSnapshot, diff: &crate::reconcile::TreeDiff) {
        use crate::reconcile::TreeOp;

        let mut touched = Vec::new();
        for operation in diff.operations() {
            match operation {
                TreeOp::Remove(node) => self.forget(node.id),
                // Exposed as before, in the same place: its element alone
                // changes, and no list does (a container's width is not
                // the cost of one child's update, U20b re-review 4).
                TreeOp::Update(node)
                    if diff.previous(node.id).is_some_and(|previous| {
                        previous.parent == node.parent
                            && previous.hidden == node.hidden
                            && (previous.accessibility.role() == AccessibilityRole::None)
                                == (node.accessibility.role() == AccessibilityRole::None)
                    }) =>
                {
                    if let Some(element) = self.nodes.get_mut(&node.id) {
                        element.info = node.accessibility.clone();
                        element.text = node.told_text().map(str::to_owned);
                        element.disabled = node.disabled;
                    }
                }
                TreeOp::Insert(node) | TreeOp::Update(node) => touched.push(node.id),
                TreeOp::Move { id, .. } => touched.push(*id),
            }
        }
        let mut lists = Vec::new();
        for id in touched {
            if !snapshot.contains(id) {
                continue;
            }
            // Out with whatever this subtree projected before.
            let mut pending = vec![id];
            while let Some(at) = pending.pop() {
                self.forget(at);
                pending.extend(snapshot.children_of(at).map(|child| child.id));
            }
            // Its place: hidden with an ancestor, or under the nearest
            // exposed one.
            let mut hidden = false;
            let mut exposed = None;
            let mut current = snapshot.get(id).and_then(|node| node.parent);
            while let Some(at) = current.and_then(|at| snapshot.get(at)) {
                hidden |= at.hidden;
                if exposed.is_none() && at.accessibility.role() != AccessibilityRole::None {
                    exposed = Some(at.id);
                }
                current = at.parent;
            }
            if !hidden {
                self.project(snapshot, id, exposed);
            }
            lists.push(exposed);
        }
        for parent in lists {
            self.relist(snapshot, parent);
        }
    }

    /// The nodes a backend re-reads after `diff` brought `snapshot` to its
    /// current state, rather than every node (L3-F30): those it inserted,
    /// updated or moved, the subtrees of updated and moved ones (whose
    /// exposure can follow theirs), and every node in `watched`. `watched`
    /// is kept up to date here: the nodes related to another node (whose
    /// name or relations can change when only that node does) or with
    /// virtual elements (whose bounds can change with layout alone). Each
    /// removed node is passed to `forget`.
    pub fn touched(
        snapshot: &TreeSnapshot,
        diff: &crate::reconcile::TreeDiff,
        watched: &mut std::collections::HashSet<NodeId>,
        mut forget: impl FnMut(NodeId),
    ) -> Vec<NodeId> {
        use crate::reconcile::TreeOp;

        let mut candidates = Vec::new();
        let mut subtrees = Vec::new();
        for operation in diff.operations() {
            match operation {
                TreeOp::Remove(node) => {
                    watched.remove(&node.id);
                    forget(node.id);
                }
                TreeOp::Insert(node) | TreeOp::Update(node) => {
                    let info = &node.accessibility;
                    if info.labelled_by_node().is_some()
                        || info.described_by_nodes().next().is_some()
                        || info.controls_nodes().next().is_some()
                        || !info.elements().is_empty()
                    {
                        watched.insert(node.id);
                    } else {
                        watched.remove(&node.id);
                    }
                    if matches!(operation, TreeOp::Update(_)) {
                        subtrees.push(node.id);
                    } else {
                        candidates.push(node.id);
                    }
                }
                TreeOp::Move { id, .. } => subtrees.push(*id),
            }
        }
        while let Some(id) = subtrees.pop() {
            candidates.push(id);
            subtrees.extend(snapshot.children_of(id).map(|child| child.id));
        }
        // ponytail: every watched node is re-read each render, a cost of
        // the related nodes, not the tree; a reverse index if a form with
        // thousands of labelled fields shows in a profile.
        candidates.extend(watched.iter().copied());
        let mut seen = std::collections::HashSet::new();
        candidates.retain(|id| seen.insert(*id));
        candidates
    }

    /// Removes `id`'s element, from its parent's list too.
    fn forget(&mut self, id: NodeId) {
        if let Some(node) = self.nodes.remove(&id) {
            if let Some(siblings) = self.children.get_mut(&node.parent) {
                siblings.retain(|sibling| *sibling != id);
                if siblings.is_empty() {
                    self.children.remove(&node.parent);
                }
            }
        }
        self.children.remove(&Some(id));
    }

    /// Projects `root`'s subtree, whose nearest exposed ancestor is
    /// `exposed`; the lists of exposed nodes inside it are filled here, and
    /// `exposed`'s own list is left to [`Self::relist`].
    fn project(&mut self, snapshot: &TreeSnapshot, root: NodeId, exposed: Option<NodeId>) {
        let mut pending = vec![(root, exposed)];
        let mut lists = Vec::new();
        while let Some((id, inherited)) = pending.pop() {
            let Some(node) = snapshot.get(id) else { continue };
            if node.hidden {
                continue;
            }
            let is_exposed = node.accessibility.role() != AccessibilityRole::None;
            if is_exposed {
                self.nodes.insert(
                    id,
                    AccessibleNode {
                        id,
                        info: node.accessibility.clone(),
                        parent: inherited,
                        text: node.told_text().map(str::to_owned),
                        disabled: node.disabled,
                    },
                );
            }
            let below = if is_exposed { Some(id) } else { inherited };
            let children = snapshot.children_of(id).map(|child| child.id).collect::<Vec<_>>();
            for child in children.into_iter().rev() {
                pending.push((child, below));
            }
            if is_exposed {
                lists.push(id);
            }
        }
        for id in lists {
            self.relist(snapshot, Some(id));
        }
    }

    /// Rebuilds `parent`'s element list: its exposed descendants reached
    /// through structure alone, in declarative order.
    fn relist(&mut self, snapshot: &TreeSnapshot, parent: Option<NodeId>) {
        let mut list = Vec::new();
        let mut pending: Vec<NodeId> = match parent {
            Some(id) => snapshot.children_of(id).map(|child| child.id).collect(),
            None => snapshot.root().map(|root| root.id).into_iter().collect(),
        };
        pending.reverse();
        while let Some(id) = pending.pop() {
            let Some(node) = snapshot.get(id) else { continue };
            if node.hidden {
                continue;
            }
            if node.accessibility.role() == AccessibilityRole::None {
                let mut children =
                    snapshot.children_of(id).map(|child| child.id).collect::<Vec<_>>();
                children.reverse();
                pending.extend(children);
            } else if self.nodes.contains_key(&id) {
                list.push(id);
            }
        }
        if list.is_empty() {
            self.children.remove(&parent);
        } else {
            self.children.insert(parent, list);
        }
    }

    /// The element for `id`, if it is exposed.
    #[must_use]
    pub fn node(&self, id: NodeId) -> Option<&AccessibleNode> {
        self.nodes.get(&id)
    }

    /// The exposed children of `id`, in declarative order.
    pub fn children(&self, id: NodeId) -> impl Iterator<Item = &AccessibleNode> {
        self.children_of(Some(id))
    }

    /// The top-level exposed elements, in declarative order.
    pub fn roots(&self) -> impl Iterator<Item = &AccessibleNode> {
        self.children_of(None)
    }

    fn children_of(&self, parent: Option<NodeId>) -> impl Iterator<Item = &AccessibleNode> {
        self.children.get(&parent).into_iter().flatten().filter_map(|id| self.nodes.get(id))
    }

    /// How many elements are exposed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether no element is exposed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The targets of `id`'s `relation` that are exposed elements of this
    /// tree, in declaration order. A target with
    /// [`AccessibilityRole::None`] is structure, not an element assistive
    /// technology could navigate to, so it does not resolve.
    #[must_use]
    pub fn resolve(&self, id: NodeId, relation: Relation) -> Vec<NodeId> {
        let Some(node) = self.nodes.get(&id) else {
            return Vec::new();
        };
        let targets: Vec<NodeId> = match relation {
            Relation::LabelledBy => node.info.labelled_by_node().into_iter().collect(),
            Relation::DescribedBy => node.info.described_by_nodes().collect(),
            Relation::Controls => node.info.controls_nodes().collect(),
        };
        targets.into_iter().filter(|target| self.nodes.contains_key(target)).collect()
    }

    /// The accessible name of `id`: its explicit name, else the name of the
    /// node it is labelled by, else its own visible text.
    #[must_use]
    pub fn name_of(&self, id: NodeId) -> Option<String> {
        self.name_with_depth(id, 0)
    }

    fn name_with_depth(&self, id: NodeId, depth: usize) -> Option<String> {
        let text = || self.nodes.get(&id)?.text.clone().filter(|text| !text.is_empty());
        self.given_name(id, depth).or_else(text)
    }

    /// The name `id` was given: its own, or that of its label.
    fn given_name(&self, id: NodeId, depth: usize) -> Option<String> {
        // A labelled-by chain is followed, but a cycle (A labelled by B
        // labelled by A) must terminate; two hops is what the ARIA
        // algorithm itself allows before falling back to content.
        const MAX_LABEL_HOPS: usize = 2;
        let node = self.nodes.get(&id)?;
        if let Some(name) = node.info.name_hint() {
            return Some(name.to_owned());
        }
        if depth < MAX_LABEL_HOPS {
            if let Some(label) = self.resolve(id, Relation::LabelledBy).first() {
                if let Some(name) = self.name_with_depth(*label, depth + 1) {
                    return Some(name);
                }
            }
        }
        None
    }

    /// What the live region `id` is announced by when it has no value: its
    /// name, or without one the text of the exposed elements in it, as
    /// `snapshot`, which this projects, has them. A host whose assistive
    /// technology reads the region itself gives it this name; for an element
    /// that is not a live region it is [`Self::name_of`].
    ///
    /// Of an element in the region its own name counts, else its text and
    /// that of what is in it. A value is not read: an element that has one
    /// and neither a name nor text (a progress bar) is passed over. Of what a
    /// person types in only the explicit name is read, never the text or what
    /// is in it: a text field, masked or not, a multiline text, a spinner, a
    /// date picker, and any node whose role is
    /// [`AccessibilityRole::TextInput`] or [`AccessibilityRole::SpinButton`].
    /// Left out is also an element that is a live region itself.
    /// The first [`Self::REGION_ELEMENTS`] elements are read, and the first
    /// [`Self::REGION_CHARS`] characters kept.
    #[must_use]
    pub fn live_name_of(&self, snapshot: &TreeSnapshot, id: NodeId) -> Option<String> {
        let own = self.nodes.get(&id)?;
        if own.info.live_region() == LiveRegion::Off {
            return self.name_of(id);
        }
        if typed_in(snapshot, own) {
            return self.given_name(id, 0);
        }
        let name = self.name_of(id).filter(|name| !name.is_empty());
        if name.is_some() {
            return name;
        }
        let mut said = String::new();
        let mut room = Self::REGION_CHARS;
        let mut elements = Self::REGION_ELEMENTS;
        let mut levels = vec![self.children(id)];
        while let Some(level) = levels.last_mut() {
            let Some(node) = level.next() else {
                levels.pop();
                continue;
            };
            if room == 0 || elements == 0 {
                break;
            }
            elements -= 1;
            if node.info.live_region() != LiveRegion::Off {
                continue;
            }
            let typed = typed_in(snapshot, node);
            let name = node.info.name_hint().filter(|name| !name.is_empty());
            let text = name.or(node.text.as_deref().filter(|_| !typed)).unwrap_or_default();
            if !said.is_empty() && !text.is_empty() {
                said.push(' ');
            }
            for letter in text.chars().take(room) {
                said.push(letter);
                room -= 1;
            }
            if name.is_none() && !typed {
                levels.push(self.children(node.id));
            }
        }
        (!said.is_empty()).then_some(said)
    }

    /// How many elements in a live region [`Self::live_name_of`] reads.
    pub const REGION_ELEMENTS: usize = 100;

    /// How many characters of them it keeps.
    pub const REGION_CHARS: usize = 1_000;

    /// Every exposed element.
    pub(crate) fn ids(&self) -> impl ExactSizeIterator<Item = NodeId> {
        self.nodes.keys().copied()
    }

    /// Where `id` is in the tree: its index and those of its ancestors, the
    /// outermost first, so that places compare in the order of the tree.
    pub(crate) fn place_of(&self, id: NodeId) -> Vec<usize> {
        let mut place = Vec::new();
        let mut current = self.nodes.get(&id);
        while let Some(node) = current {
            let siblings = self.children.get(&node.parent);
            let index = siblings.and_then(|all| all.iter().position(|sibling| *sibling == node.id));
            place.push(index.unwrap_or_default());
            current = node.parent.and_then(|parent| self.nodes.get(&parent));
        }
        place.reverse();
        place
    }
}

/// Whether a person types in `element`: its text, and what is in it, is
/// theirs and is not read out.
fn typed_in(snapshot: &TreeSnapshot, element: &AccessibleNode) -> bool {
    matches!(element.info.role(), AccessibilityRole::TextInput | AccessibilityRole::SpinButton)
        || snapshot.get(element.id).is_none_or(|node| {
            node.kind == NodeKind::TextInput
                || node.control.as_ref().is_some_and(crate::control::Control::is_typed_in)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::Node;

    fn project(node: &Node) -> AccessibilityTree {
        AccessibilityTree::from_snapshot(&TreeSnapshot::from_node(node).unwrap())
    }

    #[test]
    fn role_less_containers_are_flattened_into_their_exposed_ancestor() {
        let tree = project(&Node::column(
            "root",
            [Node::column("wrapper", [Node::button("a", "A"), Node::button("b", "B")])
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::None))],
        ));
        let root = NodeId::from_key("root");
        let children: Vec<_> = tree.children(root).map(|node| node.id).collect();
        assert_eq!(children, [NodeId::from_key("a"), NodeId::from_key("b")]);
        assert!(tree.node(NodeId::from_key("wrapper")).is_none());
        assert_eq!(tree.node(NodeId::from_key("a")).unwrap().parent, Some(root));
    }

    #[test]
    fn names_follow_explicit_then_label_then_text() {
        let tree = project(&Node::column(
            "root",
            [
                Node::label("caption", "Caption text"),
                Node::button("explicit", "Visible").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Button).name("Named"),
                ),
                Node::text_input("labelled", "").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).labelled_by("caption"),
                ),
                Node::button("plain", "Plain text"),
            ],
        ));
        assert_eq!(tree.name_of(NodeId::from_key("explicit")).as_deref(), Some("Named"));
        assert_eq!(tree.name_of(NodeId::from_key("labelled")).as_deref(), Some("Caption text"));
        assert_eq!(tree.name_of(NodeId::from_key("plain")).as_deref(), Some("Plain text"));
    }

    #[test]
    fn a_labelling_cycle_terminates() {
        let tree = project(&Node::column(
            "root",
            [
                Node::text_input("a", "").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).labelled_by("b"),
                ),
                Node::text_input("b", "").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).labelled_by("a"),
                ),
            ],
        ));
        assert_eq!(tree.name_of(NodeId::from_key("a")), None, "no name, and no infinite loop");
    }

    #[test]
    fn dangling_relationships_do_not_resolve() {
        let tree = project(&Node::column(
            "root",
            [Node::button("b", "B").with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::Button)
                    .described_by("gone")
                    .described_by("root"),
            )],
        ));
        assert_eq!(
            tree.resolve(NodeId::from_key("b"), Relation::DescribedBy),
            [NodeId::from_key("root")]
        );
    }
    #[test]
    fn a_hidden_subtree_is_not_exposed() {
        use crate::node::Node;
        let tree = Node::column(
            "root",
            [
                Node::button("shown", "Shown"),
                Node::column("screen", [Node::button("inside", "Inside")]).hidden(true),
            ],
        );
        let snapshot = TreeSnapshot::from_node(&tree).unwrap();
        let accessible = AccessibilityTree::from_snapshot(&snapshot);
        assert!(accessible.node(NodeId::from_key("shown")).is_some());
        assert!(accessible.node(NodeId::from_key("screen")).is_none());
        assert!(accessible.node(NodeId::from_key("inside")).is_none(), "nor anything inside it");
    }

    /// What a backend's commit re-reads: the nodes the diff touched, the
    /// subtree of an updated one, and every node labelled by another —
    /// not the rest of the tree.
    #[test]
    fn a_commit_re_reads_what_the_diff_touched_and_the_labelled_nodes() {
        let view = |caption: &str, title: &str| {
            Node::column(
                "root",
                [
                    Node::label("caption", caption),
                    Node::text_input("field", "").with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::TextInput).labelled_by("caption"),
                    ),
                    Node::column("panel", [Node::label("title", title), Node::button("ok", "OK")]),
                    Node::column(
                        "rest",
                        (0..50).map(|index| Node::label(format!("l{index}"), "x")),
                    ),
                ],
            )
        };
        let mut snapshot = TreeSnapshot::default();
        let mut watched = std::collections::HashSet::new();
        let first = snapshot.update(&view("Name", "Title"), None).unwrap();
        let all = AccessibilityTree::touched(&snapshot, &first, &mut watched, |_| {});
        assert_eq!(all.len(), snapshot.len(), "the first diff inserts everything");
        assert_eq!(watched, [NodeId::from_key("field")].into());

        // The caption changes: the field it names is re-read with it.
        let diff = snapshot.update(&view("Full name", "Title"), None).unwrap();
        let mut forgotten = Vec::new();
        let touched =
            AccessibilityTree::touched(&snapshot, &diff, &mut watched, |id| forgotten.push(id));
        let touched: std::collections::HashSet<NodeId> = touched.into_iter().collect();
        assert_eq!(touched, [NodeId::from_key("caption"), NodeId::from_key("field")].into());
        assert_eq!(forgotten, []);

        // An update re-reads its subtree; a removal is forgotten.
        let diff = snapshot
            .update(
                &Node::column(
                    "root",
                    [
                        Node::label("caption", "Full name"),
                        Node::column("panel", [Node::label("title", "Title")]).hidden(true),
                        Node::column(
                            "rest",
                            (0..50).map(|index| Node::label(format!("l{index}"), "x")),
                        ),
                    ],
                ),
                None,
            )
            .unwrap();
        let mut forgotten = Vec::new();
        let touched =
            AccessibilityTree::touched(&snapshot, &diff, &mut watched, |id| forgotten.push(id));
        let touched: std::collections::HashSet<NodeId> = touched.into_iter().collect();
        assert!(touched.contains(&NodeId::from_key("panel")));
        assert!(touched.contains(&NodeId::from_key("title")), "inside the updated panel");
        assert!(!touched.contains(&NodeId::from_key("l7")), "nothing touched the rest");
        forgotten.sort();
        let mut expected = vec![NodeId::from_key("field"), NodeId::from_key("ok")];
        expected.sort();
        assert_eq!(forgotten, expected);
        assert!(watched.is_empty(), "the labelled field is gone");
    }
}

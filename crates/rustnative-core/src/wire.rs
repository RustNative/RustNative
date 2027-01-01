//! The tree on the wire (`PLAN.md` Milestones 49 and 55): a [`Node`] as
//! serializable data, for a server-only component's output and a
//! server-interactive screen's updates. The client turns a [`WireNode`]
//! back into a `Node` and hands it to the ordinary reconciler, so a tree
//! rendered elsewhere is diffed and realized exactly like a local one.
//!
//! What travels: every node kind's content (text, values, tabs, controls,
//! a foreign kind), keys, layout, container style, grids and virtual
//! lists, the accessibility role, name, description, focusability, and
//! whether the control is read-only, input interest, and the disabled,
//! hidden, opacity, item index, command, cursor, and shared-identity
//! modifiers. What does not: a canvas's draw list (a drawing is the
//! client's to make), and compiled style — the client's own theme styles
//! what the server sends, as it styles everything else.
//!
//! A tree on the wire is at most [`WireNode::MAX_DEPTH`] levels deep, fewer
//! than one on a screen may be ([`Node::MAX_DEPTH`]): its reader stops at 128
//! nested JSON values, and a level takes two. [`WireNode::from_node`] cuts a
//! deeper one there, so that nothing is sent that cannot be read. A server
//! component whose output is deeper answers an error instead, and a Live
//! session shows what is left and says so in the log.
//!
//! A wire is untrusted in both directions (`L3.9.5`), so nothing read off
//! one gains more than plain nodes would:
//!
//! - **Host content.** A `Foreign` kind becomes a foreign node only when
//!   the receiver allows that kind ([`WireNode::into_node_allowing`]);
//!   [`WireNode::into_node`] allows none, so a tree from a compromised
//!   server cannot open a web view or the camera (`L3-F34`). A refused one
//!   becomes an empty native surface.
//! - **Commands.** A command name binds the node to a command this process
//!   has declared ([`accept_commands`], and every command a component
//!   declares); any other name is dropped rather than kept, so names off a
//!   wire never fill a table (`L3-RP3`).
//! - **Keys.** An event from a peer names its target by key; [`WireKeys`]
//!   resolves it against the keys that peer was actually sent, and refuses
//!   the rest without interning anything (`L3-F33`). [`key_of`] gives two
//!   nodes two keys (`L3-RP10`).
//!
//! Migration (2026-12, `U37`): `wire::node_id` is gone — resolve a key
//! with [`WireKeys::node`] over the tree that was sent, or build an
//! identity with [`crate::NodeId::in_component`]; `into_node` turns a
//! `Foreign` kind into an empty surface, so a receiver that hosts foreign
//! content names the kinds with [`WireNode::into_node_allowing`]; a tree
//! bound to a command reaches the receiver bound only if the receiver
//! declared that command (or [`accept_commands`]); a root node whose key
//! holds a `~` or starts with `#` travels with a leading `~`.
//!
//! Migration (2026-12): [`WireNode`] has a field `secret`, which code that
//! builds one sets: `false`, or `true` for a node that draws the text typed in
//! it and is masked ([`Node::masked`]). And a field `read_only`: `false`, or
//! `true` for a control whose value a person cannot change.
//!
//! ```
//! use rustnative_core::wire::WireNode;
//! use rustnative_core::Node;
//!
//! let tree = Node::column("list", [Node::label("title", "Notes"), Node::button("add", "Add")]);
//! let json = serde_json::to_string(&WireNode::from_node(&tree)).unwrap();
//! let back = serde_json::from_str::<WireNode>(&json).unwrap().into_node();
//! assert_eq!(back, tree);
//!
//! // The same tree in markup:
//! let markup = rustnative_core::rsx! {
//!     <Column key="list">
//!         <Label key="title" text="Notes" />
//!         <Button key="add" text="Add" />
//!     </Column>
//! };
//! assert_eq!(back, markup);
//! ```

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::accessibility::{AccessibilityInfo, AccessibilityRole, RelationTarget};
use crate::command::CommandId;
use crate::control::Control;
use crate::identity::{ComponentId, NodeId};
use crate::input::{Cursor, GesturePolicy, InputInterest};
use crate::layout::{ColumnStyle, GridStyle, LayoutStyle, RowStyle};
use crate::node::{Field, Node};
use crate::virtualization::VirtualListStyle;

mod place;

pub use place::{WirePlace, WireTraits, session_capabilities};

/// What kind of node, with its content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireKind {
    /// A label.
    Label {
        /// Its text.
        text: String,
    },
    /// A button.
    Button {
        /// Its text.
        text: String,
    },
    /// A text input: its value, and whether that is a secret.
    TextInput(Field),
    /// A tab bar.
    TabBar {
        /// The labels.
        labels: Vec<String>,
        /// The selected tab.
        selected: usize,
    },
    /// A native control.
    Control {
        /// Which, and its state.
        control: Control,
    },
    /// A canvas (its drawing does not travel).
    Canvas,
    /// A native surface for the application's own renderer.
    Surface,
    /// A foreign object of `foreign` kind.
    Foreign {
        /// Its kind.
        foreign: String,
    },
    /// A column.
    Column {
        /// Its style.
        style: ColumnStyle,
        /// Its grid tracks, if it is a grid.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grid: Option<GridStyle>,
        /// Its children.
        children: Vec<WireNode>,
    },
    /// A row.
    Row {
        /// Its style.
        style: RowStyle,
        /// Its children.
        children: Vec<WireNode>,
    },
}

/// A node as data; see the [module documentation](self).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is a field of the frozen Live wire, by its own name"
)]
pub struct WireNode {
    /// Its key.
    pub key: String,
    /// Its kind and content.
    #[serde(flatten)]
    pub content: WireKind,
    /// Its layout.
    pub layout: LayoutStyle,
    /// Its accessible role.
    pub role: AccessibilityRole,
    /// Its accessible name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its accessible description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether it takes focus.
    #[serde(default)]
    pub focusable: bool,
    /// Disabled.
    #[serde(default)]
    pub disabled: bool,
    /// Hidden.
    #[serde(default)]
    pub hidden: bool,
    /// Its opacity.
    #[serde(default = "one")]
    pub opacity: f32,
    /// Its index in a virtual list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_index: Option<usize>,
    /// Its virtual-list settings, if it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtualization: Option<VirtualListStyle>,
    /// The command it invokes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Its pointer cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
    /// Its shared identity's key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_id: Option<String>,
    /// The advanced input it wants delivered (`L3-RP10`).
    #[serde(default, skip_serializing_if = "WireInput::is_none")]
    pub input: WireInput,
    /// Whether a secret is typed in it ([`Node::masked`]), of a node that draws
    /// its own text; a text input's content says it itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// Whether a person can read its value and not change it
    /// ([`AccessibilityInfo::read_only`]). An older sender does not say
    /// so, and an older reader shows the control as one to change; what is
    /// done to it is refused by the server alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}

const fn one() -> f32 {
    1.0
}

/// A node's [`InputInterest`] as data: the input it wants delivered, and
/// who wins a gesture conflict.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WireInput {
    /// The kinds of input it wants, each named once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wants: Vec<WireWant>,
    /// Who wins a gesture conflict.
    #[serde(default)]
    pub policy: WireGesturePolicy,
}

/// One kind of input a node can want delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireWant {
    /// Pointer events.
    Pointer,
    /// Wheel and trackpad scrolling.
    Wheel,
    /// Recognized gestures.
    Gestures,
    /// Drops.
    DropTarget,
    /// Gamepad input.
    Gamepad,
}

/// [`GesturePolicy`] as data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireGesturePolicy {
    /// [`GesturePolicy::Exclusive`].
    #[default]
    Exclusive,
    /// [`GesturePolicy::DeferToHost`].
    DeferToHost,
    /// [`GesturePolicy::Simultaneous`].
    Simultaneous,
}

impl WireInput {
    fn of(input: InputInterest) -> Self {
        let wants = [
            (input.wants_pointer(), WireWant::Pointer),
            (input.wants_wheel(), WireWant::Wheel),
            (input.wants_gestures(), WireWant::Gestures),
            (input.wants_drop(), WireWant::DropTarget),
            (input.wants_gamepad(), WireWant::Gamepad),
        ]
        .into_iter()
        .filter_map(|(wanted, want)| wanted.then_some(want))
        .collect();
        let policy = match input.policy() {
            GesturePolicy::Exclusive => WireGesturePolicy::Exclusive,
            GesturePolicy::DeferToHost => WireGesturePolicy::DeferToHost,
            GesturePolicy::Simultaneous => WireGesturePolicy::Simultaneous,
        };
        Self { wants, policy }
    }

    fn interest(&self) -> InputInterest {
        let input = InputInterest::new().gesture_policy(match self.policy {
            WireGesturePolicy::Exclusive => GesturePolicy::Exclusive,
            WireGesturePolicy::DeferToHost => GesturePolicy::DeferToHost,
            WireGesturePolicy::Simultaneous => GesturePolicy::Simultaneous,
        });
        self.wants.iter().fold(input, |input, want| match want {
            WireWant::Pointer => input.pointer(),
            WireWant::Wheel => input.wheel(),
            WireWant::Gestures => input.gestures(),
            WireWant::DropTarget => input.drop_target(),
            WireWant::Gamepad => input.gamepad(),
        })
    }

    fn is_none(&self) -> bool {
        *self == Self::default()
    }
}

/// A node's key on the wire: its local key, prefixed `owner~` when a
/// component (not the root) owns it, so an event naming it finds the same
/// node when it comes back (see [`WireKeys`]). A local key that could be
/// read as something else (one with a `~`, or one starting with `#`, the
/// form of a node without a key) is escaped with a leading `~`
/// (`L3-RP10`).
///
/// A node read off a wire ([`WireNode::into_node`]) keeps the key it
/// arrived under. A server root key (a plain key, or one escaped with a
/// leading `~`) is read as the receiver's own root key, by design, so a
/// tree that makes a round trip comes back equal; it is then keyed as the
/// receiver's own node of that key is. Any other wire key keeps an id of
/// its own: unmounted (a tree straight off a wire), `key_of` gives that key
/// back unchanged, so a tree that makes a second trip names each node
/// exactly as the sender did; mounted in a component tree (which scopes
/// every such node, under the root component too), it is written
/// `owner~#~key`. An own key never takes that form (an own `#` is always
/// followed by digits, an escaped key starts with `~`), so two mounts of
/// one server node, or such a server key and a key of the receiver's own,
/// get two keys (U37 fix round 2, R1). What a client sends back to the
/// server is [`arrived_key`], which ignores where the node is mounted.
///
/// So two nodes get two keys exactly when they have two ids: within one
/// component tree, a server root key mounted next to the receiver's own
/// node of that key in one component is that node, which the render
/// reports as a duplicate key (U37 fix round 3, N3).
#[must_use]
pub fn key_of(id: NodeId) -> String {
    key_under(id, id.owner().map(|owner| owner.get().to_string()).as_deref())
}

/// [`key_of`], with what the component that owns `id` is called.
fn key_under(id: NodeId, owner: Option<&str>) -> String {
    let (between, local) = match (id.wire_key(), id.local_key()) {
        (Some(key), _) => ("~#~", key),
        (None, Some(key)) => ("~", escaped(key)),
        (None, None) => ("~", format!("#{}", id.get())),
    };
    match owner {
        Some(owner) => format!("{owner}{between}{local}"),
        None => local,
    }
}

/// What the components of a subtree are called where two trees render it: a
/// page, and the session or module that goes on with it. The number
/// [`key_of`] writes is one tree's own, so the other would name every node of
/// a child component differently (`L7-F17`).
///
/// A component goes by its key path below the subtree's root (`/form/size`),
/// so a page, a session and the instance that takes the session over after a
/// deploy agree. A name is one component's for good ([`Self::after`]): one
/// that comes to the path of an earlier one goes by its number, and nothing
/// addressed to the other reaches it.
///
/// ```
/// use rustnative_core::wire::{ComponentNames, key_of};
/// use rustnative_core::NodeId;
///
/// let add = NodeId::from_key("add");
/// assert_eq!(ComponentNames::default().key_of(add), key_of(add));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComponentNames {
    names: Arc<HashMap<ComponentId, String>>,
    /// The hashes of the names given so far. Two names with one hash cost the
    /// second its name, no more.
    given: Arc<HashSet<u64>>,
}

/// The longest name: with a longer one a node's key could be longer than a
/// peer takes.
const MAX_NAME: usize = 512;

/// How many names are remembered. A component mounted after that many goes by
/// its number; those of the first view all have names, however many they are.
/// Nor does the memory go with a session to another instance (a deploy).
const MAX_GIVEN: usize = 4096;

impl ComponentNames {
    /// The components at `paths` below their subtree's root (`/form/size`,
    /// the root's own is empty).
    pub(crate) fn below<'a>(paths: impl Iterator<Item = (ComponentId, &'a str)>) -> Self {
        let name = |path: &str| {
            // Unlike a number it could hold what ends it, or a space, which
            // in a list of element ids ends the id.
            let mut name = String::with_capacity(path.len());
            for character in path.chars() {
                if character == '~' || character.is_whitespace() {
                    name.push('%');
                    name.push_str(&u32::from(character).to_string());
                    name.push(';');
                } else {
                    name.push(character);
                }
            }
            (name.len() <= MAX_NAME).then_some(name)
        };
        let names: HashMap<_, _> = paths.filter_map(|(id, path)| Some((id, name(path)?))).collect();
        let given = names.values().map(|name| hash_of(name)).collect();
        Self { names: Arc::new(names), given: Arc::new(given) }
    }

    /// The names of the next view of the tree that `before` named: a component
    /// that was in it keeps its name, and one mounted since goes by its number
    /// where any before it had its path.
    #[must_use]
    pub fn after(self, before: &Self) -> Self {
        let mut given = Arc::clone(&before.given);
        let mut names = Arc::unwrap_or_clone(self.names);
        for (id, name) in &mut names {
            let hash = hash_of(name);
            if let Some(was) = before.names.get(id) {
                name.clone_from(was);
            } else if before.given.contains(&hash) || before.given.len() >= MAX_GIVEN {
                *name = id.get().to_string();
            } else {
                Arc::make_mut(&mut given).insert(hash);
            }
        }
        Self { names: Arc::new(names), given }
    }

    /// The components that have a name here, the root among them.
    pub fn components(&self) -> impl Iterator<Item = ComponentId> + '_ {
        self.names.keys().copied()
    }

    /// [`key_of`] with these names: the root's nodes go by their keys alone.
    #[must_use]
    pub fn key_of(&self, id: NodeId) -> String {
        match id.owner().and_then(|owner| self.names.get(&owner)) {
            Some(name) => key_under(id, Some(name.as_str()).filter(|name| !name.is_empty())),
            None => key_of(id),
        }
    }
}

fn hash_of(name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

/// The key a node read off a wire arrived under, whatever component of the
/// receiver's own it is mounted under: what a client names the node by in
/// an event it sends back (`L3-RP10`, U37 fix round 1). `None` for a node
/// with no key (one the receiver made itself, not read off a wire).
///
/// ```
/// use rustnative_core::wire::{WireNode, arrived_key};
/// use rustnative_core::Node;
///
/// // single-syntax: the example is about the key a node arrived under, not about writing a tree.
/// let mut wire = WireNode::from_node(&Node::button("x", "X"));
/// wire.key = "7~save".into(); // a server component's node
/// let node = wire.into_node();
/// assert_eq!(arrived_key(node.id()).as_deref(), Some("7~save"));
/// assert_eq!(WireNode::from_node(&node).key, "7~save");
/// ```
#[must_use]
pub fn arrived_key(id: NodeId) -> Option<String> {
    id.wire_key().or_else(|| id.local_key().map(escaped))
}

/// A root node's local key as [`key_of`] writes it.
fn escaped(key: String) -> String {
    if needs_escape(&key) { format!("~{key}") } else { key }
}

/// Whether a local key could be read as a scoped or keyless one.
fn needs_escape(key: &str) -> bool {
    key.contains('~') || key.starts_with('#')
}

/// What the key of a node outside the reader's own tree begins with, where
/// a [`RelationTarget`] names it on a wire: then [`key_of`] of that
/// node. [`key_of`] writes a digit after the `#` of a node without a key,
/// and escapes a key that starts with one, so no node has such a key.
const OUTSIDE: &str = "#^";

/// A relationship's target as props carry it: a key of the component that
/// declares the relationship, or (`placed`) a node of the sender's tree.
fn relation_key(id: NodeId, placed: bool) -> String {
    let key = key_of(id);
    // One read off a wire already says so, and goes on unchanged.
    if placed && !key.starts_with(OUTSIDE) { format!("{OUTSIDE}{key}") } else { key }
}

/// What [`relation_key`] wrote, or `None` for a text it never writes.
fn read_relation_key(key: &str) -> Option<(NodeId, bool)> {
    if key.strip_prefix(OUTSIDE).is_some_and(|node| !node.is_empty()) {
        return Some((NodeId::outside(key), true));
    }
    let local = own_key(key)?;
    Some((NodeId::from_key(local), false))
}

// Here and not beside the type: this is where a key on a wire is written and
// read, and `semantics` is above it in the crate's module map.
impl Serialize for RelationTarget {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&relation_key(self.id, self.placed))
    }
}

/// For props of one's own. A target outside the reader's tree is kept for the
/// rest of the program, so one that a stranger sends does not belong here:
/// each new text would stay.
impl<'de> Deserialize<'de> for RelationTarget {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        let (id, placed) = read_relation_key(&key).ok_or_else(|| {
            serde::de::Error::invalid_value(serde::de::Unexpected::Str(&key), &"a relation target")
        })?;
        Ok(Self { id, placed })
    }
}

/// The local key a root key on a wire stands for ([`key_of`]'s plain or
/// escaped form), or `None` for any other key.
fn own_key(key: &str) -> Option<&str> {
    match key.strip_prefix('~') {
        Some(local) => needs_escape(local).then_some(local),
        None => (!needs_escape(key)).then_some(key),
    }
}

/// The identity a node read off a wire gets for `key`: a root key the
/// sender wrote ([`key_of`]'s plain or escaped form) is the receiver's own
/// key of that name, so a tree that makes the trip equals the one sent;
/// any other key (a component's node, a node without a key, a form
/// [`key_of`] never writes) gets an identity of its own that gives the key
/// back. Neither is pinned (see `NodeId::from_key`).
pub(crate) fn wire_id(key: &str) -> NodeId {
    match own_key(key) {
        Some(local) => NodeId::from_wire(local, true),
        None => NodeId::from_wire(key, false),
    }
}

/// The keys of the nodes a peer was sent ([`key_of`]), and the nodes they
/// name: what an event from that peer is resolved against (`L3-F33`).
///
/// A key the peer was not sent names nothing — it is neither parsed into
/// an identity nor interned — so a peer can address exactly the nodes it
/// was shown, and sending made-up keys costs the receiver nothing.
///
/// <!-- single-syntax: the example is about wire keys, which are the same for a tree from either syntax -->
/// ```
/// use rustnative_core::wire::{WireKeys, key_of};
/// use rustnative_core::Node;
///
/// let button = Node::button("add", "Add");
/// let add = button.id();
/// let tree = Node::column("list", [button]);
/// let keys = WireKeys::of(&tree);
/// assert_eq!(keys.node(&key_of(add)), Some(add));
/// assert_eq!(keys.node("7~approve"), None, "never sent");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WireKeys {
    nodes: HashMap<String, NodeId>,
    /// Each sent node's virtual elements, at any depth.
    elements: HashSet<(NodeId, NodeId)>,
    /// What the peer calls the components.
    names: ComponentNames,
}

impl WireKeys {
    /// The keys of `tree` and every node in it.
    #[must_use]
    pub fn of(tree: &Node) -> Self {
        Self::named(tree, &ComponentNames::default())
    }

    /// The keys of `tree` and every node in it, where its components go by
    /// `names`.
    #[must_use]
    pub fn named(tree: &Node, names: &ComponentNames) -> Self {
        fn walk(
            node: NodeId,
            elements: &[crate::accessibility::VirtualElement],
            into: &mut HashSet<(NodeId, NodeId)>,
        ) {
            for element in elements {
                into.insert((node, element.id()));
                walk(node, element.info().elements(), into);
            }
        }
        let mut nodes = HashMap::new();
        let mut elements = HashSet::new();
        tree.visit(&mut |node, _, _| {
            nodes.insert(names.key_of(node.id()), node.id());
            walk(node.id(), node.accessibility().elements(), &mut elements);
        });
        Self { nodes, elements, names: names.clone() }
    }

    /// The virtual element `key` names on `node`, if the peer was sent a
    /// node that exposes it (`L3-F33`): an element of another node, or one
    /// no node has, names nothing, and nothing is interned.
    #[must_use]
    pub fn element(&self, node: NodeId, key: &str) -> Option<NodeId> {
        let element = NodeId::lookup_key(key)?;
        self.elements.contains(&(node, element)).then_some(element)
    }

    /// What the peer calls the node `id`, if it was sent it.
    #[must_use]
    pub fn key_of(&self, id: NodeId) -> String {
        self.names.key_of(id)
    }

    /// The node `key` names, if the peer was sent it.
    #[must_use]
    pub fn node(&self, key: &str) -> Option<NodeId> {
        self.nodes.get(key).copied()
    }

    /// How many keys there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether there are none (nothing was sent yet).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Lets a tree read off a wire bind its nodes to `commands`. Every command
/// a component declares is accepted when it is declared; this is for an
/// application that receives server-rendered nodes bound to a command
/// before anything has declared it.
pub fn accept_commands(commands: &[CommandId]) {
    crate::command::accept_off_wire(commands);
}

/// The command `name` read off a wire names, if this process accepts it.
fn command(name: &str) -> Option<CommandId> {
    crate::command::accepted_off_wire(name)
}

impl WireNode {
    /// The most levels a tree on the wire nests. What reads it
    /// (`serde_json`) refuses the 128th value inside another; each level is
    /// an object in an array, and this leaves seven for the frame around the
    /// tree and for what a node holds.
    pub const MAX_DEPTH: usize = 60;

    /// `node` as data, without what is deeper than [`Self::MAX_DEPTH`]: a
    /// container at that depth has no children. Who has to know whether
    /// something was left out asks [`Node::depth`] first.
    #[must_use]
    pub fn from_node(node: &Node) -> Self {
        Self::within(node, Self::MAX_DEPTH)
    }

    /// `node` with at most `levels` levels, itself the first.
    fn within(node: &Node, levels: usize) -> Self {
        let mut wire = Self::without_children(node);
        if let WireKind::Column { children, .. } | WireKind::Row { children, .. } =
            &mut wire.content
            && levels > 1
        {
            let below = |child| Self::within(child, levels - 1);
            children.extend(node.child_nodes().iter().map(below));
        }
        wire
    }

    /// `node` as data, a container's children left out. Counted as a visit
    /// ([`crate::perf::visit`]), so a test sees a tree that is turned into
    /// data where it need not be.
    pub(crate) fn without_children(node: &Node) -> Self {
        crate::perf::visit(1);
        let content = match node {
            Node::Label(label) => WireKind::Label { text: label.text().to_owned() },
            Node::Button(button) => WireKind::Button { text: button.text().to_owned() },
            Node::TextInput(input) => WireKind::TextInput(input.field().clone()),
            Node::TabBar(bar) => WireKind::TabBar {
                labels: bar.tabs().labels().to_vec(),
                selected: bar.tabs().selected(),
            },
            Node::Control(_) => WireKind::Control {
                control: node.control_state().cloned().unwrap_or(Control::Separator),
            },
            Node::Canvas(_) => WireKind::Canvas,
            Node::Surface(_) => node
                .foreign_kind()
                .map_or(WireKind::Surface, |kind| WireKind::Foreign { foreign: kind.to_owned() }),
            Node::Column(column) => WireKind::Column {
                style: node.column_style().unwrap_or_default(),
                grid: column.grid().cloned(),
                children: Vec::new(),
            },
            Node::Row(_) => {
                WireKind::Row { style: node.row_style().unwrap_or_default(), children: Vec::new() }
            }
        };
        let accessibility = node.accessibility();
        Self {
            key: key_of(node.id()),
            content,
            layout: node.layout(),
            role: accessibility.role(),
            name: accessibility.name_hint().map(str::to_owned),
            description: accessibility.description_hint().map(str::to_owned),
            focusable: accessibility.is_focusable(),
            disabled: node.is_disabled(),
            hidden: node.is_hidden(),
            opacity: node.opacity(),
            item_index: node.item_index(),
            virtualization: node.virtualization(),
            command: node.command().map(|command| command.name().to_owned()),
            cursor: node.cursor(),
            shared_id: node.shared_id().map(key_of),
            input: WireInput::of(node.input()),
            secret: node.is_masked() && !matches!(node, Node::TextInput(_)),
            read_only: accessibility.is_read_only(),
        }
    }

    /// The node this describes, with no host content: a `Foreign` kind
    /// becomes an empty native surface (see the [module documentation](self)).
    ///
    /// Outside a render nothing holds the keys in it until a tree shows it, so
    /// show it soon: once other keys have come and gone in several commits on the
    /// thread, its nodes may have ids that no key finds
    /// ([`NodeId::from_key`]).
    #[must_use]
    pub fn into_node(self) -> Node {
        self.into_node_allowing(&[])
    }

    /// The node this describes, where a `Foreign` kind becomes a foreign
    /// node only if `foreign` lists it: exactly, or by a listed prefix
    /// ending in `*` (`"rustnative.web:https://docs.example.com/*"`). Every
    /// other kind becomes an empty native surface.
    #[must_use]
    pub fn into_node_allowing(mut self, foreign: &[&str]) -> Node {
        // The children first, and with little on the stack: in a debug build
        // `into_node_with` alone takes more of it than a level may.
        let mut nodes = Vec::new();
        if let WireKind::Column { children, .. } | WireKind::Row { children, .. } =
            &mut self.content
        {
            nodes.reserve_exact(children.len());
            for child in std::mem::take(children) {
                nodes.push(child.into_node_allowing(foreign));
            }
        }
        self.into_node_with(nodes, foreign)
    }

    /// The node without its children, which are `children` by now.
    #[inline(never)]
    fn into_node_with(self, children: Vec<Node>, foreign: &[&str]) -> Node {
        // Built under a placeholder key, then given the key's own identity
        // ([`wire_id`]): the constructors would intern, and pin, the key.
        let key = "";
        let id = wire_id(&self.key);
        let layout = self.layout;
        let mut node = match self.content {
            WireKind::Label { text } => Node::label_with_layout(key, text, layout),
            WireKind::Button { text } => Node::button_with_layout(key, text, layout),
            WireKind::TextInput(Field { value, masked }) => {
                Node::text_input_with_layout(key, value, layout).masked(masked)
            }
            WireKind::TabBar { labels, selected } => Node::tab_bar(key, labels, selected, layout),
            WireKind::Control { control } => Node::control_with_layout(key, control, layout),
            WireKind::Canvas => Node::canvas(key, crate::graphics::DrawList::default(), layout),
            WireKind::Surface => Node::native_surface(key, layout),
            WireKind::Foreign { foreign: kind } => {
                let allowed = foreign.iter().any(|allowed| match allowed.strip_suffix('*') {
                    Some(prefix) => kind.starts_with(prefix),
                    None => *allowed == kind,
                });
                if allowed {
                    Node::foreign(key, kind, layout)
                } else {
                    Node::native_surface(key, layout)
                }
            }
            WireKind::Column { style, grid, .. } => match (grid, self.virtualization) {
                (Some(grid), _) => Node::grid(key, grid, layout, children),
                (None, Some(list)) => Node::virtual_list_with_layout(key, list, layout, children),
                (None, None) => Node::column_with_layout(key, children, layout, style),
            },
            WireKind::Row { style, .. } => match self.virtualization {
                Some(list) => Node::virtual_list_with_layout(key, list, layout, children),
                None => Node::row_with_layout(key, children, layout, style),
            },
        };
        // The constructor already describes what the node is (a control's
        // state included); only a description that differs replaces it.
        let built = node.accessibility();
        let same = built.role() == self.role
            && built.name_hint() == self.name.as_deref()
            && built.description_hint() == self.description.as_deref()
            && built.is_focusable() == self.focusable;
        if !same {
            let mut info = AccessibilityInfo::new(self.role).focusable(self.focusable);
            if let Some(name) = self.name {
                info = info.name(name);
            }
            if let Some(description) = self.description {
                info = info.description(description);
            }
            node = node.with_accessibility(info.read_only(self.read_only));
        } else if self.read_only {
            let info = built.clone().read_only(true);
            node = node.with_accessibility(info);
        }
        node.set_id(id);
        node = node.disabled(self.disabled).hidden(self.hidden);
        if (self.opacity - 1.0).abs() > f32::EPSILON {
            node = node.with_opacity(self.opacity);
        }
        if let Some(index) = self.item_index {
            node = node.with_item_index(index);
        }
        if let Some(command) = self.command.as_deref().and_then(command) {
            node = node.with_command(command);
        }
        if let Some(cursor) = self.cursor {
            node = node.with_cursor(cursor);
        }
        if let Some(shared) = self.shared_id {
            node = node.with_shared_node(wire_id(&shared));
        }
        if !self.input.is_none() {
            node = node.with_input(self.input.interest());
        }
        if self.secret { node.masked(true) } else { node }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputInterest;
    use crate::layout::LayoutStyle;

    // What an island's props say of a node outside it (U36's rest): the
    // node, and none of the island's own, whatever their keys are.
    #[test]
    fn a_relation_target_off_a_wire_names_only_the_node_it_named() {
        let text = |target: &RelationTarget| serde_json::to_value(target).unwrap();
        let read = |key: &str| serde_json::from_value::<RelationTarget>(key.into());
        let owner = crate::ComponentId::next(&mut 3);
        for (key, sent) in [("title", "#^title"), ("#^title", "#^~#^title"), ("a~b", "#^~a~b")] {
            let target = RelationTarget::of(crate::ComponentId::ROOT, key);
            assert_eq!(text(&target), sent);
            let arrived = read(sent).unwrap();
            assert_eq!(text(&arrived), sent, "it goes on as it came");
            assert_ne!(arrived, target);
            assert_ne!(arrived, RelationTarget::from(key));
            assert_ne!(arrived, RelationTarget::from(sent), "nor a key that looks like it");
        }
        let sent = text(&RelationTarget::of(owner, "title"));
        assert_eq!(sent, format!("#^{}~title", owner.get()));
        // A key of the declaring component stays one.
        for (key, sent) in [("title", "title"), ("#^title", "~#^title"), ("4~x", "~4~x")] {
            assert_eq!(text(&key.into()), sent);
            assert_eq!(read(sent).unwrap(), key.into());
        }
        for key in ["#^", "4~x", "#7", "~plain"] {
            assert!(read(key).is_err(), "{key}");
        }
    }

    fn through_json(node: &Node) -> WireNode {
        serde_json::from_str(&serde_json::to_string(&WireNode::from_node(node)).unwrap()).unwrap()
    }

    /// `leaf` as the deepest of `depth` levels.
    fn nested(depth: usize, leaf: Node) -> Node {
        (1..depth).fold(leaf, |inner, level| match level % 2 {
            0 => Node::row(format!("row-{level}"), [inner]),
            _ => Node::column(format!("column-{level}"), [inner]),
        })
    }

    /// `work` on a thread with `mib` MiB of stack: 2 is what any thread that
    /// reads a wire has, 1 the main thread on Windows, where a tree becomes
    /// nodes.
    fn on_a_stack_of<T: Send>(mib: usize, work: impl FnOnce() -> T + Send) -> T {
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new().stack_size(mib * 1024 * 1024);
            thread.spawn_scoped(scope, work).unwrap().join().unwrap()
        })
    }

    // Second pass 5: a native Live client showed a read-only field as one to
    // write in, and no screen reader said what it is.
    #[test]
    fn a_read_only_control_is_one_on_the_other_side() {
        let read_only = |node: Node| {
            let info = node.accessibility().clone().read_only(true);
            node.with_accessibility(info)
        };
        for node in [
            Node::text_input("name", "Ada"),
            Node::text_input("pin", "1234").masked(true),
            Node::multiline_text("text", "one\ntwo"),
            Node::checkbox("agree", "I agree", true),
            Node::slider("volume", 10, 0, 100),
            Node::select("size", ["S", "M"], Some(0)),
        ] {
            let sent = read_only(node.clone());
            let read = through_json(&sent).into_node();
            assert!(read.accessibility().is_read_only(), "{sent:?}");
            assert_eq!(read, sent, "and is otherwise what it was");
            assert_eq!(through_json(&node).into_node(), node, "one to change stays one");
        }
        let described = AccessibilityInfo::new(AccessibilityRole::TextInput)
            .name("Name")
            .description("As on your card")
            .read_only(true);
        let sent = Node::text_input("name", "Ada").with_accessibility(described);
        assert_eq!(through_json(&sent).into_node(), sent);
    }

    // The reader refused what a server had rendered without a word.
    #[test]
    fn the_deepest_tree_that_is_sent_is_read_whatever_it_holds() {
        let leaves: [fn() -> Node; 5] = [
            || Node::label("leaf", "Deep"),
            || Node::text_input("leaf", "typed"),
            || Node::tab_bar("leaf", ["One", "Two"], 1, LayoutStyle::default()),
            || {
                let track = [crate::geometry::Track::Fraction(1), crate::geometry::Track::Fixed(8)];
                Node::grid("leaf", GridStyle::new(track), LayoutStyle::default(), [])
            },
            || {
                let nothing = crate::graphics::DrawList::default();
                Node::canvas("leaf", nothing, LayoutStyle::default())
                    .with_input(InputInterest::new().pointer().wheel().gamepad())
            },
        ];
        // No stack ends under Miri, and there as many levels take minutes.
        let depth = if cfg!(miri) { 6 } else { WireNode::MAX_DEPTH };
        for leaf in leaves {
            let read = on_a_stack_of(2, || through_json(&nested(depth, leaf())));
            on_a_stack_of(1, || {
                let deepest = nested(depth, leaf());
                assert_eq!(deepest.depth(), depth);
                assert_eq!(read.into_node(), deepest, "nothing is left out");
            });
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "61 levels take minutes there, and no stack ends")]
    fn a_tree_deeper_than_its_reader_takes_is_cut_before_it_is_sent() {
        for depth in [WireNode::MAX_DEPTH + 1, Node::MAX_DEPTH, 10_000] {
            let label = || Node::label("leaf", "Deep");
            let read = on_a_stack_of(2, || through_json(&nested(depth, label())));
            let shown = on_a_stack_of(1, || read.into_node().depth());
            assert_eq!(shown, WireNode::MAX_DEPTH, "{depth} levels, cut and read");
        }
    }

    // L3-RP3
    #[test]
    fn junk_command_names_never_displace_a_real_one() {
        accept_commands(&[CommandId::new("app.save")]);
        let before = crate::command::accepted_count();
        for index in 0..if cfg!(miri) { 50 } else { 5_000 } {
            let junk = Node::button("junk", "x").with_command(CommandId::new("seed"));
            let mut wire = WireNode::from_node(&junk);
            wire.command = Some(format!("junk-{index}"));
            drop(wire.into_node());
        }
        assert_eq!(crate::command::accepted_count(), before, "no name off the wire was kept");
        let real = Node::button("save", "Save").with_command(CommandId::new("app.save"));
        let back = through_json(&real).into_node();
        assert_eq!(back.command().map(CommandId::name), Some("app.save"));
        let undeclared = Node::button("x", "X").with_command(CommandId::new("app.never-declared"));
        assert_eq!(through_json(&undeclared).into_node().command(), None);
    }

    // L0-F4 (A50): a negative padding laid content out past the box's edges.
    #[test]
    fn a_negative_padding_or_gap_on_the_wire_is_nothing_and_a_negative_margin_is_itself() {
        use crate::geometry::{EdgeInsets, Margin};
        use crate::layout::ColumnStyle;
        let inset = ColumnStyle::new().gap(7).padding(EdgeInsets::logical(7, 7, 3, 7));
        let layout = LayoutStyle::new().margin(Margin::logical(1, 2, 3, -4));
        let sent = Node::column_with_layout("c", [Node::label("l", "x")], layout, inset);
        let json = serde_json::to_string(&WireNode::from_node(&sent)).unwrap();
        assert!(json.contains(":7") && json.contains(":-4"), "{json}");
        let read: WireNode = serde_json::from_str(&json.replace(":7", ":-7")).unwrap();
        let bare = ColumnStyle::new().gap(0).padding(EdgeInsets::logical(0, 0, 3, 0));
        let expected = Node::column_with_layout("c", [Node::label("l", "x")], layout, bare);
        assert_eq!(read.into_node(), expected);
        let grid = crate::layout::GridStyle::new([]).gap(7);
        let json = serde_json::to_string(&grid).unwrap().replace(":7", ":-7");
        assert_eq!(serde_json::from_str::<crate::layout::GridStyle>(&json).unwrap(), grid.gap(0));
    }

    // L3-RP10
    #[test]
    fn input_interest_survives_the_wire() {
        let canvas =
            Node::canvas("pad", crate::graphics::DrawList::default(), LayoutStyle::default())
                .with_input(InputInterest::new().pointer().wheel().gamepad());
        let back = through_json(&canvas).into_node();
        assert_eq!(back.input(), canvas.input());
        assert_eq!(back, canvas);
    }

    /// One server node of the round trip below: a root key, a component's
    /// key, or no key at all.
    fn server_id(owner: u64, key: &str) -> crate::identity::NodeId {
        use crate::identity::{ComponentId, NodeId};
        match owner {
            0 => NodeId::from_key(key),
            // A local part nobody interned: a node without a key.
            1 => {
                NodeId::from_raw_value(u128::from(u64::MAX - u64::try_from(key.len()).unwrap_or(0)))
            }
            owner => NodeId::scoped(ComponentId::from_raw(owner), NodeId::from_key(key)),
        }
    }

    proptest::proptest! {
        // U37 fix round 1 (H1): server tree, wire, client, event, and back:
        // the client names every node by the key it arrived under, wherever
        // the client mounts it, and the server finds the node it sent; a
        // second trip changes nothing.
        #[test]
        fn every_node_sent_is_named_back_as_sent(
            nodes in proptest::collection::vec((0u64..4, "[a~#7]{0,4}"), 1..8),
        ) {
            use crate::identity::{ComponentId, NodeId};
            let mut seen = HashSet::new();
            let children: Vec<Node> = nodes
                .iter()
                .filter_map(|(owner, key)| {
                    let id = server_id(*owner, key);
                    seen.insert(key_of(id)).then(|| {
                        let mut node = Node::button("x", "X");
                        node.set_id(id);
                        node
                    })
                })
                .collect();
            let server = Node::column("root", children);
            let sent = WireNode::from_node(&server);
            let keys = WireKeys::of(&server);
            let client = through_json(&server).into_node();
            proptest::prop_assert_eq!(&WireNode::from_node(&client), &sent, "a second trip");
            proptest::prop_assert_eq!(&WireNode::from_node(&client).into_node(), &client);
            let mut server_ids = Vec::new();
            server.visit(&mut |node, _, _| server_ids.push(node.id()));
            let mut client_ids = Vec::new();
            client.visit(&mut |node, _, _| client_ids.push(node.id()));
            for (server_id, client_id) in server_ids.into_iter().zip(client_ids) {
                // Mounted under a component of the client's own, too.
                let mounted = NodeId::scoped(ComponentId::from_raw(99), client_id);
                for id in [client_id, mounted] {
                    let key = arrived_key(id);
                    proptest::prop_assert_eq!(
                        key.as_deref().and_then(|key| keys.node(key)),
                        Some(server_id)
                    );
                }
            }
        }
    }

    proptest::proptest! {
        // U37 fix rounds 2 and 3 (R1, N3): over every node a component tree
        // can hold (the receiver's own root and scoped nodes, and nodes
        // read off a wire mounted under any of its components, the root
        // included, after any number of hops), and over a tree straight
        // off a wire, two nodes share an id exactly when they are one
        // source, and a key exactly when they share an id. One source is
        // one (mount, key): a server root key is the receiver's own key by
        // design, so it is one source with the own node of that key. Each
        // mounted node still names itself back by the key it arrived under.
        #[test]
        fn two_nodes_share_a_key_only_when_they_are_one(
            own in proptest::collection::vec((0u64..4, "[a~#7]{0,4}"), 0..6),
            sent in proptest::collection::vec("[a~#7]{0,4}", 0..6),
            mounts in proptest::collection::vec(0u64..4, 1..4),
            hops in 1usize..4,
        ) {
            use crate::identity::{ComponentId, NodeId};
            /// Where a node comes from: its mount (`None`: unmounted) and
            /// its own key, or the wire key it keeps.
            #[derive(Debug, Clone, PartialEq, Eq, Hash)]
            enum Source {
                Own(Option<u64>, String),
                Wire(Option<u64>, String),
            }
            // Owner 0 is the root component; 7 can be read in a wire key.
            let owner = |n: u64| match n {
                0 => ComponentId::ROOT,
                1 => ComponentId::from_raw(7),
                n => ComponentId::from_raw(n),
            };
            let one_to_one = |nodes: &[(Source, NodeId)]| -> Result<(), proptest::test_runner::TestCaseError> {
                let mut by_source = std::collections::HashMap::new();
                let mut by_id = std::collections::HashMap::new();
                let mut by_key = std::collections::HashMap::new();
                for (source, id) in nodes {
                    let id_of = by_source.entry(source.clone()).or_insert(*id);
                    proptest::prop_assert_eq!(*id_of, *id, "one source, two ids: {:?}", source);
                    let source_of = by_id.entry(*id).or_insert_with(|| source.clone());
                    proptest::prop_assert_eq!(&*source_of, source, "two sources merged into one id");
                    let id_of = by_key.entry(key_of(*id)).or_insert(*id);
                    proptest::prop_assert_eq!(*id_of, *id, "two nodes, one key {}", key_of(*id));
                }
                Ok(())
            };
            // Where a wire key comes from, by the format (`docs/formats.md`),
            // not by the codec under test: a plain key, or `~` before one
            // that needs it, is a server root key, which is the receiver's
            // own key; any other key is the server's own.
            let read_source = |key: &str, mount: Option<u64>| {
                let escapes = |key: &str| key.contains('~') || key.starts_with('#');
                match key.strip_prefix('~') {
                    Some(local) if escapes(local) => Source::Own(mount, local.to_owned()),
                    None if !escapes(key) => Source::Own(mount, key.to_owned()),
                    _ => Source::Wire(mount, key.to_owned()),
                }
            };
            let mut tree: Vec<(Source, NodeId)> = Vec::new();
            let mut raw: Vec<(Source, NodeId)> = Vec::new();
            for (n, key) in own.iter().filter(|(_, key)| !key.is_empty()) {
                let local = NodeId::from_key(key);
                let id = if *n == 0 { local } else { NodeId::scoped(owner(*n), local) };
                tree.push((Source::Own(Some(owner(*n).get()), key.clone()), id));
                if *n == 0 {
                    raw.push((Source::Own(None, key.clone()), local));
                }
            }
            // Each hop reads the last hop's keys off a wire and mounts them.
            let mut keys = sent.clone();
            for _ in 0..hops {
                let mut next = Vec::new();
                for key in &keys {
                    let read = wire_id(key);
                    raw.push((read_source(key, None), read));
                    for &n in &mounts {
                        let mounted =
                            if read.is_wire() || n != 0 { NodeId::scoped(owner(n), read) } else { read };
                        let arrived = arrived_key(mounted);
                        proptest::prop_assert_eq!(arrived.as_deref(), Some(key.as_str()));
                        tree.push((read_source(key, Some(owner(n).get())), mounted));
                        next.push(key_of(mounted));
                    }
                }
                keys = next;
            }
            one_to_one(&tree)?;
            one_to_one(&raw)?;
        }
    }

    // U37 fix round 2 (R1): the same server node shown in two panes and by
    // the root itself, next to the receiver's own nodes, gets one key per
    // node; an event names each, and each still names the server's node.
    #[test]
    fn a_wire_node_mounted_three_times_gets_three_keys() {
        use crate::component::{Component, ComponentContext, ComponentTree};
        use crate::event::Event;
        fn served() -> Node {
            let mut wire = WireNode::from_node(&Node::button("x", "X"));
            wire.key = "5~inc".into();
            wire.into_node()
        }
        struct Pane;
        impl Component for Pane {
            type Props = ();
            type Message = ();
            fn new((): ()) -> Self {
                Self
            }
            fn props(&self) -> &() {
                &()
            }
            fn set_props(&mut self, (): ()) {}
            fn view(&self) -> Node {
                Node::column("pane", [served(), Node::button("inc", "+")])
            }
            fn update(&mut self, _: Event) {}
        }
        struct Two;
        impl Component for Two {
            type Props = ();
            type Message = ();
            fn new((): ()) -> Self {
                Self
            }
            fn props(&self) -> &() {
                &()
            }
            fn set_props(&mut self, (): ()) {}
            fn view(&self) -> Node {
                Node::column("two", [])
            }
            fn update(&mut self, _: Event) {}
            fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
                let left = context.child::<Pane>("left");
                let right = context.child::<Pane>("right");
                Node::column("two", [left, right, served(), Node::button("5~inc", "own")])
            }
        }
        let mut tree = ComponentTree::new(Two);
        drop(tree.render());
        let view = tree.view();
        let sent = WireKeys::of(&view);
        let mut keys = Vec::new();
        let mut mounted = 0;
        view.visit(&mut |node, _, _| {
            let id = node.id();
            keys.push(key_of(id));
            assert_eq!(sent.node(&key_of(id)), Some(id), "{}", key_of(id));
            if id.is_wire() {
                mounted += 1;
                assert_eq!(arrived_key(id).as_deref(), Some("5~inc"));
            }
        });
        assert_eq!(mounted, 3);
        let distinct: HashSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), keys.len(), "{keys:?}");
    }

    // U37 fix round 3 (N3): a server root key is the receiver's own key, by
    // design (a round trip comes back equal); mounted next to the
    // receiver's own node of that key, the two are one node, and the
    // render says so instead of sending one node's events to the other
    // unannounced.
    #[test]
    fn a_server_root_key_next_to_the_same_own_key_is_a_duplicate() {
        use crate::component::{Component, ComponentTree, RenderError};
        use crate::event::Event;
        struct Mixed;
        impl Component for Mixed {
            type Props = ();
            type Message = ();
            fn new((): ()) -> Self {
                Self
            }
            fn props(&self) -> &() {
                &()
            }
            fn set_props(&mut self, (): ()) {}
            fn view(&self) -> Node {
                let mut wire = WireNode::from_node(&Node::button("x", "X"));
                wire.key = "inc".into();
                Node::column("mixed", [wire.into_node(), Node::button("inc", "+")])
            }
            fn update(&mut self, _: Event) {}
        }
        let tree = ComponentTree::new(Mixed);
        assert!(matches!(tree.last_render_error(), Some(RenderError::DuplicateNodeKey { .. })));
    }

    // U37 fix round 1 (M4): a tree off a wire pins nothing; its keys go
    // once no tree holds them, like any rendered key.
    #[test]
    fn a_tree_off_a_wire_pins_none_of_its_keys() {
        // A thread of its own: the interner is the thread's, and the sweeps
        // below are counted from an empty one.
        std::thread::spawn(|| {
            use crate::identity::{KeyHolds, NodeId};
            const ROWS: usize = if cfg!(miri) { 100 } else { 2_000 };
            let answers = |tag: &str, rounds: usize| {
                for round in 0..rounds {
                    let children = (0..ROWS)
                        .map(|index| {
                            let mut wire = WireNode::from_node(&Node::label("x", ""));
                            // Half root keys, half a server component's.
                            wire.key = if index % 2 == 0 {
                                format!("{tag}-{round}-{index}")
                            } else {
                                format!("7~{tag}-{round}-{index}")
                            };
                            wire
                        })
                        .collect();
                    let mut column = WireNode::from_node(&Node::column("list", []));
                    column.content =
                        WireKind::Column { style: ColumnStyle::default(), grid: None, children };
                    let node = column.into_node();
                    node.visit(&mut |child, _, _| {
                        assert!(!child.id().is_pinned() || child.id().is_key("list"), "pinned");
                    });
                }
            };
            let before = NodeId::interned_keys();
            answers("a", 5);
            for _ in 0..3 {
                KeyHolds::sweep();
            }
            answers("b", 6);
            KeyHolds::sweep();
            let grown = NodeId::interned_keys().saturating_sub(before);
            assert!(grown < 6 * ROWS + 100, "the first answers' keys stayed: {grown} keys");
        })
        .join()
        .unwrap();
    }

    // L3-RP10 (P3)
    #[test]
    fn a_root_key_shaped_like_a_scoped_one_keeps_its_identity() {
        let id = crate::identity::NodeId::from_key("12~total");
        assert_eq!(id.owner(), None);
        let scoped = crate::identity::NodeId::scoped(
            crate::identity::ComponentId::from_raw(12),
            crate::identity::NodeId::from_key("total"),
        );
        assert_ne!(key_of(id), key_of(scoped), "two nodes, two keys");
        let hashed = crate::identity::NodeId::from_key("#3");
        let tree = Node::column("12~total", [Node::label("#3", "")]);
        let keys = WireKeys::of(&tree);
        assert_eq!(keys.node(&key_of(id)), Some(id));
        assert_eq!(keys.node(&key_of(hashed)), Some(hashed));
        assert_eq!(keys.node("12~total"), None, "the scoped reading names nothing sent");
    }

    // L3-F34
    #[test]
    fn a_foreign_kind_from_a_wire_is_not_instantiated() {
        for kind in ["rustnative.web:https://evil.example/", "rustnative.camera:0"] {
            let wire = WireNode::from_node(&Node::foreign("host", kind, LayoutStyle::default()));
            let node = wire.clone().into_node();
            assert_eq!(node.foreign_kind(), None, "{kind} became host content");
            assert_eq!(
                wire.clone().into_node_allowing(&["rustnative.camera:1"]).foreign_kind(),
                None
            );
            assert_eq!(wire.into_node_allowing(&[kind]).foreign_kind(), Some(kind), "allowed");
        }
        let docs = WireNode::from_node(&Node::foreign(
            "help",
            "rustnative.web:https://docs.example.com/a",
            LayoutStyle::default(),
        ));
        assert!(
            docs.into_node_allowing(&["rustnative.web:https://docs.example.com/*"])
                .foreign_kind()
                .is_some()
        );
    }

    // L3-F33
    #[test]
    fn keys_a_peer_was_never_sent_intern_nothing() {
        let tree = Node::column("form", [Node::button("approve", "Approve").disabled(true)]);
        let keys = WireKeys::of(&tree);
        let before = crate::identity::NodeId::interned_keys();
        for index in 0..2_000 {
            assert_eq!(keys.node(&format!("{index}~never-sent-{index}")), None);
        }
        let grown = crate::identity::NodeId::interned_keys() - before;
        assert!(grown < 10, "a peer grew this thread's interner by {grown} keys");
    }

    /// Composes each path of keys: a component per key, down to one that
    /// renders a button.
    struct Paths(Vec<Vec<&'static str>>);

    impl crate::Component for Paths {
        type Props = Vec<Vec<&'static str>>;
        type Message = ();
        fn new(paths: Self::Props) -> Self {
            Self(paths)
        }
        fn props(&self) -> &Self::Props {
            &self.0
        }
        fn set_props(&mut self, paths: Self::Props) {
            self.0 = paths;
        }
        fn view(&self) -> Node {
            Node::column("paths", [])
        }
        fn update(&mut self, _: crate::Event) {}
        fn render(&mut self, context: &mut crate::ComponentContext<'_, ()>) -> Node {
            let children = self.0.iter().filter_map(|path| {
                let (key, rest) = path.split_first()?;
                let below = if rest.is_empty() { vec![] } else { vec![rest.to_vec()] };
                Some(context.child_with_props::<Self, _>(*key, below, Self::new))
            });
            let children: Vec<Node> = children
                .chain([Node::button("b~add", "Add"), Node::button("add", "Add")])
                .collect();
            Node::column("paths", children)
        }
    }

    fn rendered(paths: Vec<Vec<&'static str>>) -> crate::ComponentTree {
        let mut tree = crate::ComponentTree::new(Paths(paths));
        assert!(tree.render().is_ok());
        tree
    }

    /// Shows a tree read off a wire, and says where each node's caret is. With
    /// a number, a component of its own does so.
    struct Shows(u8);

    /// Keys of a root's nodes, of components' nodes, and of one without a key.
    const SENT: [&str; 6] = ["editor", "~a~b", "~#7", "7~editor", "/form~editor", "#7"];

    impl crate::Component for Shows {
        type Props = u8;
        type Message = ();
        fn new(depth: u8) -> Self {
            Self(depth)
        }
        fn props(&self) -> &u8 {
            &self.0
        }
        fn set_props(&mut self, depth: u8) {
            self.0 = depth;
        }
        fn view(&self) -> Node {
            Node::column("shows", [])
        }
        fn update(&mut self, _: crate::Event) {}
        fn render(&mut self, context: &mut crate::ComponentContext<'_, ()>) -> Node {
            if let Some(depth) = self.0.checked_sub(1) {
                let shown = context.child_with_props::<Self, _>("shown", depth, Self::new);
                return Node::column("shows", [shown]);
            }
            let node = |key: &str| {
                let mut wire = WireNode::from_node(&Node::label("x", ""));
                wire.key = key.into();
                wire.into_node()
            };
            for (at, key) in (0..).zip(SENT) {
                context.input().set_arrived_caret_area(key, crate::Rect::new(at, 0, 1, 1));
            }
            Node::column("sent", SENT.map(node))
        }
    }

    #[test]
    fn a_caret_is_told_of_the_node_that_arrived_under_its_key() {
        for depth in 0..3 {
            let mut tree = crate::ComponentTree::new(Shows(depth));
            assert!(tree.last_render_error().is_none());
            let mut shown = Vec::new();
            tree.view().visit(&mut |node, _, _| {
                if matches!(node, Node::Label(_)) {
                    shown.push(node.id());
                }
            });
            assert_eq!(shown.len(), SENT.len());
            let told: Vec<_> = (0..)
                .zip(shown)
                .map(|(at, node)| {
                    let area = crate::Rect::new(at, 0, 1, 1);
                    crate::InputRequest::SetCaretArea { node, area }
                })
                .collect();
            assert_eq!(tree.take_input_requests(), told, "{depth} components above it");
        }
    }

    // L7-F17: by its number in the tree, a component was another one to
    // whoever had it from another tree.
    #[test]
    fn a_component_has_the_same_name_in_two_trees_and_no_other_has_it() {
        static LONG: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| "long".repeat(200));
        let part = vec![vec!["a"], vec!["a~b"], vec!["a b", "c"], vec!["a%126;b"]];
        let own = rendered(part);
        let root = ComponentId::ROOT;
        let names = own.component_names(root);
        let has = |names: &ComponentNames, id| names.components().any(|it| it == id);
        let keys = |tree: &crate::ComponentTree, names: &ComponentNames| {
            let mut keys = Vec::new();
            tree.view().visit(&mut |node, _, _| {
                if node.id().owner().is_none_or(|owner| has(names, owner)) {
                    keys.push(names.key_of(node.id()));
                }
            });
            keys
        };
        let all = keys(&own, &names);
        let once: HashSet<_> = all.iter().collect();
        assert_eq!((once.len(), all.len()), (18, 18), "each node its own: {all:?}");
        assert!(all.iter().all(|key| !key.contains(' ')), "a list of ids splits there: {all:?}");
        let sent = WireKeys::named(&own.view(), &names);
        assert!(all.iter().all(|key| sent.node(key).is_some()), "an event finds each");

        // The same component as one of several, mounted after them.
        let around = rendered(vec![vec!["before", "it"], vec!["part", "a"], vec!["part2", "a"]]);
        let at = |path: &str| around.component_at(&format!("{}{path}", root_of(&around))).unwrap();
        let below = around.component_names(at("/part"));
        assert_eq!(below.key_of(NodeId::in_component(at("/part/a"), "add")), "/a~add");
        assert!(!has(&below, at("/part2")) && !has(&below, at("/before")) && !has(&below, root));

        // The caret of a raw-text editor is told by the same name.
        let area = crate::Rect { x: 1, y: 2, width: 3, height: 4 };
        let editor =
            NodeId::in_component(own.component_at(&format!("{}/a", root_of(&own))).unwrap(), "add");
        let mut carets = std::collections::BTreeMap::new();
        let asked = vec![crate::InputRequest::SetCaretArea { node: editor, area }];
        crate::InputRequest::caret_areas(asked, &sent, &mut carets);
        assert_eq!(carets.into_iter().collect::<Vec<_>>(), [("/a~add".to_owned(), (1, 2, 3, 4))]);

        // Several subtrees of one tree, one of them inside another.
        let roots = [at("/part"), at("/part/a"), at("/part2")];
        let several = around.subtree_names(roots);
        assert_eq!(several.len(), 2, "the inner one is the outer one's");
        assert_eq!(several[&at("/part")], below);
        assert_eq!(several[&at("/part2")], around.component_names(at("/part2")));

        // One mounted later is named as if it had been there, unless one
        // before it had its path, however long ago.
        let id = |mut number| ComponentId::next(&mut number);
        let [first, second, third, fourth] = [id(1), id(2), id(3), id(4)];
        let view = |components: &[(ComponentId, &'static str)]| {
            ComponentNames::below(components.iter().copied())
        };
        let add = |names: &ComponentNames, id| names.key_of(NodeId::in_component(id, "add"));
        let number = |id: ComponentId| format!("{}~add", id.get());
        let start = view(&[(first, "/a")]);
        let two = view(&[(first, "/a"), (second, "/b")]).after(&start);
        assert_eq!([add(&two, first), add(&two, second)], ["/a~add", "/b~add"]);
        let other = view(&[(third, "/a"), (second, "/b")]).after(&two);
        assert_eq!([add(&other, third), add(&other, second)], [number(third), "/b~add".into()]);
        let still = view(&[(third, "/a")]).after(&other);
        assert_eq!(add(&still, third), number(third), "for as long as it is there");
        let again = view(&[(third, "/a"), (fourth, "/b")]).after(&still);
        assert_eq!(add(&again, fourth), number(fourth), "the last frame had no /b");

        // It remembers so many names, and gives none after them. That is as
        // many as Miri cannot make in a quarter of an hour.
        let limit = [(4094, "/new~add".to_owned()), (4095, number(fourth))];
        for (count, name) in limit.into_iter().filter(|_| !cfg!(miri)) {
            let paths: Vec<String> = (0..count).map(|row| format!("/{row}")).collect();
            let rows = (10..).map(id).zip(paths.iter().map(String::as_str));
            let shown = ComponentNames::below(rows).after(&start);
            assert_eq!(add(&view(&[(fourth, "/new")]).after(&shown), fourth), name);
        }

        let paths: Vec<String> =
            (0..if cfg!(miri) { 50 } else { 5_000 }).map(|row| format!("/{row}")).collect();
        let first_view =
            || ComponentNames::below((10..).map(id).zip(paths.iter().map(String::as_str)));
        let first_frame = first_view().after(&ComponentNames::default());
        assert_eq!(first_frame.names, first_view().names, "the page's names, all of them");
        assert_eq!(first_view().after(&first_frame).names, first_frame.names, "and they stay");

        let long: &'static str = &LONG;
        let more = rendered(vec![vec!["a"], vec![long]]);
        let late = NodeId::in_component(
            more.component_at(&format!("{}/{long}", root_of(&more))).unwrap(),
            "add",
        );
        assert_eq!(more.component_names(root).key_of(late), key_of(late), "nor one named too long");
    }

    /// The path of the tree's root.
    fn root_of(tree: &crate::ComponentTree) -> String {
        tree.node_component_path(NodeId::from_key("paths")).unwrap()
    }
}

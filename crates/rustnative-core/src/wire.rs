//! The tree on the wire (`PLAN.md` Milestones 49 and 55): a [`Node`] as
//! serializable data, for a server-only component's output and a
//! server-interactive screen's updates. The client turns a [`WireNode`]
//! back into a `Node` and hands it to the ordinary reconciler, so a tree
//! rendered elsewhere is diffed and realized exactly like a local one.
//!
//! What travels: every node kind's content (text, values, tabs, controls,
//! a foreign kind), keys, layout, container style, grids and virtual
//! lists, the accessibility role, name, description, and focusability,
//! input interest, and the disabled, hidden, opacity, item index, command,
//! cursor, and shared-identity modifiers. What does not: a canvas's draw
//! list (a drawing is the client's to make), and compiled style — the
//! client's own theme styles what the server sends, as it styles
//! everything else.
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

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::accessibility::{AccessibilityInfo, AccessibilityRole};
use crate::command::CommandId;
use crate::control::Control;
use crate::identity::NodeId;
use crate::input::{Cursor, GesturePolicy, InputInterest};
use crate::layout::{ColumnStyle, GridStyle, LayoutStyle, RowStyle};
use crate::node::{Field, Node};
use crate::virtualization::VirtualListStyle;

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
    if let Some(key) = id.wire_key() {
        return match id.owner() {
            Some(owner) => format!("{}~#~{key}", owner.get()),
            None => key,
        };
    }
    let local = match id.local_key() {
        Some(key) => escaped(key),
        None => format!("#{}", id.get()),
    };
    match id.owner() {
        Some(owner) => format!("{}~{local}", owner.get()),
        None => local,
    }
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

/// The identity a node read off a wire gets for `key`: a root key the
/// sender wrote ([`key_of`]'s plain or escaped form) is the receiver's own
/// key of that name, so a tree that makes the trip equals the one sent;
/// any other key (a component's node, a node without a key, a form
/// [`key_of`] never writes) gets an identity of its own that gives the key
/// back. Neither is pinned (see `NodeId::from_key`).
fn wire_id(key: &str) -> NodeId {
    let own = match key.strip_prefix('~') {
        Some(local) => needs_escape(local).then_some(local),
        None => (!needs_escape(key)).then_some(key),
    };
    match own {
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
    elements: std::collections::HashSet<(NodeId, NodeId)>,
}

impl WireKeys {
    /// The keys of `tree` and every node in it.
    #[must_use]
    pub fn of(tree: &Node) -> Self {
        fn walk(
            node: NodeId,
            elements: &[crate::accessibility::VirtualElement],
            into: &mut std::collections::HashSet<(NodeId, NodeId)>,
        ) {
            for element in elements {
                into.insert((node, element.id()));
                walk(node, element.info().elements(), into);
            }
        }
        let mut nodes = HashMap::new();
        let mut elements = std::collections::HashSet::new();
        tree.visit(&mut |node, _, _| {
            nodes.insert(key_of(node.id()), node.id());
            walk(node.id(), node.accessibility().elements(), &mut elements);
        });
        Self { nodes, elements }
    }

    /// The virtual element `key` names on `node`, if the peer was sent a
    /// node that exposes it (`L3-F33`): an element of another node, or one
    /// no node has, names nothing, and nothing is interned.
    #[must_use]
    pub fn element(&self, node: NodeId, key: &str) -> Option<NodeId> {
        let element = NodeId::lookup_key(key)?;
        self.elements.contains(&(node, element)).then_some(element)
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
    /// `node` as data.
    #[must_use]
    pub fn from_node(node: &Node) -> Self {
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
                children: column.children().iter().map(Self::from_node).collect(),
            },
            Node::Row(row) => WireKind::Row {
                style: node.row_style().unwrap_or_default(),
                children: row.children().iter().map(Self::from_node).collect(),
            },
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
        }
    }

    /// The node this describes, with no host content: a `Foreign` kind
    /// becomes an empty native surface (see the [module documentation](self)).
    #[must_use]
    pub fn into_node(self) -> Node {
        self.into_node_allowing(&[])
    }

    /// The node this describes, where a `Foreign` kind becomes a foreign
    /// node only if `foreign` lists it: exactly, or by a listed prefix
    /// ending in `*` (`"rustnative.web:https://docs.example.com/*"`). Every
    /// other kind becomes an empty native surface.
    #[must_use]
    pub fn into_node_allowing(self, foreign: &[&str]) -> Node {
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
            WireKind::Column { style, grid, children } => {
                let children = children.into_iter().map(|child| child.into_node_allowing(foreign));
                match (grid, self.virtualization) {
                    (Some(grid), _) => Node::grid(key, grid, layout, children),
                    (None, Some(list)) => {
                        Node::virtual_list_with_layout(key, list, layout, children)
                    }
                    (None, None) => Node::column_with_layout(key, children, layout, style),
                }
            }
            WireKind::Row { style, children } => {
                let children = children.into_iter().map(|child| child.into_node_allowing(foreign));
                match self.virtualization {
                    Some(list) => Node::virtual_list_with_layout(key, list, layout, children),
                    None => Node::row_with_layout(key, children, layout, style),
                }
            }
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
        node
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputInterest;
    use crate::layout::LayoutStyle;

    fn through_json(node: &Node) -> WireNode {
        serde_json::from_str(&serde_json::to_string(&WireNode::from_node(node)).unwrap()).unwrap()
    }

    // L3-RP3
    #[test]
    fn junk_command_names_never_displace_a_real_one() {
        accept_commands(&[CommandId::new("app.save")]);
        let before = crate::command::accepted_count();
        for index in 0..5_000 {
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
            let mut seen = std::collections::HashSet::new();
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
        let distinct: std::collections::HashSet<_> = keys.iter().collect();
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
            let answers = |tag: &str, rounds: usize| {
                for round in 0..rounds {
                    let children = (0..2_000)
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
            assert!(grown < 12_100, "the first answers' keys stayed: {grown} keys");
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
}

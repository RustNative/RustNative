//! What kind of node something is, apart from the node tree itself: the
//! theme resolves its defaults by kind, and the tree is styled by the theme.

/// A UI node's realization kind, independent of any single node instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    /// See [`Node::Label`](crate::Node::Label).
    Label,
    /// See [`Node::Button`](crate::Node::Button).
    Button,
    /// See [`Node::TextInput`](crate::Node::TextInput).
    TextInput,
    /// See [`Node::Canvas`](crate::Node::Canvas).
    Canvas,
    /// See [`Node::Surface`](crate::Node::Surface).
    Surface,
    /// See [`Node::TabBar`](crate::Node::TabBar).
    TabBar,
    /// See [`Node::Control`](crate::Node::Control).
    Control,
    /// See [`Node::Column`](crate::Node::Column).
    Column,
    /// See [`Node::Row`](crate::Node::Row).
    Row,
}

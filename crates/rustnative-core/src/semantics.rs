//! What a node says it is to assistive technology: its role, name, states,
//! actions and relationships. [`crate::accessibility`] describes the model,
//! re-exports these at their public paths, and projects a tree of them.

use std::collections::BTreeSet;

use crate::geometry::Rect;
use crate::identity::NodeId;
use crate::input::Scalar;

/// The most levels nodes ([`crate::Node::MAX_DEPTH`]) and virtual elements
/// may nest.
pub(crate) const MAX_LEVELS: usize = 128;
const _: () = assert!(MAX_LEVELS <= u8::MAX as usize, "`AccessibilityInfo::levels` counts them");

/// A portable accessibility role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum AccessibilityRole {
    /// No specific role; the node is not exposed as a distinct accessible
    /// element (a purely structural container).
    None,
    /// A static, non-interactive text label.
    Label,
    /// An activatable control (e.g. a push button).
    Button,
    /// An editable text field.
    TextInput,
    /// A container grouping other accessible elements.
    Group,
    /// A two- or three-state check box.
    CheckBox,
    /// One option in a set of mutually exclusive options.
    RadioButton,
    /// A control for choosing a value in a range.
    Slider,
    /// A read-only indication of progress through a range.
    ProgressBar,
    /// A list of items.
    List,
    /// An item in a [`Self::List`].
    ListItem,
    /// A strip of tabs.
    TabList,
    /// A tab in a [`Self::TabList`].
    Tab,
    /// The content a [`Self::Tab`] shows.
    TabPanel,
    /// A section heading, at `level` 1 (most important) through 9.
    Heading {
        /// The heading level, 1 through 9.
        level: u8,
    },
    /// An image or graphic.
    Image,
    /// A hyperlink.
    Link,
    /// A dialog.
    Dialog,
    /// A scrollable region.
    ScrollView,
    /// A custom-drawn surface, typically with [`VirtualElement`] children.
    Canvas,
    /// A toolbar.
    Toolbar,
    /// A menu.
    Menu,
    /// An item in a [`Self::Menu`].
    MenuItem,
    /// A hierarchical tree.
    Tree,
    /// An item in a [`Self::Tree`].
    TreeItem,
    /// A table or grid.
    Table,
    /// A cell in a [`Self::Table`].
    Cell,
    /// Status information (a status bar, a toast).
    Status,
    /// A drop-down choice of one option (Milestone 48).
    ComboBox,
    /// A number stepped up and down.
    SpinButton,
    /// A rule between groups of content.
    Separator,
    /// An important, time-sensitive message.
    Alert,
}

/// A node's value, as assistive technology reads (and may set) it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessibleValue {
    /// A textual value (a text field's content, a combo box's selection).
    Text(String),
    /// A numeric value in a range (a slider, a progress bar).
    Range {
        /// The smallest allowed value.
        min: Scalar,
        /// The largest allowed value.
        max: Scalar,
        /// The current value.
        current: Scalar,
        /// The increment one step moves by.
        step: Scalar,
    },
}

/// The checked state of a check box, toggle button, or radio button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckedState {
    /// Not checked.
    Unchecked,
    /// Checked.
    Checked,
    /// Neither — some but not all of what it summarizes is checked.
    Mixed,
}

/// How assistive technology should announce changes to a node's name or
/// value while the person is elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LiveRegion {
    /// Changes are not announced.
    #[default]
    Off,
    /// Changes are announced when the person is idle.
    Polite,
    /// Changes are announced immediately, interrupting.
    Assertive,
}

/// An operation a node *supports*, declared so assistive technology can
/// offer it. See [`AccessibleAction`] for an invocation of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AccessibleActionKind {
    /// Activate it (press a button, follow a link).
    Invoke,
    /// Step a range value up.
    Increment,
    /// Step a range value down.
    Decrement,
    /// Expand it.
    Expand,
    /// Collapse it.
    Collapse,
    /// Toggle its checked state.
    Toggle,
    /// Select it within its container.
    Select,
    /// Set its value.
    SetValue,
    /// Scroll it into view.
    ScrollIntoView,
    /// Give it keyboard focus.
    Focus,
}

/// An operation assistive technology asked a node (or one of its
/// [`VirtualElement`]s) to perform, delivered as
/// [`crate::Event::AccessibilityAction`].
///
/// Deliberately separate from the ordinary input events: a screen reader
/// "pressing" a custom control is a request the component decides how to
/// honor, not a synthesized click.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AccessibleAction {
    /// See [`AccessibleActionKind::Invoke`].
    Invoke,
    /// See [`AccessibleActionKind::Increment`].
    Increment,
    /// See [`AccessibleActionKind::Decrement`].
    Decrement,
    /// See [`AccessibleActionKind::Expand`].
    Expand,
    /// See [`AccessibleActionKind::Collapse`].
    Collapse,
    /// See [`AccessibleActionKind::Toggle`].
    Toggle,
    /// See [`AccessibleActionKind::Select`].
    Select,
    /// Set a textual value.
    SetValue(String),
    /// Set a range value.
    SetRangeValue(Scalar),
    /// See [`AccessibleActionKind::ScrollIntoView`].
    ScrollIntoView,
    /// See [`AccessibleActionKind::Focus`].
    Focus,
}

impl AccessibleActionKind {
    const NAMES: [(Self, &'static str); 10] = [
        (Self::Invoke, "invoke"),
        (Self::Increment, "increment"),
        (Self::Decrement, "decrement"),
        (Self::Expand, "expand"),
        (Self::Collapse, "collapse"),
        (Self::Toggle, "toggle"),
        (Self::Select, "select"),
        (Self::SetValue, "set_value"),
        (Self::ScrollIntoView, "scroll_into_view"),
        (Self::Focus, "focus"),
    ];

    /// Its name where an action crosses as text: a page's `data-actions`,
    /// and the events of a browser and of a live session.
    #[must_use]
    pub fn name(self) -> &'static str {
        Self::NAMES.iter().find(|(kind, _)| *kind == self).map_or("", |(_, name)| name)
    }

    /// The kind [`Self::name`] calls `name`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::NAMES.iter().find(|(_, known)| *known == name).map(|(kind, _)| *kind)
    }

    /// The action of this kind, for the kinds that carry no value:
    /// `None` for [`Self::SetValue`].
    #[must_use]
    pub fn action(self) -> Option<AccessibleAction> {
        Some(match self {
            Self::Invoke => AccessibleAction::Invoke,
            Self::Increment => AccessibleAction::Increment,
            Self::Decrement => AccessibleAction::Decrement,
            Self::Expand => AccessibleAction::Expand,
            Self::Collapse => AccessibleAction::Collapse,
            Self::Toggle => AccessibleAction::Toggle,
            Self::Select => AccessibleAction::Select,
            Self::ScrollIntoView => AccessibleAction::ScrollIntoView,
            Self::Focus => AccessibleAction::Focus,
            Self::SetValue => return None,
        })
    }

    /// Whether it changes the value of a node with this `role`, which one that
    /// is [read-only](AccessibilityInfo::read_only) refuses. To select a radio
    /// button does; to select anything else, a row or a tab, does not.
    #[must_use]
    pub const fn changes_value(self, role: AccessibilityRole) -> bool {
        match self {
            Self::Increment | Self::Decrement | Self::Toggle | Self::SetValue => true,
            Self::Select => matches!(role, AccessibilityRole::RadioButton),
            Self::Invoke | Self::Expand | Self::Collapse | Self::ScrollIntoView | Self::Focus => {
                false
            }
        }
    }
}

impl AccessibleAction {
    /// The declared capability this invocation exercises.
    #[must_use]
    pub const fn kind(&self) -> AccessibleActionKind {
        match self {
            Self::Invoke => AccessibleActionKind::Invoke,
            Self::Increment => AccessibleActionKind::Increment,
            Self::Decrement => AccessibleActionKind::Decrement,
            Self::Expand => AccessibleActionKind::Expand,
            Self::Collapse => AccessibleActionKind::Collapse,
            Self::Toggle => AccessibleActionKind::Toggle,
            Self::Select => AccessibleActionKind::Select,
            Self::SetValue(_) | Self::SetRangeValue(_) => AccessibleActionKind::SetValue,
            Self::ScrollIntoView => AccessibleActionKind::ScrollIntoView,
            Self::Focus => AccessibleActionKind::Focus,
        }
    }
}

/// The semantic relationships a node declares to other nodes, by their
/// (component-scoped) identities.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Relationships {
    labelled_by: Option<RelationTarget>,
    described_by: Vec<RelationTarget>,
    controls: Vec<RelationTarget>,
}

/// What an accessibility relationship points at: a key, naming a node of
/// the component that declares the relationship, or the node of another
/// component that made this with [`crate::ComponentContext::relation_target`]
/// (see "Relationship keys" in [`crate::accessibility`]).
///
/// It serializes, so an island's props can hold one: a node of the page
/// outside every island, which the island's field is labelled by. Read
/// back, it names that node and none of the reader's own, whatever their
/// keys are.
///
/// ```
/// use rustnative_core::RelationTarget;
///
/// let own = RelationTarget::from("title");
/// let sent = serde_json::to_string(&own)?;
/// assert_eq!(sent, "\"title\"");
/// assert_eq!(serde_json::from_str::<RelationTarget>(&sent)?, own);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RelationTarget {
    pub(crate) id: NodeId,
    /// Whether `id` already names a node of one component, rather than a
    /// key of whichever one declares the relationship.
    pub(crate) placed: bool,
}

impl RelationTarget {
    /// The node `key` of the component `owner`.
    pub(crate) fn of(owner: crate::identity::ComponentId, key: &str) -> Self {
        let local = NodeId::from_key(key);
        let id = if owner == crate::identity::ComponentId::ROOT {
            local
        } else {
            NodeId::scoped(owner, local)
        };
        Self { id, placed: true }
    }
}

impl From<&str> for RelationTarget {
    fn from(key: &str) -> Self {
        Self { id: NodeId::from_key(key), placed: false }
    }
}

impl From<&String> for RelationTarget {
    fn from(key: &String) -> Self {
        key.as_str().into()
    }
}

impl From<String> for RelationTarget {
    fn from(key: String) -> Self {
        key.as_str().into()
    }
}

/// Portable accessibility metadata attached to a node (or to a
/// [`VirtualElement`]).
///
/// # Example
///
/// ```
/// use rustnative_core::{
///     AccessibilityInfo, AccessibilityRole, AccessibleActionKind, AccessibleValue, Node,
/// };
///
/// // A custom-drawn slider: one native object, fully described.
/// let volume = Node::column("volume", []).with_accessibility(
///     AccessibilityInfo::new(AccessibilityRole::Slider)
///         .name("Volume")
///         .labelled_by("volume-caption")
///         .range(0.0, 100.0, 35.0, 5.0)
///         .action(AccessibleActionKind::SetValue)
///         .action(AccessibleActionKind::Increment)
///         .action(AccessibleActionKind::Decrement)
///         .focusable(true),
/// );
/// let info = volume.accessibility();
/// assert!(matches!(info.value(), Some(AccessibleValue::Range { .. })));
/// assert!(info.supports(AccessibleActionKind::Increment));
///
/// // The same node in markup:
/// let markup = rustnative_core::rsx! {
///     <Column
///         key="volume"
///         accessibility={AccessibilityInfo::new(AccessibilityRole::Slider)
///             .name("Volume")
///             .labelled_by("volume-caption")
///             .range(0.0, 100.0, 35.0, 5.0)
///             .action(AccessibleActionKind::SetValue)
///             .action(AccessibleActionKind::Increment)
///             .action(AccessibleActionKind::Decrement)
///             .focusable(true)}
///     ></Column>
/// };
/// assert_eq!(markup, volume);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent semantic states, not a state machine"
)]
pub struct AccessibilityInfo {
    role: AccessibilityRole,
    name: Option<String>,
    description: Option<String>,
    automation_id: Option<String>,
    focusable: bool,
    value: Option<AccessibleValue>,
    checked: Option<CheckedState>,
    expanded: Option<bool>,
    selected: Option<bool>,
    read_only: bool,
    required: bool,
    busy: bool,
    live: LiveRegion,
    position: Option<(u32, u32)>,
    level: Option<u32>,
    actions: BTreeSet<AccessibleActionKind>,
    relationships: Relationships,
    elements: Vec<VirtualElement>,
    /// How many levels deep `elements` nest: 0 with none. A byte, as every
    /// node carries it.
    levels: u8,
}

impl AccessibilityInfo {
    /// Creates accessibility metadata for `role`, with nothing else set and
    /// not focusable.
    #[must_use]
    pub fn new(role: AccessibilityRole) -> Self {
        Self {
            role,
            name: None,
            description: None,
            automation_id: None,
            focusable: false,
            value: None,
            checked: None,
            expanded: None,
            selected: None,
            read_only: false,
            required: false,
            busy: false,
            live: LiveRegion::Off,
            position: None,
            level: None,
            actions: BTreeSet::new(),
            relationships: Relationships::default(),
            elements: Vec::new(),
            levels: 0,
        }
    }

    /// Sets the accessible name (the primary label assistive technology
    /// announces for this node).
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the accessible description (supplementary detail announced
    /// after the name).
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets a stable identifier test automation can find this node by,
    /// independent of its (possibly localized) name.
    #[must_use]
    pub fn automation_id(mut self, id: impl Into<String>) -> Self {
        self.automation_id = Some(id.into());
        self
    }

    /// Sets whether this node can receive keyboard focus.
    #[must_use]
    pub const fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    /// Sets a textual value.
    #[must_use]
    pub fn text_value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(AccessibleValue::Text(value.into()));
        self
    }

    /// This metadata without a textual value, which for a masked field is
    /// the secret or says something of it.
    pub(crate) fn without_text_value(mut self) -> Self {
        if matches!(self.value, Some(AccessibleValue::Text(_))) {
            self.value = None;
        }
        self
    }

    /// Sets a range value: `current` within `min..=max`, moving by `step`.
    #[must_use]
    pub fn range(mut self, min: f32, max: f32, current: f32, step: f32) -> Self {
        self.value = Some(AccessibleValue::Range {
            min: Scalar::new(min),
            max: Scalar::new(max),
            current: Scalar::new(current.clamp(min.min(max), max.max(min))),
            step: Scalar::new(step),
        });
        self
    }

    /// Sets the checked state.
    #[must_use]
    pub const fn checked(mut self, state: CheckedState) -> Self {
        self.checked = Some(state);
        self
    }

    /// Sets whether the node is expanded (only meaningful for nodes that
    /// can expand).
    #[must_use]
    pub const fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    /// Sets whether the node is selected within its container.
    #[must_use]
    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Marks the node's value as one a person can read and not change: of a
    /// text field of any kind, a spinner, a check box, a radio button, a
    /// toggle, a slider, a select, a list box or a date picker.
    ///
    /// The control keeps its place in the Tab order, and its text can be
    /// selected and copied (but for a masked field's). Nothing the person
    /// does changes it, and the application hears of no change; assistive
    /// technology says that it is read-only. The application still changes
    /// it, by what it renders. A select, a list or a calendar may open and be
    /// looked through, which chooses nothing, and a key the control has no use
    /// for goes on as from any other: a shortcut to its command, Enter to the
    /// default button. (A control that is out of use is
    /// [`Node::disabled`](crate::Node::disabled): it takes no focus.)
    ///
    /// It is what a person's own controls do, not a check: a server decides
    /// itself what a person may change.
    #[must_use]
    pub const fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Marks the node as required (a form field that must be filled).
    #[must_use]
    pub const fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    /// Marks the node as busy (its content is being updated).
    #[must_use]
    pub const fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    /// Makes changes to this node's name or value announced (see
    /// [`LiveRegion`]). A text field that is itself a live region has its
    /// value spoken as the person types it, unless the field is masked.
    #[must_use]
    pub const fn live(mut self, live: LiveRegion) -> Self {
        self.live = live;
        self
    }

    /// Declares this node the `index`th (1-based) of `size` items in its
    /// set — what assistive technology announces as "3 of 250", and what
    /// lets a virtualized list with only a few realized items still report
    /// its true length.
    #[must_use]
    pub const fn position_in_set(mut self, index: u32, size: u32) -> Self {
        self.position = Some((index, size));
        self
    }

    /// Declares how deep this node is in a tree, 1 at the top. A heading has
    /// its level in its role ([`AccessibilityRole::Heading`]).
    #[must_use]
    pub const fn level(mut self, level: u32) -> Self {
        self.level = Some(level);
        self
    }

    /// Declares support for `action`.
    #[must_use]
    pub fn action(mut self, action: AccessibleActionKind) -> Self {
        self.actions.insert(action);
        self
    }

    /// Names the node whose text labels this one: a key of this component,
    /// or a [`RelationTarget`] another component made.
    #[must_use]
    pub fn labelled_by(mut self, target: impl Into<RelationTarget>) -> Self {
        self.relationships.labelled_by = Some(target.into());
        self
    }

    /// Adds a node whose text describes this one, named as for
    /// [`Self::labelled_by`].
    #[must_use]
    pub fn described_by(mut self, target: impl Into<RelationTarget>) -> Self {
        self.relationships.described_by.push(target.into());
        self
    }

    /// Adds a node whose content or presence this one controls, named as
    /// for [`Self::labelled_by`].
    #[must_use]
    pub fn controls(mut self, target: impl Into<RelationTarget>) -> Self {
        self.relationships.controls.push(target.into());
        self
    }

    /// Adds a semantic child that has no native object of its own (see
    /// [`VirtualElement`]).
    ///
    /// Elements nest at most [`crate::Node::MAX_DEPTH`] levels, as nodes
    /// do: one that already nests that many is left out, because finding,
    /// copying, and announcing an element take a level of stack for each.
    #[must_use]
    pub fn element(mut self, element: VirtualElement) -> Self {
        if usize::from(element.info.levels) < MAX_LEVELS {
            self.levels = self.levels.max(element.info.levels + 1);
            self.elements.push(element);
        }
        self
    }

    /// Returns the accessible role.
    #[must_use]
    pub const fn role(&self) -> AccessibilityRole {
        self.role
    }

    /// Returns the accessible name, if one was set.
    #[must_use]
    pub fn name_hint(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Returns the accessible description, if one was set.
    #[must_use]
    pub fn description_hint(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// Returns the automation id, if one was set.
    #[must_use]
    pub fn automation_id_hint(&self) -> Option<&str> {
        self.automation_id.as_deref()
    }

    /// Returns whether this node can receive keyboard focus.
    #[must_use]
    pub const fn is_focusable(&self) -> bool {
        self.focusable
    }

    /// Returns the value, if any.
    #[must_use]
    pub const fn value(&self) -> Option<&AccessibleValue> {
        self.value.as_ref()
    }

    /// Returns the checked state, if this node has one.
    #[must_use]
    pub const fn checked_state(&self) -> Option<CheckedState> {
        self.checked
    }

    /// Returns whether the node is expanded, if it can expand.
    #[must_use]
    pub const fn expanded_state(&self) -> Option<bool> {
        self.expanded
    }

    /// Returns whether the node is selected, if it is selectable.
    #[must_use]
    pub const fn selected_state(&self) -> Option<bool> {
        self.selected
    }

    /// Returns whether the value is read-only.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Returns whether the node is required.
    #[must_use]
    pub const fn is_required(&self) -> bool {
        self.required
    }

    /// Returns whether the node is busy.
    #[must_use]
    pub const fn is_busy(&self) -> bool {
        self.busy
    }

    /// Returns the live-region setting.
    #[must_use]
    pub const fn live_region(&self) -> LiveRegion {
        self.live
    }

    /// Returns `(index, size)` if the node declared its position in a set.
    #[must_use]
    pub const fn position(&self) -> Option<(u32, u32)> {
        self.position
    }

    /// Returns the heading's level, or the one [`Self::level`] declared.
    #[must_use]
    pub const fn stated_level(&self) -> Option<u32> {
        match self.role {
            AccessibilityRole::Heading { level } => Some(level as u32),
            _ => self.level,
        }
    }

    /// Returns whether `action` is supported.
    #[must_use]
    pub fn supports(&self, action: AccessibleActionKind) -> bool {
        self.actions.contains(&action)
    }

    /// Iterates the supported actions, in a stable order.
    pub fn actions(&self) -> impl Iterator<Item = AccessibleActionKind> + '_ {
        self.actions.iter().copied()
    }

    /// Returns the node this one is labelled by, if declared.
    #[must_use]
    pub fn labelled_by_node(&self) -> Option<NodeId> {
        self.relationships.labelled_by.map(|target| target.id)
    }

    /// Iterates the nodes that describe this one, in declaration order.
    pub fn described_by_nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.relationships.described_by.iter().map(|target| target.id)
    }

    /// Iterates the nodes this one controls, in declaration order.
    pub fn controls_nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.relationships.controls.iter().map(|target| target.id)
    }

    /// Returns the semantic children with no native object of their own.
    #[must_use]
    pub fn elements(&self) -> &[VirtualElement] {
        &self.elements
    }

    /// Finds a virtual element (at any depth) by its id.
    #[must_use]
    pub fn find_element(&self, id: NodeId) -> Option<&VirtualElement> {
        self.elements.iter().find_map(|element| element.find(id))
    }

    /// Gives `each` the ids of the elements, at any depth, and of the nodes
    /// that a relationship names in another component. One it names by a key
    /// of its own component is made by the same render.
    pub(crate) fn carried_ids(&self, each: &mut impl FnMut(NodeId)) {
        let Relationships { labelled_by, described_by, controls } = &self.relationships;
        let targets = labelled_by.iter().chain(described_by).chain(controls);
        targets.filter(|target| target.placed).for_each(|target| each(target.id));
        for element in &self.elements {
            each(element.id);
            element.info.carried_ids(each);
        }
    }

    /// Rewrites every relationship target that is still a key through
    /// `scope` — how the component runtime turns local keys into the
    /// component-scoped identities nodes are realized under.
    pub(crate) fn scope_relationships(&mut self, scope: &impl Fn(NodeId) -> NodeId) {
        let relationships = &mut self.relationships;
        let targets = relationships
            .labelled_by
            .iter_mut()
            .chain(&mut relationships.described_by)
            .chain(&mut relationships.controls);
        for target in targets.filter(|target| !target.placed) {
            *target = RelationTarget { id: scope(target.id), placed: true };
        }
        for element in &mut self.elements {
            element.info.scope_relationships(scope);
        }
    }
}

/// A semantic element inside a node that has no native object of its own —
/// see the module documentation.
///
/// # Example
///
/// ```
/// use rustnative_core::{
///     AccessibilityInfo, AccessibilityRole, AccessibleActionKind, Node, Rect, VirtualElement,
/// };
///
/// // A chart drawn as one surface, with each bar individually accessible.
/// let chart = Node::column("chart", []).with_accessibility(
///     AccessibilityInfo::new(AccessibilityRole::Canvas)
///         .name("Sales by quarter")
///         .element(VirtualElement::new(
///             "q1",
///             AccessibilityInfo::new(AccessibilityRole::Button)
///                 .name("Q1: 1.2M")
///                 .action(AccessibleActionKind::Invoke),
///             Rect::new(0, 40, 30, 60),
///         )),
/// );
/// assert_eq!(chart.accessibility().elements().len(), 1);
///
/// // The same node in markup:
/// let bar = VirtualElement::new(
///     "q1",
///     AccessibilityInfo::new(AccessibilityRole::Button).name("Q1: 1.2M").action(AccessibleActionKind::Invoke),
///     Rect::new(0, 40, 30, 60),
/// );
/// let described = AccessibilityInfo::new(AccessibilityRole::Canvas).name("Sales by quarter").element(bar);
/// assert_eq!(rustnative_core::rsx! { <Column key="chart" accessibility={described}></Column> }, chart);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualElement {
    id: NodeId,
    info: AccessibilityInfo,
    bounds: Rect,
}

impl VirtualElement {
    /// An element identified by `key` (unique within its node), described
    /// by `info`, occupying `bounds` in the node's local coordinates.
    ///
    /// Nest elements by giving `info` elements of its own.
    #[must_use]
    pub fn new(key: impl AsRef<str>, info: AccessibilityInfo, bounds: Rect) -> Self {
        Self { id: NodeId::from_key(key.as_ref()), info, bounds }
    }

    /// The element's id — its key, interned like a node key and *not*
    /// component-scoped, since it only means something relative to its
    /// node.
    #[must_use]
    pub const fn id(&self) -> NodeId {
        self.id
    }

    /// The element's accessibility metadata (including its own children).
    #[must_use]
    pub const fn info(&self) -> &AccessibilityInfo {
        &self.info
    }

    /// The element's bounds in its node's local coordinates.
    #[must_use]
    pub const fn bounds(&self) -> Rect {
        self.bounds
    }

    fn find(&self, id: NodeId) -> Option<&Self> {
        if self.id == id {
            return Some(self);
        }
        self.info.elements.iter().find_map(|element| element.find(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessibility_info_builder_round_trips() {
        let info = AccessibilityInfo::new(AccessibilityRole::Button)
            .name("Submit")
            .description("Submits the form")
            .automation_id("submit-button")
            .focusable(true);
        assert_eq!(info.role(), AccessibilityRole::Button);
        assert_eq!(info.name_hint(), Some("Submit"));
        assert_eq!(info.description_hint(), Some("Submits the form"));
        assert_eq!(info.automation_id_hint(), Some("submit-button"));
        assert!(info.is_focusable());
    }

    #[test]
    fn a_range_value_is_clamped_into_its_bounds() {
        let info = AccessibilityInfo::new(AccessibilityRole::Slider).range(0.0, 10.0, 99.0, 1.0);
        let Some(AccessibleValue::Range { current, .. }) = info.value() else {
            panic!("a range was set");
        };
        assert!((current.get() - 10.0).abs() < f32::EPSILON);
    }

    #[test]
    fn states_actions_and_relationships_are_recorded() {
        let info = AccessibilityInfo::new(AccessibilityRole::CheckBox)
            .checked(CheckedState::Mixed)
            .expanded(false)
            .selected(true)
            .required(true)
            .busy(true)
            .read_only(true)
            .live(LiveRegion::Assertive)
            .position_in_set(3, 250)
            .level(2)
            .action(AccessibleActionKind::Toggle)
            .labelled_by("caption")
            .described_by("hint")
            .controls("panel");
        assert_eq!(info.checked_state(), Some(CheckedState::Mixed));
        assert_eq!(info.expanded_state(), Some(false));
        assert_eq!(info.selected_state(), Some(true));
        assert!(info.is_required() && info.is_busy() && info.is_read_only());
        assert_eq!(info.live_region(), LiveRegion::Assertive);
        assert_eq!(info.position(), Some((3, 250)));
        assert_eq!(info.stated_level(), Some(2));
        let heading = AccessibilityInfo::new(AccessibilityRole::Heading { level: 3 });
        assert_eq!(heading.level(1).stated_level(), Some(3), "a heading's is its role's");
        assert!(info.supports(AccessibleActionKind::Toggle));
        assert!(!info.supports(AccessibleActionKind::Invoke));
        assert_eq!(info.labelled_by_node(), Some(NodeId::from_key("caption")));
        assert!(info.described_by_nodes().eq([NodeId::from_key("hint")]));
        assert!(info.controls_nodes().eq([NodeId::from_key("panel")]));
    }

    // L6-F25: every backend walks these a stack frame to a level.
    #[test]
    fn virtual_elements_nest_no_deeper_than_nodes() {
        let bounds = Rect::new(0, 0, 1, 1);
        let mut info = AccessibilityInfo::new(AccessibilityRole::Group);
        for level in 0..3 * crate::Node::MAX_DEPTH {
            let element = VirtualElement::new(format!("level-{level}"), info, bounds);
            info = AccessibilityInfo::new(AccessibilityRole::Group).element(element);
        }
        let mut deepest = 0;
        let mut elements = info.elements();
        while let Some(element) = elements.first() {
            deepest += 1;
            elements = element.info().elements();
        }
        assert!((1..=crate::Node::MAX_DEPTH).contains(&deepest), "{deepest} levels");
    }

    #[test]
    fn nested_virtual_elements_are_found_by_id() {
        let inner = VirtualElement::new(
            "inner",
            AccessibilityInfo::new(AccessibilityRole::Button),
            Rect::new(1, 1, 2, 2),
        );
        let outer = VirtualElement::new(
            "outer",
            AccessibilityInfo::new(AccessibilityRole::Group).element(inner),
            Rect::new(0, 0, 10, 10),
        );
        let info = AccessibilityInfo::new(AccessibilityRole::Canvas).element(outer);
        assert_eq!(
            info.find_element(NodeId::from_key("inner")).map(VirtualElement::bounds),
            Some(Rect::new(1, 1, 2, 2))
        );
        assert!(info.find_element(NodeId::from_key("missing")).is_none());
    }

    #[test]
    fn every_invoked_action_maps_to_the_capability_it_needs() {
        assert_eq!(
            AccessibleAction::SetRangeValue(Scalar::ONE).kind(),
            AccessibleActionKind::SetValue
        );
        assert_eq!(AccessibleAction::SetValue("x".into()).kind(), AccessibleActionKind::SetValue);
        assert_eq!(AccessibleAction::Toggle.kind(), AccessibleActionKind::Toggle);
    }
}

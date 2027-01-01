//! The framework's declarative UI tree: [`Node`] and its per-kind payloads.
//!
//! A [`Node`] tree is what a [`crate::Component`] returns from `view`/
//! `render`. It is pure data — no native object, no reconciliation state —
//! which is what lets [`crate::reconcile::TreeSnapshot`] treat it as the
//! single source of truth to diff against on every render (see
//! `crate::reconcile` for the next stage of the pipeline).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use crate::command::CommandId;
use crate::control::{CalendarDate, Control};
use crate::extents::{Axis, VirtualListStyle};
use crate::geometry::{
    Alignment, ColumnStyle, EdgeInsets, LayoutStyle, Overflow, RowStyle, SizeMode,
};
use crate::graphics::{DrawList, ImageData};
use crate::identity::NodeId;
use crate::input::Scalar;
use crate::input::{Cursor, InputInterest};
use crate::motion::{AnimatedProperty, Transition};
use crate::semantics::AccessibilityInfo;
use crate::style::{ControlState, DeclarationSet, StateStyles, VisualStyle};

mod children;
pub(crate) mod resolve;
pub use children::{Children, ChildrenIter};
pub(crate) use resolve::{ResolveEnv, resolve_node};

pub use crate::kind::NodeKind;

/// The same field of whichever node kind `$node` is.
macro_rules! node_field {
    ($node:expr, $field:ident) => {
        match $node {
            Node::Label(node) => &node.$field,
            Node::Button(node) => &node.$field,
            Node::TextInput(node) => &node.$field,
            Node::TabBar(node) => &node.$field,
            Node::Control(node) => &node.$field,
            Node::Canvas(node) => &node.$field,
            Node::Surface(node) => &node.$field,
            Node::Column(node) => &node.$field,
            Node::Row(node) => &node.$field,
        }
    };
    (mut $node:expr, $field:ident) => {
        match $node {
            Node::Label(node) => &mut node.$field,
            Node::Button(node) => &mut node.$field,
            Node::TextInput(node) => &mut node.$field,
            Node::TabBar(node) => &mut node.$field,
            Node::Control(node) => &mut node.$field,
            Node::Canvas(node) => &mut node.$field,
            Node::Surface(node) => &mut node.$field,
            Node::Column(node) => &mut node.$field,
            Node::Row(node) => &mut node.$field,
        }
    };
}

/// The framework's declarative UI tree.
#[derive(Debug, Clone, Eq)]
pub enum Node {
    /// A static, non-interactive text label.
    Label(Label),
    /// An activatable push button.
    Button(Button),
    /// An editable single-line text field.
    TextInput(TextInput),
    /// Custom drawing: a [`DrawList`] realized by the platform's 2D API
    /// (see [`crate::graphics`]).
    Canvas(Canvas),
    /// A bare platform surface an application renders into itself (see
    /// [`crate::graphics`]).
    Surface(Surface),
    /// A strip of tabs, one selected (see [`Node::tab_bar`]).
    TabBar(TabBar),
    /// A native control: a check box, slider, select, date picker, and the
    /// rest of [`Control`] (see [`Node::control`]).
    Control(ControlNode),
    /// A container that lays its children out vertically.
    Column(Column),
    /// A container that lays its children out horizontally.
    Row(Row),
}

/// What was set on a node since a component gave it as the root of its
/// output. The runtime asks this of a child's root in its parent's output: a
/// child that renders alone gives a new one, on which the parent's settings
/// have to be again. By the call, not the value: a parent's
/// `.disabled(true)` counts on a child that is disabled itself.
///
/// It is no part of what the node is, so nodes that differ in it alone are
/// equal and print alike. Only as content that is handed on they differ
/// ([`with_what_was_set`]).
///
/// It also says what somebody else than the component that made the node allowed
/// again: a press asks that component too, whose word it then is not
/// ([`Node::is_allowed_since`]).
///
/// One byte of flags: three `bool`s made every node 16 bytes larger.
#[derive(Clone, Copy, Default)]
struct SinceGiven(u8);

impl SinceGiven {
    const HIDDEN: Self = Self(1);
    const ITEM_INDEX: Self = Self(1 << 1);
    /// Anything else.
    const OTHER: Self = Self(1 << 2);
    /// `.disabled(false)`, `.hidden(false)`, and that it is read only no more.
    const ENABLED: Self = Self(1 << 3);
    const SHOWN: Self = Self(1 << 4);
    const EDITABLE: Self = Self(1 << 5);
    /// A command of somebody else's, whose state counts then.
    const BOUND: Self = Self(1 << 6);
    /// All that is allowed.
    const ALLOWED: Self = Self(Self::ENABLED.0 | Self::SHOWN.0 | Self::EDITABLE.0 | Self::BOUND.0);

    /// Notes all that `what` has, too.
    fn add(&mut self, what: Self) {
        self.0 |= what.0;
    }

    fn has(self, what: Self) -> bool {
        self.0 & what.0 != 0
    }
}

impl PartialEq for SinceGiven {
    fn eq(&self, other: &Self) -> bool {
        !COMPARES_WHAT_WAS_SET.get() || self.0 == other.0
    }
}

impl Eq for SinceGiven {}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        if NOTES_CONTENT.get() {
            self.note_content();
            return true;
        }
        match (self, other) {
            (Self::Label(one), Self::Label(other)) => one == other,
            (Self::Button(one), Self::Button(other)) => one == other,
            (Self::TextInput(one), Self::TextInput(other)) => one == other,
            (Self::Canvas(one), Self::Canvas(other)) => one == other,
            (Self::Surface(one), Self::Surface(other)) => one == other,
            (Self::TabBar(one), Self::TabBar(other)) => one == other,
            (Self::Control(one), Self::Control(other)) => one == other,
            (Self::Column(one), Self::Column(other)) => one == other,
            (Self::Row(one), Self::Row(other)) => one == other,
            _ => false,
        }
    }
}

thread_local! {
    /// Whether nodes are asked only which content they are ([`content_of`]).
    static NOTES_CONTENT: Cell<bool> = const { Cell::new(false) };
    /// What they have answered.
    static CONTENT: RefCell<Vec<NodeId>> = const { RefCell::new(Vec::new()) };
}

/// Whether nodes are asked which content they are, and not compared.
fn notes_content() -> bool {
    NOTES_CONTENT.get()
}

/// The content in `props`: the roots of other components' outputs, each as
/// often as it is there. Asked by comparing them with themselves, which
/// reaches every node that `props` are compared by; `None` where they are not
/// equal even so (a number that is none), and a node may have been missed.
pub(crate) fn content_of<P: PartialEq>(props: &P) -> Option<Vec<NodeId>> {
    /// Empties both, also when an application's `eq` panics.
    struct Ends;
    impl Drop for Ends {
        fn drop(&mut self) {
            NOTES_CONTENT.set(false);
            CONTENT.take();
        }
    }
    NOTES_CONTENT.set(true);
    let _ends = Ends;
    props.eq(props).then(|| CONTENT.take())
}

thread_local! {
    /// Whether nodes that differ in what was set on them alone are different.
    static COMPARES_WHAT_WAS_SET: Cell<bool> = const { Cell::new(false) };
}

/// `compare`, with nodes that differ in what was set on them alone told apart:
/// a component that was handed content has to be handed it again when its
/// parent sets something on it that it says already. The content's component
/// may say something else later, and the parent's setting has to last.
pub(crate) fn with_what_was_set<T>(compare: impl FnOnce() -> T) -> T {
    /// Puts back what it was, also when an application's `eq` panics.
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            COMPARES_WHAT_WAS_SET.set(self.0);
        }
    }
    let _before = Before(COMPARES_WHAT_WAS_SET.replace(true));
    compare()
}

impl std::fmt::Debug for SinceGiven {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

impl Node {
    /// Notes the roots of other components' outputs in this node, which the
    /// component that renders now has made or was handed ([`content_of`]).
    fn note_content(&self) {
        let mut pending = vec![self];
        while let Some(node) = pending.pop() {
            crate::perf::visit(1);
            if node.id().owner().is_some() {
                CONTENT.with_borrow_mut(|content| content.push(node.id()));
            } else {
                pending.extend(node.child_nodes().iter());
            }
        }
    }

    /// Creates a [`Label`] node with the default layout.
    /// Creates a static text node.
    ///
    /// `key` is the node's identity. It only has to be unique among the
    /// nodes one component renders — see [`crate::identity`] for why keys
    /// are scoped that way rather than globally.
    ///
    /// # Example
    ///
    /// ```
    /// use rustnative_core::{AccessibilityRole, Node};
    ///
    /// let label = Node::label("total", "Total: 42");
    /// // A label describes itself: static text, and not a keyboard stop.
    /// assert_eq!(label.accessibility().role(), AccessibilityRole::Label);
    /// assert!(!label.accessibility().is_focusable());
    ///
    /// // The same node in markup:
    /// let markup = rustnative_core::rsx! { <Label key="total" text="Total: 42" /> };
    /// assert_eq!(markup, label);
    /// ```
    pub fn label(key: impl AsRef<str>, text: impl Into<String>) -> Self {
        Self::Label(Label::new(NodeId::from_key(key.as_ref()), text, LayoutStyle::default()))
    }

    /// Creates a [`Label`] node with an explicit layout.
    pub fn label_with_layout(
        key: impl AsRef<str>,
        text: impl Into<String>,
        layout: LayoutStyle,
    ) -> Self {
        Self::Label(Label::new(NodeId::from_key(key.as_ref()), text, layout))
    }

    /// Creates a [`Button`] node with the default layout.
    /// Creates an activatable button.
    ///
    /// Buttons default to being keyboard-focusable and to
    /// [`AccessibilityRole::Button`]; use [`Self::with_accessibility`] where
    /// that is wrong, or where the announced name should differ from the
    /// visible caption.
    ///
    /// # Example
    ///
    /// ```
    /// use rustnative_core::{AccessibilityInfo, AccessibilityRole, Node};
    ///
    /// let submit = Node::button("submit", "Submit");
    /// assert!(submit.accessibility().is_focusable());
    ///
    /// // A decorative button, out of the tab order:
    /// let decorative = Node::button("chevron", ">")
    ///     .with_accessibility(AccessibilityInfo::new(AccessibilityRole::None));
    /// assert!(!decorative.accessibility().is_focusable());
    ///
    /// // Or one whose caption is an icon and whose announced name is not:
    /// let icon = Node::button("delete", "\u{1F5D1}").with_accessibility(
    ///     AccessibilityInfo::new(AccessibilityRole::Button)
    ///         .name("Delete this item")
    ///         .focusable(true),
    /// );
    /// assert_eq!(icon.accessibility().name_hint(), Some("Delete this item"));
    ///
    /// // The same three in markup:
    /// use rustnative_core::rsx;
    /// assert_eq!(rsx! { <Button key="submit" text="Submit" /> }, submit);
    /// assert_eq!(
    ///     rsx! { <Button key="chevron" text=">" accessibility={AccessibilityInfo::new(AccessibilityRole::None)} /> },
    ///     decorative,
    /// );
    /// let named = AccessibilityInfo::new(AccessibilityRole::Button).name("Delete this item").focusable(true);
    /// assert_eq!(rsx! { <Button key="delete" text="\u{1F5D1}" accessibility={named} /> }, icon);
    /// ```
    ///
    /// [`AccessibilityRole::Button`]: crate::AccessibilityRole::Button
    pub fn button(key: impl AsRef<str>, text: impl Into<String>) -> Self {
        Self::Button(Button::new(NodeId::from_key(key.as_ref()), text, LayoutStyle::default()))
    }

    /// Creates a [`Button`] node with an explicit layout.
    pub fn button_with_layout(
        key: impl AsRef<str>,
        text: impl Into<String>,
        layout: LayoutStyle,
    ) -> Self {
        Self::Button(Button::new(NodeId::from_key(key.as_ref()), text, layout))
    }

    /// Creates a canvas that draws `draw_list`.
    ///
    /// A canvas is a leaf: it takes part in layout like any node (give it a
    /// size — it has no intrinsic one), redraws when its draw list changes
    /// and only then, and reports pointer input with the
    /// [hit region](DrawList::hit_region) it landed in. See
    /// [`crate::graphics`] for when to reach for one.
    ///
    /// # Example
    ///
    /// ```
    /// use rustnative_core::{Color, DrawList, LayoutStyle, Node, Paint, RectF, SizeMode};
    ///
    /// let swatch = Node::canvas(
    ///     "swatch",
    ///     DrawList::new()
    ///         .fill_ellipse(RectF::new(0.0, 0.0, 40.0, 40.0), Paint::color(Color::rgb(200, 40, 40))),
    ///     LayoutStyle::new().width(SizeMode::Fixed(40)).height(SizeMode::Fixed(40)),
    /// );
    /// assert!(matches!(swatch, Node::Canvas(_)));
    ///
    /// // The same canvas in markup:
    /// let markup = rustnative_core::rsx! {
    ///     <Canvas
    ///         key="swatch"
    ///         draw_list={DrawList::new().fill_ellipse(RectF::new(0.0, 0.0, 40.0, 40.0), Paint::color(Color::rgb(200, 40, 40)))}
    ///         width={SizeMode::Fixed(40)}
    ///         height={SizeMode::Fixed(40)}
    ///     />
    /// };
    /// assert_eq!(markup, swatch);
    /// ```
    pub fn canvas(key: impl AsRef<str>, draw_list: DrawList, layout: LayoutStyle) -> Self {
        Self::Canvas(Canvas::new(NodeId::from_key(key.as_ref()), draw_list, layout))
    }

    /// Creates a native surface: a platform window the framework positions
    /// and sizes, and never paints.
    ///
    /// The application draws into it with its own GPU API, attached through
    /// the handle its backend gives out, and learns its size from
    /// [`crate::Event::SurfaceResized`]. See [`crate::graphics`].
    pub fn native_surface(key: impl AsRef<str>, layout: LayoutStyle) -> Self {
        Self::Surface(Surface::new(
            NodeId::from_key(key.as_ref()),
            SurfaceContent::Rendered,
            layout,
        ))
    }

    /// Adopts a foreign native object — a control the framework did not
    /// write — as a leaf of the tree (embedding outward, `PLAN.md`
    /// Milestone 40).
    ///
    /// `kind` names a factory the application registered on its backend
    /// (on Windows, `rustnative_windows::register_foreign`), which creates the
    /// object inside the window the framework gives it. The framework then
    /// measures it (the factory's preferred size), lays it out, clips it,
    /// and destroys it on the same rules as any object it realized itself —
    /// unless the factory declares it borrowed, when it is only hidden and
    /// handed back. Its accessibility is the object's own.
    ///
    /// ```
    /// use rustnative_core::{LayoutStyle, Node, SizeMode};
    ///
    /// let calendar = Node::foreign("date", "month-calendar", LayoutStyle::new().width(SizeMode::Auto));
    /// assert_eq!(calendar.foreign_kind(), Some("month-calendar"));
    ///
    /// // The same node in markup:
    /// let markup = rustnative_core::rsx! {
    ///     <Foreign key="date" kind="month-calendar" width={SizeMode::Auto} />
    /// };
    /// assert_eq!(markup, calendar);
    /// ```
    pub fn foreign(key: impl AsRef<str>, kind: impl Into<String>, layout: LayoutStyle) -> Self {
        Self::Surface(Surface::new(
            NodeId::from_key(key.as_ref()),
            SurfaceContent::Foreign(kind.into()),
            layout,
        ))
    }

    /// The factory kind of a [`Self::foreign`] node.
    #[must_use]
    pub fn foreign_kind(&self) -> Option<&str> {
        match self {
            Self::Surface(surface) => match surface.content() {
                SurfaceContent::Foreign(kind) => Some(kind),
                SurfaceContent::Rendered => None,
            },
            _ => None,
        }
    }

    /// Creates a strip of tabs labelled `labels`, with `selected` chosen.
    ///
    /// Realized as the platform's own tab control, so it looks, sounds (to
    /// a screen reader), and behaves like every other tab strip on the
    /// system. Choosing a tab raises [`crate::Event::TabSelected`]; the
    /// component answers by rendering the new selection, and — to keep every
    /// tab's content alive while another is shown — renders each tab's
    /// content with [`Self::hidden`] set on all but the selected one.
    ///
    /// # Example
    ///
    /// ```
    /// use rustnative_core::{LayoutStyle, Node};
    ///
    /// let tabs = Node::tab_bar("sections", ["General", "Advanced"], 1, LayoutStyle::new());
    /// let Node::TabBar(bar) = &tabs else { panic!("a tab bar") };
    /// assert_eq!(bar.tabs().selected(), 1);
    ///
    /// // The same tab bar in markup:
    /// let markup = rustnative_core::rsx! { <TabBar key="sections" labels={["General", "Advanced"]} selected=1 /> };
    /// assert_eq!(markup, tabs);
    /// ```
    pub fn tab_bar(
        key: impl AsRef<str>,
        labels: impl IntoIterator<Item = impl Into<String>>,
        selected: usize,
        layout: LayoutStyle,
    ) -> Self {
        Self::TabBar(TabBar::new(
            NodeId::from_key(key.as_ref()),
            Tabs::new(labels, selected),
            layout,
        ))
    }

    /// Returns this node's tabs, if it is a tab bar.
    #[must_use]
    pub fn tabs(&self) -> Option<&Tabs> {
        match self {
            Self::TabBar(bar) => Some(bar.tabs()),
            _ => None,
        }
    }

    /// Creates a native control (see [`crate::control`]), sized by its
    /// natural size.
    ///
    /// # Example
    ///
    /// ```
    /// use rustnative_core::{Control, Node};
    ///
    /// let remember = Node::checkbox("remember", "Remember me", true);
    /// assert_eq!(
    ///     remember.control_state(),
    ///     Some(&Control::Checkbox { label: "Remember me".into(), checked: true })
    /// );
    ///
    /// // The same control in markup:
    /// let markup = rustnative_core::rsx! { <Checkbox key="remember" label="Remember me" checked=true /> };
    /// assert_eq!(markup, remember);
    /// ```
    pub fn control(key: impl AsRef<str>, control: Control) -> Self {
        Self::control_with_layout(key, control, LayoutStyle::new())
    }

    /// Creates a native control with an explicit layout.
    ///
    /// What no host can show is brought into range here: a `min` above its
    /// `max` is swapped with it, a value outside them moves to the nearer
    /// one, a percentage stops at 100, and a selection past the end of its
    /// list is none.
    pub fn control_with_layout(
        key: impl AsRef<str>,
        control: Control,
        layout: LayoutStyle,
    ) -> Self {
        let control = control.normalized();
        let accessibility = control.accessibility();
        Self::Control(ControlNode::new(NodeId::from_key(key.as_ref()), control, layout))
            .with_accessibility(accessibility)
    }

    /// A check box (see [`Control::Checkbox`]).
    pub fn checkbox(key: impl AsRef<str>, label: impl Into<String>, checked: bool) -> Self {
        Self::control(key, Control::Checkbox { label: label.into(), checked })
    }

    /// A radio button (see [`Control::Radio`]).
    pub fn radio(key: impl AsRef<str>, label: impl Into<String>, selected: bool) -> Self {
        Self::control(key, Control::Radio { label: label.into(), selected })
    }

    /// An on/off switch (see [`Control::Toggle`]).
    pub fn toggle(key: impl AsRef<str>, label: impl Into<String>, on: bool) -> Self {
        Self::control(key, Control::Toggle { label: label.into(), on })
    }

    /// A slider over `min..=max` (see [`Control::Slider`]).
    pub fn slider(key: impl AsRef<str>, value: i64, min: i64, max: i64) -> Self {
        Self::control(key, Control::Slider { value, min, max })
    }

    /// A progress bar; `None` while how far is unknown (see
    /// [`Control::Progress`]).
    pub fn progress(key: impl AsRef<str>, percent: Option<u8>) -> Self {
        Self::control(key, Control::Progress { percent: percent.map(|p| p.min(100)) })
    }

    /// A drop-down choice among `options` (see [`Control::Select`]).
    pub fn select(
        key: impl AsRef<str>,
        options: impl IntoIterator<Item = impl Into<String>>,
        selected: Option<usize>,
    ) -> Self {
        Self::control(
            key,
            Control::Select { options: options.into_iter().map(Into::into).collect(), selected },
        )
    }

    /// A visible list to choose from (see [`Control::ListBox`]).
    pub fn list_box(
        key: impl AsRef<str>,
        items: impl IntoIterator<Item = impl Into<String>>,
        selected: Option<usize>,
    ) -> Self {
        Self::control(
            key,
            Control::ListBox { items: items.into_iter().map(Into::into).collect(), selected },
        )
    }

    /// A date picker (see [`Control::DatePicker`]).
    pub fn date_picker(key: impl AsRef<str>, date: CalendarDate) -> Self {
        Self::control(key, Control::DatePicker { date })
    }

    /// A number stepped over `min..=max` (see [`Control::Spinner`]).
    pub fn spinner(key: impl AsRef<str>, value: i64, min: i64, max: i64) -> Self {
        Self::control(key, Control::Spinner { value, min, max })
    }

    /// A horizontal rule (see [`Control::Separator`]). It has no natural
    /// width: give it `SizeMode::Fill`, or place it where the cross axis
    /// stretches.
    pub fn separator(key: impl AsRef<str>) -> Self {
        Self::control(key, Control::Separator)
    }

    /// A link (see [`Control::Link`]).
    pub fn link(key: impl AsRef<str>, text: impl Into<String>) -> Self {
        Self::control(key, Control::Link { text: text.into() })
    }

    /// Several lines of editable text (see [`Control::MultilineText`]).
    pub fn multiline_text(key: impl AsRef<str>, value: impl Into<String>) -> Self {
        Self::control(key, Control::MultilineText { value: value.into() })
    }

    /// A picture (see [`Control::Image`]).
    pub fn image(key: impl AsRef<str>, image: ImageData) -> Self {
        Self::control(key, Control::Image { image })
    }

    /// Creates a grid: children placed in `grid`'s rows and columns, each
    /// where its [`LayoutStyle::grid`] says, or in the next free cell (see
    /// [`crate::layout::GridStyle`]).
    ///
    /// ```
    /// use rustnative_core::{GridPlacement, GridStyle, LayoutStyle, Node, Track};
    ///
    /// let tracks = GridStyle::new([Track::Fixed(120), Track::Fraction(1)]).gap(8);
    /// let form = Node::grid(
    ///     "form",
    ///     tracks.clone(),
    ///     LayoutStyle::new(),
    ///     [
    ///         Node::label("name-label", "Name"),
    ///         Node::text_input("name", ""),
    ///         Node::label_with_layout("note", "Required", LayoutStyle::new().grid(GridPlacement::at(1, 1))),
    ///     ],
    /// );
    ///
    /// // The same grid in markup:
    /// let markup = rustnative_core::rsx! {
    ///     <Grid key="form" tracks={tracks}>
    ///         <Label key="name-label" text="Name" />
    ///         <TextInput key="name" value="" />
    ///         <Label key="note" text="Required" grid={GridPlacement::at(1, 1)} />
    ///     </Grid>
    /// };
    /// assert_eq!(markup, form);
    /// ```
    pub fn grid(
        key: impl AsRef<str>,
        grid: crate::geometry::GridStyle,
        layout: LayoutStyle,
        children: impl IntoIterator<Item = Self>,
    ) -> Self {
        let mut column = Column::new(
            NodeId::from_key(key.as_ref()),
            children.into_iter().collect(),
            ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0),
            layout,
        );
        column.grid = Some(grid);
        Self::Column(column)
    }

    /// Returns this node's grid tracks, if it is a grid.
    #[must_use]
    pub fn grid_style(&self) -> Option<&crate::geometry::GridStyle> {
        match self {
            Self::Column(column) => column.grid(),
            _ => None,
        }
    }

    /// Returns this node's control, if it is one.
    #[must_use]
    pub fn control_state(&self) -> Option<&Control> {
        match self {
            Self::Control(node) => Some(node.control()),
            _ => None,
        }
    }

    /// Returns this node's draw list, if it is a canvas.
    #[must_use]
    pub fn draw_list(&self) -> Option<&DrawList> {
        match self {
            Self::Canvas(canvas) => Some(canvas.draw_list()),
            _ => None,
        }
    }

    /// Creates a [`TextInput`] node with the default layout.
    pub fn text_input(key: impl AsRef<str>, value: impl Into<String>) -> Self {
        Self::TextInput(TextInput::new(
            NodeId::from_key(key.as_ref()),
            Into::<String>::into(value),
            LayoutStyle::default(),
        ))
    }

    /// Creates a [`TextInput`] node with an explicit layout.
    pub fn text_input_with_layout(
        key: impl AsRef<str>,
        value: impl Into<String>,
        layout: LayoutStyle,
    ) -> Self {
        Self::TextInput(TextInput::new(
            NodeId::from_key(key.as_ref()),
            Into::<String>::into(value),
            layout,
        ))
    }

    /// Creates a [`Column`] node with the default layout and column style.
    pub fn column(key: impl AsRef<str>, children: impl IntoIterator<Item = Node>) -> Self {
        Self::Column(Column::new(
            NodeId::from_key(key.as_ref()),
            children.into_iter().collect(),
            ColumnStyle::default(),
            LayoutStyle::default(),
        ))
    }

    /// Creates a [`Column`] node with an explicit layout and column style.
    pub fn column_with_layout(
        key: impl AsRef<str>,
        children: impl IntoIterator<Item = Node>,
        layout: LayoutStyle,
        style: ColumnStyle,
    ) -> Self {
        Self::Column(Column::new(
            NodeId::from_key(key.as_ref()),
            children.into_iter().collect(),
            style,
            layout,
        ))
    }

    /// Creates a [`Row`] node with the default layout and row style.
    pub fn row(key: impl AsRef<str>, children: impl IntoIterator<Item = Node>) -> Self {
        Self::Row(Row::new(
            NodeId::from_key(key.as_ref()),
            children.into_iter().collect(),
            RowStyle::default(),
            LayoutStyle::default(),
        ))
    }

    /// Creates a [`Row`] node with an explicit layout and row style.
    pub fn row_with_layout(
        key: impl AsRef<str>,
        children: impl IntoIterator<Item = Node>,
        layout: LayoutStyle,
        style: RowStyle,
    ) -> Self {
        Self::Row(Row::new(
            NodeId::from_key(key.as_ref()),
            children.into_iter().collect(),
            style,
            layout,
        ))
    }

    /// Returns `self` with its accessibility metadata replaced.
    #[must_use]
    pub fn with_accessibility(mut self, accessibility: AccessibilityInfo) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        // Who only gives it a name says nothing of that.
        if self.accessibility().is_read_only() && !accessibility.is_read_only() {
            self.since_given_mut().add(SinceGiven::EDITABLE);
        }
        let accessibility =
            if self.is_masked() { accessibility.without_text_value() } else { accessibility };
        match self {
            Self::Label(mut node) => {
                node.accessibility = accessibility;
                Self::Label(node)
            }
            Self::Button(mut node) => {
                node.accessibility = accessibility;
                Self::Button(node)
            }
            Self::TextInput(mut node) => {
                node.accessibility = accessibility;
                Self::TextInput(node)
            }
            Self::TabBar(mut node) => {
                node.accessibility = accessibility;
                Self::TabBar(node)
            }
            Self::Control(mut node) => {
                node.accessibility = accessibility;
                Self::Control(node)
            }
            Self::Canvas(mut node) => {
                node.accessibility = accessibility;
                Self::Canvas(node)
            }
            Self::Surface(mut node) => {
                node.accessibility = accessibility;
                Self::Surface(node)
            }
            Self::Column(mut node) => {
                node.accessibility = accessibility;
                Self::Column(node)
            }
            Self::Row(mut node) => {
                node.accessibility = accessibility;
                Self::Row(node)
            }
        }
    }

    /// Applies a node-level visual override. The active theme supplies any
    /// unspecified values when the backend resolves the style.
    #[must_use]
    pub fn with_style(mut self, style: VisualStyle) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        match self {
            Self::Label(mut node) => {
                node.visual_style = style;
                Self::Label(node)
            }
            Self::Button(mut node) => {
                node.visual_style = style;
                Self::Button(node)
            }
            Self::TextInput(mut node) => {
                node.visual_style = style;
                Self::TextInput(node)
            }
            Self::TabBar(mut node) => {
                node.visual_style = style;
                Self::TabBar(node)
            }
            Self::Control(mut node) => {
                node.visual_style = style;
                Self::Control(node)
            }
            Self::Canvas(mut node) => {
                node.visual_style = style;
                Self::Canvas(node)
            }
            Self::Surface(mut node) => {
                node.visual_style = style;
                Self::Surface(node)
            }
            Self::Column(mut node) => {
                node.visual_style = style;
                Self::Column(node)
            }
            Self::Row(mut node) => {
                node.visual_style = style;
                Self::Row(node)
            }
        }
    }

    /// Returns this node's visual style override.
    #[must_use]
    pub fn visual_style(&self) -> &VisualStyle {
        match self {
            Self::Label(node) => &node.visual_style,
            Self::Button(node) => &node.visual_style,
            Self::TextInput(node) => &node.visual_style,
            Self::TabBar(node) => &node.visual_style,
            Self::Control(node) => &node.visual_style,
            Self::Canvas(node) => &node.visual_style,
            Self::Surface(node) => &node.visual_style,
            Self::Column(node) => &node.visual_style,
            Self::Row(node) => &node.visual_style,
        }
    }

    /// Marks this node (and, for containers, its native realization) as
    /// disabled. A disabled control stops accepting native input focus and
    /// input events, is skipped by Tab/Shift+Tab traversal, and is styled
    /// using the theme's `ControlState::Disabled` variant.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        if !disabled {
            self.since_given_mut().add(SinceGiven::ENABLED);
        }
        match self {
            Self::Label(mut node) => {
                node.disabled = disabled;
                Self::Label(node)
            }
            Self::Button(mut node) => {
                node.disabled = disabled;
                Self::Button(node)
            }
            Self::TextInput(mut node) => {
                node.disabled = disabled;
                Self::TextInput(node)
            }
            Self::TabBar(mut node) => {
                node.disabled = disabled;
                Self::TabBar(node)
            }
            Self::Control(mut node) => {
                node.disabled = disabled;
                Self::Control(node)
            }
            Self::Canvas(mut node) => {
                node.disabled = disabled;
                Self::Canvas(node)
            }
            Self::Surface(mut node) => {
                node.disabled = disabled;
                Self::Surface(node)
            }
            Self::Column(mut node) => {
                node.disabled = disabled;
                Self::Column(node)
            }
            Self::Row(mut node) => {
                node.disabled = disabled;
                Self::Row(node)
            }
        }
    }

    /// Declares which advanced input (pointer, wheel, gestures, drops,
    /// gamepad) this node wants delivered to it; see [`InputInterest`] for
    /// why that is opt-in.
    #[must_use]
    pub fn with_input(mut self, input: InputInterest) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        match &mut self {
            Self::Label(node) => node.input = input,
            Self::Button(node) => node.input = input,
            Self::TextInput(node) => node.input = input,
            Self::TabBar(node) => node.input = input,
            Self::Control(node) => node.input = input,
            Self::Canvas(node) => node.input = input,
            Self::Surface(node) => node.input = input,
            Self::Column(node) => node.input = input,
            Self::Row(node) => node.input = input,
        }
        self
    }

    /// Returns which advanced input this node wants.
    #[must_use]
    pub fn input(&self) -> InputInterest {
        match self {
            Self::Label(node) => node.input,
            Self::Button(node) => node.input,
            Self::TextInput(node) => node.input,
            Self::TabBar(node) => node.input,
            Self::Control(node) => node.input,
            Self::Canvas(node) => node.input,
            Self::Surface(node) => node.input,
            Self::Column(node) => node.input,
            Self::Row(node) => node.input,
        }
    }

    /// Declares how `property` moves when a render changes it.
    ///
    /// The backend animates from the value on screen to the new one; an
    /// interrupted transition retargets rather than jumping. See
    /// [`crate::animation`] for what animating does *not* do: cause a
    /// rerender.
    ///
    /// # Example
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use rustnative_core::{AnimatedProperty, Node, Transition};
    ///
    /// // Wherever layout puts this panel next, it slides there.
    /// let panel = Node::column("panel", []).with_transition(
    ///     AnimatedProperty::Position,
    ///     Transition::new(Duration::from_millis(150)),
    /// );
    /// assert_eq!(panel.transitions().len(), 1);
    ///
    /// // The same panel in markup:
    /// let slide = (AnimatedProperty::Position, Transition::new(Duration::from_millis(150)));
    /// let markup = rustnative_core::rsx! { <Column key="panel" transition={slide}></Column> };
    /// assert_eq!(markup, panel);
    /// ```
    #[must_use]
    pub fn with_transition(mut self, property: AnimatedProperty, transition: Transition) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        let transitions = self.transitions_mut();
        transitions.retain(|declared| declared.property != property);
        transitions.push(NodeTransition { property, transition });
        self
    }

    /// Returns this node's declared transitions.
    #[must_use]
    pub fn transitions(&self) -> &[NodeTransition] {
        match self {
            Self::Label(node) => &node.transitions,
            Self::Button(node) => &node.transitions,
            Self::TextInput(node) => &node.transitions,
            Self::TabBar(node) => &node.transitions,
            Self::Control(node) => &node.transitions,
            Self::Canvas(node) => &node.transitions,
            Self::Surface(node) => &node.transitions,
            Self::Column(node) => &node.transitions,
            Self::Row(node) => &node.transitions,
        }
    }

    fn transitions_mut(&mut self) -> &mut Vec<NodeTransition> {
        match self {
            Self::Label(node) => &mut node.transitions,
            Self::Button(node) => &mut node.transitions,
            Self::TextInput(node) => &mut node.transitions,
            Self::TabBar(node) => &mut node.transitions,
            Self::Control(node) => &mut node.transitions,
            Self::Canvas(node) => &mut node.transitions,
            Self::Surface(node) => &mut node.transitions,
            Self::Column(node) => &mut node.transitions,
            Self::Row(node) => &mut node.transitions,
        }
    }

    /// Sets this node's opacity, from `0.0` (invisible) to `1.0`.
    ///
    /// Realized natively rather than by painting: a backend makes the
    /// node's own object translucent, so its content — including native
    /// controls it contains — fades as one.
    #[must_use]
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        let opacity = Scalar::new(opacity.clamp(0.0, 1.0));
        match self {
            Self::Label(mut node) => {
                node.opacity = opacity;
                Self::Label(node)
            }
            Self::Button(mut node) => {
                node.opacity = opacity;
                Self::Button(node)
            }
            Self::TextInput(mut node) => {
                node.opacity = opacity;
                Self::TextInput(node)
            }
            Self::TabBar(mut node) => {
                node.opacity = opacity;
                Self::TabBar(node)
            }
            Self::Control(mut node) => {
                node.opacity = opacity;
                Self::Control(node)
            }
            Self::Canvas(mut node) => {
                node.opacity = opacity;
                Self::Canvas(node)
            }
            Self::Surface(mut node) => {
                node.opacity = opacity;
                Self::Surface(node)
            }
            Self::Column(mut node) => {
                node.opacity = opacity;
                Self::Column(node)
            }
            Self::Row(mut node) => {
                node.opacity = opacity;
                Self::Row(node)
            }
        }
    }

    /// Returns this node's opacity.
    #[must_use]
    pub fn opacity(&self) -> f32 {
        match self {
            Self::Label(node) => node.opacity.get(),
            Self::Button(node) => node.opacity.get(),
            Self::TextInput(node) => node.opacity.get(),
            Self::TabBar(node) => node.opacity.get(),
            Self::Control(node) => node.opacity.get(),
            Self::Canvas(node) => node.opacity.get(),
            Self::Surface(node) => node.opacity.get(),
            Self::Column(node) => node.opacity.get(),
            Self::Row(node) => node.opacity.get(),
        }
    }

    /// Whether this is a native control a person types in, which owns its
    /// input ([`crate::Composition`]).
    pub(crate) const fn is_text_control(&self) -> bool {
        match self {
            Self::TextInput(_) => true,
            Self::Control(node) => node.control.is_typed_in(),
            _ => false,
        }
    }

    /// Returns whether this node is disabled.
    #[must_use]
    pub fn is_disabled(&self) -> bool {
        match self {
            Self::Label(node) => node.disabled,
            Self::Button(node) => node.disabled,
            Self::TextInput(node) => node.disabled,
            Self::TabBar(node) => node.disabled,
            Self::Control(node) => node.disabled,
            Self::Canvas(node) => node.disabled,
            Self::Surface(node) => node.disabled,
            Self::Column(node) => node.disabled,
            Self::Row(node) => node.disabled,
        }
    }

    /// Returns this node's accessibility metadata.
    #[must_use]
    pub fn accessibility(&self) -> &AccessibilityInfo {
        match self {
            Self::Label(node) => node.accessibility(),
            Self::Button(node) => node.accessibility(),
            Self::TextInput(node) => node.accessibility(),
            Self::TabBar(node) => node.accessibility(),
            Self::Control(node) => node.accessibility(),
            Self::Canvas(node) => node.accessibility(),
            Self::Surface(node) => node.accessibility(),
            Self::Column(node) => node.accessibility(),
            Self::Row(node) => node.accessibility(),
        }
    }

    /// Mutable access for the component runtime's scoping pass, which
    /// rewrites relationship keys exactly as it rewrites node keys.
    pub(crate) fn accessibility_mut(&mut self) -> &mut AccessibilityInfo {
        match self {
            Self::Label(node) => &mut node.accessibility,
            Self::Button(node) => &mut node.accessibility,
            Self::TextInput(node) => &mut node.accessibility,
            Self::TabBar(node) => &mut node.accessibility,
            Self::Control(node) => &mut node.accessibility,
            Self::Canvas(node) => &mut node.accessibility,
            Self::Surface(node) => &mut node.accessibility,
            Self::Column(node) => &mut node.accessibility,
            Self::Row(node) => &mut node.accessibility,
        }
    }

    /// Returns this node's identity.
    #[must_use]
    pub fn id(&self) -> NodeId {
        match self {
            Self::Label(label) => label.id(),
            Self::Button(button) => button.id(),
            Self::TextInput(input) => input.id(),
            Self::TabBar(input) => input.id(),
            Self::Control(input) => input.id(),
            Self::Canvas(input) => input.id(),
            Self::Surface(input) => input.id(),
            Self::Column(column) => column.id(),
            Self::Row(row) => row.id(),
        }
    }

    /// Returns this node's kind.
    #[must_use]
    pub fn kind(&self) -> NodeKind {
        match self {
            Self::Label(_) => NodeKind::Label,
            Self::Button(_) => NodeKind::Button,
            Self::TextInput(_) => NodeKind::TextInput,
            Self::TabBar(_) => NodeKind::TabBar,
            Self::Control(_) => NodeKind::Control,
            Self::Canvas(_) => NodeKind::Canvas,
            Self::Surface(_) => NodeKind::Surface,
            Self::Column(_) => NodeKind::Column,
            Self::Row(_) => NodeKind::Row,
        }
    }

    /// Returns this node's layout style.
    #[must_use]
    pub fn layout(&self) -> LayoutStyle {
        match self {
            Self::Label(label) => label.layout(),
            Self::Button(button) => button.layout(),
            Self::TextInput(input) => input.layout(),
            Self::TabBar(input) => input.layout(),
            Self::Control(input) => input.layout(),
            Self::Canvas(input) => input.layout(),
            Self::Surface(input) => input.layout(),
            Self::Column(column) => column.layout(),
            Self::Row(row) => row.layout(),
        }
    }

    /// Returns this node's column style, if it is a [`Column`].
    #[must_use]
    pub fn column_style(&self) -> Option<ColumnStyle> {
        match self {
            Self::Column(column) => Some(column.style()),
            _ => None,
        }
    }

    /// Returns this node's row style, if it is a [`Row`].
    #[must_use]
    pub fn row_style(&self) -> Option<RowStyle> {
        match self {
            Self::Row(row) => Some(row.style()),
            _ => None,
        }
    }

    /// Creates a scrollable container that realizes only the items
    /// currently in view.
    ///
    /// The container itself is an ordinary [`Column`] (or [`Row`], for
    /// [`Axis::Horizontal`]) with [`Overflow::Scroll`] and no padding or
    /// gap — see [`crate::virtualization`] for why a virtual list is a
    /// container with an item count rather than a list runtime of its own.
    ///
    /// `children` are the items realized right now, each tagged with
    /// [`Self::with_item_index`]. A backend recomputes which items those
    /// should be as the list scrolls and reports the change as
    /// [`Event::VisibleRangeChanged`](crate::Event::VisibleRangeChanged).
    ///
    /// # Example
    ///
    /// ```
    /// use rustnative_core::{ItemExtent, Node, Overflow, VirtualListStyle, VirtualRange};
    ///
    /// let range = VirtualRange { first: 40, last_exclusive: 52 };
    /// let rows = range.indices().map(|index| {
    ///     Node::label(&format!("row-{index}"), format!("Row {index}")).with_item_index(index)
    /// });
    ///
    /// let list = Node::virtual_list(
    ///     "rows",
    ///     VirtualListStyle::new(100_000, ItemExtent::Fixed(24)),
    ///     rows,
    /// );
    ///
    /// // 100,000 items, twelve nodes.
    /// assert_eq!(list.virtualization().expect("a virtual list").item_count, 100_000);
    /// assert_eq!(list.column_style().expect("a vertical list is a column").overflow,
    ///            Overflow::Scroll);
    ///
    /// // The same list in markup:
    /// let markup = rustnative_core::rsx! {
    ///     <VirtualList
    ///         key="rows"
    ///         list={VirtualListStyle::new(100_000, ItemExtent::Fixed(24))}
    ///         height={rustnative_core::SizeMode::Fill}
    ///     >
    ///         for index in range.indices() {
    ///             <Label key={format!("row-{index}")} text={format!("Row {index}")} item_index={index} />
    ///         }
    ///     </VirtualList>
    /// };
    /// assert_eq!(markup, list);
    /// ```
    pub fn virtual_list(
        key: impl AsRef<str>,
        style: VirtualListStyle,
        children: impl IntoIterator<Item = Self>,
    ) -> Self {
        Self::virtual_list_with_layout(
            key,
            style,
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill),
            children,
        )
    }

    /// Creates a virtual list with an explicit layout, for a list that
    /// should be a fixed size rather than fill its parent.
    ///
    /// A virtual list is sized by its parent, never by its items (that is
    /// what lets it hold more items than fit on screen), so an `Auto`
    /// size along its axis gives it no length at all: give it `Fill` or
    /// `Fixed`.
    pub fn virtual_list_with_layout(
        key: impl AsRef<str>,
        style: VirtualListStyle,
        layout: LayoutStyle,
        children: impl IntoIterator<Item = Self>,
    ) -> Self {
        let id = NodeId::from_key(key.as_ref());
        let children = children.into_iter().collect::<Vec<_>>();
        let mut node = match style.axis {
            Axis::Vertical => Self::Column(Column::new(
                id,
                children,
                ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(Overflow::Scroll),
                layout,
            )),
            Axis::Horizontal => Self::Row(Row::new(
                id,
                children,
                RowStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(Overflow::Scroll),
                layout,
            )),
        };
        match &mut node {
            Self::Column(column) => column.virtualization = Some(style),
            Self::Row(row) => row.virtualization = Some(style),
            _ => unreachable!("a virtual list is built as a column or a row above"),
        }
        node
    }

    /// Makes a [`TextInput`] a secret's field (a password, a PIN, a recovery
    /// code) or an ordinary one again; or a node that draws the text typed in
    /// it itself (a canvas, a surface, a column or a row that takes
    /// [`crate::Event::TextInput`]). A label, a button, a tab bar and a control
    /// are unchanged.
    ///
    /// Of a node that draws its own text the framework knows no text to mask:
    /// what it draws, and the labels in it, are shown and told as they are, so
    /// it draws the marks itself. All else here is the same for it: what is
    /// typed is withheld, a textual accessibility value is dropped, and the web
    /// keeps nothing of an island that has drawn it.
    ///
    /// What the person types arrives as [`crate::Event::TextChanged`] as
    /// ever. An inspector and a recording withhold it whatever their policy,
    /// and `Debug` of a node, a snapshot's or a wire's prints `<masked>`
    /// (L6-F28); `Debug` of the event itself prints what was typed.
    ///
    /// A host that masks shows a mark for each character, and tells
    /// assistive technology that the field is a password and never its text.
    ///
    /// Every host masks: Windows, GTK, Android, the web, the terminal,
    /// headless.
    ///
    /// ```
    /// use rustnative_core::Node;
    ///
    /// let field = Node::text_input("password", "hunter2").masked(true);
    /// assert!(field.is_masked());
    /// assert!(!format!("{field:?}").contains("hunter2"));
    ///
    /// // The same node in markup:
    /// let markup = rustnative_core::rsx! { <TextInput key="password" value="hunter2" masked /> };
    /// assert_eq!(markup, field);
    /// ```
    #[must_use]
    pub fn masked(mut self, masked: bool) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        match &mut self {
            Self::TextInput(node) => node.field.masked = masked,
            Self::Canvas(node) => node.masked = masked,
            Self::Surface(node) => node.masked = masked,
            Self::Column(node) => node.masked = masked,
            Self::Row(node) => node.masked = masked,
            Self::Label(_) | Self::Button(_) | Self::TabBar(_) | Self::Control(_) => return self,
        }
        let accessibility = self.accessibility().clone();
        self.with_accessibility(accessibility)
    }

    /// Whether a secret is typed in this node (see [`Self::masked`]).
    #[must_use]
    pub const fn is_masked(&self) -> bool {
        match self {
            Self::TextInput(node) => node.field.masked,
            Self::Canvas(node) => node.masked,
            Self::Surface(node) => node.masked,
            Self::Column(node) => node.masked,
            Self::Row(node) => node.masked,
            Self::Label(_) | Self::Button(_) | Self::TabBar(_) | Self::Control(_) => false,
        }
    }

    /// Hides this node (and everything inside it) or shows it again.
    ///
    /// A hidden node stays in the tree — its native objects, its component
    /// state, and its tasks all live on — but takes no space in layout, is
    /// skipped by keyboard focus, and is absent from the accessibility
    /// tree. It is how a [`crate::NavigationStack`] keeps the screens below
    /// the top one alive, and how tabs keep every tab's content mounted.
    #[must_use]
    pub fn hidden(mut self, hidden: bool) -> Self {
        self.since_given_mut().add(SinceGiven::HIDDEN);
        if !hidden {
            self.since_given_mut().add(SinceGiven::SHOWN);
        }
        *self.hidden_mut() = hidden;
        self
    }

    /// Returns whether this node is hidden (see [`Self::hidden`]).
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        match self {
            Self::Label(node) => node.hidden,
            Self::Button(node) => node.hidden,
            Self::TextInput(node) => node.hidden,
            Self::TabBar(node) => node.hidden,
            Self::Control(node) => node.hidden,
            Self::Canvas(node) => node.hidden,
            Self::Surface(node) => node.hidden,
            Self::Column(node) => node.hidden,
            Self::Row(node) => node.hidden,
        }
    }

    pub(crate) fn hidden_mut(&mut self) -> &mut bool {
        match self {
            Self::Label(node) => &mut node.hidden,
            Self::Button(node) => &mut node.hidden,
            Self::TextInput(node) => &mut node.hidden,
            Self::TabBar(node) => &mut node.hidden,
            Self::Control(node) => &mut node.hidden,
            Self::Canvas(node) => &mut node.hidden,
            Self::Surface(node) => &mut node.hidden,
            Self::Column(node) => &mut node.hidden,
            Self::Row(node) => &mut node.hidden,
        }
    }

    /// Declares this node's shared identity for matched-geometry
    /// transitions (`C25`): when a render removes a node with this
    /// identity and adds another with it, the new node moves and resizes
    /// from where the old one was — a thumbnail growing into a detail view.
    ///
    /// The motion is the node's [`AnimatedProperty::Position`] transition if
    /// it declares one, otherwise a short ease; with reduced motion it is
    /// instant. See [`crate::animation::matched_geometry`].
    ///
    /// ```
    /// use rustnative_core::Node;
    ///
    /// let thumbnail = Node::label("thumb-7", "Photo 7").with_shared_id("photo-7");
    /// assert_eq!(thumbnail.shared_id(), Some(rustnative_core::NodeId::from_key("photo-7")));
    ///
    /// // The same node in markup:
    /// let markup = rustnative_core::rsx! { <Label key="thumb-7" text="Photo 7" shared_id="photo-7" /> };
    /// assert_eq!(markup, thumbnail);
    /// ```
    #[must_use]
    pub fn with_shared_id(self, shared: impl AsRef<str>) -> Self {
        self.with_shared_node(NodeId::from_key(shared.as_ref()))
    }

    /// [`Node::with_shared_id`] with an identity already made (a tree read
    /// off a wire, `crate::wire`).
    #[must_use]
    pub(crate) fn with_shared_node(mut self, shared: NodeId) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        match &mut self {
            Self::Label(node) => node.shared_id = Some(shared),
            Self::Button(node) => node.shared_id = Some(shared),
            Self::TextInput(node) => node.shared_id = Some(shared),
            Self::TabBar(node) => node.shared_id = Some(shared),
            Self::Control(node) => node.shared_id = Some(shared),
            Self::Canvas(node) => node.shared_id = Some(shared),
            Self::Surface(node) => node.shared_id = Some(shared),
            Self::Column(node) => node.shared_id = Some(shared),
            Self::Row(node) => node.shared_id = Some(shared),
        }
        self
    }

    /// This node's shared identity, if it declares one (see
    /// [`Node::with_shared_id`]).
    #[must_use]
    pub fn shared_id(&self) -> Option<NodeId> {
        match self {
            Self::Label(node) => node.shared_id,
            Self::Button(node) => node.shared_id,
            Self::TextInput(node) => node.shared_id,
            Self::TabBar(node) => node.shared_id,
            Self::Control(node) => node.shared_id,
            Self::Canvas(node) => node.shared_id,
            Self::Surface(node) => node.shared_id,
            Self::Column(node) => node.shared_id,
            Self::Row(node) => node.shared_id,
        }
    }

    /// Gives `each` every id this node carries beside its own that was made
    /// from a key: its shared identity, its virtual elements, and the nodes
    /// of other components that its relationships name. Not those of the
    /// nodes in it.
    pub(crate) fn carried_ids(&self, each: &mut impl FnMut(NodeId)) {
        self.shared_id().into_iter().for_each(&mut *each);
        self.accessibility().carried_ids(each);
    }

    /// Sets the pointer cursor shown over this node (see [`Cursor`]).
    #[must_use]
    pub fn with_cursor(mut self, cursor: Cursor) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        match &mut self {
            Self::Label(node) => node.cursor = Some(cursor),
            Self::Button(node) => node.cursor = Some(cursor),
            Self::TextInput(node) => node.cursor = Some(cursor),
            Self::TabBar(node) => node.cursor = Some(cursor),
            Self::Control(node) => node.cursor = Some(cursor),
            Self::Canvas(node) => node.cursor = Some(cursor),
            Self::Surface(node) => node.cursor = Some(cursor),
            Self::Column(node) => node.cursor = Some(cursor),
            Self::Row(node) => node.cursor = Some(cursor),
        }
        self
    }

    /// The pointer cursor declared for this node, if any.
    #[must_use]
    pub fn cursor(&self) -> Option<Cursor> {
        match self {
            Self::Label(node) => node.cursor,
            Self::Button(node) => node.cursor,
            Self::TextInput(node) => node.cursor,
            Self::TabBar(node) => node.cursor,
            Self::Control(node) => node.cursor,
            Self::Canvas(node) => node.cursor,
            Self::Surface(node) => node.cursor,
            Self::Column(node) => node.cursor,
            Self::Row(node) => node.cursor,
        }
    }

    /// Binds this node to command `id` (see [`crate::command`]): activating
    /// it invokes the command, and it is disabled whenever the command is.
    #[must_use]
    pub fn with_command(mut self, id: CommandId) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        self.since_given_mut().add(SinceGiven::BOUND);
        *self.command_mut() = Some(id);
        self
    }

    /// The command this node is bound to.
    #[must_use]
    pub fn command(&self) -> Option<CommandId> {
        match self {
            Self::Label(node) => node.command,
            Self::Button(node) => node.command,
            Self::TextInput(node) => node.command,
            Self::TabBar(node) => node.command,
            Self::Control(node) => node.command,
            Self::Canvas(node) => node.command,
            Self::Surface(node) => node.command,
            Self::Column(node) => node.command,
            Self::Row(node) => node.command,
        }
    }

    fn command_mut(&mut self) -> &mut Option<CommandId> {
        match self {
            Self::Label(node) => &mut node.command,
            Self::Button(node) => &mut node.command,
            Self::TextInput(node) => &mut node.command,
            Self::TabBar(node) => &mut node.command,
            Self::Control(node) => &mut node.command,
            Self::Canvas(node) => &mut node.command,
            Self::Surface(node) => &mut node.command,
            Self::Column(node) => &mut node.command,
            Self::Row(node) => &mut node.command,
        }
    }

    /// Disables this node because the command it is bound to is disabled,
    /// as an explicit `.disabled(true)` would.
    pub(crate) fn disable_for_command(&mut self) {
        if !self.is_disabled() {
            *self = std::mem::replace(self, Self::label("", "")).disabled(true);
        }
    }

    /// Returns this node's virtual-list declaration, if it is one.
    #[must_use]
    pub fn virtualization(&self) -> Option<VirtualListStyle> {
        match self {
            Self::Column(column) => column.virtualization,
            Self::Row(row) => row.virtualization,
            _ => None,
        }
    }

    /// Tags this node as the realization of item `index` of the virtual
    /// list containing it.
    ///
    /// This is what lets a list place an item at the offset its index
    /// implies rather than at the position it happens to occupy among its
    /// realized siblings, and what lets scroll anchoring find an item again
    /// after the data under it changed.
    #[must_use]
    pub fn with_item_index(mut self, index: usize) -> Self {
        self.since_given_mut().add(SinceGiven::ITEM_INDEX);
        match &mut self {
            Self::Label(node) => node.item_index = Some(index),
            Self::Button(node) => node.item_index = Some(index),
            Self::TextInput(node) => node.item_index = Some(index),
            Self::TabBar(node) => node.item_index = Some(index),
            Self::Control(node) => node.item_index = Some(index),
            Self::Canvas(node) => node.item_index = Some(index),
            Self::Surface(node) => node.item_index = Some(index),
            Self::Column(node) => node.item_index = Some(index),
            Self::Row(node) => node.item_index = Some(index),
        }
        self
    }

    /// Returns which item of its virtual list this node realizes.
    #[must_use]
    pub fn item_index(&self) -> Option<usize> {
        match self {
            Self::Label(node) => node.item_index,
            Self::Button(node) => node.item_index,
            Self::TextInput(node) => node.item_index,
            Self::TabBar(node) => node.item_index,
            Self::Control(node) => node.item_index,
            Self::Canvas(node) => node.item_index,
            Self::Surface(node) => node.item_index,
            Self::Column(node) => node.item_index,
            Self::Row(node) => node.item_index,
        }
    }

    /// Walks this node and every descendant depth-first, calling `visitor`
    /// with each node, its parent's id (`None` for the root), and its index
    /// among its siblings.
    ///
    /// The walk keeps its own stack, so it visits a tree of any depth
    /// without recursing (L3-F8).
    pub fn visit(&self, visitor: &mut impl FnMut(&Node, Option<NodeId>, usize)) {
        let mut pending: Vec<(&Node, Option<NodeId>, usize)> = vec![(self, None, 0)];
        while let Some((node, parent, index)) = pending.pop() {
            visitor(node, parent, index);
            let id = node.id();
            pending.extend(
                node.child_nodes().iter().enumerate().rev().map(|(i, child)| (child, Some(id), i)),
            );
        }
    }

    /// The most levels a tree may nest, counting the root as one. A deeper
    /// tree is refused — [`crate::TreeSnapshot::from_node`] returns
    /// [`TreeError::TooDeep`], and a component's output is cut at this
    /// depth with [`crate::RenderError::TooDeep`] — because most passes over
    /// a tree (rendering, layout, diffing, realizing it on a backend)
    /// recurse once per level, and a stack overflow aborts the process
    /// rather than panicking. (Walking, measuring, copying, and dropping a
    /// tree do not recurse, so a tree of any depth can be refused safely.)
    /// In a debug build, rendering a tree this deep takes about half of a
    /// 1 MiB stack — the default main-thread stack on Windows — and laying
    /// it out about a third, leaving room for a backend's own frames
    /// (`docs/performance/core-costs.md`, `tests/depth.rs`). Real screens
    /// are tens of levels deep.
    ///
    /// No more components than this nest in one another either, whatever
    /// they render: a render recurses through each of them, and takes more
    /// of the stack for one than for a level of nodes. So it stops earlier,
    /// with the same error, once they have taken three quarters of 1 MiB.
    pub const MAX_DEPTH: usize = crate::semantics::MAX_LEVELS;

    /// How many levels deep this tree is: 1 for a node with no children.
    /// Counted without recursion, so any depth can be asked.
    #[must_use]
    pub fn depth(&self) -> usize {
        let mut deepest = 0;
        let mut pending = vec![(self, 1_usize)];
        while let Some((node, depth)) = pending.pop() {
            deepest = deepest.max(depth);
            pending.extend(node.child_nodes().iter().map(|child| (child, depth + 1)));
        }
        deepest
    }

    /// Removes the children of every container at depth `limit`, so the
    /// tree is at most `limit` deep; returns whether anything was removed.
    pub(crate) fn truncate_depth(&mut self, limit: usize) -> bool {
        // Measured first, so a tree that fits is not copied out of the
        // subtrees it shares.
        if self.depth() <= limit {
            return false;
        }
        let mut cut = false;
        let mut pending = vec![(self, 1_usize)];
        while let Some((node, depth)) = pending.pop() {
            let Some(children) = node.child_list_mut() else { continue };
            if depth >= limit {
                cut |= !children.is_empty();
                children.clear();
            } else {
                pending.extend(children.each_mut().map(|child| (child, depth + 1)));
            }
        }
        cut
    }

    /// A container's children, to change (see [`Children`]).
    fn child_list_mut(&mut self) -> Option<&mut Children> {
        match self {
            Self::Column(column) => Some(&mut column.children),
            Self::Row(row) => Some(&mut row.children),
            _ => None,
        }
    }

    /// A container's shared child list, which a snapshot compares with
    /// the one it saw, chunk by chunk, to skip what did not change.
    pub(crate) fn child_list(&self) -> Option<&Children> {
        match self {
            Self::Column(column) => Some(&column.children),
            Self::Row(row) => Some(&row.children),
            _ => None,
        }
    }

    /// Returns whether `target` identifies this node or any descendant.
    #[must_use]
    pub fn contains_id(&self, target: NodeId) -> bool {
        let mut found = false;
        self.visit(&mut |node, _, _| {
            if node.id() == target {
                found = true;
            }
        });
        found
    }

    /// Fails on the first node, in preorder, whose id an earlier node
    /// already has — the same one every time, whatever else repeats. A
    /// debug build also names both nodes in the framework's log, by key and
    /// position, since the id alone does not say which two collided.
    pub(crate) fn validate_unique_ids(&self) -> Result<(), TreeError> {
        let mut seen = HashMap::new();
        let mut duplicate = None;
        self.visit(&mut |node, parent, index| {
            if duplicate.is_none()
                && let Some(first) = seen.insert(node.id(), (parent, index))
            {
                duplicate = Some((node.id(), first, (parent, index)));
            }
        });
        let Some((id, first, second)) = duplicate else {
            return Ok(());
        };
        if cfg!(debug_assertions) {
            crate::log::error(&format!("rustnative: {}", duplicate_diagnostic(id, first, second)));
        }
        Err(TreeError::DuplicateNodeId(id))
    }

    /// Used only by the component runtime while scoping a freshly-rendered
    /// view's local keys into framework-wide identities (see
    /// `crate::component::tree::scope_component_node_ids`). Application code
    /// never needs to — and cannot, since node identity is otherwise
    /// immutable once constructed — assign a node's id directly.
    pub(crate) fn set_id(&mut self, id: NodeId) {
        match self {
            Self::Label(node) => node.id = id,
            Self::Button(node) => node.id = id,
            Self::TextInput(node) => node.id = id,
            Self::TabBar(node) => node.id = id,
            Self::Control(node) => node.id = id,
            Self::Canvas(node) => node.id = id,
            Self::Surface(node) => node.id = id,
            Self::Column(node) => node.id = id,
            Self::Row(node) => node.id = id,
        }
    }
}

/// Names the two nodes that share `id`, each by its position: which child
/// of which parent (by key) it is.
fn duplicate_diagnostic(
    id: NodeId,
    first: (Option<NodeId>, usize),
    second: (Option<NodeId>, usize),
) -> String {
    let key = |id: NodeId| id.local_key().unwrap_or_else(|| format!("{}", id.get()));
    let at = |(parent, index): (Option<NodeId>, usize)| match parent {
        Some(parent) => format!("child {index} of \"{}\"", key(parent)),
        None => "the root".to_owned(),
    };
    format!(
        "two nodes share the key \"{}\": {} and {}; the tree is not realized",
        key(id),
        at(first),
        at(second)
    )
}

/// The style spellings (`PLAN.md` 2.14, Milestone 58): utility classes
/// and declaration blocks, and the typed state styles they lower beside.
impl Node {
    /// Styles this node with utility classes — Tailwind CSS v4's vocabulary,
    /// checked at compile time by [`crate::classes!`] (whose own example
    /// resolves a class string and its typed spelling side by side; this
    /// one is single-spelling: resolution happens in a render):
    ///
    /// ```
    /// use rustnative_core::{Node, classes};
    ///
    /// let save = Node::button("save", "Save").with_class(classes!("px-4 bg-blue-500 hover:bg-blue-600"));
    /// assert_eq!(save.declarations().len(), 1);
    ///
    /// // The same node in markup:
    /// let markup = rustnative_core::rsx! {
    ///     <Button key="save" text="Save" class="px-4 bg-blue-500 hover:bg-blue-600" />
    /// };
    /// assert_eq!(markup, save);
    /// ```
    ///
    /// The argument is a [`DeclarationSet`] rather than a string: a plain
    /// `&str` could not be checked until run time, and an unknown class must
    /// be a compile error (2.14's first rule), so the builder spelling is
    /// `.with_class(classes!("…"))`. The declarations are folded into the
    /// node's typed properties after each render, against the theme's
    /// tokens and the environment, and again whenever either changes. Later
    /// calls add to earlier ones; a later declaration of a property wins.
    /// They are read in the environment of the component whose node this is,
    /// also those a parent adds to a child's output.
    #[must_use]
    pub fn with_class(mut self, classes: DeclarationSet) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        node_field!(mut &mut self, declarations).push(classes);
        self
    }

    /// Styles this node with a declaration block ([`crate::styles!`]) —
    /// the same model as [`Self::with_class`], spelled as declarations.
    #[must_use]
    pub fn with_declarations(self, declarations: DeclarationSet) -> Self {
        self.with_class(declarations)
    }

    /// The class and declaration sets on this node, in the order they were
    /// added.
    #[must_use]
    pub fn declarations(&self) -> &[DeclarationSet] {
        node_field!(self, declarations)
    }

    /// Sets the style layered over this node's own while it is in `state` —
    /// the typed spelling of a state variant (`hover:bg-blue-600`).
    /// [`ControlState::Normal`] is the node's own style, so it merges into
    /// [`Self::with_style`]'s.
    #[must_use]
    pub fn with_state_style(mut self, state: ControlState, style: VisualStyle) -> Self {
        self.since_given_mut().add(SinceGiven::OTHER);
        if let Some(slot) = node_field!(mut &mut self, state_styles).get_or_insert(state) {
            *slot = style;
            return self;
        }
        let merged = self.visual_style().merge(&style);
        self.with_style(merged)
    }

    /// This node's own state styles.
    #[must_use]
    pub fn state_styles(&self) -> &StateStyles {
        node_field!(self, state_styles)
    }

    pub(crate) fn state_styles_mut(&mut self) -> &mut StateStyles {
        node_field!(mut self, state_styles)
    }

    pub(crate) fn visual_style_mut(&mut self) -> &mut VisualStyle {
        node_field!(mut self, visual_style)
    }

    pub(crate) fn layout_mut(&mut self) -> &mut LayoutStyle {
        node_field!(mut self, layout)
    }

    pub(crate) fn opacity_mut(&mut self) -> &mut Scalar {
        node_field!(mut self, opacity)
    }

    /// Runs `apply` on a container's padding, gap, cross-axis alignment,
    /// and overflow; does nothing for a leaf.
    pub(crate) fn with_container_fields(
        &mut self,
        apply: impl FnOnce(&mut EdgeInsets, &mut u32, &mut Alignment, &mut Overflow),
    ) {
        match self {
            Self::Column(node) => {
                let style = &mut node.style;
                apply(
                    &mut style.padding,
                    &mut style.gap,
                    &mut style.align_items,
                    &mut style.overflow,
                );
            }
            Self::Row(node) => {
                let style = &mut node.style;
                apply(
                    &mut style.padding,
                    &mut style.gap,
                    &mut style.align_items,
                    &mut style.overflow,
                );
            }
            _ => {}
        }
    }

    /// Whether this node and `other` are alike in all their own fields but
    /// whether they are hidden and their place in a list; their children
    /// are not looked at.
    pub(crate) fn same_root(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Label(one), Self::Label(other)) => one.same_root(other),
            (Self::Button(one), Self::Button(other)) => one.same_root(other),
            (Self::TextInput(one), Self::TextInput(other)) => one.same_root(other),
            (Self::TabBar(one), Self::TabBar(other)) => one.same_root(other),
            (Self::Control(one), Self::Control(other)) => one.same_root(other),
            (Self::Canvas(one), Self::Canvas(other)) => one.same_root(other),
            (Self::Surface(one), Self::Surface(other)) => one.same_root(other),
            (Self::Column(one), Self::Column(other)) => one.same_root(other),
            (Self::Row(one), Self::Row(other)) => one.same_root(other),
            _ => false,
        }
    }

    fn since_given_mut(&mut self) -> &mut SinceGiven {
        node_field!(mut self, since_given)
    }

    /// Whether anything but [`Node::hidden`] and [`Node::with_item_index`]
    /// was set on this node, the root of a component's output, since that
    /// component gave it ([`Self::give`]).
    pub(crate) fn is_set_since_given(&self) -> bool {
        node_field!(self, since_given).has(SinceGiven::OTHER)
    }

    /// Makes this node, the root of a component's output, one its parent
    /// has set nothing on yet. It may be content that was handed to the
    /// component (not `own`), on which somebody set something before: who
    /// did and what is not told apart then, only that it was set. What was allowed
    /// stays, unless it was the component that `made` the node itself.
    pub(crate) fn give(&mut self, own: bool, made: bool) {
        let since = self.since_given_mut();
        let set = since.0 & !SinceGiven::ALLOWED.0 != 0;
        let allowed = SinceGiven(if made { 0 } else { since.0 & SinceGiven::ALLOWED.0 });
        *since = if set && !own { SinceGiven::OTHER } else { SinceGiven::default() };
        since.add(allowed);
    }

    /// Whether this node, as its component `made` it, stops a person from using
    /// it, and nobody has allowed that on `self`, the same node as it is shown:
    /// it is disabled, is hidden, or has a command that is (`is_off`).
    pub(crate) fn is_stopped_by(&self, made: &Self, is_off: impl Fn(&Self) -> bool) -> bool {
        let since = *node_field!(self, since_given);
        (made.is_disabled() && !since.has(SinceGiven::ENABLED))
            || (made.is_hidden() && !since.has(SinceGiven::SHOWN))
            || (!since.has(SinceGiven::BOUND) && is_off(made))
    }

    /// The same of its being read only. Of one `inside` an output nobody has
    /// allowed anything.
    pub(crate) fn is_read_only_by(&self, made: &Self, inside: bool) -> bool {
        let is_allowed = !inside && node_field!(self, since_given).has(SinceGiven::EDITABLE);
        made.accessibility().is_read_only() && !is_allowed
    }

    /// This node in the place of `before`, which was the root of the same
    /// component's output: hidden, and at a place in a list, as was set on
    /// that since it was given.
    #[must_use]
    pub(crate) fn placed_as(mut self, before: &Self) -> Self {
        let was = *node_field!(before, since_given);
        if was.has(SinceGiven::HIDDEN) {
            *node_field!(mut &mut self, hidden) = before.is_hidden();
        }
        if was.has(SinceGiven::ITEM_INDEX) {
            *node_field!(mut &mut self, item_index) = before.item_index();
        }
        self.since_given_mut().add(was);
        self
    }

    /// Whether a component gave the same root both times, whatever is in it:
    /// what its parent did with this one is what it would do with `fresh`.
    pub(crate) fn is_same_root(&self, fresh: &Self) -> bool {
        self.same_root(fresh)
            && self.is_hidden() == fresh.is_hidden()
            && self.item_index() == fresh.item_index()
    }

    /// This node with no children.
    pub(crate) fn root_alone(&self) -> Self {
        match self {
            Self::Column(node) => Self::Column(node.shallow()),
            Self::Row(node) => Self::Row(node.shallow()),
            leaf => leaf.clone(),
        }
    }

    /// Takes the children of `other`, a container if this is one, in place
    /// of its own.
    pub(crate) fn take_children_of(&mut self, mut other: Self) {
        if let (Some(own), Some(theirs)) = (self.child_list_mut(), other.child_list_mut()) {
            *own = std::mem::take(theirs);
        }
    }

    /// A container's children; empty for a leaf.
    pub(crate) fn child_nodes(&self) -> &Children {
        self.child_list().unwrap_or(&children::EMPTY)
    }

    /// A container's children, mutably; none for a leaf.
    pub(crate) fn child_nodes_mut(&mut self) -> std::vec::IntoIter<&mut Node> {
        self.child_list_mut().map(Children::each_mut).unwrap_or_default()
    }

    /// A container's child at `index`, mutably, the others kept as they
    /// are and shared where they were (see [`Children`]); `None` for a
    /// leaf or past the last child.
    pub(crate) fn child_node_mut(&mut self, index: usize) -> Option<&mut Node> {
        self.child_list_mut()?.get_mut(index)
    }
}

/// Anything that can stand in child position: one [`Node`], or any
/// collection of them (`Vec<Node>`, `Option<Node>`, an iterator).
///
/// This is how the markup syntax's `{expr}` child accepts "a node or many"
/// without a second node kind: it only ever extends the parent's
/// `Vec<Node>`. The builder syntax does not need it — a builder call takes
/// `IntoIterator<Item = Node>` directly.
///
/// Sealed: what yields nodes has it already, and markup accepts nothing
/// else.
pub trait IntoChildren: sealed::Sealed {
    /// Appends `self` to `children`.
    fn extend_into(self, children: &mut Vec<Node>);
}

mod sealed {
    /// What [`super::IntoChildren`] is implemented for.
    pub trait Sealed {}
    impl Sealed for super::Node {}
    impl<I: IntoIterator<Item = super::Node>> Sealed for I {}
}

impl IntoChildren for Node {
    fn extend_into(self, children: &mut Vec<Node>) {
        children.push(self);
    }
}

impl<I: IntoIterator<Item = Node>> IntoChildren for I {
    fn extend_into(self, children: &mut Vec<Node>) {
        children.extend(self);
    }
}

/// One declared transition: how a property moves when it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeTransition {
    /// The property it applies to.
    pub property: AnimatedProperty,
    /// How it moves.
    pub transition: Transition,
}

/// Encodes the small amount of state genuinely shared by every leaf/
/// container node payload (`id`, `layout`, `accessibility`, `visual_style`,
/// `disabled`) without introducing a base "class" via a trait object, which
/// would give every node kind a payload-independent way to be constructed
/// with mismatched invariants. Each generated type keeps its own
/// kind-specific payload field(s) (`text`/`value`/`children`) as a plain,
/// explicit struct field instead.
macro_rules! leaf_node {
    (
        $name:ident,
        $payload_field:ident : $payload:ty,
        $payload_param:ident,
        role = $role:ident,
        focusable = $focusable:literal
    ) => {
        /// A leaf UI node (see [`Node`]).
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $name {
            id: NodeId,
            $payload_field: $payload,
            layout: LayoutStyle,
            accessibility: AccessibilityInfo,
            visual_style: VisualStyle,
            disabled: bool,
            input: InputInterest,
            opacity: Scalar,
            transitions: Vec<NodeTransition>,
            item_index: Option<usize>,
            hidden: bool,
            // A text input's own is its field's (`Node::masked`).
            masked: bool,
            command: Option<CommandId>,
            cursor: Option<Cursor>,
            shared_id: Option<NodeId>,
            declarations: Vec<DeclarationSet>,
            state_styles: StateStyles,
            since_given: SinceGiven,
        }

        impl $name {
            fn new(id: NodeId, $payload_param: impl Into<$payload>, layout: LayoutStyle) -> Self {
                Self {
                    id,
                    $payload_field: $payload_param.into(),
                    layout,
                    // A node's accessibility metadata starts out
                    // describing what the node *is*, rather than empty.
                    //
                    // Every leaf kind used to default to
                    // `AccessibilityRole::None` and `focusable: false`,
                    // which made the portable semantic model convey nothing
                    // unless an application filled it in by hand for every
                    // single node — and since a backend can only realize
                    // what the model says, that is the root of the standards
                    // audit's P1.16 finding that accessibility "is not
                    // actually fully realized". A button is an activatable
                    // control and a keyboard stop; a label is static text
                    // and is not; a text field is both editable and a
                    // keyboard stop. Those are properties of the node kind,
                    // known here, so they are the defaults here.
                    //
                    // `with_accessibility` still replaces the whole value,
                    // so an application that wants a decorative button
                    // outside the tab order, or a label with an overridden
                    // announced name, says so explicitly.
                    accessibility: AccessibilityInfo::new(
                        crate::semantics::AccessibilityRole::$role,
                    )
                    .focusable($focusable),
                    visual_style: VisualStyle::default(),
                    disabled: false,
                    input: InputInterest::new(),
                    opacity: Scalar::ONE,
                    transitions: Vec::new(),
                    item_index: None,
                    hidden: false,
                    masked: false,
                    command: None,
                    cursor: None,
                    shared_id: None,
                    declarations: Vec::new(),
                    state_styles: StateStyles::new(),
                    since_given: SinceGiven::default(),
                }
            }

            /// See [`Node::same_root`].
            fn same_root(&self, other: &Self) -> bool {
                // Named one by one, so a new field is not forgotten here.
                let Self {
                    id,
                    $payload_field,
                    layout,
                    accessibility,
                    visual_style,
                    disabled,
                    input,
                    opacity,
                    transitions,
                    item_index: _,
                    hidden: _,
                    masked,
                    command,
                    cursor,
                    shared_id,
                    declarations,
                    state_styles,
                    since_given: _,
                } = self;
                *id == other.id
                    && *disabled == other.disabled
                    && *opacity == other.opacity
                    && *masked == other.masked
                    && *command == other.command
                    && *cursor == other.cursor
                    && *shared_id == other.shared_id
                    && *input == other.input
                    && *layout == other.layout
                    && *visual_style == other.visual_style
                    && *accessibility == other.accessibility
                    && *transitions == other.transitions
                    && *declarations == other.declarations
                    && *state_styles == other.state_styles
                    && *$payload_field == other.$payload_field
            }

            /// Returns this node's identity.
            pub fn id(&self) -> NodeId {
                self.id
            }

            /// Returns this node's layout style.
            pub fn layout(&self) -> LayoutStyle {
                self.layout
            }

            /// Returns this node's accessibility metadata.
            pub fn accessibility(&self) -> &AccessibilityInfo {
                &self.accessibility
            }
        }
    };
}

leaf_node!(Label, text: String, text, role = Label, focusable = false);
leaf_node!(Button, text: String, text, role = Button, focusable = true);
leaf_node!(TextInput, field: Field, field, role = TextInput, focusable = true);
leaf_node!(Canvas, draw_list: DrawList, draw_list, role = Canvas, focusable = false);
leaf_node!(Surface, content: SurfaceContent, content, role = Group, focusable = false);
leaf_node!(TabBar, tabs: Tabs, tabs, role = TabList, focusable = true);
leaf_node!(ControlNode, control: Control, control, role = Group, focusable = false);

impl ControlNode {
    /// Returns the control.
    #[must_use]
    pub fn control(&self) -> &Control {
        &self.control
    }
}

/// The labels of a [`TabBar`] and which one is selected.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Tabs {
    labels: Vec<String>,
    selected: usize,
}

impl Tabs {
    /// Tabs labelled `labels`, with `selected` chosen (clamped to the last).
    #[must_use]
    pub fn new(labels: impl IntoIterator<Item = impl Into<String>>, selected: usize) -> Self {
        let labels = labels.into_iter().map(Into::into).collect::<Vec<_>>();
        let selected = selected.min(labels.len().saturating_sub(1));
        Self { labels, selected }
    }

    /// The tab labels, in order.
    #[must_use]
    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// Which tab is selected.
    #[must_use]
    pub const fn selected(&self) -> usize {
        self.selected
    }
}

impl TabBar {
    /// Returns the tabs.
    #[must_use]
    pub fn tabs(&self) -> &Tabs {
        &self.tabs
    }
}

impl Label {
    /// Returns the label's text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

impl Button {
    /// Returns the button's text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// What fills a [`Surface`] node: pixels the application renders, or a
/// native object the application supplies.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum SurfaceContent {
    /// The framework creates a bare native surface; the application renders
    /// into it ([`Node::native_surface`]).
    #[default]
    Rendered,
    /// A foreign native object — a control the framework did not write —
    /// supplied by the factory the application registered on its backend
    /// under this kind ([`Node::foreign`]).
    Foreign(String),
}

impl Surface {
    /// What fills the surface.
    #[must_use]
    pub fn content(&self) -> &SurfaceContent {
        &self.content
    }
}

impl Canvas {
    /// Returns what the canvas draws.
    #[must_use]
    pub fn draw_list(&self) -> &DrawList {
        &self.draw_list
    }
}

/// `value` as `Debug` prints it: `<masked>` when it is a secret. Every type
/// that holds a text field's value prints it by this, since a node printed
/// by a failed assertion or a log line is not a place for a password
/// (L6-F28).
pub(crate) fn unless_masked<T: std::fmt::Debug>(masked: bool, value: &T) -> impl std::fmt::Debug {
    struct Shown<'a, T>(Option<&'a T>);
    impl<T: std::fmt::Debug> std::fmt::Debug for Shown<'_, T> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self.0 {
                Some(value) => value.fmt(f),
                None => f.write_str("<masked>"),
            }
        }
    }
    Shown((!masked).then_some(value))
}

/// A text field's content, and whether it is a secret, which its `Debug`
/// does not print.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Field {
    /// The text.
    pub value: String,
    /// Whether it is a secret (see [`Node::masked`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub masked: bool,
}

impl From<String> for Field {
    fn from(value: String) -> Self {
        Self { value, masked: false }
    }
}

impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        unless_masked(self.masked, &self.value).fmt(f)
    }
}

impl TextInput {
    /// Returns the text field's current value.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.field.value
    }

    /// The value, and whether it is a secret.
    #[must_use]
    pub const fn field(&self) -> &Field {
        &self.field
    }

    /// Whether the value is a secret (see [`Node::masked`]).
    #[must_use]
    pub const fn is_masked(&self) -> bool {
        self.field.masked
    }
}

/// A macro-free way to keep [`Column`] and [`Row`] — the two container node
/// payloads — from drifting apart while still being distinct types (see the
/// same reasoning on `crate::layout::ColumnStyle`/`RowStyle`).
macro_rules! container_node {
    ($name:ident, $style:ty) => {
        /// A container UI node (see [`Node`]).
        ///
        /// Its children are shared, not owned: cloning a container is
        /// constant-time, and a clone keeps pointing at the same child list
        /// until one of them is changed, when only the part of that list on
        /// the path to the changed child is copied (see [`Children`]). So
        /// the trees a component runtime assembles from cached outputs
        /// share every subtree that did not change (L3-F30).
        #[derive(Debug, PartialEq, Eq)]
        pub struct $name {
            id: NodeId,
            children: Children,
            style: $style,
            layout: LayoutStyle,
            accessibility: AccessibilityInfo,
            visual_style: VisualStyle,
            disabled: bool,
            input: InputInterest,
            opacity: Scalar,
            transitions: Vec<NodeTransition>,
            item_index: Option<usize>,
            virtualization: Option<VirtualListStyle>,
            grid: Option<crate::geometry::GridStyle>,
            hidden: bool,
            // A text input's own is its field's (`Node::masked`).
            masked: bool,
            command: Option<CommandId>,
            cursor: Option<Cursor>,
            shared_id: Option<NodeId>,
            declarations: Vec<DeclarationSet>,
            state_styles: StateStyles,
            since_given: SinceGiven,
        }

        impl $name {
            fn new(id: NodeId, children: Vec<Node>, style: $style, layout: LayoutStyle) -> Self {
                Self {
                    id,
                    children: Children::from(children),
                    style,
                    layout,
                    accessibility: AccessibilityInfo::new(
                        crate::semantics::AccessibilityRole::Group,
                    ),
                    visual_style: VisualStyle::default(),
                    disabled: false,
                    input: InputInterest::new(),
                    opacity: Scalar::ONE,
                    transitions: Vec::new(),
                    item_index: None,
                    virtualization: None,
                    grid: None,
                    hidden: false,
                    masked: false,
                    command: None,
                    cursor: None,
                    shared_id: None,
                    declarations: Vec::new(),
                    state_styles: StateStyles::new(),
                    since_given: SinceGiven::default(),
                }
            }

            /// Returns this node's identity.
            pub fn id(&self) -> NodeId {
                self.id
            }

            /// Returns this container's virtual-list declaration, if it has
            /// one (see [`Node::virtual_list`]).
            pub fn virtualization(&self) -> Option<VirtualListStyle> {
                self.virtualization
            }

            /// Returns this container's grid tracks, if it is a grid (see
            /// [`Node::grid`]).
            pub fn grid(&self) -> Option<&crate::geometry::GridStyle> {
                self.grid.as_ref()
            }

            /// Returns this container's children.
            pub fn children(&self) -> &Children {
                &self.children
            }

            /// Mutable child access for the component runtime's node-id
            /// scoping pass (`crate::component::tree::scope_component_node_ids`),
            /// which must rewrite each authored node's id in place after a
            /// component's `view`/`render` returns it. Not exposed further
            /// than `pub(crate)`: application code never needs to mutate an
            /// already-constructed `Node`.
            pub(crate) fn children_mut(&mut self) -> std::vec::IntoIter<&mut Node> {
                self.children.each_mut()
            }

            /// Returns this container's layout-specific style.
            pub fn style(&self) -> $style {
                self.style
            }

            /// Returns this node's layout style.
            pub fn layout(&self) -> LayoutStyle {
                self.layout
            }

            /// Returns this node's accessibility metadata.
            pub fn accessibility(&self) -> &AccessibilityInfo {
                &self.accessibility
            }
        }

        impl $name {
            /// See [`Node::same_root`].
            fn same_root(&self, other: &Self) -> bool {
                // Named one by one, so a new field is not forgotten here.
                let Self {
                    id,
                    children: _,
                    style,
                    layout,
                    accessibility,
                    visual_style,
                    disabled,
                    input,
                    opacity,
                    transitions,
                    item_index: _,
                    virtualization,
                    grid,
                    hidden: _,
                    masked,
                    command,
                    cursor,
                    shared_id,
                    declarations,
                    state_styles,
                    since_given: _,
                } = self;
                *id == other.id
                    && *disabled == other.disabled
                    && *opacity == other.opacity
                    && *masked == other.masked
                    && *command == other.command
                    && *cursor == other.cursor
                    && *shared_id == other.shared_id
                    && *input == other.input
                    && *style == other.style
                    && *layout == other.layout
                    && *virtualization == other.virtualization
                    && *grid == other.grid
                    && *visual_style == other.visual_style
                    && *accessibility == other.accessibility
                    && *transitions == other.transitions
                    && *declarations == other.declarations
                    && *state_styles == other.state_styles
            }

            /// This node with no children.
            fn shallow(&self) -> Self {
                Self {
                    id: self.id,
                    children: Children::default(),
                    style: self.style.clone(),
                    layout: self.layout.clone(),
                    accessibility: self.accessibility.clone(),
                    visual_style: self.visual_style.clone(),
                    disabled: self.disabled,
                    input: self.input.clone(),
                    opacity: self.opacity,
                    transitions: self.transitions.clone(),
                    item_index: self.item_index,
                    virtualization: self.virtualization.clone(),
                    grid: self.grid.clone(),
                    hidden: self.hidden,
                    masked: self.masked,
                    command: self.command.clone(),
                    cursor: self.cursor.clone(),
                    shared_id: self.shared_id,
                    declarations: self.declarations.clone(),
                    state_styles: self.state_styles.clone(),
                    since_given: self.since_given,
                }
            }
        }

        /// Shares the children rather than copying them, so a clone costs
        /// the same at any depth (and needs no stack per level, L3-F8).
        impl Clone for $name {
            fn clone(&self) -> Self {
                let mut copy = self.shallow();
                copy.children = self.children.clone();
                copy
            }
        }

        /// Dismantles the subtree without recursion, so dropping a tree
        /// deeper than the stack allows cannot overflow it (L3-F8). A child
        /// list another tree still shares is only released, not walked.
        impl Drop for $name {
            fn drop(&mut self) {
                let mut pending = self.children.take_unshared();
                while let Some(mut node) = pending.pop() {
                    let list = match &mut node {
                        Node::Column(column) => &mut column.children,
                        Node::Row(row) => &mut row.children,
                        _ => continue,
                    };
                    pending.append(&mut list.take_unshared());
                }
            }
        }
    };
}

container_node!(Column, ColumnStyle);
container_node!(Row, RowStyle);

/// A structural problem detected while validating a raw [`Node`] tree's
/// identities, independent of the component runtime (see
/// `crate::component::RenderError` for the analogous, component-runtime-
/// aware error this feeds into).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeError {
    /// Two nodes in the same tree share a [`NodeId`].
    DuplicateNodeId(NodeId),
    /// The tree nests deeper than [`Node::MAX_DEPTH`] levels.
    TooDeep {
        /// The most levels a tree may nest.
        limit: usize,
    },
}

impl std::fmt::Display for TreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateNodeId(id) => write!(f, "duplicate UI node id: {}", id.get()),
            Self::TooDeep { limit } => write!(f, "the UI tree nests deeper than {limit} levels"),
        }
    }
}

impl std::error::Error for TreeError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::SizeMode;

    #[test]
    fn button_defaults_to_focusable_accessible_control() {
        let button = Node::button("go", "Go");
        assert_eq!(button.accessibility().role(), crate::semantics::AccessibilityRole::Button);
        assert!(
            button.accessibility().is_focusable(),
            "a button is a keyboard stop unless an application says otherwise"
        );
    }

    #[test]
    fn every_node_kind_defaults_to_the_role_that_describes_it() {
        use crate::semantics::AccessibilityRole;
        assert_eq!(Node::label("l", "x").accessibility().role(), AccessibilityRole::Label);
        assert_eq!(Node::button("b", "x").accessibility().role(), AccessibilityRole::Button);
        assert_eq!(Node::text_input("t", "x").accessibility().role(), AccessibilityRole::TextInput);
        assert_eq!(
            Node::column("c", [] as [Node; 0]).accessibility().role(),
            AccessibilityRole::Group
        );
        assert_eq!(
            Node::row("r", [] as [Node; 0]).accessibility().role(),
            AccessibilityRole::Group
        );
    }

    #[test]
    fn only_interactive_node_kinds_default_to_being_keyboard_stops() {
        assert!(!Node::label("l", "x").accessibility().is_focusable());
        assert!(Node::button("b", "x").accessibility().is_focusable());
        assert!(Node::text_input("t", "x").accessibility().is_focusable());
        assert!(!Node::column("c", [] as [Node; 0]).accessibility().is_focusable());
    }

    #[test]
    fn with_accessibility_still_fully_replaces_the_default() {
        let decorative = Node::button("b", "x").with_accessibility(
            AccessibilityInfo::new(crate::semantics::AccessibilityRole::None).focusable(false),
        );
        assert!(
            !decorative.accessibility().is_focusable(),
            "an application must be able to take a button out of the tab order"
        );
    }

    #[test]
    fn disabled_flag_round_trips() {
        let button = Node::button("go", "Go").disabled(true);
        assert!(button.is_disabled());
        let button = button.disabled(false);
        assert!(!button.is_disabled());
    }

    #[test]
    fn the_first_duplicate_in_tree_order_is_the_one_reported() {
        // Task 3.1 step 2: two pairs repeat; the earlier pair is reported,
        // every time, rather than whichever a hash map yields first.
        let tree = Node::column(
            "root",
            [
                Node::label("x", "1"),
                Node::label("y", "1"),
                Node::label("x", "2"),
                Node::label("y", "2"),
            ],
        );
        for _ in 0..32 {
            assert_eq!(
                tree.validate_unique_ids(),
                Err(TreeError::DuplicateNodeId(NodeId::from_key("x")))
            );
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    fn a_debug_build_names_both_nodes_that_share_a_key() {
        let message = duplicate_diagnostic(
            NodeId::from_key("dup"),
            (Some(NodeId::from_key("root")), 0),
            (Some(NodeId::from_key("list")), 3),
        );
        assert!(message.contains("\"dup\""), "{message}");
        assert!(message.contains("child 0 of \"root\""), "{message}");
        assert!(message.contains("child 3 of \"list\""), "{message}");
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn a_release_build_reports_the_same_duplicate() {
        let tree = Node::column("root", [Node::label("dup", "a"), Node::label("dup", "b")]);
        assert_eq!(
            tree.validate_unique_ids(),
            Err(TreeError::DuplicateNodeId(NodeId::from_key("dup")))
        );
    }

    #[test]
    fn duplicate_local_keys_are_detected() {
        let tree = Node::column("root", [Node::label("dup", "a"), Node::label("dup", "b")]);
        assert!(matches!(tree.validate_unique_ids(), Err(TreeError::DuplicateNodeId(_))));
    }

    #[test]
    fn distinct_keys_reused_across_unrelated_subtrees_are_fine_before_scoping() {
        // `Node::label` alone (pre-component-scoping) intentionally allows
        // the same *raw* key to appear in two places that are not siblings
        // of one another structurally at this layer; scoping in
        // `crate::component::tree` is what makes reuse across independent
        // components safe. This just documents that `Node` itself performs
        // no scoping — see `component::tree::scope_component_node_ids`.
        let tree = Node::column(
            "root",
            [
                Node::column("a", [Node::label("submit", "A submit")]),
                Node::column("b", [Node::label("submit", "B submit")]),
            ],
        );
        assert!(matches!(tree.validate_unique_ids(), Err(TreeError::DuplicateNodeId(_))));
    }

    #[test]
    fn container_style_accessors_round_trip() {
        let column = Node::column_with_layout(
            "root",
            [],
            LayoutStyle::new().width(SizeMode::Fixed(10)),
            ColumnStyle::new().gap(4),
        );
        assert_eq!(column.column_style().unwrap().gap, 4);
        assert!(column.row_style().is_none());
    }
}

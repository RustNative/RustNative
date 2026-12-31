//! The composite components (`PLAN.md` Milestone 48).
//!
//! Every one is a [`Component`] with a `…Props` type, so it is composed in
//! the builder syntax with `context.child_with_props` and in markup as an
//! element (`<TextField key="name" label="Name" value={name} />`). Values a
//! component changes are *bound*: the parent passes a [`Store`], the
//! component writes to it, and the parent reads it with
//! `context.select` — two-way binding with no callback plumbing. Actions
//! are commands (`rustnative_core::command`): a button bound to a command
//! invokes it, and the component that declared the command handles it.
//!
//! Every style is written against the semantic role tokens
//! (`components.css`, `docs/tokens.md`), never against a brand value.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use rustnative_core::environment::keys;
use rustnative_core::i18n::{InvariantLocale, LocaleService as _};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Command, CommandId, Component, ComponentContext,
    Constraints, EdgeInsets, Event, ImageData, ItemExtent, KeyCode, LayoutDirection, LayoutStyle,
    LiveRegion, Locale, Node, NodeId, RowStyle, SizeClass, SizeMode, Store, SuspendRule,
    VirtualListStyle, VirtualRange, classes,
};

use crate::behaviour::{ListSelection, Outcome, TreeItem, TreeNav};
use crate::idioms::{IDIOMS, Idioms, STRINGS, Strings, fill};
use crate::keyboard::Keyboard;

/// Escape alone, which closes a dialog.
const ESCAPE: rustnative_core::Shortcut = rustnative_core::Shortcut::new(
    KeyCode::Escape,
    rustnative_core::KeyModifiers { shift: false, ctrl: false, alt: false, meta: false },
);

/// Whether the layout `context` renders in goes from right to left.
fn is_rtl<M: Send + 'static>(context: &mut ComponentContext<'_, M>) -> bool {
    context.env(&keys::LAYOUT_DIRECTION) == LayoutDirection::Rtl
}

fn clicked(event: &Event, key: &str) -> bool {
    matches!(event, Event::Click { target } if *target == NodeId::from_key(key))
}

/// `node` with its own accessibility metadata changed by `change`.
fn named(node: Node, change: impl FnOnce(AccessibilityInfo) -> AccessibilityInfo) -> Node {
    let info = change(node.accessibility().clone());
    node.with_accessibility(info)
}

/// The text an application gave in its props, or the component's own from
/// [`Strings`] when it gave none.
fn given_or(given: &str, own: String) -> String {
    if given.is_empty() { own } else { given.to_owned() }
}

fn store<T: 'static>(name: &str, value: T) -> Store<T> {
    Store::new(name, value)
}

/// A vertical virtual list of `count` items about `extent` high. It fills the
/// height its parent has to give; where the parent sizes to its content
/// (which asks a virtual list for its height and gets 0, as it does not
/// measure its items), it is as high as its items, up to `most` of them.
/// That is a least height, which layout takes back from a virtual list in a
/// parent lower than it. A given `height` replaces both.
fn list(
    key: &str,
    count: usize,
    extent: ItemExtent,
    most: u32,
    height: Option<u32>,
    items: impl IntoIterator<Item = Node>,
) -> Node {
    let (ItemExtent::Fixed(each) | ItemExtent::Estimated(each)) = extent;
    let least = u32::try_from(count).unwrap_or(u32::MAX).min(most).saturating_mul(each);
    let layout = LayoutStyle::new().width(SizeMode::Fill);
    let layout = match height {
        Some(height) => layout.height(SizeMode::Fixed(height)),
        None => {
            layout.height(SizeMode::Fill).constraints(Constraints::new().with_min_height(least))
        }
    };
    Node::virtual_list_with_layout(key, VirtualListStyle::new(count, extent), layout, items)
}

macro_rules! stateless {
    ($name:ident, $props:ident) => {
        impl Component for $name {
            type Props = $props;
            type Message = ();
            fn new(props: $props) -> Self {
                Self { props }
            }
            fn props(&self) -> &$props {
                &self.props
            }
            fn set_props(&mut self, props: $props) {
                self.props = props;
            }
            fn view(&self) -> Node {
                self.render_view()
            }
            fn update(&mut self, _: Event) {}
        }
    };
}

// ---------------------------------------------------------------------
// Buttons
// ---------------------------------------------------------------------

/// How prominent a button is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum ButtonVariant {
    /// The host's own button.
    #[default]
    Secondary,
    /// The one main action: the accent role.
    Primary,
    /// An action that destroys something: the danger role.
    Destructive,
}

/// A button bound to a command.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActionButtonProps {
    /// Its text.
    pub text: String,
    /// Its prominence.
    pub variant: ButtonVariant,
    /// The command it invokes.
    pub command: Option<CommandId>,
}

/// A button bound to a command, in one of three variants.
#[derive(Debug)]
pub struct ActionButton {
    props: ActionButtonProps,
}

impl ActionButton {
    fn render_view(&self) -> Node {
        let button = Node::button("button", self.props.text.clone());
        let button = match self.props.variant {
            ButtonVariant::Secondary => button,
            ButtonVariant::Primary => {
                button.with_class(classes!("bg-accent text-on-accent font-semibold"))
            }
            ButtonVariant::Destructive => {
                button.with_class(classes!("bg-danger text-on-danger font-semibold"))
            }
        };
        match self.props.command {
            Some(command) => button.with_command(command),
            None => button,
        }
    }
}
stateless!(ActionButton, ActionButtonProps);

// ---------------------------------------------------------------------
// Fields
// ---------------------------------------------------------------------

/// A labelled text field with an error line.
#[derive(Debug, Clone, PartialEq)]
pub struct TextFieldProps {
    /// Its label.
    pub label: String,
    /// The bound text.
    pub value: Store<String>,
    /// The error to show, if any — a form's field error.
    pub error: Option<String>,
    /// Whether the text is a secret, such as a password: see
    /// [`Node::masked`].
    pub masked: bool,
}

impl Default for TextFieldProps {
    fn default() -> Self {
        let value = store("text", String::new());
        Self { label: String::new(), value, error: None, masked: false }
    }
}

/// A labelled text field bound to a store, showing an error when given.
#[derive(Debug)]
pub struct TextField {
    props: TextFieldProps,
}

impl Component for TextField {
    type Props = TextFieldProps;
    type Message = ();
    fn new(props: TextFieldProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &TextFieldProps {
        &self.props
    }
    fn set_props(&mut self, props: TextFieldProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("field", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = event {
            self.props.value.set(value);
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let value = context.select(&self.props.value, String::clone);
        let mut input = Node::text_input("input", value)
            .with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput)
                    .focusable(true)
                    .labelled_by("label")
                    .required(false),
            )
            .masked(self.props.masked);
        let mut children = vec![Node::label("label", self.props.label.clone())];
        if let Some(error) = &self.props.error {
            input = input.with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput)
                    .focusable(true)
                    .labelled_by("label")
                    .described_by("error"),
            );
            children.push(input);
            children.push(
                Node::label("error", error.clone())
                    .with_class(classes!("text-danger"))
                    .with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::Alert).live(LiveRegion::Polite),
                    ),
            );
        } else {
            children.push(input);
        }
        Node::column("field", children)
    }
}

/// A search field bound to a query.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchFieldProps {
    /// The bound query.
    pub query: Store<String>,
    /// What it searches, for its accessible name; [`Strings::search`] when
    /// empty.
    pub label: String,
}

impl Default for SearchFieldProps {
    fn default() -> Self {
        Self { query: store("query", String::new()), label: String::new() }
    }
}

/// A search field: a text field and a clear button.
#[derive(Debug)]
pub struct SearchField {
    props: SearchFieldProps,
}

impl Component for SearchField {
    type Props = SearchFieldProps;
    type Message = ();
    fn new(props: SearchFieldProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &SearchFieldProps {
        &self.props
    }
    fn set_props(&mut self, props: SearchFieldProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::row("search", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::TextChanged { value, .. } => self.props.query.set(value),
            _ if clicked(&event, "clear") => self.props.query.set(String::new()),
            Event::KeyDown { key: KeyCode::Escape, .. } => self.props.query.set(String::new()),
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let query = context.select(&self.props.query, String::clone);
        let empty = query.is_empty();
        let Strings { search, clear, .. } = context.env(&STRINGS);
        let field = Node::text_input("query", query).with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::TextInput)
                .name(given_or(&self.props.label, search))
                .focusable(true),
        );
        Node::row("search", [field, Node::button("clear", clear).disabled(empty)])
    }
}

/// A group of radio buttons choosing one option.
#[derive(Debug, Clone, PartialEq)]
pub struct RadioGroupProps {
    /// The group's label.
    pub label: String,
    /// The options.
    pub options: Vec<String>,
    /// The bound choice.
    pub selected: Store<usize>,
}

impl Default for RadioGroupProps {
    fn default() -> Self {
        Self { label: String::new(), options: Vec::new(), selected: store("choice", 0) }
    }
}

/// Radio buttons, one chosen, in a labelled group.
#[derive(Debug)]
pub struct RadioGroup {
    props: RadioGroupProps,
}

impl Component for RadioGroup {
    type Props = RadioGroupProps;
    type Message = ();
    fn new(props: RadioGroupProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &RadioGroupProps {
        &self.props
    }
    fn set_props(&mut self, props: RadioGroupProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("group", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Toggled { target, on: true } = event
            && let Some(index) = (0..self.props.options.len())
                .find(|index| target.is_key(&format!("option-{index}")))
        {
            self.props.selected.set(index);
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let selected = context.select(&self.props.selected, |selected| *selected);
        let count = u32::try_from(self.props.options.len()).unwrap_or(u32::MAX);
        let options = self.props.options.iter().enumerate().map(|(index, option)| {
            named(
                Node::radio(format!("option-{index}"), option.clone(), index == selected),
                |info| info.position_in_set(u32::try_from(index + 1).unwrap_or(0), count),
            )
        });
        Node::column(
            "group",
            std::iter::once(Node::label("label", self.props.label.clone())).chain(options),
        )
        .with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Group).name(self.props.label.clone()),
        )
    }
}

// ---------------------------------------------------------------------
// Containers
// ---------------------------------------------------------------------

/// A card: a titled surface.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CardProps {
    /// Its title.
    pub title: String,
    /// Its content.
    pub body: Vec<Node>,
}

/// A titled surface grouping its content.
#[derive(Debug)]
pub struct Card {
    props: CardProps,
}

impl Card {
    fn render_view(&self) -> Node {
        Node::column(
            "card",
            std::iter::once(
                Node::label("title", self.props.title.clone())
                    .with_class(classes!("font-semibold"))
                    .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading {
                        level: 3,
                    })),
            )
            .chain(self.props.body.iter().cloned()),
        )
        .with_class(classes!("bg-surface text-on-surface border-border rounded-lg p-3"))
        .with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Group).name(self.props.title.clone()),
        )
    }
}
stateless!(Card, CardProps);

/// How a badge reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Tone {
    /// Neutral.
    #[default]
    Neutral,
    /// Needs attention.
    Accent,
    /// Something is wrong.
    Danger,
}

/// A badge.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BadgeProps {
    /// Its text.
    pub text: String,
    /// Its tone.
    pub tone: Tone,
}

/// A short status word or count.
#[derive(Debug)]
pub struct Badge {
    props: BadgeProps,
}

impl Badge {
    fn render_view(&self) -> Node {
        let label = Node::label("badge", self.props.text.clone());
        match self.props.tone {
            // Fill and text from the same pair — both follow the host, as
            // accent's do — so it reads in a dark scheme as in a light one;
            // the outline sets it apart from the surface it sits on.
            Tone::Neutral => {
                label.with_class(classes!("bg-surface text-on-surface border-border rounded px-2"))
            }
            Tone::Accent => label.with_class(classes!("bg-accent text-on-accent rounded px-2")),
            Tone::Danger => label.with_class(classes!("bg-danger text-on-danger rounded px-2")),
        }
    }
}
stateless!(Badge, BadgeProps);

/// An avatar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AvatarProps {
    /// Whose it is.
    pub name: String,
    /// Their picture; without one, their initials.
    pub image: Option<ImageData>,
}

/// A person's picture, or their initials.
#[derive(Debug)]
pub struct Avatar {
    props: AvatarProps,
}

impl Avatar {
    /// The initials shown without a picture.
    #[must_use]
    pub fn initials(name: &str) -> String {
        name.split_whitespace()
            .filter_map(|word| word.chars().next())
            .take(2)
            .flat_map(char::to_uppercase)
            .collect()
    }

    fn render_view(&self) -> Node {
        let info = AccessibilityInfo::new(AccessibilityRole::Image).name(self.props.name.clone());
        match &self.props.image {
            Some(image) => Node::image("avatar", image.clone()).with_accessibility(info),
            None => Node::label("avatar", Self::initials(&self.props.name))
                .with_class(classes!("bg-accent text-on-accent rounded-full px-2 font-semibold"))
                .with_accessibility(info),
        }
    }
}
stateless!(Avatar, AvatarProps);

/// An empty state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EmptyStateProps {
    /// What is missing.
    pub title: String,
    /// What to do about it.
    pub message: String,
    /// The action that fills it, as a command and its text.
    pub action: Option<(CommandId, String)>,
}

/// What a screen shows when it has nothing to show.
#[derive(Debug)]
pub struct EmptyState {
    props: EmptyStateProps,
}

impl EmptyState {
    fn render_view(&self) -> Node {
        let mut children = vec![
            Node::label("title", self.props.title.clone())
                .with_class(classes!("font-semibold"))
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading {
                    level: 2,
                })),
            Node::label("message", self.props.message.clone()).with_class(classes!("text-muted")),
        ];
        if let Some((command, text)) = &self.props.action {
            children.push(
                Node::button("action", text.clone())
                    .with_command(*command)
                    .with_class(classes!("bg-accent text-on-accent")),
            );
        }
        Node::column("empty", children)
    }
}
stateless!(EmptyState, EmptyStateProps);

/// A progress indicator.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProgressIndicatorProps {
    /// What is in progress.
    pub label: String,
    /// How far, or `None` while unknown.
    pub percent: Option<u8>,
}

/// A labelled progress bar — how a long-running operation
/// (`rustnative_data::Operation`) is shown.
#[derive(Debug)]
pub struct ProgressIndicator {
    props: ProgressIndicatorProps,
    /// What its status says.
    status: String,
}

impl ProgressIndicator {
    fn render_view(&self) -> Node {
        let status = self.status.clone();
        Node::column(
            "progress",
            [
                Node::row(
                    "header",
                    [Node::label("label", self.props.label.clone()), Node::label("status", status)],
                ),
                named(Node::progress("bar", self.props.percent), |info| info.labelled_by("label")),
            ],
        )
    }
}
impl Component for ProgressIndicator {
    type Props = ProgressIndicatorProps;
    type Message = ();
    fn new(props: ProgressIndicatorProps) -> Self {
        Self { props, status: String::new() }
    }
    fn props(&self) -> &ProgressIndicatorProps {
        &self.props
    }
    fn set_props(&mut self, props: ProgressIndicatorProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        self.render_view()
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let strings = context.env(&STRINGS);
        self.status = self.props.percent.map_or(strings.working, |percent| {
            let locale = context.env(&keys::LOCALE);
            let service = context.services().locale_service();
            let percent = service.format_number(&locale, f64::from(percent), 0);
            fill(&strings.percent, &[("percent", &percent)])
        });
        self.render_view()
    }
}

/// A toolbar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolbarProps {
    /// Its buttons: a command and its text each.
    pub items: Vec<(CommandId, String)>,
}

/// A row of command buttons, one keyboard stop, arrows moving along it.
#[derive(Debug)]
pub struct Toolbar {
    props: ToolbarProps,
}

impl Toolbar {
    fn render_view(&self) -> Node {
        Node::row(
            "toolbar",
            self.props.items.iter().enumerate().map(|(index, (command, text))| {
                Node::button(format!("tool-{index}"), text.clone()).with_command(*command)
            }),
        )
        .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Toolbar))
    }
}
stateless!(Toolbar, ToolbarProps);

// ---------------------------------------------------------------------
// Dialog and toast
// ---------------------------------------------------------------------

/// A dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct DialogProps {
    /// Its title.
    pub title: String,
    /// Its message.
    pub message: String,
    /// The confirming action and its text; [`Strings::ok`] when empty.
    pub confirm: (CommandId, String),
    /// The cancelling action and its text; [`Strings::cancel`] when empty.
    pub cancel: (CommandId, String),
    /// Whether confirming destroys something.
    pub destructive: bool,
}

impl Default for DialogProps {
    fn default() -> Self {
        Self {
            title: String::new(),
            message: String::new(),
            confirm: (CommandId::new("rustnative.dialog.confirm"), String::new()),
            cancel: (CommandId::new("rustnative.dialog.cancel"), String::new()),
            destructive: false,
        }
    }
}

/// Keeps `key` in this dialog, for the control that has the focus and for what
/// it was given to before: else it goes to a command that is never enabled, so
/// that no command of the page has it.
fn give_to_nothing<M: Send + 'static>(
    context: &mut ComponentContext<'_, M>,
    key: rustnative_core::Shortcut,
) {
    const NOTHING: CommandId = CommandId::new("rustnative.dialog.nothing");
    context.command(Command::new(NOTHING, "").enabled(false));
    context.bind_shortcut(NOTHING, key);
}

/// A dialog laid out by the host's idioms (`docs/idioms/windows.md`): its
/// buttons in the host's order, its destructive action marked, Escape
/// cancelling, and Enter confirming what destroys nothing.
#[derive(Debug)]
pub struct Dialog {
    props: DialogProps,
    idioms: Idioms,
    strings: Strings,
}

impl Dialog {
    fn cancel_text(&self) -> String {
        given_or(&self.props.cancel.1, self.strings.cancel.clone())
    }
}

impl Component for Dialog {
    type Props = DialogProps;
    type Message = ();
    fn new(props: DialogProps) -> Self {
        Self { props, idioms: Idioms::default(), strings: Strings::default() }
    }
    fn props(&self) -> &DialogProps {
        &self.props
    }
    fn set_props(&mut self, props: DialogProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        let (confirm, text) = &self.props.confirm;
        let confirm =
            Node::button("confirm", given_or(text, self.strings.ok.clone())).with_command(*confirm);
        let confirm = if self.props.destructive {
            confirm.with_class(classes!("bg-danger text-on-danger"))
        } else {
            confirm.with_class(classes!("bg-accent text-on-accent"))
        };
        let cancel = Node::button("cancel", self.cancel_text()).with_command(self.props.cancel.0);
        let buttons = if self.idioms.confirm_first { [confirm, cancel] } else { [cancel, confirm] };
        Node::column(
            "dialog",
            [
                Node::label("title", self.props.title.clone())
                    .with_class(classes!("font-semibold"))
                    .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading {
                        level: 2,
                    })),
                Node::label("message", self.props.message.clone()),
                Node::row("buttons", buttons),
            ],
        )
        .with_class(classes!("bg-surface text-on-surface border-border p-4"))
        .with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Dialog)
                .name(self.props.title.clone())
                .described_by("message"),
        )
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.idioms = context.env(&IDIOMS);
        self.strings = context.env(&STRINGS);
        if self.idioms.escape_dismisses {
            // Bound, not declared: the dialog does not perform the command,
            // and would keep it from the component that does.
            context.bind_shortcut(self.props.cancel.0, ESCAPE);
        }
        // Enter confirms, but nothing that destroys.
        if self.props.destructive {
            give_to_nothing(context, rustnative_core::Shortcut::ENTER);
        } else {
            context.bind_shortcut(self.props.confirm.0, rustnative_core::Shortcut::ENTER);
        }
        self.view()
    }
}

/// A toast.
#[derive(Debug, Clone, PartialEq)]
pub struct ToastProps {
    /// The bound message; `None` hides the toast.
    pub message: Store<Option<String>>,
    /// How long it shows before dismissing itself.
    pub duration: Duration,
}

impl Default for ToastProps {
    fn default() -> Self {
        Self { message: store("toast", None), duration: Duration::from_secs(4) }
    }
}

/// A brief message that dismisses itself, announced politely.
///
/// Every write of a message shows it anew and restarts its timer, even
/// with the same text. A timer belongs to the write that started it (the
/// store's version), so an older timer never closes a newer toast (L8-F18).
#[derive(Debug)]
pub struct Toast {
    props: ToastProps,
    /// The store version whose timer is running.
    timed: Option<u64>,
    dismiss: String,
}

impl Component for Toast {
    type Props = ToastProps;
    /// The store version a timer was started for (the message text until
    /// L8-F18; an application never sends this message itself).
    type Message = u64;
    fn new(props: ToastProps) -> Self {
        Self { props, timed: None, dismiss: Strings::default().dismiss }
    }
    fn props(&self) -> &ToastProps {
        &self.props
    }
    fn set_props(&mut self, props: ToastProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("toast", [])
    }
    fn update(&mut self, event: Event) {
        if clicked(&event, "dismiss") {
            self.props.message.set(None);
        }
    }
    fn message(&mut self, expired: u64) {
        // Only if nothing was written since this timer's message.
        if self.props.message.version() == expired && self.props.message.read(Option::is_some) {
            self.props.message.set(None);
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, u64>) -> Node {
        self.dismiss = context.env(&STRINGS).dismiss;
        // The version is part of the selection so that writing the same
        // text again renders, and restarts the timer.
        let store = self.props.message.clone();
        let (message, version) =
            context.select(&self.props.message, move |message| (message.clone(), store.version()));
        if message.is_some() && self.timed != Some(version) {
            self.timed = Some(version);
            let scheduler = context.task_scope().scheduler().clone();
            let duration = self.props.duration;
            context.task_scope().spawn_with(SuspendRule::Defer, async move {
                scheduler.sleep(duration).await;
                version
            });
        }
        match message {
            Some(text) => {
                // The message alone is announced, not the button. The row is
                // structure: with a role it would hold the message, which
                // would arrive with it and so not be spoken.
                let status =
                    AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite);
                Node::row(
                    "toast",
                    [
                        Node::label("message", text).with_accessibility(status),
                        Node::button("dismiss", self.dismiss.clone()),
                    ],
                )
                .with_class(classes!("bg-on-surface text-surface rounded p-2"))
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::None))
            }
            None => Node::column("toast", []).hidden(true),
        }
    }
}

// ---------------------------------------------------------------------
// Tabs, lists, tables, trees
// ---------------------------------------------------------------------

/// A tab view.
#[derive(Debug, Clone, PartialEq)]
pub struct TabViewProps {
    /// The tab labels.
    pub labels: Vec<String>,
    /// The page of each tab.
    pub pages: Vec<Node>,
    /// The bound selected tab.
    pub selected: Store<usize>,
}

impl Default for TabViewProps {
    fn default() -> Self {
        Self { labels: Vec::new(), pages: Vec::new(), selected: store("tab", 0) }
    }
}

/// A tab bar over pages, every page kept alive, only the selected one
/// shown (so a hidden page's tasks are suspended).
#[derive(Debug)]
pub struct TabView {
    props: TabViewProps,
}

impl Component for TabView {
    type Props = TabViewProps;
    type Message = ();
    fn new(props: TabViewProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &TabViewProps {
        &self.props
    }
    fn set_props(&mut self, props: TabViewProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("tabs", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::TabSelected { index, .. } = event {
            self.props.selected.set(index);
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let selected = context.select(&self.props.selected, |selected| *selected);
        let pages = self.props.pages.iter().enumerate().map(|(index, page)| {
            Node::column(format!("page-{index}"), [page.clone()])
                .hidden(index != selected)
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::TabPanel))
        });
        Node::column(
            "tabs",
            std::iter::once(Node::tab_bar(
                "bar",
                self.props.labels.clone(),
                selected,
                LayoutStyle::new(),
            ))
            .chain(pages),
        )
    }
}

/// A list.
#[derive(Debug, Clone, PartialEq)]
pub struct ListViewProps {
    /// What the list is of: its accessible name, since it takes focus.
    pub label: String,
    /// The items, in order.
    pub items: Vec<String>,
    /// Section headers, each before the item index it names.
    pub sections: Vec<(usize, String)>,
    /// The bound selection. It becomes `None` when the item it names is gone,
    /// but not while the list has no items, which may still be loading.
    pub selected: Store<Option<usize>>,
    /// Its height; `None` fills the parent, or, where the parent sizes to
    /// its content, is as high as the rows, up to ten.
    pub height: Option<u32>,
}

impl Default for ListViewProps {
    fn default() -> Self {
        Self {
            label: String::new(),
            items: Vec::new(),
            sections: Vec::new(),
            selected: store("selection", None),
            height: None,
        }
    }
}

/// A virtualized, sectioned list with keyboard selection
/// ([`ListSelection`]): only the visible rows exist, and the current one,
/// which alone takes the focus.
#[derive(Debug)]
pub struct ListView {
    props: ListViewProps,
    behaviour: ListSelection,
    range: VirtualRange,
    /// Headers and items in order, rebuilt only when the props change.
    rows: Vec<ListRow>,
    rtl: bool,
    keyboard: Keyboard<usize>,
}

/// One row of a sectioned list: a header or an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListRow {
    Header(usize),
    Item(usize),
}

impl ListView {
    /// Goes to where the selection is, whoever made it.
    fn follow(&mut self) {
        let selected = self.props.selected.get();
        if self.behaviour.selected().first().copied() != selected {
            self.behaviour.select(selected);
        }
    }

    /// The row of the item an arrow key goes on from.
    fn current(&self) -> Option<usize> {
        let current = self.behaviour.focused();
        // After its own index come only the headers above it.
        (current..self.rows.len()).find(|row| self.rows[*row] == ListRow::Item(current))
    }

    /// The item of the row `target` is, if that is built: matching those
    /// keeps an event O(visible), not O(items) (L8-F15).
    fn item_of(&self, target: rustnative_core::NodeId) -> Option<usize> {
        let built = self.range.indices().chain(self.current());
        built
            .filter_map(|row| match self.rows.get(row)? {
                ListRow::Item(index) => Some(*index),
                ListRow::Header(_) => None,
            })
            .find(|index| target.is_key(&format!("item-{index}")))
    }

    fn rows(props: &ListViewProps) -> Vec<ListRow> {
        let mut rows = Vec::with_capacity(props.items.len() + props.sections.len());
        let mut sections = props.sections.iter().enumerate().peekable();
        for item in 0..props.items.len() {
            while let Some((section, _)) = sections.next_if(|(_, (at, _))| *at <= item) {
                rows.push(ListRow::Header(section));
            }
            rows.push(ListRow::Item(item));
        }
        // A section with no items, at or past the end, still has its header.
        rows.extend(sections.map(|(section, _)| ListRow::Header(section)));
        rows
    }
}

impl Component for ListView {
    type Props = ListViewProps;
    type Message = ();
    fn new(props: ListViewProps) -> Self {
        let behaviour = ListSelection::single(props.items.len());
        let rows = Self::rows(&props);
        let keyboard = Keyboard::default();
        Self { props, behaviour, range: VirtualRange::EMPTY, rows, rtl: false, keyboard }
    }
    fn props(&self) -> &ListViewProps {
        &self.props
    }
    fn set_props(&mut self, props: ListViewProps) {
        self.behaviour.set_count(props.items.len());
        self.rows = Self::rows(&props);
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("list", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            // The row that has the keyboard is clicked by these.
            Event::KeyDown { key: KeyCode::Enter | KeyCode::Space, .. } => {}
            Event::KeyDown { key, modifiers, .. } => {
                self.follow();
                self.keyboard.goes_along();
                let held = modifiers.ctrl || modifiers.alt || modifiers.meta;
                let outcome = match key {
                    KeyCode::Character(letter) if !held => {
                        self.behaviour.typed(letter, &self.props.items)
                    }
                    _ => self.behaviour.key(key, modifiers, self.rtl),
                };
                if outcome == Outcome::Selected {
                    self.props.selected.set(self.behaviour.selected().first().copied());
                }
            }
            Event::Click { target } => {
                if let Some(index) = self.item_of(target) {
                    self.keyboard.goes_along();
                    self.behaviour.click(index, rustnative_core::KeyModifiers::default());
                    self.props.selected.set(Some(index));
                }
            }
            Event::FocusGained { target } => {
                self.follow();
                if let Some(index) = self.item_of(target)
                    && self.keyboard.came(&index, &self.behaviour.focused())
                {
                    self.behaviour.focus(index);
                    if self.props.selected.read(Option::is_some) {
                        self.props.selected.set(Some(index));
                    }
                }
            }
            Event::FocusLost { .. } => self.keyboard.left(),
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let selected = context.select(&self.props.selected, |selected| *selected);
        self.rtl = is_rtl(context);
        self.follow();
        let current = self.current();
        if current.is_some() {
            let index = self.behaviour.focused();
            self.keyboard.follow(&context.input(), index, || format!("item-{index}"));
        }
        // The application would read the index of an item that is gone. A list
        // without items may be one whose items are still to come.
        let items = self.props.items.len();
        let store = self.props.selected.clone();
        context.effect("selection", (items, selected), move |_| {
            if store.read(|selected| selected.is_some_and(|index| items > 0 && index >= items)) {
                store.set(None);
            }
            Box::new(|| {})
        });
        let rows = &self.rows;
        let count = u32::try_from(items).unwrap_or(u32::MAX);
        // The current row is there also out of sight, as Tab goes to it, and
        // the keyboard with an arrow.
        let (first, end) = (self.range.first, self.range.last_exclusive);
        let above = current.filter(|row| *row < first);
        let below = current.filter(|row| *row >= end.max(first));
        let built = above.into_iter().chain(self.range.indices()).chain(below);
        let visible = built.filter_map(|row| {
            let node = match rows.get(row)? {
                ListRow::Header(section) => Node::label(
                    format!("section-{section}"),
                    self.props.sections[*section].1.clone(),
                )
                .with_class(classes!("font-semibold text-muted"))
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading {
                    level: 3,
                })),
                ListRow::Item(item) => {
                    Node::button(format!("item-{item}"), self.props.items[*item].clone())
                        .with_accessibility(
                            AccessibilityInfo::new(AccessibilityRole::ListItem)
                                .name(self.props.items[*item].clone())
                                .selected(selected == Some(*item))
                                .position_in_set(u32::try_from(item + 1).unwrap_or(0), count)
                                .focusable(current == Some(row)),
                        )
                }
            };
            Some(node.with_item_index(row))
        });
        list("list", rows.len(), ItemExtent::Fixed(28), 10, self.props.height, visible)
            .with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::List).name(self.props.label.clone()),
            )
    }
}

/// How one section of a [`SectionedView`] lays its items out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SectionLayout {
    /// One item per row.
    List,
    /// Items in this many equal columns.
    Grid(u16),
    /// Items in one row that scrolls sideways.
    Carousel,
}

/// One section: a header and its items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// The header.
    pub title: String,
    /// How its items are laid out.
    pub layout: SectionLayout,
    /// The items.
    pub items: Vec<String>,
}

/// A [`SectionedView`]'s sections.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionedViewProps {
    /// What the sections are of: the list's accessible name.
    pub label: String,
    /// The sections, in order.
    pub sections: Vec<Section>,
    /// The item last chosen, as its section and its place there. The same
    /// item again is another write ([`Store::version`]). An application opens
    /// the item, and may set it back to `None`.
    pub activated: Store<Option<(usize, usize)>>,
    /// Its height; `None` fills the parent, or, where the parent sizes to
    /// its content, is as high as the sections (by estimate), up to three.
    pub height: Option<u32>,
}

impl Default for SectionedViewProps {
    fn default() -> Self {
        Self {
            label: String::new(),
            sections: Vec::new(),
            activated: store("activated", None),
            height: None,
        }
    }
}

/// A compositional list (`C26`): each section has a header and its own
/// layout — a list, a grid, or a carousel — and the sections are the items
/// of a virtual list, so only the sections on screen exist.
#[derive(Debug)]
pub struct SectionedView {
    props: SectionedViewProps,
    range: VirtualRange,
}

impl SectionedView {
    fn section(index: usize, section: &Section) -> Node {
        let item = |position: usize, text: &String| {
            Node::button(format!("s{index}-{position}"), text.clone()).with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::ListItem)
                    .name(text.clone())
                    .focusable(true),
            )
        };
        let items = section.items.iter().enumerate().map(|(position, text)| item(position, text));
        let body = match section.layout {
            SectionLayout::List => Node::column(format!("s{index}-body"), items),
            SectionLayout::Grid(columns) => Node::grid(
                format!("s{index}-body"),
                rustnative_core::GridStyle::new(
                    (0..columns.max(1)).map(|_| rustnative_core::Track::Fraction(1)),
                )
                .gap(8),
                LayoutStyle::new().width(SizeMode::Fill),
                items,
            ),
            SectionLayout::Carousel => Node::row_with_layout(
                format!("s{index}-body"),
                items,
                LayoutStyle::new().width(SizeMode::Fill),
                RowStyle::new().gap(8).overflow(rustnative_core::Overflow::Scroll),
            ),
        };
        Node::column(
            format!("section-{index}"),
            [
                Node::label(format!("s{index}-title"), section.title.clone())
                    .with_class(classes!("font-semibold text-muted"))
                    .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading {
                        level: 3,
                    })),
                body.with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::List).name(section.title.clone()),
                ),
            ],
        )
        .with_item_index(index)
    }
}

impl Component for SectionedView {
    type Props = SectionedViewProps;
    type Message = ();
    fn new(props: SectionedViewProps) -> Self {
        Self { props, range: VirtualRange::EMPTY }
    }
    fn props(&self) -> &SectionedViewProps {
        &self.props
    }
    fn set_props(&mut self, props: SectionedViewProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        let visible = self
            .range
            .indices()
            .filter_map(|index| Some(Self::section(index, self.props.sections.get(index)?)));
        list(
            "sections",
            self.props.sections.len(),
            ItemExtent::Estimated(160),
            3,
            self.props.height,
            visible,
        )
        .with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::List).name(self.props.label.clone()),
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { target } => {
                // Only the sections on screen can be clicked (L8-F15).
                let chosen = self.range.indices().find_map(|index| {
                    let items = self.props.sections.get(index)?.items.len();
                    let place =
                        (0..items).find(|place| target.is_key(&format!("s{index}-{place}")))?;
                    Some((index, place))
                });
                if chosen.is_some() {
                    self.props.activated.set(chosen);
                }
            }
            _ => {}
        }
    }
}

/// How a table is sorted: a column and whether ascending.
pub type Sort = Option<(usize, bool)>;

/// A data table.
#[derive(Debug, Clone, PartialEq)]
pub struct DataTableProps {
    /// What the table is of: its accessible name.
    pub label: String,
    /// The column headers.
    pub columns: Vec<String>,
    /// The rows, one cell per column.
    pub rows: Vec<Vec<String>>,
    /// The bound sort order.
    pub sort: Store<Sort>,
    /// The height of the rows' list, under the headers; `None` fills the
    /// parent, or, where the parent sizes to its content, is as high as the
    /// rows, up to ten.
    pub height: Option<u32>,
}

impl Default for DataTableProps {
    fn default() -> Self {
        Self {
            label: String::new(),
            columns: Vec::new(),
            rows: Vec::new(),
            sort: store("sort", None),
            height: None,
        }
    }
}

/// A virtualized table whose header buttons sort it. Sorting is a view —
/// an order of row indices — and never copies the rows. Text sorts as the
/// host sorts it in the interface's language.
#[derive(Debug)]
pub struct DataTable {
    props: DataTableProps,
    range: VirtualRange,
    /// The order the rows are shown in, and what it was made for. Asking the
    /// host about each pair is too much for every scroll.
    order: Vec<usize>,
    ordered: Option<(Sort, Locale)>,
}

/// How a cell sorts: every number before any text, so that a number and a
/// text are never compared as text, which is no total order (L8-F11).
#[derive(Debug, Clone, Copy)]
enum CellKey<'a> {
    Number(f64),
    Text(&'a str),
}

impl<'a> CellKey<'a> {
    fn new(cell: &'a str) -> Self {
        // What Rust also reads as a number can be a name: Nan, Inf.
        let number = cell.parse::<f64>().ok().filter(|number| number.is_finite());
        number.map_or(Self::Text(cell), Self::Number)
    }

    /// `text` says how two texts compare.
    fn compare(self, other: Self, text: impl Fn(&str, &str) -> Ordering) -> Ordering {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => a.total_cmp(&b),
            (Self::Number(_), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Number(_)) => Ordering::Greater,
            (Self::Text(a), Self::Text(b)) => text(a, b),
        }
    }
}

fn order_by(rows: &[Vec<String>], sort: Sort, text: impl Fn(&str, &str) -> Ordering) -> Vec<usize> {
    let mut order = (0..rows.len()).collect::<Vec<_>>();
    if let Some((column, ascending)) = sort {
        let keys = rows
            .iter()
            .map(|row| CellKey::new(row.get(column).map_or("", String::as_str)))
            .collect::<Vec<_>>();
        order.sort_by(|a, b| {
            let (a, b) = if ascending { (a, b) } else { (b, a) };
            keys[*a].compare(keys[*b], &text)
        });
    }
    order
}

/// The order of `rows` under `sort`, the same on every machine: numbers (by
/// value) before text (whatever its case, then by code point). A
/// [`DataTable`] sorts text as the host does ([`LocaleService::compare`]).
///
/// [`LocaleService::compare`]: rustnative_core::i18n::LocaleService::compare
#[must_use]
pub fn sorted_order(rows: &[Vec<String>], sort: Sort) -> Vec<usize> {
    order_by(rows, sort, |a, b| InvariantLocale.compare(&Locale::default(), a, b))
}

impl Component for DataTable {
    type Props = DataTableProps;
    type Message = ();
    fn new(props: DataTableProps) -> Self {
        Self { props, range: VirtualRange::EMPTY, order: Vec::new(), ordered: None }
    }
    fn props(&self) -> &DataTableProps {
        &self.props
    }
    fn set_props(&mut self, props: DataTableProps) {
        if props.rows != self.props.rows {
            self.ordered = None;
        }
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("table", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { target } => {
                if let Some(column) = (0..self.props.columns.len())
                    .find(|column| target.is_key(&format!("header-{column}")))
                {
                    self.props.sort.update(move |sort| {
                        *sort = match *sort {
                            Some((current, true)) if current == column => Some((column, false)),
                            _ => Some((column, true)),
                        };
                    });
                }
            }
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let sort = context.select(&self.props.sort, |sort| *sort);
        let locale = context.env(&keys::LOCALE);
        let ordered = Some((sort, locale.clone()));
        if self.ordered != ordered {
            let service = context.services().locale_service();
            self.order = order_by(&self.props.rows, sort, |a, b| service.compare(&locale, a, b));
            self.ordered = ordered;
        }
        let order = &self.order;
        let strings = context.env(&STRINGS);
        let headers = self.props.columns.iter().enumerate().map(|(column, name)| {
            // An arrow is read out as a triangle, or not at all.
            let info = AccessibilityInfo::new(AccessibilityRole::Button)
                .name(name.clone())
                .focusable(true);
            let (marker, info) = match sort {
                Some((sorted, true)) if sorted == column => {
                    (" ▲", info.description(strings.sorted_ascending.clone()))
                }
                Some((sorted, false)) if sorted == column => {
                    (" ▼", info.description(strings.sorted_descending.clone()))
                }
                _ => ("", info),
            };
            Node::button_with_layout(
                format!("header-{column}"),
                format!("{name}{marker}"),
                LayoutStyle::new().width(SizeMode::Fixed(120)),
            )
            .with_accessibility(info)
        });
        let rows = self.range.indices().filter_map(|shown| {
            let row = *order.get(shown)?;
            let cells = self.props.rows[row].iter().enumerate().map(|(column, cell)| {
                Node::label_with_layout(
                    format!("cell-{row}-{column}"),
                    cell.clone(),
                    LayoutStyle::new().width(SizeMode::Fixed(120)),
                )
                .with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Cell).name(cell.clone()),
                )
            });
            // The headers' side padding, so the columns line up under them, and
            // none above or below: the row is only as high as its text.
            let padding = EdgeInsets { top: 0, bottom: 0, ..EdgeInsets::all(24) };
            let row = Node::row_with_layout(
                format!("row-{row}"),
                cells,
                LayoutStyle::new(),
                RowStyle::new().padding(padding),
            );
            Some(row.with_item_index(shown))
        });
        Node::column(
            "table",
            [
                Node::row("headers", headers),
                list("rows", order.len(), ItemExtent::Fixed(26), 10, self.props.height, rows),
            ],
        )
        .with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Table).name(self.props.label.clone()),
        )
    }
}

/// A tree view.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeViewProps {
    /// What the tree is of: its accessible name, since it takes focus.
    pub label: String,
    /// The items, parents before children.
    pub items: Vec<TreeItem>,
    /// The bound selection: the id of the item the arrows or a click last
    /// reached, `None` before that and when it is gone. Written by the
    /// application, it moves the tree there and opens what the item is in.
    pub selected: Store<Option<String>>,
    /// The id of the item last activated, by a click, Enter or Space on one
    /// without children: they open or close one that has some. The same item
    /// again is another write
    /// ([`Store::version`]). An application opens the item, and may set it
    /// back to `None`.
    pub activated: Store<Option<String>>,
}

impl Default for TreeViewProps {
    fn default() -> Self {
        Self {
            label: String::new(),
            items: Vec::new(),
            selected: store("selection", None),
            activated: store("activated", None),
        }
    }
}

/// A tree with keyboard navigation ([`TreeNav`]), each visible item a row, of
/// which the current one alone takes the focus.
#[derive(Debug)]
pub struct TreeView {
    props: TreeViewProps,
    nav: TreeNav,
    rtl: bool,
    keyboard: Keyboard<String>,
}

impl TreeView {
    /// Goes to where the selection is, whoever made it.
    fn follow(&mut self) {
        let selected = self.props.selected.get();
        if let Some(id) = selected.filter(|id| self.nav.focused() != Some(id.as_str())) {
            self.nav.focus(&id);
        }
    }

    /// The item an arrow key goes on from, of those that are `visible`.
    fn current<'a>(&'a self, visible: &[(&'a TreeItem, usize)]) -> Option<&'a str> {
        let shown = |id: &&str| visible.iter().any(|(item, _)| item.id == *id);
        let first = visible.first().map(|(item, _)| item.id.as_str());
        self.nav.focused().filter(shown).or(first)
    }

    /// The item of the row `target` is. Only shown rows are matched, so an
    /// event interns only keys that were rendered; finding them is still
    /// O(items) (L8-F15).
    fn item_of(&self, target: rustnative_core::NodeId) -> Option<String> {
        let visible = self.nav.visible().into_iter();
        let mut rows = visible.filter(|(item, _)| target.is_key(&format!("node-{}", item.id)));
        rows.next().map(|(item, _)| item.id.clone())
    }

    /// Tells the application what `outcome` came to.
    fn tell(&self, outcome: Outcome) {
        if outcome == Outcome::Ignored {
            return;
        }
        let focused = self.nav.focused().map(str::to_owned);
        if self.props.selected.read(|selected| *selected != focused) {
            self.props.selected.set(focused.clone());
        }
        if outcome == Outcome::Activated {
            self.props.activated.set(focused);
        }
    }
}

impl Component for TreeView {
    type Props = TreeViewProps;
    type Message = ();
    fn new(props: TreeViewProps) -> Self {
        let nav = TreeNav::new(props.items.clone());
        Self { props, nav, rtl: false, keyboard: Keyboard::default() }
    }
    fn props(&self) -> &TreeViewProps {
        &self.props
    }
    fn set_props(&mut self, props: TreeViewProps) {
        // Keeps what was expanded and focused (L8-F15).
        self.nav.set_items(props.items.clone());
        self.props = props;
    }
    fn view(&self) -> Node {
        let selected = self.props.selected.get();
        let expanded: &BTreeSet<String> = self.nav.expanded();
        let parents = self
            .props
            .items
            .iter()
            .filter_map(|item| item.parent.as_deref())
            .collect::<BTreeSet<_>>();
        let visible = self.nav.visible();
        let current = self.current(&visible);
        // An item's siblings show whenever it does.
        let mut siblings = HashMap::<Option<&str>, u32>::new();
        let places = visible
            .iter()
            .map(|(item, _)| {
                let count = siblings.entry(item.parent.as_deref()).or_default();
                *count += 1;
                *count
            })
            .collect::<Vec<_>>();
        let rows = visible.into_iter().zip(places).map(|((item, depth), place)| {
            let has_children = parents.contains(item.id.as_str());
            let marker = if !has_children {
                "  "
            } else if expanded.contains(&item.id) {
                "▾ "
            } else if self.rtl {
                // Towards the children, as the open arrow of either layout.
                "◂ "
            } else {
                "▸ "
            };
            let indent = "    ".repeat(depth);
            let mut info = AccessibilityInfo::new(AccessibilityRole::TreeItem)
                .name(item.label.clone())
                .selected(selected.as_deref() == Some(item.id.as_str()))
                .level(u32::try_from(depth + 1).unwrap_or(u32::MAX))
                .position_in_set(place, siblings[&item.parent.as_deref()])
                .focusable(current == Some(item.id.as_str()));
            if has_children {
                info = info.expanded(expanded.contains(&item.id));
            }
            Node::button(format!("node-{}", item.id), format!("{indent}{marker}{}", item.label))
                .with_accessibility(info)
        });
        Node::column("tree", rows.collect::<Vec<_>>()).with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Tree).name(self.props.label.clone()),
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            // The row that has the keyboard is clicked by these.
            Event::KeyDown { key: KeyCode::Enter | KeyCode::Space, .. } => {}
            Event::KeyDown { key, .. } => {
                self.follow();
                self.keyboard.goes_along();
                let arrow = matches!(key, KeyCode::ArrowDown | KeyCode::ArrowUp);
                // The first arrow selects where the focus is, as in a list.
                let outcome = if arrow && self.props.selected.read(Option::is_none) {
                    if self.nav.focused().is_some() { Outcome::Moved } else { Outcome::Ignored }
                } else {
                    self.nav.key(key, self.rtl)
                };
                self.tell(outcome);
            }
            Event::Click { target } => {
                if let Some(id) = self.item_of(target) {
                    self.keyboard.goes_along();
                    let outcome = self.nav.click(&id);
                    self.tell(outcome);
                }
            }
            Event::FocusGained { target } => {
                self.follow();
                if let Some(id) = self.item_of(target) {
                    let current = self.nav.focused().unwrap_or_default().to_owned();
                    if self.keyboard.came(&id, &current) {
                        self.nav.focus(&id);
                        if self.props.selected.read(Option::is_some) {
                            self.props.selected.set(Some(id));
                        }
                    }
                }
            }
            Event::FocusLost { .. } => self.keyboard.left(),
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.rtl = is_rtl(context);
        let selected = context.select(&self.props.selected, Clone::clone);
        self.follow();
        // The application would read the id of an item that is gone.
        let gone = selected
            .as_ref()
            .is_some_and(|selected| !self.props.items.iter().any(|item| item.id == *selected));
        let store = self.props.selected.clone();
        context.effect("selection", (selected.clone(), gone), move |_| {
            if gone && store.read(|now| *now == selected) {
                store.set(None);
            }
            Box::new(|| {})
        });
        if let Some(id) = self.current(&self.nav.visible()).map(str::to_owned) {
            self.keyboard.follow(&context.input(), id.clone(), || format!("node-{id}"));
        }
        self.view()
    }
}

// ---------------------------------------------------------------------
// Command palette and adaptive navigation
// ---------------------------------------------------------------------

/// A command palette.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandPaletteProps {
    /// The commands it offers, with their names.
    pub commands: Vec<(CommandId, String)>,
    /// The bound query.
    pub query: Store<String>,
    /// The command that closes it, which Escape invokes. Without one Escape
    /// does nothing while the palette is on top.
    pub dismiss: Option<CommandId>,
}

impl Default for CommandPaletteProps {
    fn default() -> Self {
        Self { commands: Vec::new(), query: store("palette", String::new()), dismiss: None }
    }
}

/// A searchable list of commands (`C20-3`): typing filters by name, and
/// choosing one invokes it, as Enter in the field does with the first that is
/// found and can be used. It is a dialog: over another, Enter and Escape are
/// the palette's alone.
#[derive(Debug)]
pub struct CommandPalette {
    props: CommandPaletteProps,
}

/// The commands whose names contain every word of `query`, ignoring case.
#[must_use]
pub fn palette_matches(commands: &[(CommandId, String)], query: &str) -> Vec<usize> {
    let words = query.to_lowercase().split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    (0..commands.len())
        .filter(|index| {
            let name = commands[*index].1.to_lowercase();
            words.iter().all(|word| name.contains(word.as_str()))
        })
        .collect()
}

impl Component for CommandPalette {
    type Props = CommandPaletteProps;
    type Message = ();
    fn new(props: CommandPaletteProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &CommandPaletteProps {
        &self.props
    }
    fn set_props(&mut self, props: CommandPaletteProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("palette", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = event {
            self.props.query.set(value);
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let strings = context.env(&STRINGS);
        let query = context.select(&self.props.query, String::clone);
        let matches = palette_matches(&self.props.commands, &query);
        if let Some(dismiss) = self.props.dismiss.filter(|_| context.env(&IDIOMS).escape_dismisses)
        {
            context.bind_shortcut(dismiss, ESCAPE);
        }
        // Nor does it run a command of the page that is one of those offered.
        give_to_nothing(context, ESCAPE);
        // The first of them that can be used now. With nothing typed none is
        // meant, also none that the page declares with Enter.
        for index in matches.iter().filter(|_| !query.trim().is_empty()) {
            context.bind_shortcut(self.props.commands[*index].0, rustnative_core::Shortcut::ENTER);
        }
        give_to_nothing(context, rustnative_core::Shortcut::ENTER);
        let results = matches.iter().map(|index| {
            let (command, name) = &self.props.commands[*index];
            Node::button(format!("command-{index}"), name.clone()).with_command(*command)
        });
        Node::column(
            "palette",
            [
                Node::text_input("query", query).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput)
                        .name(strings.command)
                        .focusable(true),
                ),
                Node::column("results", results.collect::<Vec<_>>())
                    .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List)),
            ],
        )
        .with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Dialog).name(strings.command_palette),
        )
    }
}

/// Adaptive navigation.
#[derive(Debug, Clone, PartialEq)]
pub struct AdaptiveNavigationProps {
    /// The destinations.
    pub destinations: Vec<String>,
    /// The bound current destination.
    pub selected: Store<usize>,
    /// The content shown for the current destination.
    pub content: Vec<Node>,
}

impl Default for AdaptiveNavigationProps {
    fn default() -> Self {
        Self { destinations: Vec::new(), selected: store("destination", 0), content: Vec::new() }
    }
}

/// Navigation that is a bottom bar, a rail, or a sidebar by the size class
/// of the space it was given (`C22-3`), not the window's. Every form shows
/// the whole names.
#[derive(Debug)]
pub struct AdaptiveNavigation {
    props: AdaptiveNavigationProps,
}

/// How narrow a sidebar gets, whatever its content needs.
const SIDEBAR: u32 = 240;

impl Component for AdaptiveNavigation {
    type Props = AdaptiveNavigationProps;
    type Message = ();
    fn new(props: AdaptiveNavigationProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &AdaptiveNavigationProps {
        &self.props
    }
    fn set_props(&mut self, props: AdaptiveNavigationProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("navigation", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { target } = event
            && let Some(index) = (0..self.props.destinations.len())
                .find(|index| target.is_key(&format!("destination-{index}")))
        {
            self.props.selected.set(index);
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let selected = context.select(&self.props.selected, |selected| *selected);
        let size = context.container_classes("navigation").map(|size| size.width);
        let destinations = self.props.destinations.iter().enumerate().map(|(index, name)| {
            Node::button(format!("destination-{index}"), name.clone()).with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::Tab)
                    .name(name.clone())
                    .selected(index == selected)
                    .focusable(true),
            )
        });
        let bottom = size == Some(SizeClass::Compact);
        let bar = if bottom {
            Node::row("destinations", destinations)
        } else {
            let wide = size == Some(SizeClass::Expanded);
            let least = Constraints::new().with_min_width(if wide { SIDEBAR } else { 0 });
            Node::column_with_layout(
                "destinations",
                destinations,
                LayoutStyle::new().width(SizeMode::Auto).constraints(least),
                rustnative_core::ColumnStyle::new(),
            )
        }
        .with_accessibility(AccessibilityInfo::new(AccessibilityRole::TabList));
        let layout = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill);
        let page = Node::column_with_layout(
            "content",
            self.props.content.clone(),
            layout,
            rustnative_core::ColumnStyle::new(),
        );
        if bottom {
            Node::column_with_layout(
                "navigation",
                [page, bar],
                layout,
                rustnative_core::ColumnStyle::new(),
            )
        } else {
            Node::row_with_layout("navigation", [bar, page], layout, RowStyle::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rustnative_core::i18n::LocaleService as _;

    use super::{CellKey, InvariantLocale, Locale, Ordering};

    fn compare(a: CellKey<'_>, b: CellKey<'_>) -> Ordering {
        a.compare(b, |a, b| InvariantLocale.compare(&Locale::default(), a, b))
    }

    /// Cells a table really mixes, and the edge cases of `f64` parsing.
    const CELLS: [&str; 18] = [
        "n", "nx", "7n", "N/A", "—", "", "3 kg", "-2.5", "1e3", "NaN", "-NaN", "inf", "-inf", "Ab",
        "ab", "-0", "0", "10",
    ];

    fn laws(a: &str, b: &str, c: &str) {
        let (a, b, c) = (CellKey::new(a), CellKey::new(b), CellKey::new(c));
        assert_eq!(compare(a, a), Ordering::Equal, "reflexive: {a:?}");
        assert_eq!(compare(a, b), compare(b, a).reverse(), "antisymmetric: {a:?} {b:?}");
        if compare(a, b).is_le() && compare(b, c).is_le() {
            assert!(compare(a, c).is_le(), "transitive: {a:?} {b:?} {c:?}");
        }
    }

    // L8-F11, indicator L8.7: the table's comparator is a total order.
    #[test]
    fn every_triple_of_sample_cells_obeys_the_order_laws() {
        for a in CELLS {
            for b in CELLS {
                for c in CELLS {
                    laws(a, b, c);
                }
            }
        }
    }

    fn cell() -> impl Strategy<Value = String> {
        prop_oneof![
            proptest::sample::select(&CELLS[..]).prop_map(str::to_owned),
            any::<f64>().prop_map(|number| number.to_string()),
            "[-+0-9a-zA-Z .eE]{0,6}",
        ]
    }

    mod property {
        use super::*;

        proptest! {
            #[test]
            fn arbitrary_cells_obey_the_order_laws(a in cell(), b in cell(), c in cell()) {
                laws(&a, &b, &c);
            }
        }
    }
}

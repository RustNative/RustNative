//! Hosts that break exactly one guarantee each (`PLAN.md` Task 3.11, L4.8,
//! L4.9): a suite that passes against the host that breaks what it checks
//! asserts nothing. `tests/mutant_hosts.rs` runs every suite against its
//! mutant ([`ALL`]) and every suite set against a driver with one action
//! replaced by a no-op ([`ACTIONS`]), and requires each to fail — after
//! checking that the same wrapping, unmutated ([`MutantHost::faithful`]),
//! passes everything.
//!
//! A mutant is the headless reference backend with one fault injected on
//! the product's path: the root runs inside a wrapper component that can
//! remount it (a host that renders everything) or realize stray nodes (a
//! host that leaks), and the driver can deliver an input wrongly or not at
//! all.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::time::Duration;

use rustnative_core::{
    AccessibleAction, ColumnStyle, Component, ComponentContext, Composition, Event, KeyCode,
    KeyModifiers, LayoutStyle, Lifecycle, MotionPreference, Node, NodeId, Rect, Size, SizeMode,
    Store, Window,
};
use rustnative_headless::HeadlessApp;

use crate::host::{ConformanceHost, Driver, HeadlessDriver, Means, Offer, Unsupported};
use crate::suites;

/// One action of the [`Driver`], for [`Mutation::Skip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Action {
    /// [`Driver::click`].
    Click,
    /// [`Driver::type_text`].
    TypeText,
    /// [`Driver::scroll`].
    Scroll,
    /// [`Driver::advance`].
    Advance,
    /// [`Driver::press`].
    Press,
    /// [`Driver::open_list`].
    OpenList,
    /// [`Driver::hold`].
    Hold,
    /// [`Driver::resize`].
    Resize,
    /// [`Driver::lifecycle`].
    Lifecycle,
    /// [`Driver::request_close`].
    RequestClose,
    /// [`Driver::hover`].
    Hover,
    /// [`Driver::drag`].
    Drag,
    /// [`Driver::compose`].
    Compose,
    /// [`Driver::input_method`].
    InputMethod,
    /// [`Driver::paste`].
    Paste,
    /// [`Driver::set_motion`].
    SetMotion,
    /// [`Driver::accessibility_action`].
    AccessibilityAction,
    /// [`Driver::offer`].
    Offer,
    /// [`Driver::change`].
    Change,
}

/// Every action a driver takes (its observations — focus, scroll offset,
/// realized objects — are what the suites read, not actions).
pub const ACTIONS: &[Action] = &[
    Action::Click,
    Action::TypeText,
    Action::Scroll,
    Action::Advance,
    Action::Press,
    Action::OpenList,
    Action::Hold,
    Action::Resize,
    Action::Lifecycle,
    Action::RequestClose,
    Action::Hover,
    Action::Drag,
    Action::Compose,
    Action::InputMethod,
    Action::Paste,
    Action::SetMotion,
    Action::AccessibilityAction,
    Action::Offer,
    Action::Change,
];

/// The fault a [`MutantHost`] injects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mutation {
    /// None: the control every suite must pass.
    None,
    /// No fault, but the tree is wrapped as the mutants that remount or
    /// leak wrap it: the control for those, whose suites must pass the
    /// wrapping itself. (A wrapped root is not the window's root, so the
    /// suites that need the root — lifecycle, close — run unwrapped
    /// everywhere else.)
    Wrapped,
    /// Renders the whole tree again before each keystroke reaches a field.
    RenderOnTyping,
    /// Renders the whole tree again on every scroll.
    RenderOnScroll,
    /// Renders the whole tree again on every frame of an animation, with
    /// each step of time.
    RenderOnFrame,
    /// Renders the whole tree again after every click: a click is more
    /// renders than messages.
    RenderAfterClick,
    /// What a component's task sends still arrives once it is unmounted: the
    /// suite's own task runs a second time in a scope that nothing closes.
    TaskOutlivesUnmount,
    /// Leaks one realized object per click.
    LeakPerClick,
    /// Tab moves focus backwards and Shift+Tab forwards.
    TabBackwards,
    /// Tab leaves the list it moves in scrolled to its start.
    TabUnseen,
    /// An arrow key among radio buttons chooses the next one twice.
    ArrowsChooseTwice,
    /// An arrow key among radio buttons chooses the next one built as they
    /// were before it, seen or not.
    ArrowsIgnoreWhatShows,
    /// A key with a modifier goes to the focused field, never to a
    /// command's shortcut.
    ShortcutToField,
    /// Escape goes to the focused node, never to a command's shortcut.
    EscapeToNode,
    /// A key pressed in an open list goes to the window under it as well.
    ListKeysFallThrough,
    /// Enter clicks what has the focus twice: a component answers the key, and
    /// the host clicks what it was pressed on.
    EnterClicksTwice,
    /// Enter at a check box checks it, as GTK's own does.
    EnterChecks,
    /// A key that is held down is pressed again and again.
    HeldPressesAgain,
    /// A key that is held down is told as pressed for the first time each time,
    /// though it acts once.
    HeldUntold,
    /// The arrow keys go nowhere among the buttons of a bar.
    ArrowsStay,
    /// The window is resized 100 px narrower than asked.
    ResizeShort,
    /// Every lifecycle transition arrives as low memory.
    LifecycleAsLowMemory,
    /// A close request is delivered twice.
    CloseTwice,
    /// The window closes whatever its component answers.
    CloseAnyway,
    /// Hovering enters the node's parent instead.
    HoverParent,
    /// A drag moves half as far as asked.
    DragShort,
    /// A composition commits what was being composed, not what was
    /// committed.
    CommitPreedit,
    /// The host types what its input method commits, besides saying it was
    /// committed.
    TypesCommitsToo,
    /// What an input method says goes to the focused node, whichever node
    /// it was for.
    InputMethodToFocused,
    /// A paste replaces what the field held.
    PasteReplaces,
    /// An accessibility action goes to the node's parent.
    ActionToParent,
    /// Every node lies where its parent does, as large as the parent.
    PlacedAsParent,
    /// Input at a disabled or hidden node falls through to the button `go`.
    InertFallsThrough,
    /// A click is delivered twice.
    ClickTwice,
    /// Input waits until no task is ready, as a host does whose loop pumps
    /// again from inside itself: a task that wakes itself keeps the click
    /// from ever arriving (L3-F22).
    InputBehindTasks,
    /// What moves comes to rest halfway, whether it runs there or arrives at
    /// once.
    MotionStopsHalfway,
    /// Less motion asked for while something moves leaves it where it is.
    ReducedMotionFreezes,
    /// Less motion asked for while something moves takes it back to where it
    /// was.
    ReducedMotionTurnsBack,
    /// A read-only control takes what the person does to it: it shows that,
    /// whether or not the application is told.
    ReadOnlyChanges,
    /// Whether a control is read-only is what it was when it was made.
    ReadOnlyAsMade,
    /// A read-only control that the application gave a value takes a person's
    /// from then on.
    EditableOnceGiven,
    /// An arrow key chooses the read-only radio button beside the focused one.
    ArrowChoosesReadOnly,
    /// The driver does not have one of the [`Means`], and nothing says so.
    Without(Means),
    /// Nothing can be copied from a read-only field.
    ReadOnlyCopiesNothing,
    /// Assistive technology is told that a read-only control can be changed.
    ReadOnlyUntold,
    /// One action does nothing (U36: an action no suite witnesses is an
    /// action no suite tests).
    Skip(Action),
    /// The host never runs the suite's script, so no assertion is reached:
    /// every suite must still fail.
    NeverRuns,
}

/// The headless backend with one [`Mutation`].
#[derive(Debug, Clone, Copy)]
pub struct MutantHost {
    mutation: Mutation,
}

impl MutantHost {
    /// A host with `mutation`.
    #[must_use]
    pub const fn new(mutation: Mutation) -> Self {
        Self { mutation }
    }

    /// The same wrapping with no fault: every suite passes against it.
    #[must_use]
    pub const fn faithful() -> Self {
        Self::new(Mutation::None)
    }

    /// A host whose `action` does nothing.
    #[must_use]
    pub const fn skipping(action: Action) -> Self {
        Self::new(Mutation::Skip(action))
    }
}

/// What a suite runs against: its own name, the suite, the host that
/// breaks what it checks, and part of the message the suite fails with
/// there — so a mutant that fails for another reason is noticed.
pub type Case = (&'static str, fn(&mut MutantHost), fn() -> MutantHost, &'static str);

/// Every suite of [`crate::suites::all`], with the mutants that break it.
pub const ALL: &[Case] = &[
    (
        "typing_renders_only_the_owning_component",
        suites::typing_renders_only_the_owning_component,
        || MutantHost::new(Mutation::RenderOnTyping),
        "the form did not re-render",
    ),
    (
        "scrolling_renders_nothing",
        suites::scrolling_renders_nothing,
        || MutantHost::new(Mutation::RenderOnScroll),
        "scrolling rendered",
    ),
    (
        "one_message_is_one_render",
        suites::one_message_is_one_render,
        || MutantHost::new(Mutation::RenderAfterClick),
        "one render per message",
    ),
    (
        "no_message_after_unmount",
        suites::no_message_after_unmount,
        || MutantHost::new(Mutation::TaskOutlivesUnmount),
        "nothing after unmount",
    ),
    (
        "mount_unmount_returns_to_baseline",
        suites::mount_unmount_returns_to_baseline,
        || MutantHost::new(Mutation::LeakPerClick),
        "back to baseline",
    ),
    (
        "tab_moves_focus_in_order",
        suites::tab_moves_focus_in_order,
        || MutantHost::new(Mutation::TabBackwards),
        "Tab follows the order",
    ),
    (
        "tab_scrolls_the_focused_control_into_view",
        suites::tab_scrolls_the_focused_control_into_view,
        || MutantHost::new(Mutation::TabUnseen),
        "the list was scrolled to the last control",
    ),
    (
        "arrows_choose_among_radio_buttons",
        suites::arrows_choose_among_radio_buttons,
        || MutantHost::new(Mutation::ArrowsChooseTwice),
        "chooses the radio button it goes to, once",
    ),
    (
        "arrows_go_along_tabs_and_tools",
        suites::arrows_go_along_tabs_and_tools,
        || MutantHost::new(Mutation::ArrowsStay),
        "a bar is one stop",
    ),
    (
        "an_arrow_key_follows_what_its_component_did",
        suites::an_arrow_key_follows_what_its_component_did,
        || MutantHost::new(Mutation::ArrowsIgnoreWhatShows),
        "as Disables left them",
    ),
    (
        "arrows_stay_among_the_rows_in_view",
        suites::arrows_stay_among_the_rows_in_view,
        || MutantHost::new(Mutation::ArrowsIgnoreWhatShows),
        "Tab and the arrows keep to the rows in view",
    ),
    (
        "a_component_moves_the_focus_along_its_rows",
        suites::a_component_moves_the_focus_along_its_rows,
        || MutantHost::new(Mutation::EnterClicksTwice),
        "once, and at the row it reached",
    ),
    (
        "a_shortcut_reaches_its_command_before_the_focused_field",
        suites::a_shortcut_reaches_its_command_before_the_focused_field,
        || MutantHost::new(Mutation::ShortcutToField),
        "Ctrl+S ran Save",
    ),
    (
        "escape_closes_the_dialog_on_top",
        suites::escape_closes_the_dialog_on_top,
        || MutantHost::new(Mutation::EscapeToNode),
        "what Escape did",
    ),
    (
        "enter_confirms_the_dialog",
        suites::enter_confirms_the_dialog,
        || MutantHost::new(Mutation::EnterChecks),
        "what Enter did at `all`",
    ),
    (
        "enter_confirms_what_destroys_at_its_button_alone",
        suites::enter_confirms_what_destroys_at_its_button_alone,
        || MutantHost::new(Mutation::EnterClicksTwice),
        "what Enter did at",
    ),
    (
        "an_open_list_takes_the_keys_before_its_dialog",
        suites::an_open_list_takes_the_keys_before_its_dialog,
        || MutantHost::new(Mutation::ListKeysFallThrough),
        "what Escape did with the list open",
    ),
    (
        "a_held_enter_or_space_acts_once",
        suites::a_held_enter_or_space_acts_once,
        || MutantHost::new(Mutation::HeldPressesAgain),
        "Enter held down at `go`",
    ),
    (
        "a_key_that_is_held_down_says_so",
        suites::a_key_that_is_held_down_says_so,
        || MutantHost::new(Mutation::HeldUntold),
        "F2 held down",
    ),
    (
        "a_resize_reaches_the_window_width",
        suites::a_resize_reaches_the_window_width,
        || MutantHost::new(Mutation::ResizeShort),
        "the window width followed the resize",
    ),
    (
        "a_lifecycle_change_reaches_the_root",
        suites::a_lifecycle_change_reaches_the_root,
        || MutantHost::new(Mutation::LifecycleAsLowMemory),
        "both transitions, in order",
    ),
    (
        "a_close_request_reaches_the_root",
        suites::a_close_request_reaches_the_root,
        || MutantHost::new(Mutation::CloseTwice),
        "heard the close request once",
    ),
    (
        "a_refused_close_keeps_the_window",
        suites::a_refused_close_keeps_the_window,
        || MutantHost::new(Mutation::CloseAnyway),
        "the window its component keeps stayed open",
    ),
    (
        "hovering_enters_the_node",
        suites::hovering_enters_the_node,
        || MutantHost::new(Mutation::HoverParent),
        "the pad was entered",
    ),
    (
        "a_drag_reports_its_movement",
        suites::a_drag_reports_its_movement,
        || MutantHost::new(Mutation::DragShort),
        "the drag moved",
    ),
    (
        "a_composition_commits_into_the_field",
        suites::a_composition_commits_into_the_field,
        || MutantHost::new(Mutation::CommitPreedit),
        "the committed text",
    ),
    (
        "composed_text_arrives_once",
        suites::composed_text_arrives_once,
        || MutantHost::new(Mutation::TypesCommitsToo),
        "each committed text once",
    ),
    (
        "a_focus_move_commits_what_was_composed",
        suites::a_focus_move_commits_what_was_composed,
        || MutantHost::new(Mutation::InputMethodToFocused),
        "stays where it was composed",
    ),
    (
        "a_paste_inserts_into_the_field",
        suites::a_paste_inserts_into_the_field,
        || MutantHost::new(Mutation::PasteReplaces),
        "the paste was inserted",
    ),
    (
        "an_accessibility_invoke_reaches_the_node",
        suites::an_accessibility_invoke_reaches_the_node,
        || MutantHost::new(Mutation::ActionToParent),
        "Invoke reached `go` once",
    ),
    (
        "a_disabled_or_hidden_node_takes_no_input",
        suites::a_disabled_or_hidden_node_takes_no_input,
        || MutantHost::new(Mutation::InertFallsThrough),
        "Click at `off` reached nobody",
    ),
    (
        "a_disabled_or_hidden_node_takes_no_accessibility_action",
        suites::a_disabled_or_hidden_node_takes_no_accessibility_action,
        || MutantHost::new(Mutation::InertFallsThrough),
        "Invoke at `off` reached nobody",
    ),
    (
        "a_task_that_wakes_itself_leaves_input_and_paint",
        suites::a_task_that_wakes_itself_leaves_input_and_paint,
        || MutantHost::new(Mutation::InputBehindTasks),
        "the click reached the window while the task spun",
    ),
    (
        "padding_margin_gap_and_height_place_the_nodes",
        suites::padding_margin_gap_and_height_place_the_nodes,
        || MutantHost::new(Mutation::PlacedAsParent),
        "the left of `first`",
    ),
    (
        "animation_frames_render_nothing",
        suites::animation_frames_render_nothing,
        || MutantHost::new(Mutation::RenderOnFrame),
        "no animation frame did",
    ),
    (
        "animation_frames_render_nothing",
        suites::animation_frames_render_nothing,
        || MutantHost::new(Mutation::MotionStopsHalfway),
        "ended where its layout puts it",
    ),
    (
        "reduced_motion_arrives_at_once",
        suites::reduced_motion_arrives_at_once,
        || MutantHost::skipping(Action::SetMotion),
        "drew no place between",
    ),
    (
        "reduced_motion_arrives_at_once",
        suites::reduced_motion_arrives_at_once,
        || MutantHost::new(Mutation::MotionStopsHalfway),
        "ended where its layout puts it",
    ),
    (
        "reduced_motion_ends_what_is_moving",
        suites::reduced_motion_ends_what_is_moving,
        || MutantHost::skipping(Action::SetMotion),
        "the panel moves no more",
    ),
    (
        "reduced_motion_ends_what_is_moving",
        suites::reduced_motion_ends_what_is_moving,
        || MutantHost::new(Mutation::MotionStopsHalfway),
        "ended where its layout puts it",
    ),
    (
        "reduced_motion_ends_what_is_moving",
        suites::reduced_motion_ends_what_is_moving,
        || MutantHost::new(Mutation::ReducedMotionFreezes),
        "ended where its layout puts it",
    ),
    (
        "reduced_motion_ends_what_is_moving",
        suites::reduced_motion_ends_what_is_moving,
        || MutantHost::new(Mutation::ReducedMotionTurnsBack),
        "the panel moved",
    ),
    (
        "a_read_only_control_takes_no_change",
        suites::a_read_only_control_takes_no_change,
        || MutantHost::new(Mutation::ReadOnlyChanges),
        "Date: the read-only one was changed by",
    ),
    (
        "a_read_only_field_can_be_copied_from",
        suites::a_read_only_field_can_be_copied_from,
        || MutantHost::new(Mutation::ReadOnlyCopiesNothing),
        "copied \"\" from `held`",
    ),
    (
        "assistive_technology_is_told_what_is_read_only",
        suites::assistive_technology_is_told_what_is_read_only,
        || MutantHost::new(Mutation::ReadOnlyUntold),
        "`held` is told as read-only: false",
    ),
    (
        "the_reference_session_leaves_the_same_trace",
        suites::the_reference_session_leaves_the_same_trace,
        || MutantHost::new(Mutation::ClickTwice),
        "expected cancel: ",
    ),
];

/// Further faults of [`suites::a_read_only_control_takes_no_change`], each
/// with part of the message it fails with there.
pub const READ_ONLY: &[(Mutation, &str)] = &[
    (Mutation::ReadOnlyAsMade, "Date: the editable one did not change by Keyboard"),
    (Mutation::EditableOnceGiven, "Date: the read-only one was changed by Keyboard"),
    (Mutation::ArrowChoosesReadOnly, "Radio: the read-only one was changed by ArrowDown"),
    (Mutation::Without(Means::Keyboard), "Date: the driver does not change it by Keyboard"),
    (Mutation::Without(Means::Pointer), "Date: the driver does not change it by Pointer"),
    (Mutation::Without(Means::Paste), "Multiline: the driver does not change it by Paste"),
    (
        Mutation::Without(Means::InputMethod),
        "Multiline: the driver does not change it by InputMethod",
    ),
];

/// What the wrapper shows: which instance of the root (a new number is a
/// remount) and how many stray nodes it leaks.
type Faults = Store<(u32, u32)>;

struct Wrapped<C: Component> {
    root: Rc<dyn Fn() -> C>,
    faults: Faults,
    /// [`Mutation::TaskOutlivesUnmount`].
    outlives: bool,
}

impl<C: Component> Clone for Wrapped<C> {
    fn clone(&self) -> Self {
        Self { root: Rc::clone(&self.root), faults: self.faults.clone(), outlives: self.outlives }
    }
}

impl<C: Component> PartialEq for Wrapped<C> {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.root, &other.root) && self.faults == other.faults
    }
}

/// The root inside a component that can remount it or leak beside it.
struct Wrapper<C: Component> {
    props: Wrapped<C>,
}

impl<C: Component> Component for Wrapper<C> {
    type Props = Wrapped<C>;
    type Message = ();
    fn new(props: Wrapped<C>) -> Self {
        Self { props }
    }
    fn props(&self) -> &Wrapped<C> {
        &self.props
    }
    fn set_props(&mut self, props: Wrapped<C>) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (instance, leaked) = context.select(&self.props.faults, |faults| *faults);
        let root = (self.props.root)();
        let props = root.props().clone();
        let probe = (&props as &dyn std::any::Any).downcast_ref::<suites::Probe>().cloned();
        if let Some(probe) = probe.filter(|_| self.props.outlives) {
            context.effect("outlives", (), move |effects| {
                let delay = effects.sleep(suites::LOAD);
                effects.task_scope().spawn_local(async move {
                    delay.await;
                    probe.record(suites::LOADED);
                });
                Box::new(|| {})
            });
        }
        let mut root = Some(root);
        let child =
            context.child_with_props::<C, _>(format!("instance-{instance}"), props, move |_| {
                root.take().unwrap_or_else(|| unreachable!("a child is constructed once"))
            });
        if leaked == 0 {
            // The root's own tree, laid out as it is unwrapped.
            return child;
        }
        let leaks = (0..leaked).map(|index| Node::label(format!("leaked-{index}"), ""));
        let fill = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill);
        Node::column_with_layout(
            "mutant",
            std::iter::once(child).chain(leaks),
            fill,
            ColumnStyle::new(),
        )
    }
    fn update(&mut self, _: Event) {}
}

struct MutantDriver {
    /// The controls a fault let a person change.
    changed: Vec<String>,
    /// The controls a person came to, and whether each was read-only then.
    made: BTreeMap<String, bool>,
    /// Whether the application has given its value ([`Mutation::EditableOnceGiven`]).
    given: bool,
    inner: HeadlessDriver,
    faults: Faults,
    mutation: Mutation,
    /// Where each node that moves was first drawn, and was last.
    drawn: RefCell<HashMap<String, (i32, i32)>>,
    /// Less motion was asked for once something moved.
    reduced: bool,
}

impl MutantDriver {
    fn skips(&self, action: Action) -> bool {
        self.mutation == Mutation::Skip(action)
    }

    fn remount(&mut self) {
        self.faults.update(|faults| faults.0 += 1);
        self.inner.0.settle();
    }

    fn leak(&mut self) {
        self.faults.update(|faults| faults.1 += 1);
        self.inner.0.settle();
    }

    /// Whether the node says that a change of its place is animated.
    fn moves(&self, key: &str) -> bool {
        let tree = self.inner.0.realized().snapshot();
        tree.get(self.inner.id(key)).is_some_and(|node| !node.transitions.is_empty())
    }

    /// The control `key` changes, read-only or not: it shows so, and the
    /// application is told.
    fn force(&mut self, key: &str) -> Result<(), Unsupported> {
        let event = self.inner.change_of(key).ok_or(Unsupported)?;
        self.inner.0.dispatch(event);
        self.changed.push(key.to_owned());
        Ok(())
    }

    fn parent(&self, key: &str) -> NodeId {
        let id = self.inner.id(key);
        self.inner.0.realized().get(id).and_then(|node| node.parent).unwrap_or(id)
    }
}

impl Driver for MutantDriver {
    fn click(&mut self, key: &str) {
        if self.skips(Action::Click) {
            return;
        }
        if self.mutation == Mutation::InputBehindTasks && self.inner.0.has_ready_tasks() {
            return;
        }
        self.inner.click(key);
        self.given = key == "given" || (self.given && key != "again");
        match self.mutation {
            Mutation::ClickTwice => self.inner.click(key),
            Mutation::RenderAfterClick => self.remount(),
            Mutation::LeakPerClick => self.leak(),
            _ => {}
        }
    }

    fn type_text(&mut self, key: &str, text: &str) {
        if self.skips(Action::TypeText) {
            return;
        }
        if self.mutation == Mutation::RenderOnTyping {
            self.remount();
        }
        self.inner.type_text(key, text);
    }

    fn scroll(&mut self, key: &str, dy: i32) {
        if self.skips(Action::Scroll) {
            return;
        }
        if self.mutation == Mutation::RenderOnScroll {
            self.remount();
        }
        self.inner.scroll(key, dy);
    }

    fn scroll_offset(&self, key: &str) -> i32 {
        self.inner.scroll_offset(key)
    }

    fn advance(&mut self, duration: Duration) {
        if self.skips(Action::Advance) {
            return;
        }
        self.inner.advance(duration);
        if self.mutation == Mutation::RenderOnFrame {
            self.faults.update(|faults| faults.0 += 1);
            self.inner.0.settle();
        }
    }

    fn realized_objects(&self) -> usize {
        self.inner.realized_objects()
    }

    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        if self.skips(Action::Press) {
            return Ok(());
        }
        match self.mutation {
            Mutation::ArrowChoosesReadOnly if key == KeyCode::ArrowDown => self.force("held"),
            Mutation::TabBackwards if key == KeyCode::Tab => {
                let modifiers = KeyModifiers { shift: !modifiers.shift, ..modifiers };
                self.inner.press(key, modifiers)
            }
            Mutation::TabUnseen if key == KeyCode::Tab => {
                self.inner.press(key, modifiers)?;
                self.inner.scroll("list", -10_000);
                Ok(())
            }
            Mutation::ArrowsChooseTwice if key != KeyCode::Tab => {
                self.inner.press(key, modifiers)?;
                if let Some(target) = self.inner.0.realized().focused() {
                    self.inner.0.dispatch(Event::Toggled { target, on: true });
                }
                Ok(())
            }
            Mutation::ArrowsIgnoreWhatShows if key != KeyCode::Tab => {
                let realized = self.inner.0.realized();
                let focused = realized.focused();
                let next = focused.and_then(|radio| {
                    let snapshot = realized.snapshot();
                    let ltr = rustnative_core::LayoutDirection::Ltr;
                    snapshot.next_in_group(radio, key, modifiers, ltr, |_| true, |_| true)
                });
                self.inner.press(key, modifiers)?;
                let stayed = self.inner.0.realized().focused() == focused;
                if let Some((target, _)) = next.filter(|_| stayed) {
                    self.inner.0.dispatch(Event::Toggled { target, on: true });
                }
                Ok(())
            }
            Mutation::ShortcutToField if modifiers.ctrl || modifiers.alt || modifiers.meta => {
                let focused = self.inner.0.realized().focused();
                self.inner.0.dispatch(Event::key_down(focused, key, modifiers));
                if let (Some(field), KeyCode::Character(character)) =
                    (focused.and_then(NodeId::local_key), key)
                {
                    self.inner.type_text(&field, &character.to_string());
                }
                Ok(())
            }
            Mutation::EscapeToNode if key == KeyCode::Escape => {
                let target = self.inner.0.realized().focused();
                self.inner.0.dispatch(Event::key_down(target, key, modifiers));
                Ok(())
            }
            Mutation::ListKeysFallThrough if self.inner.1.is_some() => {
                self.inner.press(key, modifiers)?;
                self.inner.0.press(key, modifiers);
                Ok(())
            }
            Mutation::ArrowsStay if key != KeyCode::Tab => Ok(()),
            Mutation::EnterClicksTwice if key == KeyCode::Enter => {
                let target = self.inner.0.realized().focused();
                self.inner.press(key, modifiers)?;
                if let Some(target) = target {
                    self.inner.0.dispatch(Event::Click { target });
                }
                Ok(())
            }
            Mutation::EnterChecks
                if key == KeyCode::Enter && self.inner.focused()?.as_deref() == Some("all") =>
            {
                if let Some(target) = self.inner.0.realized().focused() {
                    self.inner.0.dispatch(Event::Toggled { target, on: true });
                }
                Ok(())
            }
            _ => self.inner.press(key, modifiers),
        }
    }

    fn open_list(&mut self, key: &str) -> Result<(), Unsupported> {
        if self.skips(Action::OpenList) {
            return Ok(());
        }
        self.inner.open_list(key)
    }

    fn list_is_open(&self, key: &str) -> Result<bool, Unsupported> {
        self.inner.list_is_open(key)
    }

    fn hold(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        if self.skips(Action::Hold) {
            return Ok(());
        }
        if self.mutation == Mutation::HeldPressesAgain {
            for _ in 0..4 {
                self.inner.press(key, modifiers)?;
            }
            return Ok(());
        }
        if self.mutation == Mutation::HeldUntold {
            for _ in 0..4 {
                let target = self.inner.0.realized().focused();
                self.inner.0.dispatch(Event::key_down(target, key, modifiers));
            }
            return Ok(());
        }
        self.inner.hold(key, modifiers)
    }

    fn focused(&self) -> Result<Option<String>, Unsupported> {
        self.inner.focused()
    }

    fn resize(&mut self, size: Size) -> Result<(), Unsupported> {
        if self.skips(Action::Resize) {
            return Ok(());
        }
        if self.mutation == Mutation::ResizeShort {
            return self.inner.resize(Size::new(size.width.saturating_sub(100), size.height));
        }
        self.inner.resize(size)
    }

    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        if self.skips(Action::Lifecycle) {
            return Ok(());
        }
        if self.mutation == Mutation::LifecycleAsLowMemory {
            return self.inner.lifecycle(Lifecycle::LowMemory);
        }
        self.inner.lifecycle(lifecycle)
    }

    fn request_close(&mut self) -> Result<bool, Unsupported> {
        if self.skips(Action::RequestClose) {
            return Ok(false);
        }
        if self.mutation == Mutation::CloseTwice {
            self.inner.request_close()?;
        }
        let closed = self.inner.request_close()?;
        Ok(closed || self.mutation == Mutation::CloseAnyway)
    }

    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        if self.skips(Action::Hover) {
            return Ok(());
        }
        if self.mutation == Mutation::HoverParent {
            let target = self.parent(key);
            self.inner.0.dispatch(Event::PointerEnter { target });
            return Ok(());
        }
        self.inner.hover(key)
    }

    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        if self.skips(Action::Drag) {
            return Ok(());
        }
        if self.mutation == Mutation::DragShort {
            return self.inner.drag(key, dx / 2, dy / 2);
        }
        self.inner.drag(key, dx, dy)
    }

    fn compose(&mut self, key: &str, preedit: &str, commit: &str) -> Result<(), Unsupported> {
        if self.skips(Action::Compose) {
            return Ok(());
        }
        if self.mutation == Mutation::CommitPreedit {
            return self.inner.compose(key, preedit, preedit);
        }
        self.inner.compose(key, preedit, commit)
    }

    fn input_method(&mut self, key: &str, step: Composition) -> Result<(), Unsupported> {
        if self.skips(Action::InputMethod) {
            return Ok(());
        }
        let focused = self.inner.0.realized().focused();
        let key = match focused.and_then(NodeId::local_key) {
            Some(focused) if self.mutation == Mutation::InputMethodToFocused => focused,
            _ => key.to_owned(),
        };
        self.inner.input_method(&key, step.clone())?;
        if let (Mutation::TypesCommitsToo, Composition::Committed { text }) = (self.mutation, step)
        {
            let target = Some(self.inner.id(&key));
            self.inner.0.dispatch(Event::TextInput { target, text });
        }
        Ok(())
    }

    fn paste(&mut self, key: &str, text: &str) -> Result<(), Unsupported> {
        if self.skips(Action::Paste) {
            return Ok(());
        }
        if self.mutation == Mutation::PasteReplaces {
            self.inner.set_field(key, text);
            return Ok(());
        }
        self.inner.paste(key, text)
    }

    fn set_motion(&mut self, motion: MotionPreference) -> Result<(), Unsupported> {
        if self.skips(Action::SetMotion) {
            return Ok(());
        }
        // Where what moves is drawn as the setting changes.
        let moving: Vec<String> = self.drawn.borrow().keys().cloned().collect();
        for key in &moving {
            self.top(key)?;
        }
        self.reduced = motion == MotionPreference::Reduced && !moving.is_empty();
        self.inner.set_motion(motion)
    }

    fn top(&self, key: &str) -> Result<i32, Unsupported> {
        let top = self.inner.top(key)?;
        if !self.moves(key) {
            return Ok(top);
        }
        let mut drawn = self.drawn.borrow_mut();
        let (first, last) = drawn.entry(key.to_owned()).or_insert((top, top));
        *last = match self.mutation {
            Mutation::MotionStopsHalfway => *first + (top - *first) / 2,
            Mutation::ReducedMotionFreezes if self.reduced => *last,
            Mutation::ReducedMotionTurnsBack if self.reduced => *first,
            _ => top,
        };
        Ok(*last)
    }

    fn frame(&self, key: &str) -> Result<Rect, Unsupported> {
        if self.mutation == Mutation::PlacedAsParent {
            let parent = self.inner.0.realized().get(self.parent(key));
            return parent.map(|node| node.window_rect).ok_or(Unsupported);
        }
        self.inner.frame(key)
    }

    fn accessibility_action(
        &mut self,
        key: &str,
        action: AccessibleAction,
    ) -> Result<(), Unsupported> {
        if self.skips(Action::AccessibilityAction) {
            return Ok(());
        }
        if self.mutation == Mutation::ActionToParent {
            let target = self.parent(key);
            self.inner.0.dispatch(Event::AccessibilityAction { target, element: None, action });
            return Ok(());
        }
        self.inner.accessibility_action(key, action)
    }

    fn offer(&mut self, key: &str, input: Offer) -> Result<(), Unsupported> {
        if self.skips(Action::Offer) {
            return Ok(());
        }
        let falls = self.mutation == Mutation::InertFallsThrough
            && !self.inner.realized(key).is_interactable();
        self.inner.offer(if falls { "go" } else { key }, input)
    }

    fn change(&mut self, key: &str, means: Means) -> Result<(), Unsupported> {
        if self.skips(Action::Change) {
            return Ok(());
        }
        let read_only = self.inner.is_read_only(key);
        let made = *self.made.entry(key.to_owned()).or_insert(read_only);
        match self.mutation {
            Mutation::Without(missing) if missing == means => Err(Unsupported),
            Mutation::ReadOnlyAsMade if made && !read_only => Ok(()),
            Mutation::ReadOnlyAsMade if !made && read_only => self.force(key),
            Mutation::ReadOnlyChanges if read_only => self.force(key),
            Mutation::EditableOnceGiven if read_only && self.given => self.force(key),
            _ => self.inner.change(key, means),
        }
    }

    fn shown(&self, key: &str) -> Result<String, Unsupported> {
        let shown = self.inner.shown(key)?;
        let changed = self.changed.iter().filter(|changed| *changed == key).count();
        Ok(if changed == 0 { shown } else { format!("{shown}, changed {changed} times") })
    }

    fn copied(&mut self, key: &str) -> Result<String, Unsupported> {
        if self.mutation == Mutation::ReadOnlyCopiesNothing && self.inner.is_read_only(key) {
            return Ok(String::new());
        }
        self.inner.copied(key)
    }

    fn told_read_only(&self, key: &str) -> Result<bool, Unsupported> {
        if self.mutation == Mutation::ReadOnlyUntold {
            return Ok(false);
        }
        self.inner.told_read_only(key)
    }
}

impl ConformanceHost for MutantHost {
    fn name(&self) -> &'static str {
        "headless"
    }

    fn run<C, F>(&mut self, window: Window, root: F, script: &mut dyn FnMut(&mut dyn Driver))
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        let faults: Faults = Store::new("mutant faults", (0, 0));
        let wrapped = matches!(
            self.mutation,
            Mutation::Wrapped
                | Mutation::RenderOnTyping
                | Mutation::RenderOnScroll
                | Mutation::RenderOnFrame
                | Mutation::RenderAfterClick
                | Mutation::TaskOutlivesUnmount
                | Mutation::LeakPerClick
        );
        let app = if wrapped {
            let props = Wrapped {
                root: Rc::new(root) as Rc<dyn Fn() -> C>,
                faults: faults.clone(),
                outlives: self.mutation == Mutation::TaskOutlivesUnmount,
            };
            HeadlessApp::launch(window, move || Wrapper::new(props.clone()))
        } else {
            HeadlessApp::launch(window, root)
        };
        let mut driver = MutantDriver {
            changed: Vec::new(),
            made: BTreeMap::new(),
            given: false,
            inner: HeadlessDriver(app, None),
            faults,
            mutation: self.mutation,
            drawn: RefCell::default(),
            reduced: false,
        };
        if self.mutation != Mutation::NeverRuns {
            script(&mut driver);
        }
    }
}

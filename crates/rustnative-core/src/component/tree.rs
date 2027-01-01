//! The framework-managed, keyed component tree: creates/reuses child
//! components across renders, scopes their node identities (see
//! `crate::identity`), routes events and task results to the right
//! component, and commits reactive effects.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use super::Component;
use super::context::{
    AnimationRequest, ComponentContext, InputRequest, QueuedMessage, WindowCommand,
};
use super::effects::{DeclaredEffect, EffectContext, EffectDependencies, EffectEntry};
use super::error::RenderError;
use super::invalidation::{RenderCause, RenderRecord};
use crate::command::Shortcut;
use crate::control::Control;
use crate::environment::{EnvKey, EnvValue, Environment, Preference, PreferenceKey, Stored};
use crate::event::Event;
use crate::identity::{ComponentId, NodeId};
use crate::node::Node;
use crate::panic::{Caught, Kept, spend};
use crate::scheduler::{CompletedTask, Scheduler, TaskScope};
use crate::services::Services;
use crate::style::Theme;
use resilience::Called;

/// The descendants that published one preference, with the versions seen.
type Publishers = Vec<(ComponentId, u64)>;

/// Object-safe facade over `Component`, letting `ComponentTree` store
/// heterogeneous component types behind one `Box<dyn ManagedComponent>` per
/// entry. Application code never implements this directly — it exists only
/// to erase `Component::Props`/`Component::Message` for tree bookkeeping.
trait ManagedComponent {
    fn render(
        &mut self,
        tree: &mut ComponentTree,
        id: ComponentId,
        generation: u64,
        depth: usize,
        task_scope: TaskScope,
    ) -> Box<Node>;
    fn update(&mut self, event: Event);
    fn message_any(&mut self, message: Box<dyn Any>) -> bool;
    fn props_equal(&self, props: &dyn Any) -> bool;
    fn set_props_any(&mut self, props: Box<dyn Any>) -> bool;
    fn props_changed(&mut self);
    fn updated(&mut self);
    fn unmounted(&mut self);
    fn type_name(&self) -> &'static str;
    fn inspect(&self) -> Option<serde_json::Value>;
    fn edit(&self, field: &str, value: &serde_json::Value) -> Option<Box<dyn Any>>;
}

impl<C: Component> ManagedComponent for C {
    fn render(
        &mut self,
        tree: &mut ComponentTree,
        id: ComponentId,
        generation: u64,
        depth: usize,
        task_scope: TaskScope,
    ) -> Box<Node> {
        let render = tree.renders;
        let mut context = ComponentContext::<C::Message> {
            tree,
            parent: id,
            generation,
            render,
            depth,
            task_scope,
            _message: std::marker::PhantomData,
        };
        Box::new(Component::render(self, &mut context))
    }

    fn update(&mut self, event: Event) {
        Component::update(self, event);
    }

    fn message_any(&mut self, message: Box<dyn Any>) -> bool {
        let Ok(message) = message.downcast::<C::Message>() else {
            return false;
        };
        Component::message(self, *message);
        true
    }

    fn props_equal(&self, props: &dyn Any) -> bool {
        props.downcast_ref::<C::Props>().is_some_and(|incoming| self.props() == incoming)
    }

    fn set_props_any(&mut self, props: Box<dyn Any>) -> bool {
        let Ok(props) = props.downcast::<C::Props>() else {
            return false;
        };
        Component::set_props(self, *props);
        true
    }

    fn props_changed(&mut self) {
        Component::props_changed(self);
    }

    fn updated(&mut self) {
        Component::updated(self);
    }

    fn unmounted(&mut self) {
        Component::unmounted(self);
    }

    fn type_name(&self) -> &'static str {
        std::any::type_name::<C>()
    }

    fn inspect(&self) -> Option<serde_json::Value> {
        Component::inspect(self)
    }

    fn edit(&self, field: &str, value: &serde_json::Value) -> Option<Box<dyn Any>> {
        Component::edit(self, field, value).map(|message| Box::new(message) as Box<dyn Any>)
    }
}

struct ComponentEntry {
    component: Kept<Box<dyn ManagedComponent>>,
    component_type: std::any::TypeId,
    /// How many components it is nested in, itself counted: 1 for the root.
    depth: usize,
    children: HashMap<String, ComponentId>,
    /// The last output. This and `resolved` are boxed: a [`Node`] is large,
    /// and the free places of `components` have room for whole entries.
    view: Option<Box<Node>>,
    // Global native-tree ID -> component-local ID. This keeps component
    // event handlers independent of the composition path that realizes
    // their view.
    node_ids: HashMap<NodeId, NodeId>,
    used_generation: u64,
    /// The number of the render that gave `view` ([`ComponentTree::render_of`]).
    rendered: u64,
    /// The number of its parent's first request for it in the last render: of
    /// two children the one asked for first can be handed to the other, and
    /// never the other way.
    asked: usize,
    task_scope: TaskScope,
    effects: HashMap<String, EffectEntry>,
    /// `view` with its declarations folded into typed properties, as of
    /// style revision `.0`, and whether it differs from `view` at all:
    /// reused while the component neither renders nor sees a theme or
    /// environment change, so a render resolves only what rendered
    /// (L3-F30).
    resolved: Option<Box<(u64, Node, bool)>>,
}

/// The keys of a component's output that no commit has taken over yet
/// ([`ComponentTree::rendered`]).
#[derive(Default)]
struct RenderedKeys {
    /// Its nodes' own.
    own: crate::identity::KeyHolds,
    /// What its nodes carry beside them.
    carried: crate::identity::KeyHolds,
}

/// Where a pump is: at what is followed (`tracked`) or at what is not, and
/// whether something changed that was not rendered.
struct Turn {
    tracked: bool,
    changed: bool,
}

/// Framework-owned keyed component tree.
///
/// Child components are created/reused during `render()`. A child that is
/// no longer requested by its parent is structurally removed and receives
/// exactly one `unmounted()` callback. Reappearing with the same key
/// creates a new instance, which receives a fresh `mounted()` callback.
pub struct ComponentTree {
    components: HashMap<ComponentId, ComponentEntry>,
    pending_children: HashMap<ComponentId, HashMap<String, ComponentId>>,
    /// The child keys each component being rendered has composed so far:
    /// a second use of one is reported.
    composed: HashMap<ComponentId, HashSet<String>>,
    /// The deferred keys each has used so far, likewise.
    deferred_keys: HashMap<ComponentId, HashSet<String>>,
    node_owners: HashMap<NodeId, (ComponentId, NodeId)>,
    /// Each local key's owners, with the global id each gave it.
    local_node_owners: HashMap<NodeId, Vec<(ComponentId, NodeId)>>,
    /// The keys of `local_node_owners`, held live in the thread's key
    /// interner so its sweep keeps what this tree has mounted (U32).
    key_holds: crate::identity::KeyHolds,
    /// The same for the keys that each component's nodes carry beside their
    /// own ([`Node::carried_ids`]), where they carry any.
    carried: HashMap<ComponentId, crate::identity::KeyHolds>,
    /// The keys that those two lack of each component's latest output: before
    /// they take them over, a child's end runs code of the application, and for
    /// as long as passes over this tree fail, other trees commit. A component's
    /// are replaced as it renders again, and go with it; `rebuild_node_owners`
    /// empties it. `key_holds` and `carried` still have those of what is shown
    /// until then.
    rendered: HashMap<ComponentId, RenderedKeys>,
    /// The node ids each component has registered in `node_owners`, and
    /// the components whose registration is out of date: the owner maps
    /// are brought up to date for those alone after a render (L3-F30).
    owned: HashMap<ComponentId, Vec<(NodeId, NodeId)>>,
    owners_changed: HashSet<ComponentId>,
    /// The components whose own nodes carry style declarations; while
    /// none does, styles need no resolving pass.
    declaring: HashSet<ComponentId>,
    /// Bumped by whatever changes how every declaration resolves — the
    /// theme, or an environment value a condition or `rem` reads — which
    /// makes every component's resolved output stale.
    style_rev: u64,
    /// Where each component's output sits (see [`Above`]).
    above: HashMap<ComponentId, Above>,
    /// The commands each component's own nodes are bound to: where a
    /// disabled command's state must be folded into the view.
    binders: HashMap<ComponentId, Vec<(crate::command::CommandId, Vec<usize>)>>,
    /// Where the dialogs among each component's own nodes are, shown or not,
    /// as child indices from the window's root.
    dialogs: HashMap<ComponentId, Vec<Vec<usize>>>,
    /// Where each component's output root sits in its parent's output, as
    /// child indices: found once by search, then checked and reused, so
    /// splicing a re-rendered child costs its path, not its parent's tree.
    placements: HashMap<ComponentId, Vec<usize>>,
    /// Per component, the content it was handed: the roots, in its props, of
    /// other components' outputs, each as often as it is there
    /// ([`crate::node::content_of`]); `None` where that is not known.
    content: HashMap<ComponentId, Option<Vec<NodeId>>>,
    /// Per component, the content that it shows or hands on though its props do
    /// not show it: shared by a pointer that is compared alone, in a closure, or
    /// left out by an `eq` of the application's own. As of its last new props.
    unnamed: HashMap<ComponentId, HashSet<NodeId>>,
    /// Per component that handed on what its children gave, to whom
    /// ([`Self::note_receivers`]).
    receivers: HashMap<ComponentId, Receivers>,
    /// The components that have, as content, something that has changed since
    /// they were handed it. What they show of it is put right in the outputs
    /// above them, but they themselves have it as it was: before one of them
    /// changes, its parent renders, and hands it all of it as it is.
    outdated: HashSet<ComponentId>,
    /// Per component, whose output it shows, whole or in part, that it has by
    /// another way than props: in a preference, or from where an effect put it.
    strays: HashMap<ComponentId, Vec<ComponentId>>,
    /// The components that may have been other than inside who asked for them, or
    /// in two places, when they were last looked for, and who had them there.
    anywhere: HashSet<ComponentId>,
    /// The components whose output has changed since their parent rendered: who
    /// has that by another way than props may have it as it was.
    changed_since: HashSet<ComponentId>,
    /// The window widths at which some declaration's condition starts to
    /// hold (`md:` and the like), each with how many components' own
    /// nodes declare one there now: a resize crossing none of them changes
    /// no style. A width is forgotten when the last component declaring it
    /// renders without it or goes.
    breakpoints: std::collections::BTreeMap<u32, usize>,
    /// Per component, the breakpoints its own nodes declared when it last
    /// rendered.
    own_breakpoints: HashMap<ComponentId, Vec<u32>>,
    /// The components whose place the visibility walk recorded again since
    /// their commands were last put in tree order.
    placed_again: Vec<ComponentId>,
    generation: u64,
    /// How many times a component of this tree has begun to render.
    renders: u64,
    next_component_id: u64,
    root_view: Option<Node>,
    /// The last render's output before style resolution, kept while any
    /// node carries declarations, so an environment change can re-resolve
    /// without re-rendering.
    unresolved_root: Option<Node>,
    message_sink: Rc<RefCell<VecDeque<QueuedMessage>>>,
    window_commands: Rc<RefCell<VecDeque<WindowCommand>>>,
    input_requests: Rc<RefCell<VecDeque<InputRequest>>>,
    animation_requests: Rc<RefCell<VecDeque<AnimationRequest>>>,
    scheduler: Scheduler,
    /// The pool `!Send` component tasks run on (see
    /// [`crate::LocalExecutor`]), polled by [`Self::pump_tasks`].
    local: Rc<dyn crate::LocalExecutor>,
    pending_effects: HashMap<ComponentId, Vec<DeclaredEffect>>,
    /// Structured, user-triggerable composition problems collected during
    /// the current render, drained (and the first one surfaced) at its
    /// end. See [`RenderError`]'s own docs for why these do not panic.
    pending_render_errors: Vec<RenderError>,
    last_render_error: Option<RenderError>,
    /// Every error since [`Self::take_render_errors`] was last called.
    render_errors: Vec<RenderError>,
    /// The distinct lines [`Self::log_once`] wrote so far.
    logged_lines: Vec<String>,
    /// How many renders in a row ended before the tree settled.
    unsettled: u32,
    /// The mark of that render, if it was of something followed
    /// ([`Self::tracking_work`]): then so is the one that goes on with it.
    unsettled_act: Option<crate::scheduler::Tracked>,
    /// Where the stack was as the running pass over the tree began
    /// ([`stack_position`]).
    stack_from: usize,
    services: Kept<Services>,
    theme: Theme,
    /// Each component's key path — the chain of child keys from this tree's
    /// root — which is what persisted state is keyed by (see
    /// [`crate::persistence`]).
    paths: HashMap<ComponentId, String>,
    /// Buffered persisted state for this window.
    state: Rc<RefCell<crate::persistence::StateCache>>,
    /// Each non-root component's parent — what environment lookup walks.
    parents: HashMap<ComponentId, ComponentId>,
    /// The components taken out of the tree in the pass in progress.
    ///
    /// This is what decides whose a panic is that comes from work whose
    /// component is gone ([`crate::Background`] outlives it). The rule: **it
    /// belongs to the failure its component went with.** That is the failure
    /// contained in the same pass by a boundary above the component. The
    /// boundary takes everything below it away, so it makes no difference
    /// whether the component went before that failure, in it or by it, nor
    /// when the work panics: the panic is contained too, and reported as
    /// that boundary's. It is nobody's, and goes to the panic policy, when
    /// the component went without such a failure: none in that pass, one of
    /// a boundary the component was not below, or one that went to the
    /// policy itself, which every boundary on its way passed on.
    ///
    /// So each removal is noted here, `contain` settles what was below its
    /// boundary, and the rest is forgotten when the pass ends, returning or
    /// unwinding ([`Self::render_pass`]).
    removed: HashMap<ComponentId, Removed>,
    /// Components that must render in the next pass, and why.
    dirty: HashMap<ComponentId, RenderCause>,
    /// Ancestors of dirty components in the pass in progress: reused, but
    /// with their dirty descendants' new output spliced in.
    on_path: HashSet<ComponentId>,
    /// For each of `on_path`, its children that are dirty or on the path:
    /// the only ones it visits, so a reused parent costs the children that
    /// changed, not all it has (L3-F30).
    path_children: HashMap<ComponentId, Vec<ComponentId>>,
    /// Whether the pass in progress renders every component.
    force_pass: bool,
    /// The window's root environment.
    environment: Environment,
    /// The last version handed out to an environment value.
    env_version: u64,
    /// What each component provides to its descendants.
    provided: HashMap<ComponentId, Environment>,
    /// What a component provided in its previous render, while it renders
    /// again — so an unchanged value keeps its version.
    provided_previous: HashMap<ComponentId, Environment>,
    /// The environment values each component read, and their versions.
    env_seen: HashMap<ComponentId, HashMap<&'static str, u64>>,
    /// Upward preferences each component published in its last render.
    published: HashMap<ComponentId, HashMap<&'static str, Stored>>,
    /// What a component published in its previous render, while it renders
    /// again: as with `provided_previous`, an unchanged value keeps its version,
    /// and one it does not state again is gone.
    published_previous: HashMap<ComponentId, HashMap<&'static str, Stored>>,
    /// The preference publishers each component read, and their versions.
    preferences_seen: HashMap<ComponentId, HashMap<&'static str, Publishers>>,
    /// Who rendered in the most recent pass, and why.
    render_log: Vec<RenderRecord>,
    /// The commands declared in the last render of each component.
    commands: crate::command::CommandRegistry,
    /// Laid-out sizes the backend reported for watched nodes.
    node_sizes: HashMap<NodeId, crate::layout::Size>,
    /// The container size classes each component read, per node.
    size_reads: HashMap<ComponentId, Vec<(NodeId, crate::environment::SizeClasses)>>,
    /// Each component's store selections from its last render.
    selections: HashMap<ComponentId, Vec<crate::state::Selection>>,
    /// The store epoch the last check for stale selections saw.
    seen_epoch: u64,
    /// Values each component provides to its subtree by type.
    scoped: HashMap<ComponentId, crate::state::ScopedValues>,
    /// The error boundaries, by component.
    boundaries: HashMap<ComponentId, Rc<RefCell<super::boundary::BoundaryState>>>,
    /// Failures contained since [`Self::take_failures`] was last called.
    failures: Vec<super::boundary::Failure>,
    /// Deferrable messages waiting for nothing more urgent (Milestone 54).
    deferred_messages: VecDeque<QueuedMessage>,
    /// How long one slice of deferrable work may take.
    render_budget: std::time::Duration,
    /// Components currently suspended because their output is hidden.
    hidden: HashSet<ComponentId>,
    /// Whether the whole window is in the background (minimized).
    backgrounded: bool,
    /// Deferred values, by component and key.
    deferreds: HashMap<ComponentId, HashMap<String, Kept<Rc<dyn Any>>>>,
    /// Props types seen to compare unequal to their own clone.
    unskippable: std::collections::BTreeSet<&'static str>,
    /// The node its focus events last left focused.
    focused: Option<NodeId>,
    /// Whose node that is.
    focus_owner: Option<composition::Owner>,
    /// A removed node, by its global and local id, whose component heard
    /// that it lost the focus: until the host has said so too, or where the
    /// focus is.
    lost: Option<(NodeId, NodeId)>,
    /// The node the host last took the focus from, as it named it, and whose
    /// it was: for a component that removes it as it hears its word's end.
    left: Option<(NodeId, composition::Owner)>,
    /// The input-method composition in progress, if there is one.
    composing: Option<composition::Composing>,
    /// The nodes a development run has said it refused input at.
    refused_at: HashSet<NodeId>,
}

impl ComponentTree {
    /// Creates a tree rooted at `root`, with default services and theme.
    pub fn new<C: Component>(root: C) -> Self {
        Self::with_services(root, Services::default())
    }

    /// Creates a tree rooted at `root`, with `services` and the default
    /// theme.
    pub fn with_services<C: Component>(root: C, services: Services) -> Self {
        Self::with_services_and_theme(root, services, Theme::default())
    }

    /// Creates a tree rooted at `root`, with `services` and `theme`.
    pub fn with_services_and_theme<C: Component>(
        root: C,
        services: Services,
        theme: Theme,
    ) -> Self {
        Self::with_scheduler(root, services, theme, Scheduler::new())
    }

    /// Creates a tree rooted at `root` whose tasks run on `scheduler` — for
    /// a host with its own executor, and for tests that drive a
    /// [`crate::ManualExecutor`] so every task and delay is deterministic.
    ///
    /// Every tree made this way keeps its persisted values under the key
    /// path root `main`: two such trees over one state store share it.
    pub fn with_scheduler<C: Component>(
        root: C,
        services: Services,
        theme: Theme,
        scheduler: Scheduler,
    ) -> Self {
        let state = crate::persistence::StateCache::new(services.state_store().cloned());
        let state = Rc::new(RefCell::new(state));
        Self::with_state(root, services, theme, scheduler, crate::window::MAIN.to_owned(), state)
    }

    /// [`Self::with_scheduler`], with every persisted key under the key
    /// path root `state_root` (the window's [`crate::Window::state_key`]),
    /// buffered in `state`.
    pub(crate) fn with_state<C: Component>(
        root: C,
        services: Services,
        theme: Theme,
        scheduler: Scheduler,
        state_root: String,
        state: Rc<RefCell<crate::persistence::StateCache>>,
    ) -> Self {
        scheduler.count_writes_by(crate::state::epoch);
        let mut root = Kept::new("a component", root);
        let services = Kept::new("the services", services);
        root.mounted();
        let local: Rc<dyn crate::LocalExecutor> =
            Rc::new(crate::LocalPool::new(scheduler.host_waker()));
        let mut tree = Self {
            components: HashMap::new(),
            pending_children: HashMap::new(),
            composed: HashMap::new(),
            deferred_keys: HashMap::new(),
            node_owners: HashMap::new(),
            local_node_owners: HashMap::new(),
            key_holds: crate::identity::KeyHolds::default(),
            carried: HashMap::new(),
            rendered: HashMap::new(),
            owned: HashMap::new(),
            owners_changed: HashSet::new(),
            declaring: HashSet::new(),
            style_rev: 0,
            above: HashMap::new(),
            binders: HashMap::new(),
            dialogs: HashMap::new(),
            placements: HashMap::new(),
            content: HashMap::new(),
            unnamed: HashMap::new(),
            receivers: HashMap::new(),
            outdated: HashSet::new(),
            strays: HashMap::new(),
            anywhere: HashSet::new(),
            changed_since: HashSet::new(),
            breakpoints: std::collections::BTreeMap::new(),
            own_breakpoints: HashMap::new(),
            placed_again: Vec::new(),
            generation: 0,
            renders: 0,
            next_component_id: 1,
            root_view: None,
            unresolved_root: None,
            message_sink: Rc::new(RefCell::new(VecDeque::new())),
            window_commands: Rc::new(RefCell::new(VecDeque::new())),
            input_requests: Rc::new(RefCell::new(VecDeque::new())),
            animation_requests: Rc::new(RefCell::new(VecDeque::new())),
            scheduler,
            local,
            pending_effects: HashMap::new(),
            pending_render_errors: Vec::new(),
            last_render_error: None,
            render_errors: Vec::new(),
            logged_lines: Vec::new(),
            unsettled: 0,
            unsettled_act: None,
            stack_from: 0,
            services,
            theme,
            // The root's path is the window's state key: chosen by the
            // application, so it survives a rename of the root type, a
            // move between modules, and a new compiler (L3-F10), and
            // distinct per window (L3-RP4).
            paths: HashMap::from([(ComponentId::ROOT, state_root)]),
            state,
            parents: HashMap::new(),
            removed: HashMap::new(),
            dirty: HashMap::new(),
            on_path: HashSet::new(),
            path_children: HashMap::new(),
            force_pass: false,
            environment: Environment::new(),
            env_version: 0,
            provided: HashMap::new(),
            provided_previous: HashMap::new(),
            env_seen: HashMap::new(),
            published: HashMap::new(),
            published_previous: HashMap::new(),
            preferences_seen: HashMap::new(),
            render_log: Vec::new(),
            commands: crate::command::CommandRegistry::default(),
            node_sizes: HashMap::new(),
            size_reads: HashMap::new(),
            selections: HashMap::new(),
            seen_epoch: crate::state::epoch(),
            scoped: HashMap::new(),
            boundaries: HashMap::new(),
            failures: Vec::new(),
            deferred_messages: VecDeque::new(),
            render_budget: std::time::Duration::from_millis(4),
            hidden: HashSet::new(),
            backgrounded: false,
            deferreds: HashMap::new(),
            unskippable: std::collections::BTreeSet::new(),
            focused: None,
            focus_owner: None,
            lost: None,
            left: None,
            composing: None,
            refused_at: HashSet::new(),
        };
        let root_scope =
            TaskScope::new(tree.scheduler.clone(), Rc::clone(&tree.local), ComponentId::ROOT);
        tree.components.insert(
            ComponentId::ROOT,
            ComponentEntry {
                component_type: std::any::TypeId::of::<C>(),
                depth: 1,
                component: Kept::new("a component", Box::new(root.into_inner())),
                children: HashMap::new(),
                view: None,
                node_ids: HashMap::new(),
                used_generation: 0,
                rendered: 0,
                asked: 0,
                task_scope: root_scope,
                effects: HashMap::new(),
                resolved: None,
            },
        );
        // The initial render's result is captured into `last_render_error`
        // (inspectable via `Self::last_render_error`) rather than
        // propagated as a `Result` from this constructor: every
        // `ComponentTree`/`Application` constructor already returns `Self`
        // directly, matching this crate's existing ergonomics, and a
        // render-time composition mistake should degrade gracefully rather
        // than make construction itself fallible.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the error is kept in `last_render_error`, as said above"
        )]
        let _ = tree.render();
        tree
    }

    /// Re-renders the declarative tree from the root.
    ///
    /// # Panics
    ///
    /// Panics if this tree has produced more than `u64::MAX` renders over
    /// its lifetime (see `crate::identity`'s allocators for why this crate
    /// treats identity/generation-space exhaustion as an unrecoverable
    /// condition rather than something to silently wrap around).
    ///
    /// # Errors
    ///
    /// Returns the first [`RenderError`] detected during this render (for
    /// example, a component that used the same node key twice in one
    /// render). The tree still completes a structurally consistent render
    /// pass regardless — the offending duplicate is simply not registered a
    /// second time — so a caller can choose to log this and continue rather
    /// than lose the application to a panic; see [`Self::last_render_error`]
    /// to inspect the most recent outcome without re-triggering a render.
    #[allow(
        clippy::expect_used,
        reason = "the standards audit's P1.20 finding requires an identity allocator to fail loudly on \
    /// exhaustion rather than silently wrap and reuse a live id; there is no caller that \
    /// could act on a `Result` here"
    )]
    pub fn render(&mut self) -> Result<(), RenderError> {
        self.render_pass(true)
    }

    /// Renders what the invalidation contract says must render — dirty
    /// components, and readers of changed environment values — reusing
    /// every other component's previous output. With `force`, renders
    /// everything.
    fn render_pass(&mut self, force: bool) -> Result<(), RenderError> {
        self.stack_from = stack_position();
        let rest = self.unsettled_act.take();
        let _following = rest.as_ref().map(|_| self.scheduler.following());
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.render_settled(force)));
        // Whatever a boundary contained in this pass has what went with it;
        // a panic that comes out here goes to the policy.
        self.removed.clear();
        outcome.unwrap_or_else(|payload| {
            // It ends without a commit, and there may never be another: a
            // thread can render nothing but what fails.
            crate::identity::KeyHolds::sweep();
            std::panic::resume_unwind(payload)
        })
    }

    /// [`Self::render_pass`]'s own work.
    #[allow(
        clippy::expect_used,
        reason = "the standards audit's P1.20 finding requires an identity allocator to fail loudly on \
    /// exhaustion rather than silently wrap and reuse a live id"
    )]
    fn render_settled(&mut self, force: bool) -> Result<(), RenderError> {
        self.render_log.clear();
        // A forced pass that a panic ended is still owed: it stays set.
        let owed = std::mem::take(&mut self.force_pass);
        let mut force = force || owed || self.root_view.is_none();
        // A provided value can change while its provider renders, after a
        // reader has already been reused in the same pass; a second pass
        // settles it, and a chain of such values takes one more for each.
        // The limit is for components that never settle: what is still
        // stale then is reported, and renders in the next pass. Once the
        // retry did not settle it either, a render that no change asked for
        // (a host that renders on every turn of its loop) goes over it once.
        let limit = if force && self.unsettled > 1 { 1 } else { RENDER_PASSES };
        let mut settled = true;
        for pass in 0..=limit {
            self.mark_stale_readers();
            if !force && self.dirty.is_empty() {
                // The one thing left that can change a component.
                self.end_what_a_render_left();
                if self.dirty.is_empty() {
                    break;
                }
            }
            if pass == limit {
                let components = self.stale_components();
                self.pending_render_errors.push(RenderError::Unsettled { components });
                settled = false;
                break;
            }
            self.generation = self
                .generation
                .checked_add(1)
                .expect("framework render generation space exhausted");
            let generation = self.generation;
            self.force_pass = force;
            self.mark_path_of_dirty();
            let root = self.render_or_reuse(ComponentId::ROOT, generation);
            self.force_pass = false;
            self.on_path.clear();
            self.path_children.clear();
            self.dirty.clear();
            self.root_view = Some(*root);
            self.rebuild_node_owners();
            let rendered =
                self.render_log.iter().map(|record| record.component).collect::<Vec<_>>();
            self.update_visibility_of(&rendered);
            let (above, components, owners) = (&self.above, &self.components, &self.node_owners);
            let (parents, paths) = (&self.parents, &self.paths);
            self.commands.order_by(self.placed_again.drain(..), |owner| {
                let above = placed_at(owner, above, components, owners);
                place_of(owner, above, components, parents, paths)
            });
            self.resolve_styles();
            self.commit_effects();
            force = false;
        }
        // Nothing need ever happen in this window again to render the rest:
        // the host is asked for one more pump, which renders it
        // ([`Self::retries_render`]). After that it waits for a change, or
        // components that never settle would keep the window busy for good.
        self.unsettled = if settled { 0 } else { self.unsettled.saturating_add(1) };
        if self.retries_render() {
            self.unsettled_act = self.scheduler.mark();
            self.scheduler.request_resume();
        }

        let errors = std::mem::take(&mut self.pending_render_errors);
        self.last_render_error = errors.first().cloned();
        self.keep_errors(errors);
        match &self.last_render_error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// The components waiting to render, by path.
    fn stale_components(&self) -> Vec<String> {
        let mut components = self.dirty.keys().map(|id| self.path_of(*id)).collect::<Vec<_>>();
        components.sort();
        components
    }

    /// The [`RenderError::Unsettled`] of the most recent render, if it
    /// stopped before the tree settled. Unlike [`Self::last_render_error`],
    /// it says so whatever other mistake that render found first.
    #[must_use]
    pub fn unsettled(&self) -> Option<RenderError> {
        (self.unsettled > 0).then(|| RenderError::Unsettled { components: self.stale_components() })
    }

    /// Whether the last render stopped before the tree settled and the next
    /// pump is to go on with it though nothing changed: once.
    const fn retries_render(&self) -> bool {
        self.unsettled == 1
    }

    /// Who rendered in the most recent render pass, and why — every other
    /// component was skipped and its previous output reused.
    #[must_use]
    pub fn last_render_log(&self) -> &[RenderRecord] {
        &self.render_log
    }

    /// The number ([`ComponentContext::render_number`]) of the render whose
    /// output `component` shows: its last that did not fail. `None` for a
    /// component that is not in the tree or has shown nothing yet.
    ///
    /// A host that notes something of a component's nodes while it renders
    /// goes by the notes of this render alone. Those of an earlier one may be
    /// of nodes that are something else now.
    #[must_use]
    pub fn render_of(&self, component: ComponentId) -> Option<u64> {
        self.components.get(&component).map(|entry| entry.rendered).filter(|render| *render > 0)
    }

    fn mark_dirty(&mut self, id: ComponentId, cause: RenderCause) {
        self.dirty.entry(id).or_insert(cause);
    }

    /// Marks the ancestors of dirty components on the path, recording for
    /// each the children it leads to.
    fn mark_path_of_dirty(&mut self) {
        self.on_path.clear();
        self.path_children.clear();
        let mut seen = HashSet::new();
        // By age, not in the map's order: the same changes render in the
        // same order on every run.
        let mut dirty = self.dirty.keys().copied().collect::<Vec<_>>();
        dirty.sort_unstable();
        for id in dirty {
            let mut current = id;
            while seen.insert(current) {
                crate::perf::visit(1);
                let Some(parent) = self.parents.get(&current).copied() else { break };
                self.path_children.entry(parent).or_default().push(current);
                self.on_path.insert(parent);
                current = parent;
            }
        }
    }

    /// Marks every component that read an environment value or preference
    /// that has since changed.
    fn mark_stale_readers(&mut self) {
        self.mark_stale_selections();
        let mut stale = Vec::new();
        let givers = self.givers_of_old();
        stale.extend(givers.into_iter().map(|id| (id, RenderCause::Child)));
        for (id, seen) in &self.env_seen {
            // The first by name of several, so the cause a render record
            // names does not depend on the map's order.
            if let Some(name) = seen
                .iter()
                .filter(|(name, version)| self.env_version_at(*id, name) != **version)
                .map(|(name, _)| *name)
                .min()
            {
                stale.push((*id, RenderCause::Environment(name)));
            }
        }
        for (id, seen) in &self.preferences_seen {
            if let Some(name) = seen
                .iter()
                .filter(|(name, publishers)| &self.publishers(*id, name) != *publishers)
                .map(|(name, _)| *name)
                .min()
            {
                stale.push((*id, RenderCause::Preference(name)));
            }
        }
        for (id, cause) in stale {
            if self.components.contains_key(&id) {
                self.mark_dirty(id, cause);
            }
        }
    }

    /// Component `id`'s output for this pass.
    ///
    /// This function and those that call each other below it — down the
    /// components, one in the other — keep no [`Node`] on the stack across
    /// the call for the next component: it is behind a `Box`, and the work
    /// before and after that call is in functions of its own, never inlined
    /// (L3-F31). What a level costs is in `docs/performance/core-costs.md`.
    fn render_or_reuse(&mut self, id: ComponentId, generation: u64) -> Box<Node> {
        let has_view = self.components.get(&id).is_some_and(|entry| entry.view.is_some());
        let cause = if self.force_pass {
            RenderCause::Forced
        } else if let Some(cause) = has_view.then(|| self.dirty.remove(&id)).flatten() {
            cause
        } else if let Some(mut view) = self.last_output(id) {
            if self.on_path.contains(&id) {
                return self.splice_or_contain(id, view, generation);
            }
            self.mark_used(id, generation);
            self.give(id, &mut view);
            return view;
        } else {
            RenderCause::Initial
        };
        self.log_render(id, cause);
        self.render_component(id, generation)
    }

    #[inline(never)]
    fn last_output(&self, id: ComponentId) -> Option<Box<Node>> {
        self.components.get(&id)?.view.clone()
    }

    #[inline(never)]
    fn log_render(&mut self, id: ComponentId, cause: RenderCause) {
        let path = self.paths.get(&id).cloned().unwrap_or_default();
        self.render_log.push(RenderRecord { component: id, path, cause });
    }

    /// [`Self::splice_changed`], for a boundary too: a component below it
    /// that renders on its own fails inside no render of the boundary's, so
    /// its panic is contained here (U36, found by R11's programs).
    fn splice_or_contain(
        &mut self,
        id: ComponentId,
        view: Box<Node>,
        generation: u64,
    ) -> Box<Node> {
        if !self.contains_failures(id) {
            if let Some(view) = self.splice_changed(id, view, generation) {
                return view;
            }
            self.mark_dirty(id, RenderCause::Child);
            return self.render_or_reuse(id, generation);
        }
        let depth = crate::i18n::depth();
        match crate::panic::catch(true, || self.splice_changed(id, view, generation)) {
            Ok(Some(view)) => return view,
            // Rendered out here: its own panic is not one below it.
            Ok(None) => self.mark_dirty(id, RenderCause::Child),
            Err(payload) => {
                crate::i18n::truncate(depth);
                self.contain_spliced(id, payload);
            }
        }
        self.render_or_reuse(id, generation)
    }

    #[inline(never)]
    fn contain_spliced(&mut self, id: ComponentId, payload: Caught) {
        self.contain(id, spend(payload));
        self.mark_dirty(id, RenderCause::Failure);
    }

    /// The output of a component that is clean itself but has a descendant
    /// that is not: its last output, `view`, with each changed child's new
    /// output spliced in. `None` when it has to render instead: it had set
    /// something on the root of a child that has another one now, or it has to
    /// hand on what has changed ([`Self::is_to_hand_on`]).
    fn splice_changed(
        &mut self,
        id: ComponentId,
        mut view: Box<Node>,
        generation: u64,
    ) -> Option<Box<Node>> {
        self.mark_generation(id, generation);
        // Only the children that changed: a clean child keeps its place
        // and needs no mark, since only a rendered parent prunes.
        let mut children = self.path_children.remove(&id).unwrap_or_default();
        // It has to hand it this one's content as it is, and first.
        if children.iter().any(|child| self.outdated.contains(child)) {
            return None;
        }
        if self.receivers.contains_key(&id) {
            // Who gives something before who was handed it.
            children.sort_by_key(|child| self.components.get(child).map(|entry| entry.asked));
        }
        let gives_anew = self.gives_anew(id, &children, &view);
        let mut deepest = 0;
        for (at, child) in children.into_iter().enumerate() {
            let placed = self.placed_in(id, child, &view);
            let unnamed = self.count_unnamed(child);
            let before = self.render_of(child);
            let root = self.root_of(child);
            let given = gives_anew[at].then(|| self.last_output(child));
            let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.render_or_reuse(child, generation)
            }));
            let fresh = rendered.unwrap_or_else(|payload| {
                // `view` goes with the panic, and the new outputs of the
                // children before this one with it: they are kept, and no
                // longer dirty, so it is this component that has to take
                // them, by rendering again (L3-F2). So it is with this
                // child, if it panicked once it had its new output.
                if at > 0 || self.render_of(child) != before {
                    self.mark_dirty(id, RenderCause::Failure);
                }
                std::panic::resume_unwind(payload)
            });
            if let Some(given) = given {
                // This one after it, and only if it gives something else. Where
                // this one makes what the child reads, the child would be to
                // render again each time.
                let now = self.components.get(&child).and_then(|entry| entry.view.as_ref());
                if crate::node::with_what_was_set(|| given.as_ref() != now) {
                    return None;
                }
                // Nothing of it is new but, maybe, what its styles come to.
                self.drop_resolved(id);
                continue;
            }
            self.changed_since.insert(child);
            // Who was handed it may give it as its own output, and is where that
            // root is.
            if self.outdate_receivers(id, child) && self.root_of(child) != root {
                return None;
            }
            // It had content that nobody knew of, and has it as it was then.
            if self.count_unnamed(child) > unnamed {
                return None;
            }
            deepest = deepest.max(self.splice_child(id, child, &mut view, fresh, placed)?);
        }
        self.finish_splicing(id, &mut view, deepest);
        Some(view)
    }

    /// For each of `changed`, the children of component `id` that are to render or
    /// have one below them that is: whether `id` has to render once that one gives
    /// something else. Another of them was handed it, and is to have it before it
    /// renders; or it gives its content as its own output, and only the parent can
    /// say what stands where; or it is elsewhere ([`Self::is_elsewhere`]), or
    /// something of it alone may be ([`Self::may_be_taken_apart`]).
    #[inline(never)]
    fn gives_anew(&self, id: ComponentId, changed: &[ComponentId], view: &Node) -> Vec<bool> {
        let strays = self.strays.values().flatten().copied().collect::<HashSet<_>>();
        // Not by itself: with one alone, nothing else changes.
        let receivers = self.receivers.get(&id).filter(|_| changed.len() > 1);
        let all = changed.iter().copied().collect::<HashSet<_>>();
        let gives_anew = |child: &ComponentId| {
            let own = self.components.get(child).and_then(|entry| entry.view.as_deref());
            own.is_some_and(|own| !self.is_from_within(own, *child))
                || receivers
                    .is_some_and(|having| !self.who_has(having, &[*child]).is_disjoint(&all))
                || self.is_elsewhere(id, *child, view, &strays)
                || self.may_be_taken_apart(*child, &strays)
        };
        changed.iter().map(gives_anew).collect()
    }

    /// Whether what `child`, one of `id`'s, gives has gone another way than by
    /// props, in a preference or wherever an effect put it. `id` renders then,
    /// and gives it anew. So it is where somebody shows it, or something made
    /// with it, who has it from there: a stray, or in `view`, `id`'s, one of the
    /// others that was not handed it, or `id` itself, not as `child` gives it. And
    /// so it may be where `id` does not show it and nobody was handed it.
    #[inline(never)]
    fn is_elsewhere(
        &self,
        id: ComponentId,
        child: ComponentId,
        view: &Node,
        strays: &HashSet<ComponentId>,
    ) -> bool {
        let receivers = self.receivers.get(&id);
        let has = |one| receivers.map(|all| self.who_has(all, &[one])).unwrap_or_default();
        let mut all = has(child);
        all.insert(child);
        if !all.is_disjoint(strays) {
            return true;
        }
        let own = |child| self.components.get(child).and_then(|entry| entry.view.as_deref());
        let find = |child| find_subtree(view, own(child)?.id(), self.known_path(id, *child));
        let (Some((path, _)), Some(own)) = (find(&child), own(&child)) else {
            let is_handed = |one| receivers.is_some_and(|all| self.was_handed(all, one));
            return all.iter().any(|one| find(one).is_none() && !is_handed(*one));
        };
        // Which of `id`'s children a node above it is of, or of one below that.
        let child_of = |node: &Node| {
            let above = |id: &ComponentId| self.parents.get(id).copied();
            let owner = node.id().owner().filter(|owner| *owner != id);
            std::iter::successors(owner, above).find(|one| above(one) == Some(id))
        };
        let mut node = Some(view);
        let mut above = HashSet::new();
        for index in &path {
            above.extend(node.and_then(child_of));
            node = node.and_then(|node| node.child_nodes().get(*index));
        }
        // Where it was handed to somebody and stands in none of them, it may have
        // come from there. Who gives it as the whole of its own output, as one
        // that only provides something does, is not seen above it.
        let is_given = |one: &ComponentId| *one != child && self.root_of(*one) == Some(own.id());
        let is_seen = !above.is_empty()
            || all.iter().any(is_given)
            || receivers.is_none_or(|all| !self.was_handed(all, child));
        let was_handed = above.is_subset(&all) && is_seen;
        !was_handed || !self.may_be_away(own.id(), &self.way_to(own.id(), id)).is_empty()
    }

    /// Whether somebody may have taken something out of what `child` gives: it
    /// stands nowhere in the window, and content that it has does, whole or in
    /// part (`strays`).
    #[inline(never)]
    fn may_be_taken_apart(&self, child: ComponentId, strays: &HashSet<ComponentId>) -> bool {
        let stands = |one: &ComponentId| self.above.contains_key(one);
        let root = self.root_of(child).and_then(NodeId::owner);
        if root.as_ref().is_some_and(stands) {
            return false;
        }
        let named = self.content.get(&child).into_iter().flatten().flatten();
        let content = named.chain(self.unnamed.get(&child).into_iter().flatten());
        content.filter_map(|node| node.owner()).any(|one| stands(&one) || strays.contains(&one))
    }

    /// The component that made `node`, and those above it up to the one just
    /// below `id` or one that `id` is below, too.
    fn way_to(&self, node: NodeId, id: ComponentId) -> Vec<ComponentId> {
        let above = std::iter::successors(node.owner(), |id| self.parents.get(id).copied());
        above.take_while(|one| !self.is_at_or_below(id, *one)).collect()
    }

    /// The last of `way` ([`Self::way_to`]) gives `node` as its own output. The
    /// others of `way` who may have been left out: each was handed on by its
    /// parent, whole or in part, to somebody who does not show `node`, and may
    /// have given it away.
    fn may_be_away(&self, node: NodeId, way: &[ComponentId]) -> Vec<ComponentId> {
        let below = way.split_last().map_or(&[][..], |(_, below)| below);
        let is_away = |one: &&ComponentId| {
            let handed = self.parents.get(one).and_then(|id| self.receivers.get(id));
            handed.is_some_and(|all| {
                let mut having = self.who_has(all, &[**one]);
                having.extend(all.parts.get(one).into_iter().flatten());
                !having.iter().all(|one| self.shows(*one, node))
            })
        };
        below.iter().filter(is_away).copied().collect()
    }

    /// Whether `node` is in component `id`'s output.
    fn shows(&self, id: ComponentId, node: NodeId) -> bool {
        let own = self.components.get(&id).and_then(|entry| entry.view.as_deref());
        own.is_some_and(|own| find_subtree(own, node, None).is_some())
    }

    /// Notes what component `id`, which has rendered, shows of others (`foreign`)
    /// that no output as it is now brought there.
    #[inline(never)]
    fn note_strays(&mut self, id: ComponentId, foreign: &[NodeId]) {
        let mut strays = Vec::new();
        for node in foreign {
            let mut way = self.way_to(*node, id);
            if let Some(last) = way.last() {
                if self.root_of(*last) == Some(*node) {
                    strays.extend(self.may_be_away(*node, &way));
                    continue;
                }
            } else {
                // A part of one that `id` is below itself: that one, or one
                // above it, was given away.
                let owner = node.owner().filter(|owner| *owner != id);
                way.extend(std::iter::successors(owner, |id| self.parents.get(id).copied()));
            }
            // Whoever of them gave it away, it was one in whose output it is; or
            // it is there no more, and may have been anybody's.
            let having = way.iter().copied().filter(|one| self.shows(*one, *node));
            let having = having.collect::<Vec<_>>();
            strays.extend(if having.is_empty() { way } else { having });
        }
        if strays.is_empty() {
            self.strays.remove(&id);
        } else {
            self.strays.insert(id, strays);
        }
    }

    /// Who has to give anew what somebody shows as a stray: each who asked for it
    /// and has not rendered since it changed, or since something that it has in
    /// its props did.
    #[inline(never)]
    fn givers_of_old(&self) -> HashSet<ComponentId> {
        let mut old = HashSet::new();
        for stray in self.strays.values().flatten() {
            old.extend(self.changed_since.get(stray));
            // What is in it may be from the props of those above it, up to one that
            // was handed nothing.
            let way = std::iter::successors(Some(*stray), |id| self.parents.get(id).copied());
            let way = way.take_while(|one| self.has_content(*one));
            old.extend(way.filter_map(|one| self.outdated.get(&one)));
        }
        old.into_iter().filter_map(|one| self.parents.get(one).copied()).collect()
    }

    /// Notes that what `child`, one of `id`'s, gives has changed: who was handed
    /// it has it as it was, and so has who was handed something made with it.
    /// Whether anybody was.
    #[inline(never)]
    fn outdate_receivers(&mut self, id: ComponentId, child: ComponentId) -> bool {
        let Some(receivers) = self.receivers.get(&id) else { return false };
        let having = self.who_has(receivers, &[child]);
        let any = !having.is_empty();
        self.outdated.extend(having);
        any
    }

    /// The root of what `child` gives.
    fn root_of(&self, child: ComponentId) -> Option<NodeId> {
        Some(self.components.get(&child)?.view.as_deref()?.id())
    }

    /// Whether `child` was handed content, or may have been.
    fn has_content(&self, child: ComponentId) -> bool {
        self.content.contains_key(&child) || self.unnamed.contains_key(&child)
    }

    fn count_unnamed(&self, child: ComponentId) -> usize {
        self.unnamed.get(&child).map_or(0, HashSet::len)
    }

    /// Who has what one of `given` gave, or something made with it.
    fn who_has(&self, receivers: &Receivers, given: &[ComponentId]) -> HashSet<ComponentId> {
        let mut having = HashSet::new();
        let mut pending = given.to_vec();
        while let Some(given) = pending.pop() {
            crate::perf::visit(1);
            let asked = self.asked(given);
            let of_any = receivers.of_any.iter().filter(|one| self.asked(**one) > asked);
            let these = receivers.of.get(&given).into_iter().flatten();
            for one in these.chain(of_any) {
                if having.insert(*one) {
                    pending.push(*one);
                }
            }
        }
        having
    }

    /// Whether anybody was handed what `child` gives. Who does not say what is in
    /// its props, and was asked for after `child`, counts once that was seen there,
    /// as nobody can have it from there before.
    fn was_handed(&self, receivers: &Receivers, child: ComponentId) -> bool {
        let root = self.root_of(child);
        let has_shown = |one: &ComponentId| {
            let seen = self.unnamed.get(one).zip(root.as_ref());
            self.asked(*one) > self.asked(child)
                && seen.is_some_and(|(seen, root)| seen.contains(root))
        };
        receivers.of.contains_key(&child) || receivers.of_any.iter().any(has_shown)
    }

    fn asked(&self, child: ComponentId) -> usize {
        self.components.get(&child).map_or(0, |entry| entry.asked)
    }

    /// Where `child`'s output is in `view`, `id`'s, before `child` renders;
    /// `None` where `id` left it out, or who was handed it.
    #[inline(never)]
    fn placed_in(&self, id: ComponentId, child: ComponentId, view: &Node) -> Option<Placed> {
        let own = self.components.get(&child)?.view.as_deref()?;
        let (path, placed) = find_subtree(view, own.id(), self.known_path(id, child))?;
        let given = placed.is_set_since_given().then(|| Box::new(own.root_alone()));
        Some(Placed { path, root: own.id(), given })
    }

    /// Makes `node`, component `id`'s output as `id` keeps it, one that `id`'s
    /// parent has set nothing on ([`Node::give`]). What `id` set on it stays
    /// noted in the one it keeps: it may be a child's.
    fn give(&self, id: ComponentId, node: &mut Node) {
        node.give(self.is_from_within(node, id), node.id().owner() == Some(id));
    }

    /// Whether `node` is one of component `id`'s own or of a component below
    /// it, and not content that was handed to it.
    fn is_from_within(&self, node: &Node, id: ComponentId) -> bool {
        self.is_owned_within(node.id(), id)
    }

    fn is_owned_within(&self, node: NodeId, id: ComponentId) -> bool {
        self.is_at_or_below(node.owner().unwrap_or(ComponentId::ROOT), id)
    }

    /// Whether `component` is `id` or one below it.
    fn is_at_or_below(&self, component: ComponentId, id: ComponentId) -> bool {
        std::iter::successors(Some(component), |id| self.parents.get(id).copied())
            .any(|above| above == id)
    }

    /// Where `child`'s output was in `id`'s the last time: where it was
    /// spliced, or else where the visibility walk found it below `id`'s
    /// root. A first splice need not search `id`'s whole output (L3-F30).
    fn known_path(&self, id: ComponentId, child: ComponentId) -> Option<Vec<usize>> {
        self.placements.get(&child).cloned().or_else(|| {
            let below = &self.above.get(&child)?.path;
            let parent = &self.above.get(&id)?.path;
            below.strip_prefix(parent.as_slice()).map(<[usize]>::to_vec)
        })
    }

    #[inline(never)]
    fn mark_generation(&mut self, id: ComponentId, generation: u64) {
        if let Some(entry) = self.components.get_mut(&id) {
            entry.used_generation = generation;
        }
    }

    /// Puts `child`'s output `fresh` into `view`, `id`'s, where `placed` says
    /// the one before is; how deep it reaches there. `None` when `id` has to
    /// render, to set again on this root what it had set on that one.
    #[inline(never)]
    fn splice_child(
        &mut self,
        id: ComponentId,
        child: ComponentId,
        view: &mut Node,
        fresh: Box<Node>,
        placed: Option<Placed>,
    ) -> Option<usize> {
        let Some(Placed { path, root, given }) = placed else {
            self.drop_resolved(id);
            return Some(0);
        };
        let fresh_depth = fresh.depth();
        let at = node_at_mut(view, &path)?;
        match given {
            None => {
                *at = fresh.placed_as(at);
                self.splice_resolved(id, child, root, &path);
            }
            Some(given) if given.is_same_root(&fresh) => {
                at.take_children_of(*fresh);
                // ponytail: `id`'s own nodes are resolved again; put the
                // children into its resolved output too if that shows.
                self.drop_resolved(id);
            }
            Some(_) => return None,
        }
        if self.has_content(child) {
            // Its content is resolved as its own component says, not as `child`.
            self.drop_resolved(id);
        }
        let deepest = path.len() + fresh_depth;
        self.placements.insert(child, path);
        Some(deepest)
    }

    #[inline(never)]
    fn finish_splicing(&mut self, id: ComponentId, view: &mut Node, deepest: usize) {
        // A deeper child spliced into a parent that fit can exceed it;
        // measured where it was spliced, not over the whole output.
        if deepest > Node::MAX_DEPTH {
            self.cut_too_deep(id, view);
            self.drop_resolved(id);
        }
        if let Some(entry) = self.components.get_mut(&id) {
            entry.view = Some(Box::new(view.clone()));
        }
        self.give(id, view);
    }

    /// Puts `child`'s re-resolved output into `parent`'s resolved output at
    /// `path`, where it was just spliced into `parent`'s view, so a parent
    /// that did not render keeps its resolved output current at the cost
    /// of the path (L3-F30). A stale or mismatched copy is dropped and
    /// resolved again when it is next asked for.
    fn splice_resolved(
        &mut self,
        parent: ComponentId,
        child: ComponentId,
        previous_root: NodeId,
        path: &[usize],
    ) {
        let rev = self.style_rev;
        let current = self
            .components
            .get(&parent)
            .and_then(|entry| entry.resolved.as_deref())
            .is_some_and(|(at, _, _)| *at == rev);
        if !current {
            self.drop_resolved(parent);
            return;
        }
        let Some(mut fresh) = self.resolved_output(child) else {
            self.drop_resolved(parent);
            return;
        };
        let child_styled = self
            .components
            .get(&child)
            .and_then(|entry| entry.resolved.as_deref())
            .is_some_and(|(_, _, styled)| *styled);
        let Some(entry) = self.components.get_mut(&parent) else { return };
        let Some((_, resolved, styled)) = entry.resolved.as_deref_mut() else { return };
        match node_at_mut(resolved, path) {
            Some(at) if at.id() == previous_root => {
                fresh.give(true, true);
                *at = fresh.placed_as(at);
                *styled |= child_styled;
            }
            _ => entry.resolved = None,
        }
    }

    fn drop_resolved(&mut self, id: ComponentId) {
        if let Some(entry) = self.components.get_mut(&id) {
            entry.resolved = None;
        }
    }

    /// Drops the resolved outputs of `id`'s descendants, while `id`
    /// renders: what it provides them changed how their styles resolve.
    fn drop_resolved_below(&mut self, id: ComponentId) {
        let mut pending = self
            .pending_children
            .get(&id)
            .map(|children| children.values().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        while let Some(component) = pending.pop() {
            crate::perf::visit(1);
            let Some(entry) = self.components.get_mut(&component) else { continue };
            entry.resolved = None;
            pending.extend(entry.children.values().copied());
        }
    }

    /// Notes the content that component `id`, which has rendered, shows
    /// (`foreign`) or hands on and is not in its props as far as they tell.
    #[inline(never)]
    fn note_unnamed(&mut self, id: ComponentId, foreign: &[NodeId]) {
        if foreign.is_empty() && self.content.is_empty() && self.unnamed.is_empty() {
            return;
        }
        let children = self.pending_children.get(&id).into_iter().flat_map(HashMap::values);
        let handed = children.flat_map(|child| {
            let named = self.content.get(child).into_iter().flatten().flatten();
            named.chain(self.unnamed.get(child).into_iter().flatten())
        });
        let named = self.content.get(&id).into_iter().flatten().flatten();
        let named = named.collect::<HashSet<_>>();
        let unnamed = foreign
            .iter()
            .chain(handed)
            .filter(|root| !named.contains(root) && !self.is_owned_within(**root, id))
            .copied()
            .collect::<HashSet<_>>();
        if !unnamed.is_empty() {
            self.unnamed.entry(id).or_default().extend(unnamed);
        }
    }

    /// Notes to which children component `id`, which has rendered, handed what
    /// the others gave.
    #[inline(never)]
    fn note_receivers(&mut self, id: ComponentId, children: &[ComponentId]) {
        // Most hand nothing on.
        if !children.iter().any(|child| self.has_content(*child)) {
            self.receivers.remove(&id);
            return;
        }
        let mut with = HashMap::<NodeId, Vec<ComponentId>>::new();
        let mut receivers = Receivers::default();
        for child in children {
            let content = self.content.get(child);
            for root in content.into_iter().flatten().flatten() {
                with.entry(*root).or_default().push(*child);
            }
            if content.is_some_and(Option::is_none) || self.unnamed.contains_key(child) {
                receivers.of_any.push(*child);
            }
        }
        for child in children {
            let these = self.root_of(*child).and_then(|root| with.get(&root));
            let these = these.into_iter().flatten().filter(|one| *one != child);
            let these = these.copied().collect::<Vec<_>>();
            if !these.is_empty() {
                receivers.of.insert(*child, these);
            }
        }
        for root in children.iter().filter_map(|child| self.root_of(*child)) {
            with.remove(&root);
        }
        for (part, having) in with {
            if let Some(child) = self.way_to(part, id).last() {
                receivers.parts.entry(*child).or_default().extend(having);
            }
        }
        if [&receivers.of, &receivers.parts].iter().all(|all| all.is_empty())
            && receivers.of_any.is_empty()
        {
            self.receivers.remove(&id);
        } else {
            self.receivers.insert(id, receivers);
        }
    }

    /// What stands in `parent`'s output for its child `key`, one component
    /// too deep: a node with nothing in it, which belongs to no component
    /// and so takes no key of the parent's.
    #[inline(never)]
    fn refuse_child(&mut self, parent: ComponentId, key: &str, limit: usize) -> Node {
        let component = self.path_of(parent);
        self.pending_render_errors.push(RenderError::TooDeep { component, limit });
        let nobody = self.allocate_component_id();
        let mut node = Node::column(key, []);
        node.set_id(NodeId::in_component(nobody, key));
        node
    }

    /// Cuts `node`, `id`'s output, at [`Node::MAX_DEPTH`], recording
    /// [`RenderError::TooDeep`] when anything was cut.
    fn cut_too_deep(&mut self, id: ComponentId, node: &mut Node) {
        if node.truncate_depth(Node::MAX_DEPTH) {
            let component = self.path_of(id);
            self.pending_render_errors
                .push(RenderError::TooDeep { component, limit: Node::MAX_DEPTH });
        }
    }

    /// Component `id`'s key path, as a [`RenderError`] names it.
    fn path_of(&self, id: ComponentId) -> String {
        self.paths.get(&id).cloned().unwrap_or_default()
    }

    /// Reports `error`, found outside a render, at once: as the last
    /// render's own.
    pub(crate) fn refuse(&mut self, error: RenderError) {
        self.last_render_error = Some(error.clone());
        self.keep_errors(vec![error]);
    }

    /// Keeps `errors` for [`Self::take_render_errors`], the newest 64: an
    /// application that never asks must not accumulate a long run's. For
    /// that application each is written to the error log too, the first
    /// time it is found.
    fn keep_errors(&mut self, errors: Vec<RenderError>) {
        for error in &errors {
            self.log_once(format!("rustnative-core: {error}"));
        }
        self.render_errors.extend(errors);
        let extra = self.render_errors.len().saturating_sub(64);
        self.render_errors.drain(..extra);
    }

    /// Writes `line` to the error log, the first time.
    fn log_once(&mut self, line: String) {
        if self.logged_lines.contains(&line) {
            return;
        }
        crate::log::error(&line);
        // ponytail: starts over at 256 distinct lines, so one may be
        // written again; a run with that many has them in its log.
        if self.logged_lines.len() == 256 {
            self.logged_lines.clear();
        }
        self.logged_lines.push(line);
    }

    /// Every error found since the last call, oldest first, where
    /// [`Self::last_render_error`] is the first of the most recent render's.
    pub fn take_render_errors(&mut self) -> Vec<RenderError> {
        std::mem::take(&mut self.render_errors)
    }

    /// Marks `id` used in this pass. Only a rendered parent prunes, and
    /// only its own children, so a reused component's descendants need no
    /// mark: marking them all cost every pass the whole tree (L3-F30).
    fn mark_used(&mut self, id: ComponentId, generation: u64) {
        crate::perf::visit(1);
        if let Some(entry) = self.components.get_mut(&id) {
            entry.used_generation = generation;
        }
    }

    // -----------------------------------------------------------------
    // Environment
    // -----------------------------------------------------------------

    /// Sets `key` in this window's root environment. If the value changed,
    /// the components that read it re-render — and only they.
    pub fn set_environment<T: EnvValue>(&mut self, key: &EnvKey<T>, value: T) {
        let width = self.env_at(None, &crate::environment::keys::WINDOW_WIDTH);
        self.env_version += 1;
        if self.environment.set(key, value, self.env_version) {
            // Only a key a declaration resolves against changes a style,
            // and a width only past a breakpoint some style uses: anything
            // else costs the components that read it, not every style
            // (L3-F30).
            let restyles = self.restyles(key.name(), width);
            if restyles {
                self.outdate_styles();
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a render error is kept in `last_render_error`, which the host reads after the pass"
            )]
            let _ = self.render_pass(false);
            if restyles {
                self.reresolve_styles();
            }
        }
    }

    /// Whether the root environment's `name` changing — from window width
    /// `width`, for the width — can change how a declaration resolves.
    fn restyles(&self, name: &str, width: u32) -> bool {
        use std::ops::Bound::{Excluded, Included};
        if !STYLE_KEYS.contains(&name) {
            return false;
        }
        if name != crate::environment::keys::WINDOW_WIDTH.name() {
            return true;
        }
        let now = self.env_at(None, &crate::environment::keys::WINDOW_WIDTH);
        // A condition from width `b` on holds at `w` when `w >= b`: it
        // changes between two widths when the lower is below `b` and the
        // higher is not.
        let (low, high) = (width.min(now), width.max(now));
        self.breakpoints.range((Excluded(low), Included(high))).next().is_some()
    }

    /// Records `widths` as the breakpoints component `id`'s own nodes
    /// declare now, in place of those they declared before.
    fn set_breakpoints(&mut self, id: ComponentId, widths: Vec<u32>) {
        let before = if widths.is_empty() {
            self.own_breakpoints.remove(&id)
        } else {
            for width in &widths {
                *self.breakpoints.entry(*width).or_default() += 1;
            }
            self.own_breakpoints.insert(id, widths)
        };
        for width in before.into_iter().flatten() {
            if let std::collections::btree_map::Entry::Occupied(mut count) =
                self.breakpoints.entry(width)
            {
                *count.get_mut() -= 1;
                if *count.get() == 0 {
                    count.remove();
                }
            }
        }
    }

    /// Folds every node's declarations into its typed properties
    /// (`crate::style` resolve), against the theme and each node's
    /// environment — the environment of the component that rendered it.
    fn resolve_styles(&mut self) {
        let Some(mut root) = self.root_view.take() else { return };
        // Known per component as each renders, so a window styled without
        // declarations is not walked to find that out (L3-F30).
        if self.declaring.is_empty() {
            self.apply_command_states(&mut root);
            self.unresolved_root = None;
            self.root_view = Some(root);
            return;
        }
        let mut resolved = self.resolved_output(ComponentId::ROOT).unwrap_or_else(|| root.clone());
        self.apply_command_states(&mut root);
        self.apply_command_states(&mut resolved);
        // Kept whenever anything is styled: besides conditions, a length
        // in `rem` follows the text scale.
        self.unresolved_root = Some(root);
        self.root_view = Some(resolved);
    }

    /// Folds each disabled command's state into an assembled view, at the
    /// nodes bound to one alone, found by the paths the visibility walk
    /// recorded (most windows bind none, and then nothing is walked): the
    /// view is assembled from the components' own outputs, which carry no
    /// command state (L3-F30).
    fn apply_command_states(&self, root: &mut Node) {
        if self.binders.is_empty() || !self.commands.any_disabled() {
            return;
        }
        for (owner, bound) in &self.binders {
            for (command, path) in bound {
                crate::perf::visit(1);
                if self.is_command_disabled((*owner, *command))
                    && let Some(at) = node_at_mut(root, path)
                {
                    at.disable_for_command();
                }
            }
        }
    }

    /// Makes every component's resolved output stale. Before the render that an
    /// environment change asks for, not after it: a panic may end that render,
    /// and the next one then resolves what did not render, too.
    const fn outdate_styles(&mut self) {
        self.style_rev += 1;
    }

    /// Resolves the last render's output again where it is stale, after an
    /// environment change that may have re-rendered nothing (a scheme switch
    /// with no component reading the scheme still changes every `dark:` class).
    fn reresolve_styles(&mut self) {
        if self.declaring.is_empty() {
            return;
        }
        self.root_view = self
            .components
            .get(&ComponentId::ROOT)
            .and_then(|entry| entry.view.as_deref().cloned());
        self.resolve_styles();
    }

    /// `id`'s output with its declarations resolved: its cached copy while
    /// that is current, else its own nodes resolved against its
    /// environment with each child's resolved output in place of the
    /// child's — so the work is the component's own output, and a
    /// component that did not render costs nothing (L3-F30).
    fn resolved_output(&mut self, id: ComponentId) -> Option<Node> {
        self.resolve_output(id);
        let (rev, node, _) = self.components.get(&id)?.resolved.as_deref()?;
        (*rev == self.style_rev).then(|| node.clone())
    }

    /// Makes `id`'s cached resolved output current, after its children's.
    fn resolve_output(&mut self, id: ComponentId) {
        let Some(entry) = self.components.get(&id) else { return };
        crate::perf::visit(1);
        let current = entry.resolved.as_deref().is_some_and(|(rev, ..)| *rev == self.style_rev);
        if current || entry.view.is_none() {
            return;
        }
        let children = entry.children.values().copied().collect::<Vec<_>>();
        for child in &children {
            self.resolve_output(*child);
        }
        self.resolve_from_children(id, children);
    }

    /// Component `id`'s output resolved, with its children's resolved
    /// outputs, which are current, in the place of theirs.
    #[inline(never)]
    fn resolve_from_children(&mut self, id: ComponentId, children: Vec<ComponentId>) {
        let rev = self.style_rev;
        let Some(view) = self.components.get(&id).and_then(|entry| entry.view.as_deref()) else {
            return;
        };
        let mut below = HashMap::new();
        let mut styled = self.declaring.contains(&id);
        for child in children {
            let Some(entry) = self.components.get(&child) else { continue };
            let (Some(own), Some((_, _, child_styled))) =
                (entry.view.as_deref(), entry.resolved.as_deref())
            else {
                continue;
            };
            styled |= *child_styled;
            // A child that gives content of another one's as its own output
            // has the same root as that one, whose it is.
            // And content that came here another way is not the child's.
            let is_here = || {
                let found = find_subtree(view, own.id(), self.known_path(id, child));
                found.is_some_and(|(_, placed)| {
                    placed.is_set_since_given()
                        || placed.is_same_root(&own.root_alone().placed_as(placed))
                })
            };
            if self.is_from_within(own, child) || (!below.contains_key(&own.id()) && is_here()) {
                below.insert(own.id(), child);
            }
        }
        let mut resolved = view.clone();
        if styled {
            let env = self.style_env(Some(id));
            self.resolve_own(&mut resolved, &env, &mut below);
            // A child's output inside another child's (content handed to a
            // container), where the walk above stopped: that child's
            // resolved copy holds it as it was when that child rendered, so
            // this child's own resolved output replaces it.
            // One that is not found has nowhere to go: this component left it
            // out. The outer ones first, which hold others as they were.
            let mut handed = below
                .into_iter()
                .filter_map(|(root, child)| {
                    let (path, _) = find_subtree(view, root, self.known_path(id, child))?;
                    Some((path, child))
                })
                .collect::<Vec<_>>();
            handed.sort_unstable();
            for (path, child) in handed {
                let Some(fresh) = node_at(view, &path).and_then(|at| self.resolved_at(child, at))
                else {
                    continue;
                };
                // By its place, not by its root: the other child's output holds
                // it as it was handed, and it may have had another one then.
                if let Some(at) = node_at_mut(&mut resolved, &path) {
                    *at = fresh;
                }
            }
        }
        if let Some(entry) = self.components.get_mut(&id) {
            entry.resolved = Some(Box::new((rev, resolved, styled)));
        }
    }

    /// Resolves the nodes of one component's output that it authored,
    /// against `env`, and puts each child's resolved output where the
    /// child's output is (`below`: the children by the id of their root),
    /// taking each from `below` as it is placed.
    fn resolve_own(
        &self,
        node: &mut Node,
        env: &crate::node::ResolveEnv,
        below: &mut HashMap<NodeId, ComponentId>,
    ) {
        if let Some(child) = below.remove(&node.id()) {
            crate::perf::visit(1);
            if let Some(resolved) = self.resolved_at(child, node) {
                *node = resolved;
            }
            return;
        }
        crate::node::resolve_node(node, &self.theme, env);
        if node.child_nodes().is_empty() {
            return;
        }
        for child in node.child_nodes_mut() {
            self.resolve_own(child, env, below);
        }
    }

    /// `child`'s resolved output, as it is in its parent's where `placed` is
    /// its root: with what the parent set on that. A style it declares there
    /// is resolved with the node's own, against what those are: the
    /// environment of the component whose node it is.
    fn resolved_at(&self, child: ComponentId, placed: &Node) -> Option<Node> {
        let (_, resolved, _) = self.components.get(&child)?.resolved.as_deref()?;
        let mut resolved = resolved.clone();
        if !placed.is_set_since_given() {
            resolved.give(true, true);
            return Some(resolved.placed_as(placed));
        }
        let mut root = placed.root_alone();
        let owner = placed.id().owner().unwrap_or(ComponentId::ROOT);
        crate::node::resolve_node(&mut root, &self.theme, &self.style_env(Some(owner)));
        root.take_children_of(resolved);
        Some(root)
    }

    fn env_at<T: EnvValue>(&self, owner: Option<ComponentId>, key: &EnvKey<T>) -> T {
        let stored = match owner {
            Some(component) => self.stored_at(component, key.name()),
            None => self.environment.values.get(key.name()),
        };
        stored.and_then(Stored::get::<T>).unwrap_or_else(|| key.default_value())
    }

    fn style_env(&self, owner: Option<ComponentId>) -> crate::node::ResolveEnv {
        use crate::environment::keys;
        use rustnative_style::{Direction, Pointer, Scheme};
        let condition = rustnative_style::ConditionEnv {
            scheme: match self.env_at(owner, &keys::COLOR_SCHEME) {
                crate::environment::ColorScheme::Light => Scheme::Light,
                crate::environment::ColorScheme::Dark => Scheme::Dark,
            },
            width: self.env_at(owner, &keys::WINDOW_WIDTH),
            direction: match self.env_at(owner, &keys::LAYOUT_DIRECTION) {
                crate::layout::LayoutDirection::Ltr => Direction::Ltr,
                crate::layout::LayoutDirection::Rtl => Direction::Rtl,
            },
            reduced_motion: self.env_at(owner, &keys::REDUCED_MOTION)
                == crate::animation::MotionPreference::Reduced,
            pointer: match self.env_at(owner, &keys::POINTER) {
                crate::environment::PointerPrecision::Fine => Pointer::Fine,
                crate::environment::PointerPrecision::Coarse => Pointer::Coarse,
            },
        };
        let scale = f64::from(self.env_at(owner, &keys::TEXT_SCALE).get());
        crate::node::ResolveEnv { condition, rem_px: 16.0 * scale }
    }

    /// Copies every value of `environment` into this window's root
    /// environment — how a window opened later starts from what the
    /// application's other windows already have.
    pub(crate) fn inherit_environment(&mut self, environment: &Environment) {
        let mut changed = false;
        let mut restyles = false;
        for (name, stored) in &environment.values {
            self.env_version += 1;
            let mut stored = stored.clone();
            stored.version = self.env_version;
            self.environment.values.insert(name, stored);
            changed = true;
            restyles |= STYLE_KEYS.contains(name);
        }
        if changed {
            if restyles {
                self.outdate_styles();
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a render error is kept in `last_render_error`, which the host reads after the pass"
            )]
            let _ = self.render_pass(false);
            if restyles {
                self.reresolve_styles();
            }
        }
    }

    /// The nodes whose laid-out size some component reads — what a backend
    /// reports through [`Self::report_sizes`] after each layout.
    #[must_use]
    pub fn watched_nodes(&self) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> =
            self.size_reads.values().flatten().map(|(node, _)| *node).collect();
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    }

    /// Records laid-out sizes for watched nodes (`C22`: container-relative
    /// decisions from the constraints layout already has). A component that
    /// read a node's size classes re-renders only if a class changed — a
    /// one-pixel resize re-renders nobody. Returns whether anything
    /// re-rendered, in which case the backend lays out again.
    pub fn report_sizes(
        &mut self,
        sizes: impl IntoIterator<Item = (NodeId, crate::layout::Size)>,
    ) -> bool {
        for (node, size) in sizes {
            self.node_sizes.insert(node, size);
        }
        let mut stale = Vec::new();
        for (component, reads) in &self.size_reads {
            let changed = reads.iter().any(|(node, seen)| {
                self.node_sizes.get(node).is_some_and(|size| {
                    crate::environment::SizeClasses::of(size.width, size.height) != *seen
                })
            });
            if changed {
                stale.push(*component);
            }
        }
        if stale.is_empty() {
            return false;
        }
        for component in stale {
            self.mark_dirty(component, RenderCause::Environment("rustnative.container-size"));
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in `last_render_error`, which the host reads after the pass"
        )]
        let _ = self.render_pass(false);
        true
    }

    pub(crate) fn read_container_classes(
        &mut self,
        owner: ComponentId,
        local: NodeId,
    ) -> Option<crate::environment::SizeClasses> {
        let node = if owner == ComponentId::ROOT { local } else { NodeId::scoped(owner, local) };
        let size = self.node_sizes.get(&node).copied();
        let classes = size.map_or_else(crate::environment::SizeClasses::default, |size| {
            crate::environment::SizeClasses::of(size.width, size.height)
        });
        self.size_reads.entry(owner).or_default().push((node, classes));
        size.map(|_| classes)
    }

    /// The commands declared in this window's last render.
    #[must_use]
    pub fn commands(&self) -> &crate::command::CommandRegistry {
        &self.commands
    }

    pub(crate) fn declare_command(&mut self, owner: ComponentId, command: crate::command::Command) {
        self.commands.declare(owner, command);
    }

    pub(crate) fn bind_shortcut(
        &mut self,
        owner: ComponentId,
        command: crate::command::CommandId,
        shortcut: Shortcut,
    ) {
        self.commands.bind(owner, command, shortcut);
    }

    /// The focus chain for `focused`: the component owning that node, then
    /// its ancestors — the order commands are routed in.
    #[must_use]
    pub fn focus_chain(&self, focused: Option<NodeId>) -> Vec<ComponentId> {
        let owner = focused.and_then(|node| self.node_owners.get(&node)).map(|(owner, _)| *owner);
        self.chain_from(owner)
    }

    /// `owner`, then its ancestors.
    fn chain_from(&self, owner: Option<ComponentId>) -> Vec<ComponentId> {
        std::iter::successors(owner, |owner| self.parents.get(owner).copied()).collect()
    }

    /// Whether a control bound so is disabled with its command: by the
    /// declaration that using it would invoke ([`Self::invoke_command`]), and
    /// not by that of another component that declares the same command.
    fn is_command_disabled(&self, (owner, command): Bound) -> bool {
        self.commands
            .state(command, &self.chain_from(Some(owner)))
            .is_some_and(|command| !command.is_enabled())
    }

    /// For each declaration that a control of a command `of` says invokes,
    /// whether one of those controls could be used now. Asked of the controls
    /// alone, which the visibility walk recorded: the tree is not walked.
    fn usable_controls(
        &self,
        of: impl Fn(crate::command::CommandId) -> bool,
    ) -> HashMap<Bound, bool> {
        let mut found = HashMap::new();
        for (owner, bound) in &self.binders {
            let mut bound = bound.iter().filter(|(id, _)| of(*id)).peekable();
            if bound.peek().is_none() {
                continue;
            }
            let chain = self.chain_from(Some(*owner));
            for (id, path) in bound {
                if let Some((declarer, _)) = self.commands.resolve(*id, &chain) {
                    let usable = found.entry((declarer, *id)).or_insert(false);
                    *usable = *usable || self.is_usable(path);
                }
            }
        }
        found
    }

    /// Whether [`Self::dispatch`] would let a person use the node at `path`:
    /// neither it nor a container of it is disabled or hidden. Read before
    /// styles are resolved, as there: a style that hides a node is decided
    /// where it is shown, and says nothing about what may be done.
    fn is_usable(&self, path: &[usize]) -> bool {
        self.is_clear(path, |at| at.is_disabled() || at.is_hidden())
    }

    /// Whether there is a node at `path`, and neither it nor a container of it
    /// is `stopped`.
    fn is_clear(&self, path: &[usize], stopped: impl Fn(&Node) -> bool) -> bool {
        let mut node = self.unresolved_root.as_ref().or(self.root_view.as_ref());
        let mut path = path.iter();
        while let Some(at) = node {
            crate::perf::visit(1);
            if stopped(at) {
                return false;
            }
            let Some(index) = path.next() else { return true };
            node = at.child_nodes().get(*index);
        }
        false
    }

    /// Invokes command `id` as the focus chain from `focused` routes it,
    /// delivering [`Event::Command`] to the declaring component. Returns
    /// whether a declaration was found and enabled.
    pub fn invoke_command(
        &mut self,
        id: crate::command::CommandId,
        focused: Option<NodeId>,
    ) -> bool {
        self.deliver_to_command(id, focused, &Event::Command { id })
    }

    /// Delivers `event` to the component command `id` routes to from
    /// `focused`, as [`Self::invoke_command`] delivers the command itself —
    /// how a host's progress toward invoking it (a predictive back gesture)
    /// reaches the component that will handle it. Returns whether an
    /// enabled declaration was found.
    pub fn deliver_to_command(
        &mut self,
        id: crate::command::CommandId,
        focused: Option<NodeId>,
        event: &Event,
    ) -> bool {
        let chain = self.focus_chain(focused);
        let Some((owner, command)) = self.commands.resolve(id, &chain) else {
            return false;
        };
        if !command.is_enabled() {
            return false;
        }
        self.deliver_to(owner, event);
        true
    }

    /// Delivers `event` to `owner`, which declares the command it is about or
    /// shows the dialog whose key it is, and renders what that changed.
    fn deliver_to(&mut self, owner: ComponentId, event: &Event) {
        self.update_component(owner, event);
        let tracked = self.drain_messages();
        self.render_after(tracked);
    }

    /// Where the dialog on top is: of those that are shown, the last in tree
    /// order, which is over what comes before it, also what it is in.
    fn dialog_on_top(&self) -> Option<&[usize]> {
        let dialogs = self.dialogs.values().flatten().map(Vec::as_slice);
        dialogs.filter(|path| self.is_clear(path, Node::is_hidden)).max()
    }

    /// Whether `node` is, or is in, the dialog at `dialog`.
    fn is_within(&self, node: NodeId, dialog: &[usize]) -> bool {
        let dialog = self.root_view.as_ref().and_then(|view| node_at(view, dialog));
        dialog.is_some_and(|dialog| path_to(dialog, node).is_some())
    }

    /// Whether `component` is, or is in, the dialog at `dialog`.
    fn is_in(&self, component: ComponentId, dialog: Option<&[usize]>) -> bool {
        let place = self.above_of(component).zip(dialog);
        place.is_some_and(|(place, dialog)| place.path.starts_with(dialog))
    }

    /// Whether `component` is that dialog itself.
    fn is_at(&self, component: ComponentId, dialog: Option<&[usize]>) -> bool {
        let place = self.above_of(component).zip(dialog);
        place.is_some_and(|(place, dialog)| place.path == dialog)
    }

    /// Whether `component` is in a dialog that is not the one `on_top`: under
    /// it, or hidden. What gives a key there gives it to nothing.
    fn is_under(&self, component: ComponentId, on_top: Option<&[usize]>) -> bool {
        let dialogs = self.dialogs.values().flatten().map(Vec::as_slice);
        let around = dialogs.filter(|dialog| self.is_in(component, Some(dialog)));
        around.max().is_some_and(|innermost| Some(innermost) != on_top)
    }

    /// The dialog on top, where `shortcut` is one of the two that a layer
    /// answers alone: Enter and Escape.
    fn layer_of(&self, shortcut: Shortcut) -> Option<&[usize]> {
        let none = crate::event::KeyModifiers::default();
        let escape = Shortcut::new(crate::event::KeyCode::Escape, none);
        [Shortcut::ENTER, escape].contains(&shortcut).then(|| self.dialog_on_top())?
    }

    /// Whether what `component` gives or declares for command `id` is a part
    /// of `layer`: the component is in it, or has a control of the command
    /// there, or it shows the dialog itself and has no control of the command.
    fn is_of(
        &self,
        component: ComponentId,
        id: crate::command::CommandId,
        layer: Option<&[usize]>,
    ) -> bool {
        let Some(layer) = layer else { return true };
        let own = || {
            let shows = self.dialogs.get(&component);
            // Its own, and those of what it gave another component to show:
            // of a command that is its own, or that both have from above.
            let declarer = |chain: &[ComponentId]| Some(self.commands.resolve(id, chain)?.0);
            let given = declarer(&self.chain_from(Some(component)));
            let whose = |owner: ComponentId| {
                let chain = self.chain_from(Some(owner));
                let invokes = declarer(&chain);
                let same = invokes.is_some() && invokes == given && chain.contains(&component);
                owner == component || invokes == Some(component) || same
            };
            let controls = self.binders.iter().filter_map(|(owner, bound)| {
                let mut bound = bound.iter().filter(|(of, _)| *of == id).peekable();
                (bound.peek().is_some() && whose(*owner)).then_some(bound)
            });
            let mut controls = controls.flatten().peekable();
            if controls.peek().is_some() {
                return controls.any(|(_, path)| path.starts_with(layer));
            }
            shows.is_some_and(|dialogs| dialogs.iter().any(|dialog| dialog == layer))
        };
        self.is_in(component, Some(layer)) || own()
    }

    /// Says in a development run, once, that a key does nothing as nobody
    /// declares the command that `binders` give it.
    fn say_undeclared(
        &mut self,
        binders: &[ComponentId],
        key: crate::event::KeyCode,
        modifiers: crate::event::KeyModifiers,
    ) {
        let undeclared = binders.iter().find_map(|binder| {
            let bound = self.commands.bound_by(*binder).iter();
            let mut pressed = bound.filter(|(_, shortcut)| shortcut.matches(key, modifiers));
            let (id, shortcut) =
                pressed.find(|(id, _)| self.commands.resolve(*id, &[]).is_none())?;
            Some((id.name(), shortcut.label(), self.paths.get(binder).cloned().unwrap_or_default()))
        });
        if let Some((command, label, path)) = undeclared {
            self.log_once(format!(
                "rustnative-core: {label} does nothing: `{path}` gives it to the command \
                 `{command}`, which no component declares"
            ));
        }
    }

    /// Who declares command `id` as a key `binder` gives it invokes it, if
    /// the declaration is enabled and `offered`, and one of the binder's own
    /// controls of the command could be used, where it has any.
    fn bound_declarer(
        &self,
        binder: ComponentId,
        id: crate::command::CommandId,
        offered: impl Fn(ComponentId) -> bool,
    ) -> Option<ComponentId> {
        let (declarer, command) = self.commands.resolve(id, &self.chain_from(Some(binder)))?;
        let own = self.binders.get(&binder).into_iter().flatten().filter(|(of, _)| *of == id);
        let own = own.map(|(_, path)| self.is_usable(path)).max();
        let usable = command.is_enabled() && own != Some(false) && offered(declarer);
        usable.then_some(declarer)
    }

    /// The components that give a command they do not declare a key, in tree
    /// order.
    fn shortcut_binders(&self) -> Vec<ComponentId> {
        let mut binders = self.commands.binders().collect::<Vec<_>>();
        binders.sort_by_cached_key(|owner| {
            let above = self.above_of(*owner);
            (place_of(*owner, above, &self.components, &self.parents, &self.paths), *owner)
        });
        binders
    }

    /// Invokes the command whose shortcut is `key` with `modifiers`, if an
    /// enabled one is declared and one of its controls could be used now, or
    /// none shows it (see [`crate::command`]). Returns whether the key is
    /// taken: one was invoked, or the dialog on top gives the key to one that
    /// is disabled.
    pub fn handle_shortcut(
        &mut self,
        key: crate::event::KeyCode,
        modifiers: crate::event::KeyModifiers,
        focused: Option<NodeId>,
    ) -> bool {
        self.handle_shortcut_in(key, modifiers, focused, KeyWindow::default())
    }

    /// [`Self::handle_shortcut`] for a press that the host repeats, as the
    /// key is held down. A key that a component gives a command it does not
    /// declare, as a dialog does, is one answer: held on, it goes nowhere. So
    /// are Enter and Space, with or without modifiers, whoever has them: what
    /// they do may be to send or to delete.
    pub fn repeat_shortcut(
        &mut self,
        key: crate::event::KeyCode,
        modifiers: crate::event::KeyModifiers,
        focused: Option<NodeId>,
    ) -> bool {
        let window = KeyWindow { repeated: true, ..KeyWindow::default() };
        self.handle_shortcut_in(key, modifiers, focused, window)
    }

    /// [`Self::handle_shortcut`] in `window`.
    pub(crate) fn handle_shortcut_in(
        &mut self,
        key: crate::event::KeyCode,
        modifiers: crate::event::KeyModifiers,
        focused: Option<NodeId>,
        window: KeyWindow<'_>,
    ) -> bool {
        let KeyWindow { menu, covered, repeated } = window;
        let chain = self.focus_chain(focused);
        let shortcut = Shortcut::new(key, modifiers);
        let layer = self.layer_of(shortcut);
        let usable = |declarer, id| {
            let nodes = self.usable_controls(|of| of == id).get(&(declarer, id)).copied();
            let items = menu.and_then(|menu| menu.offers(id));
            nodes.max(items).is_none_or(|usable| usable && !covered)
        };
        // A command that a dialog's button invokes is most often declared
        // under it; a key of its own is a part of where it is declared.
        let offered = |declarer, id| self.is_of(declarer, id, layer) && usable(declarer, id);
        let top = self.dialog_on_top();
        // What the key a binder gives does: `None`, if that is nothing.
        let own = |found| (None, Some(found));
        let bound = |binder: &ComponentId| {
            let given = self.commands.bound_by(*binder).iter();
            let given = given.filter(|(_, shortcut)| shortcut.matches(key, modifiers));
            if self.is_under(*binder, top) {
                return None;
            }
            let mut given = given.filter(|(id, _)| self.is_of(*binder, *id, layer));
            let answer = given.clone().find_map(|(id, _)| {
                let declarer = self.bound_declarer(*binder, *id, |of| usable(of, *id))?;
                Some((declarer, *id))
            });
            // What is under a dialog does not get the key of a button that
            // cannot be used now.
            let dead = answer.is_none()
                && self.is_at(*binder, top)
                && given.any(|(id, _)| self.commands.resolve(*id, &[]).is_some());
            (answer.is_some() || dead).then_some((Some(*binder), answer))
        };
        let binders = self.shortcut_binders();
        let direct = self.commands.for_shortcut(key, modifiers, &chain, offered);
        // The nearer the focus the first, a declaration before a binding of
        // the same component; then what is outside the focus chain. But the
        // dialog on top comes before all that is not in it.
        let nearer = direct
            .and_then(|(declarer, _)| chain.iter().position(|owner| *owner == declarer))
            .unwrap_or(chain.len());
        let inside = chain.iter().take_while(|owner| self.is_in(**owner, top)).count();
        let found = chain[..nearer.min(inside)]
            .iter()
            .find_map(&bound)
            .or_else(|| direct.filter(|_| nearer < inside).map(own))
            .or_else(|| binders.iter().filter(|binder| self.is_at(**binder, top)).find_map(&bound))
            .or_else(|| chain[..nearer].iter().find_map(&bound))
            .or_else(|| direct.map(own))
            .or_else(|| binders.iter().find_map(&bound));
        if let Some((Some(binder), _)) = found {
            // The control the person is at does what Enter does there, once
            // for each press if it is a button: in the dialog on top, also one
            // that it was given to show.
            let enter = shortcut == Shortcut::ENTER;
            let around = match (self.root_view.as_ref(), top) {
                (Some(view), Some(dialog)) if self.is_at(binder, top) => node_at(view, dialog),
                (view, _) => view.filter(|_| chain.contains(&binder)),
            };
            let at = around.zip(focused.filter(|_| enter));
            if let Some(once) = at.and_then(|(around, id)| enter_of(around, id)) {
                return once && repeated;
            }
            if repeated {
                return true;
            }
        }
        let Some((_, answer)) = found else {
            // The dialog on top leaves it to what has the focus in it. What is
            // under it does not get it: the component that shows the dialog
            // hears of it, once for each press, as of a key at no node.
            let under =
                layer.filter(|layer| focused.is_none_or(|focused| !self.is_within(focused, layer)));
            let kept = under.is_some();
            let shows = under.and_then(|layer| {
                let mut dialogs = self.dialogs.iter();
                dialogs.find(|(_, paths)| paths.iter().any(|path| path == layer))
            });
            let shows = shows.map(|(owner, _)| *owner).filter(|_| !repeated);
            if crate::dev::is_dev() {
                self.say_undeclared(&binders, key, modifiers);
            }
            if let Some(owner) = shows {
                self.deliver_to(owner, &Event::key_down(None, key, modifiers));
            }
            return kept;
        };
        if repeated && matches!(key, crate::event::KeyCode::Enter | crate::event::KeyCode::Space) {
            return true;
        }
        if let Some((declarer, id)) = answer {
            self.deliver_to(declarer, &Event::Command { id });
        }
        true
    }

    /// The keys that components give commands they do not declare, as a
    /// dialog does ([`crate::ComponentContext::bind_shortcut`]), and that a
    /// press now goes to: one that is held on ([`Self::repeat_shortcut`]), and
    /// Enter at a control that answers it, do not. [`Self::shortcuts`] has
    /// those of them that invoke a command now.
    #[must_use]
    pub fn given_shortcuts(&self) -> Vec<Shortcut> {
        let mut shortcuts = Vec::new();
        let top = self.dialog_on_top();
        for binder in self.shortcut_binders() {
            if self.is_under(binder, top) {
                continue;
            }
            for (id, shortcut) in self.commands.bound_by(binder) {
                let invokes = || self.bound_declarer(binder, *id, |_| true).is_some();
                let declared = self.commands.resolve(*id, &[]).is_some();
                if declared
                    && self.is_of(binder, *id, self.layer_of(*shortcut))
                    && !shortcuts.contains(shortcut)
                    && (self.is_at(binder, top) || invokes())
                {
                    shortcuts.push(*shortcut);
                }
            }
        }
        shortcuts
    }

    /// The shortcuts a key press can invoke now, each once: with the focus in
    /// the right place, where several components declare one. For a host that
    /// has to know them before a key is pressed.
    #[must_use]
    pub fn shortcuts(&self) -> Vec<Shortcut> {
        let usable = self.usable_controls(|_| true);
        let offered = |declarer, id| usable.get(&(declarer, id)).is_none_or(|usable| *usable);
        let top = self.dialog_on_top();
        let binders = self.shortcut_binders();
        let binders = binders.iter().copied().filter(|binder| !self.is_under(*binder, top));
        let given = binders.flat_map(|binder| {
            self.commands.bound_by(binder).iter().map(move |(id, shortcut)| {
                let answers = self.bound_declarer(binder, *id, |declarer| offered(declarer, *id));
                (binder, *id, *shortcut, answers.is_some())
            })
        });
        let given = given.collect::<Vec<_>>();
        // A key the dialog on top gives to what cannot be used now does
        // nothing, but where something in the dialog takes it.
        let dead = |shortcut: Shortcut| {
            given.iter().any(|(binder, id, given, answers)| {
                *given == shortcut
                    && !answers
                    && self.is_at(*binder, top)
                    && self.commands.resolve(*id, &[]).is_some()
            })
        };
        let reached =
            |owner: ComponentId, shortcut: Shortcut| self.is_in(owner, top) || !dead(shortcut);
        let declared = self.commands.declarations().filter_map(|(declarer, command)| {
            let answers = command.is_enabled() && offered(declarer, command.id());
            let shortcut = command.shortcut_key().filter(|_| answers)?;
            let layer = self.layer_of(shortcut);
            (self.is_of(declarer, command.id(), layer) && reached(declarer, shortcut))
                .then_some(shortcut)
        });
        let bound = given.iter().filter_map(|(binder, id, shortcut, answers)| {
            let of = self.is_of(*binder, *id, self.layer_of(*shortcut));
            (*answers && of && reached(*binder, *shortcut)).then_some(*shortcut)
        });
        let mut shortcuts = Vec::new();
        for shortcut in declared.chain(bound) {
            if !shortcuts.contains(&shortcut) {
                shortcuts.push(shortcut);
            }
        }
        shortcuts
    }

    /// The value of `key` in this window's root environment.
    #[must_use]
    pub fn environment<T: EnvValue>(&self, key: &EnvKey<T>) -> T {
        self.environment.get(key)
    }

    /// The whole root environment.
    #[must_use]
    pub fn root_environment(&self) -> &Environment {
        &self.environment
    }

    fn stored_at(&self, id: ComponentId, name: &str) -> Option<&Stored> {
        let mut current = self.parents.get(&id).copied();
        while let Some(ancestor) = current {
            // One that renders has not provided all yet. What it did the last time
            // is nearer to what it will than what is above it: read then, that
            // would be another value each time it renders.
            let provided = [&self.provided, &self.provided_previous];
            let mut provided = provided.into_iter().filter_map(|all| all.get(&ancestor));
            if let Some(stored) = provided.find_map(|env| env.values.get(name)) {
                return Some(stored);
            }
            current = self.parents.get(&ancestor).copied();
        }
        self.environment.values.get(name)
    }

    fn env_version_at(&self, id: ComponentId, name: &str) -> u64 {
        self.stored_at(id, name).map_or(0, |stored| stored.version)
    }

    pub(crate) fn read_env<T: EnvValue>(&mut self, id: ComponentId, key: &EnvKey<T>) -> T {
        self.read_provided_env(id, key).unwrap_or_else(|| key.default_value())
    }

    pub(crate) fn read_provided_env<T: EnvValue>(
        &mut self,
        id: ComponentId,
        key: &EnvKey<T>,
    ) -> Option<T> {
        let (value, version) = match self.stored_at(id, key.name()) {
            Some(stored) => (stored.get::<T>(), stored.version),
            None => (None, 0),
        };
        self.env_seen.entry(id).or_default().insert(key.name(), version);
        value
    }

    pub(crate) fn provide_env<T: EnvValue>(&mut self, id: ComponentId, key: &EnvKey<T>, value: T) {
        let previous = self
            .provided_previous
            .get(&id)
            .and_then(|env| env.values.get(key.name()))
            .filter(|stored| stored.same_as(&value))
            .map(|stored| stored.version);
        let version = previous.unwrap_or_else(|| {
            self.env_version += 1;
            self.env_version
        });
        self.provided.entry(id).or_default().values.insert(key.name(), Stored::new(version, value));
    }

    pub(crate) fn publish<T: Preference>(
        &mut self,
        id: ComponentId,
        key: &PreferenceKey<T>,
        value: T,
    ) {
        let previous = self
            .published_previous
            .get(&id)
            .and_then(|values| values.get(key.name()))
            .filter(|stored| stored.same_as(&value))
            .map(|stored| stored.version);
        let version = previous.unwrap_or_else(|| {
            self.env_version += 1;
            self.env_version
        });
        self.published.entry(id).or_default().insert(key.name(), Stored::new(version, value));
    }

    /// Every descendant of `id` that published `name`, with the version,
    /// in a stable order.
    fn publishers(&self, id: ComponentId, name: &str) -> Vec<(ComponentId, u64)> {
        let mut out = Vec::new();
        // While `id` itself renders, its entry is out of the map; its
        // children as of the start of that render are in `pending_children`.
        let mut stack: Vec<ComponentId> = self
            .components
            .get(&id)
            .map(|entry| entry.children.values().copied().collect())
            .or_else(|| {
                self.pending_children.get(&id).map(|children| children.values().copied().collect())
            })
            .unwrap_or_default();
        stack.sort_unstable_by(|a, b| b.cmp(a));
        while let Some(current) = stack.pop() {
            if let Some(stored) = self.published.get(&current).and_then(|values| values.get(name)) {
                out.push((current, stored.version));
            }
            if let Some(entry) = self.components.get(&current) {
                let mut children: Vec<_> = entry.children.values().copied().collect();
                children.sort_unstable_by(|a, b| b.cmp(a));
                stack.extend(children);
            }
        }
        out
    }

    pub(crate) fn read_preference<T: Preference>(
        &mut self,
        id: ComponentId,
        key: &PreferenceKey<T>,
    ) -> Option<T> {
        let publishers = self.publishers(id, key.name());
        let value = publishers
            .iter()
            .filter_map(|(publisher, _)| {
                self.published
                    .get(publisher)
                    .and_then(|values| values.get(key.name()))
                    .and_then(Stored::get::<T>)
            })
            .reduce(T::reduce);
        self.preferences_seen.entry(id).or_default().insert(key.name(), publishers);
        value
    }

    /// The first [`RenderError`] detected during the most recent
    /// [`Self::render`] call (via any path that triggers one — `dispatch`,
    /// `pump_tasks`, or an explicit `render` call), or `None` if that render
    /// completed without one.
    #[must_use]
    pub fn last_render_error(&self) -> Option<&RenderError> {
        self.last_render_error.as_ref()
    }

    /// Returns the current rendered tree.
    ///
    /// # Panics
    ///
    /// Panics if called before the first render. In practice this cannot
    /// happen through the public API: every constructor (`new`,
    /// `with_services`, `with_services_and_theme`) performs an initial
    /// render before returning.
    #[must_use]
    #[allow(
        clippy::expect_used,
        reason = "an invariant this runtime itself just established, not a condition an application can \
    /// trigger — see `crate::component::RenderError` for the line this crate draws between \
    /// the two"
    )]
    pub fn view(&self) -> Node {
        self.root_view.clone().expect("component tree must be rendered before its view is read")
    }

    /// Whether `id` names a node of the last render that a secret is typed in
    /// ([`Node::masked`]).
    pub(crate) fn is_masked(&self, id: NodeId) -> bool {
        let mut masked = false;
        if let Some(view) = &self.root_view {
            view.visit(&mut |node, _, _| masked |= node.id() == id && node.is_masked());
        }
        masked
    }

    /// Whether `id` is a native field that reports its text as it changes.
    pub(crate) fn is_text_field(&self, id: NodeId) -> bool {
        self.node(id).is_some_and(|node| match node {
            Node::TextInput(_) => true,
            Node::Control(node) => {
                matches!(node.control(), crate::control::Control::MultilineText { .. })
            }
            _ => false,
        })
    }

    /// Whether `id` is something a person presses, by its role: the space bar
    /// there is no text. Anything else may be typed in, a container that
    /// takes raw text included.
    pub(crate) fn is_pressed(&self, id: NodeId) -> bool {
        use crate::semantics::AccessibilityRole as Role;
        self.node(id).is_some_and(|node| {
            !node.is_text_control()
                && matches!(
                    node.accessibility().role(),
                    Role::Button
                        | Role::CheckBox
                        | Role::RadioButton
                        | Role::ComboBox
                        | Role::Link
                        | Role::ListItem
                        | Role::MenuItem
                        | Role::Tab
                        | Role::TabList
                        | Role::TreeItem
                )
        })
    }

    /// The last render's output *before* its declarations were folded into
    /// typed properties: what [`Self::view`] was resolved from.
    ///
    /// A host whose own style engine evaluates the declarations' conditions
    /// — a browser, which applies `md:` and `dark:` as media queries and
    /// `hover:` as a pseudo-class — realizes this instead, so a condition is
    /// decided where it can change (the person's window, their colour
    /// scheme) rather than frozen at the environment the tree rendered in.
    /// When nothing in the tree is styled by declarations, the two are the
    /// same tree.
    #[must_use]
    pub fn unresolved_view(&self) -> Node {
        self.unresolved_root.clone().unwrap_or_else(|| self.view())
    }

    /// Routes `event` to its owning component, re-rendering if it (or any
    /// message it caused to be sent) changed component state. Returns
    /// whether the event was delivered to a component.
    ///
    /// A person's input at a node that is disabled or hidden (itself, or
    /// through a container) is refused here, for every backend and wire
    /// alike; news about such a node (focus leaving it, an animation
    /// ending) still arrives.
    ///
    /// So is a click, or an action of assistive technology, at a node that the
    /// window does not show: of a component that is asked for and left out. Its
    /// commands still count, as they are its own and not the button's.
    ///
    /// Input-method composition is made whole here, for every host alike
    /// ([`crate::Composition`]'s contract): one event may reach components as
    /// several, or as none.
    pub fn dispatch(&mut self, event: Event) -> bool {
        let mut handled = false;
        for event in self.follow_composition(event) {
            handled |= self.deliver_event(event);
        }
        handled
    }

    /// Delivers one event [`Self::follow_composition`] gave.
    pub(crate) fn deliver_event(&mut self, event: Event) -> bool {
        if !self.composition_holds(&event) {
            return false;
        }
        let routed = event.target().map(|target| self.route(target));
        if let Some(Some((_, global, _))) = routed {
            if self.is_refused(&event, global) {
                self.say_refused(global, &event);
                return false;
            }
            let refuses = |node: &Node| {
                changes_value(&event, node.accessibility().role()) && self.is_read_only(node)
            };
            if self.node(global).is_some_and(refuses) {
                return false;
            }
        }
        // A node bound to a command invokes it when activated.
        if let Event::Click { target } = &event
            && let Some(command) = self.node(*target).and_then(Node::command)
        {
            return self.invoke_command(command, Some(*target));
        }
        let (owner, event) = match routed {
            Some(Some((owner, _, local))) => (owner, event.with_local_target(Some(local))),
            // Targeted native events for removed objects are stale. They
            // must never be repurposed as root-component events.
            Some(None) => match self.left_as_it_went(&event) {
                Some((owner, local)) => (owner, event.with_local_target(Some(local))),
                None => return false,
            },
            None => (ComponentId::ROOT, event),
        };

        let handled = self.update_component(owner, &event);

        // Child callbacks are transient runtime messages. They must be
        // delivered before the next declarative render so the render
        // observes the parent's updated state in the same event
        // transaction.
        let had_messages = !self.message_sink.borrow().is_empty();
        let tracked = self.drain_messages();

        if handled || had_messages {
            self.render_after(tracked);
        }

        handled || had_messages
    }

    /// In a development run, says that `event` was refused at the node `global`,
    /// which is disabled, hidden or not shown: the first time for each node. What was typed
    /// or chosen stays out of the line.
    fn say_refused(&mut self, global: NodeId, event: &Event) {
        if !crate::dev::is_dev() || !self.refused_at.insert(global) {
            return;
        }
        let node = global.local_key().unwrap_or_else(|| crate::wire::key_of(global));
        crate::log::error(&format!(
            "rustnative-core: {} at `{node}` reached nobody: the node, or what it lies in, is \
             disabled or hidden, or the window does not show it (said once for each node)",
            crate::inspect::event_name(event)
        ));
    }

    /// The owner of the node `target` names (its global id, or a local key
    /// exactly one component uses), with the node's global and local ids.
    fn route(&self, target: NodeId) -> Option<(ComponentId, NodeId, NodeId)> {
        if let Some(&(owner, local)) = self.node_owners.get(&target) {
            return Some((owner, target, local));
        }
        match self.local_node_owners.get(&target)?.as_slice() {
            [(owner, global)] => Some((*owner, *global, target)),
            _ => None,
        }
    }

    /// Component `id`'s output as it is in the window's view: with what its
    /// parent set on its root, and with content handed to it as its giver
    /// last rendered it. Its own where it is nowhere there.
    fn placed_output(&self, id: ComponentId) -> Option<&Node> {
        self.output_at(id, self.above_of(id))
    }

    /// [`Self::placed_output`] of a component that sits where `above` says.
    fn output_at(&self, id: ComponentId, above: Option<&Above>) -> Option<&Node> {
        let own = self.components.get(&id)?.view.as_deref()?;
        Some(self.standing_at(own, above).unwrap_or(own))
    }

    /// What stands in the window where `above` says, if that is `own`, a
    /// component's output.
    fn standing_at(&self, own: &Node, above: Option<&Above>) -> Option<&Node> {
        let window = self.components.get(&ComponentId::ROOT)?.view.as_deref()?;
        node_at(window, &above?.path).filter(|placed| placed.id() == own.id())
    }

    /// Where component `id`'s output sits, as recorded the last time. One that
    /// gives content it was handed as its own output, authoring no node, sits
    /// where that content's component does: content is another component's
    /// output, whole, and a plain node handed with it is of who returns it.
    fn above_of(&self, id: ComponentId) -> Option<&Above> {
        placed_at(id, &self.above, &self.components, &self.node_owners)
    }

    /// Where component `id`'s output was just put into its parent's, read from
    /// the window's view: one that gave handed content as its own output until
    /// now has a node of its own that no walk has seen yet.
    fn above_where_spliced(&self, id: ComponentId) -> Option<Above> {
        let own = self.components.get(&id)?.view.as_deref()?;
        let mut node = self.components.get(&ComponentId::ROOT)?.view.as_deref()?;
        let mut above = Above::default();
        above.path.clone_from(&self.above_of(*self.parents.get(&id)?)?.path);
        above.path.extend(self.placements.get(&id)?);
        for index in &above.path {
            crate::perf::visit(1);
            above.hidden |= node.is_hidden();
            above.inert |= node.is_hidden() || node.is_disabled();
            if let Some(command) = node.command() {
                let owner = self.node_owners.get(&node.id()).map(|(owner, _)| *owner);
                above.commands.push((owner.unwrap_or(ComponentId::ROOT), command));
            }
            node = node.child_nodes().get(*index)?;
        }
        (node.id() == own.id()).then_some(above)
    }

    /// The rendered node `global`, looked up in its owning component's
    /// output rather than in the tree.
    fn node(&self, global: NodeId) -> Option<&Node> {
        let mut node = self
            .node_owners
            .get(&global)
            .and_then(|(owner, _)| self.placed_output(*owner))
            .or(self.root_view.as_ref())?;
        for index in path_to(node, global)? {
            node = &node.child_nodes()[index];
        }
        Some(node)
    }

    /// Whether `event`, something a person does at the node `global`, is not taken
    /// there: that is inert, or it is a press, and the window does not show the node.
    /// Only a press is asked that. The last text of a field, a last value and the end
    /// of a press that had begun were done before the node went, and come after it.
    fn is_refused(&self, event: &Event, global: NodeId) -> bool {
        let is_press = matches!(event, Event::Click { .. } | Event::AccessibilityAction { .. });
        acts_on_target(event) && (self.is_inert(global) || (is_press && !self.is_in_window(global)))
    }

    /// Whether the window shows the node `global`, which is not inert. So it is in
    /// its component's output, and there is nothing to look for where that output
    /// stands in the window. Else it may have been taken out of it, and somebody
    /// shows it alone: only then the window is searched.
    fn is_in_window(&self, global: NodeId) -> bool {
        let stands = self.node_owners.get(&global).is_some_and(|(owner, _)| {
            let own = self.components.get(owner).and_then(|entry| entry.view.as_deref());
            own.is_some_and(|own| self.standing_at(own, self.above_of(*owner)).is_some())
        });
        let in_window = |root| path_to(root, global).is_some();
        stands || self.root_view.as_ref().is_some_and(in_window)
    }

    /// Whether the rendered node `global` is disabled or hidden, itself or
    /// through a container, or is not in the rendered view at all (refused
    /// too: input for a node a person cannot see is never theirs).
    ///
    /// The component that made it is asked too, whatever is in the window: its
    /// output there may be older than its last one, where somebody took it out of
    /// another output and has not rendered since.
    fn is_inert(&self, global: NodeId) -> bool {
        // Searched in the owning component's own output, from what sits
        // above it, rather than from the root: an event costs its target's
        // component, not the tree (L3-F30). A command's disabled state is
        // folded in here as the render folds it into the assembled view.
        let disabled_command = |node: &Node| {
            node.command().is_some_and(|id| {
                let owner = self.node_owners.get(&node.id()).map(|(owner, _)| *owner);
                self.is_command_disabled((owner.unwrap_or(ComponentId::ROOT), id))
            })
        };
        let stops = |node: &Node| node.is_disabled() || node.is_hidden() || disabled_command(node);
        let start = self.node_owners.get(&global).and_then(|(owner, _)| {
            let view = self.placed_output(*owner)?;
            let above = self.above.get(owner).is_some_and(|above| {
                above.inert || above.commands.iter().any(|bound| self.is_command_disabled(*bound))
            });
            Some((view, above))
        });
        let (view, above) = match start {
            Some(found) => found,
            None => match &self.root_view {
                Some(root) => (root, false),
                None => return true,
            },
        };
        let Some(path) = path_to(view, global) else { return true };
        if above || nodes_along(view, &path).any(stops) {
            return true;
        }
        self.as_made(global, view, path).is_some_and(|(own, path)| {
            view.is_stopped_by(own, disabled_command) || nodes_along(own, &path).skip(1).any(stops)
        })
    }

    /// Whether the value of `node`, one in the window, is read only, there or as
    /// its component last made it.
    fn is_read_only(&self, node: &Node) -> bool {
        if node.accessibility().is_read_only() {
            return true;
        }
        let global = node.id();
        let owner = self.node_owners.get(&global).map(|(owner, _)| *owner);
        let placed = owner.and_then(|owner| self.placed_output(owner));
        let made = placed.and_then(|placed| {
            let (own, path) = self.as_made(global, placed, path_to(placed, global)?)?;
            Some((node_at(own, &path)?, !path.is_empty()))
        });
        made.is_some_and(|(made, is_inside)| node.is_read_only_by(made, is_inside))
    }

    /// The last output of the component that made `global`, and where that is in
    /// it. In the same output as it is in the window, `placed`, it is at `path`.
    /// `None` where the two are one.
    fn as_made(
        &self,
        global: NodeId,
        placed: &Node,
        path: Vec<usize>,
    ) -> Option<(&Node, Vec<usize>)> {
        let owner = self.node_owners.get(&global).map(|(owner, _)| *owner)?;
        let own = self.components.get(&owner)?.view.as_deref()?;
        if std::ptr::eq(own, placed) {
            return None;
        }
        let (path, _) = find_subtree(own, global, Some(path))?;
        Some((own, path))
    }

    /// Runs the tasks that are ready and delivers every completed result
    /// to its owning component, re-rendering if any changed state. Returns
    /// whether anything changed.
    ///
    /// Passes repeat while tasks are ready, for at most 4 ms by the
    /// scheduler's clock or 64 passes, and stop early when the host reports input
    /// waiting ([`crate::HostWake::with_input_check`]). Wakes are held back
    /// meanwhile; if work is still ready when the pump ends, on any exit, a
    /// panic's included, the host's resume is called once to queue the next
    /// pump behind its input and paint (see [`crate::scheduler`]).
    ///
    /// Migration: this used to run tasks to a fixed point. A host that
    /// pumps only when woken needs nothing more; one that needs every task
    /// finished (a server render, a test) asks [`Self::has_ready_tasks`]
    /// and pumps again.
    pub fn pump_tasks(&mut self) -> bool {
        let _pumping = self.scheduler.pumping(Rc::clone(&self.local));
        let before = self.generation;
        // What is not shown yet, apart from what the tasks do now.
        let tracked = self.scheduler.take_written() | self.unsettled_act.is_some();
        if tracked || (self.scheduler.has_tracked_work() && self.stores_changed()) {
            self.render_after(tracked);
        }
        // A host-driven executor runs its ready tasks here; one with its
        // own threads has already run them.
        let started = self.scheduler.now();
        for _ in 0..PUMP_PASSES {
            self.scheduler.run_ready();
            self.local.run_ready();
            if !self.has_ready_tasks()
                || self.scheduler.has_written()
                || self.scheduler.now().saturating_sub(started) >= PUMP_BUDGET
                || self.scheduler.input_waiting()
            {
                break;
            }
        }
        // What is delivered of one kind, followed or not, is rendered before
        // what is of the other.
        let mut turn = Turn { tracked: self.scheduler.take_written(), changed: false };
        // Messages a local task sent through a callback.
        while let Some(queued) = self.next_message() {
            self.turn_to(&mut turn, queued.tracked.is_some());
            let _following = turn.tracked.then(|| self.scheduler.following());
            self.deliver(queued.target, queued.message);
            turn.changed = true;
        }
        let completed = self.scheduler.drain();
        if completed.is_empty() {
            // Local work (a data layer's fetch, say) may have updated a
            // store without delivering a message to anyone.
            // Or an earlier render stopped before the tree settled.
            if turn.changed || self.stores_changed() || self.retries_render() {
                self.render_after(turn.tracked);
            }
            return self.generation != before;
        }
        let mut completed = completed.into_iter();
        while let Some(completed_task) = completed.next() {
            self.turn_to(&mut turn, completed_task.tracked.is_some());
            let _following = turn.tracked.then(|| self.scheduler.following());
            // It went with a failure ([`Self::removed`]): this is more of
            // it, cancelled or not.
            if let (Some(removal), Err(payload)) =
                (completed_task.contained_in(), &*completed_task.message)
            {
                let message = crate::scheduler::panic_message(&**payload);
                crate::crash::settle_deferred(&message, true);
                self.record_failure(crate::Failure {
                    component: removal.boundary.clone(),
                    message,
                    attempt: removal.attempt,
                });
                continue;
            }
            // Cancelled since the results were taken: by one delivered here,
            // or by the boundary that contained one.
            let cancelled = completed_task.is_cancelled();
            let CompletedTask { target, message, outlives_target, .. } = completed_task;
            let mounted = self.components.contains_key(&target);
            if cancelled || (!mounted && !outlives_target) {
                // Nobody waits for it, so its panic hurt nothing still
                // running; it is only said.
                if let Err(payload) = &*message {
                    let text = crate::scheduler::panic_message(&**payload);
                    crate::crash::settle_deferred(&text, true);
                    let owner =
                        self.paths.get(&target).map_or("a component that is gone", |path| path);
                    self.log_once(format!(
                        "rustnative-core: a cancelled task of {owner} had failed: {text}"
                    ));
                }
                continue;
            }
            let message = match message.into_inner() {
                Ok(message) => Kept::new("a message", message as Box<dyn Any>),
                Err(payload) => {
                    // The task panicked (L3-F21): that is its component's
                    // failure, contained where the component's own would be.
                    // Its report waited for this (`catch_deferred`): written
                    // once, as contained or as the crash it is (L3-F6).
                    let text = crate::scheduler::panic_message(&*payload);
                    if !mounted || self.containing_boundary(target).is_none() {
                        // Going on to the panic policy: the other results
                        // wait for the next pump. Whoever pumps decided
                        // whether it contains a panic before calling.
                        self.scheduler.requeue(completed);
                        crate::crash::settle_deferred(&text, crate::panic::is_contained());
                        payload.resume();
                    }
                    crate::crash::settle_deferred(&text, true);
                    self.fail(target, payload);
                    turn.changed = true;
                    continue;
                }
            };
            let delivered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.deliver(target, message)
            }));
            match delivered {
                Ok(delivered) => turn.changed |= delivered,
                Err(payload) => {
                    // Not contained: the other results wait for the next
                    // pump rather than being lost.
                    self.scheduler.requeue(completed);
                    std::panic::resume_unwind(payload);
                }
            }
        }
        if turn.changed || self.stores_changed() || self.retries_render() {
            self.render_after(turn.tracked);
            return true;
        }
        self.generation != before
    }

    /// Goes on to what is followed (`tracked`), or to what is not: what
    /// changed so far is rendered first, if it is of the other kind. So a
    /// clock's next second is not taken for what a person's click began.
    fn turn_to(&mut self, turn: &mut Turn, tracked: bool) {
        if turn.tracked == tracked {
            return;
        }
        if std::mem::take(&mut turn.changed) || self.stores_changed() {
            self.render_after(turn.tracked);
        }
        turn.tracked = tracked;
    }

    /// Renders what changed, by something that is followed (`tracked`).
    pub(super) fn render_after(&mut self, tracked: bool) {
        let _following = tracked.then(|| self.scheduler.following());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in `last_render_error`, which the host reads after the pass"
        )]
        let _ = self.render_pass(false);
    }

    /// Drains any window-open/close requests queued through
    /// `ComponentContext::windows()` during the most recent dispatch, task
    /// pump, or render. Called by `Application`, which owns the window
    /// registry these requests act on.
    pub(crate) fn take_window_commands(&mut self) -> Vec<WindowCommand> {
        self.window_commands.borrow_mut().drain(..).collect()
    }

    /// Drains the requests components queued through
    /// [`crate::InputRequests`] since the last call, in the order they were
    /// made, but that for the focus last, and of several the last one. A
    /// platform backend calls this after every dispatch.
    pub fn take_input_requests(&mut self) -> Vec<InputRequest> {
        let mut requests = self.input_requests.borrow_mut().drain(..).collect::<Vec<_>>();
        let mut focus = None;
        requests.retain(|request| match request {
            InputRequest::Focus { node, .. } => {
                focus = Some(*node);
                false
            }
            _ => true,
        });
        requests.extend(focus.and_then(|node| self.focus_request(node)));
        requests
    }

    pub(crate) fn input_requests(&self) -> &Rc<RefCell<VecDeque<InputRequest>>> {
        &self.input_requests
    }

    /// Drains the animation requests components queued since the last
    /// call, in order. A platform backend calls this after every dispatch.
    pub fn take_animation_requests(&mut self) -> Vec<AnimationRequest> {
        self.animation_requests.borrow_mut().drain(..).collect()
    }

    /// Lets go of the windows and animations components asked for since the
    /// last call: for a host that has none to give (a live session, a page).
    /// Such a host calls this after every dispatch, as one that has them
    /// takes them: they would wait for it for as long as the tree lives.
    pub fn forget_host_requests(&mut self) {
        self.window_commands.borrow_mut().clear();
        self.animation_requests.borrow_mut().clear();
    }

    pub(crate) fn animation_requests(&self) -> &Rc<RefCell<VecDeque<AnimationRequest>>> {
        &self.animation_requests
    }

    pub(crate) fn message_sink(&self) -> &Rc<RefCell<VecDeque<QueuedMessage>>> {
        &self.message_sink
    }
    pub(crate) fn window_commands(&self) -> &Rc<RefCell<VecDeque<WindowCommand>>> {
        &self.window_commands
    }

    /// Returns the tree's scheduler.
    #[must_use]
    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    /// Returns the tree's platform-independent service contracts.
    #[must_use]
    pub fn services(&self) -> &Services {
        &self.services
    }
    /// Replaces the theme and re-renders, so every node's style is resolved
    /// again against it. A backend then applies the resulting diff to the
    /// native objects it already has: a theme change is a re-resolution,
    /// never a rebuild (`PLAN.md` 2.14).
    ///
    /// # Errors
    ///
    /// The re-render's first [`RenderError`], as [`Self::render`] reports it.
    pub fn set_theme(&mut self, theme: Theme) -> Result<(), RenderError> {
        self.theme = theme;
        self.style_rev += 1;
        for id in self.components.keys().copied().collect::<Vec<_>>() {
            self.mark_dirty(id, RenderCause::Theme);
        }
        self.render_pass(false)
    }

    /// Returns the tree's active theme.
    #[must_use]
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub(crate) fn register_effect(
        &mut self,
        component: ComponentId,
        key: String,
        dependencies: EffectDependencies,
        run: Kept<Box<dyn FnOnce(EffectContext) -> super::effects::EffectCleanup>>,
    ) {
        let effects = self.pending_effects.entry(component).or_default();
        if effects.iter().any(|effect| effect.key == key) {
            // A component composition mistake, not a framework-internal
            // impossible state (see `RenderError`'s docs): surface it
            // through the render result instead of panicking. The
            // second/duplicate registration for this key is dropped; the
            // first one already declared for this render stands.
            let component = self.path_of(component);
            self.pending_render_errors.push(RenderError::DuplicateEffectKey { component, key });
            return;
        }
        effects.push(DeclaredEffect { key, dependencies, run });
    }

    /// Hands `message` to component `target`, the one way a callback's
    /// message, a deferred one, or a task's result arrives. Returns whether
    /// anything changed: `target` took it, or panicked and its boundary
    /// shows the failure.
    ///
    /// A message can be of the wrong type only when an untyped spawn (an
    /// effect's, or a [`crate::scheduler::TaskScope`]'s) finished with
    /// something other than the component's `Message`: a callback is typed,
    /// and an id is never given to a component of another type (L3-F11).
    /// That is the application's mistake, so it is reported rather than
    /// asserted.
    fn deliver(&mut self, target: ComponentId, message: Kept<Box<dyn Any>>) -> bool {
        let called = self.call(target, |_, entry| {
            if entry.component.message_any(message.into_inner()) {
                entry.component.updated();
                Ok(())
            } else {
                Err(entry.component.type_name())
            }
        });
        match called {
            Called::Missing => false,
            Called::Contained => true,
            Called::Done(Ok(())) => {
                self.mark_dirty(target, RenderCause::Message);
                true
            }
            Called::Done(Err(component_type)) => {
                let component = self.path_of(target);
                self.refuse(RenderError::MessageType { component, component_type });
                false
            }
        }
    }

    /// The next message to deliver now: one that may wait is put aside.
    fn next_message(&mut self) -> Option<QueuedMessage> {
        loop {
            let next = self.message_sink.borrow_mut().pop_front()?;
            if next.priority != crate::scheduler::Priority::Deferrable {
                return Some(next);
            }
            self.deferred_messages.push_back(next);
        }
    }

    /// Delivers what was sent, and says whether some of it is followed
    /// ([`Self::tracking_work`]): then so is the render after it.
    fn drain_messages(&mut self) -> bool {
        let mut act = false;
        while let Some(queued) = self.next_message() {
            let tracked = queued.tracked.is_some();
            act |= tracked;
            let _following = tracked.then(|| self.scheduler.following());
            // Every caller renders after draining, whatever changed.
            self.deliver(queued.target, queued.message);
        }
        act
    }

    /// A persisted value for component `owner` under `key` (see
    /// [`crate::ComponentContext::persisted`]).
    pub(crate) fn persisted<T>(
        &self,
        owner: ComponentId,
        key: &str,
        default: T,
    ) -> crate::persistence::Persisted<T>
    where
        T: serde::Serialize + serde::de::DeserializeOwned + Clone,
    {
        let path = self.paths.get(&owner).map_or("", String::as_str);
        crate::persistence::Persisted::new(
            format!("{path}#{}", escape_key(key)),
            default,
            Rc::clone(&self.state),
        )
    }

    /// Writes this window's buffered persisted state to its store.
    ///
    /// # Errors
    ///
    /// The first store write that failed; every other buffered write was
    /// still attempted, and the failed ones stay buffered for the next
    /// flush.
    pub fn flush_state(&self) -> Result<(), crate::services::ServiceError> {
        self.state.borrow_mut().flush()
    }

    /// This window's persisted-state buffer, shared — what the application
    /// keeps when the window closes with writes its store refused, so they
    /// are retried rather than dropped with the tree.
    pub(crate) fn state_cache(&self) -> Rc<RefCell<crate::persistence::StateCache>> {
        Rc::clone(&self.state)
    }

    /// Whether this window has persisted-state writes not yet flushed.
    #[must_use]
    pub fn has_unsaved_state(&self) -> bool {
        self.state.borrow().is_dirty()
    }

    /// Composes/reuses a keyed child component and returns its rendered
    /// view. `key` is consumed as an owned `String` (rather than `&str`)
    /// because it is stored as-is in `pending_children`'s key set below on
    /// every call path (create *and* reuse) — accepting a borrow would just
    /// move the same allocation to a `.to_owned()` at the call site with no
    /// net reduction, since `ComponentContext::child_with_props` already
    /// produces an owned `String` via `key.into()` before this is reached.
    pub(crate) fn render_child_with_props<C, F>(
        &mut self,
        parent: ComponentId,
        depth: usize,
        key: String,
        props: C::Props,
        generation: u64,
        constructor: F,
    ) -> Node
    where
        C: Component,
        F: FnOnce(C::Props) -> C,
    {
        match self.place_child::<C, F>(parent, depth, key, props, generation, constructor) {
            Ok(id) => *self.render_or_reuse(id, generation),
            Err(refused) => *refused,
        }
    }

    /// Makes `parent`'s child `key`, or gives the one there is its new
    /// props: all of a child's composition but its render. An error is the
    /// node that stands for a child refused.
    #[inline(never)]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the key is stored as an owned `String` on every path, as said above"
    )]
    #[allow(
        clippy::expect_used,
        reason = "an invariant this runtime itself just established, not a condition an application \
                  can trigger: see `crate::component::RenderError` for the line this crate draws \
                  between the two"
    )]
    fn place_child<C, F>(
        &mut self,
        parent: ComponentId,
        depth: usize,
        key: String,
        props: C::Props,
        generation: u64,
        constructor: F,
    ) -> Result<ComponentId, Box<Node>>
    where
        C: Component,
        F: FnOnce(C::Props) -> C,
    {
        let props = Kept::new("a component's props", props);
        let constructor = Kept::new("a component's constructor", constructor);
        // Before anything of it is made: a render and a splice recurse once
        // for each component one is nested in, through the application's
        // own code, and a stack overflow ends the process (L3-F31).
        if depth > Node::MAX_DEPTH || self.stack_used() > RENDER_STACK {
            return Err(Box::new(self.refuse_child(parent, &key, depth - 1)));
        }
        let first = self.composed.entry(parent).or_default().insert(key.clone());
        let content = |props: &C::Props| crate::node::content_of(props);
        if !first {
            let component = self.path_of(parent);
            self.pending_render_errors
                .push(RenderError::DuplicateChildKey { component, key: key.clone() });
        }
        let keyed =
            self.pending_children.get(&parent).and_then(|children| children.get(&key).copied());
        let reused = keyed.filter(|id| {
            self.components
                .get(id)
                .is_some_and(|entry| entry.component_type == std::any::TypeId::of::<C>())
        });
        // A component of another type under the same key is another
        // component: with an id of its own, whatever is still addressed to
        // the old one (a deferred message, a task's result) finds no one
        // rather than a stranger (L3-F11).
        let id = reused.unwrap_or_else(|| self.allocate_component_id());

        if reused.is_none() {
            if let Some(replaced) = keyed {
                self.remove_components(&[replaced]);
            }

            let content = content(&props);
            // Built before anything records it: a constructor or `mounted`
            // that panics leaves no half-registered component behind.
            let component = constructor.into_inner()(props.into_inner());
            let mut component = Kept::new("a component", component);
            component.mounted();
            let path = format!(
                "{}/{}",
                self.paths.get(&parent).map_or("", String::as_str),
                escape_key(&key)
            );
            self.paths.insert(id, path);
            self.parents.insert(id, parent);
            self.components.insert(
                id,
                ComponentEntry {
                    component: Kept::new("a component", Box::new(component.into_inner())),
                    component_type: std::any::TypeId::of::<C>(),
                    depth,
                    children: HashMap::new(),
                    view: None,
                    node_ids: HashMap::new(),
                    used_generation: generation,
                    rendered: 0,
                    asked: 0,
                    task_scope: TaskScope::new(self.scheduler.clone(), Rc::clone(&self.local), id),
                    effects: HashMap::new(),
                    resolved: None,
                },
            );
            self.pending_children.entry(parent).or_default().insert(key.clone(), id);
            self.take_content(id, content);
        } else {
            let changed = self.components.get(&id).is_some_and(|entry| {
                let props = &*props as &dyn Any;
                !crate::node::with_what_was_set(|| entry.component.props_equal(props))
            });
            // A props type unequal to its own clone can never be skipped
            // (`C04-1`): report it rather than silently re-render it.
            if changed && cfg!(debug_assertions) && *props != C::Props::clone(&props) {
                self.unskippable.insert(std::any::type_name::<C>());
            }

            if changed {
                let content = content(&props);
                let mut entry = self
                    .components
                    .remove(&id)
                    .expect("managed child must exist when updating its props");
                // Back in the map however `set_props` or `props_changed`
                // return (L3-F2); a panic goes on to the parent's boundary.
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if entry.component.set_props_any(Box::new(props.into_inner())) {
                        entry.component.props_changed();
                    }
                }));
                self.components.insert(id, entry);
                self.take_content(id, content);
                self.mark_dirty(id, RenderCause::Props);
                if let Err(payload) = outcome {
                    std::panic::resume_unwind(payload);
                }
            }

            // As its parent has it now, changed or not.
            self.outdated.remove(&id);
            self.pending_children.entry(parent).or_default().insert(key.clone(), id);
        }
        if first || reused.is_none() {
            // Counted in this render of the parent alone: where nothing moved
            // it is the same again, and so is the order of the commands.
            let asked = self.composed.get(&parent).map_or(0, HashSet::len);
            if let Some(entry) = self.components.get_mut(&id) {
                entry.asked = asked;
            }
        }
        Ok(id)
    }

    /// Notes the content that `id` is handed.
    fn take_content(&mut self, id: ComponentId, content: Option<Vec<NodeId>>) {
        self.unnamed.remove(&id);
        if content.as_ref().is_some_and(Vec::is_empty) {
            self.content.remove(&id);
        } else {
            self.content.insert(id, content);
        }
    }

    /// How much of the stack is in use since the pass over the tree began.
    fn stack_used(&self) -> usize {
        self.stack_from.saturating_sub(stack_position())
    }

    fn render_component(&mut self, id: ComponentId, generation: u64) -> Box<Node> {
        let (mut entry, task_scope) = self.begin_render(id, generation);
        let render = self.renders;
        // Messages become text against this component's locale; showing one
        // is reading the locale (`crate::i18n`).
        let depth = crate::i18n::depth();
        self.enter_locale(id);
        // Keys this render interns are rendered keys, reclaimable once no
        // tree holds them; any other is pinned (`crate::identity`, U32).
        let rendering = crate::identity::Rendering::enter();
        let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            entry.component.render(self, id, generation, entry.depth, task_scope)
        }));
        drop(rendering);
        match rendered {
            Ok(mut node) => {
                self.finish_render(id, entry, &mut node, generation, render);
                node
            }
            Err(payload) => {
                self.composed.remove(&id);
                self.abandon_render(id, entry, depth);
                std::panic::resume_unwind(payload);
            }
        }
    }

    /// Takes component `id`'s entry out of the map for its render, and
    /// clears what only its last render said.
    #[inline(never)]
    #[allow(
        clippy::expect_used,
        reason = "an invariant this runtime itself just established, not a condition an application \
                  can trigger: see `crate::component::RenderError` for the line this crate draws \
                  between the two"
    )]
    fn begin_render(&mut self, id: ComponentId, generation: u64) -> (ComponentEntry, TaskScope) {
        let mut entry =
            self.components.remove(&id).expect("component tree entry must exist while rendering");

        entry.used_generation = generation;
        self.renders += 1;
        // Asked for again in this pass, it has its new output, and the children
        // that led to a change may be gone.
        self.on_path.remove(&id);
        self.path_children.remove(&id);
        // One that has rendered before it in this pass is not asked for yet.
        for child in entry.children.values() {
            if let Some(child) = self.components.get_mut(child) {
                child.used_generation = 0;
            }
        }
        let task_scope = entry.task_scope.clone();
        self.pending_children.insert(id, entry.children.clone());
        self.composed.remove(&id);
        self.deferred_keys.remove(&id);
        self.pending_effects.insert(id, Vec::new());
        self.env_seen.remove(&id);
        self.preferences_seen.remove(&id);
        self.commands.clear_owner(id);
        self.size_reads.remove(&id);
        self.selections.remove(&id);
        if let Some(previous) = self.provided.remove(&id) {
            self.provided_previous.insert(id, previous);
        }
        if let Some(previous) = self.published.remove(&id) {
            self.published_previous.insert(id, previous);
        }
        (entry, task_scope)
    }

    #[inline(never)]
    fn enter_locale(&self, id: ComponentId) {
        let locale = self.env_at(Some(id), &crate::environment::keys::LOCALE);
        crate::i18n::enter(
            locale,
            self.services.catalogues().cloned(),
            self.services.locale_service(),
        );
    }

    /// Takes in what component `id`'s render made, `node`, and lets the
    /// children go that it did not compose.
    #[inline(never)]
    fn finish_render(
        &mut self,
        id: ComponentId,
        mut entry: ComponentEntry,
        node: &mut Node,
        generation: u64,
        render: u64,
    ) {
        self.composed.remove(&id);
        if crate::i18n::leave() {
            let _ = self.read_env(id, &crate::environment::keys::LOCALE);
        }
        // Before any pass recurses through it (L3-F8).
        self.cut_too_deep(id, node);
        // What this component provides below it changed a value styles
        // resolve against: the resolved outputs below it may be stale, and
        // only those (its own is resolved again, since it rendered; its
        // ancestors take it as a spliced child).
        self.published_previous.remove(&id);
        let previous = self.provided_previous.remove(&id);
        let now = self.provided.get(&id);
        if STYLE_KEYS.iter().any(|name| {
            let version = |env: Option<&Environment>| {
                env.and_then(|env| env.values.get(name)).map(|stored| stored.version)
            };
            version(previous.as_ref()) != version(now)
        }) {
            self.drop_resolved_below(id);
        }
        let mut node_ids = HashMap::new();
        let mut keys = RenderedKeys::default();
        let mut repeated = Vec::new();
        let shown = &self.key_holds;
        scope_component_node_ids(id, node, shown, &mut node_ids, &mut keys, &mut repeated);
        self.rendered.insert(id, keys);
        for local in repeated {
            let component = self.path_of(id);
            let key = local.local_key().unwrap_or_default();
            self.pending_render_errors.push(RenderError::DuplicateNodeKey { component, key });
        }
        self.owners_changed.insert(id);
        // Not those that it asks for no more, which go below.
        let children = self.pending_children.get(&id).into_iter().flat_map(HashMap::values);
        let is_asked = |child: &ComponentId| {
            self.components.get(child).is_some_and(|child| child.used_generation == generation)
        };
        let children = children.copied().filter(is_asked).collect::<Vec<_>>();
        let child_roots = children.iter().filter_map(|child| self.root_of(*child)).collect();
        let (declares, foreign, widths) = walk_own(id, node, &child_roots);
        self.note_unnamed(id, &foreign);
        self.note_strays(id, &foreign);
        for child in &children {
            self.changed_since.remove(child);
        }
        self.note_receivers(id, &children);
        self.set_breakpoints(id, widths);
        if declares {
            self.declaring.insert(id);
        } else {
            self.declaring.remove(&id);
        }
        entry.view = Some(Box::new(node.clone()));
        self.give(id, node);
        entry.rendered = render;
        entry.resolved = None;
        entry.node_ids = node_ids;
        entry.children = self.pending_children.remove(&id).unwrap_or_default();
        self.components.insert(id, entry);

        // A child whose end panics leaves this component with its new output
        // and nobody who took it (L3-F2).
        let pruned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.prune_unused_children(id, generation);
        }));
        if let Err(payload) = pruned {
            self.mark_dirty(id, RenderCause::Failure);
            std::panic::resume_unwind(payload);
        }
    }

    /// Undoes what [`Self::render_component`] started when the render
    /// unwound (L3-F2): the entry goes back, unchanged, and stays dirty, so
    /// the next pass renders it again; children first created by the
    /// failed render are removed; the render's locale scope is closed.
    ///
    /// What the render cleared before it ran — the component's command
    /// declarations, store selections, size reads and preference reads —
    /// stays cleared until it renders successfully again: while it keeps
    /// failing, its commands are not offered and a store change does not
    /// mark it (it is dirty anyway, so the next pass renders it).
    #[inline(never)]
    fn abandon_render(&mut self, id: ComponentId, entry: ComponentEntry, depth: usize) {
        crate::i18n::truncate(depth);
        self.pending_effects.remove(&id);
        if let Some(previous) = self.provided_previous.remove(&id) {
            self.provided.insert(id, previous);
        }
        self.published.remove(&id);
        if let Some(previous) = self.published_previous.remove(&id) {
            self.published.insert(id, previous);
        }
        let fresh = self
            .pending_children
            .remove(&id)
            .into_iter()
            .flat_map(HashMap::into_values)
            .filter(|child| !entry.children.values().any(|kept| kept == child))
            .collect::<Vec<_>>();
        self.components.insert(id, entry);
        self.dirty.entry(id).or_insert(RenderCause::Failure);
        // The render's own panic is the one that continues.
        let path = self.path_of(id);
        let mut failures = Failures::new();
        for child in fresh {
            self.teardown(child, &mut failures, true);
        }
        self.log_teardown(&path, failures);
    }

    fn commit_effects(&mut self) {
        // Only components that rendered declared effects this pass; a
        // skipped component keeps the effects it already has.
        let mut components = self.pending_effects.keys().copied().collect::<Vec<_>>();
        components.sort();
        // Each whatever the others do: a component runs the effects of its
        // last render now or, not rendering again, never.
        let mut failures = Failures::new();
        for id in components {
            let committed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.commit_component_effects(id);
            }));
            failures.extend(committed.err().map(Caught::from));
        }
        crate::panic::conclude("a render's effects", failures);
    }

    fn commit_component_effects(&mut self, id: ComponentId) {
        let declarations = self.pending_effects.remove(&id).unwrap_or_default();
        // Effects and their cleanups are the component's own code: a panic
        // in one is contained like a panic in `update` (L3-F3), once the
        // others have run.
        let contains = self.containing_boundary(id).is_some();
        let called = self.call(id, move |tree, entry| {
            let mut failures = Failures::new();
            let mut obsolete = entry
                .effects
                .keys()
                .filter(|key| !declarations.iter().any(|declared| declared.key == **key))
                .cloned()
                .collect::<Vec<_>>();
            obsolete.sort();
            for key in obsolete {
                if let Some(effect) = entry.effects.remove(&key) {
                    Self::dispose_effect(effect, &mut failures, contains);
                }
            }

            // In the order they were declared, so two runs of one program
            // run them alike.
            for declaration in declarations {
                let key = declaration.key.clone();
                let should_restart = entry
                    .effects
                    .get(&key)
                    .is_none_or(|current| !current.dependencies.equals(&declaration.dependencies));
                if !should_restart {
                    continue;
                }
                if let Some(previous) = entry.effects.remove(&key) {
                    Self::dispose_effect(previous, &mut failures, contains);
                }
                let scope = TaskScope::with_suspension(
                    tree.scheduler.clone(),
                    Rc::clone(&tree.local),
                    id,
                    Arc::clone(entry.task_scope.suspension()),
                );
                let context = EffectContext { task_scope: scope.clone() };
                let run = || declaration.run.into_inner()(context);
                match crate::panic::catch(contains, run) {
                    Ok(cleanup) => {
                        let dependencies = declaration.dependencies;
                        let cleanup = Some(cleanup);
                        entry
                            .effects
                            .insert(key, EffectEntry { dependencies, task_scope: scope, cleanup });
                    }
                    // Not in place, so it runs again when its component has
                    // rendered again.
                    Err(payload) => {
                        scope.cancel_all();
                        failures.push(payload);
                    }
                }
            }
            failures
        });
        let Called::Done(mut failures) = called else { return };
        if failures.is_empty() {
            return;
        }
        let first = failures.remove(0);
        let path = self.path_of(id);
        for payload in failures {
            let message = spend(payload);
            self.log_once(format!("rustnative-core: another effect of {path} failed: {message}"));
        }
        self.fail(id, first);
    }

    /// Ends `effect`; the panic of its cleanup is left in `failures`.
    fn dispose_effect(mut effect: EffectEntry, failures: &mut Failures, contains: bool) {
        if let Some(cleanup) = effect.cleanup.take() {
            failures.extend(crate::panic::catch(contains, cleanup).err());
        }
        effect.task_scope.cancel_all();
    }

    /// Ends `entry`'s effects, each whatever the others do: the panic of a
    /// cleanup is kept in `failures` and the rest still run, so one bad
    /// callback cannot leave the others in place (L3-F3).
    fn dispose_effects(entry: &mut ComponentEntry, failures: &mut Failures, contains: bool) {
        let mut effects = entry.effects.drain().collect::<Vec<_>>();
        effects.sort_unstable_by(|(one, _), (other, _)| one.cmp(other));
        for (_, effect) in effects {
            Self::dispose_effect(effect, failures, contains);
        }
    }

    /// Brings the node-owner maps up to date for the components whose node
    /// ids changed since the last time (rendered or removed), and for no
    /// other: a render costs its own output here, not the tree (L3-F30).
    fn rebuild_node_owners(&mut self) {
        let changed = std::mem::take(&mut self.owners_changed);
        for component in changed {
            // None of a component that is gone.
            match self.rendered.remove(&component).map(|keys| keys.carried) {
                Some(carried) if !carried.is_empty() => self.carried.insert(component, carried),
                _ => self.carried.remove(&component),
            };
            for (global, local) in self.owned.remove(&component).unwrap_or_default() {
                crate::perf::visit(1);
                if self.node_owners.get(&global).is_some_and(|(owner, _)| *owner == component) {
                    self.node_owners.remove(&global);
                }
                if let Some(owners) = self.local_node_owners.get_mut(&local) {
                    owners.retain(|(owner, _)| *owner != component);
                    if owners.is_empty() {
                        self.local_node_owners.remove(&local);
                        self.key_holds.release(local);
                    }
                }
            }
            let Some(entry) = self.components.get(&component) else { continue };
            let pairs: Vec<(NodeId, NodeId)> =
                entry.node_ids.iter().map(|(global, local)| (*global, *local)).collect();
            crate::perf::visit(pairs.len());
            for (global, local) in &pairs {
                let previous = self.node_owners.insert(*global, (component, *local));
                // Not a `RenderError`: given the collision-free identity
                // model in `crate::identity` and the duplicate-key check
                // already performed per-component in
                // `scope_component_node_ids`, two different components can
                // structurally never produce the same `global` id here.
                // Reaching this would be a framework bug, not a
                // user-triggerable composition mistake — see
                // `RenderError`'s docs for that distinction.
                debug_assert!(
                    previous.is_none_or(|(owner, _)| owner == component),
                    "duplicate node identity after component composition: {global:?}"
                );
                self.local_node_owners.entry(*local).or_default().push((component, *global));
                self.key_holds.hold(*local);
            }
            self.owned.insert(component, pairs);
        }
        self.rendered = HashMap::new();
        crate::identity::KeyHolds::sweep();
    }
    fn prune_unused_children(&mut self, parent: ComponentId, generation: u64) {
        let mut stale = self
            .components
            .get(&parent)
            .map(|entry| {
                entry
                    .children
                    .values()
                    .copied()
                    .filter(|id| {
                        self.components
                            .get(id)
                            .is_some_and(|child| child.used_generation != generation)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        if stale.is_empty() {
            return;
        }
        // Oldest first: unmounting runs the application's code.
        stale.sort_unstable();

        if let Some(entry) = self.components.get_mut(&parent) {
            entry.children.retain(|_, id| !stale.contains(id));
        }

        self.remove_components(&stale);
    }

    /// Takes `ids` down, each whatever the others do, before the first panic
    /// of them goes on: a component left over would have no parent.
    fn remove_components(&mut self, ids: &[ComponentId]) {
        let mut first = None;
        for id in ids.iter().copied().filter(|id| *id != ComponentId::ROOT) {
            let path = self.path_of(id);
            let mut failures = Failures::new();
            self.teardown(id, &mut failures, false);
            if first.is_some() {
                self.log_teardown(&path, failures);
            } else {
                first = self.first_of_teardown(&path, failures);
            }
        }
        if let Some(payload) = first {
            payload.resume();
        }
    }

    /// The panic that goes on out of the teardown of `path`, the first one;
    /// the others are only said.
    fn first_of_teardown(&mut self, path: &str, mut failures: Failures) -> Option<Caught> {
        let first = (!failures.is_empty()).then(|| failures.remove(0));
        self.log_teardown(path, failures);
        first
    }

    /// Says which cleanups failed while `path` was taken down for a failure
    /// that is reported already.
    fn log_teardown(&mut self, path: &str, failures: Failures) {
        for payload in failures {
            let message = spend(payload);
            self.log_once(format!(
                "rustnative-core: a cleanup failed as {path} was taken down: {message}"
            ));
        }
    }

    /// Notes in [`Self::removed`] that `entry`, component `id`'s, is out of
    /// the tree. Before [`Self::forget`], which forgets its parent.
    fn note_removed(&mut self, id: ComponentId, entry: &ComponentEntry) {
        let contained = Arc::clone(&entry.task_scope.suspension().contained);
        self.removed.insert(id, Removed { parent: self.parents.get(&id).copied(), contained });
    }

    /// Removes component `id` and its subtree. Structured ownership ends
    /// with the component lifetime: its tasks are cancelled here, and its
    /// animations are queued for the backend to stop for the same reason —
    /// neither may outlive its owner. A callback that panics does not stop
    /// the rest; the panics are left in `failures`.
    fn teardown(&mut self, id: ComponentId, failures: &mut Failures, contains: bool) {
        let Some(mut entry) = self.begin_teardown(id, failures, contains) else {
            return;
        };
        let mut children = entry.children.values().copied().collect::<Vec<_>>();
        children.sort_unstable();
        for child in children {
            self.teardown(child, failures, contains);
        }
        Self::unmount(&mut entry, failures, contains);
    }

    /// Takes component `id` out of the tree, before its children go: they
    /// are still its own, and so is what it had running.
    #[inline(never)]
    fn begin_teardown(
        &mut self,
        id: ComponentId,
        failures: &mut Failures,
        contains: bool,
    ) -> Option<ComponentEntry> {
        let mut entry = self.components.remove(&id)?;
        self.note_removed(id, &entry);
        self.paths.remove(&id);
        self.forget(id);
        self.animation_requests.borrow_mut().push_back(AnimationRequest::CancelOwner(id));
        entry.task_scope.cancel_all();
        Self::dispose_effects(&mut entry, failures, contains);
        Some(entry)
    }

    /// Ends `entry`'s component: its `unmounted`, and then its own drop,
    /// which is its code too. Whatever the one does, the other runs, and a
    /// panic of either is its component's, left in `failures`.
    #[inline(never)]
    fn unmount(entry: &mut ComponentEntry, failures: &mut Failures, contains: bool) {
        failures.extend(crate::panic::catch(contains, || entry.component.unmounted()).err());
        failures.extend(entry.component.release(contains));
    }

    /// Drops the invalidation and environment bookkeeping of a removed
    /// component.
    fn forget(&mut self, id: ComponentId) {
        self.owners_changed.insert(id);
        self.rendered.remove(&id);
        self.declaring.remove(&id);
        self.set_breakpoints(id, Vec::new());
        self.above.remove(&id);
        self.binders.remove(&id);
        self.dialogs.remove(&id);
        self.hidden.remove(&id);
        self.placements.remove(&id);
        self.content.remove(&id);
        self.unnamed.remove(&id);
        self.receivers.remove(&id);
        self.outdated.remove(&id);
        self.strays.remove(&id);
        self.changed_since.remove(&id);
        self.parents.remove(&id);
        self.dirty.remove(&id);
        self.provided.remove(&id);
        self.provided_previous.remove(&id);
        self.env_seen.remove(&id);
        self.published.remove(&id);
        self.published_previous.remove(&id);
        self.preferences_seen.remove(&id);
        self.commands.clear_owner(id);
        // Its nodes are its own, and no later component has its id.
        for (node, _) in self.size_reads.remove(&id).into_iter().flatten() {
            self.node_sizes.remove(&node);
        }
        self.selections.remove(&id);
        self.scoped.remove(&id);
        self.boundaries.remove(&id);
        self.deferreds.remove(&id);
        self.deferred_keys.remove(&id);
        self.composed.remove(&id);
    }

    fn update_component(&mut self, id: ComponentId, event: &Event) -> bool {
        let called = self.call(id, |_, entry| {
            entry.component.update(event.clone());
            entry.component.updated();
        });
        if matches!(called, Called::Missing) {
            return false;
        }
        self.mark_dirty(id, RenderCause::Event);
        true
    }

    fn allocate_component_id(&mut self) -> ComponentId {
        ComponentId::next(&mut self.next_component_id)
    }
}

/// The longest one [`ComponentTree::pump_tasks`] keeps polling ready tasks
/// before it gives the host its loop back (indicator L3.4.9).
pub(crate) const PUMP_BUDGET: std::time::Duration = std::time::Duration::from_millis(4);

/// The most passes one [`ComponentTree::pump_tasks`] makes, for a clock
/// that does not move while it polls ([`crate::ManualExecutor`]).
pub(crate) const PUMP_PASSES: usize = 64;

/// How much of the stack the components of one pass may take, one nested in
/// the other. The smallest stack a tree is rendered on is 1 MiB: the main
/// thread of a Windows program and of an iPhone's, and a WebAssembly
/// module's. What is left is for the backend's frames above the pass, for
/// what the last component does, and for the unwinding of a panic of its.
const RENDER_STACK: usize = 768 * 1024;

/// Where on its stack this thread is: an address near the top of it, which
/// is only ever compared (stacks grow downwards wherever Rust has a `std`).
#[inline(never)]
fn stack_position() -> usize {
    let here = 0_u8;
    std::ptr::from_ref(std::hint::black_box(&here)).addr()
}

/// A child's output in its parent's ([`ComponentTree::placed_in`]).
struct Placed {
    /// The child indices from the parent's root to the child's.
    path: Vec<usize>,
    /// The child's root's id.
    root: NodeId,
    /// The child's root as the child gave it, without what is in it, where
    /// only the parent can put another one there: it set something on it, or
    /// it is content the child was handed.
    given: Option<Box<Node>>,
}

/// The most times one render goes over the tree before what is still
/// stale waits for the next one ([`RenderError::Unsettled`]). As many as a
/// tree nests: values each derived from the one above it settle within it.
const RENDER_PASSES: usize = Node::MAX_DEPTH;

impl Drop for ComponentTree {
    fn drop(&mut self) {
        let path = self.path_of(ComponentId::ROOT);
        let mut failures = Failures::new();
        self.teardown(ComponentId::ROOT, &mut failures, false);
        // A task still in the pool can hold the pool itself (a `deferred`
        // keeps its `Background`), so nothing else would ever drop it (M7).
        self.local.shutdown();
        // A task cancelled above may wait in its executor for a next pass to
        // drop it, and nobody need drive that one any more.
        // It may be an executor of the application's own.
        failures.extend(crate::panic::catch(false, || self.scheduler.tree_dropped()).err());
        let first = self.first_of_teardown(&path, failures);
        crate::panic::conclude("a window", first);
    }
}

/// The panics a teardown caught, in order: it finishes whatever fails.
type Failures = Vec<Caught>;

/// A component taken out of the tree ([`ComponentTree::removed`]).
struct Removed {
    /// The parent it had, which may have been taken out too.
    parent: Option<ComponentId>,
    /// Where its background work looks for the failure it went with.
    contained: crate::scheduler::suspend::Contained,
}

/// Which children of one component have what others of them gave, as content.
#[derive(Default)]
struct Receivers {
    /// By who gave it.
    of: HashMap<ComponentId, Vec<ComponentId>>,
    /// Those of which it is not known what they have: anything that was asked
    /// for before them.
    of_any: Vec<ComponentId>,
    /// By whose output it is a part of, who was handed that part, and not the
    /// whole.
    parts: HashMap<ComponentId, Vec<ComponentId>>,
}

/// Rewrites every node an authored view directly contributed (i.e., every
/// node id with no owner yet; one that has an owner came from a
/// nested managed child's already-scoped view — see
/// `crate::component::context::ComponentContext::child`) from its
/// declarative local key into the framework-wide identity a platform
/// backend and `crate::reconcile` actually use, by combining it with
/// `owner` (see `crate::identity::NodeId::scoped`).
///
/// Detects — without panicking — the one composition mistake this step can
/// discover: the same component authoring the same local key more than once
/// in a single render. Each such key is left in `repeated`, for the caller
/// to report as [`RenderError::DuplicateNodeKey`]; the second
/// occurrence's scoped id is still assigned, so the tree remains
/// structurally well-formed even though the application has a bug to fix.
///
/// The keys of its nodes that are not `shown` go into `keys`, and so do those
/// that it set on nodes, its own or a child's, beside their own.
fn scope_component_node_ids(
    owner: ComponentId,
    node: &mut Node,
    shown: &crate::identity::KeyHolds,
    node_ids: &mut HashMap<NodeId, NodeId>,
    keys: &mut RenderedKeys,
    repeated: &mut Vec<NodeId>,
) {
    let local = node.id();
    // What a node carries was set on it, and by `owner` if since it was given.
    if node.is_set_since_given() {
        node.carried_ids(&mut |id| keys.carried.hold(id));
    }
    // A node another component already scoped — a child's view, or one
    // handed to this component in its props (a card's body holding the
    // parent's badges) — keeps its identity: scoping it again would keep
    // only its local key and make two such nodes collide.
    if local.owner().is_some() {
        // What this component set on it may name nodes of this component.
        if node.is_set_since_given() {
            node.accessibility_mut().scope_relationships(&|id| id.below(owner));
        }
        return;
    }

    // Local keys are exposed back to `Component::update`, while the
    // platform sees an opaque component-scoped identity. This keeps
    // reusable components composable: two children can each have a
    // `"submit"` node — see `crate::identity` for the full identity model.
    let global = local.below(owner);
    node.set_id(global);
    // Relationship targets are local keys of the same component, so they
    // take the same scoping as the node's own key (see
    // `crate::accessibility`'s "Relationship keys").
    node.accessibility_mut().scope_relationships(&|id| id.below(owner));
    if !shown.holds(local) {
        keys.own.hold(local);
    }
    if node_ids.insert(global, local).is_some() {
        repeated.push(local);
    }

    match node {
        Node::Column(column) => {
            for child in column.children_mut() {
                scope_component_node_ids(owner, child, shown, node_ids, keys, repeated);
            }
        }
        Node::Row(row) => {
            for child in row.children_mut() {
                scope_component_node_ids(owner, child, shown, node_ids, keys, repeated);
            }
        }
        Node::Label(_)
        | Node::Button(_)
        | Node::TextInput(_)
        | Node::Control(_)
        | Node::Canvas(_)
        | Node::Surface(_)
        | Node::TabBar(_) => {}
    }
}

mod composition;
mod inspection;
mod offers;
mod resilience;
mod responsiveness;

pub use responsiveness::Deferred;

/// Whether `event` is something a person does to its target, refused at a
/// disabled or hidden node, rather than news about it (focus moving, a
/// pointer passing, a list scrolled, an animation or a composition ending),
/// which arrives whatever the node's state.
const fn acts_on_target(event: &Event) -> bool {
    !matches!(
        event,
        Event::Composition { composition: crate::input::Composition::Cancelled, .. }
            | Event::FocusGained { .. }
            | Event::FocusLost { .. }
            | Event::PointerMove { .. }
            | Event::PointerCancel { .. }
            | Event::PointerEnter { .. }
            | Event::PointerLeave { .. }
            | Event::DragEnter { .. }
            | Event::DragOver { .. }
            | Event::DragLeave { .. }
            | Event::AnimationFinished { .. }
            | Event::VisibleRangeChanged { .. }
            | Event::SurfaceResized { .. }
    )
}

/// Whether `event` tells that a person changed the value of its target, a
/// `role`, or asks to, which a node that is read only refuses.
const fn changes_value(event: &Event, role: crate::semantics::AccessibilityRole) -> bool {
    match event {
        Event::TextChanged { .. }
        | Event::Toggled { .. }
        | Event::ValueChanged { .. }
        | Event::SelectionChanged { .. }
        | Event::DateChanged { .. } => true,
        Event::AccessibilityAction { element: None, action, .. } => {
            action.kind().changes_value(role)
        }
        _ => false,
    }
}

/// A command a node is bound to, and the component that node is of.
pub(crate) type Bound = (ComponentId, crate::command::CommandId);

/// Where a component's output sits in its ancestors' outputs: whether a
/// node above its root hides it, whether one is hidden or disabled, the
/// commands the nodes above it are bound to, and where its root is in the
/// window's view. What its parent set on that root itself is read there
/// (`ComponentTree::placed_output`). A command's enabled state is not kept
/// here: it is read when it is needed, so a command toggled by a component
/// that is not an ancestor counts at once (U20b fix round 2).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Above {
    pub(crate) hidden: bool,
    pub(crate) inert: bool,
    pub(crate) commands: Vec<Bound>,
    /// The child indices from the window's root to this component's root.
    pub(crate) path: Vec<usize>,
}

#[cfg(test)]
mod incremental_oracle_tests;
#[cfg(test)]
mod tests;

/// The environment keys a declaration resolves against (see
/// `ComponentTree::style_env`).
const STYLE_KEYS: [&str; 6] = [
    crate::environment::keys::COLOR_SCHEME.name(),
    crate::environment::keys::WINDOW_WIDTH.name(),
    crate::environment::keys::LAYOUT_DIRECTION.name(),
    crate::environment::keys::REDUCED_MOTION.name(),
    crate::environment::keys::POINTER.name(),
    crate::environment::keys::TEXT_SCALE.name(),
];

/// Walks the nodes of `node` that its own component authored, stopping at
/// `child_roots`, the roots of its children's outputs: whether any declares
/// a style, the roots of others' content that it shows itself beside those of
/// its children, and the window widths its declarations' conditions start to
/// hold at (each once).
/// Those on one of `child_roots` count where the component, `id`, set
/// something on it.
fn walk_own(
    id: ComponentId,
    node: &Node,
    child_roots: &HashSet<NodeId>,
) -> (bool, Vec<NodeId>, Vec<u32>) {
    let mut declares = false;
    let mut foreign = Vec::new();
    let mut breakpoints = Vec::new();
    let mut pending = vec![(node, id)];
    while let Some((node, above)) = pending.pop() {
        if child_roots.contains(&node.id()) {
            if !node.is_set_since_given() {
                continue;
            }
        } else {
            crate::perf::visit(1);
            let owner = node.id().owner().unwrap_or(ComponentId::ROOT);
            // Not what is in that, which came with it.
            if owner != above && above == id {
                foreign.push(node.id());
            }
            pending.extend(node.child_nodes().iter().map(|child| (child, owner)));
        }
        for set in node.declarations() {
            declares = true;
            for declaration in set.declarations() {
                if let Some(width) = declaration.condition.min_width {
                    breakpoints.push(width);
                }
            }
        }
    }
    breakpoints.sort_unstable();
    breakpoints.dedup();
    (declares, foreign, breakpoints)
}

/// Escapes a component key for use as one segment of a key path, so a key
/// containing `/` or `#` cannot impersonate a deeper path or a value key.
fn escape_key(key: &str) -> String {
    let mut escaped = String::with_capacity(key.len());
    for character in key.chars() {
        match character {
            '%' => escaped.push_str("%25"),
            '/' => escaped.push_str("%2F"),
            '#' => escaped.push_str("%23"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Where a key is pressed: in a window with `menu`, whose items are controls
/// too, and which is `covered` by one that is modal to it, so that none of its
/// controls can be used; and whether the host repeats the press.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct KeyWindow<'a> {
    pub(crate) menu: Option<&'a crate::menu::MenuBar>,
    pub(crate) covered: bool,
    pub(crate) repeated: bool,
}

/// Whether the control `id` of `view` answers Enter itself, and then whether
/// it does so once for each press. A field of one line, a box to check, a
/// radio button and a slider leave it to the default button of their dialog,
/// also on a host whose own answers it; and so does a read-only field of
/// several lines, in which Enter writes none.
fn enter_of(view: &Node, id: NodeId) -> Option<bool> {
    if view.id() != id {
        return view.child_nodes().iter().find_map(|child| enter_of(child, id));
    }
    match view {
        Node::TextInput(_) => {
            let role = view.accessibility().role();
            (role == crate::semantics::AccessibilityRole::ComboBox).then_some(false)
        }
        Node::Control(control) => match control.control() {
            Control::Link { .. }
            | Control::Select { .. }
            | Control::ListBox { .. }
            | Control::DatePicker { .. } => Some(true),
            Control::MultilineText { .. } => {
                (!view.accessibility().is_read_only()).then_some(false)
            }
            _ => None,
        },
        Node::Button(_) | Node::TabBar(_) => Some(true),
        // What draws itself, and what an application makes of a container.
        _ => Some(false),
    }
}

/// [`ComponentTree::above_of`], of the parts of a tree.
fn placed_at<'a>(
    id: ComponentId,
    above: &'a HashMap<ComponentId, Above>,
    components: &HashMap<ComponentId, ComponentEntry>,
    owners: &HashMap<NodeId, (ComponentId, NodeId)>,
) -> Option<&'a Above> {
    above.get(&id).or_else(|| {
        let root = components.get(&id)?.view.as_deref()?.id();
        above.get(&owners.get(&root)?.0)
    })
}

/// Where `owner`, whose output sits at `above`, is in the window, for tree
/// order (see [`crate::command::Place`]).
fn place_of(
    owner: ComponentId,
    above: Option<&Above>,
    components: &HashMap<ComponentId, ComponentEntry>,
    parents: &HashMap<ComponentId, ComponentId>,
    paths: &HashMap<ComponentId, String>,
) -> crate::command::Place {
    let up = std::iter::successors(Some(owner), |id| parents.get(id).copied());
    let Some(above) = above else {
        let path = paths.get(&owner).cloned().unwrap_or_default();
        return (true, Vec::new(), Vec::new(), up.count(), path);
    };
    // Of two children of one parent, the one asked for last first: what it was
    // handed was asked for before it, and is in it.
    let asked = |id| std::cmp::Reverse(components.get(&id).map_or(0, |entry| entry.asked));
    let mut nest = up.map(asked).collect::<Vec<_>>();
    nest.reverse();
    (false, above.path.clone(), nest, 0, String::new())
}

/// The node `target` below `root` and the child indices leading to it, looked
/// at first where `known` says it was (`None`: not found).
fn find_subtree(
    root: &Node,
    target: NodeId,
    known: Option<Vec<usize>>,
) -> Option<(Vec<usize>, &Node)> {
    if root.id() == target {
        return Some((Vec::new(), root));
    }
    // Found in one search that stops at the target, then entered on that
    // one path, so only the containers on it stop sharing their children
    // with the cached outputs they came from (L3-F30).
    let is_there = |path: Vec<usize>| {
        let node = node_at(root, &path).filter(|node| node.id() == target)?;
        Some((path, node))
    };
    known.and_then(is_there).or_else(|| path_to(root, target).and_then(is_there))
}

/// The node at `path` (child indices) below `root`, if there is one.
pub(super) fn node_at<'a>(root: &'a Node, path: &[usize]) -> Option<&'a Node> {
    crate::perf::visit(path.len());
    path.iter().try_fold(root, |node, index| node.child_nodes().get(*index))
}

/// `root`, and the nodes on the way from it to the one at `path`.
fn nodes_along<'a>(root: &'a Node, path: &[usize]) -> impl Iterator<Item = &'a Node> {
    let mut node = root;
    let below = path.iter().map_while(move |index| {
        node = node.child_nodes().get(*index)?;
        Some(node)
    });
    std::iter::once(root).chain(below)
}

/// The node at `path` below `root`, if there is one.
fn node_at_mut<'a>(root: &'a mut Node, path: &[usize]) -> Option<&'a mut Node> {
    crate::perf::visit(path.len());
    path.iter().try_fold(root, |node, index| node.child_node_mut(*index))
}

/// The child indices leading from `root` to the node `target`, found
/// depth-first without recursion, stopping at the first match.
fn path_to(root: &Node, target: NodeId) -> Option<Vec<usize>> {
    let mut path: Vec<usize> = Vec::new();
    let mut nodes: Vec<&Node> = vec![root];
    let mut next_child: Vec<usize> = vec![0];
    while let Some(node) = nodes.last() {
        crate::perf::visit(1);
        if node.id() == target {
            return Some(path);
        }
        let index = *next_child.last().unwrap_or(&0);
        if let Some(child) = node.child_nodes().get(index) {
            if let Some(last) = next_child.last_mut() {
                *last += 1;
            }
            path.push(index);
            nodes.push(child);
            next_child.push(0);
        } else {
            nodes.pop();
            next_child.pop();
            path.pop();
        }
    }
    None
}

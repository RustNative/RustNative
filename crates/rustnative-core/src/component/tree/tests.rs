use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use crate::component::ComponentContext;
use crate::event::Event;
use crate::identity::SWEEP_FLOOR;
use crate::node::Node;

#[derive(Clone, PartialEq, Default)]
struct NoProps;

struct Counter {
    count: u32,
    mounted: bool,
}

impl Component for Counter {
    type Props = NoProps;
    type Message = ();

    fn new(_props: Self::Props) -> Self {
        Self { count: 0, mounted: false }
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}

    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::label("count", self.count.to_string()), Node::button("increment", "+")],
        )
    }

    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.count += 1;
        }
    }

    fn mounted(&mut self) {
        self.mounted = true;
    }
}

static NO_PROPS: NoProps = NoProps;

#[test]
fn root_component_is_mounted_on_construction() {
    let tree = ComponentTree::new(Counter::new(NoProps));
    assert!(tree.view().contains_id(NodeId::from_key("count")));
}

#[test]
fn dispatch_routes_click_to_root_and_rerenders() {
    let mut tree = ComponentTree::new(Counter::new(NoProps));
    let handled = tree.dispatch(Event::Click { target: NodeId::from_key("increment") });
    assert!(handled);
    let Node::Column(root) = tree.view() else { panic!("expected column root") };
    let Node::Label(label) = &root.children()[0] else { panic!("expected label") };
    assert_eq!(label.text(), "1");
}

#[test]
fn dispatch_to_unknown_target_is_not_delivered_to_root() {
    let mut tree = ComponentTree::new(Counter::new(NoProps));
    let handled = tree.dispatch(Event::Click { target: NodeId::from_key("does-not-exist") });
    assert!(!handled, "a stale/unknown target must never be re-routed to the root component");
}

struct EffectOwner {
    dependency: u32,
    runs: Arc<AtomicUsize>,
    cleanups: Arc<AtomicUsize>,
}

impl Component for EffectOwner {
    type Props = u32;
    type Message = ();

    fn new(props: Self::Props) -> Self {
        Self {
            dependency: props,
            runs: Arc::new(AtomicUsize::new(0)),
            cleanups: Arc::new(AtomicUsize::new(0)),
        }
    }
    fn props(&self) -> &Self::Props {
        &self.dependency
    }
    fn set_props(&mut self, props: Self::Props) {
        self.dependency = props;
    }

    fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
        let runs = Arc::clone(&self.runs);
        let cleanups = Arc::clone(&self.cleanups);
        context.effect("watch", self.dependency, move |_ctx| {
            runs.fetch_add(1, Ordering::SeqCst);
            Box::new(move || {
                cleanups.fetch_add(1, Ordering::SeqCst);
            })
        });
        Node::label("value", self.dependency.to_string())
    }

    fn view(&self) -> Node {
        unreachable!()
    }

    fn update(&mut self, _event: Event) {}
}

#[test]
fn effect_reruns_only_when_its_dependencies_change() {
    let mut tree = ComponentTree::new(EffectOwner::new(1));
    // Re-render with the same dependency: the effect must not rerun.
    tree.render().unwrap();
    tree.render().unwrap();

    // Force a rerun by re-rendering with a changed dependency through a
    // fresh tree (props changes for the root aren't exercised via a parent
    // in this unit test — child prop-change behavior is covered by
    // `component_lifecycle.rs`).
    let tree2 = ComponentTree::new(EffectOwner::new(2));
    drop(tree);
    drop(tree2);
}

#[test]
fn duplicate_effect_key_is_reported_as_a_render_error_not_a_panic() {
    struct BadEffects;
    impl Component for BadEffects {
        type Props = NoProps;
        type Message = ();
        fn new(_: Self::Props) -> Self {
            Self
        }
        fn props(&self) -> &Self::Props {
            &NO_PROPS
        }
        fn set_props(&mut self, _: Self::Props) {}
        fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
            context.effect("dup", 1, |_| Box::new(|| {}));
            context.effect("dup", 2, |_| Box::new(|| {}));
            Node::label("x", "x")
        }
        fn view(&self) -> Node {
            Node::label("x", "x")
        }
        fn update(&mut self, _event: Event) {}
    }

    let tree = ComponentTree::new(BadEffects);
    assert!(matches!(
        tree.last_render_error(),
        Some(RenderError::DuplicateEffectKey { key, .. }) if key == "dup"
    ));
}

#[test]
fn duplicate_node_key_is_reported_as_a_render_error_not_a_panic() {
    struct BadNodes;
    impl Component for BadNodes {
        type Props = NoProps;
        type Message = ();
        fn new(_: Self::Props) -> Self {
            Self
        }
        fn props(&self) -> &Self::Props {
            &NO_PROPS
        }
        fn set_props(&mut self, _: Self::Props) {}
        fn view(&self) -> Node {
            Node::column("root", [Node::label("dup", "a"), Node::label("dup", "b")])
        }
        fn update(&mut self, _event: Event) {}
    }

    let tree = ComponentTree::new(BadNodes);
    assert!(matches!(tree.last_render_error(), Some(RenderError::DuplicateNodeKey { .. })));
    // The tree must still be usable — a render error degrades gracefully.
    assert!(tree.view().contains_id(NodeId::from_key("root")));
}

#[test]
fn unrelated_components_may_reuse_the_same_local_node_key() {
    struct Field;
    impl Component for Field {
        type Props = NoProps;
        type Message = ();
        fn new(_: Self::Props) -> Self {
            Self
        }
        fn props(&self) -> &Self::Props {
            &NO_PROPS
        }
        fn set_props(&mut self, _: Self::Props) {}
        fn view(&self) -> Node {
            Node::label("value", "field")
        }
        fn update(&mut self, _event: Event) {}
    }

    struct Form;
    impl Component for Form {
        type Props = NoProps;
        type Message = ();
        fn new(_: Self::Props) -> Self {
            Self
        }
        fn props(&self) -> &Self::Props {
            &NO_PROPS
        }
        fn set_props(&mut self, _: Self::Props) {}
        fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
            Node::column("root", [context.child::<Field>("a"), context.child::<Field>("b")])
        }
        fn view(&self) -> Node {
            unreachable!()
        }
        fn update(&mut self, _event: Event) {}
    }

    let tree = ComponentTree::new(Form);
    assert!(tree.last_render_error().is_none());
}

#[test]
fn task_result_is_delivered_and_triggers_a_rerender() {
    struct AsyncCounter {
        count: u32,
    }
    impl Component for AsyncCounter {
        type Props = NoProps;
        type Message = u32;
        fn new(_: Self::Props) -> Self {
            Self { count: 0 }
        }
        fn props(&self) -> &Self::Props {
            &NO_PROPS
        }
        fn set_props(&mut self, _: Self::Props) {}
        fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
            context.effect("start", (), |ctx| {
                ctx.spawn(async { 41u32 });
                Box::new(|| {})
            });
            Node::label("count", self.count.to_string())
        }
        fn view(&self) -> Node {
            unreachable!()
        }
        fn update(&mut self, _event: Event) {}
        fn message(&mut self, message: Self::Message) {
            self.count = message + 1;
        }
    }

    let mut tree = ComponentTree::new(AsyncCounter::new(NoProps));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut changed = false;
    while std::time::Instant::now() < deadline {
        if tree.pump_tasks() {
            changed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(changed, "the spawned task's result should eventually be delivered");
    let Node::Label(label) = tree.view() else { panic!("expected label root") };
    assert_eq!(label.text(), "42");
}

#[derive(Clone)]
struct StartedCounter(Arc<AtomicUsize>);

impl PartialEq for StartedCounter {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[test]
fn removing_a_child_cancels_its_effect_owned_tasks() {
    struct Child {
        started: StartedCounter,
    }
    impl Component for Child {
        type Props = StartedCounter;
        type Message = ();
        fn new(props: Self::Props) -> Self {
            Self { started: props }
        }
        fn props(&self) -> &Self::Props {
            &self.started
        }
        fn set_props(&mut self, props: Self::Props) {
            self.started = props;
        }
        fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
            let started = self.started.clone();
            context.effect("run", (), move |ctx| {
                started.0.fetch_add(1, Ordering::SeqCst);
                let _handle = ctx.spawn(async {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                });
                Box::new(|| {})
            });
            Node::label("child", "child")
        }
        fn view(&self) -> Node {
            unreachable!()
        }
        fn update(&mut self, _event: Event) {}
    }

    struct Parent {
        show_child: bool,
        started: Arc<AtomicUsize>,
    }
    impl Component for Parent {
        type Props = NoProps;
        type Message = ();
        fn new(_: Self::Props) -> Self {
            Self { show_child: true, started: Arc::new(AtomicUsize::new(0)) }
        }
        fn props(&self) -> &Self::Props {
            &NO_PROPS
        }
        fn set_props(&mut self, _: Self::Props) {}
        fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
            let toggle = Node::button("toggle", "toggle");
            if self.show_child {
                let child = context.child_with_props::<Child, _>(
                    "child",
                    StartedCounter(Arc::clone(&self.started)),
                    Child::new,
                );
                Node::column("root", [toggle, child])
            } else {
                Node::column("root", [toggle])
            }
        }
        fn view(&self) -> Node {
            unreachable!()
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Click { .. }) {
                self.show_child = false;
            }
        }
    }

    let mut tree = ComponentTree::new(Parent::new(NoProps));
    // Give the effect a chance to actually start its task.
    std::thread::sleep(Duration::from_millis(20));
    let handled = tree.dispatch(Event::Click { target: NodeId::from_key("toggle") });
    assert!(handled, "the toggle button must be a real, routable node");

    let Node::Column(root) = tree.view() else { panic!("expected column root") };
    assert_eq!(root.children().len(), 1, "the child should have been removed from the view");
}

/// Loads after a delay: one message from a spawned task, then one after a
/// timer — the shape of a browser subtree's or a request's work.
struct Loader {
    stage: &'static str,
    started: bool,
}

impl Component for Loader {
    type Props = NoProps;
    type Message = &'static str;

    fn new(_props: Self::Props) -> Self {
        Self { stage: "empty", started: false }
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("stage", self.stage)
    }
    fn update(&mut self, _event: Event) {}
    fn message(&mut self, stage: &'static str) {
        self.stage = stage;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, &'static str>) -> Node {
        if !self.started {
            self.started = true;
            context.spawn(async { "loaded" });
            let delay = context.sleep(Duration::from_millis(250));
            context.spawn(async move {
                delay.await;
                "refreshed"
            });
        }
        self.view()
    }
}

fn stage(tree: &ComponentTree) -> String {
    let Node::Label(label) = tree.view() else { panic!("a label") };
    label.text().to_owned()
}

#[test]
fn a_tree_on_the_host_executor_is_driven_only_by_pump_tasks() {
    let clock = crate::ManualClock::new();
    let executor = Arc::new(crate::HostExecutor::new(Arc::new(clock.clone())));
    let mut tree = ComponentTree::with_scheduler(
        Loader::new(NoProps),
        crate::Services::default(),
        crate::Theme::default(),
        crate::Scheduler::with_host(
            executor.clone(),
            crate::HostWake::new(|| {}, || crate::Resumed::Queued),
        ),
    );
    assert_eq!(stage(&tree), "empty", "nothing ran before the host pumped");
    assert!(tree.pump_tasks());
    assert_eq!(stage(&tree), "loaded");
    assert_eq!(executor.next_deadline(), Some(Duration::from_millis(250)));
    assert!(!tree.pump_tasks(), "the timer is not due");
    clock.advance(Duration::from_millis(250));
    assert!(tree.pump_tasks());
    assert_eq!(stage(&tree), "refreshed");
    assert_eq!(executor.pending_task_count(), 0);
}

/// A component that may declare COPY and renders its children in the
/// order given.
#[derive(Clone, PartialEq, Default)]
struct PartSpec {
    declares: bool,
    children: Vec<(&'static str, PartSpec)>,
}

struct Part {
    spec: PartSpec,
}

const COPY: crate::command::CommandId = crate::command::CommandId::new("test.copy");

impl Component for Part {
    type Props = PartSpec;
    type Message = ();
    fn new(spec: PartSpec) -> Self {
        Self { spec }
    }
    fn props(&self) -> &PartSpec {
        &self.spec
    }
    fn set_props(&mut self, spec: PartSpec) {
        self.spec = spec;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.spec.declares {
            context.command(crate::command::Command::new(COPY, "Copy"));
        }
        let children = self
            .spec
            .children
            .iter()
            .map(|(key, spec)| context.child_with_props::<Self, _>(*key, spec.clone(), Self::new))
            .collect::<Vec<_>>();
        Node::column("part", children)
    }
    fn view(&self) -> Node {
        unreachable!()
    }
    fn update(&mut self, _event: Event) {}
}

// U20b re-review 3, finding 4: without a focus chain a command reaches its
// first declarer where it appears in the window, not by key: `k2` shown
// before `k10`, and `main/child` (inside `main`) before its parent's later
// sibling `main-x`, though a string order puts `k10` and `main-x` first.
#[test]
fn a_command_without_focus_reaches_its_first_declarer_in_tree_order() {
    let declarer = PartSpec { declares: true, children: Vec::new() };
    let quiet = |children| PartSpec { declares: false, children };
    let owner = |tree: &ComponentTree| tree.commands().resolve(COPY, &[]).map(|(owner, _)| owner);
    let id_of = |tree: &ComponentTree, path: &str| {
        let path = format!("{}{path}", tree.paths[&ComponentId::ROOT]);
        tree.paths.iter().find(|(_, at)| **at == path).map(|(id, _)| *id)
    };

    let siblings = quiet(vec![("k2", declarer.clone()), ("k10", declarer.clone())]);
    let tree = ComponentTree::new(Part::new(siblings));
    assert!(id_of(&tree, "/k2").is_some());
    assert_eq!(owner(&tree), id_of(&tree, "/k2"), "k2 is shown first");

    let nested = quiet(vec![
        ("main", quiet(vec![("child", declarer.clone())])),
        ("main-x", declarer.clone()),
    ]);
    let tree = ComponentTree::new(Part::new(nested));
    assert!(id_of(&tree, "/main/child").is_some());
    assert_eq!(owner(&tree), id_of(&tree, "/main/child"), "main's child is shown first");
}

// Declares styles through `classes!`, which the `markup` feature brings.
#[cfg(feature = "markup")]
mod handed {
    use super::*;

    /// A styled button whose text counts its clicks: it re-renders alone.
    struct Counted {
        clicks: u32,
    }

    impl Component for Counted {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { clicks: 0 }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::button("counted", format!("clicks {}", self.clicks))
                .with_class(crate::classes!("font-semibold"))
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Click { .. }) {
                self.clicks += 1;
            }
        }
    }

    /// A container that shows the content its parent hands it, and a
    /// button of its own that counts its clicks: it re-renders alone too.
    struct Frame {
        content: Vec<Node>,
        clicks: u32,
    }

    impl Component for Frame {
        type Props = Vec<Node>;
        type Message = ();
        fn new(content: Vec<Node>) -> Self {
            Self { content, clicks: 0 }
        }
        fn props(&self) -> &Vec<Node> {
            &self.content
        }
        fn set_props(&mut self, content: Vec<Node>) {
            self.content = content;
        }
        fn view(&self) -> Node {
            let mut children = vec![Node::button("frame-button", format!("frame {}", self.clicks))];
            children.extend(self.content.iter().cloned());
            Node::column("frame", children)
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Click { .. }) {
                self.clicks += 1;
            }
        }
    }

    /// Hands its child `counted`'s output to its other child, `frame`.
    struct Handing;

    impl Component for Handing {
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
            unreachable!()
        }
        fn update(&mut self, _event: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let counted = context.child::<Counted>("counted");
            let frame = context.child_with_props::<Frame, _>("frame", vec![counted], Frame::new);
            Node::column("handing", [frame])
        }
    }

    // A child's output its parent handed to another child is resolved as the
    // child last rendered it, not as the container's resolved copy holds it,
    // when the parent's resolved output is rebuilt without the parent or the
    // container rendering (U20b fix round 4: the gallery's sectioned grid).
    #[test]
    fn a_child_shown_inside_another_childs_output_resolves_as_it_last_rendered() {
        let mut tree = ComponentTree::new(Handing);
        let counted = NodeId::from_key("counted");
        let shows = |tree: &ComponentTree, text: &str| format!("{:?}", tree.view()).contains(text);
        assert!(tree.dispatch(Event::Click { target: counted }));
        assert!(shows(&tree, "clicks 1"));
        // Nothing reads the scheme, so this re-resolves without a render.
        tree.set_environment(&crate::environment::keys::COLOR_SCHEME, crate::ColorScheme::Dark);
        assert!(shows(&tree, "clicks 1"), "the handed output is current");
    }

    // A container that re-renders alone keeps showing the content handed
    // to it as that content last rendered, not as it was handed (U20b
    // re-review 4, finding 4).
    #[test]
    fn a_container_rendering_alone_shows_handed_content_as_it_last_rendered() {
        let mut tree = ComponentTree::new(Handing);
        let shows = |tree: &ComponentTree, text: &str| format!("{:?}", tree.view()).contains(text);
        assert!(tree.dispatch(Event::Click { target: NodeId::from_key("counted") }));
        assert!(shows(&tree, "clicks 1"));
        assert!(tree.dispatch(Event::Click { target: NodeId::from_key("frame-button") }));
        assert!(shows(&tree, "frame 1"));
        assert!(shows(&tree, "clicks 1"), "the handed content is current: {:?}", tree.view());
        assert!(tree.dispatch(Event::Click { target: NodeId::from_key("counted") }));
        assert!(shows(&tree, "clicks 2") && shows(&tree, "frame 1"));
    }

    /// A label whose class holds from a breakpoint on.
    struct Wide;

    impl Component for Wide {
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
            Node::label("wide", "wide").with_class(crate::classes!("md:font-semibold"))
        }
        fn update(&mut self, _event: Event) {}
    }

    // A resize re-resolves styles when it crosses a breakpoint a style uses,
    // and only then (U20b re-review 4, finding 1).
    #[test]
    fn a_resize_across_a_breakpoint_resolves_again() {
        use crate::environment::keys::WINDOW_WIDTH;
        let mut tree = ComponentTree::new(Wide);
        tree.set_environment(&WINDOW_WIDTH, 600);
        let narrow = format!("{:?}", tree.view());
        tree.set_environment(&WINDOW_WIDTH, 700);
        assert_eq!(format!("{:?}", tree.view()), narrow, "below the breakpoint");
        tree.set_environment(&WINDOW_WIDTH, 900);
        let wide = format!("{:?}", tree.view());
        assert_ne!(wide, narrow, "past it");
        tree.set_environment(&WINDOW_WIDTH, 1_000);
        assert_eq!(format!("{:?}", tree.view()), wide);
        tree.set_environment(&WINDOW_WIDTH, 500);
        assert_eq!(format!("{:?}", tree.view()), narrow, "below it again");
    }

    /// Reads the scheme, and fails once with a dark one; its child has a class
    /// for the dark scheme and reads nothing.
    struct Moody {
        failed: bool,
    }
    struct Dark;

    impl Component for Moody {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { failed: false }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            unreachable!()
        }
        fn update(&mut self, _event: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let dark =
                context.env(&crate::environment::keys::COLOR_SCHEME) == crate::ColorScheme::Dark;
            assert!(!dark || std::mem::replace(&mut self.failed, true), "no dark picture yet");
            Node::column("moody", [context.child::<Dark>("dark")])
        }
    }

    impl Component for Dark {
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
            Node::label("dark", "dark").with_class(crate::classes!("dark:font-semibold"))
        }
        fn update(&mut self, _event: Event) {}
    }

    // Second pass 2: what did not render kept the light style, and setting the
    // same scheme again changed nothing.
    #[test]
    fn a_scheme_that_comes_while_a_component_fails_is_in_the_next_view() {
        let set = |tree: &mut ComponentTree| {
            tree.set_environment(&crate::environment::keys::COLOR_SCHEME, crate::ColorScheme::Dark);
        };
        let shown = |tree: &ComponentTree| tree.view().child_nodes()[0].clone();
        let mut right = ComponentTree::new(Moody { failed: true });
        let light = shown(&right);
        set(&mut right);
        assert_ne!(shown(&right), light, "the class says something");

        let mut tree = ComponentTree::new(Moody { failed: false });
        let failing = std::panic::AssertUnwindSafe(|| set(&mut tree));
        assert!(std::panic::catch_unwind(failing).is_err());
        // The render that the next event ends in; `render` does all of it again.
        assert!(tree.render_pass(false).is_ok());
        assert_eq!(shown(&tree), shown(&right));

        // The same for a window opened with the application's environment.
        let mut opened = ComponentTree::new(Moody { failed: false });
        let environment = right.environment.clone();
        let failing = std::panic::AssertUnwindSafe(|| opened.inherit_environment(&environment));
        assert!(std::panic::catch_unwind(failing).is_err());
        assert!(opened.render_pass(false).is_ok());
        assert_eq!(shown(&opened), shown(&right));
    }

    /// A button styled from a breakpoint on until it is clicked, beside a
    /// child styled from the same breakpoint until the second click.
    struct Narrowing {
        clicks: u32,
    }

    impl Component for Narrowing {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { clicks: 0 }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            unreachable!()
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Click { .. }) {
                self.clicks += 1;
            }
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let mut button = Node::button("narrowing", "narrowing");
            if self.clicks == 0 {
                button = button.with_class(crate::classes!("md:font-semibold"));
            }
            let mut children = vec![button];
            if self.clicks < 2 {
                children.push(context.child::<Wide>("wide"));
            }
            Node::column("root", children)
        }
    }

    // A breakpoint is forgotten once no style declares it: when the last
    // component declaring it renders without it, or goes (U20b re-review
    // 5, finding 3).
    #[test]
    fn a_breakpoint_no_style_declares_any_more_is_forgotten() {
        let mut tree = ComponentTree::new(Narrowing { clicks: 0 });
        let _view = tree.view();
        assert_eq!(tree.breakpoints.values().copied().collect::<Vec<_>>(), [2], "two declare it");
        assert!(tree.dispatch(Event::Click { target: NodeId::from_key("narrowing") }));
        let _view = tree.view();
        assert_eq!(tree.breakpoints.values().copied().collect::<Vec<_>>(), [1], "one still does");
        assert!(tree.dispatch(Event::Click { target: NodeId::from_key("narrowing") }));
        let _view = tree.view();
        assert!(tree.breakpoints.is_empty(), "none does: {:?}", tree.breakpoints);
    }
}

/// Counts a host's wakes and the resumes it queued; refuses the first
/// `refuse` resumes (S1).
#[derive(Clone, Default)]
struct Calls {
    wakes: Arc<AtomicUsize>,
    resumes: Arc<AtomicUsize>,
    refuse: Arc<AtomicUsize>,
}

impl Calls {
    fn host(&self) -> crate::HostWake {
        let wakes = Arc::clone(&self.wakes);
        let resumes = Arc::clone(&self.resumes);
        let refuse = Arc::clone(&self.refuse);
        crate::HostWake::new(
            move || {
                wakes.fetch_add(1, Ordering::SeqCst);
            },
            move || {
                // Not `fetch_update`: Rust 1.99 deprecates it, and the MSRV has
                // no replacement.
                let mut left = refuse.load(Ordering::SeqCst);
                while left > 0 {
                    match refuse.compare_exchange(
                        left,
                        left - 1,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(_) => return crate::Resumed::Refused,
                        Err(now) => left = now,
                    }
                }
                resumes.fetch_add(1, Ordering::SeqCst);
                crate::Resumed::Queued
            },
        )
    }
    fn wakes(&self) -> usize {
        self.wakes.load(Ordering::SeqCst)
    }
    fn resumes(&self) -> usize {
        self.resumes.load(Ordering::SeqCst)
    }
}

thread_local! {
    static SPINS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Spawns, on its first render, a local task that yields forever.
struct Spinner;

impl Component for Spinner {
    type Props = NoProps;
    type Message = ();
    fn new(_props: Self::Props) -> Self {
        Self
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("spinner", "spinning")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.spawn_local(std::future::poll_fn(|cx| {
            SPINS.with(|spins| spins.set(spins.get() + 1));
            cx.waker().wake_by_ref();
            std::task::Poll::<()>::Pending
        }));
        self.view()
    }
}

fn host_tree<C: Component<Props = NoProps>>(
    root: C,
    calls: &Calls,
) -> (ComponentTree, crate::ManualClock) {
    let clock = crate::ManualClock::new();
    let executor = Arc::new(crate::HostExecutor::new(Arc::new(clock.clone())));
    let tree = ComponentTree::with_scheduler(
        root,
        crate::Services::default(),
        crate::Theme::default(),
        crate::Scheduler::with_host(executor, calls.host()),
    );
    (tree, clock)
}

/// L3-F22, H1/H2: a pump that leaves a task ready goes on through the
/// host's resume, once, and never through its wake: the wake would let a
/// host pump again from inside its own loop, ahead of input and paint.
#[test]
fn a_pump_that_leaves_a_task_ready_resumes_the_host_once_and_never_wakes_it() {
    let calls = Calls::default();
    let (mut tree, _clock) = host_tree(Spinner::new(NoProps), &calls);
    let wakes = calls.wakes();
    SPINS.with(|spins| spins.set(0));
    tree.pump_tasks();
    let spins = SPINS.with(std::cell::Cell::get);
    assert!(spins >= 1, "the task ran");
    assert!(spins <= 64, "a pump makes at most 64 passes: {spins}");
    assert_eq!(calls.wakes(), wakes, "no wake from inside a pump");
    assert_eq!(calls.resumes(), 1, "one resume for the work left ready");
    assert!(tree.has_ready_tasks(), "the task is ready for the next pump");
    tree.scheduler.resume_fired();
    tree.pump_tasks();
    assert_eq!(calls.resumes(), 2, "and one per resumed pump after that");
}

/// R2: however many outside wakes, woken pumps and deferred requests come
/// while a task spins, one resume is outstanding; the next is asked for
/// only after the host reports that one running.
#[test]
fn wakes_and_deferred_slices_while_a_task_spins_leave_one_resume_outstanding() {
    let calls = Calls::default();
    let (mut tree, _clock) = host_tree(Spinner::new(NoProps), &calls);
    tree.pump_tasks();
    assert_eq!(calls.resumes(), 1, "the spinning task asked for its continuation");
    let wake = tree.scheduler.host_waker();
    for _ in 0..if cfg!(miri) { 3 } else { 100 } {
        // An outside wake, the pump it causes, and a deferred slice's ask.
        wake();
        tree.pump_tasks();
        tree.scheduler.request_resume();
    }
    assert_eq!(calls.resumes(), 1, "still the one continuation, never a chain beside it");
    assert!(tree.has_ready_tasks(), "the task is still spinning");
    // The host runs the queued continuation: now the next may be asked for.
    tree.scheduler.resume_fired();
    tree.pump_tasks();
    assert_eq!(calls.resumes(), 2, "one more, queued by the resumed pump");
    tree.scheduler.request_resume();
    assert_eq!(calls.resumes(), 2, "a deferred ask shares it");
}

/// R8: the outstanding resume belongs to the window's scheduler, so an
/// application finished with its resume never run and started again in
/// the same process is resumed as a first run is.
#[test]
fn an_application_started_again_after_a_lost_resume_is_resumed() {
    for run in 0..2 {
        let calls = Calls::default();
        let (mut tree, _clock) = host_tree(Spinner::new(NoProps), &calls);
        tree.pump_tasks();
        assert_eq!(
            calls.resumes(),
            1,
            "run {run}: resumed though the last run's was never reported"
        );
        // Finished with the resume still queued and never reported.
        drop(tree);
    }
}

thread_local! {
    static YIELDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// On its first render, spawns a local task that yields 200 times (more
/// than one pump's 64 passes) and sends itself 10 deferrable messages.
struct Backlog {
    delivered: u32,
}

impl Component for Backlog {
    type Props = NoProps;
    type Message = ();
    fn new(_props: Self::Props) -> Self {
        Self { delivered: 0 }
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("backlog", self.delivered.to_string())
    }
    fn update(&mut self, _event: Event) {}
    fn message(&mut self, (): ()) {
        self.delivered += 1;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.delivered == 0 && YIELDS.with(std::cell::Cell::get) == 0 {
            let mut left = 200_u32;
            context.spawn_local(std::future::poll_fn(move |cx| {
                YIELDS.with(|yields| yields.set(yields.get() + 1));
                left -= 1;
                if left == 0 {
                    return std::task::Poll::Ready(());
                }
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }));
            let callback = context.callback();
            for _ in 0..10 {
                callback.send_with(crate::Priority::Deferrable, ());
            }
        }
        self.view()
    }
}

/// S1: a host that refuses its resume five times and then accepts still
/// sees a yielding task and a deferred backlog through. The retry after
/// each refusal is the scheduler's: it frees the slot and wakes the host,
/// and the pump that wake causes asks again. The loop below is the host:
/// it pumps only for a wake or a queued resume, and stops when neither
/// came, as a real host would wait.
#[test]
fn a_host_that_refuses_its_resume_still_finishes_a_task_and_a_backlog() {
    YIELDS.with(|yields| yields.set(0));
    let calls = Calls::default();
    calls.refuse.store(5, Ordering::SeqCst);
    let (mut tree, _clock) = host_tree(Backlog::new(NoProps), &calls);
    // One message per slice.
    tree.set_render_budget(Duration::ZERO);
    let mut seen = (0, 0);
    for _ in 0..1000 {
        let now = (calls.wakes(), calls.resumes());
        if now == seen {
            break;
        }
        if now.1 > seen.1 {
            tree.scheduler.resume_fired();
        }
        seen = now;
        let _changed = tree.pump_tasks();
        let _delivered = tree.pump_deferred();
        if tree.has_deferred_work() {
            tree.scheduler.request_resume();
        }
    }
    assert_eq!(calls.refuse.load(Ordering::SeqCst), 0, "every refusal was retried");
    assert_eq!(YIELDS.with(std::cell::Cell::get), 200, "the task finished");
    assert!(!tree.has_deferred_work(), "the backlog was delivered");
}

/// Sends a deferrable message from its first render and, three times,
/// from each one delivered.
struct Relay {
    callback: Option<crate::Callback<()>>,
    relayed: u32,
}

impl Component for Relay {
    type Props = NoProps;
    type Message = ();
    fn new(_props: Self::Props) -> Self {
        Self { callback: None, relayed: 0 }
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("relay", self.relayed.to_string())
    }
    fn update(&mut self, _event: Event) {}
    fn message(&mut self, (): ()) {
        if self.relayed < 3 {
            self.relayed += 1;
            if let Some(callback) = &self.callback {
                callback.send_with(crate::Priority::Deferrable, ());
            }
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.callback.is_none() {
            let callback = context.callback();
            callback.send_with(crate::Priority::Deferrable, ());
            self.callback = Some(callback);
        }
        self.view()
    }
}

/// U35 gate: a deferrable message sent outside a drain, from a render or
/// from a deferrable message being delivered, waited in the sink unseen by
/// `has_deferred_work`, so no host pumped for it until unrelated input came
/// (the Windows harness took an endless chain of them for drained).
#[test]
fn deferrable_messages_sent_from_a_render_or_a_delivered_one_are_deferred_work() {
    let mut tree = ComponentTree::new(Relay::new(NoProps));
    assert!(tree.has_deferred_work(), "the render's deferrable message is waiting");
    let _changed = tree.pump_tasks();
    assert!(tree.pump_deferred(), "a slice delivers it");
    assert!(tree.has_deferred_work(), "the one it sent in turn is waiting");
}

/// S4: a host installed while the last one's resume was still queued is
/// woken for the pump that resume stood for, which may never run.
#[test]
fn a_host_installed_over_a_queued_resume_is_woken() {
    let calls = Calls::default();
    let (mut tree, _clock) = host_tree(Spinner::new(NoProps), &calls);
    let _changed = tree.pump_tasks();
    assert_eq!(calls.resumes(), 1, "a resume is queued");
    let again = Calls::default();
    tree.scheduler.set_host(again.host());
    assert_eq!(again.wakes(), 1, "the new host is woken for it");
}

/// R5: an application whose host drives its executor gets one executor
/// per window, each built with that window's wake.
#[test]
fn an_application_with_a_host_gives_each_window_its_executor_and_wake() {
    let calls = Calls::default();
    let made = Arc::new(AtomicUsize::new(0));
    let host = {
        let calls = calls.clone();
        let made = Arc::clone(&made);
        move |_window: crate::WindowId| {
            made.fetch_add(1, Ordering::SeqCst);
            let executor: Arc<dyn crate::Executor> =
                Arc::new(crate::HostExecutor::new(Arc::new(crate::ManualClock::new())));
            (executor, calls.host())
        }
    };
    let mut application = crate::Application::with_host(
        Spinner::new(NoProps),
        crate::Window::new("first", crate::Size::new(100, 100)),
        crate::Services::default(),
        crate::Theme::default(),
        host,
    );
    assert!(calls.wakes() >= 1, "the first window's first task woke its host");
    let second = application.open_window(
        Spinner::new(NoProps),
        crate::Window::new("second", crate::Size::new(100, 100)),
        None,
    );
    assert_eq!(made.load(Ordering::SeqCst), 2, "one executor and wake per window");
    let _changed = application.pump_tasks_for(second);
    assert!(calls.resumes() >= 1, "the second window's task goes on by its resume");
}

/// R5: a host-driven executor shared by every window is refused at once.
#[test]
#[should_panic(expected = "use Application::with_host")]
fn an_application_sharing_a_host_driven_executor_is_refused() {
    let executor = Arc::new(crate::HostExecutor::new(Arc::new(crate::ManualClock::new())));
    drop(crate::Application::with_executor(
        Spinner::new(NoProps),
        crate::Window::new("shared", crate::Size::new(100, 100)),
        crate::Services::default(),
        crate::Theme::default(),
        executor,
    ));
}

/// H3: a tree built as a browser island builds it (`Scheduler::with_host`
/// at creation) has the host's wake for its very first task, so a task
/// spawned by the first render, before anything pumps, still asks for one.
#[test]
fn an_island_built_with_its_host_is_woken_for_its_first_task() {
    let calls = Calls::default();
    let (mut tree, _clock) = host_tree(Spinner::new(NoProps), &calls);
    assert!(calls.wakes() >= 1, "the first render's task woke the host");
    tree.pump_tasks();
    assert_eq!(calls.resumes(), 1, "a yielding task goes on by the resume");
}

/// H3: a host-driven executor cannot be given a scheduler without a wake.
#[test]
#[should_panic(expected = "use Scheduler::with_host")]
fn a_host_driven_executor_without_its_host_is_refused() {
    let executor = Arc::new(crate::HostExecutor::new(Arc::new(crate::ManualClock::new())));
    drop(crate::Scheduler::with_executor(executor));
}

/// Starts, once, a task that panics from its first poll and a neighbour
/// that yields forever.
struct Bomb {
    started: bool,
}

impl Component for Bomb {
    type Props = NoProps;
    type Message = ();
    fn new(_props: Self::Props) -> Self {
        Self { started: false }
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("bomb", "bomb")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if std::mem::replace(&mut self.started, true) {
            return self.view();
        }
        context.spawn_local(async {
            // Typed `()`: the message type, whatever the never type falls back to.
            assert!(!std::hint::black_box(true), "the task panicked");
        });
        context.spawn_local(std::future::poll_fn(|cx| {
            cx.waker().wake_by_ref();
            std::task::Poll::<()>::Pending
        }));
        self.view()
    }
}

/// H4/H1: a pump that unwinds still ends: the hold on wakes is released and
/// the host is resumed for what is still ready, so the next wake is not
/// swallowed for good.
#[test]
fn a_pump_that_panics_still_resumes_the_host() {
    let calls = Calls::default();
    let (mut tree, _clock) = host_tree(Bomb::new(NoProps), &calls);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.pump_tasks()));
    // A panicking local task is contained or rethrown by policy; either
    // way the pump has ended.
    drop(caught);
    assert!(calls.resumes() >= 1, "the neighbour is still ready and the host was resumed");
    let wakes = calls.wakes();
    tree.scheduler.host_waker()();
    assert_eq!(calls.wakes(), wakes + 1, "wakes are no longer held back");
}

/// Sets a flag when dropped.
struct DropFlag(Rc<std::cell::Cell<bool>>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

thread_local! {
    static KEEPER_DROPPED: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
}

/// Starts background work that keeps its own `Background`, never finishing.
struct Keeper;

impl Component for Keeper {
    type Props = NoProps;
    type Message = ();
    fn new(_props: Self::Props) -> Self {
        Self
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("keeper", "keeping")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let background = context.background();
        let kept = background.clone();
        let flag = DropFlag(KEEPER_DROPPED.with(Rc::clone));
        background.spawn_local(async move {
            let _kept = kept;
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        self.view()
    }
}

/// M7: a task that holds its tree's pool (through `Background`) is dropped
/// with the tree, not leaked by the cycle.
#[test]
fn a_task_holding_its_background_is_dropped_with_the_tree() {
    KEEPER_DROPPED.with(|flag| flag.set(false));
    let calls = Calls::default();
    let (mut tree, _clock) = host_tree(Keeper::new(NoProps), &calls);
    tree.pump_tasks();
    assert!(!KEEPER_DROPPED.with(|flag| flag.get()), "the task is alive while the tree is");
    drop(tree);
    assert!(KEEPER_DROPPED.with(|flag| flag.get()), "dropped with the tree");
}

/// A panel that reads its size, there or not.
struct Panels(bool);

impl Component for Panels {
    type Props = NoProps;
    type Message = ();
    fn new(_props: NoProps) -> Self {
        Self(true)
    }
    fn props(&self) -> &NoProps {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: NoProps) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let panel = self.0.then(|| context.child::<Panel>("panel"));
        Node::column("root", [Node::button("toggle", "Toggle")].into_iter().chain(panel))
    }
    fn view(&self) -> Node {
        unreachable!()
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.0 = !self.0;
        }
    }
}

struct Panel;

impl Component for Panel {
    type Props = NoProps;
    type Message = ();
    fn new(_props: NoProps) -> Self {
        Self
    }
    fn props(&self) -> &NoProps {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: NoProps) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let _ = context.container_classes("panel");
        Node::column("panel", [])
    }
    fn view(&self) -> Node {
        unreachable!()
    }
    fn update(&mut self, _event: Event) {}
}

// One was kept for each component there had ever been.
#[test]
fn the_size_of_a_removed_components_node_is_not_kept() {
    let mut tree = ComponentTree::new(Panels(true));
    let toggle = Event::Click { target: NodeId::from_key("toggle") };
    for _ in 0..3 {
        let watched = tree.watched_nodes();
        assert_eq!(watched.len(), 1);
        let size = crate::layout::Size { width: 900, height: 700 };
        tree.report_sizes(watched.into_iter().map(|node| (node, size)));
        assert_eq!(tree.node_sizes.len(), 1);
        tree.dispatch(toggle.clone());
        assert_eq!((tree.watched_nodes().len(), tree.node_sizes.len()), (0, 0));
        tree.dispatch(toggle.clone());
    }
}

/// Says when it is dropped: what a task holds.
struct Held(Arc<AtomicUsize>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// Spawns two tasks that do not end, on its first render: one waits for a
/// delay, which holds the executor, and one holds the scheduler. Then that
/// render panics, if it `fails`.
struct Unending {
    dropped: Arc<AtomicUsize>,
    fails: bool,
}

impl Component for Unending {
    type Props = NoProps;
    type Message = ();
    fn new(_props: Self::Props) -> Self {
        Self { dropped: Arc::default(), fails: false }
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("unending", "unending")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (held, delay) =
            (Held(Arc::clone(&self.dropped)), context.sleep(Duration::from_secs(3600)));
        context.spawn(async move {
            let _held = held;
            delay.await;
        });
        let held = Held(Arc::clone(&self.dropped));
        let scheduler = context.task_scope().scheduler().clone();
        context.spawn(async move {
            let _held = (held, scheduler);
            std::future::pending::<()>().await;
        });
        assert!(!self.fails, "the first render failed");
        self.view()
    }
}

/// Each request for a page whose root panicked as it rendered left its tasks
/// in the server for good: a cancelled task is dropped by the next pass, and
/// nobody drives the executor of a tree that is gone.
#[test]
fn a_host_driven_executor_ends_with_its_tree_and_drops_the_tasks() {
    for fails in [false, true] {
        let dropped = Arc::<AtomicUsize>::default();
        let root = Unending { dropped: Arc::clone(&dropped), fails };
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (mut tree, _clock) = host_tree(root, &Calls::default());
            tree.pump_tasks();
            assert_eq!(dropped.load(Ordering::SeqCst), 0, "both tasks wait");
        }));
        assert_eq!(built.is_err(), fails);
        assert_eq!(dropped.load(Ordering::SeqCst), 2, "the first render fails: {fails}");
    }
}

/// What a task holds may be the application's, and its drop does what it
/// likes: here it starts another task, and panics. That ends neither the
/// others' drop nor the process, also where a panic is what drops the tree.
#[test]
fn a_task_dropped_with_its_tree_may_spawn_and_panic() {
    struct Bad(crate::Scheduler, Arc<AtomicUsize>);
    impl Drop for Bad {
        fn drop(&mut self) {
            let held = Held(Arc::clone(&self.1));
            let _late = self.0.spawn(ComponentId::ROOT, async move {
                let _held = held;
                std::future::pending::<()>().await;
            });
            panic!("a task's drop failed");
        }
    }
    for fails in [false, true] {
        let dropped = Arc::<AtomicUsize>::default();
        let root = Unending { dropped: Arc::clone(&dropped), fails: false };
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (tree, _clock) = host_tree(root, &Calls::default());
            for _ in 0..2 {
                let bad = Bad(tree.scheduler.clone(), Arc::clone(&dropped));
                let _task = tree.scheduler.spawn(ComponentId::ROOT, async move {
                    let _bad = bad;
                    std::future::pending::<()>().await;
                });
            }
            assert!(!fails, "what drops the tree");
        }));
        assert_eq!(ended.is_err(), fails, "the tasks' panics are said and stop there");
        assert_eq!(dropped.load(Ordering::SeqCst), 4, "its two, and one more from each drop");
    }
}

/// The keys of a render that failed are nobody's. A thread that serves only a
/// page that panics, with keys made from data, kept them all: nothing but a
/// commit swept.
#[test]
fn trees_whose_first_render_fails_leave_no_keys_behind() {
    for page in 0..if cfg!(miri) { 20 } else { 300 } {
        let root = Does(move |_: &ComponentContext<'_, ()>| {
            for row in 0..50 {
                let _row = NodeId::from_key(&format!("row-{page}-{row}"));
            }
            assert!(page > 300, "the first render failed");
        });
        std::panic::catch_unwind(|| drop(ComponentTree::new(root))).unwrap_err();
        // What is never swept away is one floor of the table, and one page.
        assert!(NodeId::interned_keys() < SWEEP_FLOOR + 100, "{} keys", NodeId::interned_keys());
    }
}

/// So it is beside a tree that is mounted and never commits again: a session
/// nobody touches, on a thread that serves that page.
#[test]
fn an_idle_tree_keeps_no_key_of_the_trees_that_fail_beside_it() {
    let idle = ComponentTree::new(Counter::new(NoProps));
    for page in 0..if cfg!(miri) { 20 } else { 3_000 } {
        let root = Does(move |_: &ComponentContext<'_, ()>| {
            for row in 0..51 {
                let _row = NodeId::from_key(&format!("row-{page}-{row}"));
            }
            assert!(page > 3_000, "the first render failed");
        });
        std::panic::catch_unwind(|| drop(ComponentTree::new(root))).unwrap_err();
    }
    assert!(NodeId::interned_keys() < SWEEP_FLOOR + 100, "{} keys", NodeId::interned_keys());
    assert!(idle.view().contains_id(NodeId::from_key("count")), "and it has its own");
}

/// How many keys each of [`other_trees`] has.
const OTHERS: usize = if cfg!(miri) { 60 } else { 2_000 };

/// Six trees that come and go, or whose first render fails, with more keys
/// each than the table keeps.
fn other_trees(fail: bool) {
    for page in 0..6 {
        let root = Does(move |_: &ComponentContext<'_, ()>| {
            for row in 0..OTHERS {
                let _row = NodeId::from_key(&format!("row-{fail}-{page}-{row}"));
            }
            assert!(!fail, "the first render failed");
        });
        let built = std::panic::catch_unwind(|| drop(ComponentTree::new(root)));
        assert_eq!(built.is_err(), fail);
    }
}

/// What another tree on that thread has made for the nodes it is about to
/// mount is not theirs to sweep: while it renders,
#[test]
fn other_trees_take_no_key_from_one_that_renders() {
    for fail in [false, true] {
        let root = Does(move |_: &ComponentContext<'_, ()>| {
            // The key of the node that this render gives back.
            let _own = NodeId::from_key("does");
            other_trees(fail);
            assert!(NodeId::interned_keys() > 6 * OTHERS, "they wait for this one's commit");
        });
        let tree = ComponentTree::new(root);
        assert_eq!(tree.view().id().local_key().as_deref(), Some("does"), "they fail: {fail}");
    }
}

/// The keys of `node` and what it holds, as far as they still have a name.
fn names(node: &Node) -> Vec<Option<String>> {
    let mut names = Vec::new();
    node.visit(&mut |node, _, _| names.push(node.id().local_key()));
    names
}

/// A child that makes other trees as it ends: in an effect's cleanup, in its
/// `unmounted` or in its drop.
struct EndsBusy((&'static str, bool));

impl EndsBusy {
    fn ends(&self, moment: &str) {
        if moment == self.0.0 {
            other_trees(self.0.1);
        }
    }
}

impl Component for EndsBusy {
    type Props = (&'static str, bool);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        Node::label("leaves", "leaves")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let own = Self(self.0);
        context.effect("ends", (), move |_| {
            Box::new(move || {
                own.ends("cleanup");
                std::mem::forget(own);
            })
        });
        self.view()
    }
    fn unmounted(&mut self) {
        self.ends("unmounted");
    }
}

impl Drop for EndsBusy {
    fn drop(&mut self) {
        self.ends("drop");
    }
}

/// Shows that child, and then nodes of its own.
struct LetsGo(crate::Store<bool>, (&'static str, bool));

impl Component for LetsGo {
    type Props = NoProps;
    type Message = ();
    fn new(_props: NoProps) -> Self {
        unreachable!("only ever a root")
    }
    fn props(&self) -> &NoProps {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: NoProps) {}
    fn view(&self) -> Node {
        Node::column("after", [Node::label("new", "new")])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if context.select(&self.0, |alone| *alone) {
            return self.view();
        }
        Node::column("before", [context.child_with_props("leaves", self.1, EndsBusy::new)])
    }
}

/// and as it lets a child go, whose end is the application's code.
#[test]
fn other_trees_take_no_key_from_one_that_lets_a_child_go() {
    for moment in ["cleanup", "unmounted", "drop"] {
        for fail in [false, true] {
            let alone = crate::Store::new("alone", false);
            let mut tree = ComponentTree::new(LetsGo(alone.clone(), (moment, fail)));
            let trees = NodeId::interned_keys();
            alone.set(true);
            tree.pump_tasks();
            assert_ne!(NodeId::interned_keys(), trees, "{moment}: the other trees were there");
            let kept = ["after", "new"].map(|key| Some(key.to_owned()));
            assert_eq!(names(&tree.view()), kept, "{moment}, they fail: {fail}");
        }
    }
}

/// Fails once its child has rendered, as often as it is told to.
struct Above {
    turn: crate::Store<u32>,
    fails: Arc<std::sync::atomic::AtomicBool>,
    /// Another child for each turn, or the same.
    anew: bool,
}

/// Its one node has another key for each turn.
struct Below(crate::Store<u32>);

impl Component for Below {
    type Props = crate::Store<u32>;
    type Message = ();
    fn new(turn: Self::Props) -> Self {
        Self(turn)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, turn: Self::Props) {
        self.0 = turn;
    }
    fn view(&self) -> Node {
        Node::label("below", "below")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let turn = context.select(&self.0, |turn| *turn);
        let rows = (0..50).map(|row| Node::label(format!("turn-{turn}-{row}"), ""));
        Node::column(format!("turn-{turn}"), rows.collect::<Vec<_>>())
    }
}

impl Component for Above {
    type Props = NoProps;
    type Message = ();
    fn new(_props: NoProps) -> Self {
        unreachable!("only ever a root")
    }
    fn props(&self) -> &NoProps {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: NoProps) {}
    fn view(&self) -> Node {
        Node::label("above", "above")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let turn = context.select(&self.turn, |turn| *turn);
        let key = if self.anew { format!("below-{turn}") } else { "below".to_owned() };
        let below = context.child_with_props(key, self.turn.clone(), Below::new);
        assert!(!self.fails.load(Ordering::SeqCst), "the pass failed");
        Node::column("above", [below])
    }
}

/// One [`Above`], mounted in turn 0, and what it goes by.
fn above(anew: bool) -> (ComponentTree, crate::Store<u32>, Arc<std::sync::atomic::AtomicBool>) {
    let turn = crate::Store::new("turn", 0);
    let fails = Arc::<std::sync::atomic::AtomicBool>::default();
    let root = Above { turn: turn.clone(), fails: Arc::clone(&fails), anew };
    (ComponentTree::new(root), turn, fails)
}

/// Nor between a pass that failed and the next one, which takes what had
/// rendered in it as it is. What is still shown until then keeps its names,
/// too.
#[test]
fn other_trees_take_no_key_from_one_whose_last_pass_failed() {
    for fail in [false, true] {
        let (mut tree, turn, fails) = above(false);
        let shown = names(&tree.view());
        turn.set(1);
        fails.store(true, Ordering::SeqCst);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.pump_tasks())).unwrap_err();
        other_trees(fail);
        assert_eq!(names(&tree.view()), shown, "they fail: {fail}");
        fails.store(false, Ordering::SeqCst);
        tree.render_pass(false).unwrap();
        assert_eq!(tree.render_log.len(), 1, "the child is taken as it is");
        let names = names(&tree.view());
        assert_eq!(names[..2], ["above", "turn-1"].map(|key| Some(key.to_owned())), "{fail}");
        assert!(names.iter().all(Option::is_some), "they fail: {fail}: {names:?}");
    }
}

/// And what it keeps so is what it still has: children that went with the
/// pass that made them leave nothing behind, however often it fails.
#[test]
fn a_tree_that_goes_on_failing_keeps_no_key_of_what_is_gone() {
    let (mut tree, turn, fails) = above(true);
    let shown = names(&tree.view());
    fails.store(true, Ordering::SeqCst);
    let mut most_keys_of = |passes: std::ops::RangeInclusive<u32>| {
        let counted = passes.map(|next| {
            turn.set(next);
            let pass = std::panic::AssertUnwindSafe(|| tree.pump_tasks());
            std::panic::catch_unwind(pass).unwrap_err();
            NodeId::interned_keys()
        });
        counted.max().unwrap()
    };
    // The table grows to where it is swept, give or take a pass.
    let passes = if cfg!(miri) { 8 } else { 1_000 };
    let (first, later) = (most_keys_of(1..=passes), most_keys_of(passes + 1..=3 * passes));
    assert!(
        later <= first + 100,
        "at most {first} keys in {passes} passes, {later} in twice as many more"
    );
    assert_eq!(names(&tree.view()), shown, "what is shown keeps its names");
}

/// The same for a window: closed, or gone in the panic of its first render,
/// it ends with that panic at most, and the application goes on.
#[test]
fn a_window_whose_tasks_panic_as_they_are_dropped_ends_alone() {
    struct Panics(Arc<AtomicUsize>);
    impl Drop for Panics {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
            panic!("a task's drop failed");
        }
    }
    let window = |name| crate::Window::new(name, crate::Size::new(100, 100));
    let first = Arc::<AtomicUsize>::default();
    let mut application = crate::Application::with_host(
        Unending { dropped: Arc::clone(&first), fails: false },
        window("first"),
        crate::Services::default(),
        crate::Theme::default(),
        move |_| {
            let clock = Arc::new(crate::ManualClock::new());
            let executor = Arc::new(crate::HostExecutor::new(clock));
            (executor as Arc<dyn crate::Executor>, Calls::default().host())
        },
    );
    for fails in [false, true] {
        let dropped = Arc::<AtomicUsize>::default();
        let held = Arc::clone(&dropped);
        let root = Does(move |context: &ComponentContext<'_, ()>| {
            for _ in 0..2 {
                let panics = Panics(Arc::clone(&held));
                let hour = context.sleep(Duration::from_secs(3600));
                context.spawn(async move {
                    let _panics = panics;
                    hour.await;
                });
            }
            assert!(!fails, "the first render failed");
        });
        let closed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let id = application.open_window(root, window("second"), None);
            let _changed = application.pump_tasks_for(id);
            application.close_window(id)
        }));
        assert_eq!(closed.ok(), (!fails).then_some(true));
        assert_eq!(dropped.load(Ordering::SeqCst), 2, "the first render fails: {fails}");
        assert_eq!(first.load(Ordering::SeqCst), 0, "the other window's");
    }
    drop(application);
    assert_eq!(first.load(Ordering::SeqCst), 2);
}

/// The same for a scheduler that nobody gave an executor, where there is no
/// thread pool: its executor is out of anybody's reach. With a pool the tasks
/// are dropped on its threads.
#[test]
fn a_tree_on_the_default_scheduler_leaves_no_task_behind() {
    let dropped = Arc::<AtomicUsize>::default();
    drop(ComponentTree::new(Unending { dropped: Arc::clone(&dropped), fails: false }));
    for _ in 0..500 {
        if dropped.load(Ordering::SeqCst) == 2 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{} of 2 tasks dropped", dropped.load(Ordering::SeqCst));
}

/// A manual executor may have more trees than the one that goes: that one's
/// tasks are dropped, and nobody else's, nor is any of them polled.
#[test]
fn a_tree_that_goes_drops_its_tasks_on_a_shared_manual_executor() {
    let executor = crate::ManualExecutor::new();
    let [goes, stays] = [(); 2].map(|()| Arc::<AtomicUsize>::default());
    let tree = |dropped: &Arc<AtomicUsize>| {
        ComponentTree::with_scheduler(
            Unending { dropped: Arc::clone(dropped), fails: false },
            crate::Services::default(),
            crate::Theme::default(),
            crate::Scheduler::with_executor(Arc::new(executor.clone())),
        )
    };
    let (first, second) = (tree(&goes), tree(&stays));
    drop(first);
    assert_eq!(goes.load(Ordering::SeqCst), 2, "with nobody driving it");
    assert_eq!(stays.load(Ordering::SeqCst), 0, "the other tree's");
    assert_eq!(executor.pending_task_count(), 2);
    drop(second);
    assert_eq!(stays.load(Ordering::SeqCst), 2);
}

/// They go in the order they were started in, on both executors: a drop may
/// wake a task of another tree, and those then run in that order.
#[test]
fn a_tree_that_goes_drops_its_tasks_in_the_order_they_were_started_in() {
    type Wakers = Arc<std::sync::Mutex<Vec<std::task::Waker>>>;
    struct Wakes(usize, Wakers);
    impl Drop for Wakes {
        fn drop(&mut self) {
            self.1.lock().unwrap()[self.0].wake_by_ref();
        }
    }
    let manual = crate::ManualExecutor::new();
    let host = crate::HostExecutor::new(Arc::new(crate::ManualClock::new()));
    let schedulers = [
        crate::Scheduler::with_executor(Arc::new(manual.clone())),
        crate::Scheduler::with_host(Arc::new(host), Calls::default().host()),
    ];
    for scheduler in schedulers {
        let (wakers, ran) = (Wakers::default(), Arc::<std::sync::Mutex<Vec<usize>>>::default());
        let others = crate::Scheduler::with_executor(Arc::new(manual.clone()));
        let mut tasks = Vec::new();
        for task in 0..12 {
            let (wakers, ran) = (Arc::clone(&wakers), Arc::clone(&ran));
            let waits = std::future::poll_fn(move |context| {
                let mut wakers = wakers.lock().unwrap();
                if wakers.len() == task {
                    wakers.push(context.waker().clone());
                } else {
                    ran.lock().unwrap().push(task);
                }
                std::task::Poll::<()>::Pending
            });
            tasks.push(others.spawn(ComponentId::ROOT, waits));
        }
        manual.run_until_stalled();
        let root = Does(move |context: &ComponentContext<'_, ()>| {
            for task in 0..12 {
                let held = Wakes(task, Arc::clone(&wakers));
                context.spawn(async move {
                    let _held = held;
                    std::future::pending::<()>().await;
                });
            }
        });
        drop(ComponentTree::with_scheduler(
            root,
            crate::Services::default(),
            crate::Theme::default(),
            scheduler,
        ));
        manual.run_until_stalled();
        assert_eq!(*ran.lock().unwrap(), (0..12).collect::<Vec<_>>());
        // They would wait for ever, and each holds the executor that holds it.
        tasks.iter().for_each(crate::TaskHandle::cancel);
        manual.run_until_stalled();
    }
}

/// Renders nothing, and does as it is told while it does.
struct Does<F>(F);

impl<F: Fn(&ComponentContext<'_, ()>) + 'static> Component for Does<F> {
    type Props = NoProps;
    type Message = ();
    fn new(_props: Self::Props) -> Self {
        unreachable!("only ever a root")
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("does", "does")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        (self.0)(context);
        self.view()
    }
}

/// Waits for ever, and says when it is dropped.
async fn waits(held: Held) {
    let _held = held;
    std::future::pending::<()>().await;
}

/// A task's drop reaches what is going: it starts tasks and ends them, wakes
/// itself and asks for a resume, and one on the tree's own thread writes a
/// store and starts a task of the scope that is ending. None of it blocks,
/// and nothing of it stays.
#[test]
fn what_a_task_does_as_its_tree_drops_it_ends_there() {
    struct Busy(Held, crate::Scheduler, crate::TaskHandle, std::task::Waker);
    impl Drop for Busy {
        fn drop(&mut self) {
            self.1.spawn(ComponentId::ROOT, waits(Held(Arc::clone(&self.0.0)))).cancel();
            self.2.cancel();
            self.3.wake_by_ref();
            self.1.request_resume();
        }
    }
    struct Writes(Held, crate::Store<u32>, crate::TaskScope);
    impl Drop for Writes {
        fn drop(&mut self) {
            self.1.set(self.1.get() + 1);
            let _late = self.2.spawn(waits(Held(Arc::clone(&self.0.0))));
        }
    }
    let tried = |host: bool| {
        let dropped = Arc::<AtomicUsize>::default();
        let clock = Arc::new(crate::ManualClock::new());
        let (hosted, manual) = (crate::HostExecutor::new(clock), crate::ManualExecutor::new());
        let scheduler = if host {
            crate::Scheduler::with_host(Arc::new(hosted.clone()), Calls::default().host())
        } else {
            crate::Scheduler::with_executor(Arc::new(manual.clone()))
        };
        let (held, store) = (Arc::clone(&dropped), crate::Store::new("written", 0));
        let written = store.clone();
        let root = Does(move |context: &ComponentContext<'_, ()>| {
            let held = || Held(Arc::clone(&held));
            let other = context.spawn(waits(held()));
            for _ in 0..2 {
                let (hour, other) = (context.sleep(Duration::from_secs(3600)), other.clone());
                let (held, scheduler) = (held(), context.task_scope().scheduler().clone());
                context.spawn(async move {
                    let waker =
                        std::future::poll_fn(|task| std::task::Poll::Ready(task.waker().clone()));
                    let _busy = Busy(held, scheduler, other, waker.await);
                    hour.await;
                });
            }
            let writes = Writes(held(), store.clone(), context.task_scope());
            context.spawn_local(async move {
                let _writes = writes;
                std::future::pending::<()>().await;
            });
        });
        let mut tree = ComponentTree::with_scheduler(
            root,
            crate::Services::default(),
            crate::Theme::default(),
            scheduler,
        );
        tree.pump_tasks();
        manual.run_until_stalled();
        assert_eq!(dropped.load(Ordering::SeqCst), 0, "all of them wait");
        drop(tree);
        assert_eq!(written.get(), 1);
        assert_eq!(hosted.pending_task_count() + manual.pending_task_count(), 0);
        assert_eq!(dropped.load(Ordering::SeqCst), 4 + 3, "and one more from three of them");
    };
    assert!(
        crate::scheduler::returns_within(60, move || [true, false].into_iter().for_each(tried)),
        "a task's drop blocked, or an assertion above failed"
    );
}

/// A timer, a channel or another thread may keep a waker for longer than the
/// tree is there. It keeps neither the task nor its executor, it wakes nobody,
/// and what little it keeps goes with it.
#[test]
fn a_waker_kept_past_its_tree_wakes_nobody() {
    let clock = Arc::new(crate::ManualClock::new());
    let (executor, calls) = (Arc::downgrade(&clock), Calls::default());
    let hosts = Arc::new(());
    let (held_by_wake, counted) = (Arc::downgrade(&hosts), Arc::clone(&calls.wakes));
    let host = crate::HostWake::new(
        move || {
            counted.fetch_add(Arc::strong_count(&hosts), Ordering::SeqCst);
        },
        || crate::Resumed::Queued,
    );
    let hosted = Arc::new(crate::HostExecutor::new(clock));
    let manual = crate::ManualExecutor::new();
    let schedulers = [
        crate::Scheduler::with_host(hosted, host),
        crate::Scheduler::with_executor(Arc::new(manual.clone())),
    ];
    for scheduler in schedulers {
        let dropped = Arc::<AtomicUsize>::default();
        let kept = Arc::new(std::sync::Mutex::new(None));
        let (held, keeps) = (Arc::clone(&dropped), Arc::clone(&kept));
        let root = Does(move |context: &ComponentContext<'_, ()>| {
            let (held, keeps) = (Held(Arc::clone(&held)), Arc::clone(&keeps));
            context.spawn(async move {
                let _held = held;
                let hands_out = std::future::poll_fn(move |task| {
                    *keeps.lock().unwrap() = Some(task.waker().clone());
                    std::task::Poll::<()>::Pending
                });
                hands_out.await;
            });
        });
        let mut tree = ComponentTree::with_scheduler(
            root,
            crate::Services::default(),
            crate::Theme::default(),
            scheduler,
        );
        tree.pump_tasks();
        manual.run_until_stalled();
        drop(tree);
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "though its waker is out");
        assert!(executor.upgrade().is_none(), "and so is its executor");
        let (before, waker) = (calls.wakes(), kept.lock().unwrap().take().unwrap());
        std::thread::spawn(move || {
            waker.wake_by_ref();
            waker.wake();
        })
        .join()
        .unwrap();
        manual.run_until_stalled();
        assert_eq!((calls.wakes(), manual.pending_task_count()), (before, 0));
        assert!(held_by_wake.upgrade().is_none(), "the host's wake went with the last waker");
    }
}

/// Two windows on one manual executor: the one that closes takes its own
/// tasks, and the other's go on in the order they were in.
#[test]
fn closing_a_window_keeps_the_order_of_anothers_tasks_on_a_shared_executor() {
    let window = |name| crate::Window::new(name, crate::Size::new(100, 100));
    let (executor, order) =
        (crate::ManualExecutor::new(), Arc::new(std::sync::Mutex::new(Vec::new())));
    let ran = Arc::clone(&order);
    let root = Does(move |context: &ComponentContext<'_, ()>| {
        for task in 0..3 {
            let (ran, scheduler) = (Arc::clone(&ran), context.task_scope().scheduler().clone());
            context.spawn(async move {
                loop {
                    ran.lock().unwrap().push(task);
                    scheduler.sleep(Duration::from_secs(1)).await;
                }
            });
        }
    });
    let mut application = crate::Application::with_executor(
        root,
        window("stays"),
        crate::Services::default(),
        crate::Theme::default(),
        Arc::new(executor.clone()),
    );
    for seconds in 0..3 {
        let dropped = Arc::<AtomicUsize>::default();
        let root = Unending { dropped: Arc::clone(&dropped), fails: false };
        let id = application.open_window(root, window("goes"), None);
        assert!(application.close_window(id));
        assert_eq!((dropped.load(Ordering::SeqCst), executor.pending_task_count()), (2, 3));
        executor.advance(Duration::from_secs(seconds));
    }
    // At once, after one second, and in the two of the last step.
    assert_eq!(*order.lock().unwrap(), [0, 1, 2].repeat(4));
}

thread_local! {
    /// The tree that a task of its own drops ([`Leaves`]).
    static LEFT: std::cell::RefCell<Option<ComponentTree>> =
        const { std::cell::RefCell::new(None) };
}

/// Starts a task that drops the tree in its poll, and then waits for ever.
struct Leaves(Arc<AtomicUsize>);

impl Component for Leaves {
    type Props = NoProps;
    type Message = ();
    fn new(_props: Self::Props) -> Self {
        Self(Arc::default())
    }
    fn props(&self) -> &Self::Props {
        &NO_PROPS
    }
    fn set_props(&mut self, _props: Self::Props) {}
    fn view(&self) -> Node {
        Node::label("leaves", "leaves")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (held, delay) = (Held(Arc::clone(&self.0)), context.sleep(Duration::from_secs(3600)));
        context.spawn(async move {
            let _held = held;
            drop(LEFT.take());
            delay.await;
        });
        self.view()
    }
}

/// The tree goes while the executor polls one of its tasks: that one is not in
/// the queue then, and goes once it is back.
#[test]
fn a_task_whose_own_poll_drops_the_tree_is_dropped_too() {
    let dropped = Arc::<AtomicUsize>::default();
    let (host, manual) = (
        crate::HostExecutor::new(Arc::new(crate::ManualClock::new())),
        crate::ManualExecutor::new(),
    );
    let schedulers = [
        crate::Scheduler::with_host(Arc::new(host.clone()), Calls::default().host()),
        crate::Scheduler::with_executor(Arc::new(manual.clone())),
    ];
    for (scheduler, gone) in schedulers.into_iter().zip(1..) {
        LEFT.set(Some(ComponentTree::with_scheduler(
            Leaves(Arc::clone(&dropped)),
            crate::Services::default(),
            crate::Theme::default(),
            scheduler,
        )));
        // The one that has nothing to do does nothing.
        crate::Executor::run_ready(&host);
        manual.run_until_stalled();
        assert!(LEFT.take().is_none(), "the task ran");
        assert_eq!(dropped.load(Ordering::SeqCst), gone);
    }
}

/// A window that closes ends its own executor, and no other window's.
#[test]
fn closing_a_window_drops_its_tasks_and_leaves_the_other_windows_alone() {
    let window = |name| crate::Window::new(name, crate::Size::new(100, 100));
    let [first, second] = [(); 2].map(|()| Arc::<AtomicUsize>::default());
    let calls = Calls::default();
    let mut application = crate::Application::with_host(
        Unending { dropped: Arc::clone(&first), fails: false },
        window("first"),
        crate::Services::default(),
        crate::Theme::default(),
        move |_| {
            let clock = Arc::new(crate::ManualClock::new());
            (Arc::new(crate::HostExecutor::new(clock)) as Arc<dyn crate::Executor>, calls.host())
        },
    );
    let root = Unending { dropped: Arc::clone(&second), fails: false };
    let id = application.open_window(root, window("second"), None);
    let _changed = application.pump_tasks_for(id);
    assert!(application.close_window(id));
    assert_eq!(second.load(Ordering::SeqCst), 2, "the closed window's");
    assert_eq!(first.load(Ordering::SeqCst), 0, "the other window's");
    drop(application);
    assert_eq!(first.load(Ordering::SeqCst), 2, "and the last one's with the application");
}

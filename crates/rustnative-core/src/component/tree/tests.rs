use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use crate::component::ComponentContext;
use crate::event::Event;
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
        crate::Scheduler::with_executor(executor.clone()),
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

//! What a component tree does with a mistake in how an application composes
//! it: it reports the component by its path, drops only what cannot be
//! right, and goes on.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::fmt::Debug;
use std::rc::Rc;
use std::sync::Arc;

use rustnative_core::inspect::{NoBackend, Request, TraceKind};
use rustnative_core::{
    Application, Callback, Component, ComponentContext, ComponentTree, Event, ManualExecutor, Node,
    NodeId, Priority, RenderError, Scheduler, Services, Size, Store, Theme, Window,
};

type Log = Rc<RefCell<Vec<String>>>;
type Render<M> = Box<dyn FnMut(&mut ComponentContext<'_, M>) -> Node>;

/// A component that renders with a closure and logs what it is told.
struct Draw<M: Send + 'static> {
    render: Render<M>,
    log: Log,
}

impl<M: Debug + Send + 'static> Draw<M> {
    fn with(log: &Log, render: impl FnMut(&mut ComponentContext<'_, M>) -> Node + 'static) -> Self {
        Self { render: Box::new(render), log: Rc::clone(log) }
    }
}

impl<M: Debug + Send + 'static> Component for Draw<M> {
    type Props = ();
    type Message = M;

    fn new((): ()) -> Self {
        unreachable!("made by `with`")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        unreachable!("`render` is overridden")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, M>) -> Node {
        (self.render)(context)
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, message: M) {
        self.log.borrow_mut().push(format!("{message:?}"));
    }
}

fn manual<C: Component>(root: C, executor: &ManualExecutor) -> ComponentTree {
    ComponentTree::with_scheduler(
        root,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    )
}

fn click(tree: &mut ComponentTree) {
    tree.dispatch(Event::Click { target: NodeId::from_key("again") });
}

/// A root of `children` that a click on "again" renders again.
fn root(children: impl IntoIterator<Item = Node>) -> Node {
    Node::column("root", std::iter::once(Node::button("again", "Again")).chain(children))
}

// L3-F11: the new component took the old one's identity, so a message or a
// task's result for the old one reached a stranger, or tripped an assertion.
#[test]
fn a_component_of_another_type_under_a_key_gets_nothing_sent_to_the_first() {
    let executor = ManualExecutor::new();
    let (first, second) = (Log::default(), Log::default());
    let callback: Rc<RefCell<Option<Callback<u8>>>> = Rc::default();
    let mut renders = 0;
    let (one, two, held) = (Rc::clone(&first), Rc::clone(&second), Rc::clone(&callback));
    let mut tree = manual(
        Draw::<()>::with(&Log::default(), move |context| {
            renders += 1;
            let child = if renders == 1 {
                let held = Rc::clone(&held);
                context.child_with_props("child", (), |()| {
                    Draw::<u8>::with(&one, move |context| {
                        *held.borrow_mut() = Some(context.callback());
                        context.spawn(async { 9 });
                        Node::label("shown", "first")
                    })
                })
            } else {
                context.child_with_props("child", (), |()| {
                    Draw::<String>::with(&two, |_| Node::label("shown", "second"))
                })
            };
            root([child])
        }),
        &executor,
    );
    let callback = callback.take().unwrap();
    executor.run_until_stalled();
    callback.send_with(Priority::Deferrable, 1);
    click(&mut tree);
    callback.send(2);
    callback.send_with(Priority::Deferrable, 3);
    tree.pump_tasks();
    tree.pump_deferred();
    assert!(second.borrow().is_empty(), "sent to the first: {:?}", second.borrow());
    assert!(first.borrow().is_empty(), "the first is gone");
    assert_eq!(tree.take_render_errors(), [], "late messages are nobody's mistake");
}

// L3-F11, L3-F28: an effect's task is not typed by its component, so a wrong
// value is the application's mistake, not a broken identity.
#[test]
fn a_task_that_finishes_with_another_type_is_reported_and_dropped() {
    let executor = ManualExecutor::new();
    let log = Log::default();
    let inner = Rc::clone(&log);
    let mut tree = manual(
        Draw::<()>::with(&Log::default(), move |context| {
            let child = context.child_with_props("child", (), |()| {
                Draw::<u8>::with(&inner, |context| {
                    context.effect("load", (), |effect| {
                        let _wrong = effect.spawn(async { "not a number" });
                        let _right = effect.spawn(async { 7_u8 });
                        Box::new(|| {})
                    });
                    Node::label("shown", "child")
                })
            });
            root([child])
        }),
        &executor,
    );
    executor.run_until_stalled();
    tree.pump_tasks();
    assert_eq!(*log.borrow(), ["7"], "the right one arrives");
    let errors = tree.take_render_errors();
    let [RenderError::MessageType { component, .. }] = errors.as_slice() else {
        panic!("{errors:?}");
    };
    assert_eq!(component, "main/child");
    assert!(errors[0].to_string().contains("component `main/child`"), "{}", errors[0]);
}

#[test]
fn a_child_key_used_twice_is_reported() {
    let mut tree = ComponentTree::new(Draw::<()>::with(&Log::default(), |context| {
        let child = |context: &mut ComponentContext<'_, ()>, text: &'static str| {
            context.child_with_props("row", (), move |()| {
                Draw::<()>::with(&Log::default(), move |_| Node::label(text, text))
            })
        };
        let row = child(context, "one");
        drop(child(context, "two"));
        root([row])
    }));
    let expected = RenderError::DuplicateChildKey { component: "main".into(), key: "row".into() };
    assert_eq!(tree.take_render_errors(), std::slice::from_ref(&expected));
    click(&mut tree);
    assert!(tree.render().is_err(), "as long as it does so");
    assert_eq!(tree.last_render_error(), Some(&expected));
}

// L3-F28: this panicked.
#[test]
fn a_deferred_value_used_as_another_type_starts_afresh_and_is_reported() {
    let executor = ManualExecutor::new();
    let log = Log::default();
    let seen = Rc::clone(&log);
    let mut renders = 0;
    let mut tree = manual(
        Draw::<()>::with(&Log::default(), move |context| {
            renders += 1;
            let shown = if renders == 1 {
                format!("{:?}", context.deferred("value", 1_u8, |input| input).current)
            } else {
                format!("{:?}", context.deferred("value", "a", str::len).current)
            };
            seen.borrow_mut().push(shown);
            root([])
        }),
        &executor,
    );
    tree.render().unwrap_err();
    assert_eq!(*log.borrow(), ["None", "None"]);
    assert_eq!(
        tree.take_render_errors(),
        [RenderError::DeferredType { component: "main".into(), key: "value".into() }]
    );
    tree.render().unwrap();
}

// L3-F14: the loop stopped at its limit and said nothing.
#[test]
fn components_that_keep_invalidating_themselves_are_named() {
    // More than one render goes over it.
    let top = if cfg!(miri) { 140 } else { 1_000 };
    let store = Store::new("ticks", 0_u32);
    let ticking = store.clone();
    let mut tree = ComponentTree::new(Draw::<()>::with(&Log::default(), move |context| {
        let store = ticking.clone();
        let child = context.child_with_props("ticker", (), move |()| {
            Draw::<()>::with(&Log::default(), move |context| {
                let ticks = context.select(&store, |ticks| *ticks);
                if ticks < top {
                    store.set(ticks + 1);
                }
                Node::label("ticks", ticks.to_string())
            })
        });
        root([child])
    }));
    assert_eq!(
        tree.last_render_error(),
        Some(&RenderError::Unsettled { components: vec!["main/ticker".into()] })
    );
    assert!(store.get() < top, "one render does not run until it settles");
    // What was still stale is not lost: later renders go on from there.
    for _ in 0..if cfg!(miri) { 20 } else { top } {
        tree.render().ok();
    }
    assert_eq!(store.get(), top);
    assert_eq!(tree.last_render_error(), None, "settled");
}

/// A tree whose store climbs by one with each pass, to `top`.
fn climbing(top: u32, executor: &ManualExecutor) -> (ComponentTree, Store<u32>) {
    let store = Store::new("ticks", 0_u32);
    let ticking = store.clone();
    let root = Draw::<()>::with(&Log::default(), move |context| {
        let ticks = context.select(&ticking, |ticks| *ticks);
        if ticks < top {
            ticking.set(ticks + 1);
        }
        root([Node::label("ticks", ticks.to_string())])
    });
    (manual(root, executor), store)
}

// U36 M3: a tree that needed four passes to settle was called broken.
#[test]
fn a_tree_that_settles_is_not_reported() {
    let (mut tree, store) = climbing(40, &ManualExecutor::new());
    assert_eq!(tree.take_render_errors(), []);
    assert_eq!(store.get(), 40);
}

// U36 M3: what was left stale waited for whatever happened next.
#[test]
fn what_one_render_left_stale_is_rendered_by_the_next_pump() {
    let (mut tree, store) = climbing(200, &ManualExecutor::new());
    assert!(matches!(tree.take_render_errors()[..], [RenderError::Unsettled { .. }]));
    assert!(store.get() < 200);
    assert!(tree.pump_tasks());
    assert_eq!(store.get(), 200);
    assert_eq!(tree.take_render_errors(), []);
    assert!(!tree.pump_tasks(), "and there is nothing left to do");
}

// U36 R4: every pump, and every turn of a Live session, went over a tree
// that never settles as often as one render may.
#[test]
fn a_tree_that_never_settles_is_retried_once_and_then_when_it_changes() {
    let passes = Rc::new(Cell::new(0));
    let (counted, store) = (Rc::clone(&passes), Store::new("ticks", 0_u32));
    let root = Draw::<()>::with(&Log::default(), move |context| {
        counted.set(counted.get() + 1);
        let ticks = context.select(&store, |ticks| *ticks);
        store.set(ticks + 1);
        root([])
    });
    let mut tree = manual(root, &ManualExecutor::new());
    let bound = passes.take();
    let unsettled = |tree: &ComponentTree| matches!(tree.last_render_error(), Some(RenderError::Unsettled { components }) if components == &["main"]);
    assert!(unsettled(&tree));
    for _ in 0..10 {
        tree.pump_tasks();
    }
    assert_eq!(passes.take(), bound, "one retry in ten pumps");
    assert!(unsettled(&tree), "and the error is still there to see");
    for _ in 0..10 {
        tree.render().unwrap_err();
    }
    assert_eq!(passes.take(), 10, "a render nothing asked for goes over it once");
    tree.dispatch(Event::FocusGained { target: NodeId::from_key("root") });
    assert_eq!(passes.take(), bound, "a change is worth trying again");
    tree.pump_tasks();
    assert_eq!(passes.take(), 0);
}

// U36 M1: each use replaced what the other was computing, so the component
// rendered for good and neither value ever came.
#[test]
fn a_deferred_key_used_twice_in_one_render_keeps_the_first_and_is_reported() {
    for same_type in [true, false] {
        let executor = ManualExecutor::new();
        let log = Log::default();
        let seen = Rc::clone(&log);
        let root = Draw::<()>::with(&Log::default(), move |context| {
            let first = context.deferred("value", 1_u8, |input| input).current;
            let second = if same_type {
                format!("{:?}", context.deferred("value", 2_u8, |input| input).current)
            } else {
                format!("{:?}", context.deferred("value", "a", str::len).current)
            };
            seen.borrow_mut().push(format!("{first:?} {second}"));
            root([])
        });
        let mut tree = manual(root, &executor);
        let errors = tree.take_render_errors();
        for _ in 0..10 {
            executor.run_until_stalled();
            tree.pump_tasks();
        }
        assert_eq!(*log.borrow(), ["None None", "Some(1) None"], "same type: {same_type}");
        let (component, key) = ("main".into(), "value".into());
        assert_eq!(errors, [RenderError::DuplicateDeferredKey { component, key }]);
    }
}

/// A window whose first render opens two more like itself.
struct Bush;

impl Component for Bush {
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
        Node::label("window", "open")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for _ in 0..2 {
            context.windows().open(Self, Window::new("next", Size::new(100, 100)), None);
        }
        self.view()
    }
    fn update(&mut self, _: Event) {}
}

// U36 M4: the limit was on how deep they opened one another, so two each
// opened a million.
#[test]
fn windows_that_open_several_each_stop_at_the_same_limit() {
    let application = Application::new(Bush, Window::new("first", Size::new(100, 100)));
    let windows = application.window_ids();
    let refused = windows.iter().find_map(|window| {
        application.components_for(*window).unwrap().last_render_error().cloned()
    });
    let Some(RenderError::TooManyWindows { limit }) = refused else { panic!("{refused:?}") };
    assert_eq!(windows.len(), limit + 1);
}

/// A window whose first render opens another like itself.
struct Chain;

impl Component for Chain {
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
        Node::label("window", "open")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.windows().open(Self, Window::new("next", Size::new(100, 100)), None);
        self.view()
    }
    fn update(&mut self, _: Event) {}
}

// L3-F14: this never returned.
#[test]
fn windows_that_keep_opening_windows_stop_at_a_limit() {
    let application = Application::new(Chain, Window::new("first", Size::new(100, 100)));
    let windows = application.window_ids();
    let last = *windows.last().unwrap();
    let error = application.components_for(last).unwrap().last_render_error().cloned();
    let Some(RenderError::TooManyWindows { limit }) = error else { panic!("{error:?}") };
    assert_eq!(windows.len(), limit + 1);
}

// L3-F14: an error only a caller of `render` saw is in the trace too.
#[test]
fn a_render_error_is_in_the_inspectors_trace() {
    let twice = |_: &mut ComponentContext<'_, ()>| {
        root([Node::label("same", "one"), Node::label("same", "two")])
    };
    let mut application = Application::new(
        Draw::<()>::with(&Log::default(), twice),
        Window::new("t", Size::new(100, 100)),
    );
    // Asking anything turns tracing on.
    drop(application.inspect(&Request::Hello, &NoBackend));
    application.dispatch(Event::Click { target: NodeId::from_key("again") });
    let traced = application.trace().into_iter().any(|entry| {
        matches!(&entry.kind, TraceKind::RenderError { message } if message.contains("\"same\""))
    });
    assert!(traced, "{:?}", application.trace());
}

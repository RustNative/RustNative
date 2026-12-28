//! Components that change the tree from inside its own transactions: from an
//! event, a message, a task's result, a store or an environment value that
//! a render changes, a window opening or closing, focus and composition,
//! and a render that panics, in every order a random program puts them
//! (Task 3.2).
//!
//! What holds for all of them: nothing escapes but the panic of a render no
//! boundary is above, after which the host goes on; the screen shows each
//! component as it last rendered; two runs of one program do the same things
//! in the same order; every effect that ran is cleaned up once; no event
//! reaches a component through a node that is disabled, hidden, or gone; a
//! component hears whole composition sessions, one at a time in a window;
//! and every window that opened is open until it is closed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{Arc, Once};

use proptest::prelude::*;
use rustnative_core::{
    Application, Callback, Component, ComponentContext, Composition, EnvKey, Event, ManualExecutor,
    Node, NodeId, Priority, RenderError, Services, Size, Store, SupervisionPolicy, Theme,
    TreeSnapshot, Window, WindowId, WindowRequests,
};

/// How many places components can be: 0 and 1 under the root, 2 inside 0,
/// and 3 inside 1, which an error boundary contains.
const SLOTS: u8 = 4;

/// What a component does when an event or a [`Message::Run`] reaches it.
/// The number names a slot.
#[derive(Clone, Copy, Debug)]
enum Op {
    /// Sends it [`Message::Run`]; an odd number, as deferrable work.
    Dispatch(u8),
    Mount(u8),
    /// Removes it; a component of another type comes back in its place.
    Unmount(u8),
    /// Changes its props: it is shown, disabled, and hidden in turn.
    SetProps(u8),
    /// Has it spawn a task that finishes with [`Message::Run`].
    Spawn(u8),
    /// Has its next render panic: in 1 and 3 the boundary contains that.
    Fail(u8),
    /// Runs tasks and deferred work once the transaction is over.
    Flush,
    /// Has its next render change the store every component reads.
    Store(u8),
    /// Has its next render provide another environment value to what is
    /// inside it.
    Provide(u8),
    /// Opens a window whose first render opens two more, that many deep.
    Open(u8),
    /// Closes a window that was open when the step began.
    Close(u8),
}

/// What a step does to the button it picks.
#[derive(Clone, Copy, Debug)]
enum Act {
    Click,
    /// Moves focus to it, from wherever it was.
    Focus,
    /// Takes focus from wherever it was.
    Blur,
    /// The input method says so of it.
    Compose(u8),
    /// The input method says so of the focused node.
    ComposeFocused(u8),
    /// The host ends the composition: its input method lost the text.
    EndComposition,
}

const SHADE: EnvKey<u32> = EnvKey::new("reentrancy.shade", || 0);

/// The store every component reads.
struct Count(Store<u32>);

impl Default for Count {
    fn default() -> Self {
        Self(Store::new("reentrancy.count", 0))
    }
}

#[derive(Clone, Copy, Debug)]
enum Message {
    /// Do what the next script says.
    Run,
    /// Render again.
    Look,
}

/// What the components of one run share.
#[derive(Default)]
struct World {
    scripts: RefCell<VecDeque<Vec<Op>>>,
    slots: [Slot; 4],
    root: RefCell<Option<Callback<Message>>>,
    flush: Cell<bool>,
    log: RefCell<Vec<String>>,
    /// How many times each effect that ran was cleaned up.
    cleanups: RefCell<Vec<Rc<Cell<u32>>>>,
    count: Count,
    windows: RefCell<Option<WindowRequests>>,
    /// The windows open when the step began.
    open: RefCell<Vec<WindowId>>,
    /// How many opened windows' components are alive.
    others: Cell<usize>,
    /// The component that is being composed in, as it has heard.
    composing: Cell<Option<u64>>,
    /// How many components there have been.
    made: Cell<u64>,
    /// What a component heard and should not have. Not a panic: a boundary
    /// would contain it.
    faults: RefCell<Vec<String>>,
}

#[derive(Default)]
struct Slot {
    stores: Cell<bool>,
    shade: Cell<u32>,
    provides: Cell<bool>,
    mounted: Cell<bool>,
    other_type: Cell<bool>,
    value: Cell<u8>,
    spawns: Cell<u8>,
    fails: Cell<bool>,
    /// How many renders of components there have ended.
    renders: Cell<u32>,
    /// Whether its last render left it usable, whatever it is inside.
    usable: Cell<bool>,
    /// What its last render showed.
    says: RefCell<String>,
    callback: RefCell<Option<Callback<Message>>>,
}

const fn parent_of(slot: u8) -> Option<u8> {
    slot.checked_sub(2)
}

impl World {
    fn slot(&self, slot: u8) -> &Slot {
        &self.slots[usize::from(slot)]
    }

    fn note(&self, line: String) {
        self.log.borrow_mut().push(line);
    }

    /// Sends `message` to `slot`, or to the root.
    fn send(&self, slot: Option<u8>, priority: Priority, message: Message) {
        let callback = slot.map_or(&self.root, |slot| &self.slot(slot).callback).borrow().clone();
        if let Some(callback) = callback {
            callback.send_with(priority, message);
        }
    }

    fn look(&self, slot: Option<u8>) {
        self.send(slot, Priority::Normal, Message::Look);
    }

    fn run(self: &Rc<Self>) {
        let script = self.scripts.borrow_mut().pop_front().unwrap_or_default();
        for op in script {
            match op {
                Op::Dispatch(to) => {
                    let odd = to % 2 == 1;
                    let priority = if odd { Priority::Deferrable } else { Priority::Normal };
                    self.send(Some(to / 2 % SLOTS), priority, Message::Run);
                }
                Op::Mount(slot) => {
                    self.slot(slot).mounted.set(true);
                    self.look(parent_of(slot));
                }
                Op::Unmount(slot) => {
                    let at = self.slot(slot);
                    at.mounted.set(false);
                    at.other_type.set(!at.other_type.get());
                    self.look(parent_of(slot));
                }
                Op::SetProps(slot) => {
                    let value = &self.slot(slot).value;
                    value.set(value.get().wrapping_add(1));
                    self.look(parent_of(slot));
                }
                Op::Spawn(slot) => {
                    let spawns = &self.slot(slot).spawns;
                    spawns.set(spawns.get() + 1);
                    self.look(Some(slot));
                }
                Op::Fail(slot) => {
                    self.slot(slot).fails.set(true);
                    self.look(Some(slot));
                }
                Op::Flush => self.flush.set(true),
                Op::Store(slot) => {
                    self.slot(slot).stores.set(true);
                    self.look(Some(slot));
                }
                Op::Provide(slot) => {
                    self.slot(slot).provides.set(true);
                    self.look(Some(slot));
                }
                Op::Open(deep) => {
                    if let Some(windows) = &*self.windows.borrow() {
                        Extra::open(self, windows, deep);
                    }
                }
                Op::Close(at) => {
                    let open = self.open.borrow();
                    if let Some(windows) = &*self.windows.borrow() {
                        windows.close(open[usize::from(at) % open.len()]);
                    }
                }
            }
        }
    }

    /// The component at `slot`, if one is mounted there.
    fn compose(
        self: &Rc<Self>,
        slot: u8,
        context: &mut ComponentContext<'_, Message>,
    ) -> Option<Node> {
        let at = self.slot(slot);
        if !at.mounted.get() {
            return None;
        }
        let props = Place { slot, value: at.value.get(), world: Rc::clone(self) };
        let key = format!("slot-{slot}");
        Some(match (slot, at.other_type.get()) {
            (1, false) => {
                context.boundary::<Scripted<0>>(key, props, SupervisionPolicy::Isolate, failed)
            }
            (1, true) => {
                context.boundary::<Scripted<1>>(key, props, SupervisionPolicy::Isolate, failed)
            }
            (_, false) => context.child_with_props(key, props, Scripted::<0>::new),
            (_, true) => context.child_with_props(key, props, Scripted::<1>::new),
        })
    }
}

fn failed(failure: &rustnative_core::Failure) -> Node {
    Node::column(
        "failed",
        [Node::label("why", failure.message.clone()), Node::button("retry", "Retry")],
    )
}

#[derive(Clone)]
struct Place {
    slot: u8,
    value: u8,
    world: Rc<World>,
}

impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        (self.slot, self.value) == (other.slot, other.value)
    }
}

/// The content of an opened window.
struct Extra {
    world: Rc<World>,
    deep: u8,
    rendered: bool,
}

impl Extra {
    fn open(world: &Rc<World>, windows: &WindowRequests, deep: u8) {
        let extra = Self { world: Rc::clone(world), deep, rendered: false };
        windows.open(extra, Window::new("extra", Size::new(10, 10)), None);
    }
}

impl Component for Extra {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        unreachable!("made by `open`")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        unreachable!("`render` is overridden")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let count = context.select(&self.world.count.0, |count| *count);
        self.world.note(format!("a window {} deep renders {count}", self.deep));
        if !std::mem::replace(&mut self.rendered, true) {
            self.world.others.set(self.world.others.get() + 1);
            if self.deep > 0 {
                for _ in 0..2 {
                    Self::open(&self.world, &context.windows(), self.deep - 1);
                }
            }
        }
        Node::label("count", count.to_string())
    }
}

impl Drop for Extra {
    fn drop(&mut self) {
        if self.rendered {
            self.world.others.set(self.world.others.get() - 1);
        }
    }
}

/// `TYPE` only makes two component types of one. The number is its own.
struct Scripted<const TYPE: u8>(Place, u64);

impl<const TYPE: u8> Drop for Scripted<TYPE> {
    fn drop(&mut self) {
        // What was composed in it went with it, and there is no one to tell.
        if self.0.world.composing.get() == Some(self.1) {
            self.0.world.composing.set(None);
        }
    }
}

impl<const TYPE: u8> Component for Scripted<TYPE> {
    type Props = Place;
    type Message = Message;

    fn new(place: Place) -> Self {
        let made = place.world.made.get();
        place.world.made.set(made + 1);
        Self(place, made)
    }
    fn props(&self) -> &Place {
        &self.0
    }
    fn set_props(&mut self, place: Place) {
        self.0 = place;
    }
    fn view(&self) -> Node {
        unreachable!("`render` is overridden")
    }
    fn update(&mut self, event: Event) {
        let Place { slot, world, .. } = &self.0;
        world.note(format!("{slot} hears {event:?}"));
        if matches!(event, Event::Click { .. } | Event::TextInput { .. }) {
            // E1: refused at a disabled or hidden node, itself or above.
            let above = parent_of(*slot).is_none_or(|above| world.slot(above).usable.get());
            if !above || !world.slot(*slot).usable.get() {
                world.faults.borrow_mut().push(format!("{event:?} reached unusable {slot}"));
            }
        }
        if let Event::Composition { composition, .. } = &event {
            let mine = Some(self.1);
            let composing = world.composing.get();
            let (before, after) = match composition {
                Composition::Started => (None, mine),
                Composition::Updated { .. } => (mine, mine),
                Composition::Committed { .. } | Composition::Cancelled => (mine, None),
            };
            if composing != before {
                let fault = format!("{slot} hears {composition:?} while composing: {composing:?}");
                world.faults.borrow_mut().push(fault);
            }
            world.composing.set(after);
        }
        // Everything the input method and focus say can change the tree too.
        world.run();
    }
    fn message(&mut self, message: Message) {
        let Place { slot, world, .. } = &self.0;
        world.note(format!("{slot} of type {TYPE} is told {message:?}"));
        if matches!(message, Message::Run) {
            world.run();
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Message>) -> Node {
        let Place { slot, value, world } = self.0.clone();
        world.note(format!("{slot} of type {TYPE} renders {value}"));
        let at = world.slot(slot);
        *at.callback.borrow_mut() = Some(context.callback());
        let count = context.select(&world.count.0, |count| *count);
        let shade = context.env(&SHADE);
        world.note(format!("{slot} reads {count} and {shade}"));
        if at.stores.take() {
            world.count.0.set(count + 1);
        }
        if at.provides.take() {
            at.shade.set(at.shade.get() + 1);
        }
        context.provide_env(&SHADE, at.shade.get());
        for _ in 0..at.spawns.take() {
            context.spawn(async { Message::Run });
        }
        let effects = Rc::clone(&world);
        context.effect("watch", value, move |effect| {
            effects.note(format!("{slot} starts {value}"));
            let cleaned = Rc::new(Cell::new(0));
            effects.cleanups.borrow_mut().push(Rc::clone(&cleaned));
            let _task = effect.spawn(async { Message::Look });
            Box::new(move || {
                effects.note(format!("{slot} stops {value}"));
                cleaned.set(cleaned.get() + 1);
            })
        });
        let inner = (slot < 2).then(|| world.compose(slot + 2, context)).flatten();
        assert!(!at.fails.take(), "{ON_PURPOSE}");
        let (disabled, hidden) = (value % 3 == 1, value % 3 == 2);
        at.usable.set(!disabled && !hidden);
        let renders = at.renders.get() + 1;
        at.renders.set(renders);
        let says = format!("{slot} for the {renders}. time: {value}, {count}, {shade}");
        at.says.replace(says.clone());
        let own = [Node::button("go", "Go"), Node::label("says", says)];
        Node::column("box", own.into_iter().chain(inner)).disabled(disabled).hidden(hidden)
    }
}

struct Screen(Rc<World>);

impl Component for Screen {
    type Props = ();
    type Message = Message;

    fn new((): ()) -> Self {
        Self(Rc::default())
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        unreachable!("`render` is overridden")
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.0.run();
        }
    }
    fn message(&mut self, message: Message) {
        if matches!(message, Message::Run) {
            self.0.run();
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Message>) -> Node {
        *self.0.root.borrow_mut() = Some(context.callback());
        *self.0.windows.borrow_mut() = Some(context.windows());
        let children = [self.0.compose(0, context), self.0.compose(1, context)];
        Node::column(
            "screen",
            std::iter::once(Node::button("go", "Go")).chain(children.into_iter().flatten()),
        )
    }
}

const ON_PURPOSE: &str = "a render failed on purpose";

/// Calls the application as a host does that carries on after a panic
/// ([`rustnative_core::PanicPolicy::ReportAndContinue`]). What the panic left
/// to render is rendered in the next turn: here one that changes nothing.
fn host(world: &World, application: &mut Application, call: &mut dyn FnMut(&mut Application)) {
    let went = catch_unwind(AssertUnwindSafe(|| call(application)));
    let Err(payload) = went else { return };
    if rustnative_core::scheduler::panic_message(&*payload) != ON_PURPOSE {
        std::panic::resume_unwind(payload);
    }
    world.note("a panic reached the host".to_owned());
    host(world, application, &mut |application| {
        world.count.0.update(|_| {});
        application.pump_tasks();
    });
}

/// Keeps the panics made on purpose out of the test's output.
fn quiet() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let message = rustnative_core::scheduler::panic_message(info.payload());
            if !message.ends_with("on purpose") {
                previous(info);
            }
        }));
    });
}

/// The events of `act` at `target`, as a host sends them, given what it
/// last sent focus to.
fn events(act: Act, target: NodeId, focused: &mut Option<NodeId>) -> Vec<Event> {
    let next = match act {
        Act::Click => return vec![Event::Click { target }],
        Act::Compose(step) => return vec![compose(target, step)],
        Act::ComposeFocused(step) => {
            return focused.map(|focused| compose(focused, step)).into_iter().collect();
        }
        Act::EndComposition => return Vec::new(),
        Act::Focus => Some(target),
        Act::Blur => None,
    };
    if *focused == next {
        return Vec::new();
    }
    let lost = std::mem::replace(focused, next).map(|target| Event::FocusLost { target });
    lost.into_iter().chain(next.map(|target| Event::FocusGained { target })).collect()
}

fn compose(target: NodeId, step: u8) -> Event {
    let composition = match step % 4 {
        0 => Composition::Started,
        1 => Composition::Updated { text: "ni".to_owned(), cursor: 2 },
        2 => Composition::Committed { text: "日".to_owned() },
        _ => Composition::Cancelled,
    };
    Event::Composition { target: Some(target), composition }
}

/// Plays `program`: each step queues its script and does something to a
/// button — one of those on screen now or at any time before. Returns what
/// happened.
fn play(program: &[(u8, Act, Vec<Op>)]) -> Result<Vec<String>, String> {
    quiet();
    let world = Rc::<World>::default();
    let played = catch_unwind(AssertUnwindSafe(|| {
        let executor = ManualExecutor::new();
        let mut application = Application::with_executor(
            Screen(Rc::clone(&world)),
            Window::new("t", Size::new(100, 100)),
            Services::default(),
            Theme::default(),
            Arc::new(executor.clone()),
        );
        let mut buttons: Vec<NodeId> = Vec::new();
        let mut focused = None;
        for (pick, act, script) in program {
            application.view().visit(&mut |node, _, _| {
                if matches!(node, Node::Button(_)) && !buttons.contains(&node.id()) {
                    buttons.push(node.id());
                }
            });
            world.scripts.borrow_mut().push_back(script.clone());
            let target = buttons[usize::from(*pick) % buttons.len()];
            *world.open.borrow_mut() = application.window_ids();
            if matches!(act, Act::EndComposition) {
                host(&world, &mut application, &mut |application| {
                    application.end_composition(WindowId::PRIMARY);
                });
            }
            for event in events(*act, target, &mut focused) {
                host(&world, &mut application, &mut |application| {
                    application.dispatch(event.clone());
                });
            }
            if world.flush.take() {
                executor.run_until_stalled();
                host(&world, &mut application, &mut |application| {
                    application.pump_tasks();
                });
                host(&world, &mut application, &mut |application| {
                    application.pump_deferred();
                });
            }
            assert_eq!(*world.faults.borrow(), Vec::<String>::new());
            assert_eq!(application.window_ids().len(), 1 + world.others.get(), "windows");
            let tree = application.components();
            // A program can ask for more windows than one turn opens.
            let error = tree.last_render_error();
            let refused = matches!(error, Some(RenderError::TooManyWindows { .. }));
            assert!(error.is_none() || refused, "{error:?}");
            let view = tree.view();
            TreeSnapshot::from_node(&view).unwrap();
            let rendered = tree.last_render_log().iter();
            let rendered = rendered.map(|record| (record.path.clone(), record.cause.clone()));
            world.note(format!("rendered {:?}", rendered.collect::<Vec<_>>()));
            view.visit(&mut |node, _, _| {
                if let Node::Label(label) = node {
                    // L3-F2: a render whose output was lost is not seen here.
                    let slot = label.text().chars().next().and_then(|slot| slot.to_digit(10));
                    if let Some(slot) = slot {
                        let says = &world.slots[slot as usize].says;
                        assert_eq!(label.text(), *says.borrow(), "an old output is shown");
                    }
                }
                world.note(format!("shows {:?}", node.id().local_key()));
            });
        }
        drop(application);
        for cleaned in world.cleanups.borrow().iter() {
            assert_eq!(cleaned.get(), 1, "each effect is cleaned up once");
        }
    }));
    match played {
        Ok(()) => Ok(world.log.take()),
        Err(payload) => {
            let why = rustnative_core::scheduler::panic_message(&*payload);
            Err(format!("{why}\nafter:\n{}", world.log.take().join("\n")))
        }
    }
}

fn op() -> impl Strategy<Value = Op> {
    let slot = 0..SLOTS;
    prop_oneof![
        1 => (0..2 * SLOTS).prop_map(Op::Dispatch),
        // Twice as likely: nothing happens in a slot no one is in.
        2 => slot.clone().prop_map(Op::Mount),
        1 => slot.clone().prop_map(Op::Unmount),
        1 => slot.clone().prop_map(Op::SetProps),
        1 => slot.clone().prop_map(Op::Spawn),
        1 => slot.clone().prop_map(Op::Fail),
        1 => Just(Op::Flush),
        1 => slot.clone().prop_map(Op::Store),
        1 => slot.prop_map(Op::Provide),
        1 => (0..3_u8).prop_map(Op::Open),
        1 => any::<u8>().prop_map(Op::Close),
    ]
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        4 => Just(Act::Click),
        2 => Just(Act::Focus),
        1 => Just(Act::Blur),
        1 => any::<u8>().prop_map(Act::Compose),
        3 => any::<u8>().prop_map(Act::ComposeFocused),
        1 => Just(Act::EndComposition),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 10_000, ..ProptestConfig::default() })]

    // Task 3.2
    #[test]
    fn a_tree_changed_from_inside_itself_stays_whole_and_repeatable(
        program in prop::collection::vec(
            (any::<u8>(), act(), prop::collection::vec(op(), 0..7)),
            1..9,
        ),
    ) {
        let first = play(&program);
        prop_assert!(first.is_ok(), "{}", first.unwrap_err());
        prop_assert_eq!(first, play(&program), "a second run did something else");
    }
}

/// The property above holds of a tree that does nothing, too: this program
/// shows that a step does what its script says.
#[test]
fn a_program_reaches_every_kind_of_change() {
    let program = [
        (0, vec![Op::Mount(0), Op::Mount(1), Op::Mount(2), Op::Mount(3)]),
        // The buttons in the order they appear: the root's, then 0, 2, 1, 3.
        (1, vec![Op::Spawn(2), Op::Dispatch(1), Op::Flush]),
        (0, vec![Op::Fail(3)]),
        (0, vec![Op::SetProps(0), Op::Unmount(2)]),
        (1, vec![Op::Mount(2)]),
        (0, vec![Op::Mount(2)]),
    ];
    let program = program.map(|(pick, script)| (pick, Act::Click, script));
    let log = play(&program).unwrap();
    for line in [
        "0 of type 0 renders 0",
        "3 starts 0",
        "0 of type 0 is told Run",
        "3 stops 0",
        "shows Some(\"retry\")",
        "0 of type 0 renders 1",
    ] {
        assert!(log.iter().any(|seen| seen == line), "no {line:?} in:\n{}", log.join("\n"));
    }
    assert_eq!(log.iter().filter(|line| line.starts_with("0 hears Click")).count(), 1);
}

/// L3-F2: 0 has a new output, and then 2, inside it or beside it, panics.
#[test]
fn a_program_reaches_a_panic_no_boundary_contains() {
    let program = [
        (0, Act::Click, vec![Op::Mount(0), Op::Mount(2), Op::Mount(1)]),
        (0, Act::Click, vec![Op::Store(0), Op::Fail(2)]),
        (0, Act::Click, vec![Op::Store(1), Op::Fail(0), Op::Fail(3)]),
    ];
    let log = play(&program).unwrap();
    let escaped =
        |log: &[String]| log.iter().filter(|line| *line == "a panic reached the host").count();
    assert_eq!(escaped(&log), 2, "{}", log.join("\n"));

    // Beside 1, which is older and so renders first, in a parent that does
    // not render itself: `play` sees that 1's new output is on the screen.
    let program = [
        (0, Act::Click, vec![Op::Mount(1)]),
        (0, Act::Click, vec![Op::Mount(0)]),
        (1, Act::Click, vec![Op::Fail(0)]),
    ];
    let log = play(&program).unwrap();
    assert_eq!(escaped(&log), 1, "{}", log.join("\n"));
}

/// The input method starts anew in a node that is composing. The component
/// hears that the old session was cancelled, and what that changes panics
/// before it hears of the new one.
#[test]
fn a_session_whose_start_a_panic_lost_is_not_ended() {
    let program = |last| {
        [
            (0, Act::Click, vec![Op::Mount(0)]),
            (1, Act::Focus, vec![]),
            (0, Act::ComposeFocused(0), vec![Op::Fail(2)]),
            (0, Act::ComposeFocused(0), vec![Op::Mount(2)]),
            (0, last, vec![]),
        ]
    };
    let says = (0..4).map(Act::ComposeFocused);
    for last in says.chain([Act::Blur, Act::EndComposition]) {
        let log = play(&program(last)).unwrap_or_else(|why| panic!("{last:?}: {why}"));
        assert!(log.iter().any(|line| line == "a panic reached the host"));
        let typed = log.iter().any(|line| line.starts_with("0 hears TextInput"));
        let commits = matches!(last, Act::ComposeFocused(2));
        assert_eq!(typed, commits, "what was committed is typed: {}", log.join("\n"));
    }
}

#[test]
fn a_program_reaches_focus_composition_stores_and_windows() {
    let program = [
        (0, Act::Click, vec![Op::Mount(0), Op::Mount(2)]),
        // The root's button, then 0's and 2's.
        (1, Act::Focus, vec![]),
        (0, Act::ComposeFocused(1), vec![]),
        (2, Act::Focus, vec![Op::Store(2), Op::Provide(0)]),
        (0, Act::Click, vec![Op::Open(1)]),
        (0, Act::Click, vec![Op::Close(1)]),
    ];
    let log = play(&program).unwrap();
    let hears = |what: &str| log.iter().position(|line| line.starts_with(what));
    let committed =
        log.iter().position(|line| line.contains("Committed { text: \"ni\" }")).unwrap();
    assert!(log[committed].starts_with("0 hears"));
    assert!(committed < hears("0 hears FocusLost").unwrap());
    assert!(hears("0 hears TextInput").is_some() && hears("2 hears FocusGained").is_some());
    for line in ["2 reads 1 and 1", "a window 1 deep renders 1", "a window 0 deep renders 1"] {
        assert!(log.iter().any(|seen| seen == line), "no {line:?} in:\n{}", log.join("\n"));
    }
}

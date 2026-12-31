//! WebAssembly subtrees (Web milestone A, `C32-2` in the browser).
//!
//! - [`counter`]: a client component, the same definition as generated
//!   JavaScript and as WebAssembly, for the equivalence of the two.
//! - [`notes`]: two replicas of a text edited apart and merged with a
//!   replicated sequence (RGA), with a timer on the host's clock — full Rust
//!   in the browser, where the client subset would not reach.
//! - [`pair`]: a component of two counters.
//! - [`loaded`]: a counter that a task which is ready at once puts in the place
//!   of another component, or a message of the first render in a browser.
//! - [`busy`]: a task that is always ready, beside a button.
//! - [`editor`]: an editor that draws its own text and names its caret.
//! - [`spoken`]: says the language and direction it is in.
//! - [`place`]: says what the browser it is in is like;
//! - [`rows`]: takes the keyboard along its rows.
//!
//! Built for the browser with
//! `cargo build -p web-subtree --target wasm32-unknown-unknown --release`.

rustnative_web::wasm_subtree! {
    "counter" => rustnative_web::Client<counter::Counter>,
    "notes" => notes::Notes,
    "pair" => pair::Pair,
    "loaded" => loaded::Loaded,
    "busy" => busy::Busy,
    "editor" => editor::Editor,
    "spoken" => spoken::Spoken,
    "place" => place::Place,
    "rows" => rows::Rows,
}

#[rustnative_web::client]
pub mod counter {
    use rustnative_core::{AccessibilityInfo, AccessibilityRole, Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    /// A counter, a name, and a switch.
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Counter {
        /// The count.
        pub count: i32,
        /// The name typed.
        pub name: String,
        /// The switch.
        pub on: bool,
    }

    impl Counter {
        /// Handles an event.
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            let _ = fx;
            match event {
                Event::Click { target } if target == NodeId::from_key("add") => self.count += 1,
                Event::Click { target } if target == NodeId::from_key("reset") => self.count = 0,
                Event::TextChanged { target, value } if target == NodeId::from_key("name") => {
                    self.name = value;
                }
                Event::Toggled { target, on } if target == NodeId::from_key("on") => self.on = on,
                _ => {}
            }
        }

        /// The view.
        #[must_use]
        pub fn view(&self) -> Node {
            Node::column(
                "counter",
                [
                    Node::label("count", format!("Count: {}", self.count)),
                    Node::button("add", "Add"),
                    Node::button("reset", "Reset"),
                    Node::text_input("name", self.name.clone()).with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::TextInput)
                            .name("Name")
                            .focusable(true),
                    ),
                    Node::label("greeting", format!("Hello, {}", self.name)),
                    Node::toggle("on", "On", self.on),
                ],
            )
        }
    }
}

pub mod notes {
    //! Two replicas of one text, edited apart and merged.

    use std::time::Duration;

    use rustnative_core::{Component, ComponentContext, Event, Node, NodeId};
    use rustnative_sync::clock::Hlc;
    use rustnative_sync::crdt::{Crdt, Rga};
    use serde::{Deserialize, Serialize};

    /// Where the text starts.
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct NotesProps {
        /// The initial text.
        pub text: String,
    }

    /// What the component's own task sends: a tick of its timer.
    #[derive(Debug, Clone, Copy)]
    pub struct Tick;

    /// See the [module documentation](self).
    pub struct Notes {
        props: NotesProps,
        left: Rga<char>,
        right: Rga<char>,
        counter: u32,
        ticks: u32,
        ticking: bool,
    }

    impl Notes {
        /// An element id: this component's edits are ordered by their
        /// counter, and two replicas' by their replica.
        fn stamp(&mut self, replica: u64) -> Hlc {
            self.counter += 1;
            Hlc { wall: 0, counter: self.counter, replica }
        }

        fn type_into(&mut self, left: bool, character: char) {
            let id = self.stamp(if left { 1 } else { 2 });
            let replica = if left { &mut self.left } else { &mut self.right };
            let end = replica.text().chars().count();
            replica.insert(end, character, id);
        }
    }

    impl Component for Notes {
        type Props = NotesProps;
        type Message = Tick;

        fn new(props: NotesProps) -> Self {
            let mut base = Rga::default();
            for (index, character) in props.text.chars().enumerate() {
                let index_u32 = u32::try_from(index).unwrap_or(u32::MAX);
                base.insert(index, character, Hlc { wall: 0, counter: index_u32, replica: 0 });
            }
            let counter = u32::try_from(props.text.chars().count()).unwrap_or(u32::MAX);
            Self { left: base.clone(), right: base, props, counter, ticks: 0, ticking: false }
        }

        fn props(&self) -> &NotesProps {
            &self.props
        }

        fn set_props(&mut self, props: NotesProps) {
            self.props = props;
        }

        fn view(&self) -> Node {
            Node::column(
                "notes",
                [
                    Node::label("left", self.left.text()),
                    Node::label("right", self.right.text()),
                    Node::button("type-left", "Type on the left"),
                    Node::button("type-right", "Type on the right"),
                    Node::button("merge", "Merge"),
                    Node::label("ticks", format!("Ticks: {}", self.ticks)),
                ],
            )
        }

        fn update(&mut self, event: Event) {
            let Event::Click { target } = event else { return };
            if target == NodeId::from_key("type-left") {
                self.type_into(true, 'a');
            } else if target == NodeId::from_key("type-right") {
                self.type_into(false, 'b');
            } else if target == NodeId::from_key("merge") {
                let (left, right) = (self.left.clone(), self.right.clone());
                self.left.merge(&right);
                self.right.merge(&left);
            }
        }

        fn message(&mut self, _: Tick) {
            self.ticks += 1;
            self.ticking = false;
        }

        fn render(&mut self, context: &mut ComponentContext<'_, Tick>) -> Node {
            // A timer on the host's clock: three ticks, a tenth of a second
            // apart — where the component runs, not while a server renders
            // its first markup.
            let server =
                context.services().extension::<rustnative_web::client::ServerRender>().is_some();
            if self.ticks < 3 && !self.ticking && !server {
                self.ticking = true;
                let tick = context.sleep(Duration::from_millis(100));
                context.spawn(async move {
                    tick.await;
                    Tick
                });
            }
            self.view()
        }

        fn inspect(&self) -> Option<serde_json::Value> {
            Some(
                serde_json::json!({ "left": self.left.text(), "right": self.right.text(), "ticks": self.ticks }),
            )
        }
    }
}

pub mod pair {
    //! Two counters, each a component of its own.

    use rustnative_core::{Component, ComponentContext, Event, Node};
    use rustnative_web::Client;

    use super::counter::Counter;

    /// See the [module documentation](self).
    pub struct Pair;

    impl Component for Pair {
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
            Node::column("pair", [])
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let counters = ["left", "right"].map(|side| {
                let start = Counter::default();
                context.child_with_props::<Client<Counter>, _>(side, start, Client::new)
            });
            Node::row("pair", counters)
        }
    }
}

pub mod loaded {
    //! One component in the place of another, by a task that is ready at once or
    //! by a message.

    use rustnative_core::{Component, ComponentContext, Event, Node};
    use rustnative_web::Client;

    use super::counter::Counter;

    /// See the [module documentation](self).
    #[derive(Default)]
    pub struct Loaded {
        /// Whether the first render in a browser sends the count, and no task.
        sends: bool,
        asked: bool,
        count: Option<i32>,
    }

    /// What is there until the count is.
    struct Loading;

    impl Component for Loading {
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
            Node::label("count", "Loading")
        }
        fn update(&mut self, _: Event) {}
    }

    impl Component for Loaded {
        type Props = bool;
        type Message = i32;
        fn new(sends: bool) -> Self {
            Self { sends, ..Self::default() }
        }
        fn props(&self) -> &bool {
            &self.sends
        }
        fn set_props(&mut self, sends: bool) {
            self.sends = sends;
        }
        fn view(&self) -> Node {
            Node::column("loaded", [])
        }
        fn update(&mut self, _: Event) {}
        fn message(&mut self, count: i32) {
            self.count = Some(count);
        }
        fn render(&mut self, context: &mut ComponentContext<'_, i32>) -> Node {
            if !self.asked {
                self.asked = true;
                let server = context
                    .services()
                    .extension::<rustnative_web::client::ServerRender>()
                    .is_some();
                if !self.sends {
                    context.spawn_local(async { 7 });
                } else if !server {
                    context.callback().send(7);
                }
            }
            let part = match self.count {
                None => context.child_with_props::<Loading, _>("part", (), Loading::new),
                Some(count) => {
                    let start = Counter { count, ..Counter::default() };
                    context.child_with_props::<Client<Counter>, _>("part", start, Client::new)
                }
            };
            Node::column("loaded", [part])
        }
    }
}

pub mod busy {
    //! A task that wakes itself on every poll, as a long computation cut into
    //! steps does: what the person does and sees goes on beside it.

    use std::cell::Cell;
    use std::pin::Pin;
    use std::rc::Rc;
    use std::task::{Context, Poll};

    use rustnative_core::{Component, ComponentContext, Event, Node, NodeId};
    use serde::{Deserialize, Serialize};

    /// What the task does.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct BusyProps {
        /// Whether each step changes what is shown.
        pub tells: bool,
    }

    /// See the [module documentation](self).
    pub struct Busy {
        props: BusyProps,
        steps: Rc<Cell<u64>>,
        stop: Rc<Cell<bool>>,
        started: bool,
        poked: Option<u64>,
        told: u64,
    }

    /// Ready the second time it is polled.
    struct YieldNow(bool);

    impl Future for YieldNow {
        type Output = ();

        fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
            if self.0 {
                return Poll::Ready(());
            }
            self.0 = true;
            context.waker().wake_by_ref();
            Poll::Pending
        }
    }

    impl Component for Busy {
        type Props = BusyProps;
        type Message = u64;

        fn new(props: BusyProps) -> Self {
            let (steps, stop) = (Rc::default(), Rc::default());
            Self { props, steps, stop, started: false, poked: None, told: 0 }
        }

        fn props(&self) -> &BusyProps {
            &self.props
        }

        fn set_props(&mut self, props: BusyProps) {
            self.props = props;
        }

        fn view(&self) -> Node {
            let poked = self.poked.map_or_else(|| "not yet".into(), |steps| steps.to_string());
            Node::column(
                "busy",
                [
                    Node::label("poked", poked),
                    Node::label("told", self.told.to_string()),
                    Node::button("poke", "Poke"),
                    Node::button("stop", "Stop"),
                ],
            )
        }

        fn update(&mut self, event: Event) {
            let Event::Click { target } = event else { return };
            if target == NodeId::from_key("poke") {
                self.poked = Some(self.steps.get());
            } else if target == NodeId::from_key("stop") {
                self.stop.set(true);
            }
        }

        fn message(&mut self, steps: u64) {
            self.told = steps;
        }

        fn render(&mut self, context: &mut ComponentContext<'_, u64>) -> Node {
            // Not while a server renders its first markup.
            let server =
                context.services().extension::<rustnative_web::client::ServerRender>().is_some();
            if !self.started && !server {
                self.started = true;
                let (steps, stop) = (Rc::clone(&self.steps), Rc::clone(&self.stop));
                let tell = self.props.tells.then(|| context.callback());
                context.spawn_local(async move {
                    while !stop.get() {
                        steps.set(steps.get() + 1);
                        if let Some(tell) = &tell {
                            tell.send(steps.get());
                        }
                        YieldNow(false).await;
                    }
                    steps.get()
                });
            }
            self.view()
        }
    }
}

pub mod spoken {
    //! A component that is in the language of the page it stands on.

    use rustnative_core::{Component, ComponentContext, Event, Node, keys};

    /// See the [module documentation](self).
    #[derive(Default)]
    pub struct Spoken {
        asked: u32,
    }

    impl Component for Spoken {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self::default()
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::column("spoken", [])
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Click { .. }) {
                self.asked += 1;
            }
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let locale = context.env(&keys::LOCALE);
            let rtl = context.env(&keys::LAYOUT_DIRECTION).is_rtl();
            let direction = if rtl { "right to left" } else { "left to right" };
            Node::column(
                "spoken",
                [
                    Node::label("said", format!("{} {direction}, {}", locale.tag(), self.asked)),
                    Node::button("ask", "Ask"),
                ],
            )
        }
    }
}

pub mod place {
    //! A component that is as the person's browser is.

    use rustnative_core::{Capability, Component, ComponentContext, Event, Node, keys};

    /// See the [module documentation](self).
    pub struct Place;

    impl Component for Place {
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
            Node::label("place", "")
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let scheme = context.env(&keys::COLOR_SCHEME);
            let motion = context.env(&keys::REDUCED_MOTION);
            let contrast = context.env(&keys::CONTRAST);
            let pointer = context.env(&keys::POINTER);
            let width = context.env(&keys::WINDOW_WIDTH);
            let class = context.env(&keys::SIZE_CLASS).width;
            let can = context.capabilities();
            let asks = [Capability::Storage, Capability::Clipboard, Capability::Notifications]
                .map(|it| can.supports(it));
            let is = format!("{scheme:?} {motion:?} {contrast:?} {pointer:?} {width} {class:?}");
            Node::label("place", format!("{is} {asks:?}"))
        }
    }
}

pub mod editor {
    //! An editor that draws its own text, eight pixels to a letter, and says
    //! where its caret is.

    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, Component, ComponentContext, Event, LayoutStyle,
        Node, Rect, SizeMode,
    };

    /// See the [module documentation](self).
    pub struct Editor {
        text: String,
    }

    impl Component for Editor {
        type Props = ();
        type Message = ();

        fn new((): ()) -> Self {
            Self { text: String::new() }
        }

        fn props(&self) -> &() {
            &()
        }

        fn set_props(&mut self, (): ()) {}

        fn view(&self) -> Node {
            Node::label_with_layout(
                "editor",
                self.text.clone(),
                LayoutStyle::new().width(SizeMode::Fixed(100)).height(SizeMode::Fixed(30)),
            )
            .with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).name("Text").focusable(true),
            )
        }

        fn update(&mut self, event: Event) {
            if let Event::TextInput { text, .. } = event {
                self.text.push_str(&text);
            }
        }

        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let letters = i32::try_from(self.text.chars().count()).unwrap_or(i32::MAX);
            let caret = Rect::new(letters.saturating_mul(8), 5, 1, 14);
            context.input().set_caret_area("editor", caret);
            self.view()
        }
    }
}

pub mod rows {
    //! Rows of which one is the stop of Tab; an arrow key takes the keyboard to
    //! the next, and Enter is a click on the row that has it.

    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, Component, ComponentContext, Event, InputRequests,
        KeyCode, Node,
    };

    /// See the [module documentation](self).
    pub struct Rows {
        at: usize,
        clicked: Vec<usize>,
        input: Option<InputRequests>,
    }

    impl Component for Rows {
        type Props = ();
        type Message = ();

        fn new((): ()) -> Self {
            Self { at: 0, clicked: Vec::new(), input: None }
        }

        fn props(&self) -> &() {
            &()
        }

        fn set_props(&mut self, (): ()) {}

        fn view(&self) -> Node {
            let row = |index: usize| {
                let info = AccessibilityInfo::new(AccessibilityRole::ListItem);
                Node::button(format!("row-{index}"), format!("Row {index}"))
                    .with_accessibility(info.focusable(index == self.at))
            };
            let rows = Node::column("rows", (0..3).map(row).collect::<Vec<_>>())
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List).name("Rows"));
            Node::column("root", [Node::label("clicked", format!("{:?}", self.clicked)), rows])
        }

        fn update(&mut self, event: Event) {
            match event {
                Event::KeyDown { key: KeyCode::ArrowDown, .. } => {
                    self.at = (self.at + 1) % 3;
                    if let Some(input) = &self.input {
                        input.focus(format!("row-{}", self.at));
                    }
                }
                Event::Click { target } => {
                    let row = (0..3).find(|index| target.is_key(&format!("row-{index}")));
                    self.clicked.extend(row);
                }
                _ => {}
            }
        }

        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            self.input = Some(context.input());
            self.view()
        }
    }
}

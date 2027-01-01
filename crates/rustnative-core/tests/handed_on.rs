//! When who renders, where a component hands another one's output on and what it
//! handed has changed since (`docs/invalidation.md`, "Content that is handed
//! on"): whoever gave it renders first, and nobody more often than he has to.
//! That what is shown is right is a law of its own, over generated pages.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustnative_core::{
    Callback, Component, ComponentContext, ComponentTree, EnvKey, Event, Node, SupervisionPolicy,
};

/// What the text says.
const TEXT: EnvKey<u32> = EnvKey::new("test.text", || 0);
/// Whether the last one of a chain shows what it is handed: where it is odd.
const OPEN: EnvKey<u32> = EnvKey::new("test.open", || 0);
/// Nobody reads it: a pass with it renders what is left from the one before.
const NOBODY: EnvKey<u32> = EnvKey::new("test.nobody", || 0);

thread_local! {
    /// The part whose next render panics.
    static PANICS: Cell<Option<&'static str>> = const { Cell::new(None) };
    /// What the effects of a [`card`] and its end did, in order.
    static DONE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn done() -> Vec<String> {
    DONE.take()
}

#[derive(Clone, PartialEq)]
enum Handed {
    Named(Vec<Node>),
    /// Equal where it is the same one: nobody sees what is in it.
    Shared(Rc<Vec<Node>>),
}

#[derive(Clone)]
struct Props {
    name: &'static str,
    render: Render,
    handed: Handed,
    tells: Option<Callback<()>>,
}

impl PartialEq for Props {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.handed == other.handed && self.tells == other.tells
    }
}

/// A component that renders as its props say.
struct Part {
    props: Props,
    /// How often its button was pressed.
    pressed: u32,
    /// How often a part below told it so.
    told: u32,
}

impl Part {
    /// What it was handed, if it is to show it.
    fn shown(&self, is_shown: bool) -> Vec<Node> {
        match &self.props.handed {
            _ if !is_shown => Vec::new(),
            Handed::Named(all) => all.clone(),
            Handed::Shared(all) => all.to_vec(),
        }
    }
}

impl Component for Part {
    type Props = Props;
    type Message = ();
    fn new(props: Props) -> Self {
        Self { props, pressed: 0, told: 0 }
    }
    fn props(&self) -> &Props {
        &self.props
    }
    fn set_props(&mut self, props: Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.pressed += 1;
            if let Some(tells) = &self.props.tells {
                tells.send(());
            }
        }
    }
    fn message(&mut self, (): ()) {
        self.told += 1;
    }
    fn unmounted(&mut self) {
        if self.props.name == "card" {
            DONE.with_borrow_mut(|done| done.push("gone".to_owned()));
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let node = (self.props.render)(self, context);
        if PANICS.get() == Some(self.props.name) {
            PANICS.set(None);
            // Without the hook, which would print it.
            std::panic::resume_unwind(Box::new("a render failed on purpose"));
        }
        node
    }
}

type Render = fn(&Part, &mut ComponentContext<'_, ()>) -> Node;

fn part(
    context: &mut ComponentContext<'_, ()>,
    name: &'static str,
    render: Render,
    handed: Handed,
) -> Node {
    context.child_with_props(name, Props { name, render, handed, tells: None }, Part::new)
}

fn window(render: Render) -> ComponentTree {
    let handed = Handed::Named(Vec::new());
    ComponentTree::new(Part::new(Props { name: "main", render, handed, tells: None }))
}

/// A text of a component of its own.
fn text(context: &mut ComponentContext<'_, ()>) -> Node {
    let render: Render = |_, context| Node::label("text", format!("text {}", context.env(&TEXT)));
    part(context, "text", render, Handed::Named(Vec::new()))
}

/// The names of those that rendered in the last pass, in order.
fn rendered(tree: &ComponentTree) -> Vec<&str> {
    let log = tree.last_render_log().iter();
    log.map(|record| record.path.rsplit('/').next().unwrap_or_default()).collect()
}

/// What the labels and the buttons of the window say, in order.
fn says(tree: &ComponentTree) -> Vec<String> {
    let mut all = Vec::new();
    tree.view().visit(&mut |node, _, _| match node {
        Node::Label(label) => all.push(label.text().to_owned()),
        Node::Button(button) => all.push(button.text().to_owned()),
        _ => {}
    });
    all
}

fn press(tree: &mut ComponentTree, says: &str) -> bool {
    let mut target = None;
    tree.view().visit(&mut |node, _, _| {
        if matches!(node, Node::Button(button) if button.text() == says) {
            target = Some(node.id());
        }
    });
    tree.dispatch(Event::Click { target: target.expect("the button") })
}

/// The boxes of a chain, the outermost first.
const BOXES: [&str; 6] = ["box-0", "box-1", "box-2", "box-3", "box-4", "box-5"];

/// Hands what it is handed to the next box. The last one shows it where it is
/// open, and none of the others.
fn boxed(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let at = BOXES.iter().position(|name| *name == own.props.name);
    let shows = match at.and_then(|at| BOXES.get(at + 1)) {
        Some(next) => vec![part(context, next, boxed, own.props.handed.clone())],
        None => own.shown(context.env(&OPEN) % 2 == 1),
    };
    Node::column("box", shows)
}

fn chain(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let text = text(context);
    Node::column("main", [part(context, BOXES[0], boxed, Handed::Named(vec![text]))])
}

fn shared_chain(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let text = text(context);
    Node::column("main", [part(context, BOXES[0], boxed, Handed::Shared(Rc::new(vec![text])))])
}

/// The page and the boxes, each once, the outermost first.
fn all_once() -> Vec<&'static str> {
    std::iter::once("main").chain(BOXES).collect()
}

/// The last box of a chain has an old text, as has each that handed it on: all
/// of them render, each after the one that gives to it, and each once.
#[test]
fn givers_that_were_handed_something_old_render_outermost_first_and_once() {
    let mut tree = window(chain);
    for turn in 1..4 {
        tree.set_environment(&TEXT, turn);
        assert_eq!(rendered(&tree), ["text"], "nobody shows it");
        tree.set_environment(&OPEN, 2 * turn - 1);
        assert_eq!(rendered(&tree), all_once());
        assert_eq!(says(&tree), [format!("text {turn}")]);
        // Nothing of it is old: it is by itself, and so is the text.
        tree.set_environment(&OPEN, 2 * turn);
        assert_eq!(rendered(&tree), ["box-5"]);
    }
}

/// The same where no props tell what is in them: a box is seen to have a text
/// when it shows it first. Who gave it then renders after it, and gives it
/// anew; so does the one above, and so on. So each box renders once, and once
/// more for each that renders after it; from then on it is known.
#[test]
fn a_box_renders_again_only_for_each_giver_that_renders_after_it() {
    let mut tree = window(shared_chain);
    tree.set_environment(&TEXT, 1);
    tree.set_environment(&OPEN, 1);
    assert_eq!(says(&tree), ["text 1"]);
    let log = rendered(&tree);
    println!("{log:?}");
    for (above, name) in BOXES.iter().enumerate() {
        let times = log.iter().filter(|one| *one == name).count();
        assert!(times <= above + 2, "{name} rendered {times} times: {log:?}");
    }
    for turn in 2..4 {
        tree.set_environment(&OPEN, 2 * turn - 2);
        tree.set_environment(&TEXT, turn);
        tree.set_environment(&OPEN, 2 * turn - 1);
        assert_eq!(says(&tree), [format!("text {turn}")]);
        assert_eq!(rendered(&tree), all_once());
    }
}

/// Any of the givers panics in the render that is to hand on the text as it is.
/// The next pass has nobody show the old one.
#[test]
fn a_giver_that_panics_when_it_is_to_hand_on_does_so_in_the_next_pass() {
    for (page, panics) in [chain as Render, shared_chain]
        .into_iter()
        .flat_map(|page| all_once().into_iter().map(move |panics| (page, panics)))
        .step_by(if cfg!(miri) { 5 } else { 1 })
    {
        let mut tree = window(page);
        tree.set_environment(&OPEN, 1);
        tree.set_environment(&OPEN, 2);
        tree.set_environment(&TEXT, 1);
        PANICS.set(Some(panics));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tree.set_environment(&OPEN, 3);
        }));
        assert!(result.is_err(), "{panics} panicked");
        tree.set_environment(&NOBODY, 1);
        assert_eq!(says(&tree), ["text 1"], "after {panics} panicked");
        let log = rendered(&tree);
        assert!(
            all_once().iter().all(|name| log.iter().filter(|one| one == &name).count() <= 1),
            "after {panics} panicked: {log:?}"
        );
        tree.set_environment(&TEXT, 2);
        assert_eq!(says(&tree), ["text 2"], "after {panics} panicked");
    }
}

/// What an effect of the card did, and its button; with what it is handed once
/// it was pressed.
fn card(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let pressed = own.pressed;
    let _ = context.env(&OPEN);
    context.effect("pressed", pressed, move |_| {
        DONE.with_borrow_mut(|done| done.push(format!("begin {pressed}")));
        Box::new(move || DONE.with_borrow_mut(|done| done.push(format!("end {pressed}"))))
    });
    let button = Node::button("press", format!("pressed {pressed}"));
    Node::column("card", std::iter::once(button).chain(own.shown(pressed > 0)))
}

/// A shelf that has no card any more once it is open.
fn shelf(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let is_open = context.env(&OPEN) % 2 == 1;
    let card = (!is_open).then(|| part(context, "card", card, own.props.handed.clone()));
    Node::column("shelf", card)
}

fn page_of_a_shelf(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let text = text(context);
    Node::column("main", [part(context, "shelf", shelf, Handed::Named(vec![text]))])
}

/// The card was to render too, with the new text: it goes, and does not.
#[test]
fn a_giver_that_takes_out_who_was_to_change_ends_it_once() {
    let mut tree = window(page_of_a_shelf);
    assert_eq!(done(), ["begin 0"]);
    tree.set_environment(&TEXT, 1);
    tree.set_environment(&OPEN, 1);
    assert_eq!(rendered(&tree), ["main", "shelf"]);
    assert_eq!(says(&tree), [""; 0]);
    let mut done_ = done();
    done_.sort();
    assert_eq!(done_, ["end 0", "gone"]);
    tree.set_environment(&OPEN, 2);
    assert_eq!(rendered(&tree), ["shelf", "card"]);
    assert_eq!((says(&tree), done()), (vec!["pressed 0".to_owned()], vec!["begin 0".to_owned()]));
}

/// A card that has an old text is pressed: the page renders before it, and the
/// card keeps what the press did to it. Its effect ends and begins once.
#[test]
fn a_press_on_a_card_with_an_old_text_counts_once() {
    let mut tree = window(page_of_a_shelf);
    done();
    for turn in 1..4 {
        tree.set_environment(&TEXT, turn);
        assert!(press(&mut tree, &format!("pressed {}", turn - 1)));
        assert_eq!(rendered(&tree), ["main", "shelf", "card"]);
        assert_eq!(says(&tree), [format!("pressed {turn}"), format!("text {turn}")]);
        assert_eq!(done(), [format!("end {}", turn - 1), format!("begin {turn}")]);
        tree.set_environment(&NOBODY, turn);
        assert_eq!(done(), [""; 0]);
    }
}

/// A page that is told by its card, and lets it go when it was told twice.
fn told(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let text = text(context);
    let handed = Handed::Named(vec![text]);
    let tells = Some(context.callback());
    let props = Props { name: "card", render: card, handed, tells };
    let card = (own.told < 2).then(|| context.child_with_props("card", props, Part::new));
    let says = Node::label("told", format!("told {}", own.told));
    Node::column("main", std::iter::once(says).chain(card))
}

/// The card's press tells its page, which takes the card out the second time.
/// Each press is told once, though the page had to render for the card anyway.
#[test]
fn a_press_that_takes_its_own_card_out_is_told_once() {
    let mut tree = window(told);
    done();
    tree.set_environment(&TEXT, 1);
    assert!(press(&mut tree, "pressed 0"));
    assert_eq!(rendered(&tree), ["main", "card"]);
    assert_eq!(says(&tree), ["told 1", "pressed 1", "text 1"]);
    assert_eq!(done(), ["end 0", "begin 1"]);
    tree.set_environment(&TEXT, 2);
    assert!(press(&mut tree, "pressed 1"));
    assert_eq!(rendered(&tree), ["main"]);
    assert_eq!(says(&tree), ["told 2"]);
    let mut done = done();
    done.sort();
    assert_eq!(done, ["end 1", "gone"]);
}

/// A page whose shelf is in an error boundary, and the card in that.
fn guarded(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let text = text(context);
    let handed = Handed::Named(vec![text]);
    let props = Props { name: "shelf", render: shelf, handed, tells: None };
    let failed = |_: &_| Node::button("retry", "retry");
    let guard = context.boundary::<Part>("guard", props, SupervisionPolicy::Isolate, failed);
    Node::column("main", [guard])
}

/// A boundary between the hands has contained a failure, and the text has
/// changed since: what it builds again has the text as it is.
#[test]
fn a_boundary_that_tries_again_hands_on_what_is_as_it_is_now() {
    for panics in ["shelf", "card"] {
        let mut tree = window(guarded);
        done();
        tree.set_environment(&TEXT, 1);
        PANICS.set(Some(panics));
        // The shelf has no card, or it is the card that renders.
        if panics == "shelf" {
            tree.set_environment(&OPEN, 1);
            tree.set_environment(&OPEN, 2);
        } else {
            assert!(press(&mut tree, "pressed 0"));
        }
        assert_eq!(says(&tree), ["retry"], "{panics}");
        assert_eq!(tree.take_failures().len(), 1, "{panics}");
        tree.set_environment(&TEXT, 2);
        assert_eq!(rendered(&tree), ["text"], "{panics}");
        assert!(press(&mut tree, "retry"));
        assert_eq!(rendered(&tree), ["main", "guard", "content", "card"], "{panics}");
        assert!(press(&mut tree, "pressed 0"));
        assert_eq!(says(&tree), ["pressed 1", "text 2"], "{panics}");
        tree.set_environment(&TEXT, 3);
        assert_eq!(says(&tree), ["pressed 1", "text 3"], "{panics}");
        assert_eq!(tree.take_failures().len(), 0, "{panics}");
    }
}

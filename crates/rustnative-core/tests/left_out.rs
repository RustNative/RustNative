//! A component that is asked for and left out of the window takes no click, and no
//! action of assistive technology. What comes late and is right counts all the
//! same: whatever is said of a field, a number or a press that had begun, and a
//! command, which belongs to who declares it.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::time::Duration;

use rustnative_core::{
    AccessibleAction, AccessibleActionKind, Command, CommandId, Component, ComponentContext,
    ComponentTree, EnvKey, Event, KeyCode, KeyModifiers, Node, NodeId, Point, PointerButton,
    PointerEvent, PointerKind, Preference, PreferenceKey, Shortcut, Store,
};

const SAVE: CommandId = CommandId::new("save");
const SLOT: EnvKey<Vec<Node>> = EnvKey::new("test.slot", Vec::new);

/// What goes up.
#[derive(Debug, Clone, PartialEq)]
struct Bar(Vec<Node>);

impl Preference for Bar {
    fn reduce(mut self, next: Self) -> Self {
        self.0.extend(next.0);
        self
    }
}

const BAR: PreferenceKey<Bar> = PreferenceKey::new("test.bar");

thread_local! {
    static GIVEN: Store<Vec<Node>> = Store::new("test.given", Vec::new());
    /// Whether the dialog has paid.
    static PAID: Store<bool> = Store::new("test.paid", false);
}

type Render = fn(&Part, &mut ComponentContext<'_, ()>) -> Node;

/// A component that renders as it is told, and notes what reaches it.
struct Part {
    props: (Render, Vec<Node>),
    heard: Vec<&'static str>,
}

impl Component for Part {
    type Props = (Render, Vec<Node>);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props, heard: Vec::new() }
    }
    fn props(&self) -> &Self::Props {
        &self.props
    }
    fn set_props(&mut self, props: Self::Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn inspect(&self) -> Option<serde_json::Value> {
        Some(self.heard.clone().into())
    }
    fn update(&mut self, event: Event) {
        let heard = match event {
            Event::Click { .. } => "click",
            Event::AccessibilityAction { .. } => "action",
            Event::Command { .. } => "command",
            Event::PointerUp { .. } => "up",
            Event::TextChanged { .. } => "text",
            Event::ValueChanged { .. } => "value",
            _ => return,
        };
        self.heard.push(heard);
        if heard == "click" {
            PAID.with(|paid| paid.set(true));
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        (self.props.0)(self, context)
    }
}

fn part(
    context: &mut ComponentContext<'_, ()>,
    name: &str,
    render: Render,
    given: Vec<Node>,
) -> Node {
    context.child_with_props(name, (render, given), Part::new)
}

fn page(render: Render) -> ComponentTree {
    PAID.with(|paid| paid.set(false));
    GIVEN.with(|given| given.set(Vec::new()));
    ComponentTree::new(Part::new((render, Vec::new())))
}

fn has_paid(context: &mut ComponentContext<'_, ()>) -> bool {
    PAID.with(|paid| context.select(paid, |paid| *paid))
}

/// A dialog with a button, a field, a number, and a command of its own. It never
/// disables anything itself.
fn dialog(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    context.command(Command::new(SAVE, "Save").shortcut(Shortcut::ctrl(KeyCode::Character('s'))));
    let pay = Node::button("go", "Pay");
    let info = pay.accessibility().clone().action(AccessibleActionKind::Invoke);
    let pay = pay.with_accessibility(info);
    Node::column("dialog", [pay, Node::text_input("name", ""), Node::slider("size", 1, 0, 9)])
}

/// Asks for the dialog always, and shows it until it has paid.
fn leaves_it_out(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let dialog = part(context, "dialog", dialog, Vec::new());
    let is_over = has_paid(context);
    Node::column("page", (!is_over).then_some(dialog))
}

fn find(tree: &ComponentTree, key: &str) -> NodeId {
    ["main/dialog", "main/card/dialog", "main/screen/dialog"]
        .iter()
        .find_map(|path| tree.find_node(Some(path), key))
        .unwrap()
}

/// Sends `event`, as a Live session does: it asks before whether the client could
/// have sent it. Whether it was taken.
fn send(tree: &mut ComponentTree, event: Event) -> bool {
    let could = tree.could_send(&event);
    let is_taken = tree.dispatch(event);
    assert_eq!(could, is_taken, "what a client could send is what is taken");
    is_taken
}

const fn action(target: NodeId) -> Event {
    Event::AccessibilityAction { target, element: None, action: AccessibleAction::Invoke }
}

/// The page with its dialog left out, after the dialog has heard one click; and the
/// dialog's button, field and number.
fn after_it_has_paid() -> (ComponentTree, [NodeId; 3]) {
    let mut tree = page(leaves_it_out);
    let all = ["go", "name", "size"].map(|key| find(&tree, key));
    assert!(send(&mut tree, Event::Click { target: all[0] }));
    assert!(!tree.view().contains_id(all[0]), "it closes with the first press");
    (tree, all)
}

fn heard(tree: &ComponentTree) -> Vec<String> {
    let all = tree.inspected_states();
    let (_, heard) = all.iter().find(|(path, _)| path.ends_with("/dialog")).unwrap();
    let heard = heard.as_array().unwrap().iter();
    heard.map(|one| one.as_str().unwrap().to_owned()).collect()
}

#[test]
fn a_dialog_that_is_left_out_pays_once() {
    let (mut tree, [pay, ..]) = after_it_has_paid();
    for _ in 0..2 {
        assert!(!send(&mut tree, Event::Click { target: pay }));
        assert!(!send(&mut tree, action(pay)));
    }
    assert_eq!(heard(&tree), ["click"]);
}

/// The last text of a field, the last number, and the end of a press come after the
/// render that left the dialog out, and say what was done before it.
#[test]
fn what_was_done_before_it_was_left_out_is_heard() {
    let (mut tree, [go, name, size]) = after_it_has_paid();
    let pointer =
        PointerEvent::new(0, PointerKind::Mouse, Point::new(1, 1), Duration::from_millis(1))
            .with_button(PointerButton::Primary);
    assert!(tree.dispatch(Event::TextChanged { target: name, value: "last".to_owned() }));
    assert!(tree.dispatch(Event::ValueChanged { target: size, value: 7 }));
    assert!(tree.dispatch(Event::PointerUp { target: go, pointer }));
    assert_eq!(heard(&tree), ["click", "text", "value", "up"]);
}

/// A command belongs to who declares it, and the dialog is asked for.
#[test]
fn a_command_of_one_that_is_left_out_counts_from_a_menu() {
    let (mut tree, _) = after_it_has_paid();
    assert!(tree.invoke_command(SAVE, None));
    assert_eq!(heard(&tree), ["click", "command"]);
}

#[test]
fn a_shortcut_of_one_that_is_left_out_counts() {
    let (mut tree, _) = after_it_has_paid();
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    assert!(tree.handle_shortcut(KeyCode::Character('s'), ctrl, None));
    assert_eq!(heard(&tree), ["click", "command"]);
}

/// So a dialog that pays turns its command off (docs/components.md), or the page
/// asks for it no more.
#[test]
fn a_command_that_is_off_or_gone_pays_no_second_time() {
    fn pays(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let shortcut = Shortcut::ctrl(KeyCode::Character('s'));
        let command = Command::new(SAVE, "Pay").shortcut(shortcut);
        context.command(command.enabled(own.heard.is_empty()));
        Node::column("dialog", [Node::button("go", "Pay").with_command(SAVE)])
    }
    fn keeps(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let _ = part(context, "dialog", pays, Vec::new());
        Node::column("page", [])
    }
    fn lets_go(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_over = has_paid(context);
        let dialog = (!is_over).then(|| part(context, "dialog", dialog, Vec::new()));
        Node::column("page", dialog)
    }
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    let mut tree = page(keeps);
    let pays = [(); 3].map(|()| tree.handle_shortcut(KeyCode::Character('s'), ctrl, None));
    assert_eq!(pays[1..], [false, false]);
    assert_eq!(heard(&tree), ["command"]);
    let mut tree = page(lets_go);
    let pay = find(&tree, "go");
    assert!(send(&mut tree, Event::Click { target: pay }));
    assert!(!tree.handle_shortcut(KeyCode::Character('s'), ctrl, None));
    assert!(!tree.invoke_command(SAVE, None));
}

/// The page renders between the finger going down and the click, and has another
/// button there that is equal to the one before.
#[test]
fn a_click_that_was_under_way_while_the_page_rendered_counts() {
    fn stays(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_over = has_paid(context);
        let dialog = part(context, "dialog", dialog, Vec::new());
        Node::column("page", [Node::label("says", format!("paid {is_over}")), dialog])
    }
    let mut tree = page(stays);
    let pay = find(&tree, "go");
    assert!(tree.render().is_ok());
    assert!(send(&mut tree, Event::Click { target: pay }));
    assert!(send(&mut tree, Event::Click { target: pay }), "it is shown all the time");
    assert_eq!(heard(&tree), ["click", "click"]);
}

/// Something else has decided that the dialog goes, and the page has not rendered
/// for it: the button is in the window, and a person presses it.
#[test]
fn a_press_before_the_page_has_rendered_counts() {
    let mut tree = page(leaves_it_out);
    let pay = find(&tree, "go");
    PAID.with(|paid| paid.set(true));
    assert!(send(&mut tree, Event::Click { target: pay }));
    assert!(!send(&mut tree, Event::Click { target: pay }));
    assert_eq!(heard(&tree), ["click"]);
}

/// A panel that closes is still in its place, and assistive technology may use it
/// as anybody else.
#[test]
fn assistive_technology_uses_a_panel_that_is_closing() {
    fn closes(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let dialog = part(context, "dialog", dialog, Vec::new());
        let is_over = has_paid(context);
        let dialog = if is_over { Node::row("closing", [dialog]) } else { dialog };
        Node::column("page", [dialog])
    }
    let mut tree = page(closes);
    let pay = find(&tree, "go");
    assert!(send(&mut tree, Event::Click { target: pay }));
    assert!(send(&mut tree, action(pay)));
    assert_eq!(heard(&tree), ["click", "action"]);
}

/// The button is asked whether it is in the window, and not its component: that one
/// may stand nowhere itself, or somebody else may show what it gives.
#[test]
fn a_button_that_somebody_shows_counts_wherever_its_component_is() {
    fn button_of(dialog: &Node) -> Node {
        let Node::Column(column) = dialog else { unreachable!("a dialog is a column") };
        column.children()[0].clone()
    }
    fn alone(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("page", [button_of(&part(context, "dialog", dialog, Vec::new()))])
    }
    fn card(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("card", own.props.1.clone())
    }
    fn in_a_card(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let dialog = part(context, "dialog", dialog, Vec::new());
        part(context, "card", card, vec![dialog])
    }
    fn provided(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        fn reads(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
            Node::column("card", context.env(&SLOT))
        }
        let dialog = part(context, "dialog", dialog, Vec::new());
        context.provide_env(&SLOT, vec![dialog]);
        part(context, "card", reads, Vec::new())
    }
    fn goes_up(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
            let dialog = part(context, "dialog", dialog, Vec::new());
            context.prefer(&BAR, Bar(vec![dialog]));
            Node::label("screen", "")
        }
        let shown = context.preference(&BAR).map(|bar| bar.0.clone()).unwrap_or_default();
        let screen = part(context, "screen", screen, Vec::new());
        Node::column("page", [Node::row("bar", shown), screen])
    }
    fn stored(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let dialog = part(context, "dialog", dialog, Vec::new());
        let store = GIVEN.with(Clone::clone);
        let shown = context.select(&store, Clone::clone);
        context.effect("gives", dialog.clone(), move |_| {
            store.set(vec![dialog]);
            Box::new(|| {})
        });
        Node::column("page", shown)
    }
    let pages: [(&str, Render); 5] = [
        ("alone", alone),
        ("in a card", in_a_card),
        ("provided", provided),
        ("in a preference", goes_up),
        ("in a store", stored),
    ];
    for (name, render) in pages {
        let mut tree = page(render);
        let pay = find(&tree, "go");
        assert!(tree.view().contains_id(pay), "{name}: it is shown");
        assert!(send(&mut tree, Event::Click { target: pay }), "{name}");
        assert!(send(&mut tree, action(pay)), "{name}");
    }
}

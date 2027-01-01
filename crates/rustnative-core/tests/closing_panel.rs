//! A panel that shows its content while it closes (`docs/invalidation.md`,
//! "Content"): the page goes on handing it over until the panel is gone, so
//! nothing is copied, nothing jumps back, and a press reaches nobody.

use std::time::Duration;

use rustnative_core::{
    AccessibilityTree, AnimatedProperty, AnimatedValue, Animation, Callback, Component,
    ComponentContext, ComponentTree, Event, Fill, Node, NodeId, Transition, TreeSnapshot,
};

/// A field and a button.
#[derive(Default)]
struct Form {
    name: String,
    sent: u32,
}

impl Component for Form {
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
        Node::column(
            "form",
            [
                Node::text_input("name", self.name.clone()),
                Node::button("send", format!("Sent {}", self.sent)),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::TextChanged { value, .. } => self.name = value,
            Event::Click { .. } => self.sent += 1,
            _ => {}
        }
    }
}

#[derive(Clone, PartialEq)]
struct PanelProps {
    content: Vec<Node>,
    closing: bool,
    closed: Callback<Panels>,
}

/// Fades out once it is told that it closes, and says when it has.
struct Panel {
    props: PanelProps,
    fades: bool,
}

impl Component for Panel {
    type Props = PanelProps;
    type Message = ();
    fn new(props: PanelProps) -> Self {
        Self { props, fades: false }
    }
    fn props(&self) -> &PanelProps {
        &self.props
    }
    fn set_props(&mut self, props: PanelProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        // Disabled as a whole: what is in it can still be seen, and no longer
        // be pressed, typed in or reached by the keyboard.
        Node::column("panel", self.props.content.clone()).disabled(self.props.closing)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::AnimationFinished { .. }) && self.props.closing {
            self.props.closed.send(Panels::Closed);
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.props.closing && !self.fades {
            let over = Transition::new(Duration::from_millis(200));
            let fade = Animation::new(AnimatedProperty::Opacity, AnimatedValue::opacity(0.0), over)
                .fill(Fill::Forwards);
            context.animations().animate("panel", fade);
        }
        self.fades = self.props.closing;
        self.view()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Panels {
    Open,
    Closing,
    Closed,
}

struct Page {
    panel: Panels,
}

impl Component for Page {
    type Props = ();
    type Message = Panels;
    fn new((): ()) -> Self {
        Self { panel: Panels::Open }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, event: Event) {
        if event == (Event::Click { target: NodeId::from_key("close") }) {
            self.panel = Panels::Closing;
        }
    }
    fn message(&mut self, panel: Panels) {
        self.panel = panel;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Panels>) -> Node {
        let closed = context.callback();
        let panel = (self.panel != Panels::Closed).then(|| {
            let form = context.child::<Form>("form");
            let props =
                PanelProps { content: vec![form], closing: self.panel == Panels::Closing, closed };
            context.child_with_props("panel", props, Panel::new)
        });
        Node::column("page", std::iter::once(Node::button("close", "Close")).chain(panel))
    }
}

#[test]
fn a_panel_shows_its_content_as_it_is_until_it_is_gone() -> Result<(), Box<dyn std::error::Error>> {
    let mut tree = ComponentTree::new(Page::new(()));
    let node = |tree: &ComponentTree, key| tree.find_node(None, key).ok_or("no such node");
    let (name, send) = (node(&tree, "name")?, node(&tree, "send")?);
    let (close, panel) = (node(&tree, "close")?, node(&tree, "panel")?);
    let shown = |tree: &ComponentTree| {
        let mut shown = Vec::new();
        tree.view().visit(&mut |node, _, _| match node {
            Node::TextInput(input) => shown.push(input.value().to_owned()),
            Node::Button(button) => shown.push(button.text().to_owned()),
            _ => {}
        });
        shown
    };

    // The panel is not told of this: it has the form as it was at first.
    assert!(tree.dispatch(Event::TextChanged { target: name, value: "Ada".into() }));
    assert!(tree.dispatch(Event::Click { target: send }));
    assert_eq!(shown(&tree), ["Close", "Ada", "Sent 1"]);

    assert!(tree.dispatch(Event::Click { target: close }));
    assert_eq!(shown(&tree), ["Close", "Ada", "Sent 1"], "nothing jumps back");

    // On its way out it answers nothing.
    assert!(!tree.dispatch(Event::Click { target: send }));
    assert!(!tree.dispatch(Event::TextChanged { target: name, value: "Bob".into() }));
    assert_eq!(shown(&tree), ["Close", "Ada", "Sent 1"]);
    let snapshot = TreeSnapshot::from_node(&tree.view())?;
    let told = AccessibilityTree::from_snapshot(&snapshot);
    assert!(told.node(send).is_some_and(|send| send.disabled), "told as one that is disabled");
    assert_eq!(snapshot.tab_order(|_| true, |_| true), [close], "skipped by the keyboard");

    let finished = Event::AnimationFinished { target: panel, property: AnimatedProperty::Opacity };
    assert!(tree.dispatch(finished));
    assert_eq!(shown(&tree), ["Close"]);
    assert_eq!(tree.find_node(None, "send"), None, "the form is gone with it");
    Ok(())
}

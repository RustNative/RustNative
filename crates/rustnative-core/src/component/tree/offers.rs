//! What a node can have sent: the check for an event from another machine
//! ([`ComponentTree::could_send`]).

use super::{ComponentTree, changes_value};
use crate::control::Control;
use crate::event::Event;
use crate::input::Composition;
use crate::node::Node;

/// The most items of a virtual list in sight at once, besides its overscan:
/// one a pixel high on a screen of 4096. A list that shows more is not bounded
/// by anything it scrolls in, and gains nothing by being virtual.
const MOST_IN_SIGHT: usize = 4096;

impl ComponentTree {
    /// Whether the node `event` names, as it was last rendered, could have
    /// sent it. A host that gets events from another machine asks before it
    /// dispatches one: what a native control or a page cannot do there is
    /// nobody's input, whoever wrote it, and a component's `update` need not
    /// look for it. Not so for a node that:
    ///
    /// - is not in the tree;
    /// - is disabled or hidden, itself or through a container, for what a
    ///   person does there;
    /// - is not in the window, for a click or an action of assistive technology;
    /// - is of another kind: text comes from a text field, a tick from a
    ///   checkbox, a radio button or a toggle;
    /// - is read-only ([`crate::AccessibilityInfo::read_only`]), for a new
    ///   value or text;
    /// - does not have the value: an option or a tab past the last, a number
    ///   out of the range, items a virtual list does not have, or more of them
    ///   than a screen shows;
    /// - does not declare the accessibility action, or its element does not.
    ///
    /// A click is taken of every node, as a browser sends one of whatever was
    /// clicked. A key press is, too: whether it does something is for the
    /// command it is a shortcut of ([`Self::handle_shortcut`]). So is raw
    /// text ([`Event::TextInput`], [`Event::Composition`]), which goes to
    /// whatever has the focus, but for a control a person types in: that one
    /// sends its whole value. So is news about a node, which says nothing a
    /// person did.
    #[must_use]
    pub fn could_send(&self, event: &Event) -> bool {
        let Some(target) = event.target() else { return true };
        let Some((_, global, _)) = self.route(target) else { return false };
        let Some(node) = self.node(global) else { return false };
        if matches!(event, Event::KeyDown { .. } | Event::KeyUp { .. }) {
            return true;
        }
        if self.is_refused(event, global) {
            return false;
        }
        let editable = || !self.is_read_only(node);
        let control = node.control_state();
        match event {
            Event::FocusGained { .. } => !self.is_inert(global),
            Event::TextChanged { .. } => {
                let typed_in = matches!(control, Some(Control::MultilineText { .. }));
                editable() && (typed_in || matches!(node, Node::TextInput(_)))
            }
            Event::Toggled { .. } => {
                let ticked = matches!(
                    control,
                    Some(Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. })
                );
                editable() && ticked
            }
            Event::ValueChanged { value, .. } => match control {
                Some(Control::Slider { min, max, .. } | Control::Spinner { min, max, .. }) => {
                    editable() && (min..=max).contains(&value)
                }
                _ => false,
            },
            Event::SelectionChanged { index, .. } => match control {
                Some(Control::Select { options: items, .. } | Control::ListBox { items, .. }) => {
                    editable() && index.is_none_or(|index| index < items.len())
                }
                _ => false,
            },
            Event::DateChanged { .. } => {
                editable() && matches!(control, Some(Control::DatePicker { .. }))
            }
            Event::TabSelected { index, .. } => {
                node.tabs().is_some_and(|tabs| *index < tabs.labels().len())
            }
            Event::VisibleRangeChanged { range, .. } => node.virtualization().is_some_and(|list| {
                let most = list.overscan.saturating_mul(2).saturating_add(MOST_IN_SIGHT);
                range.last_exclusive <= list.item_count
                    && range
                        .last_exclusive
                        .checked_sub(range.first)
                        .is_some_and(|items| items <= most)
            }),
            Event::AccessibilityAction { element, action, .. } => {
                let info = node.accessibility();
                let info = match element {
                    Some(element) => info.find_element(*element).map(crate::VirtualElement::info),
                    None => Some(info),
                };
                let changes = changes_value(event, node.accessibility().role());
                info.is_some_and(|info| info.supports(action.kind())) && (!changes || editable())
            }
            Event::Composition { composition: Composition::Cancelled, .. } => true,
            // A native text control says what became of its text by itself.
            Event::Composition { .. } | Event::TextInput { .. } => {
                editable() && !node.is_text_control()
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, CalendarDate,
        Component, ComponentTree, Composition, Event, ItemExtent, LayoutStyle, Node, NodeId, Rect,
        VirtualElement, VirtualListStyle, VirtualRange,
    };

    /// One node, and what it hears.
    struct One(Node);

    impl Component for One {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            unreachable!("only ever a root")
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::column("all", [self.0.clone()])
        }
        fn update(&mut self, _: Event) {}
    }

    fn at() -> NodeId {
        NodeId::from_key("it")
    }

    fn shows(node: &Node) -> ComponentTree {
        ComponentTree::new(One(node.clone()))
    }

    fn could(node: &Node, event: &Event) -> bool {
        shows(node).could_send(event)
    }

    fn day() -> CalendarDate {
        CalendarDate::new(2026, 12, 24).unwrap()
    }

    fn text() -> Event {
        Event::TextChanged { target: at(), value: "typed".to_owned() }
    }
    fn tick() -> Event {
        Event::Toggled { target: at(), on: true }
    }
    fn value(value: i64) -> Event {
        Event::ValueChanged { target: at(), value }
    }
    fn choice(index: impl Into<Option<usize>>) -> Event {
        Event::SelectionChanged { target: at(), index: index.into() }
    }
    fn tab(index: usize) -> Event {
        Event::TabSelected { target: at(), index }
    }
    fn date() -> Event {
        Event::DateChanged { target: at(), date: day() }
    }
    fn range(first: usize, last_exclusive: usize) -> Event {
        Event::VisibleRangeChanged { target: at(), range: VirtualRange { first, last_exclusive } }
    }
    fn composed() -> Event {
        let composition = Composition::Updated { text: "k".to_owned(), cursor: 1 };
        Event::Composition { target: Some(at()), composition }
    }
    fn act(element: Option<&str>, action: AccessibleAction) -> Event {
        let element = element.map(NodeId::from_key);
        Event::AccessibilityAction { target: at(), element, action }
    }

    fn list(items: usize, overscan: usize) -> Node {
        Node::virtual_list(
            "it",
            VirtualListStyle::new(items, ItemExtent::Fixed(1)).overscan(overscan),
            [],
        )
    }

    /// Each kind of node with what it sends, at the ends of what it has.
    fn kinds() -> Vec<(Node, Vec<Event>)> {
        let field = AccessibilityInfo::new(AccessibilityRole::TextInput).name("Notes");
        vec![
            (Node::text_input("it", ""), vec![text()]),
            (Node::multiline_text("it", ""), vec![text()]),
            (Node::checkbox("it", "On", false), vec![tick()]),
            (Node::radio("it", "On", false), vec![tick()]),
            (Node::toggle("it", "On", false), vec![tick()]),
            (Node::slider("it", 5, -10, 10), vec![value(-10), value(10)]),
            (Node::spinner("it", 5, -10, 10), vec![value(-10), value(10)]),
            (Node::select("it", ["a", "b"], None), vec![choice(None), choice(0), choice(1)]),
            (Node::list_box("it", ["a", "b"], None), vec![choice(None), choice(0), choice(1)]),
            (Node::tab_bar("it", ["a", "b"], 0, LayoutStyle::default()), vec![tab(0), tab(1)]),
            (Node::date_picker("it", day()), vec![date()]),
            (list(100, 0), vec![range(0, 0), range(0, 100), range(99, 100)]),
            (Node::label("it", "").with_accessibility(field), vec![composed()]),
        ]
    }

    #[test]
    fn a_node_sends_what_is_of_its_kind_and_nothing_else() {
        for (node, own) in kinds() {
            let tree = shows(&node);
            for event in &own {
                assert!(tree.could_send(event), "{event:?} of {node:?}");
            }
            for (_, others) in kinds() {
                for event in others.iter().filter(|event| {
                    !own.iter()
                        .any(|own| std::mem::discriminant(own) == std::mem::discriminant(*event))
                }) {
                    // Any node may take raw text: a label, a canvas, a row.
                    let raw = matches!(event, Event::Composition { .. });
                    assert_eq!(
                        tree.could_send(event),
                        raw && !node.is_text_control(),
                        "{event:?} of {node:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_value_is_one_the_node_has() {
        let refused: [(Node, &[Event]); 5] = [
            (Node::slider("it", 5, -10, 10), &[value(-11), value(11), value(i64::MAX)]),
            (Node::spinner("it", 5, -10, 10), &[value(-11), value(11), value(i64::MIN)]),
            (Node::select("it", ["a", "b"], None), &[choice(2), choice(usize::MAX)]),
            (Node::list_box("it", Vec::<String>::new(), None), &[choice(0)]),
            (
                Node::tab_bar("it", ["a", "b"], 0, LayoutStyle::default()),
                &[tab(2), tab(usize::MAX)],
            ),
        ];
        for (node, events) in &refused {
            for event in *events {
                assert!(!could(node, event), "{event:?} of {node:?}");
            }
        }
    }

    #[test]
    fn a_range_is_of_the_lists_items_and_no_more_than_a_screen_shows() {
        for event in [range(0, 101), range(100, 101), range(5, 4), range(usize::MAX, 0)] {
            assert!(!could(&list(100, 0), &event), "{event:?}");
        }
        let long = list(1_000_000_000, 2);
        assert!(could(&long, &range(500, 4600)));
        assert!(!could(&long, &range(500, 4601)));
        assert!(!could(&long, &range(0, 1_000_000_000)));
        assert!(could(&list(usize::MAX, usize::MAX), &range(0, usize::MAX)), "nothing overflows");
    }

    #[test]
    fn a_disabled_hidden_or_absent_node_sends_nothing_a_person_does() {
        let other = shows(&Node::label("other", ""));
        for (node, own) in kinds() {
            let dead = [node.clone().disabled(true), node.hidden(true)];
            let dead = dead.map(|node| (shows(&node), node));
            for event in &own {
                // Where a list was scrolled to is news, and it still has items.
                let news = matches!(event, Event::VisibleRangeChanged { .. });
                for (tree, node) in &dead {
                    assert_eq!(tree.could_send(event), news, "{event:?} of {node:?}");
                }
                assert!(!other.could_send(event), "{event:?} of a node that is not there");
            }
        }
    }

    #[test]
    fn a_read_only_node_sends_no_new_value() {
        for (node, own) in kinds() {
            let info = node.accessibility().clone().read_only(true);
            let node = node.with_accessibility(info);
            for event in &own {
                // One reads on: another tab, further down a list.
                let reads =
                    matches!(event, Event::TabSelected { .. } | Event::VisibleRangeChanged { .. });
                assert_eq!(could(&node, event), reads, "{event:?} of {node:?}");
            }
        }
    }

    #[test]
    fn an_action_is_one_the_element_declares() {
        let bar = AccessibilityInfo::new(AccessibilityRole::Button)
            .name("Q1")
            .action(AccessibleActionKind::Invoke);
        let bar = VirtualElement::new("q1", bar, Rect { x: 0, y: 0, width: 1, height: 1 });
        let chart = AccessibilityInfo::new(AccessibilityRole::Group)
            .action(AccessibleActionKind::Expand)
            .element(bar);
        let node = Node::label("it", "").with_accessibility(chart);
        for (event, sends) in [
            (act(Some("q1"), AccessibleAction::Invoke), true),
            (act(Some("q1"), AccessibleAction::Toggle), false),
            (act(Some("q1"), AccessibleAction::Expand), false),
            (act(Some("q2"), AccessibleAction::Invoke), false),
            (act(None, AccessibleAction::Expand), true),
            (act(None, AccessibleAction::Invoke), false),
        ] {
            assert_eq!(could(&node, &event), sends, "{event:?}");
        }
    }

    /// Asks for a window and an animation with each click.
    #[derive(Default)]
    struct Asks(Option<(crate::WindowRequests, crate::AnimationRequests)>);

    impl Component for Asks {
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
            Node::button("it", "Ask")
        }
        fn render(&mut self, context: &mut crate::ComponentContext<'_, ()>) -> Node {
            self.0 = Some((context.windows(), context.animations()));
            self.view()
        }
        fn update(&mut self, _: Event) {
            let (windows, animations) = self.0.as_ref().unwrap();
            windows.quit();
            animations.cancel("it", crate::AnimatedProperty::Opacity);
        }
    }

    #[test]
    fn a_tree_forgets_what_no_host_will_do() {
        let mut tree = ComponentTree::new(Asks::default());
        tree.dispatch(Event::Click { target: at() });
        tree.forget_host_requests();
        assert_eq!(tree.take_window_commands().len(), 0);
        assert_eq!(tree.take_animation_requests().len(), 0);
        tree.dispatch(Event::Click { target: at() });
        assert_eq!(tree.take_window_commands().len(), 1);
        assert_eq!(tree.take_animation_requests().len(), 1, "a host that has them gets them");
    }

    /// A field that a click takes away, or only disables, and the focus it
    /// heard of.
    struct Field {
        disables: bool,
        clicked: bool,
        focus: std::rc::Rc<std::cell::RefCell<Vec<Event>>>,
    }

    impl Component for Field {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            unreachable!("only ever a root")
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            let field = Node::text_input("it", "").disabled(self.disables && self.clicked);
            let field = (self.disables || !self.clicked).then_some(field);
            Node::column("all", field.into_iter().chain([Node::button("other", "Other")]))
        }
        fn update(&mut self, event: Event) {
            match event {
                Event::Click { .. } => self.clicked = true,
                event => self.focus.borrow_mut().push(event),
            }
        }
    }

    #[test]
    fn the_focus_stays_in_a_field_that_was_disabled_and_not_in_one_that_is_gone() {
        for disables in [true, false] {
            let focus = std::rc::Rc::<std::cell::RefCell<Vec<Event>>>::default();
            let field = Field { disables, clicked: false, focus: std::rc::Rc::clone(&focus) };
            let mut tree = ComponentTree::new(field);
            tree.adopt_focus(Some(at()));
            assert_eq!(focus.take(), [Event::FocusGained { target: at() }]);
            tree.dispatch(Event::Click { target: NodeId::from_key("other") });
            // The component hears that the focus went with its field.
            let lost = (!disables).then_some(Event::FocusLost { target: at() });
            assert_eq!(focus.take(), Vec::from_iter(lost));
            // The host says again where it is: nothing more is heard of a node
            // that is gone, and the tree does not have the focus there.
            tree.adopt_focus(Some(at()));
            assert_eq!(focus.take(), []);
            assert_eq!(tree.focused(), disables.then_some(at()));
        }
    }
}

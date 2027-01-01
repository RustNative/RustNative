//! Shapes the core commits to (plan Task 3.1 step 5, E9): the key interner
//! stops growing once a page's keys are known, and the two types every
//! render and every input move are the size they are on purpose.

#![allow(clippy::expect_used, reason = "a failed expectation is the test failing")]

use rustnative_core::{
    Component, ComponentContext, ComponentTree, Event, Node, NodeId, TreeSnapshot,
};

/// A row component, so the page's ids are component-scoped as a real
/// page's are.
#[derive(Default)]
struct Row {
    name: String,
}

impl Component for Row {
    type Props = String;
    type Message = ();
    fn new(name: String) -> Self {
        Self { name }
    }
    fn props(&self) -> &String {
        &self.name
    }
    fn set_props(&mut self, name: String) {
        self.name = name;
    }
    fn view(&self) -> Node {
        Node::row("row", [Node::label("name", self.name.clone()), Node::button("open", "Open")])
    }
    fn update(&mut self, _: Event) {}
}

/// A page of rows keyed by their data, the shape a server renders.
struct Page;

impl Component for Page {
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
        Node::label("unused", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let rows: Vec<Node> = (0..4)
            .map(|id| {
                let name = format!("customer {id}");
                context.child_with_props(format!("row-{id}"), name, Row::new)
            })
            .collect();
        Node::column("page", [Node::label("title", "Customers"), Node::column("rows", rows)])
    }
}

fn serve() {
    let tree = ComponentTree::new(Page::new(()));
    TreeSnapshot::from_node(&tree.view()).expect("unique keys");
}

/// Plan Task 3.1 step 5: 10 000 identical renders, each a fresh tree as a
/// server makes per request, intern nothing after the first.
#[test]
fn rendering_the_same_page_again_interns_no_new_keys() {
    serve();
    let after_first = NodeId::interned_keys();
    for _ in 0..if cfg!(miri) { 10 } else { 10_000 } {
        serve();
    }
    assert_eq!(NodeId::interned_keys(), after_first);
}

/// E9: a change to either size is a decision, made here, not a side
/// effect of adding a field.
#[test]
#[cfg(target_pointer_width = "64")]
fn the_node_and_event_types_are_the_size_they_were_chosen_to_be() {
    assert_eq!(std::mem::size_of::<Node>(), NODE_SIZE, "Node");
    assert_eq!(std::mem::size_of::<Event>(), EVENT_SIZE, "Event");
}

/// Every variant is held inline, the largest setting the size; boxing the
/// big ones is the lever if the copies show up in a profile. A container
/// holds its children behind one shared pointer (L3-F30), not a `Vec`: a
/// tree of chunks, so changing a child copies a path, not the list.
const NODE_SIZE: usize = 1136;
const EVENT_SIZE: usize = 160;

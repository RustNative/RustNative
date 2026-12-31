//! The deepest tree that is allowed is drawn with room to spare where a server
//! draws its pages: on a thread with 2 MiB of stack, in a build that is not
//! optimized. A stack that runs out ends the process.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use rustnative_core::{
    Component, ComponentContext, Event, GridStyle, ItemExtent, LayoutStyle, Node, Track,
    VirtualListStyle,
};
use rustnative_web::head::Head;
use rustnative_web::page::{Page, PageContext, render};

/// The ways a tree goes one level down.
const WAYS: [fn(String, Node) -> Node; 4] = [
    |key, node| Node::column(key, [node]),
    |key, node| Node::row(key, [node]),
    |key, node| Node::grid(key, GridStyle::new([Track::Auto]), LayoutStyle::new(), [node]),
    |key, node| {
        let style = VirtualListStyle::new(1, ItemExtent::Fixed(20));
        Node::virtual_list(key, style, [node.with_item_index(0)])
    },
];

/// `Node::MAX_DEPTH` levels, each in the next by the same of [`WAYS`].
#[derive(Clone, PartialEq, Eq)]
struct Deepest(usize);

impl Component for Deepest {
    type Props = Self;
    type Message = ();
    fn new(props: Self) -> Self {
        props
    }
    fn props(&self) -> &Self {
        self
    }
    fn set_props(&mut self, props: Self) {
        *self = props;
    }
    fn view(&self) -> Node {
        let mut node = Node::label("leaf", "the deepest");
        for level in 1..Node::MAX_DEPTH {
            node = WAYS[self.0](format!("level-{level}"), node);
        }
        node
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.view()
    }
}

// Found with A53's measurements: it took 1.9 of the 2 MiB.
#[test]
fn a_page_as_deep_as_is_allowed_takes_less_than_half_of_a_servers_stack() {
    for way in 0..WAYS.len() {
        let draw = move || {
            let page = Page::new::<Deepest>(Head::new("Deep", "A deep page"), Deepest(way));
            render(page, &PageContext::new(None)).html
        };
        let html =
            std::thread::Builder::new().stack_size(1 << 20).spawn(draw).unwrap().join().unwrap();
        assert!(html.contains(">the deepest<"), "{html}");
    }
}

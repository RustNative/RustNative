//! The deepest tree that is allowed is drawn with room to spare where a server
//! draws its pages: on a thread with 2 MiB of stack, in a build that is not
//! optimized. A stack that runs out ends the process.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use rustnative_core::{
    Component, ComponentContext, Event, GridStyle, ItemExtent, LayoutStyle, Node, Track,
    VirtualListStyle,
};
use rustnative_web::form::form;
use rustnative_web::head::Head;
use rustnative_web::page::{Page, PageContext, render};

/// How a tree goes one level down.
type Way = fn(&ComponentContext<'_, ()>, String, Node) -> Node;

/// The ways it does, each with the tag of the element it makes.
const WAYS: [(&str, Way); 5] = [
    ("<div", |_, key, node| Node::column(key, [node])),
    ("<div", |_, key, node| Node::row(key, [node])),
    ("<div", |_, key, node| {
        Node::grid(key, GridStyle::new([Track::Auto]), LayoutStyle::new(), [node])
    }),
    ("<div", |_, key, node| {
        let style = VirtualListStyle::new(1, ItemExtent::Fixed(20));
        Node::virtual_list(key, style, [node.with_item_index(0)])
    }),
    ("<form", |context, key, node| form(context, &key, "/post", [node])),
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
        Node::label("leaf", "the deepest")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        (1..Node::MAX_DEPTH).fold(self.view(), |node, level| {
            WAYS[self.0].1(context, format!("level-{level}"), node)
        })
    }
}

/// Which of [`WAYS`] the child of the test draws.
const WAY: &str = "RUSTNATIVE_DEPTH_WAY";

// Found with A53's measurements: it took 1.9 of the 2 MiB. Each way is drawn
// by a process of its own: one that overflows ends alone, and what is said of
// so many forms in each other (8,000 lines) is read here and not printed.
#[test]
fn a_page_as_deep_as_is_allowed_takes_less_than_half_of_a_servers_stack() {
    if let Ok(way) = std::env::var(WAY) {
        let way = way.parse().unwrap();
        let draw = move || {
            let page = Page::new::<Deepest>(Head::new("Deep", "A deep page"), Deepest(way));
            render(page, &PageContext::new(None)).html
        };
        let html =
            std::thread::Builder::new().stack_size(1 << 20).spawn(draw).unwrap().join().unwrap();
        assert!(html.contains(">the deepest<"), "{html}");
        assert!(html.matches(WAYS[way].0).count() >= Node::MAX_DEPTH - 1, "{html}");
        return;
    }
    for way in 0..WAYS.len() {
        let test = "a_page_as_deep_as_is_allowed_takes_less_than_half_of_a_servers_stack";
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(WAY, way.to_string())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stderr);
        let last: Vec<_> = said.lines().rev().take(3).collect();
        assert!(child.status.success(), "way {way}, {}: {last:?}", child.status);
        let ran = String::from_utf8_lossy(&child.stdout);
        assert!(ran.contains("1 passed"), "way {way} drew nothing: {ran}");
    }
}

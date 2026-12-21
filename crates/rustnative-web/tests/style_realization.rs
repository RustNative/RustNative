//! Style equivalence across realizations (`L4-F10`, indicator L4.6): a
//! node's utility classes, realized through the Web backend's CSS in a
//! browser, compute to what the native resolver gives the same node — its
//! colours, corner radius, type, opacity, and size — including the
//! boundary values of each (fully transparent, zero, the thinnest weight).
//!
//! `rustnative-conformance`'s style equivalence compares the spellings
//! inside core only; `tests/precedence.rs` compares which declaration wins.
//! This compares what the winning declaration *means* on each side.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::LazyLock;

use rustnative_core::{
    Color, Component, ComponentTree, DeclarationSet, Event, Node, SizeMode, Theme,
};
use rustnative_style::Vocabulary;
use rustnative_web_testing::{Response, StaticServer, browser_or_skip};

static VOCABULARY: LazyLock<Vocabulary> = LazyLock::new(Vocabulary::defaults);

fn set(classes: &str) -> DeclarationSet {
    let declarations = VOCABULARY.resolve_classes(classes).unwrap();
    DeclarationSet::from_static(Box::leak(declarations.into_boxed_slice()))
}

struct Show(Node);

impl Component for Show {
    type Props = Node;
    type Message = ();
    fn new(node: Node) -> Self {
        Self(node)
    }
    fn props(&self) -> &Node {
        &self.0
    }
    fn set_props(&mut self, node: Node) {
        self.0 = node;
    }
    fn view(&self) -> Node {
        self.0.clone()
    }
    fn update(&mut self, _: Event) {}
}

/// The classes of each case: typical values and the edges of each range.
const CASES: &[&str] = &[
    "text-red-500",
    "text-[#000]",
    "bg-[#1e90ff]",
    "bg-white/0",
    "border-black/50",
    "rounded-lg",
    "rounded-none",
    "rounded-[999px]",
    "text-sm",
    "text-[0px]",
    "font-bold",
    "font-thin",
    "font-black",
    "opacity-50",
    "opacity-0",
    "opacity-100",
    "w-24",
    "w-0",
];

/// One computed property: its `getComputedStyle` name and the native
/// value, when the native resolver sets one.
type Probe = (&'static str, Option<Value>);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Value {
    Color(Color),
    Px(f64),
    Number(f64),
}

fn native(classes: &str) -> Vec<Probe> {
    let view = ComponentTree::new(Show(Node::label("probe", "x").with_class(set(classes)))).view();
    let typography = view.visual_style().typography_override();
    vec![
        ("color", view.visual_style().foreground_override().map(Value::Color)),
        ("backgroundColor", view.visual_style().background_override().map(Value::Color)),
        ("borderTopColor", view.visual_style().border_override().map(Value::Color)),
        (
            "borderTopLeftRadius",
            view.visual_style().border_radius_override().map(|radius| Value::Px(f64::from(radius))),
        ),
        ("fontSize", typography.map(|typography| Value::Px(f64::from(typography.size)))),
        ("fontWeight", typography.map(|typography| Value::Number(f64::from(typography.weight)))),
        (
            "opacity",
            (classes.starts_with("opacity")).then(|| Value::Number(f64::from(view.opacity()))),
        ),
        (
            "width",
            match view.layout().width {
                SizeMode::Fixed(width) => Some(Value::Px(f64::from(width))),
                _ => None,
            },
        ),
    ]
}

/// The numbers in a computed value: `rgb(1, 2, 3)`, `rgba(0, 0, 0, 0.5)`,
/// `8px`, `700`.
fn numbers(text: &str) -> Vec<f64> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse().ok())
        .collect()
}

fn agrees(native: Value, web: &str) -> bool {
    let found = numbers(web);
    match native {
        // Fully transparent is the same colour whatever its channels, and a
        // browser may write it in another space (`oklab(0 0 0 / 0)`).
        Value::Color(color) if color.alpha == 0 => found.last() == Some(&0.0),
        Value::Color(color) => {
            let alpha = found.get(3).copied().unwrap_or(1.0) * 255.0;
            found.len() >= 3
                && (found[0] - f64::from(color.red)).abs() < 0.5
                && (found[1] - f64::from(color.green)).abs() < 0.5
                && (found[2] - f64::from(color.blue)).abs() < 0.5
                && (alpha - f64::from(color.alpha)).abs() <= 1.5
        }
        Value::Px(px) => {
            web.ends_with("px") && found.first().is_some_and(|n| (n - px).abs() < 0.01)
        }
        Value::Number(number) => found.first().is_some_and(|n| (n - number).abs() < 0.01),
    }
}

#[test]
fn every_case_sets_something_natively() {
    for classes in CASES {
        assert!(
            native(classes).iter().any(|(_, value)| value.is_some()),
            "`{classes}` resolves to nothing the comparison reads"
        );
    }
}

#[test]
fn the_browser_computes_what_the_native_resolver_gives() {
    let Some(browser) = browser_or_skip("the_browser_computes_what_the_native_resolver_gives")
    else {
        return;
    };
    let view = Node::column(
        "root",
        CASES
            .iter()
            .enumerate()
            .map(|(index, classes)| Node::label(format!("c{index}"), "x").with_class(set(classes))),
    );
    let theme = Theme::default();
    let rendered = rustnative_web::render(&view, &theme);
    let page_text = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>t</title>\
         <style>{}</style></head><body>{}</body></html>",
        rendered.css(&theme),
        rendered.html
    );
    let server = StaticServer::start().unwrap();
    server.set("/", Response::ok("text/html; charset=utf-8", page_text));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();

    let mut disagreements = Vec::new();
    let mut compared = 0;
    for (index, classes) in CASES.iter().enumerate() {
        for (property, value) in native(classes) {
            let Some(value) = value else { continue };
            let web = page
                .eval(&format!("getComputedStyle(document.getElementById('c{index}')).{property}"))
                .unwrap();
            let web = web.as_str().unwrap_or_default().to_owned();
            compared += 1;
            if !agrees(value, &web) {
                disagreements.push(format!("`{classes}` {property}: native {value:?}, web {web}"));
            }
        }
    }
    assert!(compared >= CASES.len(), "compared {compared} values");
    assert!(disagreements.is_empty(), "web and native disagree:\n  {}", disagreements.join("\n  "));
}

//! One reading of a font-family list on every backend (U31 fix round 4,
//! re-review 3 findings 2 and 3): for quoted, comma-holding, escaped and
//! generic families, the native resolver's typography, the stylesheet the
//! Web backend writes, the browser runtime's copy of a typography, and —
//! where one is installed — the browser's own computed style all name the
//! same families.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_core::{Component, ComponentTree, DeclarationSet, Event, Node, Theme};
use rustnative_style::Vocabulary;
use rustnative_style::family::{FontFamily, first_family, parse_families};
use rustnative_style::web::font_families;
use rustnative_web_testing::{StaticServer, browser_or_skip};

fn named(name: &str) -> FontFamily {
    FontFamily::Named(name.to_owned())
}

/// Each family list as written, the families it names, and the family a
/// native backend looks up (generic families named as the backends do).
fn cases() -> Vec<(&'static str, Vec<FontFamily>, FontFamily)> {
    vec![
        (r#""Inter", serif"#, vec![named("Inter"), FontFamily::Generic("serif")], named("Inter")),
        (
            r#""A, B", sans-serif"#,
            vec![named("A, B"), FontFamily::Generic("sans-serif")],
            named("A, B"),
        ),
        (
            r#""It\'s", monospace"#,
            vec![named("It's"), FontFamily::Generic("monospace")],
            named("It's"),
        ),
        (r#""a\"b""#, vec![named("a\"b")], named("a\"b")),
        (
            r"It\'s Font, serif",
            vec![named("It's Font"), FontFamily::Generic("serif")],
            named("It's Font"),
        ),
        (r"Foo\ Bar", vec![named("Foo Bar")], named("Foo Bar")),
        (r"\46 oo, \2c x", vec![named("Foo"), named(",x")], named("Foo")),
        (
            "Segoe UI, sans-serif",
            vec![named("Segoe UI"), FontFamily::Generic("sans-serif")],
            named("Segoe UI"),
        ),
        (r#""serif", serif"#, vec![named("serif"), FontFamily::Generic("serif")], named("serif")),
        (
            "ui-monospace, Consolas",
            vec![FontFamily::Generic("ui-monospace"), named("Consolas")],
            FontFamily::Generic("monospace"),
        ),
        ("serif", vec![FontFamily::Generic("serif")], FontFamily::Generic("serif")),
    ]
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

fn declared(id: &str, family: &str) -> Node {
    let declarations =
        Vocabulary::defaults().resolve_declarations(&format!("font-family: {family}")).unwrap();
    Node::label(id, "x")
        .with_declarations(DeclarationSet::from_static(Box::leak(declarations.into_boxed_slice())))
}

/// The family list on a resolved typography.
fn native(family: &str) -> String {
    let view = ComponentTree::new(Show(declared("n", family))).view();
    view.visual_style().typography_override().expect("a family was declared").family.clone()
}

#[test]
fn every_backend_reads_a_family_list_alike() {
    for (text, families, looked_up) in cases() {
        assert_eq!(parse_families(text).as_ref(), Ok(&families), "{text}");
        // Native: the typography's first family is the one looked up.
        let typography = native(text);
        assert_eq!(
            first_family(&typography),
            Some(looked_up.clone()),
            "native: {text} → {typography}"
        );
        // Web stylesheet: the written list reads back as the same list.
        let web = font_families(text);
        assert_eq!(parse_families(&web).as_ref(), Ok(&families), "web: {text} → {web}");
        // Web runtime: a typography's family is written so the browser's
        // first family is the native one.
        let runtime = font_families(&typography);
        assert_eq!(first_family(&runtime), Some(looked_up), "runtime: {text} → {runtime}");
    }

    let Some(browser) = browser_or_skip("every_backend_reads_a_family_list_alike") else {
        return;
    };
    let cases = cases();
    let view = Node::column(
        "root",
        cases.iter().enumerate().map(|(index, (text, _, _))| declared(&format!("f{index}"), text)),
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
    server.set("/", rustnative_web_testing::Response::ok("text/html; charset=utf-8", page_text));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    for (index, (text, families, _)) in cases.iter().enumerate() {
        let computed = page
            .eval(&format!("getComputedStyle(document.getElementById('f{index}')).fontFamily"))
            .unwrap();
        let computed = computed.as_str().unwrap();
        assert_eq!(parse_families(computed).as_ref(), Ok(families), "browser: {text} → {computed}");
    }
}

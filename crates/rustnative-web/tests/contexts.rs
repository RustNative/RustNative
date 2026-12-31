//! Output contexts (`U26`): every place application text reaches a page
//! other than as text — a link's or a form's address, an attribute's name,
//! a font family in the stylesheet — goes through one validator for that
//! context, on the server and in the browser runtime alike.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::match_same_arms,
    clippy::must_use_candidate,
    clippy::string_slice,
    missing_docs,
    reason = "tests; the oracle slices at indices `find` returned"
)]

use std::process::Command;

use rustnative_core::{
    Component, ComponentContext, Event, Node, StyleValue, Theme, Typography, VisualStyle,
};
use rustnative_web::css::StyleSheet;
use rustnative_web::dom::{Element, Realizer};
use rustnative_web::form::{form, link};
use rustnative_web::page::{Page, PageContext, render};
use rustnative_web::{Head, RequestInfo};

mod hostile;

/// Addresses that run script, or that a browser would read as one after
/// stripping what it strips (leading controls and spaces, tabs and line
/// breaks anywhere).
const HOSTILE: [&str; 9] = [
    "javascript:alert(1)",
    "JaVaScRiPt:alert(1)",
    " javascript:alert(1)",
    "\u{1}javascript:alert(1)",
    "java\tscript:alert(1)",
    "java\nscript:alert(1)",
    "vbscript:msgbox(1)",
    "data:text/html,<script>alert(1)</script>",
    "\u{0}javascript:alert(1)",
];

/// Addresses that stay as they are.
const SAFE: [&str; 12] = [
    // Entity forms are relative paths: the value is escaped at the sink,
    // so the browser sees `&amp;#58;`, never a colon (review M5).
    "javascript&#58;alert(1)",
    "&#x6A;avascript:alert(1)",
    "javascript&colon;alert(1)",
    "https://example.com/a?b=1&c=2#top",
    "http://example.com",
    "/notes/7",
    "notes/7",
    "?q=1",
    "#top",
    "//cdn.example.com/x.css",
    "mailto:someone@example.com",
    "tel:+1-555-0100",
];

/// A page with one form posting to `.0` holding one link to `.1`.
struct Addresses((String, String));
impl Component for Addresses {
    type Props = (String, String);
    type Message = ();
    fn new(props: (String, String)) -> Self {
        Self(props)
    }
    fn props(&self) -> &(String, String) {
        &self.0
    }
    fn set_props(&mut self, props: (String, String)) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (action, href) = self.0.clone();
        form(context, "f", &action, [link(context, "l", "Go", &href)])
    }
}

fn page(action: &str, href: &str) -> String {
    let mut request = RequestInfo::get("/");
    request.nonce = "n0nce".into();
    request.csrf = "t0ken".into();
    let head = Head::new("Contexts", "A page for the output-context tests.");
    render(
        Page::new::<Addresses>(head, (action.to_owned(), href.to_owned())),
        &PageContext::new(Some(request)),
    )
    .html
}

/// The `href` and `action` values in `html`.
fn addresses(html: &str) -> Vec<String> {
    ["href=\"", "action=\""]
        .iter()
        .flat_map(|attribute| html.split(attribute).skip(1))
        .filter_map(|rest| rest.split('"').next())
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_javascript_address_never_becomes_a_link() {
    // L7-F1
    for hostile in HOSTILE {
        let html = page("/notes", hostile);
        let lowered = html.to_lowercase();
        assert!(
            !lowered.contains("script:") && !lowered.contains("data:text"),
            "{hostile:?}: {html}"
        );
        assert!(html.contains("<a href=\"#\" id=\"l\""), "{hostile:?}: {html}");
    }
}

#[test]
fn a_javascript_action_never_becomes_a_form_target() {
    // L7-F1
    for hostile in HOSTILE {
        let html = page(hostile, "/x");
        let lowered = html.to_lowercase();
        assert!(
            !lowered.contains("script:") && !lowered.contains("data:text"),
            "{hostile:?}: {html}"
        );
    }
}

/// The page above, at addresses that a message has changed since the first
/// pass of its render.
struct Changed {
    addresses: (String, String),
    passes: u32,
}
impl Component for Changed {
    type Props = (String, String);
    type Message = ();
    fn new(addresses: (String, String)) -> Self {
        Self { addresses, passes: 0 }
    }
    fn props(&self) -> &(String, String) {
        &self.addresses
    }
    fn set_props(&mut self, addresses: (String, String)) {
        self.addresses = addresses;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.passes += 1;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.passes == 0 {
            context.callback().send(());
            return form(context, "f", "/first", [link(context, "l", "Go", "/first")]);
        }
        let (action, href) = &self.addresses;
        form(context, "f", action, [link(context, "l", "Again", href)])
    }
}

// L7-F1: the address of an earlier pass stayed where the last one's is
// refused, so the page led where the application no longer says.
#[test]
fn a_refused_address_leaves_none_of_an_earlier_pass() {
    let changed = |address: &str| {
        let mut request = RequestInfo::get("/");
        request.nonce = "n0nce".into();
        request.csrf = "t0ken".into();
        let head = Head::new("Contexts", "A page for the output-context tests.");
        let page = Page::new::<Changed>(head, (address.to_owned(), address.to_owned()));
        let html = render(page, &PageContext::new(Some(request))).html;
        assert!(html.contains("Again"), "the second pass is shown: {html}");
        html
    };
    let html = changed("/second");
    assert!(html.contains("href=\"/second\"") && html.contains("action=\"/second\""), "{html}");
    for hostile in HOSTILE {
        let html = changed(hostile);
        assert!(!html.contains("/first"), "{hostile:?}: {html}");
        assert!(html.contains("<a href=\"#\" id=\"l\""), "{hostile:?}: {html}");
        assert!(!html.contains("<form"), "{hostile:?}: {html}");
    }
}

/// A child with a link of its own.
struct Beside;
impl Component for Beside {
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
        Node::column("beside", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        link(context, "kept", "Kept", "/kept")
    }
}

/// A form and a link, which are a plain column and link once a message has
/// come: the keys are the same.
struct Plain {
    plain: bool,
}
impl Component for Plain {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { plain: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.plain = true;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let beside = context.child::<Beside>("beside");
        let shown = if self.plain {
            Node::column("f", [Node::link("l", "Again")])
        } else {
            context.callback().send(());
            form(context, "f", "/first", [link(context, "l", "Go", "/first")])
        };
        Node::column("page", [shown, beside])
    }
}

// L7-F1: what an earlier pass said of a node stayed until something else was
// said of it, so a plain link led where the one before it did.
#[test]
fn a_node_keeps_nothing_that_an_earlier_pass_said_of_its_key() {
    let head = Head::new("Contexts", "A page for the output-context tests.");
    let request = RequestInfo::get("/");
    let html = render(Page::new::<Plain>(head, ()), &PageContext::new(Some(request))).html;
    assert!(html.contains("Again"), "the second pass is shown: {html}");
    assert!(!html.contains("/first") && !html.contains("<form"), "{html}");
    // Of a component that did not render again it holds.
    assert!(html.contains("href=\"/kept\""), "{html}");
}

#[test]
fn ordinary_addresses_stay_as_given() {
    for safe in SAFE {
        let html = page(safe, safe);
        let escaped = rustnative_web::html::escape(safe);
        let found = addresses(&html);
        assert!(
            found.iter().filter(|value| **value == escaped).count() >= 2,
            "{safe:?}: {found:?}"
        );
    }
}

#[test]
fn an_element_built_by_hand_cannot_carry_a_script_address_or_handler() {
    // L7-F1, L7-F3: a mapper's element goes through the same sink.
    let element = Element::new("a")
        .attr("href", "javascript:alert(1)")
        .attr("x onmouseover", "alert(1)")
        .attr("onclick", "alert(1)")
        .attr("data-ok", "kept")
        .text("x");
    let html = rustnative_web::html::render(&element);
    assert_eq!(html, "<a href=\"#\" data-ok=\"kept\">x</a>");
    let mut image = Element::new("img src=x onerror=alert(1)");
    image.set("src", "javascript:alert(1)");
    let html = rustnative_web::html::render(&image);
    assert!(!html.contains("onerror") && !html.contains("javascript"), "{html}");
    // Review M1: a tag that runs, loads, or animates something by itself is
    // a `span`; SVG `set` could otherwise put `javascript:` into an `href`
    // without any address attribute.
    for tag in [
        "script",
        "SCRIPT",
        "svg:script",
        "x:set",
        "style",
        "base",
        "meta",
        "iframe",
        "object",
        "embed",
        "set",
        "animate",
    ] {
        let element = Element::new(tag)
            .attr("attributeName", "href")
            .attr("to", "javascript:alert(1)")
            .text("x");
        let html = rustnative_web::html::render(&element);
        assert!(html.starts_with("<span ") && html.ends_with("</span>"), "{tag}: {html}");
    }
}

// L7-F3: the check is written twice, for the server's markup and for the
// elements the browser runtime makes and patches.
#[test]
fn neither_writer_writes_a_handler_or_a_name_that_is_none() {
    use rustnative_web_testing::{Response, StaticServer, browser_or_skip};
    const REFUSED: [&str; 17] = [
        "onclick",
        "ONCLICK",
        "OnError",
        "on",
        "onanything",
        "srcdoc",
        "SrcDoc",
        "",
        " ",
        "1a",
        "x onload",
        "x\nonload",
        "x/onload",
        "x=\"\" onload",
        "x>y",
        "\"",
        "\u{e9}",
    ];
    let element = |name: &str| {
        Element::new("a")
            .attr(name, "alert(1)")
            .attr("data-ok", "kept")
            .attr("xml:lang", "en")
            .text("x")
    };
    for name in REFUSED {
        let html = rustnative_web::html::render(&element(name));
        assert_eq!(html, "<a data-ok=\"kept\" xml:lang=\"en\">x</a>", "{name:?}");
    }

    let Some(browser) = browser_or_skip("neither_writer_writes_a_handler_or_a_name_that_is_none")
    else {
        return;
    };
    let server = StaticServer::start().unwrap();
    server.set("/rn.js", Response::ok("text/javascript", rustnative_web::runtime::RUNTIME_JS));
    server.set("/", Response::ok("text/html; charset=utf-8", "<!doctype html><title>t</title>"));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    for name in REFUSED {
        let next = serde_json::to_value(element(name)).unwrap();
        let plain = serde_json::to_value(Element::new("a").text("x")).unwrap();
        let written = page
            .eval(&format!(
                "(async () => {{ const {{ create, patch }} = await import('/rn.js'); \
                 const names = (node) => node.getAttributeNames().join(' '); \
                 const [plain, next] = [{plain}, {next}]; \
                 return [names(create(next)), names(patch(create(plain), plain, next))]; }})()"
            ))
            .unwrap();
        assert_eq!(
            written,
            serde_json::json!(["data-ok xml:lang", "data-ok xml:lang"]),
            "{name:?}"
        );
    }
}

#[test]
fn the_page_shell_writes_only_safe_addresses() {
    // Review M2: the head's links go through the same check.
    let head = Head::new("T", "D")
        .canonical("javascript:alert(1)")
        .alternate("fr", "javascript:alert(2)")
        .image("javascript:alert(3)");
    let html = head.render("n");
    assert!(!html.contains("javascript"), "{html}");
}

#[test]
fn an_inline_image_keeps_its_data_address() {
    let element = Element::new("img").attr("src", "data:image/png;base64,iVBORw0KGgo=");
    assert_eq!(
        rustnative_web::html::render(&element),
        "<img src=\"data:image/png;base64,iVBORw0KGgo=\">"
    );
}

/// The number of rules (`{` outside strings and escapes) in `css`.
fn rule_count(css: &str) -> usize {
    let mut count = 0;
    let mut quote = None;
    let mut chars = css.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (_, '\\') => {
                chars.next();
            }
            (Some(open), c) if c == open => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '{') => count += 1,
            (None, _) => {}
        }
    }
    count
}

fn sheet_for(family: &str) -> String {
    let node =
        Node::label("styled", "Styled").with_style(VisualStyle::new().typography(Typography {
            family: family.into(),
            size: 14,
            weight: 400,
        }));
    let mut sheet = StyleSheet::new();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "only that this does not panic is under test, not what it returns"
    )]
    let _ = Realizer::new(&mut sheet, "", &node).root(&node);
    sheet.rules_css()
}

#[test]
fn a_font_family_cannot_add_rules_to_the_stylesheet() {
    // L7-F2
    let benign = rule_count(&sheet_for("Inter"));
    for hostile in [
        "a, b; } * { background: url(//evil/?leak) } x {",
        "Inter\"; } * { color: red } x { a:\"",
        "Inter\\\"; } body { x:",
        "a, b</style><script>",
        "x\n} * {",
    ] {
        let css = sheet_for(hostile);
        assert_eq!(rule_count(&css), benign, "{hostile:?}: {css}");
        assert!(!css.contains("</"), "{hostile:?}: {css}");
    }
    // A list of families stays a list, generic names unquoted.
    let css = sheet_for("Inter, Segoe UI, sans-serif");
    assert!(css.contains("font-family:\"Inter\",\"Segoe UI\",sans-serif;"), "{css}");
}

#[test]
fn a_themes_token_cannot_add_rules_to_the_page() {
    // L7-F2: a theme built from a customer's data. Its tokens are in the
    // `:root` rule of every page that uses them.
    let page = |name: &str, value: StyleValue| {
        let mut sheet = StyleSheet::new();
        sheet.note_token(name);
        sheet.token_css(&Theme::default().with_token(name.to_owned(), value))
    };
    for hostile in [
        "x;} * { background: url(//evil/?leak) } y {",
        "x);} * { color: red } y { z: var(--a",
        "Inter\"; } * { color: red } x { a:\"",
        "a</style><script>",
        "x\n} * {",
        "a /*",
    ] {
        let text = || std::borrow::Cow::from(hostile.to_owned());
        for css in [
            page("font-x", StyleValue::Family(text())),
            page("color-x", StyleValue::Token(text())),
            page("color-x", StyleValue::Faded(text(), 50)),
            page(hostile, StyleValue::Family("Inter".into())),
        ] {
            assert_eq!(rule_count(&css), 1, "{hostile:?}: {css}");
            assert!(css.starts_with(":root{--") && css.ends_with(";}"), "{hostile:?}: {css}");
            assert!(!css.contains("</"), "{hostile:?}: {css}");
        }
    }
    let css = page("font-x", StyleValue::Family("Inter, sans-serif".into()));
    assert_eq!(css, ":root{--font-x:\"Inter\",sans-serif;}");
}

fn node() -> Option<std::path::PathBuf> {
    rustnative_web_testing::find_node()
}

fn run_node(script: &str, input: &serde_json::Value) -> serde_json::Value {
    let directory = std::env::temp_dir().join(format!("rn-contexts-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("rn.mjs"), rustnative_web::runtime::RUNTIME_JS).unwrap();
    std::fs::write(directory.join("rn-wasm.mjs"), rustnative_web::runtime::RUNTIME_WASM_JS)
        .unwrap();
    let name = rustnative_web::hash::cyrb53(&format!("{script}{input}"));
    let script_path = directory.join(format!("script-{name}.mjs"));
    std::fs::write(&script_path, script).unwrap();
    let input_path = directory.join(format!("input-{name}.json"));
    std::fs::write(&input_path, input.to_string()).unwrap();
    let output = Command::new(node().unwrap()).arg(&script_path).arg(&input_path).output().unwrap();
    assert!(output.status.success(), "node failed:\n{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn the_runtime_judges_addresses_as_the_server_does() {
    // L7-F1: `rn.js` realizes a link, and navigates, through the same
    // allow-list as `SafeUrl`.
    if node().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let cases: Vec<&str> = HOSTILE.iter().chain(SAFE.iter()).copied().collect();
    let link = rustnative_web::jsnode::from_node(&Node::link("l", "Go"));
    let script = r#"
import * as rn from "./rn.mjs";
import { readFileSync } from "node:fs";
const { cases, link } = JSON.parse(readFileSync(process.argv[2], "utf8"));
const out = cases.map((text) => {
  const node = structuredClone(link);
  node.control.Link.href = text;
  const { element } = rn.realize(node, "");
  return { safe: rn.safeUrl(text), href: element.a.find(([name]) => name === "href")[1] };
});
process.stdout.write(JSON.stringify(out));
"#;
    let results = run_node(script, &serde_json::json!({ "cases": cases, "link": link }));
    for (text, result) in cases.iter().zip(results.as_array().unwrap()) {
        let rust = rustnative_web::SafeUrl::parse(text).map(|url| url.as_str().to_owned());
        assert_eq!(result["safe"].as_str().map(str::to_owned), rust, "{text:?}");
        assert_eq!(result["href"].as_str(), Some(rust.as_deref().unwrap_or("#")), "{text:?}");
    }
}

#[rustnative_web::client]
pub mod counter {
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Counter {
        pub count: i32,
    }

    impl Counter {
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            if let Event::Click { target } = event
                && target == NodeId::from_key("add")
            {
                self.count += 1;
                fx.navigate("/counted");
            }
        }

        pub fn view(&self) -> Node {
            Node::row(
                "counter",
                [Node::label("count", format!("{}", self.count)), Node::button("add", "Add")],
            )
        }
    }
}

#[test]
fn no_script_is_evaluated_from_text() {
    // Task 5.1: the runtime, the service worker, and generated client
    // modules turn no string into code, so the policy never needs
    // `'unsafe-eval'`. Of the generated code this reads one small module, not
    // every construct the translator writes.
    let module = <counter::Counter as rustnative_web::ClientLogic>::MODULE.js;
    let worker = rustnative_web::runtime::worker_js();
    for (name, source) in [
        ("rn.js", rustnative_web::runtime::RUNTIME_JS),
        ("rn-live.js", rustnative_web::runtime::RUNTIME_LIVE_JS),
        ("rn-wasm.js", rustnative_web::runtime::RUNTIME_WASM_JS),
        ("rn-inspect.js", rustnative_web::runtime::RUNTIME_INSPECT_JS),
        ("sw.js", rustnative_web::runtime::SW_JS),
        ("worker", worker.as_str()),
        ("client module", module),
    ] {
        for sink in [
            "eval(",
            "new Function(",
            "setTimeout(\"",
            "setInterval(\"",
            ".innerHTML",
            ".outerHTML",
            "insertAdjacentHTML",
            "document.write",
        ] {
            assert!(!source.contains(sink), "{name} contains `{sink}`");
        }
    }
}

/// The tags, each with its attribute names, in `html`, read the way an
/// HTML tokenizer reads a document with no raw-text elements: `<` opens a
/// tag, a quoted value runs to its quote. Everything else is text.
fn structure(html: &str) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let end = rest.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(rest.len());
        let tag = rest[..end].to_owned();
        rest = &rest[end..];
        let mut names = Vec::new();
        loop {
            rest = rest.trim_start();
            if rest.starts_with('>') || rest.is_empty() {
                rest = rest.get(1..).unwrap_or("");
                break;
            }
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '=' || c == '>')
                .unwrap_or(rest.len());
            names.push(rest[..end].to_owned());
            rest = &rest[end..];
            if let Some(value) = rest.strip_prefix("=\"") {
                let close = value.find('"').unwrap_or(value.len());
                rest = value.get(close + 1..).unwrap_or("");
            }
        }
        out.push((tag, names));
    }
    out
}

/// One element of each attribute-bearing kind, with `text` everywhere
/// application text goes: text, attribute values, an address, a class,
/// an id, and (through a mapper) an attribute name and a tag, both as
/// `zz{text}` so they cannot coincide with the tree's own names.
fn hostile_tree(text: &str) -> Element {
    let named = format!("zz{text}");
    Element::new("div")
        .attr("id", text)
        .attr("class", text)
        .attr("title", text)
        .attr("aria-label", text)
        .attr("data-x", text)
        .text(text)
        .child(Element::new("a").attr("href", text).text(text))
        .child(Element::new("input").attr("value", text).attr("placeholder", text))
        .child(Element::new("img").attr("src", text).attr("alt", text))
        .child(Element::new("textarea").text(text))
        .child(Element::new("span").attr(&named, "x"))
        .child(Element::new(&named).text("inside"))
}

/// Text made of what a page's markup is made of.
const HOSTILE_TEXT: &str =
    "(\\PC|[<>\"'`&=/ \u{0}\u{2028}\t\n]|</script>|]]>|javascript:|on[a-z]+=|-->){0,24}";

/// `found`, with what `hostile_tree(text)` calls by `named` called as in
/// `hostile_tree("p")`.
fn as_placeholder(
    mut found: Vec<(String, Vec<String>)>,
    named: &str,
) -> Vec<(String, Vec<String>)> {
    for (tag, names) in &mut found {
        if tag == named {
            "zzp".clone_into(tag);
        } else if *tag == format!("/{named}") {
            "/zzp".clone_into(tag);
        }
        for name in names.iter_mut().filter(|name| *name == named) {
            "zzp".clone_into(name);
        }
    }
    found
}

/// The structure of `hostile_tree(text)`, from that of `hostile_tree("p")`:
/// the same, apart from the parts named by the text (an attribute name, a
/// tag), which are written only when they are plain names, and an image
/// address that is not a `SafeUrl`.
fn expected(mut placeholder: Vec<(String, Vec<String>)>, text: &str) -> Vec<(String, Vec<String>)> {
    let named = format!("zz{text}");
    let plain =
        named.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'));
    let image = rustnative_web::SafeUrl::parse(text).is_some() || text.starts_with("data:image/");
    // A tag that is not a plain name, or has a prefix, is written as a
    // `span`; an attribute name that is not a plain name is left out.
    for (tag, names) in &mut placeholder {
        if tag == "img" && !image {
            names.retain(|name| name != "src");
        }
        if !plain || named.contains(':') {
            if tag == "zzp" {
                "span".clone_into(tag);
            } else if tag == "/zzp" {
                "/span".clone_into(tag);
            }
        }
        if !plain {
            names.retain(|name| name != "zzp");
        }
    }
    placeholder
}

/// Names a page gives a meaning to: tags and attributes that run, load or
/// embed something, and tags whose content a browser reads by other rules.
const NAMES: [&str; 34] = [
    "script",
    "SCRIPT",
    "style",
    "iframe",
    "object",
    "embed",
    "base",
    "meta",
    "link",
    "template",
    "noscript",
    "portal",
    "animate",
    "set",
    "svg",
    "math",
    "mtext",
    "annotation-xml",
    "foreignObject",
    "plaintext",
    "xmp",
    "noembed",
    "title",
    "table",
    "select",
    "form",
    "onclick",
    "ONLOAD",
    "srcdoc",
    "href",
    "xlink:href",
    "src",
    "formaction",
    "style:x",
];

/// `name` as a tag, and as the name of an attribute with a safe value and
/// with a hostile one.
fn named_tree(name: &str, text: &str) -> Element {
    Element::new("div")
        .child(Element::new(name).attr(name, "https://example.com/").text("inside"))
        .child(Element::new("span").attr(name, text))
        .child(Element::new("img").attr(name, text))
}

/// Reads documents as the browser does: the elements of each, with their
/// attributes' names, and what in it could run (`bad`). Each is read a second
/// time from what the browser itself writes for the first, since a page can
/// change its meaning on that way (mutation XSS).
const READ: &str = r#"(documents) => {
    const refused = new Set(["script", "style", "base", "meta", "link", "iframe", "frame",
        "frameset", "object", "embed", "applet", "portal", "noscript", "template", "animate",
        "set", "animatemotion", "animatetransform", "discard"]);
    const addresses = new Set(["href", "src", "action", "formaction", "xlink:href", "poster",
        "cite", "background", "ping", "manifest", "data", "codebase"]);
    const read = (html) => {
        const page = new DOMParser().parseFromString("<!doctype html><body>" + html, "text/html");
        const tags = [], bad = [];
        for (const node of [...page.head.childNodes]) bad.push("in the head: " + node.nodeName);
        const walk = page.createTreeWalker(page.body);
        while (walk.nextNode()) {
            const node = walk.currentNode;
            if (node.nodeType === Node.TEXT_NODE) continue;
            if (node.nodeType !== Node.ELEMENT_NODE) { bad.push(node.nodeName); continue; }
            const tag = node.localName;
            if (refused.has(tag.toLowerCase())) bad.push("<" + tag + ">");
            for (const { name, value } of node.attributes) {
                const lower = name.toLowerCase();
                if (lower.startsWith("on") || lower === "srcdoc") bad.push(tag + " " + name);
                if (!addresses.has(lower)) continue;
                let scheme = "";
                try { scheme = new URL(value, "https://example.com/").protocol; } catch { continue; }
                const image = (tag === "img" || tag === "image") && value.startsWith("data:image/");
                if (["javascript:", "vbscript:", "data:"].includes(scheme) && !image) {
                    bad.push(tag + " " + name + "=" + value);
                }
            }
            tags.push([tag, node.getAttributeNames()]);
        }
        return { tags, bad, html: page.body.innerHTML };
    };
    return documents.map((html) => {
        const first = read(html), second = read(first.html);
        return [first.tags, second.tags, [...first.bad, ...second.bad]];
    });
}"#;

/// What [`READ`] says of one document: its structure, that of its second
/// reading, and what could run.
type Read = (Vec<(String, Vec<String>)>, Vec<(String, Vec<String>)>, Vec<String>);

fn read_in(page: &rustnative_web_testing::Page, documents: &[String]) -> Vec<Read> {
    let documents = serde_json::to_string(documents).unwrap();
    serde_json::from_value(page.eval(&format!("({READ})({documents})")).unwrap()).unwrap()
}

mod property {
    use proptest::prelude::*;
    use proptest::strategy::ValueTree as _;
    use proptest::test_runner::TestRunner;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn application_text_never_adds_an_element_or_attribute(text in HOSTILE_TEXT) {
            // L7-F1, L7-F3, task 5.1.
            let html = rustnative_web::html::render(&hostile_tree(&text));
            let placeholder = rustnative_web::html::render(&hostile_tree("p"));
            let found = as_placeholder(structure(&html), &format!("zz{text}"));
            prop_assert_eq!(found, expected(structure(&placeholder), &text), "{}", html);
        }

        // Task 5.1, step 4: every node kind that shows text, and what
        // assistive technology is told of it.
        #[test]
        fn application_text_in_any_node_never_adds_an_element_or_attribute(
            text in "(\\PC|[<>\"'`&=/ \u{0}\u{2028}\t\n]|</script>|</text>|</option>|]]>|javascript:|on[a-z]+=|-->){0,24}"
        ) {
            let theme = rustnative_core::Theme::default();
            let html = |text: &str| rustnative_web::render(&hostile::view(text), &theme).html;
            let (found, expected) = (html(&text), html("p"));
            prop_assert_eq!(structure(&found), structure(&expected), "{}", found);
        }
    }

    /// The oracle above and the `web_render` fuzz target's, with a browser's
    /// own parser in place of a tokenizer (gap E.3, L7.1). It draws its texts
    /// itself, fifty for each call to the browser: 100, or as many as
    /// `RUSTNATIVE_HOSTILE_TEXTS` says (10 000 at night).
    #[test]
    fn a_browser_reads_the_structure_the_tokenizer_does() {
        let Some(browser) = rustnative_web_testing::browser_or_skip("hostile text") else {
            return;
        };
        let page = browser.page().unwrap();

        // The reader itself: each of these must be found.
        let planted = [
            "<!-- a comment -->",
            "<b onclick=x>",
            "<iframe>",
            "<svg><set></set></svg>",
            "<a href=' java&#9;script:x'>",
            "<img src='data:text/html,x'>",
        ];
        for (found, html) in read_in(&page, &planted.map(str::to_owned)).iter().zip(planted) {
            assert!(!found.2.is_empty(), "the reader takes {html} for harmless");
        }

        let theme = rustnative_core::Theme::default();
        let documents = |text: &str, name: &str| {
            [
                rustnative_web::html::render(&hostile_tree(text)),
                rustnative_web::render(&hostile::view(text), &theme).html,
                rustnative_web::html::render(&named_tree(name, text)),
                rustnative_web::html::render(&named_tree(text, text)),
            ]
        };
        let placeholder = read_in(&page, &documents("p", "p"));
        let texts = std::env::var("RUSTNATIVE_HOSTILE_TEXTS")
            .map_or(100, |texts| texts.parse::<usize>().unwrap());
        let fifty =
            proptest::collection::vec((HOSTILE_TEXT, proptest::sample::select(NAMES.to_vec())), 50);
        let mut runner = TestRunner::default();
        for _ in 0..texts.div_ceil(50) {
            let sample = fifty.new_tree(&mut runner).unwrap().current();
            let written: Vec<String> =
                sample.iter().flat_map(|(text, name)| documents(text, name)).collect();
            let read = read_in(&page, &written);
            assert_eq!(read.len(), written.len());
            for (index, ((first, second, bad), html)) in read.into_iter().zip(&written).enumerate()
            {
                let text = &sample[index / 4].0;
                assert!(bad.is_empty(), "{text:?}: {bad:?} in {html}");
                let wanted = match index % 4 {
                    0 => expected(placeholder[0].0.clone(), text),
                    1 => placeholder[1].0.clone(),
                    _ => continue,
                };
                let named = format!("zz{text}").to_ascii_lowercase();
                for found in [first, second] {
                    assert_eq!(as_placeholder(found, &named), wanted, "{text:?}: {html}");
                }
            }
        }
    }
}

#[test]
fn the_runtime_refuses_a_body_past_the_limit_while_reading_it() {
    // Review I3 (L3-F36): the browser bridge stops reading once the body
    // passes the limit, instead of buffering it all first; and it refuses
    // the same tags as `html::tag_of` (review M1).
    if node().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const wasm = (await import("./rn-wasm.mjs")).default(rn);
let pulled = 0;
const stream = new ReadableStream({ pull(c) { pulled++; if (pulled > 100) { c.close(); return; } c.enqueue(new Uint8Array(1000)); } });
const message = (promise) => promise.then((bytes) => bytes.byteLength, (error) => error.message);
const big = await message(wasm.readLimited(new Response(stream), 5000));
const declared = await message(wasm.readLimited(new Response("x".repeat(10), { headers: { "content-length": "10" } }), 5));
const fine = await message(wasm.readLimited(new Response("hello"), 5));
const tags = ["script", "SET", "animate", "div", "a b", "rn-x", "svg:script", "x:set"].map(rn.tagOf);
process.stdout.write(JSON.stringify({ big, pulled, declared, fine, tags }));
"#;
    let out = run_node(script, &serde_json::json!({}));
    assert!(out["big"].as_str().is_some_and(|m| m.contains("limit")), "{out}");
    assert!(out["pulled"].as_u64().is_some_and(|n| n <= 10), "{out}");
    assert!(out["declared"].as_str().is_some_and(|m| m.contains("limit")), "{out}");
    assert_eq!(out["fine"], 5, "{out}");
    assert_eq!(
        out["tags"],
        serde_json::json!(["span", "span", "span", "div", "span", "rn-x", "span", "span"])
    );
}

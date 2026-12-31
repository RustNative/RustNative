//! What the Web says it can do, and the test that shows it (plan Task 6.2
//! step 1): a capability that is advertised and that no browser shows is not
//! one, and neither is a test of what is no longer advertised.

#![allow(
    clippy::unwrap_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use rustnative_core::{
    Capability, Component, ComponentContext, DrawList, Event, HostContent, LayoutStyle, Node,
    NodeKind, host_content, keys,
};
use rustnative_web::page::{Page, PageContext, render};
use rustnative_web::{Head, capabilities};

const RUNTIME: &str = include_str!("browser_runtime.rs");
const INPUT: &str = include_str!("../../rustnative-server/tests/input_browser.rs");
const CHECKLIST: &str = include_str!("../../rustnative-server/tests/checklist_browser.rs");
const OFFLINE: &str = include_str!("../../rustnative-server/tests/offline_browser.rs");
const SUBTREES: &str = include_str!("../../rustnative-server/tests/wasm_browser.rs");

const SERVICES: &str = "a_subtrees_storage_and_clipboard_keep_the_conformance_suites_promises";

/// Each capability the Web advertises, and the test that shows it works in a
/// real browser: its file's text, and its name.
const WITNESSES: &[(Capability, &str, &str)] = &[
    (Capability::Http, RUNTIME, "the_client_keeps_the_conformance_suites_http_promises"),
    (Capability::RightToLeft, RUNTIME, "a_right_to_left_list_shows_the_items_it_is_scrolled_to"),
    (Capability::Clipboard, RUNTIME, SERVICES),
    (Capability::Storage, RUNTIME, SERVICES),
    (Capability::DeepLinks, INPUT, "input_navigation_and_services_in_a_browser"),
    (Capability::History, INPUT, "input_navigation_and_services_in_a_browser"),
    (Capability::Lifecycle, INPUT, "a_page_that_is_left_and_come_back_to_tells_its_components"),
    (Capability::Ime, INPUT, "an_editor_that_draws_its_own_text_is_composed_in_by_a_browser"),
    (Capability::Cursors, CHECKLIST, "the_web_column_of_the_checklist_in_a_browser"),
    (Capability::ServiceWorker, OFFLINE, "an_offline_application_in_a_browser"),
    (Capability::BackgroundWorkers, SUBTREES, "webassembly_subtrees_in_a_browser"),
    (
        Capability::HostTraits,
        SUBTREES,
        "a_webassembly_subtree_hears_what_the_persons_browser_is_like",
    ),
];

/// What is advertised and not shown by a test in a browser, and why.
const NOT_SHOWN: &[(Capability, &str)] = &[
    (Capability::Notifications, "no browser test"),
    (Capability::SystemShare, "no browser test"),
    (Capability::Downloads, "no browser test"),
    (Capability::Camera, "no browser test; a browser's false device would do"),
    (Capability::Microphone, "no browser test; a browser's false device would do"),
    (Capability::OfflineCache, "no browser test of `cache_put`"),
    (Capability::IndexedStorage, "no browser test of `db_put`, only that it is offered"),
    (Capability::WebSocket, "no browser test of `socket_open`; a live page has its own"),
    (Capability::FileDialogs, "no browser test"),
    (Capability::Permissions, "no browser test; only the page's own policy is read"),
    (Capability::Location, "no browser test; a browser's given place would do"),
    (Capability::UrlLaunch, "no browser test"),
    (Capability::Hover, "no browser test of `PointerEnter`; only the style variant"),
    (Capability::Touch, "no browser test of a contact's events; only what it scrolls"),
    (Capability::Pen, "no browser test of a pen's events"),
    (Capability::CustomDrawing, "no browser test; both realizers write the same SVG"),
    (Capability::Bluetooth, "needs a radio; the browsers of the tests answer no"),
    (Capability::Sensors, "needs a device; the browsers of the tests answer no"),
];

// Plan 6.2: an advertised capability that is on neither list, and one on a
// list that is no longer advertised, both fail here.
#[test]
fn every_advertised_capability_has_a_test_that_shows_it_or_a_reason() {
    let advertised = capabilities();
    for capability in Capability::ALL {
        let shown = WITNESSES.iter().filter(|(shown, ..)| shown == capability).count();
        let not_shown = NOT_SHOWN.iter().filter(|(not_shown, _)| not_shown == capability).count();
        let expected = usize::from(advertised.supports(*capability));
        assert_eq!(shown + not_shown, expected, "{capability:?}");
    }
    for (capability, source, test) in WITNESSES {
        assert!(source.contains(&format!("fn {test}(")), "{capability:?}: no test {test}");
    }
}

/// The content after `content`, from none to the last. No arm for the rest:
/// a new kind has to be put in here.
fn next(content: Option<&HostContent>) -> Option<HostContent> {
    match content {
        None => Some(HostContent::Web { url: "https://example.com/map".into() }),
        Some(HostContent::Web { .. }) => Some(HostContent::Media { source: "clip.mp4".into() }),
        Some(HostContent::Media { .. }) => Some(HostContent::Camera { device: 0 }),
        Some(HostContent::Camera { .. }) => None,
    }
}

/// The capability that drawing a node of `kind` stands on. No arm for the
/// rest here either.
const fn stands_on(kind: NodeKind) -> Option<Capability> {
    match kind {
        NodeKind::Canvas => Some(Capability::CustomDrawing),
        NodeKind::Surface => Some(Capability::NativeSurfaces),
        NodeKind::Label
        | NodeKind::Button
        | NodeKind::TextInput
        | NodeKind::TabBar
        | NodeKind::Control
        | NodeKind::Column
        | NodeKind::Row => None,
    }
}

/// Shows its content, or says what is there instead.
struct Embeds(HostContent);

impl Component for Embeds {
    type Props = HostContent;
    type Message = ();

    fn new(content: HostContent) -> Self {
        Self(content)
    }

    fn props(&self) -> &HostContent {
        &self.0
    }

    fn set_props(&mut self, content: HostContent) {
        self.0 = content;
    }

    fn view(&self) -> Node {
        Node::label("content", "")
    }

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let can = context.env(&keys::CAPABILITIES);
        host_content("content", &self.0, LayoutStyle::new(), &can, || {
            Node::label("content", "What stands in its place")
        })
    }

    fn update(&mut self, _: Event) {}
}

/// A drawing, and a surface for a renderer of the application's own.
struct Draws(NodeKind);

impl Component for Draws {
    type Props = NodeKind;
    type Message = ();

    fn new(kind: NodeKind) -> Self {
        Self(kind)
    }

    fn props(&self) -> &NodeKind {
        &self.0
    }

    fn set_props(&mut self, kind: NodeKind) {
        self.0 = kind;
    }

    fn view(&self) -> Node {
        Node::label("drawn", "")
    }

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let can = context.env(&keys::CAPABILITIES);
        if stands_on(self.0).is_some_and(|capability| !can.supports(capability)) {
            return Node::label("drawn", "What stands in its place");
        }
        match self.0 {
            NodeKind::Canvas => Node::canvas("drawn", DrawList::new(), LayoutStyle::new()),
            _ => Node::native_surface("drawn", LayoutStyle::new()),
        }
    }

    fn update(&mut self, _: Event) {}
}

// Found by the map above: `WebContent` was advertised, and `Camera`, which a
// browser has, stood for its preview too. For both a page showed an empty box
// in the place of the component's fallback.
#[test]
fn a_node_that_stands_on_a_capability_is_drawn_or_its_fallback_is_shown() {
    let shown = |page: Page, what: &str, drawn: &[&str]| {
        let html = render(page, &PageContext::new(None)).html;
        let body = html.split("<body>").nth(1).unwrap();
        let fallback = body.contains("What stands in its place");
        assert!(fallback || drawn.iter().any(|tag| body.contains(tag)), "{what}: {body}");
    };
    let head = || Head::new("Shows", "A page that shows what a host does.");
    let mut content = next(None);
    while let Some(now) = content {
        content = next(Some(&now));
        let page = Page::new::<Embeds>(head(), now.clone());
        shown(page, &format!("{now:?}"), &["<iframe", "<video", "<audio"]);
    }
    for kind in [NodeKind::Canvas, NodeKind::Surface] {
        assert!(stands_on(kind).is_some());
        shown(Page::new::<Draws>(head(), kind), &format!("{kind:?}"), &["<svg"]);
    }
}

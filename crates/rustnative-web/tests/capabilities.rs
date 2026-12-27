//! What the Web says it can do, and the test that shows it (plan Task 6.2
//! step 1): a capability that is advertised and that no browser shows is not
//! one, and neither is a test of what is no longer advertised.

#![allow(
    clippy::unwrap_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use rustnative_core::{
    Capability, Component, ComponentContext, Event, HostContent, LayoutStyle, Node, host_content,
    keys,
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
    (Capability::Lifecycle, INPUT, "input_navigation_and_services_in_a_browser"),
    (Capability::Ime, INPUT, "an_editor_that_draws_its_own_text_is_composed_in_by_a_browser"),
    (Capability::Cursors, CHECKLIST, "the_web_column_of_the_checklist_in_a_browser"),
    (Capability::ServiceWorker, OFFLINE, "an_offline_application_in_a_browser"),
    (Capability::BackgroundWorkers, SUBTREES, "webassembly_subtrees_in_a_browser"),
];

/// What is advertised and not shown by a test in a browser, and why.
const NOT_SHOWN: &[(Capability, &str)] = &[
    (Capability::HostTraits, "only CAPABILITIES is fed; styles follow the browser by CSS"),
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

/// Shows a page of another site, or says what is there instead.
struct Embeds;

impl Component for Embeds {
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
        Node::label("map", "")
    }

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let map = HostContent::Web { url: "https://example.com/map".into() };
        let can = context.env(&keys::CAPABILITIES);
        host_content("map", &map, LayoutStyle::new(), &can, || {
            Node::label("map", "Open the map in its own page")
        })
    }

    fn update(&mut self, _: Event) {}
}

// Found by the map above: `WebContent` was advertised, and a page showed an
// empty box in the place of the component's fallback.
#[test]
fn a_page_shows_the_fallback_of_embedded_web_content() {
    let page = Page::new::<Embeds>(Head::new("Map", "A page with a map."), ());
    let html = render(page, &PageContext::new(None)).html;
    assert!(html.contains("Open the map in its own page"), "{html}");
}

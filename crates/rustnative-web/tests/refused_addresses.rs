//! What a refused address leaves in the error log (one test: the log is the
//! process's).
#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::{Mutex, PoisonError};

use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_web::form::{form, link};
use rustnative_web::page::{Page, PageContext, render};
use rustnative_web::{Head, RequestInfo};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

/// A form with links, rendered three times before it is shown.
struct Links {
    addresses: Vec<&'static str>,
    passes: u32,
}

impl Component for Links {
    type Props = Vec<&'static str>;
    type Message = ();
    fn new(addresses: Self::Props) -> Self {
        Self { addresses, passes: 0 }
    }
    fn props(&self) -> &Self::Props {
        &self.addresses
    }
    fn set_props(&mut self, addresses: Self::Props) {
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
        if self.passes < 2 {
            context.callback().send(());
        }
        let links = self.addresses.iter().enumerate();
        let links: Vec<Node> = links
            .map(|(at, address)| link(context, &format!("link {at}"), "Go", address))
            .collect();
        let passes = Node::label("passes", format!("{} passes", self.passes));
        form(context, "send", self.addresses[0], links.into_iter().chain([passes]))
    }
}

/// What the log says of a page with these addresses.
fn logged(addresses: Vec<&'static str>) -> Vec<String> {
    let mut request = RequestInfo::get("/");
    request.nonce = "n0nce".into();
    let page = Page::new::<Links>(Head::new("Links", "A page of links, for its test."), addresses);
    let html = render(page, &PageContext::new(Some(request))).html;
    assert!(html.contains("2 passes"), "{html}");
    std::mem::take(&mut *LINES.lock().unwrap_or_else(PoisonError::into_inner))
}

// L7-F1, task 5.1: the link went to `#`, and nobody was told why.
#[test]
fn a_refused_address_is_told_to_the_developer_once_and_not_quoted() {
    rustnative_core::log::set_error_log(write);
    assert_eq!(logged(vec!["/notes", "https://example.com/?q=1"]), [""; 0]);

    let hostile = vec!["javascript:alert('secret')", "java\tscript:alert('secret')", "/fine"];
    let lines = logged(hostile);
    if !cfg!(debug_assertions) {
        assert_eq!(lines, [""; 0], "an optimized build tells nobody");
        return;
    }
    assert_eq!(lines.len(), 3, "the form and two links, each once: {lines:?}");
    for (place, reason) in [
        ("the form \"send\"", "\"javascript\""),
        ("the link \"link 0\"", "\"javascript\""),
        ("the link \"link 1\"", "control character"),
    ] {
        let told = |line: &String| line.contains(place) && line.contains(reason);
        assert_eq!(lines.iter().filter(|line| told(line)).count(), 1, "{place}: {lines:?}");
    }
    assert!(!lines.iter().any(|line| line.contains("secret")), "{lines:?}");

    // A scheme can be as long as its writer likes.
    let long: &'static str = format!("{}:x", "s".repeat(5000)).leak();
    assert!(logged(vec![long]).iter().all(|line| line.len() < 300));
}

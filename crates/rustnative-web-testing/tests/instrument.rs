//! The browser instrument itself, checked against a real browser (L4.5,
//! L4.9): it hears a Content Security Policy violation, reports what browser
//! it drove, kills a browser that runs past its hard limit, and takes the
//! network from a page's service workers and gives it back.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::Duration;

use rustnative_web_testing::{
    Error, Page, Response, StaticServer, WAIT, browser_or_skip, browser_with_or_skip,
};
use serde_json::json;

/// The one wall-clock read: the browser runs on the wall clock, which a test
/// can only wait on, not advance.
fn pause(milliseconds: u64) {
    std::thread::sleep(Duration::from_millis(milliseconds));
}

/// Everything the page reports within `within`, until a line contains
/// `wanted`.
fn console_until(page: &Page, wanted: &str, within: Duration) -> Vec<String> {
    let mut lines = Vec::new();
    for _ in 0..within.as_millis().div_ceil(50) {
        lines.extend(page.console());
        if lines.iter().any(|line: &String| line.contains(wanted)) {
            break;
        }
        pause(50);
    }
    lines
}

// L4-F19: the console read only `Runtime` events, and Chrome reports a CSP
// violation through `Log`, so "no Content Security Policy line" could not
// fail. Injected here: a policy that blocks the page's own script.
#[test]
fn a_content_security_policy_violation_reaches_the_console() {
    let Some(browser) = browser_with_or_skip(
        "a_content_security_policy_violation_reaches_the_console",
        &["Runtime.consoleAPICalled", "Log.entryAdded"],
    ) else {
        return;
    };
    let server = StaticServer::start().unwrap();
    let page_html = "<!doctype html><title>t</title><script>console.log('script ran')</script>";
    server.set(
        "/blocked",
        Response::ok("text/html", page_html).header("content-security-policy", "script-src 'none'"),
    );
    server.set("/allowed", Response::ok("text/html", page_html));
    let page = browser.page().unwrap();

    page.goto(&server.url("/allowed")).unwrap();
    let allowed = console_until(&page, "script ran", Duration::from_secs(5));
    assert!(allowed.iter().any(|line| line.contains("script ran")), "control: {allowed:?}");
    assert!(!allowed.iter().any(|line| line.contains("Content Security Policy")), "{allowed:?}");

    page.goto(&server.url("/blocked")).unwrap();
    let blocked = console_until(&page, "Content Security Policy", Duration::from_secs(5));
    assert!(
        blocked.iter().any(|line| line.contains("Content Security Policy")),
        "the violation reached the console: {blocked:?}"
    );
    assert!(!blocked.iter().any(|line| line.contains("script ran")), "{blocked:?}");
}

// Over WebDriver a reload told of no load, for which a test then waited in
// vain.
#[test]
fn a_reload_is_told_as_a_load() {
    let Some(browser) = browser_or_skip("a_reload_is_told_as_a_load") else { return };
    let server = StaticServer::start().unwrap();
    server.set("/", Response::ok("text/html", "<!doctype html><title>t</title>"));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    page.eval("globalThis.before = true").unwrap();
    page.call("Page.reload", serde_json::json!({})).unwrap();
    page.wait_event("Page.loadEventFired", Duration::from_secs(10)).unwrap();
    assert_eq!(page.eval("globalThis.before === undefined").unwrap(), true);
}

// A page that loaded another one while it was asked failed the test that waited
// for the other one, now and then.
#[test]
fn a_wait_goes_on_in_the_page_that_comes() {
    let name = "a_wait_goes_on_in_the_page_that_comes";
    let Some(browser) = browser_or_skip(name) else { return };
    let server = StaticServer::start().unwrap();
    server.set("/", Response::ok("text/html", "<!doctype html><title>t</title>"));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    // Asked first, the page loads itself again and never answers.
    let came = "sessionStorage.asked ? 'came' : \
         (sessionStorage.asked = 1, location.reload(), new Promise(() => {}))";
    page.wait_until(came, Duration::from_secs(10)).unwrap();
}

// A page that was gone back from before it had answered failed the test, now
// and then. Here it answers only once it is gone, so each time.
#[test]
fn a_page_may_be_gone_before_it_has_answered_a_step_back() {
    let name = "a_page_may_be_gone_before_it_has_answered_a_step_back";
    // A WebDriver server says it in other words, and may ask the script again.
    let Some(browser) = browser_with_or_skip(name, &["Target.getTargets"]) else { return };
    let server = StaticServer::start().unwrap();
    let page = browser.page().unwrap();
    for path in ["/one", "/two"] {
        let slow = "for (const step of ['back', 'forward']) { const go = history[step]; \
             history[step] = () => { go.call(history); return new Promise(() => {}); }; }";
        let html = format!("<!doctype html><title>{path}</title><script>{slow}</script>");
        server.set(path, Response::ok("text/html", html));
        page.goto(&server.url(path)).unwrap();
    }
    let at = |path: &str| page.wait_until(&format!("document.title === '{path}'"), WAIT).unwrap();
    page.back().unwrap();
    at("/one");
    page.forward().unwrap();
    at("/two");
    // A script of the test's own is told so.
    let told = page.eval("history.back()");
    assert!(matches!(told, Err(Error::Protocol(_))), "{told:?}");
    at("/one");
}

// A page just loaded has no root element for a moment. A test that waited for
// an attribute of it failed then, now and then.
#[test]
fn a_wait_goes_on_while_the_page_has_no_root_element() {
    let name = "a_wait_goes_on_while_the_page_has_no_root_element";
    let Some(browser) = browser_or_skip(name) else { return };
    let page = browser.page().unwrap();
    page.eval(
        "const root = document.documentElement; root.remove(); \
         setTimeout(() => { root.lang = 'en'; document.append(root); }, 300)",
    )
    .unwrap();
    assert_eq!(page.eval("document.documentElement").unwrap(), json!(null), "it is gone");
    page.wait_until("document.documentElement.hasAttribute('lang')", WAIT).unwrap();
    // What throws in a page that is there still fails the wait at once.
    let threw = page.wait_until("document.documentElement.missing.attribute", WAIT);
    assert!(matches!(threw, Err(Error::Script(_))), "{threw:?}");
}

#[test]
fn the_browser_reports_what_it_is() {
    let Some(browser) = browser_or_skip("the_browser_reports_what_it_is") else { return };
    let version = browser.version();
    assert!(version.contains('/') && version.contains("protocol"), "{version}");
}

// L4.5: a hang used to wait out a fixed 60 s per call, a slow pass rather
// than a failure; past its hard limit the browser is killed and every step
// fails, saying why.
#[test]
fn a_browser_past_its_hard_limit_is_killed() {
    let Some(browser) = browser_or_skip("a_browser_past_its_hard_limit_is_killed") else { return };
    let page = browser.page().unwrap();
    assert_eq!(page.eval("1 + 1").unwrap(), serde_json::json!(2));
    assert!(browser.set_hard_limit(Duration::from_millis(200)).is_ok());
    pause(600);
    match page.eval("1 + 1") {
        Err(Error::Timeout(what)) => assert!(what.contains("hard time limit"), "{what}"),
        other => panic!("a killed browser answered: {other:?}"),
    }
}

// The network was taken from, and given back to, the workers that ran at
// that moment. One that started later still had it, so what a page showed
// "offline" came from the server; one that was stopped never got it back,
// and a page it answered showed its offline page for good.
#[test]
fn a_service_worker_stopped_meanwhile_follows_the_network_too() {
    let test = "a_service_worker_stopped_meanwhile_follows_the_network_too";
    let Some(browser) = browser_or_skip(test) else { return };
    let server = StaticServer::start().unwrap();
    let html = "<!doctype html><title>t</title>\
                <script>navigator.serviceWorker.register('/sw.js')</script>";
    server.set("/", Response::ok("text/html", html));
    server.set("/word", Response::ok("text/plain", "word"));
    let script = "self.onactivate = (event) => event.waitUntil(self.clients.claim());\n\
         const word = () => fetch('/word').then(() => new Response('network'), () => new Response('none'));\n\
         self.onfetch = (event) => { if (event.request.url.endsWith('/asked')) event.respondWith(word()); };";
    server.set("/sw.js", Response::ok("text/javascript", script));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    page.call("ServiceWorker.enable", json!({})).unwrap();
    let finds = || page.eval("fetch('/asked').then((answer) => answer.text())").unwrap();
    let stop = || page.call("ServiceWorker.stopAllWorkers", json!({})).unwrap();
    assert_eq!(finds(), "network");

    stop();
    page.set_offline_everywhere(true).unwrap();
    assert_eq!(finds(), "none", "it started after the network went");
    stop();
    assert_eq!(finds(), "none", "it started again");
    stop();
    page.set_offline_everywhere(false).unwrap();
    assert_eq!(finds(), "network", "it was stopped when the network came back");
    page.set_offline_everywhere(true).unwrap();
    assert_eq!(finds(), "none", "it ran when the network went");
    page.set_offline_everywhere(false).unwrap();
    assert_eq!(finds(), "network", "it ran when the network came back");
}

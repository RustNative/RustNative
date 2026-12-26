//! The shipped runtime in a real browser, over islands written by hand:
//! which events a person's actions become, what history, prefetching and
//! kept state do across pages, and what a failure or a lost session leaves.

#![allow(clippy::unwrap_used, reason = "a failed step in an integration test is the test failing")]

use std::sync::Arc;
use std::time::Duration;

use rustnative_conformance::services::{Outcome, ServiceHost, http};
use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError, Services};
use rustnative_web_testing::{Browser, Page, Response, StaticServer, browser_or_skip};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(10);

/// An island that shows a check box in a row, a choice, tabs, a text field,
/// and its count, and records the events it gets.
const LOG_MODULE: &str = r#"export default (rn) => ({
  name: "log", shape: "a", message: null, init: null,
  update(state, event) {
    (globalThis.events ??= []).push(event);
    if (event.type === "Click" && event.target === "add") state.count += 1;
    if (event.type === "Click" && event.target === "break") throw new Error("broken");
  },
  view: (state) => rn.column("root", [
    rn.row("row", [rn.control("agree", { Checkbox: { label: "I agree", checked: false } })]),
    rn.control("size", { Select: { options: ["S", "M"], selected: 0 } }),
    rn.tabBar("tabs", ["One", "Two"], 0),
    rn.textInput("name", ""),
    rn.button("add", "Add"),
    rn.button("break", "Break"),
    rn.label("count", String(state.count)),
  ]),
});"#;

struct Site {
    server: StaticServer,
    browser: Browser,
}

impl Site {
    fn start(test: &str) -> Option<Self> {
        let browser = browser_or_skip(test)?;
        let server = StaticServer::start().unwrap();
        for (path, script) in
            [("/rn.js", rustnative_web::runtime::RUNTIME_JS), ("/log.js", LOG_MODULE)]
        {
            server.set(path, Response::ok("text/javascript", script));
        }
        Some(Self { server, browser })
    }

    /// Serves `path`: `body`, an element for each of `islands`, and the
    /// runtime, which attaches them.
    fn page(&self, path: &str, body: &str, islands: &[Value]) {
        self.page_of(&json!({ "version": "v1" }), "/rn.js", path, body, islands);
    }

    /// [`Self::page`] of the build that is `config`'s version, whose runtime
    /// is at `runtime`.
    fn page_of(&self, config: &Value, runtime: &str, path: &str, body: &str, islands: &[Value]) {
        let roots: Vec<String> =
            (0..islands.len()).map(|index| format!("<div data-rn-i=\"{index}\"></div>")).collect();
        let roots = roots.concat();
        let data = json!({ "config": config, "islands": islands });
        let build = config["version"].as_str().unwrap();
        let html = format!(
            "<!doctype html><html lang=\"en\" data-rn-build=\"{build}\"><head><meta charset=\"utf-8\"><title>{path}</title>\
             <link rel=\"icon\" href=\"data:,\"></head><body>{body}{roots}\
             <script type=\"application/json\" id=\"rn-data\">{data}</script>\
             <script type=\"module\" src=\"{runtime}\"></script></body></html>"
        );
        let page = Response::ok("text/html; charset=utf-8", html).header("x-rn-offline", "keep");
        self.server.set(path, page);
    }

    fn open(&self, path: &str) -> Page {
        let page = self.browser.page().unwrap();
        page.goto(&self.server.url(path)).unwrap();
        ready(&page);
        page
    }
}

fn ready(page: &Page) {
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
}

/// A log island counting from `count`, rendered by the browser.
fn log(index: usize, count: i64) -> Value {
    json!({ "i": index, "kind": "client", "name": "log", "m": "/log.js", "fresh": true, "s": { "count": count } })
}

fn events(page: &Page) -> Vec<Value> {
    page.eval("(globalThis.events ?? []).splice(0)").unwrap().as_array().unwrap().clone()
}

fn of_type(events: &[Value], kind: &str) -> Vec<Value> {
    events.iter().filter(|event| event["type"] == kind).cloned().collect()
}

// L7-F32
#[test]
fn a_click_on_a_controls_label_is_the_controls() {
    let Some(site) = Site::start("a_click_on_a_controls_label_is_the_controls") else { return };
    site.page("/", "", &[log(0, 0)]);
    let page = site.open("/");
    page.eval("document.querySelector('label').click()").unwrap();
    let sent = events(&page);
    assert_eq!(of_type(&sent, "Click"), Vec::<Value>::new(), "none for the row: {sent:?}");
    assert_eq!(
        of_type(&sent, "Toggled"),
        [json!({ "type": "Toggled", "target": "agree", "on": true })]
    );
}

// L7-F33
#[test]
fn a_key_an_input_method_is_composing_with_is_not_the_islands() {
    let Some(site) = Site::start("a_key_an_input_method_is_composing_with_is_not_the_islands")
    else {
        return;
    };
    site.page("/", "", &[log(0, 0)]);
    let page = site.open("/");
    let press = |init: &str| {
        page.eval(&format!(
            "document.getElementById('i0-name').dispatchEvent(new KeyboardEvent('keydown', \
             {{ key: 'a', bubbles: true, {init} }}))"
        ))
        .unwrap();
        of_type(&events(&page), "KeyDown").len()
    };
    assert_eq!(press("isComposing: true"), 0);
    assert_eq!(press("keyCode: 229"), 0, "Safari's, after the composition ended");
    assert_eq!(press("keyCode: 65"), 1);
}

// L7-F31
#[test]
fn reordering_children_keeps_the_focus_and_the_order() {
    let Some(site) = Site::start("reordering_children_keeps_the_focus_and_the_order") else {
        return;
    };
    site.page("/", "<main></main>", &[]);
    let page = site.open("/");
    let checked = page
        .eval(
            r#"(async () => {
  const rn = await import("/rn.js");
  const list = (keys) => ({ t: "div", c: [...keys].map((k) => ({ t: "div", k, c: [{ t: "button", a: [["id", k]], c: [k] }] })) });
  const orders = (keys) => keys.length < 2 ? [keys] : [...keys].flatMap((k) => orders(keys.replace(k, "")).map((rest) => k + rest));
  let checked = 0;
  const all = () => {
    for (const next of ["abcd", "abc", "bd", "abcde", "xcd"].flatMap(orders)) for (const focus of "abcd") {
      const dom = rn.create(list("abcd"));
      document.querySelector("main").replaceChildren(dom);
      document.getElementById(focus).focus();
      rn.patch(dom, list("abcd"), list(next));
      if (dom.textContent !== next) throw new Error(`${next} became ${dom.textContent}`);
      if (next.includes(focus) && document.activeElement.id !== focus) throw new Error(`${next} lost the focus of ${focus}`);
      checked++;
    }
  };
  all();
  // As in a browser that cannot move an element without taking it out.
  delete Element.prototype.moveBefore;
  all();
  return checked;
})()"#,
        )
        .unwrap();
    assert_eq!(checked, json!(2 * (24 + 6 + 2 + 120 + 6) * 4));
}

// L7-F30
#[test]
fn a_right_to_left_list_shows_the_items_it_is_scrolled_to() {
    let Some(site) = Site::start("a_right_to_left_list_shows_the_items_it_is_scrolled_to") else {
        return;
    };
    site.page("/", "", &[]);
    let page = site.open("/");
    let ranges = page
        .eval(
            r#"(async () => {
  const { visibleRange } = await import("/rn.js");
  return ["ltr", "rtl"].map((dir) => {
    document.body.innerHTML = `<div dir="${dir}" data-vlist="row 1000 50 2" style="overflow-x:auto;width:400px"><div style="width:50000px;height:9px"></div></div>`;
    const list = document.body.firstChild;
    list.scrollLeft = dir === "rtl" ? -10000 : 10000;
    return visibleRange(list);
  });
})()"#,
        )
        .unwrap();
    assert_eq!(ranges[0], json!({ "first": 198, "last_exclusive": 210 }));
    assert_eq!(ranges[1], ranges[0]);
}

// L3-F43: a browser cuts an element at some 2^24 or 2^25 pixels, and the
// items past that could not be scrolled to.
#[test]
fn every_item_of_a_list_longer_than_an_element_is_reached_by_scrolling() {
    let Some(site) =
        Site::start("every_item_of_a_list_longer_than_an_element_is_reached_by_scrolling")
    else {
        return;
    };
    site.page("/", "<main></main>", &[]);
    let page = site.open("/");
    let seen = page
        .eval(
            r#"(async () => {
  const { create, patch, visibleRange } = await import("/rn.js");
  const count = 200000000, step = 2 ** 20;
  // As `linear` makes a list of rows of 20 pixels realized at `range`.
  const tree = ({ first, last_exclusive }) => {
    const origin = Math.max(0, Math.floor(first * 20 / step) - 1) * step;
    const block = (height, k) => ({ t: "div", k, a: [["style", `flex:none;height:${height}px`]] });
    const rows = Array.from({ length: last_exclusive - first }, (_, at) => block(20, `row-${first + at}`));
    const after = Math.min((count - last_exclusive) * 20, 2 ** 23);
    return { t: "div", a: [["data-vlist", `column ${count} 20 2${origin ? " " + origin : ""}`], ["style", "display:flex;flex-direction:column;overflow:auto;height:200px"]], c: [block(first * 20 - origin, "before"), ...rows, block(after, "after")] };
  };
  let old = tree({ first: 0, last_exclusive: 12 });
  const list = create(old);
  document.querySelector("main").replaceChildren(list);
  // Renders what a scroll asks for, and returns it, how far the first item
  // that shows is from the top, and whether another scroll event would ask
  // for something else.
  const scrolled = () => {
    const range = visibleRange(list), next = tree(range);
    patch(list, old, next);
    old = next;
    const again = visibleRange(list);
    const top = list.getBoundingClientRect().top;
    const first = [...list.children].slice(1, -1).findIndex((row) => row.getBoundingClientRect().bottom > top);
    const row = list.children[first + 1];
    return [range.first + first, Math.round(row.getBoundingClientRect().top - top), again.first === range.first && again.last_exclusive === range.last_exclusive];
  };
  const seen = [];
  list.scrollTop = 4000005;
  seen.push(scrolled());
  list.scrollTop += 4000000;
  seen.push(scrolled());
  list.scrollTop = list.scrollHeight;
  seen.push(scrolled());
  list.scrollTop -= 1000;
  seen.push(scrolled());
  list.scrollTop = 0;
  seen.push(scrolled());
  return seen;
})()"#,
        )
        .unwrap();
    assert_eq!(
        seen,
        json!([
            [200_000, -5, true],
            [400_000, -5, true],
            [199_999_990, 0, true],
            [199_999_940, 0, true],
            [0, 0, true],
        ])
    );
}

// L7-F27, L7-F16 (a malformed fragment, a page fetched ahead long ago)
#[test]
fn back_shows_the_page_the_address_names() {
    let Some(site) = Site::start("back_shows_the_page_the_address_names") else { return };
    let link = |to: &str| format!("<a id=\"go\" href=\"{to}\">go</a>");
    site.page(
        "/p",
        &format!("<h1 id=\"s\">P</h1><a id=\"part\" href=\"#s\">s</a>{}", link("/q")),
        &[log(0, 0)],
    );
    site.page("/q", &format!("<h1>Q</h1>{}", link("/p#%")), &[]);
    let page = site.open("/p");
    let shows = |title: &str| {
        let shown = format!("document.querySelector('h1').textContent === '{title}'");
        page.wait_until(&shown, WAIT).unwrap();
    };
    let click = |id: &str| {
        page.eval(&format!("document.getElementById('{id}').click()")).unwrap();
    };
    click("i0-add");
    click("part");
    page.wait_until("location.hash === '#s'", WAIT).unwrap();
    click("go");
    shows("Q");
    page.eval("history.back()").unwrap();
    page.wait_until("location.pathname === '/p'", WAIT).unwrap();
    shows("P");
    page.wait_until("document.getElementById('i0-count')?.textContent === '1'", WAIT).unwrap();
    // To the entry before the fragment: the same page, not fetched again.
    page.eval("document.body.dataset.same = 'yes'").unwrap();
    page.eval("history.back()").unwrap();
    page.wait_until("location.hash === ''", WAIT).unwrap();
    assert_eq!(page.eval("document.body.dataset.same").unwrap(), "yes");

    // `%` alone is no percent-encoding: the page is shown all the same.
    click("go");
    shows("Q");
    page.eval("document.addEventListener('rn:navigated', () => { globalThis.arrived = true; })")
        .unwrap();
    click("go");
    shows("P");
    page.wait_until("globalThis.arrived", WAIT).unwrap();
}

// L7-F16
#[test]
fn a_page_fetched_ahead_on_one_page_is_not_shown_from_another() {
    let Some(site) = Site::start("a_page_fetched_ahead_on_one_page_is_not_shown_from_another")
    else {
        return;
    };
    let to =
        |path: &str| format!("<a id=\"{}\" href=\"{path}\">go</a>", path.trim_start_matches('/'));
    site.page("/p", &format!("<h1>P</h1>{}{}", to("/q"), to("/r")), &[]);
    site.page("/q", "<h1>Q</h1>", &[]);
    site.page("/r", "<h1>old</h1>", &[]);
    let page = site.open("/p");
    let fetched = "performance.getEntriesByType('resource').filter((it) => /\\/[qr]$/.test(it.name) && it.responseEnd > 0).length === 2";
    page.wait_until(fetched, WAIT).unwrap();
    site.page("/r", "<h1>new</h1>", &[]);
    page.eval("document.getElementById('q').click()").unwrap();
    page.wait_until("document.querySelector('h1')?.textContent === 'Q'", WAIT).unwrap();
    page.eval("import('/rn.js').then((rn) => rn.go('/r'))").unwrap();
    assert_eq!(page.eval("document.querySelector('h1').textContent").unwrap(), "new");
}

// L7-F16
#[test]
fn a_page_whose_body_does_not_arrive_is_loaded_by_the_browser() {
    let Some(site) = Site::start("a_page_whose_body_does_not_arrive_is_loaded_by_the_browser")
    else {
        return;
    };
    site.page("/p", "<h1>P</h1><a id=\"q\" href=\"/q\">go</a>", &[]);
    site.page("/q", "<h1>Q</h1>", &[]);
    let page = site.open("/p");
    let fetched = "performance.getEntriesByType('resource').some((it) => it.name.endsWith('/q') && it.responseEnd > 0)";
    page.wait_until(fetched, WAIT).unwrap();
    // Asked for twice at once: the page fetched ahead is for one of them.
    let both = "import('/rn.js').then((rn) => Promise.allSettled([rn.go('/q'), rn.go('/q')])) \
                .then((ends) => ends.map((end) => end.status).join())";
    assert_eq!(page.eval(both).unwrap(), "fulfilled,fulfilled");
    page.wait_until("document.querySelector('h1')?.textContent === 'Q'", WAIT).unwrap();
    // The connection ends in the middle of the body.
    page.eval(
        "globalThis.here = true; \
         globalThis.fetch = async () => ({ headers: new Headers({ 'content-type': 'text/html' }), \
           text: () => Promise.reject(new TypeError('cut off')) }); \
         import('/rn.js').then((rn) => { rn.go('/p').catch(() => {}); }); null",
    )
    .unwrap();
    page.wait_until("document.querySelector('h1')?.textContent === 'P'", WAIT).unwrap();
    assert_eq!(page.eval("typeof globalThis.here").unwrap(), "undefined", "a page of its own");
}

// L7-F16: each way of leaving a host ends it, and a page puts islands on
// itself only.
#[test]
fn nothing_an_earlier_page_started_reaches_the_next() {
    let Some(site) = Site::start("nothing_an_earlier_page_started_reaches_the_next") else {
        return;
    };
    // A module that comes when the test says, as over a slow network.
    let slow = format!(
        "globalThis.waiting = true; await new Promise((go) => {{ globalThis.arrive = go; }});\n{LOG_MODULE}"
    );
    site.server.set("/slow.js", Response::ok("text/javascript", slow));
    let mut late = log(0, 100);
    late["m"] = json!("/slow.js");
    let live = json!({ "i": 1, "kind": "live", "url": "/live", "s": null });
    // One with a timer that starts itself again, and a socket of its own.
    let busy = r#"export default (rn) => ({
  name: "busy", shape: "b", update() {},
  init(state, fx) { fx.after(50, "tick"); fx.socketOpen("news", "/news", (it) => it); },
  message(state, message, fx) { (globalThis.heard ??= []).push(location.pathname); if (message === "tick") fx.after(50, "tick"); },
  view: () => rn.label("busy", "busy"),
});"#;
    site.server.set("/busy.js", Response::ok("text/javascript", busy));
    let mut busy = log(2, 0);
    busy["m"] = json!("/busy.js");
    // A WebAssembly module that is there when the test says.
    let compile = r"WebAssembly.instantiateStreaming = async () => {
  globalThis.compiling = true;
  await new Promise((go) => { globalThis.compiled = go; });
  const zero = () => 0;
  return { instance: { exports: {
    memory: { buffer: new ArrayBuffer(4096) }, rn_alloc: zero, rn_pump: zero, rn_view: zero, rn_out: zero, rn_deadline: () => -1,
    rn_init: () => { globalThis.begun = true; return 1; },
  } } };
};";
    site.server.set("/slow.wasm", Response::ok("application/wasm", "module"));
    let subtree =
        json!({ "i": 3, "kind": "wasm", "component": "tally", "m": "/slow.wasm", "s": null });
    site.page(
        "/p",
        &format!("<h1>P</h1><script>{FAKE_SESSION}{compile}</script>"),
        &[late, live, busy, subtree],
    );
    site.page("/q", "<h1>Q</h1>", &[log(0, 5)]);
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/p")).unwrap();
    page.wait_until(
        "globalThis.waiting && globalThis.compiling && globalThis.heard && sockets.length === 2 \
         && sockets.some((it) => it.sent.length === 1)",
        WAIT,
    )
    .unwrap();
    page.eval("import('/rn.js').then((rn) => rn.go('/q'))").unwrap();
    ready(&page);
    page.eval("arrive(); compiled()").unwrap();
    // Longer than a lost session waits before it connects again.
    page.eval("new Promise((done) => setTimeout(done, 500))").unwrap();
    assert_eq!(page.eval("sockets.map((it) => it.readyState)").unwrap(), json!([3, 3]), "closed");
    let heard = page.eval("heard.filter((path) => path === '/q')").unwrap();
    assert_eq!(heard, json!([]), "no timer runs on");
    assert_eq!(page.eval("document.getElementById('i0-count').textContent").unwrap(), "5");
    page.eval("document.getElementById('i0-add').click()").unwrap();
    page.wait_until("document.getElementById('i0-count').textContent !== '5'", WAIT).unwrap();
    assert_eq!(page.eval("document.getElementById('i0-count').textContent").unwrap(), "6");
    assert_eq!(of_type(&events(&page), "Click").len(), 1, "one island hears the click");
    assert_eq!(page.eval("typeof globalThis.begun").unwrap(), "undefined", "the module's start");
}

// L7-F9
#[test]
fn a_streamed_page_followed_to_shows_what_arrived_late() {
    let Some(site) = Site::start("a_streamed_page_followed_to_shows_what_arrived_late") else {
        return;
    };
    site.page("/p", "<h1>P</h1>", &[]);
    let streamed = "<h1>Q</h1><div id=\"3~wait\">…</div>\
                    <template id=\"rn-f-3~wait\"><div id=\"3~wait\">Late</div></template>\
                    <script>rnFill(\"3~wait\")</script>";
    site.page("/q", streamed, &[]);
    let page = site.open("/p");
    page.eval("import('/rn.js').then((rn) => rn.go('/q'))").unwrap();
    assert_eq!(page.eval("document.getElementById('3~wait').textContent").unwrap(), "Late");
    assert_eq!(page.eval("document.querySelectorAll('template').length").unwrap(), 0);
}

// L7-F31
#[test]
fn a_list_that_changed_moves_as_few_children_as_it_can() {
    let Some(site) = Site::start("a_list_that_changed_moves_as_few_children_as_it_can") else {
        return;
    };
    site.page("/", "<main></main>", &[]);
    let page = site.open("/");
    let moved = page
        .eval(
            r#"(async () => {
  const rn = await import("/rn.js");
  // As in a browser that cannot move an element without taking it out.
  delete Element.prototype.moveBefore;
  const list = (keys) => ({ t: "div", c: [...keys].map((k) => ({ t: "div", k, a: [["style", "height:20px;overflow:auto"]], c: [{ t: "p", a: [["style", "height:200px"]], c: [k] }] })) });
  const insert = Node.prototype.insertBefore;
  let moves = 0;
  Node.prototype.insertBefore = function (...args) { moves++; return insert.apply(this, args); };
  const answers = [];
  for (const next of ["bcdefghija", "jabcdefghi", "acbdefghij", "abcdefghij", "fghijabcde"]) {
    const dom = rn.create(list("abcdefghij"));
    document.querySelector("main").replaceChildren(dom);
    dom.children[4].scrollTop = 50;
    const scrolled = dom.children[4];
    moves = 0;
    rn.patch(dom, list("abcdefghij"), list(next));
    answers.push([dom.textContent === next, moves, scrolled.scrollTop]);
  }
  return answers;
})()"#,
        )
        .unwrap();
    assert_eq!(moved[0], json!([true, 1, 50]), "the first to the end");
    assert_eq!(moved[1], json!([true, 1, 50]), "the last to the front");
    assert_eq!(moved[2], json!([true, 1, 50]), "two exchanged");
    assert_eq!(moved[3], json!([true, 0, 50]), "none");
    assert_eq!(moved[4][1], 5, "one half past the other");
}

// L7-F16
#[test]
fn kept_state_is_read_back_only_by_a_module_of_its_shape() {
    let Some(site) = Site::start("kept_state_is_read_back_only_by_a_module_of_its_shape") else {
        return;
    };
    let mut kept = log(0, 1);
    kept["persist"] = json!(true);
    site.page("/", "", &[kept]);
    site.page("/away", "", &[]);
    let page = site.open("/");
    let count = |stored: Value| {
        // Once the page is left, which writes its own.
        page.goto(&site.server.url("/away")).unwrap();
        page.eval(&format!(
            "localStorage.setItem('rn:persist:log', {})",
            json!(stored.to_string())
        ))
        .unwrap();
        page.goto(&site.server.url("/")).unwrap();
        ready(&page);
        page.eval("document.getElementById('i0-count').textContent").unwrap()
    };
    assert_eq!(count(json!({ "shape": "a", "state": { "count": 5 } })), "5");
    assert_eq!(count(json!({ "shape": "b", "state": { "count": { "of": 5 } } })), "1");
    // Kept before a state said its shape (frozen: as written until 2026-12).
    assert_eq!(count(json!({ "count": 6 })), "6");
    assert_eq!(count(json!({ "total": 6 })), "1");
    // What this runtime writes, it reads.
    page.eval("document.getElementById('i0-add').click()").unwrap();
    page.wait_until("localStorage.getItem('rn:persist:log').includes('2')", WAIT).unwrap();
    let written = page.eval("JSON.parse(localStorage.getItem('rn:persist:log'))").unwrap();
    assert_eq!(written, json!({ "shape": "a", "state": { "count": 2 } }));
}

// L7-F16
#[test]
fn a_version_the_server_keeps_refusing_reloads_the_page_once() {
    let Some(site) = Site::start("a_version_the_server_keeps_refusing_reloads_the_page_once")
    else {
        return;
    };
    let mut refused = Response::ok("application/json", r#"{"error":"version","version":"v2"}"#);
    refused.status = 409;
    site.server.set("/_fn/call", refused);
    // The page calls three times each time it loads.
    let call = "<script type=\"module\">
        sessionStorage.loads = Number(sessionStorage.loads ?? 0) + 1;
        const rn = await import('/rn.js');
        for (let call = 0; call < 3; call++) globalThis.answer = await rn.callServer('call', {});
        document.title = 'loads ' + sessionStorage.loads;
      </script>";
    site.page("/", call, &[]);
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/")).unwrap();
    // The second load's calls were all refused; a reload they asked for
    // would take this script, or the count, with it.
    page.wait_until("document.title === 'loads 2'", WAIT).unwrap();
    page.eval("new Promise((done) => setTimeout(done, 500))").unwrap();
    assert_eq!(page.eval("sessionStorage.loads").unwrap(), "2");
    assert_eq!(page.eval("globalThis.answer.Err.Server.status").unwrap(), 409);

    // Two servers of two builds in turn, both refused: once for each.
    let visit = |build: &str, loads: &str| {
        site.page_of(&json!({ "version": build }), "/rn.js", "/", call, &[]);
        page.goto(&site.server.url("/")).unwrap();
        page.wait_until(&format!("document.title === 'loads {loads}'"), WAIT).unwrap();
        page.eval("new Promise((done) => setTimeout(done, 500))").unwrap();
        assert_eq!(page.eval("sessionStorage.loads").unwrap(), loads);
    };
    visit("v3", "4");
    visit("v1", "5");
}

// L7-F16
#[test]
fn an_island_that_breaks_says_so_and_leaves_the_others() {
    let Some(site) = Site::start("an_island_that_breaks_says_so_and_leaves_the_others") else {
        return;
    };
    // A worker whose module breaks on the first event it gets.
    site.server.set(
        "/worker.js",
        Response::ok(
            "text/javascript",
            r#"self.onmessage = ({ data }) => {
  if (data.type === "init") self.postMessage({ type: "view", seen: 0, view: { rules: [], element: { t: "button", k: "press", a: [["id", data.scope + "press"]], c: ["Press"] } } });
  else self.postMessage({ type: "error", message: "unreachable" });
};"#,
        ),
    );
    let missing = json!({ "i": 1, "kind": "client", "name": "gone", "m": "/gone.js", "fresh": true, "s": {} });
    let worker = json!({ "i": 2, "kind": "wasm", "component": "press", "m": "/press.wasm", "worker": "/worker.js", "s": {} });
    site.page("/", "", &[log(0, 0), missing, worker, log(3, 0)]);
    let page = site.open("/");
    let failed = "[...document.querySelectorAll('[data-rn-failed]')].map((it) => it.getAttribute('data-rn-i')).join()";
    assert_eq!(page.eval(failed).unwrap(), "1", "the one whose module is missing");
    page.eval(
        "globalThis.failures = []; \
         document.addEventListener('rn:failure', (event) => failures.push(event.detail))",
    )
    .unwrap();
    page.eval("document.getElementById('i2-press').click()").unwrap();
    page.wait_until("failures.length === 1", WAIT).unwrap();
    page.eval("document.getElementById('i0-break').click()").unwrap();
    page.wait_until("failures.length === 2", WAIT).unwrap();
    assert_eq!(
        page.eval("failures").unwrap(),
        json!([{ "island": 2, "message": "unreachable" }, { "island": 0, "message": "broken" }])
    );
    assert_eq!(page.eval(failed).unwrap(), "0,1,2");
    page.eval("document.getElementById('i3-add').click()").unwrap();
    page.wait_until("document.getElementById('i3-count').textContent === '1'", WAIT).unwrap();
}

// Plan item L7.12: a deployment while a page is open. Each build's runtime
// says which build it is, and so does each page.
#[test]
fn a_new_build_never_shows_its_page_in_the_old_builds_runtime() {
    let Some(site) = Site::start("a_new_build_never_shows_its_page_in_the_old_builds_runtime")
    else {
        return;
    };
    let app = rustnative_web::pwa::Pwa::new("Builds");
    let offline = Response::ok("text/html", app.offline_page());
    site.server.set(rustnative_web::pwa::OFFLINE, offline);
    let deploy = |build: &str| {
        let runtime = format!("/_rn/rn.{build}.js");
        let script =
            format!("globalThis.build = '{build}';\n{}", rustnative_web::runtime::RUNTIME_JS);
        site.server.set(&runtime, Response::ok("text/javascript", script));
        let config = json!({ "version": build, "sw": rustnative_web::pwa::SERVICE_WORKER });
        let body = format!("<h1>{build}</h1>");
        for path in ["/", "/next"] {
            site.page_of(&config, &runtime, path, &body, &[]);
        }
        let worker = Response::ok("text/javascript", app.service_worker(build, &[runtime]))
            .header("service-worker-allowed", "/");
        site.server.set(rustnative_web::pwa::SERVICE_WORKER, worker);
    };
    let shows = |page: &Page, path: &str, build: &str| {
        let shown = format!(
            "location.pathname === '{path}' && globalThis.build === '{build}' \
             && document.querySelector('h1')?.textContent === '{build}' \
             && document.documentElement.hasAttribute('data-rn-ready')"
        );
        page.wait_until(&shown, WAIT).unwrap();
    };
    deploy("one");
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/")).unwrap();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    page.goto(&site.server.url("/")).unwrap();
    shows(&page, "/", "one");

    // Following a link, with the first build's worker still in charge.
    deploy("two");
    // A link the page had from the start could be fetched ahead, while the
    // first build was still served.
    page.eval(
        "(() => { const link = document.createElement('a'); link.href = '/next'; \
           document.body.append(link); link.click(); })()",
    )
    .unwrap();
    shows(&page, "/next", "two");
    // And back: the first build's page, if the browser kept it whole.
    page.eval("history.back()").unwrap();
    page.wait_until(
        "location.pathname === '/' && globalThis.build === document.querySelector('h1')?.textContent",
        WAIT,
    )
    .unwrap();
    page.goto(&site.server.url("/next")).unwrap();
    shows(&page, "/next", "two");

    // With no network, what the first worker kept is one build's too.
    page.set_offline_everywhere(true).unwrap();
    page.goto(&site.server.url("/next")).unwrap();
    shows(&page, "/next", "two");
    page.set_offline_everywhere(false).unwrap();

    // The second build's worker takes over when the page applies it.
    page.eval("import('/_rn/rn.two.js').then((rn) => rn.checkUpdate())").unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-update')", WAIT).unwrap();
    page.eval("import('/_rn/rn.two.js').then((rn) => rn.applyUpdate())").unwrap();
    page.wait_until(
        "caches.keys().then((names) => names.every((name) => !name.endsWith('-one')))",
        WAIT,
    )
    .unwrap();
    shows(&page, "/next", "two");
}

/// A session's server written in the page, in place of `WebSocket`.
const FAKE_SESSION: &str = r#"
globalThis.sockets = [];
globalThis.WebSocket = class {
  constructor() { this.readyState = 1; this.sent = []; sockets.push(this); setTimeout(() => this.onopen(), 0); }
  send(text) { const frame = JSON.parse(text); if (frame.frame !== "host") this.sent.push(frame); }
  close() { this.readyState = 3; this.onclose(); }
  say(frame) { this.onmessage({ data: JSON.stringify(frame) }); }
};
globalThis.welcome = (session) => sockets.at(-1).say({ frame: "welcome", session, secret: "s" });
globalThis.tree = (acknowledged, snapshot) => sockets.at(-1).say({ frame: "dom", rules: [], acknowledged, snapshot, element: ELEMENT });
globalThis.sent = () => sockets.at(-1).sent.filter((frame) => frame.frame === "event").map((frame) => frame.event);
"#;

/// The page of one live island over [`FAKE_SESSION`], its session's first
/// tree shown.
fn live(site: &Site) -> Page {
    let view = rustnative_core::Node::column(
        "root",
        vec![
            rustnative_core::Node::button("pay", "Pay"),
            rustnative_core::Node::text_input("name", ""),
            rustnative_core::Node::checkbox("agree", "I agree", false),
            rustnative_core::Node::radio("small", "Small", false),
            rustnative_core::Node::radio("large", "Large", true),
            rustnative_core::Node::spinner("count", 1, 0, 99),
            rustnative_core::Node::slider("volume", 10, 0, 100),
            rustnative_core::Node::select("size", ["S", "M"], Some(0)),
            rustnative_core::Node::tab_bar(
                "tabs",
                ["One", "Two"],
                0,
                rustnative_core::LayoutStyle::new(),
            ),
        ],
    );
    let mut sheet = rustnative_web::css::StyleSheet::new();
    let element = rustnative_web::dom::Realizer::new(&mut sheet, "i0-", &view).root(&view);
    let element = serde_json::to_string(&element).unwrap();
    let fake = format!("<script>{}</script>", FAKE_SESSION.replace("ELEMENT", &element));
    site.page("/", &fake, &[json!({ "i": 0, "kind": "live", "url": "/live", "s": null })]);
    let page = site.open("/");
    page.wait_until("sockets.length === 1 && sockets[0].sent.length === 1", WAIT).unwrap();
    page
}

fn click(page: &Page, id: &str) {
    page.eval(&format!("document.getElementById('i0-{id}').click()")).unwrap();
}

// L7-F16
#[test]
fn a_live_page_resends_to_its_own_session_only_and_keeps_a_bounded_queue() {
    let Some(site) =
        Site::start("a_live_page_resends_to_its_own_session_only_and_keeps_a_bounded_queue")
    else {
        return;
    };
    let page = live(&site);
    let sent = || page.eval("sent()").unwrap().as_array().unwrap().len();
    page.eval("tree(0, null)").unwrap();
    click(&page, "pay");
    assert_eq!(sent(), 0, "not before the server says which session this is");
    page.eval("welcome('one')").unwrap();
    assert_eq!(sent(), 1);
    let reconnect = |session: &str| {
        page.eval("globalThis.count = sockets.length; sockets.at(-1).close()").unwrap();
        page.wait_until("sockets.length > count && sockets.at(-1).sent.length === 1", WAIT)
            .unwrap();
        page.eval(&format!("welcome('{session}')")).unwrap();
    };
    reconnect("one");
    assert_eq!(sent(), 1, "the click it has not acknowledged, again");
    reconnect("two");
    assert_eq!(sent(), 0, "a payment is not made in another session");

    // Offline, a text is its last value, and the rest is bounded.
    page.eval(
        "sockets.at(-1).readyState = 3; \
         const field = document.getElementById('i0-name'); \
         for (const value of ['A', 'Ad', 'Ada']) { \
           field.value = value; field.dispatchEvent(new Event('input', { bubbles: true })); \
         } \
         for (let i = 0; i < 1000; i++) document.getElementById('i0-pay').click();",
    )
    .unwrap();
    reconnect("two");
    assert_eq!(sent(), 128);
    let first = page.eval("sent()[0]").unwrap();
    assert_eq!(first, json!({ "event": "text_changed", "target": "name", "value": "Ada" }));
}

// L7-F32: a live island hears what a client island hears.
#[test]
fn a_live_page_sends_choices_tabs_and_radios_under_their_own_keys() {
    let Some(site) = Site::start("a_live_page_sends_choices_tabs_and_radios_under_their_own_keys")
    else {
        return;
    };
    let page = live(&site);
    page.eval("welcome('one'); tree(0, null)").unwrap();
    page.eval("document.getElementById('i0-agree').closest('label').click()").unwrap();
    click(&page, "small");
    click(&page, "tabs.1");
    page.eval(
        "const size = document.getElementById('i0-size'); size.selectedIndex = 1; \
         size.dispatchEvent(new Event('change', { bubbles: true }))",
    )
    .unwrap();
    assert_eq!(
        page.eval("sent()").unwrap(),
        json!([
            { "event": "toggled", "target": "agree", "on": true },
            { "event": "toggled", "target": "small", "on": true },
            { "event": "tab_selected", "target": "tabs", "index": 1 },
            { "event": "selection_changed", "target": "size", "index": 1 },
        ])
    );
}

// L7-F8
#[test]
fn a_live_page_keeps_a_session_that_hands_over_no_state() {
    let Some(site) = Site::start("a_live_page_keeps_a_session_that_hands_over_no_state") else {
        return;
    };
    let page = live(&site);
    let handoff = "import('/rn.js').then(async ({ islands }) => { \
                     islands[0].spec.m = '/log.js'; await islands[0].handoff(); \
                     return islands[0].ended === true; })";
    page.eval("welcome('one'); tree(0, null)").unwrap();
    assert_eq!(page.eval(handoff).unwrap(), false, "it is still the server's");
    assert_eq!(page.eval("Object.keys(sessionStorage).length").unwrap(), 0);
    page.eval("tree(0, { count: 7 })").unwrap();
    page.eval(handoff).unwrap();
    page.wait_until("document.getElementById('i0-count')?.textContent === '7'", WAIT).unwrap();
    assert_eq!(page.eval("sockets.map((it) => it.readyState)").unwrap(), json!([3]), "it is over");
}

// L7-F8, L7-F16
#[test]
fn a_live_page_hands_over_once_the_server_has_all_that_was_done() {
    let Some(site) = Site::start("a_live_page_hands_over_once_the_server_has_all_that_was_done")
    else {
        return;
    };
    let page = live(&site);
    page.eval("welcome('one'); tree(0, { count: 1 })").unwrap();
    click(&page, "pay");
    page.eval(
        "import('/rn.js').then(async ({ islands }) => { \
           islands[0].spec.m = '/log.js'; await islands[0].handoff(); })",
    )
    .unwrap();
    assert_eq!(page.eval("sockets[0].readyState").unwrap(), 1, "the click is still the server's");
    // The click changed nothing on the screen, and the state all the same.
    page.eval("sockets[0].say({ frame: 'acknowledged', acknowledged: 1, snapshot: { count: 2 } })")
        .unwrap();
    page.wait_until("document.getElementById('i0-count')?.textContent === '2'", WAIT).unwrap();
}

// L7-F16: what a person types is theirs until the server has it.
#[test]
fn a_frame_leaves_the_text_being_typed_alone() {
    let Some(site) = Site::start("a_frame_leaves_the_text_being_typed_alone") else { return };
    let page = live(&site);
    page.eval(
        "welcome('one'); tree(0, null); \
         globalThis.field = document.getElementById('i0-name'); \
         globalThis.type = (value) => { field.value = value; field.dispatchEvent(new Event('input', { bubbles: true })); }; \
         globalThis.shown = () => [field.value, field === document.getElementById('i0-name')]; null",
    )
    .unwrap();
    let shown = || page.eval("shown()").unwrap();
    // A frame the server sent before it had the text.
    page.eval("type('Ada'); tree(0, null)").unwrap();
    assert_eq!(shown(), json!(["Ada", true]), "typed, and not answered");
    // One it sent after: the application refused the text.
    page.eval("tree(1, null)").unwrap();
    assert_eq!(shown(), json!(["", true]), "the application's answer");

    // An input method's composition, which nothing has been sent of.
    page.eval(
        "field.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true })); \
         field.value = 'に'; tree(1, null)",
    )
    .unwrap();
    assert_eq!(shown(), json!(["に", true]), "composed");
    page.eval(
        "field.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true })); type('日'); \
         new Promise((done) => setTimeout(done, 50))",
    )
    .unwrap();
    assert_eq!(shown(), json!(["日", true]), "composed and sent");
    assert_eq!(page.eval("sent().at(-1).value").unwrap(), "日");
}

// L7-F16: so is every other value of a control, until the server has it; and
// what the server then says is shown.
#[test]
fn a_frame_leaves_a_value_in_use_alone() {
    let Some(site) = Site::start("a_frame_leaves_a_value_in_use_alone") else { return };
    let page = live(&site);
    page.eval(
        "welcome('one'); tree(0, null); \
         globalThis.at = (id) => document.getElementById(`i0-${id}`); \
         globalThis.put = (id, value) => { at(id).value = value; at(id).dispatchEvent(new Event('input', { bubbles: true })); }; \
         globalThis.answer = (acknowledged) => sockets[0].say({ frame: 'acknowledged', acknowledged, snapshot: null }); \
         globalThis.shown = () => [at('count').value, at('volume').value, at('agree').checked, \
           at('small').checked, at('large').checked, at('size').selectedIndex]; null",
    )
    .unwrap();
    let shown = || page.eval("shown()").unwrap();
    assert_eq!(shown(), json!(["1", "10", false, false, true, 0]));
    page.eval(
        "put('count', '12'); put('volume', '30'); at('agree').click(); at('small').click(); \
         at('size').selectedIndex = 1; at('size').dispatchEvent(new Event('change', { bubbles: true })); \
         tree(0, null)",
    )
    .unwrap();
    assert_eq!(shown(), json!(["12", "30", true, true, false, 1]), "a frame from before them");
    // The application refuses each: nothing on its screen changes.
    page.eval("answer(2)").unwrap();
    assert_eq!(shown(), json!(["1", "10", true, true, false, 1]), "the first two are answered");
    page.eval("answer(5)").unwrap();
    assert_eq!(shown(), json!(["1", "10", false, false, true, 0]), "and all of them");
    // With no frame in between, too.
    page.eval("put('count', '7'); at('agree').click(); answer(7)").unwrap();
    assert_eq!(shown(), json!(["1", "10", false, false, true, 0]), "put back");

    // A number erased to type another is not one yet, and nobody was told.
    page.eval("at('count').focus(); put('count', ''); tree(7, null)").unwrap();
    assert_eq!(page.eval("at('count').value").unwrap(), "", "being typed");
    page.eval(
        "at('count').blur(); \
         at('count').dispatchEvent(new FocusEvent('focusout', { bubbles: true }))",
    )
    .unwrap();
    page.wait_until("at('count').value === '1'", WAIT).unwrap();
}

// L7-F16: one rule says what a number field sends, what a frame leaves alone
// while it is typed, and what is put back.
#[test]
fn a_number_no_event_can_say_is_sent_to_nobody_and_put_back() {
    let Some(site) = Site::start("a_number_no_event_can_say_is_sent_to_nobody_and_put_back") else {
        return;
    };
    let page = live(&site);
    page.eval(
        "welcome('one'); tree(0, null); globalThis.count = document.getElementById('i0-count'); \
         globalThis.put = (value) => { count.value = value; count.dispatchEvent(new Event('input', { bubbles: true })); }; null",
    )
    .unwrap();
    // On its way to 1000; more than a browser counts exactly; no number.
    for typed in ["1e3", "9007199254740993", "10000000000000000000000", "1.5", "-", ""] {
        page.eval(&format!("count.focus(); put('{typed}')")).unwrap();
        assert_eq!(page.eval("sent()").unwrap(), json!([]), "{typed:?} is no value to send");
        // What the browser makes of it: nothing, of a lone sign.
        let shown = page.eval("count.value").unwrap();
        page.eval("tree(0, null)").unwrap();
        assert_eq!(page.eval("count.value").unwrap(), shown, "{typed:?} is being typed");
        page.eval(
            "count.blur(); count.dispatchEvent(new FocusEvent('focusout', { bubbles: true }))",
        )
        .unwrap();
        page.wait_until("count.value === '1'", WAIT).unwrap();
    }
    page.eval("put('9007199254740991')").unwrap();
    assert_eq!(
        page.eval("sent()").unwrap(),
        json!([{ "event": "value_changed", "target": "count", "value": 9_007_199_254_740_991_i64 }])
    );
}

// L7-F16: the connection was lost before the session's first frame, which
// then says no more than the page does.
#[test]
fn a_value_refused_before_the_first_frame_is_put_back() {
    let Some(site) = Site::start("a_value_refused_before_the_first_frame_is_put_back") else {
        return;
    };
    // The page as its server renders it: the island's markup is in it.
    let rendered = live(&site);
    rendered.eval("welcome('one'); tree(0, null)").unwrap();
    let body = rendered
        .eval(
            "document.querySelector('script').outerHTML + document.querySelector('[data-rn-i]').outerHTML",
        )
        .unwrap();
    let island = json!({ "i": 0, "kind": "live", "url": "/live", "s": null });
    site.page("/rendered", body.as_str().unwrap(), &[island]);
    let answers = [
        // The session resumed has taken the event.
        ("sockets[0].close()", "welcome('one'); tree(1, null)"),
        // The server said so as it sent the page to another.
        (
            "sockets[0].onclose = () => {}; \
             sockets[0].say({ frame: 'drain', to: null, after_ms: 0, acknowledged: 1 })",
            "welcome('one'); tree(1, null)",
        ),
        // The session is gone, and what was done in it.
        ("sockets[0].close()", "welcome('two'); tree(0, null)"),
    ];
    for (lost, answer) in answers {
        let page = site.open("/rendered");
        page.wait_until("sockets.length === 1 && sockets[0].sent.length === 1", WAIT).unwrap();
        page.eval(
            "welcome('one'); globalThis.root = document.querySelector('[data-rn-i]'); \
             globalThis.count = document.getElementById('i0-count'); \
             count.value = '12'; count.dispatchEvent(new Event('input', { bubbles: true })); null",
        )
        .unwrap();
        assert_eq!(page.eval("sent().length").unwrap(), 1);
        page.eval(&format!("{lost}; null")).unwrap();
        page.wait_until("sockets.length === 2 && sockets[1].sent.length === 1", WAIT).unwrap();
        page.eval(&format!("{answer}; null")).unwrap();
        assert_eq!(
            page.eval("[count.value, root === document.querySelector('[data-rn-i]')]").unwrap(),
            json!(["1", true]),
            "refused, then: {lost}"
        );
    }
}

// L7-F16: a frame that answers nothing the screen holds leaves the page as it
// is, however large.
#[test]
fn an_answer_to_a_click_does_not_go_through_the_page() {
    let Some(site) = Site::start("an_answer_to_a_click_does_not_go_through_the_page") else {
        return;
    };
    let page = live(&site);
    page.eval("welcome('one'); tree(0, null)").unwrap();
    click(&page, "pay");
    // Put there by nobody the runtime knows of, so a walk would undo it.
    page.eval(
        "document.getElementById('i0-name').value = 'untouched'; \
         sockets[0].say({ frame: 'acknowledged', acknowledged: 1, snapshot: null })",
    )
    .unwrap();
    assert_eq!(page.eval("document.getElementById('i0-name').value").unwrap(), "untouched");
}

// L7-F16: past the bound a control's value waits, and what cannot wait is said.
#[test]
fn a_live_page_with_a_full_queue_drops_no_text_and_says_what_it_refused() {
    let Some(site) =
        Site::start("a_live_page_with_a_full_queue_drops_no_text_and_says_what_it_refused")
    else {
        return;
    };
    let page = live(&site);
    page.eval(
        "welcome('one'); tree(0, null); globalThis.refused = []; \
         document.addEventListener('rn:live-refused', (event) => refused.push(event.detail)); \
         for (let i = 0; i < 128; i++) document.getElementById('i0-pay').click(); \
         const field = document.getElementById('i0-name'); \
         for (const value of ['B', 'Bo']) { \
           field.value = value; field.dispatchEvent(new Event('input', { bubbles: true })); \
         } \
         document.getElementById('i0-agree').click();",
    )
    .unwrap();
    assert_eq!(page.eval("refused").unwrap(), json!([]));
    click(&page, "pay");
    let refused = json!([{ "island": 0, "event": "click", "target": "pay" }]);
    assert_eq!(page.eval("refused").unwrap(), refused);
    assert_eq!(page.eval("sent().length").unwrap(), 128);
    // A frame meanwhile does not take it from the screen either.
    page.eval("tree(1, null)").unwrap();
    assert_eq!(page.eval("document.getElementById('i0-name').value").unwrap(), "Bo");
    assert_eq!(
        page.eval("sent().slice(128)").unwrap(),
        json!([{ "event": "text_changed", "target": "name", "value": "Bo" }]),
        "sent when there was room"
    );
    assert_eq!(page.eval("document.getElementById('i0-agree').checked").unwrap(), true);
    page.eval("tree(2, null)").unwrap();
    assert_eq!(
        page.eval("sent().slice(129)").unwrap(),
        json!([{ "event": "toggled", "target": "agree", "on": true }]),
        "the tick after it"
    );
}

/// The HTTP service of a WebAssembly subtree, but that the page is asked
/// from outside it.
struct Bridge(Page);

#[async_trait::async_trait]
impl HttpService for Bridge {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let asked = rustnative_web::wasm::fetch(&request);
        let answer = self
            .0
            .eval(&format!("import('/rn.js').then((rn) => rn.serviceRequest({asked}))"))
            .map_err(|error| ServiceError::new(error.to_string()))?;
        rustnative_web::wasm::fetched(&request, &answer)
    }
}

struct Bridged {
    services: Services,
    origin: String,
}

impl ServiceHost for Bridged {
    fn services(&self) -> Services {
        self.services.clone()
    }

    fn http_origin(&self) -> Option<String> {
        Some(self.origin.clone())
    }

    fn http_redirects_hidden(&self) -> Option<&'static str> {
        Some("a browser's `fetch` answers one with an opaque response that names no `Location`")
    }
}

// U37 I2, L3-F28: only native hosts ran the suite against their real client.
#[test]
fn the_client_keeps_the_conformance_suites_http_promises() {
    let test = "the_client_keeps_the_conformance_suites_http_promises";
    let Some(site) = Site::start(test) else { return };
    let echo = Response::ok("text/plain", "hello").header("x-conformance", "yes");
    let moved = Response { status: 302, ..Response::ok("text/plain", "") };
    site.server.set("/conformance/echo", echo);
    site.server.set("/conformance/moved", moved.header("location", "/conformance/echo"));
    site.server.set("/", Response::ok("text/html", "<!doctype html><title>t</title>"));
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/")).unwrap();
    let services = Services::default().with_http(Arc::new(Bridge(page)));
    assert_eq!(http(&Bridged { services, origin: site.server.origin() }), Outcome::Passed);
}

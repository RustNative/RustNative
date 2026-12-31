//! The shipped runtime in a real browser, over islands written by hand:
//! which events a person's actions become, what history, prefetching and
//! kept state do across pages, and what a failure or a lost session leaves.

#![allow(clippy::unwrap_used, reason = "a failed step in an integration test is the test failing")]

use std::sync::Arc;

use rustnative_conformance::services::{
    HTTP_REQUESTS, Outcome, ServiceHost, clipboard, http, http_answer, storage,
};
use rustnative_core::{
    ClipboardService, HttpRequest, HttpResponse, HttpService, ServiceError, Services,
    StorageService,
};
use rustnative_web::css::{BASE_CSS, LAYER_ORDER};
use rustnative_web::wasm;
use rustnative_web_testing::{
    Browser, Page, Response, StaticServer, WAIT, browser_with_or_skip, find_browser,
};
use serde_json::{Value, json};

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

/// An island whose button does what the page's `act` says, with its effects,
/// and that notes each message in `told` and lets the page's `hear` answer it.
const ACT_MODULE: &str = r#"export default (rn) => ({
  name: "act", shape: "a",
  init(state, fx) { globalThis.begin?.(fx); },
  update(state, event, fx) { if (event.type === "Click") act(fx); },
  message(state, message, fx) { (globalThis.told ??= []).push(message); globalThis.hear?.(fx, message); },
  view: () => rn.button("act", "Act"),
});"#;

/// An island that shows a button, a link and a label, and records the events it gets.
const PRESSED: &str = r#"export default (rn) => ({
  name: "pressed", shape: "a", message: null, init: null,
  update(state, event) { (globalThis.events ??= []).push(event); },
  view: () => rn.column("root", [rn.button("send", "Send"), rn.control("more", { Link: { text: "More" } }), rn.label("bar", "Bar")]),
});"#;

struct Site {
    server: StaticServer,
    browser: Browser,
}

impl Site {
    fn start(test: &str) -> Option<Self> {
        Self::start_with(test, &[])
    }

    /// [`Self::start`] for a test that needs `needs` of the browser.
    fn start_with(test: &str, needs: &[&str]) -> Option<Self> {
        let browser = browser_with_or_skip(test, needs)?;
        let server = StaticServer::start().unwrap();
        for (path, script) in [
            ("/rn.js", rustnative_web::runtime::RUNTIME_JS),
            ("/rn-live.js", rustnative_web::runtime::RUNTIME_LIVE_JS),
            ("/rn-wasm.js", rustnative_web::runtime::RUNTIME_WASM_JS),
            ("/log.js", LOG_MODULE),
            ("/act.js", ACT_MODULE),
        ] {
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
        self.server.set(path, Self::response(config, runtime, path, body, islands));
    }

    fn response(
        config: &Value,
        runtime: &str,
        path: &str,
        body: &str,
        islands: &[Value],
    ) -> Response {
        let roots: Vec<String> =
            (0..islands.len()).map(|index| format!("<div data-rn-i=\"{index}\"></div>")).collect();
        let roots = roots.concat();
        let data = json!({ "config": config, "islands": islands });
        let build = config["version"].as_str().unwrap();
        // As a server names it.
        let live = islands.iter().any(|island| island["kind"] == "live").then(|| {
            let part = runtime.replacen("/rn.", "/rn-live.", 1);
            format!("<script type=\"module\" async src=\"{part}\"></script>")
        });
        let live = live.unwrap_or_default();
        let html = format!(
            "<!doctype html><html lang=\"en\" data-rn-build=\"{build}\"><head><meta charset=\"utf-8\"><title>{path}</title>\
             <link rel=\"icon\" href=\"data:,\"></head><body>{body}{roots}\
             <script type=\"application/json\" id=\"rn-data\">{data}</script>\
             {live}<script type=\"module\" src=\"{runtime}\"></script></body></html>"
        );
        Response::ok("text/html; charset=utf-8", html).header("x-rn-offline", "keep")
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

/// An island of [`ACT_MODULE`].
fn act(index: usize) -> Value {
    json!({ "i": index, "kind": "client", "name": "act", "m": "/act.js", "fresh": true, "s": {} })
}

/// What the first island was told, once that is `count` messages.
fn told(page: &Page, count: usize) -> Value {
    page.wait_until(&format!("globalThis.told?.length === {count}"), WAIT).unwrap();
    page.eval("told").unwrap()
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

// Found with `repeated` (second pass over the hosts, 7): a browser presses a
// button again with each repeat of an Enter that is held down.
#[test]
fn a_held_enter_or_space_presses_once_in_a_browser() {
    let Some(site) = Site::start_with(
        "a_held_enter_or_space_presses_once_in_a_browser",
        // A WebDriver server is given each press whole: it holds no key.
        &["Input.dispatchKeyEvent with autoRepeat"],
    ) else {
        return;
    };
    site.server.set("/pressed.js", Response::ok("text/javascript", PRESSED));
    let island = json!({
        "i": 0, "kind": "client", "name": "pressed", "m": "/pressed.js", "fresh": true, "s": {},
    });
    site.page("/", "", &[island]);
    let page = site.open("/");
    // The label as the runtime shows a part of a drawing that can be pressed.
    page.eval(
        "Object.entries({ tabindex: 0, 'data-element': 'chart~bar', 'data-actions': 'invoke' })\
         .forEach(([name, value]) => document.getElementById('i0-bar').setAttribute(name, value))",
    )
    .unwrap();
    let hold = |target: &str, enter: bool| {
        page.focus(target).unwrap();
        let (key, code, number, text) =
            if enter { ("Enter", "Enter", 13, "\r") } else { (" ", "Space", 32, " ") };
        let send = |kind: &str, repeats: bool| {
            let mut event = json!({
                "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": number,
                "autoRepeat": repeats,
            });
            if kind == "keyDown" {
                event["text"] = json!(text);
            }
            page.call("Input.dispatchKeyEvent", event).unwrap();
        };
        for repeats in [false, true, true, true] {
            send("keyDown", repeats);
        }
        send("keyUp", false);
        let heard = events(&page);
        let repeated: Vec<Value> =
            of_type(&heard, "KeyDown").iter().map(|event| event["repeated"].clone()).collect();
        let presses = ["Click", "AccessibilityAction"].map(|kind| of_type(&heard, kind).len());
        (presses, repeated)
    };
    let told = vec![json!(false), json!(true), json!(true), json!(true)];
    assert_eq!(hold("#i0-send", true), ([1, 0], told.clone()), "Enter at a button");
    assert_eq!(hold("#i0-send", false), ([1, 0], told.clone()), "Space at a button");
    assert_eq!(hold("#i0-more", true), ([1, 0], told), "Enter at a link");
    assert_eq!(hold("#i0-bar", true), ([0, 1], Vec::new()), "Enter in a drawing");
    assert_eq!(hold("#i0-bar", false), ([0, 1], Vec::new()), "Space in a drawing");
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

/// An island that shows a virtual list of items 20 long in a viewport of
/// 200, and what a page's script asks of it.
const LIST_MODULE: &str = r#"export default (rn) => ({
  name: "list", shape: "l", message: null, init: null,
  // While `late` is set the items asked for do not come.
  update(state, event) {
    if (event.type !== "VisibleRangeChanged") return;
    globalThis.asked = event.range;
    if (!globalThis.late) state.range = event.range;
  },
  view({ count, range, row, kept }) {
    const sized = (width, height) => ({ ...rn.layout(), width, height });
    const shown = Array.from({ length: range.last_exclusive - range.first }, (_, at) => range.first + at);
    const items = [...new Set([...shown, ...kept ?? []])].sort((a, b) => a - b).map((index) => {
      const item = rn.label(`item-${index}`, "", sized({ Fixed: 20 }, { Fixed: 20 }));
      item.a11y.focusable = kept?.includes(index) ?? false;
      item.index = index;
      return item;
    });
    const style = { item_count: count, extent: { Fixed: 20 }, overscan: 2, axis: row ? "Horizontal" : "Vertical" };
    const list = rn.virtualList("list", style, sized({ Fixed: 200 }, { Fixed: 200 }), items);
    if (row) { list.kind = "row"; list.layout.direction = "Rtl"; }
    list.col = { ...rn.containerStyle(), padding: { top: 0, end: 0, bottom: 0, start: 0 }, gap: 0, overflow: "Scroll" };
    return rn.column("root", [list]);
  },
});
globalThis.list = () => document.getElementById("i0-list");
globalThis.origin = () => Number(list().getAttribute("data-vlist").split(" ")[4] ?? 0);
// Rendered: a scroll event comes with the frame after the scroll.
globalThis.settled = async () => { for (let frame = 0; frame < 3; frame++) await new Promise(requestAnimationFrame); };
// The first item that shows, and how far from the viewport's start it is.
globalThis.shown = () => {
  const row = getComputedStyle(list()).direction === "rtl", view = list().getBoundingClientRect();
  for (const item of list().querySelectorAll("[data-index]")) {
    const at = item.getBoundingClientRect();
    const [start, end] = row ? [view.right - at.right, view.right - at.left] : [at.top - view.top, at.bottom - view.top];
    if (end > 0.5 && start < 200) return [Number(item.dataset.index), Math.round(start)];
  }
  return null;
};
"#;

/// Opens a page with a list of `count` items, realized from `first` on. Its
/// style sheet displays the list only in a window wider than 500.
fn long_list(site: &Site, count: u64, first: u64, row: bool) -> Page {
    list_that_keeps(site, count, first, row, &[])
}

/// [`long_list`], which keeps the items `kept`, which take the focus,
/// wherever it is scrolled.
fn list_that_keeps(site: &Site, count: u64, first: u64, row: bool, kept: &[u64]) -> Page {
    site.server.set("/list.js", Response::ok("text/javascript", LIST_MODULE));
    let range = json!({ "first": first, "last_exclusive": first + 14 });
    let island = json!({
        "i": 0, "kind": "client", "name": "list", "m": "/list.js", "fresh": true,
        "s": { "count": count, "range": range, "row": row, "kept": kept },
    });
    let narrow = "@media (max-width: 500px) { #i0-root { display: none !important; } }";
    let css = format!("{LAYER_ORDER}@layer rn-base{{{BASE_CSS}}}{narrow}");
    site.page("/list", &format!("<style>{css}</style><a id=\"go\" href=\"/q\">go</a>"), &[island]);
    site.page("/q", "<h1>Q</h1>", &[]);
    site.open("/list")
}

// L3-F43: a browser cuts an element at 2^25 pixels of the screen, and the
// items past that could not be scrolled to.
#[test]
fn every_item_of_a_list_longer_than_an_element_is_reached_by_scrolling() {
    let Some(mut site) = Site::start_with(
        "every_item_of_a_list_longer_than_an_element_is_reached_by_scrolling",
        &["--force-device-scale-factor"],
    ) else {
        return;
    };
    for scale in [1, 3, 4, 8] {
        // Not the emulated scale: elements stay as long under that.
        let scaled = format!("--force-device-scale-factor={scale}");
        site.browser =
            Browser::launch_with(&find_browser().unwrap(), &[&scaled, "--window-size=4000,3000"])
                .unwrap();
        let page = long_list(&site, 800_000, 0, false);
        let seen = page
            .eval(
                r#"(async () => {
  const seen = [];
  const scroll = async (to) => { list().scrollTop = to; await settled(); };
  await scroll(4000005);
  seen.push(shown());
  await scroll(list().scrollTop + 1000000);
  seen.push(shown());
  // To the end of what is held, until that is the list's own.
  for (let round = 0; round < 40 && !document.getElementById("i0-item-799999"); round++) await scroll(list().scrollHeight);
  await scroll(list().scrollHeight);
  seen.push(shown());
  await scroll(list().scrollTop - 1000);
  seen.push(shown());
  for (let round = 0; round < 40 && origin(); round++) await scroll(0);
  await scroll(0);
  seen.push(shown());
  return seen;
})()"#,
            )
            .unwrap();
        let expected = json!([[200_000, -5], [250_000, -5], [799_990, 0], [799_940, 0], [0, 0]]);
        assert_eq!(seen, expected, "at a scale of {scale}");
    }
}

// Found by U20c: an item kept realized far from the others lay against them,
// and the place of all of them was counted from it.
#[test]
fn an_item_kept_from_elsewhere_lies_where_it_is_and_is_scrolled_to_with_the_focus() {
    let Some(site) = Site::start(
        "an_item_kept_from_elsewhere_lies_where_it_is_and_is_scrolled_to_with_the_focus",
    ) else {
        return;
    };
    let lists = [(1_000, false), (200_000_000, false), (200_000_000, true)];
    // Safari scrolls to a focus once `focus` has returned, before the next frame
    // or after it (1 of 2 runs of 27.3, and in CI's 27.2, 31 December 2026):
    // `late` is after it, in every browser.
    for ((count, row), late) in lists.into_iter().flat_map(|list| [(list, false), (list, true)]) {
        let middle = count / 2;
        let page = list_that_keeps(&site, count, 0, row, &[0, middle, count - 1]);
        let seen = page
            .eval(&format!(
                r#"(async () => {{
  const seen = [shown()];
  const focus = async (index) => {{
    const held = document.getElementById(`i0-item-${{index}}`);
    held.focus({{ preventScroll: {late} }});
    if ({late}) {{
      await new Promise(requestAnimationFrame);
      held.scrollIntoView({{ block: "center", inline: "center" }});
    }}
    // The browser's own scroll, the list's, and the items it asks for.
    for (let round = 0; round < 4; round++) await settled();
    const view = list().getBoundingClientRect(), item = document.getElementById(`i0-item-${{index}}`).getBoundingClientRect();
    const right = getComputedStyle(list()).direction === "rtl";
    seen.push([document.activeElement.id, Math.round(right ? view.right - item.right : list().dataset.vlist.startsWith("row") ? item.left - view.left : item.top - view.top), list().querySelectorAll("[data-index]").length > 9]);
  }};
  await focus({last});
  await focus({middle});
  await focus(0);
  // One that has the focus back without a scroll moves nothing.
  const row = list().dataset.vlist.startsWith("row");
  document.activeElement.blur();
  list().scrollTo(row ? -3e6 : 0, row ? 0 : 3e6);
  for (let round = 0; round < 4; round++) await settled();
  const before = shown();
  document.getElementById("i0-item-0").focus({{ preventScroll: true }});
  for (let round = 0; round < 4; round++) await settled();
  seen.push([document.activeElement.id, before[0] > 900, `${{shown()}}` === `${{before}}`]);
  // The items around the focused one are asked for while others show.
  globalThis.late = true;
  document.getElementById("i0-item-{last}").focus();
  for (let round = 0; round < 4; round++) await settled();
  seen.push([asked.last_exclusive, asked.first <= {last} - 9]);
  return seen;
}})()"#,
                last = count - 1,
            ))
            .unwrap();
        let expected = json!([
            [0, 0],
            [format!("i0-item-{}", count - 1), 180, true],
            [
                format!("i0-item-{middle}"),
                if count == 1_000 { seen[2][1].clone() } else { json!(0) },
                true
            ],
            ["i0-item-0", 0, true],
            ["i0-item-0", true, true],
            [count, true],
        ]);
        assert_eq!(seen, expected, "{count} items, row {row}, late {late}");
        let at = seen[2][1].as_i64().unwrap_or(-1);
        assert!((0..=180).contains(&at), "the middle one is in sight, at {at}");
    }
}

// What a person does between a focus and the look for the browser's scroll to
// it: the next key's focus, a scroll of their own, or leaving. Each had the list
// jump to the row that had the focus before.
#[test]
fn what_comes_after_a_focus_on_an_item_kept_from_elsewhere_stands() {
    let Some(site) = Site::start("what_comes_after_a_focus_on_an_item_kept_from_elsewhere_stands")
    else {
        return;
    };
    // Where the list shows from then on, what has the focus, how many times the
    // list was sent elsewhere (an observer each), and the timers set.
    let shows = |first: i64, off: i64, id: &str, sent: u32, timers: u32| {
        json!([[first, off], id, sent, timers, 0])
    };
    let (last, near) = ("i0-item-199999999", "i0-item-30");
    for (then, expected) in [
        // The browser scrolled at once: gone on to with the next frame.
        ("to(199999999)", shows(199_999_990, 0, last, 3, 0)),
        // Another focus, before the look, before the later one, and one after
        // the other as a key is held.
        ("to(199999999); to(30)", shows(25, -10, near, 0, 1)),
        ("focus(199999999); await frame(); to(30)", shows(25, -10, near, 0, 1)),
        (
            "for (let key = 0; key < 40; key++) { to(199999999); to(30); if (key % 10 === 9) await frame(); }",
            shows(25, -10, near, 0, 40),
        ),
        // A scroll by hand, before each look, and nobody asked for another.
        ("focus(199999999); list().scrollTop += 300", shows(35, 0, last, 0, 1)),
        ("focus(199999999); await frame(); list().scrollTop += 300", shows(35, 0, last, 0, 1)),
        // The list goes.
        ("to(199999999); list().remove()", json!([null, "", 0, 1, 0])),
    ] {
        let page = list_that_keeps(&site, 200_000_000, 0, false, &[0, 30, 199_999_999]);
        let seen = page
            .eval(&format!(
                r#"(async () => {{
  const frame = () => new Promise(requestAnimationFrame);
  const rest = async () => {{ for (let round = 0; round < 4; round++) await settled(); }};
  list().scrollTop = 400;
  await rest();
  let sent = 0, timers = 0, errors = 0;
  const Observer = ResizeObserver, timer = setTimeout;
  globalThis.ResizeObserver = class extends Observer {{ constructor(told) {{ super(told); sent++; }} }};
  globalThis.setTimeout = (...given) => {{ timers++; return timer(...given); }};
  addEventListener("error", () => errors++);
  const item = (index) => document.getElementById(`i0-item-${{index}}`);
  const focus = (index) => item(index).focus({{ preventScroll: true }});
  const to = (index) => {{ focus(index); item(index).scrollIntoView({{ block: "center" }}); }};
  {then};
  await rest();
  return [list() && shown(), document.activeElement.id, sent, timers, errors];
}})()"#
            ))
            .unwrap();
        assert_eq!(seen, expected, "{then}");
    }
}

// The next page takes the place of this one once the server has answered: before
// the frame in which the list would go on to the row, or after it. Neither moves
// the next page, nor sends the list that is gone anywhere.
#[test]
fn a_page_left_after_a_focus_on_an_item_kept_from_elsewhere_moves_nothing() {
    let Some(site) = Site::start("a_page_left_after_a_focus_on_an_item_kept_from_elsewhere") else {
        return;
    };
    for before in [true, false] {
        let page = list_that_keeps(&site, 200_000_000, 0, false, &[0, 30, 199_999_999]);
        // Not `/q`, which the link to it may have had fetched already.
        site.page("/high", "<h1 style=\"height: 300vh\">High</h1>", &[]);
        let seen = page
            .eval(&format!(
                r#"(async () => {{
  const rest = async () => {{ for (let round = 0; round < 4; round++) await settled(); }};
  const {{ go }} = await import("/rn.js");
  list().scrollTop = 400;
  await rest();
  // The frames asked for by the focus, which come once the page is left.
  const frames = [], frame = requestAnimationFrame;
  if ({before}) globalThis.requestAnimationFrame = (then) => frames.push(then);
  const item = document.getElementById("i0-item-199999999");
  item.focus({{ preventScroll: true }});
  item.scrollIntoView({{ block: "center" }});
  globalThis.requestAnimationFrame = frame;
  if (!{before}) await rest();
  const went = shown()[0] === 199999990;
  await go("/high");
  await rest();
  let sent = 0, timers = 0, errors = 0;
  const Observer = ResizeObserver, timer = setTimeout;
  globalThis.ResizeObserver = class extends Observer {{ constructor(told) {{ super(told); sent++; }} }};
  globalThis.setTimeout = (...given) => {{ timers++; return timer(...given); }};
  addEventListener("error", () => errors++);
  for (const then of frames) then(performance.now());
  await rest();
  const high = document.documentElement.scrollHeight > 2 * innerHeight;
  return [frames.length, went, list(), high, document.activeElement.id, scrollY, sent, timers, errors];
}})()"#
            ))
            .unwrap();
        let looks = u32::from(before);
        assert_eq!(
            seen,
            json!([looks, !before, null, true, "", 0, 0, looks, 0]),
            "before: {before}"
        );
    }
}

// Review of U20c: an edge of what is held was read as the list's own, so a
// scroll before the items came threw the list to its other end.
#[test]
fn a_scroll_before_the_items_come_goes_on_from_where_the_list_was() {
    let Some(site) = Site::start("a_scroll_before_the_items_come_goes_on_from_where_the_list_was")
    else {
        return;
    };
    let page = long_list(&site, 200_000_000, 500_000, false);
    let seen = page
        .eval(
            r#"(async () => {
  const seen = [];
  // The event of a scroll to `offset` makes the island render once this
  // script returns; `then` scrolls on before that.
  const scrolled = async (offset, then) => {
    list().scrollTop = offset - origin();
    const before = origin();
    list().dispatchEvent(new Event("scroll"));
    const said = origin();
    then();
    await Promise.resolve();
    const found = `step ${seen.length + 1}: origin ${before}, ${said} after the event, now ${origin()}; scrollTop ${list().scrollTop}`;
    if (said !== before) throw new Error(`the items came before the script scrolled on, ${found}`);
    if (origin() === before) throw new Error(`the origin did not move, ${found}`);
    await settled();
    seen.push(shown());
  };
  const step = 2 ** 20;
  await scrolled(10 * step + 2000, () => { list().scrollTop += 300; });
  await scrolled(11 * step + 2000, () => { list().scrollTop = list().scrollHeight; });
  await scrolled(12 * step - 2000, () => { list().scrollTop -= 300; });
  await scrolled(11 * step - 2000, () => { list().scrollTop = 0; });
  return seen;
})()"#,
        )
        .unwrap();
    // With `step` as 2^20: 10 steps + 2300; the end of what was held from 9
    // steps on, 13 steps - 200; 12 steps - 2300; and the start of what was
    // held then, 10 steps.
    assert_eq!(seen, json!([[524_403, 0], [681_564, -8], [629_030, -12], [524_288, 0]]));
}

// Review of U20c: the browser puts back where the element stood, which
// counted from an origin the new page does not have.
#[test]
fn a_long_list_is_where_it_was_after_a_reload_and_after_going_back() {
    let Some(site) = Site::start("a_long_list_is_where_it_was_after_a_reload_and_after_going_back")
    else {
        return;
    };
    let page = long_list(&site, 200_000_000, 0, false);
    page.eval(
        r"(async () => {
  list().scrollTop = 4000005;
  await settled();
  list().scrollTop += 8000000 - 4000005 - 1000000;
  await settled();
  list().scrollTop = 8000005 - origin();
  await settled();
})()",
    )
    .unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([400_000, -5]));

    reload(&page);
    ready(&page);
    page.eval("settled()").unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([400_000, -5]), "reloaded");

    page.eval("document.getElementById('go').click()").unwrap();
    page.wait_until("document.querySelector('h1')?.textContent === 'Q'", WAIT).unwrap();
    page.back().unwrap();
    page.wait_until("document.getElementById('i0-list')", WAIT).unwrap();
    ready(&page);
    page.eval("settled()").unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([400_000, -5]), "gone back to");
}

// Review of U20c: a list with no box says it is scrolled to 0.
#[test]
fn a_long_list_rendered_while_it_is_not_displayed_is_where_it_was() {
    let Some(site) = Site::start("a_long_list_rendered_while_it_is_not_displayed_is_where_it_was")
    else {
        return;
    };
    let page = long_list(&site, 200_000_000, 500_000, false);
    let seen = page
        .eval(
            r#"(async () => {
  list().scrollTop = 10 * 2 ** 20 + 2000 - origin();
  list().dispatchEvent(new Event("scroll"));
  document.body.style.display = "none";
  await settled();
  const { first } = (await import("/rn.js")).visibleRange(list());
  document.body.style.display = "";
  list().dispatchEvent(new Event("scroll"));
  await settled();
  return [first, shown()];
})()"#,
        )
        .unwrap();
    assert_eq!(seen, json!([524_386, [524_388, 0]]));
}

// Review of U20c: a list that only the style sheet hid had no place, and so
// showed nothing, until it was scrolled.
#[test]
fn a_list_the_style_sheet_hides_is_where_it_was_once_it_is_displayed() {
    let Some(site) = Site::start_with(
        "a_list_the_style_sheet_hides_is_where_it_was_once_it_is_displayed",
        &["Emulation.setDeviceMetricsOverride"],
    ) else {
        return;
    };
    let wide = |page: &Page, width: u32| {
        let metrics =
            json!({ "width": width, "height": 600, "deviceScaleFactor": 1, "mobile": false });
        page.call("Emulation.setDeviceMetricsOverride", metrics).unwrap();
        page.eval("settled()").unwrap();
    };
    let boxes = "list().getClientRects().length";
    for (count, steps, first) in
        [(200_000_000, "[4000005, 7000000, 8000005]", 400_000), (100_000, "[1000005]", 50_000)]
    {
        let page = long_list(&site, count, 0, false);
        wide(&page, 800);
        let go = "(async () => { for (const to of STEPS) { list().scrollTop = to - origin(); await settled(); } })()";
        page.eval(&go.replace("STEPS", steps)).unwrap();
        assert_eq!(page.eval("shown()").unwrap(), json!([first, -5]));

        wide(&page, 400);
        reload(&page);
        ready(&page);
        page.eval("settled()").unwrap();
        assert_eq!(page.eval(boxes).unwrap(), json!(0), "hidden, of {count}");
        wide(&page, 800);
        assert_eq!(page.eval("shown()").unwrap(), json!([first, -5]), "reloaded, of {count}");
        // The items around it came too: ten show, with two beyond each edge.
        let held =
            "[...list().querySelectorAll('[data-index]')].map((item) => +item.dataset.index)";
        let around = format!("(() => {{ const held = {held}; return [held[0], held.at(-1)]; }})()");
        assert_eq!(page.eval(&around).unwrap(), json!([first - 2, first + 12]), "of {count}");
    }

    // One whose origin a render moves while it is hidden.
    let page = long_list(&site, 200_000_000, 500_000, false);
    wide(&page, 800);
    page.eval("list().scrollTop = 10 * 2 ** 20 + 2000 - origin(); list().dispatchEvent(new Event('scroll'))")
        .unwrap();
    wide(&page, 400);
    assert_eq!(page.eval(boxes).unwrap(), json!(0));
    wide(&page, 800);
    assert_eq!(page.eval("shown()").unwrap(), json!([524_388, 0]));
}

/// Reloads the page `page` shows; returns before its islands begin.
fn reload(page: &Page) {
    page.eval("globalThis.before = true").unwrap();
    page.call("Page.reload", json!({})).unwrap();
    page.wait_until("!globalThis.before", WAIT).unwrap();
}

// Review of U20c: lists were put back once the last island had begun, which
// threw back one that a person had scrolled while a module was loading.
#[test]
fn a_list_scrolled_while_another_island_loads_stays_where_it_is() {
    let Some(site) = Site::start("a_list_scrolled_while_another_island_loads_stays_where_it_is")
    else {
        return;
    };
    let slow = "await new Promise((done) => { globalThis.go = done; }); \
                export default (rn) => ({ name: 'slow', shape: 's', message: null, init: null, \
                update() {}, view: () => rn.label('s', 'slow') });";
    site.server.set("/slow.js", Response::ok("text/javascript", slow));
    site.server.set("/list.js", Response::ok("text/javascript", LIST_MODULE));
    let range = json!({ "first": 0, "last_exclusive": 14 });
    let state = json!({ "count": 100_000, "range": range, "row": false });
    let islands = [
        json!({ "i": 0, "kind": "client", "name": "list", "m": "/list.js", "fresh": true, "s": state }),
        json!({ "i": 1, "kind": "client", "name": "slow", "m": "/slow.js", "fresh": true, "s": {} }),
    ];
    site.page("/", &format!("<style>{LAYER_ORDER}@layer rn-base{{{BASE_CSS}}}</style>"), &islands);
    let begun = "document.querySelector('#i0-list [data-index]') && globalThis.go";
    let is_ready = "document.documentElement.hasAttribute('data-rn-ready')";
    let scrolled = |page: &Page, to: u32| {
        page.eval(&format!("(async () => {{ list().scrollTop = {to}; await settled(); }})()"))
            .unwrap();
    };
    for left in [0, 20_000] {
        let page = site.browser.page().unwrap();
        page.goto(&site.server.url("/")).unwrap();
        page.wait_until(begun, WAIT).unwrap();
        page.eval("go()").unwrap();
        ready(&page);
        scrolled(&page, left);
        reload(&page);
        page.wait_until(begun, WAIT).unwrap();
        // Put back as its own island began, not with the last one.
        page.eval("settled()").unwrap();
        assert_eq!(page.eval("shown()").unwrap(), json!([left / 20, 0]), "left at {left}");
        scrolled(&page, 6000);
        assert_eq!(page.eval(is_ready).unwrap(), json!(false), "the other one is loading");
        page.eval("go()").unwrap();
        ready(&page);
        page.eval("settled()").unwrap();
        assert_eq!(page.eval("shown()").unwrap(), json!([300, 0]), "left at {left}");
    }
}

// Review of U20c: the same of one the server rendered, scrolled before its
// own island begins, be it on the server's elements or on new ones.
#[test]
fn a_list_scrolled_before_its_own_island_begins_stays_where_it_is() {
    let Some(site) = Site::start("a_list_scrolled_before_its_own_island_begins_stays_where_it_is")
    else {
        return;
    };
    let late = "await new Promise((done) => { globalThis.go = done; });";
    // With a text in each item: markup has no empty one.
    let module = LIST_MODULE.replace(r#", "", sized"#, r#", "-", sized"#);
    assert_ne!(module, LIST_MODULE);
    site.server.set("/list.js", Response::ok("text/javascript", format!("{late}{module}")));
    let range = json!({ "first": 0, "last_exclusive": 14 });
    let island = json!({
        "i": 0, "kind": "client", "name": "list", "m": "/list.js", "fresh": true,
        "s": { "count": 100_000, "range": range, "row": false },
    });
    let style = format!("<style>{LAYER_ORDER}@layer rn-base{{{BASE_CSS}}}</style>");
    site.page("/", &style, std::slice::from_ref(&island));
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/")).unwrap();
    page.wait_until("globalThis.go", WAIT).unwrap();
    page.eval("go()").unwrap();
    ready(&page);
    // What the server would have rendered.
    let markup = page.eval("document.querySelector('[data-rn-i]').outerHTML").unwrap();
    let rules = page
        .eval(
            r"[...document.adoptedStyleSheets].flatMap((sheet) => [...sheet.cssRules])
  .map((rule) => rule.cssText).join('')",
        )
        .unwrap();
    let mut attached = island.clone();
    attached["fresh"] = json!(false);
    attached["persist"] = json!(true);
    let data = json!({ "config": { "version": "v1" }, "islands": [attached] });
    let html = format!(
        "<!doctype html><html lang=\"en\" data-rn-build=\"v1\"><head><meta charset=\"utf-8\">\
         <title>served</title><link rel=\"icon\" href=\"data:,\"></head><body>{style}<style>{}</style>\
         {}\
         <script type=\"application/json\" id=\"rn-data\">{data}</script>\
         <script type=\"module\" src=\"/rn.js\"></script></body></html>",
        rules.as_str().unwrap(),
        markup.as_str().unwrap()
    );
    // The same, whose runtime loads late.
    let head = format!("<script>{}</script></head>", rustnative_web::page::NOTE_SCROLLING);
    let early = html.replacen("</head>", &head, 1).replace(
        "<script type=\"module\" src=\"/rn.js\"></script>",
        "<script type=\"module\">await new Promise((done) => { globalThis.load = done; }); import('/rn.js');</script>",
    );
    assert!(early.contains("globalThis.load"), "{early}");
    site.server.set("/early", Response::ok("text/html; charset=utf-8", early));
    site.server.set("/served", Response::ok("text/html; charset=utf-8", html));

    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/served")).unwrap();
    let scroll = |page: &Page, to: u32| {
        page.wait_until("globalThis.go", WAIT).unwrap();
        page.eval(&format!("document.getElementById('i0-list').scrollTop = {to}")).unwrap();
        page.eval("globalThis.served = document.getElementById('i0-list'); go()").unwrap();
        ready(page);
        page.eval("settled()").unwrap();
    };
    // Nothing is kept: the server's element, and its items are asked for.
    scroll(&page, 6000);
    assert_eq!(page.eval("[shown(), served === list()]").unwrap(), json!([[300, 0], true]));
    // Its state is, with other items than the server's: a new element.
    reload(&page);
    scroll(&page, 9000);
    assert_eq!(page.eval("[shown(), served === list()]").unwrap(), json!([[450, 0], false]));
    // Nobody scrolls: where the page was left.
    reload(&page);
    page.wait_until("globalThis.go", WAIT).unwrap();
    page.eval("go()").unwrap();
    ready(&page);
    page.eval("settled()").unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([450, 0]));
    // Somebody does, and goes back to its start.
    reload(&page);
    page.wait_until("globalThis.go", WAIT).unwrap();
    page.eval(
        r"(async () => {
  for (const to of [300, 0]) {
    document.getElementById('i0-list').scrollTop = to;
    for (let frame = 0; frame < 3; frame++) await new Promise(requestAnimationFrame);
  }
  go();
})()",
    )
    .unwrap();
    ready(&page);
    page.eval("settled()").unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([0, 0]));

    // The runtime itself comes after the scrolls: it is told of them.
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/early")).unwrap();
    for (scrolls, shown) in [
        ("[9000]", json!([450, 0])),
        // Nobody scrolls: where the page was left.
        ("[]", json!([450, 0])),
        // Somebody does, and goes back to its start.
        ("[300, 0]", json!([0, 0])),
    ] {
        page.wait_until("globalThis.load", WAIT).unwrap();
        page.eval(&format!(
            r"(async () => {{
  for (const to of {scrolls}) {{
    document.getElementById('i0-list').scrollTop = to;
    for (let frame = 0; frame < 3; frame++) await new Promise(requestAnimationFrame);
  }}
  load();
}})()"
        ))
        .unwrap();
        page.wait_until("globalThis.go", WAIT).unwrap();
        page.eval("go()").unwrap();
        ready(&page);
        page.eval("settled()").unwrap();
        assert_eq!(page.eval("shown()").unwrap(), shown, "{scrolls}");
        reload(&page);
    }

    // One that the style sheet stops from scrolling after that is put at its
    // start, be it before the runtime loads or later, and is there when it
    // scrolls again.
    for before in [true, false] {
        let page = site.browser.page().unwrap();
        page.goto(&site.server.url("/early")).unwrap();
        page.wait_until("globalThis.load", WAIT).unwrap();
        // The runtime goes on with this map.
        page.eval("globalThis.noted = rnScrolled; null").unwrap();
        let stop = "globalThis.stop = document.createElement('style'); \
                    stop.textContent = '#i0-list { overflow: hidden }'; document.head.append(stop); \
                    dispatchEvent(new Event('resize'));";
        let (early, late) = if before { (stop, "") } else { ("", stop) };
        page.eval(&format!(
            r"(async () => {{
  document.getElementById('i0-list').scrollTop = 6000;
  for (let frame = 0; frame < 3; frame++) await new Promise(requestAnimationFrame);
  {early}
  load();
}})()"
        ))
        .unwrap();
        page.wait_until("globalThis.go", WAIT).unwrap();
        page.eval("go()").unwrap();
        ready(&page);
        page.eval("settled()").unwrap();
        page.eval(&format!("(async () => {{ {late} await settled(); }})()")).unwrap();
        let at = || page.eval("[shown()[0], Math.round(list().scrollTop)]").unwrap();
        assert_eq!(at(), json!([0, 0]), "stopped before the runtime loads: {before}");
        page.eval(
            "(async () => { stop.remove(); dispatchEvent(new Event('resize')); await settled(); })()",
        )
        .unwrap();
        assert_eq!(at(), json!([0, 0]), "scrolls again, stopped before: {before}");
        // What scrolled and is gone is not kept: the last one goes with the
        // next that scrolls.
        let kept = page
            .eval(
                r"(async () => {
  for (let left = 20; left > 0; left--) {
    const box = document.createElement('div');
    box.style.cssText = 'height: 50px; overflow-y: auto';
    box.innerHTML = '<div style=\'height: 500px\'></div>';
    document.body.append(box);
    box.scrollTop = 100;
    await settled();
    box.remove();
  }
  return [...noted.keys()].filter((box) => !box.isConnected).length;
})()",
            )
            .unwrap();
        assert_eq!(kept, 1);
    }
}

// Review of U20c: the place was given back by an observer, which comes after
// a frame's callbacks and, for the items, a frame late: the list showed its
// start twice, and a step of the wheel made there was thrown away.
#[test]
fn a_list_is_nowhere_else_before_it_is_put_back() {
    let Some(site) = Site::start_with(
        "a_list_is_nowhere_else_before_it_is_put_back",
        &["Emulation.setDeviceMetricsOverride", "Page.addScriptToEvaluateOnNewDocument"],
    ) else {
        return;
    };
    // A frame's callback sees what the one before showed. `null`: no item of
    // those that are there.
    let watch = r"globalThis.frames = [];
let had = false;
const look = () => {
  const list = document.getElementById('i0-list');
  const has = Boolean(list?.getClientRects().length && globalThis.shown);
  if (has && had) frames.push(shown()?.[0] ?? null);
  else if (has && globalThis.step) list.scrollTop += step;
  had = has;
  requestAnimationFrame(look);
};
requestAnimationFrame(look);";
    let wide = |page: &Page, width: u32| {
        let metrics =
            json!({ "width": width, "height": 600, "deviceScaleFactor": 1, "mobile": false });
        page.call("Emulation.setDeviceMetricsOverride", metrics).unwrap();
    };
    // Every frame that had the list: of `first`, but for one that waited for
    // its items.
    let seen_only = |page: &Page, first: u32, what: &str| {
        page.wait_until("frames.length > 6", WAIT).unwrap();
        let frames = page.eval("frames").unwrap();
        let frames = frames.as_array().unwrap();
        let empty = usize::from(frames[0].is_null());
        assert!(frames[empty..].iter().all(|frame| *frame == json!(first)), "{what}: {frames:?}");
    };
    for (count, steps, first) in
        [(100_000, "[20000]", 1000), (200_000_000, "[4000000, 7000000, 8000000]", 400_000)]
    {
        let page = long_list(&site, count, 0, false);
        wide(&page, 800);
        let go = "(async () => { for (const to of STEPS) { list().scrollTop = to - origin(); await settled(); } })()";
        page.eval(&go.replace("STEPS", steps)).unwrap();
        page.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": watch })).unwrap();
        reload(&page);
        ready(&page);
        seen_only(&page, first, "reloaded");

        // One the style sheet hides until later.
        wide(&page, 400);
        reload(&page);
        ready(&page);
        page.eval("settled()").unwrap();
        assert_eq!(page.eval("frames.length").unwrap(), json!(0), "hidden");
        wide(&page, 800);
        seen_only(&page, first, "displayed");

        // Scrolled on in the first frame that has it.
        page.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": "globalThis.step = 300;" }),
        )
        .unwrap();
        reload(&page);
        ready(&page);
        page.wait_until("frames.length > 6", WAIT).unwrap();
        assert_eq!(page.eval("shown()").unwrap(), json!([first + 15, 0]), "scrolled at once");
    }
}

// Review of U20c: what a page was left with was forgotten when it was left
// again before the island it belongs to had begun.
#[test]
fn a_page_left_before_its_island_began_keeps_what_it_was_left_with() {
    let Some(mut site) = Site::start_with(
        "a_page_left_before_its_island_began_keeps_what_it_was_left_with",
        &["--disable-features"],
    ) else {
        return;
    };
    // A page gone back to is loaded again, not kept as it was.
    let again = "--disable-features=BackForwardCache";
    site.browser = Browser::launch_with(&find_browser().unwrap(), &[again]).unwrap();
    // The island counts what it is told, and shows it.
    let mut module = LIST_MODULE.to_owned();
    for (old, new) in [
        (
            "state.range = event.range;",
            "{ state.range = event.range; state.told = (state.told ?? 0) + 1; }",
        ),
        ("view({ count, range, row, kept })", "view({ count, range, row, kept, told = 0 })"),
        ("[list])", "[list, rn.label('told', String(told))])"),
    ] {
        assert!(module.contains(old), "the list's module has no {old}");
        module = module.replace(old, new);
    }
    let late = "if (sessionStorage.late) await new Promise((done) => { globalThis.go = done; });";
    site.server.set("/list.js", Response::ok("text/javascript", format!("{late}{module}")));
    let range = json!({ "first": 0, "last_exclusive": 14 });
    let island = json!({
        "i": 0, "kind": "client", "name": "list", "m": "/list.js", "fresh": true,
        "s": { "count": 100_000, "range": range, "row": false },
    });
    let style = format!("<style>{LAYER_ORDER}@layer rn-base{{{BASE_CSS}}}</style>");
    site.page("/", &style, &[island]);
    site.server.set("/away", Response::ok("text/html; charset=utf-8", "<h1>away</h1>".to_owned()));
    let page = site.open("/");
    let left = "(async () => { list().scrollTop = 20000; await settled(); sessionStorage.late = 1;                 return document.getElementById('i0-told').textContent; })()";
    let told = page.eval(left).unwrap();
    assert_ne!(told, json!("0"));
    let waits = "document.getElementById('rn-data') && globalThis.go && !globalThis.before";
    // Reloaded twice: its lists' places.
    for _ in 0..2 {
        reload(&page);
        page.wait_until(waits, WAIT).unwrap();
    }
    page.eval("go()").unwrap();
    ready(&page);
    page.eval("settled()").unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([1000, 0]), "reloaded");

    // Left for another document and returned to twice: its state too.
    let on = "(async () => { for (const to of [1000, 2000, 3000, 20000]) { list().scrollTop = to; \
              await settled(); } return Number(document.getElementById('i0-told').textContent); })()";
    let told = page.eval(on).unwrap().as_u64().unwrap();
    assert!(told > 3, "{told}");
    for _ in 0..2 {
        page.eval("globalThis.before = true").unwrap();
        page.goto(&site.server.url("/away")).unwrap();
        page.back().unwrap();
        page.wait_until(waits, WAIT).unwrap();
    }
    page.eval("go()").unwrap();
    ready(&page);
    page.eval("settled()").unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([1000, 0]), "returned to");
    let now = page.eval("Number(document.getElementById('i0-told').textContent)").unwrap();
    assert!(now.as_u64().unwrap() >= told, "{now} after {told}");
}

// Review of U20c: the place of a list in a custom element was kept and never
// given back.
#[test]
fn a_list_in_a_custom_element_goes_back_to_where_it_was() {
    let Some(site) = Site::start("a_list_in_a_custom_element_goes_back_to_where_it_was") else {
        return;
    };
    site.server.set("/list.js", Response::ok("text/javascript", LIST_MODULE));
    let style = format!("<style>{LAYER_ORDER}@layer rn-base{{{BASE_CSS}}}</style>");
    let define = "<script type=\"module\">import { defineElement } from '/rn.js';
import make from '/list.js';
await defineElement('x-list', make, { count: 100000, range: { first: 0, last_exclusive: 14 }, row: false });
</script>";
    let body =
        format!("{style}<a id=\"go\" href=\"/q\">go</a><x-list></x-list><x-list></x-list>{define}");
    site.page("/", &body, &[]);
    site.page("/q", "<h1>Q</h1>", &[]);
    let page = site.open("/");
    let lists = "[...document.querySelectorAll('x-list [data-vlist]')]";
    let come = format!(
        "{lists}.length === 2 && {lists}.every((list) => list.querySelector('[data-index]'))"
    );
    let places = format!(
        "(async () => {{ await settled(); return {lists}.map((list) => list.scrollTop); }})()"
    );
    page.wait_until(&come, WAIT).unwrap();
    page.eval(&format!("(async () => {{ [20000, 40000].forEach((to, at) => {{ {lists}[at].scrollTop = to; }}); await settled(); }})()"))
        .unwrap();

    reload(&page);
    page.wait_until(&come, WAIT).unwrap();
    assert_eq!(page.eval(&places).unwrap(), json!([20_000, 40_000]), "reloaded");

    for round in 0..2 {
        page.eval("document.getElementById('go').click()").unwrap();
        page.wait_until("document.querySelector('h1')?.textContent === 'Q'", WAIT).unwrap();
        page.back().unwrap();
        page.wait_until(&come, WAIT).unwrap();
        assert_eq!(page.eval(&places).unwrap(), json!([20_000, 40_000]), "gone back {round}");
    }

    // One taken out and put in again is called what it was: the page is left
    // with its place under a name it has the next time.
    page.eval(&format!(
        "(async () => {{ const [element] = document.querySelectorAll('x-list'); element.remove(); await settled(); \
         document.body.append(element); await settled(); {lists}[1].scrollTop = 6000; await settled(); }})()"
    ))
    .unwrap();
    reload(&page);
    page.wait_until(&come, WAIT).unwrap();
    assert_eq!(page.eval(&places).unwrap(), json!([6000, 40_000]), "put in again");
}

// Review of U20c: an observer that has the list render resizes what it and
// others observe, too late for this frame, which the browser tells `window`.
#[test]
fn a_long_list_put_back_raises_no_error() {
    let Some(site) = Site::start_with(
        "a_long_list_put_back_raises_no_error",
        &["Emulation.setDeviceMetricsOverride", "Page.addScriptToEvaluateOnNewDocument"],
    ) else {
        return;
    };
    let page = long_list(&site, 200_000_000, 0, false);
    page.eval(
        r"(async () => {
  // No further at once than what is held reaches.
  for (let to = 0; to < 20001400;) {
    to = Math.min(to + 2000000, 20001400);
    list().scrollTop = to - origin();
    await settled();
  }
})()",
    )
    .unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([1_000_070, 0]));
    let listen =
        "globalThis.errors = []; addEventListener('error', (e) => errors.push(e.message));";
    page.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": listen })).unwrap();
    reload(&page);
    ready(&page);
    page.eval("settled()").unwrap();
    assert_eq!(page.eval("shown()").unwrap(), json!([1_000_070, 0]));
    assert_eq!(page.eval("errors").unwrap(), json!([]));
    // Nor one that the style sheet displays later, which only the observer
    // hears of.
    let wide = |width: u32| {
        let metrics =
            json!({ "width": width, "height": 600, "deviceScaleFactor": 1, "mobile": false });
        page.call("Emulation.setDeviceMetricsOverride", metrics).unwrap();
        page.eval("settled()").unwrap();
    };
    wide(400);
    reload(&page);
    ready(&page);
    page.eval("settled()").unwrap();
    assert_eq!(page.eval("list().getClientRects().length").unwrap(), json!(0));
    wide(800);
    assert_eq!(page.eval("shown()").unwrap(), json!([1_000_070, 0]));
    assert_eq!(page.eval("errors").unwrap(), json!([]));
}

// Review of U20c: at 0 the sign of `scrollLeft` does not say which way it
// runs.
#[test]
fn a_right_to_left_list_goes_back_from_the_start_of_what_is_held() {
    let Some(site) = Site::start("a_right_to_left_list_goes_back_from_the_start_of_what_is_held")
    else {
        return;
    };
    let page = long_list(&site, 200_000_000, 500_000, true);
    let seen = page
        .eval(
            r"(async () => {
  list().scrollLeft = -2000;
  await settled();
  const before = origin();
  list().scrollLeft = 0;
  await settled();
  return [origin() < before, shown()];
})()",
        )
        .unwrap();
    // The place it counted from: 7 * 2^20.
    assert_eq!(seen, json!([true, [367_001, -12]]));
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
    page.back().unwrap();
    page.wait_until("location.pathname === '/p'", WAIT).unwrap();
    shows("P");
    page.wait_until("document.getElementById('i0-count')?.textContent === '1'", WAIT).unwrap();
    // To the entry before the fragment: the same page, not fetched again.
    page.eval("document.body.dataset.same = 'yes'").unwrap();
    page.back().unwrap();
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

/// Holds back the timers that end a page fetched ahead: `elapse(millis)` runs
/// those that are due that long after they were set. No others, whatever their
/// delay, since a driver may keep its own in the page: Safari's keeps the time
/// limit of each script there, which is half a minute too by WebDriver's
/// default.
const HELD_TIMERS: &str = "(() => {
  const real = window.setTimeout.bind(window);
  let held = [];
  window.setTimeout = (run, delay = 0, ...given) => (/\\bprefetched\\b/.test(run) ? -held.push([run, delay]) : real(run, delay, ...given));
  window.elapse = (millis) => {
    const due = held.filter(([, delay]) => delay <= millis);
    held = held.filter(([, delay]) => delay > millis);
    for (const [run] of due) run();
  };
})();";

// L7-F16: a page fetched ahead is shown for half a minute; after it the
// server is asked again.
#[test]
fn a_page_fetched_ahead_is_not_shown_once_half_a_minute_is_over() {
    let Some(site) = Site::start("a_page_fetched_ahead_is_not_shown_once_half_a_minute_is_over")
    else {
        return;
    };
    // With a time limit in the page, as Safari's driver keeps one.
    let page = format!(
        "<script>{HELD_TIMERS} setTimeout(() => {{ globalThis.stopped = true; }}, 30000);</script>\
         <h1>P</h1><a href=\"/q\">go</a>"
    );
    site.page("/p", &page, &[]);
    let shown_after = |millis: u32| {
        site.page("/q", "<h1>old</h1>", &[]);
        let page = site.open("/p");
        let fetched = "performance.getEntriesByType('resource').some((it) => it.name.endsWith('/q') && it.responseEnd > 0)";
        page.wait_until(fetched, WAIT).unwrap();
        site.page("/q", "<h1>new</h1>", &[]);
        page.eval(&format!("elapse({millis})")).unwrap();
        assert_eq!(page.eval("globalThis.stopped").unwrap(), Value::Null, "the driver's own");
        page.eval("import('/rn.js').then((rn) => rn.go('/q'))").unwrap();
        page.eval("document.querySelector('h1').textContent").unwrap()
    };
    assert_eq!(shown_after(29_999), "old");
    assert_eq!(shown_after(30_000), "new");
}

/// Moves the pointer onto `link`, and waits for the page it names to be
/// fetched ahead for the `time`th time.
fn fetched_ahead(page: &Page, link: &str, time: usize) {
    page.eval(&format!(
        "document.getElementById('{link}').dispatchEvent(new Event('pointerover', {{ bubbles: true }}))"
    ))
    .unwrap();
    page.wait_until(
        &format!(
            "performance.getEntriesByType('resource').filter((it) => it.name.endsWith('/{link}') && it.responseEnd > 0).length === {time}"
        ),
        WAIT,
    )
    .unwrap();
}

/// What the page at `path` is called, once `page` has gone there.
fn gone_to(page: &Page, path: &str) -> Value {
    page.eval(&format!("import('/rn.js').then((rn) => rn.go('{path}'))")).unwrap();
    page.eval("document.querySelector('h1').textContent").unwrap()
}

// Web review, 2: a person who adds to a cart and follows the link to it was
// shown the cart from before, for half a minute.
#[test]
fn a_page_fetched_ahead_is_not_shown_after_a_write() {
    let Some(site) = Site::start("a_page_fetched_ahead_is_not_shown_after_a_write") else {
        return;
    };
    let answer = Response::ok("application/json", "1");
    site.server.set("/_fn/add", answer.clone());
    site.server.set("/add", answer);
    let cart = |is: &str| site.page("/cart", &format!("<h1>{is}</h1>"), &[]);
    let open = |effect: &str| {
        cart("old");
        let script = format!("<script>act = (fx) => fx.{effect}</script>");
        site.page("/", &format!("<a id=\"cart\" href=\"/cart\">go</a>{script}"), &[act(0)]);
        let page = site.open("/");
        fetched_ahead(&page, "cart", 1);
        page
    };
    let done = |effect: &str| {
        let page = open(effect);
        cart("new");
        click(&page, "act");
        told(&page, 1);
        gone_to(&page, "/cart")
    };
    assert_eq!(done("httpGet('/add', (it) => it)"), "old", "what only reads leaves it");
    let writes = ["call('add', 1, (it) => it)", "httpPost('/add', '1', (it) => it)"];
    // The server has it, and its answer is yet to come.
    let hold = "const real = fetch; fetch = async (url, init) => { \
                  const answer = await real(url, init); \
                  if (init.method === 'POST') await new Promise((go) => { globalThis.arrive = go; }); \
                  return answer; }; null";
    for effect in writes {
        assert_eq!(done(effect), "new", "{effect}");

        let page = open(effect);
        page.eval(hold).unwrap();
        cart("new");
        click(&page, "act");
        page.wait_until("globalThis.arrive", WAIT).unwrap();
        assert_eq!(gone_to(&page, "/cart"), "new", "{effect}, before its answer");

        let page = open(effect);
        page.eval(hold).unwrap();
        click(&page, "act");
        page.wait_until("globalThis.arrive", WAIT).unwrap();
        fetched_ahead(&page, "cart", 2);
        cart("new");
        page.eval("arrive()").unwrap();
        told(&page, 1);
        assert_eq!(gone_to(&page, "/cart"), "new", "{effect}, fetched while it was under way");
    }
}

// The same, of what a live part does on the server.
#[test]
fn a_page_fetched_ahead_is_not_shown_after_a_live_event() {
    let Some(site) = Site::start("a_page_fetched_ahead_is_not_shown_after_a_live_event") else {
        return;
    };
    let cart = |is: &str| site.page("/cart", &format!("<h1>{is}</h1>"), &[]);
    let open = || {
        cart("old");
        let page = live(&site);
        page.eval(
            "welcome('one'); tree(0, null); \
             document.body.insertAdjacentHTML('beforeend', '<a id=\"cart\" href=\"/cart\">go</a>')",
        )
        .unwrap();
        fetched_ahead(&page, "cart", 1);
        page
    };
    let page = open();
    page.eval("tree(0, null)").unwrap();
    cart("new");
    assert_eq!(gone_to(&page, "/cart"), "old", "a frame alone leaves it");

    let page = open();
    click(&page, "pay");
    cart("new");
    assert_eq!(gone_to(&page, "/cart"), "new");

    let page = open();
    click(&page, "pay");
    fetched_ahead(&page, "cart", 2);
    cart("new");
    page.eval("tree(sockets.at(-1).sent.at(-1).sequence, null)").unwrap();
    assert_eq!(gone_to(&page, "/cart"), "new", "fetched before the server had done it");
}

// Web review, 13: the form said "Saving…" until the page was loaded again.
#[test]
fn a_call_whose_answer_breaks_off_is_answered_once_as_not_completed() {
    let Some(site) =
        Site::start("a_call_whose_answer_breaks_off_is_answered_once_as_not_completed")
    else {
        return;
    };
    // Its second chunk has no length: the head has arrived by then.
    let cut = Response::ok("application/json", "2\r\n[1\r\nnone\r\n")
        .header("transfer-encoding", "chunked");
    site.server.set("/_fn/cut", cut);
    site.server.set("/_fn/whole", Response::ok("application/json", "2"));
    site.page("/", "<script>act = (fx) => fx.call(asks, 1, (it) => it)</script>", &[act(0)]);
    let page = site.open("/");
    page.eval("globalThis.asks = 'cut'; document.getElementById('i0-act').click()").unwrap();
    assert!(told(&page, 1)[0]["Err"]["Transport"].is_string());
    page.eval("globalThis.asks = 'whole'; document.getElementById('i0-act').click()").unwrap();
    assert_eq!(told(&page, 2)[1], json!({ "Ok": 2 }), "and nothing between the two");
}

// Web review, 9: what followed it was neither done nor answered.
#[test]
fn an_effect_that_fails_takes_no_other_with_it() {
    let Some(site) = Site::start("an_effect_that_fails_takes_no_other_with_it") else { return };
    // As in Chrome on Android. The page keeps what it says itself: Safari's
    // driver tells nothing of a console.
    let refuses = "<script>
        said = [];
        console.error = (...words) => said.push(words.join(' '));
        globalThis.Notification = class { static permission = 'granted'; constructor() { throw new TypeError('Illegal constructor'); } };
        act = (fx) => { fx.notify('Saved', 'it is'); fx.store('kept', 7, (it) => it); };
      </script>";
    site.page("/", refuses, &[act(0)]);
    let page = site.open("/");
    click(&page, "act");
    assert_eq!(told(&page, 1), json!([{ "Ok": null }]));
    assert_eq!(page.eval("localStorage.kept").unwrap(), "7");
    let said = page.eval("said.join()").unwrap();
    assert!(said.as_str().unwrap().contains("the effect notify failed"), "{said:?}");
}

// Web review, 9: there a page may make no notification itself.
#[test]
fn a_notification_on_android_is_the_service_workers() {
    let Some(site) = Site::start("a_notification_on_android_is_the_service_workers") else {
        return;
    };
    let android = "<script>
        globalThis.Notification = class { static permission = 'granted'; constructor() { throw new TypeError('Illegal constructor'); } };
        const registration = { addEventListener() {}, async showNotification(...given) { globalThis.shown = given; } };
        const worker = { register: async () => registration, addEventListener() {} };
        Object.defineProperty(navigator, 'serviceWorker', { value: worker });
        Object.defineProperty(navigator, 'userAgent', { value: 'Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Mobile Safari/537.36' });
        act = (fx) => fx.notify('Saved', 'it is');
      </script>";
    let can = "import('/rn.js').then((rn) => rn.caps()).then((caps) => caps.includes('notify'))";
    site.page("/", android, &[act(0)]);
    assert_eq!(site.open("/").eval(can).unwrap(), false, "without a worker it cannot");
    let config = json!({ "version": "v1", "sw": "/sw.js" });
    site.page_of(&config, "/rn.js", "/", android, &[act(0)]);
    let page = site.open("/");
    assert_eq!(page.eval(can).unwrap(), true);
    click(&page, "act");
    page.wait_until("globalThis.shown", WAIT).unwrap();
    assert_eq!(page.eval("shown").unwrap(), json!(["Saved", { "body": "it is" }]));
}

// Web review, 9: an island whose module is yet to come left a hole that
// ended the round.
#[test]
fn what_is_published_is_heard_while_an_earlier_island_still_loads() {
    let Some(site) = Site::start("what_is_published_is_heard_while_an_earlier_island_still_loads")
    else {
        return;
    };
    let slow = format!("await new Promise((go) => {{ globalThis.arrive = go; }});\n{LOG_MODULE}");
    site.server.set("/slow.js", Response::ok("text/javascript", slow));
    let mut late = log(0, 0);
    late["m"] = json!("/slow.js");
    let both = "<script>
        begin = (fx) => fx.subscribe('news', (it) => it);
        act = (fx) => fx.publish('news', 'heard');
      </script>";
    site.page("/", both, &[late, act(1), act(2)]);
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/")).unwrap();
    page.wait_until("document.getElementById('i1-act') && document.getElementById('i2-act') && globalThis.arrive", WAIT).unwrap();
    page.eval("document.getElementById('i1-act').click()").unwrap();
    assert_eq!(told(&page, 2), json!(["heard", "heard"]), "by both that are there");
    // And by one in a custom element, which has no place among them.
    page.eval(
        "Promise.all([import('/rn.js'), import('/act.js')]).then(([rn, act]) => \
           rn.defineElement('act-element', act.default, {})) \
         .then(() => { document.body.append(document.createElement('act-element')); })",
    )
    .unwrap();
    assert_eq!(told(&page, 3)[2], "heard", "what was published before it came");
    page.eval("document.getElementById('i1-act').click()").unwrap();
    told(&page, 6);
    page.eval("document.querySelector('act-element').remove()").unwrap();
    page.eval("document.getElementById('i1-act').click()").unwrap();
    told(&page, 8);
    page.eval("arrive()").unwrap();
    ready(&page);
}

// Web review, 9: a socket that is still connecting refuses what it is given.
#[test]
fn what_is_sent_on_a_connecting_socket_goes_out_first_once_it_is_open() {
    let test = "what_is_sent_on_a_connecting_socket_goes_out_first_once_it_is_open";
    let Some(site) = Site::start(test) else { return };
    // An `EventSource`, since its "open" is the browser's own event, between
    // two listeners of which it lets the island hear of the first: one that a
    // script dispatches does not.
    let sends = "<script>
        globalThis.sent = [];
        globalThis.WebSocket = class extends EventSource {
          constructor() { super('/news'); (globalThis.sockets ??= []).push(this); }
          send(text) { if (this.readyState !== 1) throw new DOMException('Still in CONNECTING state', 'InvalidStateError'); sent.push(text); }
          close() { const { readyState } = this; super.close(); if (readyState === 0) this.onerror?.(); this.onclose?.(); }
        };
        act = (fx) => {
          fx.socketOpen('news', '/news', (it) => ['former', it]);
          fx.socketOpen('news', '/news', (it) => ['new', it]);
          for (const text of ['a', 'b']) fx.socketSend('news', text);
        };
        hear = (fx, [, it]) => { if (it === 'Opened') fx.socketSend('news', 'c'); };
      </script>";
    // It is not opened again within the test.
    site.server.set("/news", Response::ok("text/event-stream", "retry: 3600000\n\n"));
    site.page("/", sends, &[act(0)]);
    let page = site.open("/");
    click(&page, "act");
    page.wait_until("sent.length === 3", WAIT).unwrap();
    assert_eq!(page.eval("sent").unwrap(), json!(["a", "b", "c"]));
    // Another of its name took its place, and nothing more is heard of it.
    assert_eq!(page.eval("sockets.map((it) => it.readyState === 2)").unwrap()[0], true);
    assert_eq!(page.eval("told[0]").unwrap(), json!(["new", "Opened"]));
}

// An error ends up in a log, and a path, a query, a fragment or a login may be
// a secret: the browser's own words quote an address that it refuses.
#[test]
fn an_effect_that_failed_does_not_quote_the_address_asked_for() {
    let test = "an_effect_that_failed_does_not_quote_the_address_asked_for";
    let Some(site) = Site::start(test) else { return };
    let asks = "<script>
        const at = 'http://me:zq-2@127.0.0.1:1/zq-3?token=zq-1';
        // As on a page whose own address has a login.
        const real = fetch;
        fetch = (url, init) => {
          // An address without a scheme, in the words of another browser.
          if (`${url}`.includes('/odd')) throw new TypeError('URL constructor: //a b/x?token=zq-5 is not a valid URL.');
          return real(`${url}`.includes('/_fn/') ? at : url, init);
        };
        act = (fx) => {
          fx.httpGet(at, (it) => ['get', it]);
          fx.httpPost(at, 'text', (it) => ['post', it]);
          fx.cachePut(at, (it) => ['cache', it]);
          fx.js(at, 'name', null, (it) => ['module', it]);
          fx.worker(at, null, (it) => ['worker', it]);
          fx.socketOpen('news', `${at}#zq-4`, (it) => ['socket', { Err: it }]);
          fx.call('add', 1, (it) => ['call', it]);
          fx.httpGet('/odd', (it) => ['odd', it]);
        };
      </script>";
    site.page("/", asks, &[act(0)]);
    let page = site.open("/");
    click(&page, "act");
    told(&page, 8);
    let heard = page.eval("told").unwrap();
    for one in heard.as_array().unwrap() {
        let failed = one[1]["Err"].as_object().unwrap().values().next().unwrap();
        assert!(failed.as_str().is_some_and(|words| words.len() > 5), "what failed: {heard}");
    }
    assert!(!heard.to_string().contains("zq-"), "an address is quoted: {heard}");
}

// Web review, 1: at a shared browser, what one person had typed was put into
// the next one's page as they went back to it.
#[test]
fn what_a_page_was_left_with_goes_to_its_own_person_only() {
    let Some(site) = Site::start("what_a_page_was_left_with_goes_to_its_own_person_only") else {
        return;
    };
    // Once for all pages: one that is gone to runs no script of its own.
    let does = "<script>
        begin = (fx) => { if (location.pathname === '/next') fx.subscribe('draft', (it) => it); };
        act = (fx) => fx.publish('draft', location.search);
      </script>";
    let signed_in = |name: &str| {
        let config = json!({ "version": "v1", "owner": name });
        for path in ["/", "/next"] {
            let body = format!("<h1>{name} at {path}</h1>{does}");
            let page = Site::response(&config, "/rn.js", path, &body, &[log(0, 0), act(1)]);
            // As the server's pages are.
            site.server.set(path, page.header("cache-control", "no-store"));
        }
    };
    let count = "document.getElementById('i0-count').textContent";
    let shows = |page: &Page, path: &str, name: &str| {
        page.wait_until(
            &format!(
                "location.pathname === '{path}' && document.querySelector('h1')?.textContent === '{name} at {path}' \
                 && document.getElementById('i0-count')?.textContent"
            ),
            WAIT,
        )
        .unwrap();
    };
    // By a page of its own, as after a form; and in the page, as by `fx.call`.
    for whole in [true, false] {
        signed_in("ada");
        let page = site.open("/?ada");
        click(&page, "add");
        page.eval("document.getElementById('i1-act').click()").unwrap();
        assert_eq!(gone_to(&page, "/next"), "ada at /next");
        assert_eq!(page.eval("globalThis.told ?? []").unwrap(), json!([]), "of the page before");
        page.back().unwrap();
        shows(&page, "/", "ada");
        page.wait_until(&format!("{count} === '1'"), WAIT).unwrap();

        signed_in("bob");
        if whole {
            page.goto(&site.server.url("/next")).unwrap();
            ready(&page);
        } else {
            assert_eq!(gone_to(&page, "/next"), "bob at /next");
            page.eval("document.getElementById('i0-add').click()").unwrap();
            page.wait_until(&format!("{count} === '1'"), WAIT).unwrap();
        }
        page.back().unwrap();
        shows(&page, "/", "bob");
        assert_eq!(page.eval(count).unwrap(), "0", "a page of its own for each: {whole}");
        let left = page.eval("JSON.stringify(sessionStorage)").unwrap();
        assert!(!left.as_str().unwrap().contains("ada"), "{left}");
    }

    // Signed in with no page between: the way back is the first that knows.
    signed_in("ada");
    let page = site.open("/");
    click(&page, "add");
    gone_to(&page, "/next");
    signed_in("bob");
    page.back().unwrap();
    shows(&page, "/", "bob");
    assert_eq!(page.eval(count).unwrap(), "0");
}

// Web review, small: a link with the page's whole address and a fragment
// loaded the page again, and its islands began anew; and a fragment was lost
// where the server answered with another page.
#[test]
fn a_link_to_a_part_of_a_page_goes_to_that_part() {
    let Some(site) = Site::start("a_link_to_a_part_of_a_page_goes_to_that_part") else { return };
    let link = |id: &str, to: &str| format!("<a id=\"{id}\" href=\"{to}\">go</a>");
    let whole = link("whole", &site.server.url("/p?a=1#end"));
    let body = format!("<h1>P</h1>{whole}{}<p id=\"end\">end</p>", link("moved", "/moved#end"));
    site.page("/p", &body, &[log(0, 0)]);
    site.page("/q", "<h1>Q</h1><p id=\"end\">end</p>", &[]);
    let mut moved = Response::ok("text/plain", "").header("location", "/q");
    moved.status = 302;
    site.server.set("/moved", moved);
    let page = site.open("/p?a=1");
    click(&page, "add");
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
    page.eval("document.body.dataset.same = 'yes'; document.getElementById('whole').click()")
        .unwrap();
    page.wait_until("location.hash === '#end'", WAIT).unwrap();
    // A page that was fetched again would be there after one more is.
    page.eval(
        "fetch('/p').then((it) => it.text()).then(() => new Promise((go) => setTimeout(go, 100)))",
    )
    .unwrap();
    assert_eq!(page.eval("document.body.dataset.same").unwrap(), "yes");
    page.eval("document.getElementById('moved').click()").unwrap();
    page.wait_until("document.querySelector('h1')?.textContent === 'Q'", WAIT).unwrap();
    assert_eq!(page.eval("location.pathname + location.hash").unwrap(), "/q#end");
}

// Web review, small: a browser refuses a kept answer that was redirected, so
// such a start address showed no page offline.
#[test]
fn a_start_address_that_redirects_is_shown_without_a_network() {
    let Some(site) = Site::start_with(
        "a_start_address_that_redirects_is_shown_without_a_network",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let app = rustnative_web::pwa::Pwa::new("Starts");
    site.server.set(rustnative_web::pwa::OFFLINE, Response::ok("text/html", app.offline_page()));
    let worker = Response::ok("text/javascript", app.service_worker("one", &["/rn.js".into()]))
        .header("service-worker-allowed", "/");
    site.server.set(rustnative_web::pwa::SERVICE_WORKER, worker);
    let config = json!({ "version": "one", "sw": rustnative_web::pwa::SERVICE_WORKER });
    site.page_of(&config, "/rn.js", "/home", "<h1>home</h1>", &[]);
    let mut moved = Response::ok("text/plain", "").header("location", "/home");
    moved.status = 302;
    site.server.set("/", moved);
    let page = site.open("/home");
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    page.set_offline_everywhere(true).unwrap();
    page.goto(&site.server.url("/")).unwrap();
    page.wait_until("document.querySelector('h1')?.textContent === 'home'", WAIT).unwrap();
    page.set_offline_everywhere(false).unwrap();
}

// Web review, 16: without a value it is under way, and one of "" is at none.
#[test]
fn a_progress_that_loses_its_value_is_under_way() {
    let Some(site) = Site::start("a_progress_that_loses_its_value_is_under_way") else { return };
    site.page("/", "<main></main>", &[]);
    let seen = site
        .open("/")
        .eval(
            r#"import("/rn.js").then((rn) => {
  const bar = (...value) => ({ t: "progress", a: [["max", "100"], ...value.map((it) => ["value", it])] });
  let dom = rn.create(bar("40")), old = bar("40");
  document.querySelector("main").append(dom);
  const to = (next) => { dom = rn.patch(dom, old, next); old = next; return [dom.position, dom.hasAttribute("value")]; };
  return [to(bar()), to(bar("70")), to(bar())];
})"#,
        )
        .unwrap();
    assert_eq!(seen, json!([[-1, false], [0.7, true], [-1, false]]));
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

/// A box whose content is wider and higher than it, or a list, that buttons
/// make scroll, clip or show all, and hide and show.
const BOX_MODULE: &str = r#"export default (rn) => ({
  name: "box", shape: "b", message: null, init: null,
  update(state, event) {
    if (event.type === "VisibleRangeChanged") state.range = event.range;
    if (event.type === "Click" && event.target === "Hide") Object.assign(state, { overflow: "Clip", away: true });
    else if (event.type === "Click" && event.target === "Show") state.away = false;
    else if (event.type === "Click") state.overflow = event.target;
    if (event.type === "FocusGained" && event.target === "far" && !state.stays) state.overflow = "Clip";
  },
  view({ overflow, dir, count, range, away }) {
    const sized = (width, height) => ({ ...rn.layout(), width: { Fixed: width }, height: { Fixed: height } });
    const items = [];
    for (let at = range.first; at < range.last_exclusive; at++) {
      const item = rn.label(`item-${at}`, "-", sized(20, 20));
      item.index = at;
      items.push(item);
    }
    const style = { item_count: count, extent: { Fixed: 20 }, overscan: 2, axis: "Vertical" };
    const box = count
      ? rn.virtualList("box", style, sized(200, 200), items)
      : rn.column("box", [rn.column("wide", [rn.button("far", "Far")], sized(900, 900))], sized(200, 200));
    if (!count) box.children[0].layout.constraints.min_width = 900;
    if (!count) box.children[0].col = { ...rn.containerStyle(), align_items: "End", padding: { top: 800, end: 0, bottom: 0, start: 0 } };
    box.layout.direction = dir;
    box.col = { ...rn.containerStyle(), padding: { top: 0, end: 0, bottom: 0, start: 0 }, gap: 0, overflow };
    const around = rn.column("around", [box], sized(300, 300));
    around.hidden = Boolean(away);
    return rn.column("root", [...["Scroll", "Clip", "Visible", "Hide", "Show"].map((key) => rn.button(key, "B")), around]);
  },
});
globalThis.box = () => document.getElementById("i0-box");
globalThis.settled = async () => { for (let frame = 0; frame < 4; frame++) await new Promise(requestAnimationFrame); };
// How far the content is from the start, whether the box scrolls or not.
globalThis.at = () => {
  const [outer, inner] = [box(), box().firstElementChild].map((element) => element.getBoundingClientRect());
  return [box().dir === "rtl" ? inner.right - outer.right : outer.left - inner.left, outer.top - inner.top].map(Math.round);
};
globalThis.become = async (overflow) => { document.getElementById("i0-" + overflow).click(); await settled(); };
globalThis.scroll = async (by) => { box().scrollTo(box().dir === "rtl" ? -by : by, by); await settled(); };
"#;

/// Opens [`BOX_MODULE`]'s pages on `site`: at a path, in a direction, and with
/// so many items or, of none, the box. A focus in the box stops it scrolling,
/// but not at a path that ends with `-stays`.
fn boxes(site: &Site) -> impl Fn(&str, &str, u64) -> Page {
    site.server.set("/box.js", Response::ok("text/javascript", BOX_MODULE));
    |path, dir, count| {
        let range = json!({ "first": 0, "last_exclusive": if count == 0 { 0 } else { 14 } });
        let island = json!({
            "i": 0, "kind": "client", "name": "box", "m": "/box.js", "fresh": true,
            "s": {
                "overflow": "Scroll", "dir": dir, "count": count, "range": range,
                "stays": path.ends_with("-stays"),
            },
        });
        // Where a page is asked for a width, the sheet stops the box by it,
        // and where it is asked for an overflow, in the dark.
        let media = if path.starts_with("/media") {
            "@media (max-width: 500px) { #i0-box { overflow: hidden } } \
             @media (min-width: 1200px) { #i0-box { overflow: visible } }"
                .to_owned()
        } else if let Some(overflow) = path.strip_prefix("/dark-") {
            format!(
                "@media (prefers-color-scheme: dark) \
                 {{ #i0-box {{ overflow: {overflow} !important }} }}"
            )
        } else {
            String::new()
        };
        let style = format!("<style>{LAYER_ORDER}@layer rn-base{{{BASE_CSS}}}{media}</style>");
        site.page(path, &style, &[island]);
        site.open(path)
    }
}

// Found by U51c's author: `overflow: hidden` keeps how far an element was
// scrolled, where nobody can scroll it back, and an element that is made
// `visible` is put back there when it scrolls again.
#[test]
fn what_stops_scrolling_goes_back_to_its_start() {
    let Some(site) = Site::start("what_stops_scrolling_goes_back_to_its_start") else {
        return;
    };
    let open = boxes(&site);
    for dir in ["Ltr", "Rtl"] {
        let page = open(&format!("/{dir}"), dir, 0);
        for overflow in ["Clip", "Visible"] {
            let seen = page
                .eval(&format!(
                    r#"(async () => {{
  const seen = [];
  await scroll(300);
  seen.push(at());
  await become("{overflow}");
  seen.push(at());
  await become("Scroll");
  seen.push(at());
  return seen;
}})()"#
                ))
                .unwrap();
            assert_eq!(seen, json!([[300, 300], [0, 0], [0, 0]]), "{dir} {overflow}");
        }
        // In a container that is hidden by the same render, as the browser
        // moves nothing there: shown as it is now, or scrolling again.
        for (then, name) in [("await become('Show');", "shown"), ("", "scrolls, then shown")] {
            let seen = page
                .eval(&format!(
                    "(async () => {{ await scroll(300); const seen = [at()]; await become('Hide'); {then} \
                     seen.push(getComputedStyle(box()).overflowY); await become('Scroll'); await become('Show'); \
                     seen.push(at()); return seen; }})()"
                ))
                .unwrap();
            assert_eq!(seen, json!([[300, 300], "hidden", [0, 0]]), "{dir}, {name}");
        }
        // What a focus scrolled to is no event's news yet: in a box that
        // nothing has scrolled before. WebKit scrolls once `focus` has
        // returned, so a box that goes on scrolling shows that it does, in
        // the same frames.
        let focused = |path: &str| {
            open(&format!("/{dir}-{path}"), dir, 0)
                .eval(
                    "(async () => { document.getElementById('i0-far').focus(); const at_once = box().scrollTop; \
                     await settled(); const { overflowY } = getComputedStyle(box()); \
                     return { overflowY, at: at(), scrolled: box().scrollTop > 0, at_once }; })()",
                )
                .unwrap()
        };
        let stays = focused("focus-stays");
        assert_eq!(
            (&stays["overflowY"], &stays["scrolled"]),
            (&json!("auto"), &json!(true)),
            "{dir}, a focus scrolls the box: {stays}"
        );
        let stops = focused("focus");
        assert_eq!(
            (&stops["overflowY"], &stops["at"]),
            (&json!("hidden"), &json!([0, 0])),
            "{dir}, focused: {stops}"
        );
    }
    // A list shows its first items there, also one placed from an origin.
    for count in [1000, 800_000] {
        let page = open(&format!("/{count}"), "Ltr", count);
        for overflow in ["Clip", "Visible"] {
            let seen = page
                .eval(&format!(
                    r#"(async () => {{
  const first = () => [...box().querySelectorAll("[data-index]")].map((item) => Number(item.dataset.index))[0];
  const seen = [];
  await scroll({count} === 1000 ? 10000 : 3000000);
  seen.push(first() > 400);
  await become("{overflow}");
  seen.push(first(), box().scrollTop);
  await become("Scroll");
  seen.push(first(), box().scrollTop);
  return seen;
}})()"#
                ))
                .unwrap();
            assert_eq!(seen, json!([true, 0, 0, 0, 0]), "{count} {overflow}");
        }
    }
}

// The style sheet alone stops it, in a window of another width.
#[test]
fn what_the_windows_size_stops_from_scrolling_goes_back_to_its_start() {
    let Some(site) = Site::start_with(
        "what_the_windows_size_stops_from_scrolling_goes_back_to_its_start",
        &["Emulation.setDeviceMetricsOverride"],
    ) else {
        return;
    };
    let open = boxes(&site);
    let wide = |page: &Page, width: u32| {
        let metrics =
            json!({ "width": width, "height": 700, "deviceScaleFactor": 1, "mobile": false });
        page.call("Emulation.setDeviceMetricsOverride", metrics).unwrap();
        page.eval("settled()").unwrap();
    };
    for (path, dir, count) in
        [("/media", "Ltr", 0), ("/media-rtl", "Rtl", 0), ("/media-list", "Ltr", 1000)]
    {
        let page = open(path, dir, count);
        for width in [400, 1300] {
            wide(&page, 800);
            page.eval("scroll(300)").unwrap();
            let at = || {
                page.eval(
                    "[box().scrollLeft, box().scrollTop].map((at) => Math.round(Math.abs(at)))",
                )
                .unwrap()
            };
            assert_eq!(at()[1], 300, "{path} at {width}");
            wide(&page, width);
            assert_eq!(page.eval("at()[1]").unwrap(), 0, "{path} at {width}");
            wide(&page, 800);
            assert_eq!(at(), json!([0, 0]), "{path}, wide again after {width}");
        }
    }
    // One that only clips stays where a focus took it.
    let page = open("/clips", "Ltr", 0);
    wide(&page, 800);
    let seen = page
        .eval(
            "(async () => { await become('Clip'); document.getElementById('i0-far').focus(); \
             await settled(); return box().scrollTop > 0; })()",
        )
        .unwrap();
    assert_eq!(seen, true);
    wide(&page, 700);
    assert_eq!(page.eval("box().scrollTop > 0").unwrap(), true, "what has the focus is in view");
}

// Found by U20c: nothing told of the colour scheme, and `!important` in the
// style sheet kept what was made `visible` where it was.
#[test]
fn what_the_colour_scheme_stops_from_scrolling_goes_back_to_its_start() {
    let Some(site) = Site::start_with(
        "what_the_colour_scheme_stops_from_scrolling_goes_back_to_its_start",
        &["Emulation.setEmulatedMedia"],
    ) else {
        return;
    };
    let open = boxes(&site);
    for path in ["/dark-hidden", "/dark-visible"] {
        let page = open(path, "Ltr", 0);
        let scheme = |scheme: &str| {
            let features = json!([{ "name": "prefers-color-scheme", "value": scheme }]);
            page.call("Emulation.setEmulatedMedia", json!({ "features": features })).unwrap();
            page.eval("settled()").unwrap();
        };
        scheme("light");
        page.eval("box().style.overflow = 'auto'").unwrap();
        // Again after it scrolled again.
        for by in [300, 200] {
            page.eval(&format!("scroll({by})")).unwrap();
            assert_eq!(page.eval("at()").unwrap(), json!([by, by]), "{path}");
            scheme("dark");
            assert_eq!(page.eval("at()").unwrap(), json!([0, 0]), "{path}, in the dark");
            scheme("light");
            assert_eq!(page.eval("at()").unwrap(), json!([0, 0]), "{path}, light again");
        }
        assert_eq!(page.eval("box().style.overflow").unwrap(), "auto", "{path}, its own style");
    }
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

// A page that was only looked at wrote its state over what another had kept
// since, whenever it was hidden, shown or left.
#[test]
fn a_page_keeps_no_state_that_nobody_changed_in_it() {
    let Some(site) = Site::start("a_page_keeps_no_state_that_nobody_changed_in_it") else {
        return;
    };
    let mut kept = log(0, 1);
    kept["persist"] = json!(true);
    site.page("/", "", &[kept]);
    let (looked_at, used) = (site.open("/"), site.open("/"));
    let count = |page: &Page| page.eval("document.getElementById('i0-count').textContent").unwrap();
    used.eval("document.getElementById('i0-add').click()").unwrap();
    used.wait_until("localStorage.getItem('rn:persist:log')?.includes('2')", WAIT).unwrap();
    // As when the person goes from tab to tab.
    looked_at.eval("document.dispatchEvent(new Event('visibilitychange'))").unwrap();
    looked_at.goto(&site.server.url("/")).unwrap();
    ready(&looked_at);
    assert_eq!(count(&looked_at), "2", "what the other page kept");
    // And one that is changed keeps what it has.
    looked_at.eval("document.getElementById('i0-add').click()").unwrap();
    looked_at.wait_until("localStorage.getItem('rn:persist:log').includes('3')", WAIT).unwrap();
}

// What the storage refused is not kept: it is written as soon as it can be.
#[test]
fn a_change_that_storage_refused_is_kept_when_the_page_is_hidden() {
    let Some(site) = Site::start("a_change_that_storage_refused_is_kept_when_the_page_is_hidden")
    else {
        return;
    };
    let mut kept = log(0, 1);
    kept["persist"] = json!(true);
    site.page("/", "", &[kept]);
    let page = site.open("/");
    page.eval(
        "globalThis.refused = 0; const set = Storage.prototype.setItem; \
         Storage.prototype.setItem = function (...pair) { \
           if (!refused++) throw new DOMException('full', 'QuotaExceededError'); \
           set.apply(this, pair); }; null",
    )
    .unwrap();
    page.eval("document.getElementById('i0-add').click()").unwrap();
    page.wait_until("refused === 1", WAIT).unwrap();
    let stored = "localStorage.getItem('rn:persist:log')";
    assert_eq!(page.eval(stored).unwrap(), Value::Null, "the storage was full");
    page.eval("document.dispatchEvent(new Event('visibilitychange'))").unwrap();
    page.wait_until(&format!("{stored}?.includes('2')"), WAIT).unwrap();
}

// L7-F16
#[test]
fn an_island_that_breaks_says_so_and_leaves_the_others() {
    let Some(site) = Site::start("an_island_that_breaks_says_so_and_leaves_the_others") else {
        return;
    };
    // A worker whose module breaks at a press. What the page tells of itself it
    // may hear before: Safari's window is shown only once the page is there.
    site.server.set(
        "/worker.js",
        Response::ok(
            "text/javascript",
            r#"self.onmessage = ({ data }) => {
  if (data.type === "init") self.postMessage({ type: "view", seen: 0, view: { rules: [], element: { t: "button", k: "press", a: [["id", data.scope + "press"]], c: ["Press"] } } });
  else if (data.type === "event" && data.event.type === "Click") self.postMessage({ type: "error", message: "unreachable" });
};"#,
        ),
    );
    let missing = json!({ "i": 1, "kind": "client", "name": "gone", "m": "/gone.js", "fresh": true, "s": {} });
    let worker = json!({ "i": 2, "kind": "wasm", "component": "press", "m": "/press.wasm", "worker": "/worker.js", "fresh": true, "s": {} });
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

/// Waits until `page` shows `path` of `build`, in that build's runtime.
fn shows(page: &Page, path: &str, build: &str) {
    let shown = format!(
        "location.pathname === '{path}' && globalThis.build === '{build}' \
         && document.querySelector('h1')?.textContent === '{build}' \
         && document.documentElement.hasAttribute('data-rn-ready')"
    );
    page.wait_until(&shown, WAIT).unwrap();
}

/// A page of the second build, on `site`, where the first one's worker is
/// still in charge.
fn second_build(site: &Site) -> Page {
    let app = rustnative_web::pwa::Pwa::new("Builds");
    let offline = Response::ok("text/html", app.offline_page());
    site.server.set(rustnative_web::pwa::OFFLINE, offline);
    let deploy = |build: &str| {
        let runtime = format!("/_rn/rn.{build}.js");
        let script =
            format!("globalThis.build = '{build}';\n{}", rustnative_web::runtime::RUNTIME_JS);
        let lasts = "public, max-age=31536000, immutable";
        let script = Response::ok("text/javascript", script).header("cache-control", lasts);
        site.server.set(&runtime, script);
        let config = json!({ "version": build, "sw": rustnative_web::pwa::SERVICE_WORKER });
        let body = format!("<h1>{build}</h1>");
        for path in ["/", "/next"] {
            site.page_of(&config, &runtime, path, &body, &[]);
        }
        let worker = Response::ok("text/javascript", app.service_worker(build, &[runtime]))
            .header("service-worker-allowed", "/");
        site.server.set(rustnative_web::pwa::SERVICE_WORKER, worker);
    };
    deploy("one");
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/")).unwrap();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT)
        .unwrap_or_else(|error| panic!("no worker in control after {WAIT:?}: {error}"));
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
    page.back().unwrap();
    page.wait_until(
        "location.pathname === '/' && globalThis.build === document.querySelector('h1')?.textContent",
        WAIT,
    )
    .unwrap();
    page.goto(&site.server.url("/next")).unwrap();
    shows(&page, "/next", "two");
    page
}

/// The second build's worker takes over when `page` applies it.
fn applies(page: &Page) {
    page.eval("import('/_rn/rn.two.js').then((rn) => rn.checkUpdate())").unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-update')", WAIT).unwrap();
    page.eval("import('/_rn/rn.two.js').then((rn) => rn.applyUpdate())").unwrap();
    page.wait_until(
        "caches.keys().then((names) => names.every((name) => !name.endsWith('-one')))",
        WAIT,
    )
    .unwrap();
    shows(page, "/next", "two");
}

// Plan item L7.12: a deployment while a page is open. Each build's runtime
// says which build it is, and so does each page.
#[test]
fn a_new_build_never_shows_its_page_in_the_old_builds_runtime() {
    let name = "a_new_build_never_shows_its_page_in_the_old_builds_runtime";
    let Some(site) = Site::start(name) else { return };
    applies(&second_build(&site));
}

// With no network, what the first worker kept is one build's too.
#[test]
fn without_a_network_no_page_is_shown_in_another_builds_runtime() {
    let Some(site) = Site::start_with(
        "without_a_network_no_page_is_shown_in_another_builds_runtime",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let page = second_build(&site);
    page.set_offline_everywhere(true).unwrap();
    page.goto(&site.server.url("/next")).unwrap();
    shows(&page, "/next", "two");
    page.set_offline_everywhere(false).unwrap();
    applies(&page);
}

// A24, the rest of L10-F23: a rebuild that ended after the page came and
// before it listened was told to nobody. What listens hears which build runs,
// and the page says which it is of.
#[test]
fn a_page_whose_build_was_replaced_before_it_listened_loads_the_new_one() {
    const NAME: &str = "a_page_whose_build_was_replaced_before_it_listened_loads_the_new_one";
    let Some(site) = Site::start(NAME) else { return };
    let listens = Response::ok("text/javascript", rustnative_web::runtime::REBUILD_JS);
    site.server.set("/rebuild.js", listens);
    let count = "<script>sessionStorage.loads = 1 + Number(sessionStorage.loads ?? 0)</script>";
    let build = |name: &str| {
        // A server that was started anew may name its people anew too.
        let config = json!({ "version": name, "dev": true, "owner": name });
        site.page_of(&config, "/rn.js", "/", &format!("<h1>{name}</h1>{count}"), &[log(0, 0)]);
    };
    // Each answer ends at once, and the page listens again after `retry`.
    let news = |retry: u32, events: &[(&str, &str)]| {
        let events: Vec<String> =
            events.iter().map(|(name, data)| format!("event: {name}\ndata: {data}\n\n")).collect();
        let events = events.concat();
        let stream = Response::ok("text/event-stream", format!("retry: {retry}\n\n{events}"));
        site.server.set("/_rn/dev", stream);
    };
    let loads = |page: &Page| {
        page.eval("new Promise((done) => setTimeout(() => done(sessionStorage.loads), 400))")
            .unwrap()
    };
    // The page is there, and nobody has told it anything yet.
    build("dev-1");
    news(50, &[]);
    let page = site.open("/");
    page.eval("document.getElementById('i0-add').click()").unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
    build("dev-2");
    news(50, &[("ready", "dev-2"), ("reload", "dev-2")]);
    page.wait_until("document.querySelector('h1')?.textContent === 'dev-2'", WAIT).unwrap();
    ready(&page);
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
    // Once: it listens again and again, and the same build runs.
    assert_eq!(loads(&page), "2");
    // A server that says nothing of builds, or whose pages do not: as before,
    // by the reconnection.
    for (name, runs) in [("dev-3", ""), ("v1", "dev-4")] {
        build(name);
        news(60_000, &[("ready", runs)]);
        let page = site.open("/");
        assert_eq!(loads(&page), "1", "{name}, {runs}");
        news(50, &[("ready", runs)]);
        page.goto(&site.server.url("/")).unwrap();
        page.wait_until("sessionStorage.loads > 2", WAIT).unwrap();
    }
}

// Web review, small: the runtime before this one wrote it in another form,
// and it lay there until the next reload.
#[test]
fn what_another_build_left_for_its_reload_is_taken_away() {
    let test = "what_another_build_left_for_its_reload_is_taken_away";
    let Some(site) = Site::start(test) else { return };
    let left = "<script>sessionStorage.setItem('rn:restore', '/ {}')</script>";
    site.page("/", left, &[log(0, 3)]);
    let page = site.open("/");
    assert_eq!(page.eval("document.getElementById('i0-count').textContent").unwrap(), "3");
    assert_eq!(page.eval("sessionStorage.getItem('rn:restore')").unwrap(), json!(null));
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
    live_showing(site, &view)
}

/// [`live`], whose session shows `view`.
fn live_showing(site: &Site, view: &rustnative_core::Node) -> Page {
    let mut sheet = rustnative_web::css::StyleSheet::new();
    let element = rustnative_web::dom::Realizer::new(&mut sheet, "i0-", view).root(view);
    let element = serde_json::to_string(&element).unwrap();
    let fake = format!("<script>{}</script>", FAKE_SESSION.replace("ELEMENT", &element));
    site.page("/", &fake, &[json!({ "i": 0, "kind": "live", "url": "/live", "s": null })]);
    let page = site.open("/");
    page.wait_until("sockets.length === 1 && sockets[0].sent.length === 1", WAIT).unwrap();
    page
}

// U41b, iPhone round 3, 4: Safari takes back what it scrolled to show a field
// over an iPhone's keyboard on a page that has a fixed element. The one that a
// live page read the safe area from was such, on every page.
#[test]
fn a_live_page_tells_the_safe_area_and_has_no_fixed_element() {
    let Some(site) = Site::start_with(
        "a_live_page_tells_the_safe_area_and_has_no_fixed_element",
        &["Emulation.setSafeAreaInsetsOverride"],
    ) else {
        return;
    };
    let page = live(&site);
    let insets = json!({ "top": 20, "right": 5, "bottom": 30, "left": 7 });
    page.call("Emulation.setSafeAreaInsetsOverride", json!({ "insets": insets })).unwrap();
    page.eval(
        "sockets.at(-1).send = (text) => { globalThis.told = JSON.parse(text); }; \
         welcome('one'); tree(0, null)",
    )
    .unwrap();
    page.wait_until("globalThis.told?.frame === 'host'", WAIT).unwrap();
    let seen = page
        .eval(
            "[told.safe_area, [...document.querySelectorAll('body *')] \
               .filter((node) => getComputedStyle(node).position === 'fixed').length]",
        )
        .unwrap();
    assert_eq!(seen, json!([[20, 5, 30, 7], 0]));
}

// Safari's first run: a phone's keyboard makes the visible part of the page
// smaller and not the page, and a Live session was told of the page only.
#[test]
fn a_live_page_tells_what_a_keyboard_leaves_of_it() {
    let Some(site) = Site::start("a_live_page_tells_what_a_keyboard_leaves_of_it") else {
        return;
    };
    let page = live(&site);
    page.eval(
        "sockets.at(-1).send = (text) => { \
           const frame = JSON.parse(text); if (frame.frame === 'host') globalThis.told = frame.viewport; }; \
         globalThis.shows = (height, scale) => { \
           for (const [name, value] of Object.entries({ height, scale })) \
             Object.defineProperty(visualViewport, name, { value, configurable: true }); \
           globalThis.told = null; visualViewport.dispatchEvent(new Event('resize')); }; \
         welcome('one'); tree(0, null)",
    )
    .unwrap();
    let is = |height: &str| {
        let told = format!(
            "globalThis.told?.[0] === Math.round(innerWidth) && told[1] === Math.round({height})"
        );
        page.wait_until(&told, WAIT).unwrap();
    };
    is("innerHeight");
    // The keyboard comes, and goes.
    page.eval("shows(innerHeight - 300, 1)").unwrap();
    is("innerHeight - 300");
    page.eval("shows(innerHeight, 1)").unwrap();
    is("innerHeight");
    // A page that a person zooms into shows less of itself, and is no smaller:
    // nothing is told, so the next thing told is the keyboard over it.
    page.eval("shows(innerHeight / 2, 2)").unwrap();
    page.eval("new Promise((done) => setTimeout(done, 300))").unwrap();
    assert_eq!(page.eval("globalThis.told").unwrap(), Value::Null);
    page.eval("shows((innerHeight - 300) / 2, 2)").unwrap();
    is("innerHeight - 300");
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

    // Until that one has shown something, the screen is the first one's, and
    // what is done there is done in neither. The page hears of each, also when
    // the connection is lost before the first frame, and when it is back.
    page.eval(
        "globalThis.refused = []; globalThis.field = document.getElementById('i0-name'); \
         globalThis.was = field.value; \
         document.addEventListener('rn:live-refused', ({ detail }) => refused.push(detail.target)); \
         document.getElementById('i0-pay').click(); \
         sockets.at(-1).readyState = 3; \
         document.getElementById('i0-pay').click(); \
         field.value = 'Ada'; field.dispatchEvent(new Event('input', { bubbles: true }));",
    )
    .unwrap();
    reconnect("two");
    click(&page, "pay");
    assert_eq!(page.eval("refused").unwrap(), json!(["pay", "pay", "name", "pay"]));
    assert_eq!(sent(), 0);
    page.eval("tree(0, null)").unwrap();
    assert_eq!(page.eval("field.value === was").unwrap(), true, "it shows what the session has");
    click(&page, "pay");
    assert_eq!((sent(), page.eval("refused.length").unwrap()), (1, json!(4)));
    page.eval("tree(sockets.at(-1).sent.at(-1).sequence, null)").unwrap();

    // Offline, a text is its last value, and the rest is bounded.
    page.eval(
        "sockets.at(-1).readyState = 3; \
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

// The version of the Live wire: a page that no server speaks with stands as
// after a lost connection, with all that was done, and says that there is
// another build. It never reloads by itself.
#[test]
fn an_outdated_live_page_says_so_keeps_what_was_done_and_goes_on_asking() {
    let Some(site) =
        Site::start("an_outdated_live_page_says_so_keeps_what_was_done_and_goes_on_asking")
    else {
        return;
    };
    let page = live(&site);
    page.eval(
        "globalThis.mine = true; globalThis.told = []; \
         for (const type of ['rn:live-outdated', 'rn:live-disconnected', 'rn:live-refused']) \
           document.addEventListener(type, ({ detail }) => told.push([type, detail.event, detail.target])); \
         globalThis.updates = () => document.documentElement.hasAttribute('data-rn-update'); \
         globalThis.outdated = async (protocol) => { const count = sockets.length; \
           sockets.at(-1).say({ frame: 'outdated', protocol }); sockets.at(-1).close(); \
           while (sockets.length === count || !sockets.at(-1).sent.length) await new Promise((done) => setTimeout(done, 5)); };",
    )
    .unwrap();
    assert_eq!(page.eval("sockets[0].sent[0].protocol").unwrap(), 1);
    page.eval("welcome('one'); tree(0, null)").unwrap();
    click(&page, "pay");
    // Servers of an earlier build, for a while: a rolling deploy.
    page.eval("outdated(0)").unwrap();
    assert_eq!(
        page.eval("[told.splice(0), updates()]").unwrap(),
        json!([[["rn:live-disconnected", null, null]], false])
    );
    page.eval("globalThis.now = Date.now; Date.now = () => now() + 61000").unwrap();
    page.eval("outdated(0)").unwrap();
    let said = json!([["rn:live-outdated", null, null], ["rn:live-disconnected", null, null]]);
    assert_eq!(page.eval("[told.splice(0), updates()]").unwrap(), json!([said, true]));
    // Once, until a server speaks with it.
    page.eval("outdated(0)").unwrap();
    assert_eq!(page.eval("told.splice(0)").unwrap(), json!([["rn:live-disconnected", null, null]]));
    page.eval("Date.now = now; welcome('one')").unwrap();
    assert_eq!(page.eval("sent()").unwrap(), json!([{ "event": "click", "target": "pay" }]));
    // A server of a later build: at once.
    page.eval("document.documentElement.removeAttribute('data-rn-update')").unwrap();
    page.eval("outdated(2)").unwrap();
    assert_eq!(page.eval("[told.splice(0), updates()]").unwrap(), json!([said, true]));
    assert_eq!(page.eval("[mine, sockets.at(-1).sent[0].session]").unwrap(), json!([true, "one"]));
    // Nothing came of the click: the page hears which one, once.
    page.eval("welcome('one')").unwrap();
    page.eval("sockets.at(-1).say({ frame: 'acknowledged', acknowledged: 1, snapshot: null, refused: [1] })")
        .unwrap();
    page.eval("sockets.at(-1).say({ frame: 'acknowledged', acknowledged: 1, snapshot: null, refused: [1] })")
        .unwrap();
    assert_eq!(page.eval("told").unwrap(), json!([["rn:live-refused", "click", "pay"]]));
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
    // Its range goes on beyond what a browser counts exactly.
    let count = rustnative_core::Node::spinner("count", 1, 0, i64::MAX);
    let page = live_showing(&site, &rustnative_core::Node::column("root", vec![count]));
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

// L7-F17: the whole subtree was drawn anew, and a field in it lost the focus.
#[test]
fn a_first_frame_whose_images_are_elsewhere_draws_only_them_anew() {
    use rustnative_core::{DrawList, ImageData, LayoutStyle, Node, RectF};
    let name = "a_first_frame_whose_images_are_elsewhere_draws_only_them_anew";
    let Some(site) = Site::start(name) else { return };
    let picture = || ImageData::rgba(4, 4, vec![255; 64], false).unwrap();
    let drawing = DrawList::new().image(picture(), RectF::new(0.0, 0.0, 4.0, 4.0));
    let view = Node::column(
        "root",
        [
            Node::canvas("drawing", drawing, LayoutStyle::default()),
            Node::image("photo", picture()),
            Node::text_input("name", ""),
        ],
    );
    let rendered = live_showing(&site, &view);
    rendered.eval("welcome('one'); tree(0, null)").unwrap();
    // The session's frame has them in it; the page's server named them.
    let body = rendered
        .eval(
            "document.querySelector('#i0-drawing image').setAttribute('href', '/other.webp'); \
             document.getElementById('i0-photo').setAttribute('src', '/other.webp'); \
             document.getElementById('i0-photo').setAttribute('srcset', '/other.webp 4w'); \
             document.querySelector('script').outerHTML + document.querySelector('[data-rn-i]').outerHTML",
        )
        .unwrap();
    let island = json!({ "i": 0, "kind": "live", "url": "/live", "s": null });
    site.page("/rendered", body.as_str().unwrap(), std::slice::from_ref(&island));
    let page = site.open("/rendered");
    page.wait_until("sockets.length === 1 && sockets[0].sent.length === 1", WAIT).unwrap();
    let shown = page
        .eval(
            "globalThis.field = document.getElementById('i0-name'); field.focus(); \
             globalThis.drawing = document.getElementById('i0-drawing'); \
             welcome('one'); tree(0, null); \
             [document.activeElement === field && field.isConnected, drawing.isConnected, \
              document.querySelector('#i0-drawing image').getAttribute('href').slice(0, 11), \
              document.querySelector('#i0-drawing image').namespaceURI, \
              document.getElementById('i0-photo').getAttribute('src').slice(0, 11), \
              document.getElementById('i0-photo').getAttribute('srcset')]",
        )
        .unwrap();
    let svg = "http://www.w3.org/2000/svg";
    assert_eq!(shown, json!([true, true, "data:image/", svg, "data:image/", null]));
    assert!(page.console().iter().all(|line| !line.contains("mismatch")), "{:?}", page.console());

    // An image that is the whole subtree goes on being the subtree.
    let alone = |alt: &str| {
        Node::image("photo", picture()).with_accessibility(
            rustnative_core::AccessibilityInfo::new(rustnative_core::AccessibilityRole::Image)
                .name(alt),
        )
    };
    let rendered = live_showing(&site, &alone("one"));
    let body = rendered
        .eval(
            "welcome('one'); tree(0, null); \
             document.getElementById('i0-photo').setAttribute('src', '/other.webp'); \
             document.querySelector('script').outerHTML + document.querySelector('[data-rn-i]').outerHTML",
        )
        .unwrap();
    site.page("/alone", body.as_str().unwrap(), &[island]);
    let page = site.open("/alone");
    page.wait_until("sockets.length === 1 && sockets[0].sent.length === 1", WAIT).unwrap();
    let next = alone("two");
    let mut sheet = rustnative_web::css::StyleSheet::new();
    let next = rustnative_web::dom::Realizer::new(&mut sheet, "i0-", &next).root(&next);
    let frame = json!({ "frame": "dom", "rules": [], "acknowledged": 0, "element": next });
    let shown = page
        .eval(&format!(
            "welcome('one'); tree(0, null); \
             const image = () => document.querySelector('img[data-rn-i]'); \
             const first = image()?.getAttribute('src').slice(0, 11); \
             sockets[0].say({frame}); [first, image()?.alt]"
        ))
        .unwrap();
    assert_eq!(shown, json!(["data:image/", "two"]));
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

/// The services of a WebAssembly subtree, but that the page is asked from
/// outside it.
struct Bridge(Page);

impl Bridge {
    fn ask(&self, asked: &Value) -> Result<Value, ServiceError> {
        self.0
            .eval(&format!("Promise.all([import('/rn.js'), import('/rn-wasm.js')]).then(([rn, wasm]) => wasm.default(rn).serviceRequest({asked}))"))
            .map_err(|error| ServiceError::new(error.to_string()))
    }
}

#[async_trait::async_trait]
impl HttpService for Bridge {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        wasm::fetched(&request, &self.ask(&wasm::fetch(&request))?)
    }
}

#[async_trait::async_trait]
impl StorageService for Bridge {
    async fn get(&self, key: String) -> Result<Option<Vec<u8>>, ServiceError> {
        wasm::stored(&self.ask(&wasm::load(&key))?)
    }

    async fn set(&self, key: String, value: Vec<u8>) -> Result<(), ServiceError> {
        wasm::done(&self.ask(&wasm::store(&key, &value))?)
    }

    async fn remove(&self, key: String) -> Result<(), ServiceError> {
        wasm::done(&self.ask(&wasm::forget(&key))?)
    }
}

#[async_trait::async_trait]
impl ClipboardService for Bridge {
    async fn read_text(&self) -> Result<Option<String>, ServiceError> {
        wasm::pasted(&self.ask(&wasm::paste())?)
    }

    async fn write_text(&self, value: String) -> Result<(), ServiceError> {
        wasm::done(&self.ask(&wasm::copy(&value))?)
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
    for path in HTTP_REQUESTS {
        site.server.set_raw(path, http_answer(path));
    }
    site.server.set("/", Response::ok("text/html", "<!doctype html><title>t</title>"));
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/")).unwrap();
    let services = Services::default().with_http(Arc::new(Bridge(page)));
    assert_eq!(http(&Bridged { services, origin: site.server.origin() }), Outcome::Passed);
}

// L7-F17: a client-only page's subtree has no markup before its first frame,
// so there is nothing to compare the client module's with.
#[test]
fn a_client_only_page_hands_over_before_the_first_frame_without_a_mismatch() {
    let name = "a_client_only_page_hands_over_before_the_first_frame_without_a_mismatch";
    let Some(site) = Site::start(name) else { return };
    let told = "<script>globalThis.told = []; document.addEventListener('rn:mismatch', (event) => told.push(event.detail)); \
                document.addEventListener('rn:handoff', () => told.push('handoff'));</script>";
    let fake = format!("{told}<script>{FAKE_SESSION}</script>");
    let island = json!({ "i": 0, "kind": "live", "url": "/live", "s": { "count": 3 }, "m": "/log.js", "fresh": true });
    site.page("/", &fake, std::slice::from_ref(&island));
    let page = site.open("/");
    page.wait_until("document.getElementById('i0-count')?.textContent === '3'", WAIT).unwrap();
    page.eval("document.getElementById('i0-add').click()").unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '4'", WAIT).unwrap();
    assert_eq!(page.eval("told").unwrap(), json!(["handoff"]), "{:?}", page.console());

    // Markup that is there is compared, whatever the page was.
    let mut served = island;
    served["fresh"] = json!(false);
    site.page("/served", &fake, &[served]);
    let page = site.open("/served");
    page.wait_until("document.getElementById('i0-count')?.textContent === '3'", WAIT).unwrap();
    assert_eq!(page.eval("told.length").unwrap(), 2, "{:?}", page.console());
}

// The split of the runtime: its part for WebAssembly subtrees comes with the
// first page that has one, and is waited for as a module is.
#[test]
fn a_page_loads_the_runtimes_webassembly_part_only_with_a_subtree() {
    let test = "a_page_loads_the_runtimes_webassembly_part_only_with_a_subtree";
    let Some(site) = Site::start(test) else { return };
    // It is there when the test says.
    let held = format!(
        "globalThis.asked = true; await new Promise((go) => {{ globalThis.give = go; }});\n{}",
        rustnative_web::runtime::RUNTIME_WASM_JS
    );
    site.server.set("/rn-wasm.js", Response::ok("text/javascript", held));
    let worker = r#"let scope;
self.onmessage = ({ data }) => {
  scope ??= data.scope;
  if (data.type !== "drawn") self.postMessage({ type: "view", seen: 0, view: { rules: [], element: { t: "p", k: "said", a: [["id", `${scope}said`]], c: ["here"] } } });
};"#;
    site.server.set("/worker.js", Response::ok("text/javascript", worker));
    let subtree = |index: usize| json!({ "i": index, "kind": "wasm", "component": "said", "m": "/said.wasm", "worker": "/worker.js", "s": {} });
    site.page("/p", "", &[log(0, 0)]);
    site.page("/q", "", &[subtree(0), log(1, 0), subtree(2)]);
    let page = site.open("/p");
    page.eval(
        "globalThis.failures = []; \
         document.addEventListener('rn:failure', (event) => failures.push(event.detail))",
    )
    .unwrap();
    assert_eq!(page.eval("typeof asked").unwrap(), "undefined", "no subtree, no part for one");

    // Left while it loads: nothing of that page begins.
    page.eval("import('/rn.js').then((rn) => { rn.go('/q'); }); null").unwrap();
    page.wait_until("globalThis.give && document.getElementById('i1-add')", WAIT).unwrap();
    page.eval("import('/rn.js').then((rn) => rn.go('/p'))").unwrap();
    ready(&page);
    page.eval("give()").unwrap();
    page.eval("document.getElementById('i0-add').click()").unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
    let islands = "import('/rn.js').then((rn) => rn.islands.map((it) => it.constructor.name))";
    assert_eq!(page.eval(islands).unwrap(), json!(["Island"]));

    // There by now: both subtrees of the page start.
    page.eval("import('/rn.js').then((rn) => rn.go('/q'))").unwrap();
    let said = "document.getElementById('i0-said') && document.getElementById('i2-said')";
    page.wait_until(said, WAIT).unwrap();
    assert_eq!(page.eval("failures").unwrap(), json!([]));
}

// What answers a tool's questions is loaded by the first one. Where it cannot
// be (no connection, or a server of another build by now), who asked is told,
// and the page knows nothing of it.
#[test]
fn a_question_that_cannot_be_answered_fails_and_leaves_the_page_alone() {
    let test = "a_question_that_cannot_be_answered_fails_and_leaves_the_page_alone";
    let Some(site) = Site::start(test) else { return };
    site.page("/p", "", &[log(0, 0)]);
    let page = site.open("/p");
    let ask = |request: &Value| {
        let asked = format!("import('/rn.js').then((rn) => rn.inspect({request}))");
        page.eval(&format!("{asked}.catch((error) => ({{ failed: error instanceof Error }}))"))
            .unwrap()
    };
    page.eval(
        "globalThis.told = []; \
         for (const type of ['rn:failure', 'rn:mismatch']) document.addEventListener(type, () => told.push(type)); \
         for (const type of ['error', 'unhandledrejection']) addEventListener(type, () => told.push(type)); \
         globalThis.before = document.documentElement.outerHTML; null",
    )
    .unwrap();
    assert_eq!(ask(&json!("hello")), json!({ "failed": true }), "the server has no such file");
    assert_eq!(page.eval("told").unwrap(), json!([]));
    assert_eq!(page.eval("before === document.documentElement.outerHTML").unwrap(), true);
    page.eval("document.getElementById('i0-add').click()").unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();

    // Where it is there, each question in both forms, of the shipped files.
    let part = rustnative_web::runtime::RUNTIME_INSPECT_JS;
    site.server.set("/rn-inspect.js", Response::ok("text/javascript", part));
    let table = rustnative_web::answers::inspection_table();
    let config = json!({ "version": "v1", "assets": "/" });
    site.server.set("/inspect.json", Response::ok("application/json", table.to_string()));
    site.page_of(&config, "/rn.js", "/q", "", &[log(0, 0)]);
    page.goto(&site.server.url("/q")).unwrap();
    ready(&page);
    let hello = json!({ "version": 1, "backend": "web", "windows": [0] });
    assert_eq!(ask(&json!("hello")), hello);
    assert_eq!(ask(&json!({ "request": "hello" })), hello);
    let realized = ask(&json!("realized"));
    let count = realized.as_array().unwrap().iter().find(|it| it["handle"] == "i0-count").unwrap();
    assert_eq!((&count["node"], &count["key"]), (&json!("count"), &json!("count")));
    assert_eq!(count["rect"].as_array().unwrap().len(), 4);
    let lifetimes = ask(&json!("lifetimes"));
    assert_eq!(lifetimes["live"], realized.as_array().unwrap().len());
    assert!(lifetimes["created"].as_u64() >= lifetimes["live"].as_u64(), "{lifetimes}");
    let capabilities = ask(&json!("capabilities"));
    let known =
        ["advertised", "refused"].map(|field| capabilities[field].as_array().unwrap().len());
    assert_eq!(known.iter().sum::<usize>(), table["all"].as_array().unwrap().len());
    assert_eq!(capabilities["style"], table["style"]);
    for unknown in [json!("elsewhere"), json!({ "request": "elsewhere" })] {
        let said = "the browser runtime does not answer `elsewhere`";
        assert_eq!(ask(&unknown), json!({ "error": said }));
    }
    assert_eq!(ask(&Value::Null)["error"], "the browser runtime does not answer `null`");
}

/// A live island, and the script that is its server ([`FAKE_SESSION`]).
fn held(index: usize) -> (Value, String) {
    let fake = format!("<script>{}</script>", FAKE_SESSION.replace("ELEMENT", "null"));
    (json!({ "i": index, "kind": "live", "url": "/live", "s": null }), fake)
}

/// The files of the runtime's live part a page asked for.
const LIVE_PARTS: &str = "performance.getEntriesByType('resource').map((it) => new URL(it.name).pathname).filter((it) => it.includes('rn-live'))";

// The split of the runtime: until the next page's live subtrees can begin the
// one on the screen stays and works, and what is done in it is kept.
#[test]
fn the_page_stays_until_the_next_ones_live_part_is_there() {
    let test = "the_page_stays_until_the_next_ones_live_part_is_there";
    let Some(site) = Site::start(test) else { return };
    // It is there when the test says.
    let part = format!(
        "globalThis.asked = true; await new Promise((go) => {{ globalThis.give = go; }});\n{}",
        rustnative_web::runtime::RUNTIME_LIVE_JS
    );
    site.server.set("/rn-live.js", Response::ok("text/javascript", part));
    let (live, fake) = held(0);
    site.page("/p", &fake, &[log(0, 0)]);
    site.page("/q", "", &[live, log(1, 5)]);
    site.page("/r", "", &[log(0, 7)]);
    let count = |page: &Page, index: usize, is: &str| {
        let shown = format!("document.getElementById('i{index}-count')?.textContent === '{is}'");
        page.wait_until(&shown, WAIT).unwrap();
    };
    for overtaken in [false, true] {
        let page = site.open("/p");
        assert_eq!(page.eval("typeof asked").unwrap(), "undefined", "no live subtree, no part");
        page.eval("import('/rn.js').then((rn) => { rn.go('/q'); }); null").unwrap();
        page.wait_until("globalThis.give", WAIT).unwrap();
        page.eval("document.getElementById('i0-add').click()").unwrap();
        count(&page, 0, "1");
        assert_eq!(page.eval("location.pathname").unwrap(), "/p");
        if overtaken {
            page.eval("import('/rn.js').then((rn) => rn.go('/r'))").unwrap();
            page.eval("give(); new Promise((done) => setTimeout(done, 200))").unwrap();
            assert_eq!(page.eval("location.pathname").unwrap(), "/r", "the later one stays");
            count(&page, 0, "7");
            assert_eq!(page.eval("sockets.length").unwrap(), 0);
        } else {
            page.eval("give()").unwrap();
            count(&page, 1, "5");
            page.wait_until("sockets.length === 1 && sockets[0].sent.length === 1", WAIT).unwrap();
        }
        page.back().unwrap();
        count(&page, 0, "1");
    }
}

// So does a page that is loaded anew, whose part and runtime are two files: a
// part that is missing, or never comes, is its live subtree's loss alone.
#[test]
fn a_live_part_that_does_not_come_leaves_the_rest_of_the_page() {
    let test = "a_live_part_that_does_not_come_leaves_the_rest_of_the_page";
    let Some(site) = Site::start_with(test, &["Fetch.enable"]) else { return };
    let (live, fake) = held(0);
    let told = "<script>globalThis.failures = []; document.addEventListener('rn:failure', ({ detail }) => failures.push(detail.island));</script>";
    site.page("/p", &format!("{told}{fake}"), &[log(0, 0)]);
    site.page("/q", &format!("{told}{fake}"), &[live, log(1, 5)]);
    let works = |page: &Page| {
        page.wait_until("document.getElementById('i1-count')?.textContent === '5'", WAIT).unwrap();
        page.eval("document.getElementById('i1-add').click()").unwrap();
        page.wait_until("document.getElementById('i1-count').textContent === '6'", WAIT).unwrap();
    };
    // It never comes: the browser is told to wait with it for good.
    let page = site.browser.page().unwrap();
    let held = json!({ "patterns": [{ "urlPattern": "*/rn-live*" }] });
    page.call("Fetch.enable", held.clone()).unwrap();
    page.call("Page.navigate", json!({ "url": site.server.url("/q") })).unwrap();
    works(&page);
    assert_eq!(page.eval("[failures, sockets.length]").unwrap(), json!([[], 0]));
    // Nor does it keep the page on the screen, by a link and on going back.
    let page = site.open("/p");
    page.call("Fetch.enable", held).unwrap();
    let go = |to: &str| {
        page.eval(&format!("import('/rn.js').then((rn) => {{ rn.go('{to}'); }}); null")).unwrap();
    };
    let counts = |is: &str| {
        let shown = format!("document.getElementById('i1-count')?.textContent === '{is}'");
        page.wait_until(&shown, WAIT).unwrap();
    };
    go("/q");
    works(&page);
    assert_eq!(page.eval("location.pathname").unwrap(), "/q");
    go("/p");
    page.wait_until("document.getElementById('i0-count')", WAIT).unwrap();
    page.eval("history.back()").unwrap();
    counts("6");
    assert_eq!(page.eval("location.pathname").unwrap(), "/q");
    assert_eq!(page.eval("[failures, sockets.length]").unwrap(), json!([[], 0]));

    // It is missing.
    let missing = Response { status: 404, ..Response::ok("text/plain", "") };
    site.server.set("/rn-live.js", missing);
    let page = site.open("/q");
    works(&page);
    assert_eq!(page.eval("failures").unwrap(), json!([0]));
    let marked = "document.querySelector('[data-rn-failed]').dataset.rnI";
    assert_eq!(page.eval(marked).unwrap(), "0");
    let page = site.open("/p");
    page.eval("import('/rn.js').then((rn) => rn.go('/q'))").unwrap();
    works(&page);
    assert_eq!(page.eval("failures").unwrap(), json!([0]));
    assert_eq!(page.eval("location.pathname").unwrap(), "/q");
}

// A page of an earlier build has that build's runtime, whose parts are beside
// it by the same name: never the ones of another.
#[test]
fn the_live_part_is_the_one_of_the_runtime_that_asks_for_it() {
    let test = "the_live_part_is_the_one_of_the_runtime_that_asks_for_it";
    let Some(site) = Site::start(test) else { return };
    let ours = [
        ("/_rn/rn.a1.js", rustnative_web::runtime::RUNTIME_JS),
        ("/_rn/rn-live.a1.js", rustnative_web::runtime::RUNTIME_LIVE_JS),
    ];
    for (path, script) in ours {
        site.server.set(path, Response::ok("text/javascript", script));
    }
    let (live, fake) = held(0);
    let config = json!({ "version": "v1" });
    site.page_of(&config, "/_rn/rn.a1.js", "/p", &fake, &[log(0, 0)]);
    site.page_of(&config, "/_rn/rn.a1.js", "/q", &fake, &[live]);
    let page = site.open("/q");
    page.wait_until("sockets.length === 1", WAIT).unwrap();
    assert_eq!(page.eval(LIVE_PARTS).unwrap(), json!(["/_rn/rn-live.a1.js"]));
    let page = site.open("/p");
    page.eval("import('/_rn/rn.a1.js').then((rn) => rn.go('/q'))").unwrap();
    page.wait_until("sockets.length === 1", WAIT).unwrap();
    assert_eq!(page.eval(LIVE_PARTS).unwrap(), json!(["/_rn/rn-live.a1.js"]));
}

#[test]
fn a_page_fetched_ahead_brings_its_live_part() {
    let Some(site) = Site::start("a_page_fetched_ahead_brings_its_live_part") else { return };
    let (live, _) = held(0);
    site.page("/r", "", &[log(0, 0)]);
    site.page("/q", "", &[live]);
    // A link in view is fetched ahead.
    site.page("/to-r", "<a href=\"/r\">r</a>", &[log(0, 0)]);
    site.page("/to-q", "<a href=\"/q\">q</a>", &[log(0, 0)]);
    let page = site.open("/to-r");
    let came = "performance.getEntriesByType('resource').some((it) => it.name.endsWith('/r'))";
    page.wait_until(came, WAIT).unwrap();
    page.eval("new Promise((done) => setTimeout(done, 200))").unwrap();
    assert_eq!(page.eval(LIVE_PARTS).unwrap(), json!([]), "a page without a live subtree");
    let page = site.open("/to-q");
    page.wait_until(&format!("{LIVE_PARTS}.length === 1"), WAIT).unwrap();
    assert_eq!(page.eval("location.pathname").unwrap(), "/to-q");
}

// Found by the review of the split: a link in view to a large file had it
// downloaded whole, as text, and a part that did not come was an error of a
// page the person had not gone to.
#[test]
fn a_link_in_view_costs_no_more_than_a_page() {
    let Some(site) = Site::start("a_link_in_view_costs_no_more_than_a_page") else { return };
    // What the runtime reads of what it fetches, and what nobody caught.
    let notes = "<script>globalThis.read = []; globalThis.uncaught = []; \
         for (const how of ['text', 'arrayBuffer', 'blob', 'bytes', 'json']) { \
           const of = Response.prototype[how]; \
           if (of) Response.prototype[how] = function () { read.push(new URL(this.url).pathname); return of.call(this); }; } \
         addEventListener('unhandledrejection', ({ reason }) => uncaught.push(String(reason)));</script>";
    let (live, _) = held(0);
    site.page("/q", "", &[live]);
    site.server.set("/notes.txt", Response::ok("text/plain", "of /rn-live.js"));
    let missing = Response { status: 503, ..Response::ok("text/plain", "") };
    site.server.set("/rn-live.js", missing);
    let links = |to: &str| format!("{notes}<a href=\"{to}\">it</a>");
    site.page("/to-notes", &links("/notes.txt"), &[log(0, 0)]);
    site.page("/to-q", &links("/q"), &[log(0, 0)]);
    let settled = |page: &Page, ahead: &str| {
        let fetched = format!(
            "import('/rn.js').then(({{ prefetched }}) => prefetched.get(location.origin + '{ahead}')).then((it) => it?.status === 200)"
        );
        page.wait_until(&fetched, WAIT).unwrap();
        page.eval("new Promise((done) => setTimeout(done, 300))").unwrap();
    };

    let page = site.open("/to-notes");
    settled(&page, "/notes.txt");
    assert_eq!(page.eval("read").unwrap(), json!([]), "a file is not read");
    assert_eq!(page.eval(LIVE_PARTS).unwrap(), json!([]));

    let page = site.open("/to-q");
    settled(&page, "/q");
    assert_eq!(page.eval("read").unwrap(), json!(["/q"]));
    page.wait_until(&format!("{LIVE_PARTS}.length === 1"), WAIT).unwrap();
    page.eval("new Promise((done) => setTimeout(done, 300))").unwrap();
    assert_eq!(page.eval("uncaught").unwrap(), json!([]), "a part that is missing");
}

// Web review, 12: a worker has neither the page's cookie nor its address, so
// the server refused each write, and `api/add` was beside the worker's script.
#[test]
fn a_subtree_in_a_worker_writes_to_its_pages_own_server() {
    let Some(site) = Site::start("a_subtree_in_a_worker_writes_to_its_pages_own_server") else {
        return;
    };
    // A module written in JavaScript: a click has it write, which changes
    // nothing of what it shows.
    let worker = r#"import * as rn from "/rn.js";
import wasm from "/rn-wasm.js";
const memory = new WebAssembly.Memory({ initial: 1 });
const at = 1024;
const put = (value) => { const text = new TextEncoder().encode(JSON.stringify(value)); new Uint8Array(memory.buffer).set(text, at); return text.length; };
const said = (length) => JSON.parse(new TextDecoder().decode(new Uint8Array(memory.buffer, 8192, length)));
const tell = new BroadcastChannel("worker");
let imports;
const exports = {
  memory, rn_alloc: () => 8192, rn_out: () => at, rn_deadline: () => -1, rn_pump: () => 0, rn_init: () => 1,
  rn_dispatch(length) { if (!said(length).traits) imports.rn.rn_request(1, at, put({ kind: "fetch", method: "POST", url: "api/add", headers: [], body: "1" })); },
  rn_complete(id, length) { tell.postMessage(said(length).body); },
  rn_view: () => put({ rules: [], element: { t: "button", k: "add", a: [["id", "i0-add"]], c: ["Add"] } }),
};
WebAssembly.instantiateStreaming = async (_, given) => { imports = given; return { instance: { exports } }; };
const real = fetch;
self.fetch = (url, init) => {
  if (init?.method === "POST") tell.postMessage([String(url), init.headers["x-csrf-token"] ?? null]);
  return real(url, init);
};
wasm(rn).wasmWorker();"#;
    let dev = rustnative_web::runtime::REBUILD_JS;
    site.server.set("/w/worker.js", Response::ok("text/javascript", worker));
    site.server.set("/w/said.wasm", Response::ok("application/wasm", ""));
    site.server.set("/notes/api/add", Response::ok("text/plain", "added"));
    site.server.set("/_rn/dev", Response::ok("text/event-stream", "retry: 60000\n\n"));
    site.server.set("/rebuild.js", Response::ok("text/javascript", dev));
    let subtree = json!({ "i": 0, "kind": "wasm", "component": "said", "m": "/w/said.wasm", "worker": "/w/worker.js", "fresh": true, "s": {} });
    let body = "<a id=\"cart\" href=\"/cart\">go</a><script>
        globalThis.told = [];
        new BroadcastChannel('worker').onmessage = ({ data }) => told.push(data);
      </script>";
    // In a development run the cookie needs no secure origin.
    site.page_of(&json!({ "version": "v1", "dev": true }), "/rn.js", "/notes/", body, &[subtree]);
    let cart = |is: &str| site.page("/cart", &format!("<h1>{is}</h1>"), &[]);
    cart("old");
    let page = site.open("/notes/");
    let address = site.server.url("/notes/api/add");
    fetched_ahead(&page, "cart", 1);
    click(&page, "add");
    assert_eq!(told(&page, 2), json!([[address, null], "added"]));

    // The page has a token since, by an answer of the server's.
    page.eval("document.cookie = 'dev-csrf=token; Path=/'").unwrap();
    fetched_ahead(&page, "cart", 2);
    cart("new");
    click(&page, "add");
    assert_eq!(
        told(&page, 4).as_array().unwrap()[2..],
        [json!([address, "token"]), json!("added")]
    );
    assert_eq!(gone_to(&page, "/cart"), "new", "what was fetched ahead of the write is old");
}

#[test]
fn a_subtree_whose_runtime_part_does_not_load_fails_alone() {
    let Some(site) = Site::start("a_subtree_whose_runtime_part_does_not_load_fails_alone") else {
        return;
    };
    // A runtime with nothing beside it.
    let runtime = rustnative_web::runtime::RUNTIME_JS;
    site.server.set("/other/rn.js", Response::ok("text/javascript", runtime));
    let subtree =
        json!({ "i": 0, "kind": "wasm", "component": "said", "m": "/said.wasm", "s": null });
    let gone = json!({ "i": 1, "kind": "client", "name": "gone", "m": "/gone.js", "fresh": true, "s": {} });
    let config = json!({ "version": "v1" });
    site.page_of(&config, "/other/rn.js", "/", "", &[subtree, gone, log(2, 0)]);
    let page = site.open("/");
    let failed = "[...document.querySelectorAll('[data-rn-failed]')].map((it) => it.getAttribute('data-rn-i')).join()";
    assert_eq!(page.eval(failed).unwrap(), "0,1", "as an island whose module is missing");
    page.eval("document.getElementById('i2-add').click()").unwrap();
    page.wait_until("document.getElementById('i2-count').textContent === '1'", WAIT).unwrap();
}

/// A clipboard of the page's own, which may refuse: never the browser's,
/// which is the person's.
const OWN_CLIPBOARD: &str = "Object.defineProperty(navigator, 'clipboard', { value: { \
       held: null, refuses: false, \
       async readText() { if (this.refuses) throw new Error('not allowed'); return this.held; }, \
       async writeText(text) { if (this.refuses) throw new Error('not allowed'); this.held = `${text}`; }, \
     } }), 0";

// Plan Task 3.10 step 2: storage and the clipboard of a subtree ran no suite.
#[test]
fn a_subtrees_storage_and_clipboard_keep_the_conformance_suites_promises() {
    let test = "a_subtrees_storage_and_clipboard_keep_the_conformance_suites_promises";
    let Some(site) = Site::start(test) else { return };
    site.server.set("/", Response::ok("text/html", "<!doctype html><title>t</title>"));
    let page = site.browser.page().unwrap();
    page.goto(&site.server.url("/")).unwrap();
    page.eval(OWN_CLIPBOARD).unwrap();
    let bridge = Arc::new(Bridge(page));
    let services = Services::default().with_storage(bridge.clone()).with_clipboard(bridge.clone());
    let host = Bridged { services, origin: site.server.origin() };
    assert_eq!(storage(&host), Outcome::Passed);
    assert_eq!(clipboard(&host), Outcome::Passed);

    // A value outlives the page; what the browser refuses is an error.
    host.block_on(bridge.set("kept".into(), (0..=u8::MAX).collect())).unwrap();
    bridge.0.goto(&site.server.url("/")).unwrap();
    let kept = host.block_on(bridge.get("kept".into())).unwrap();
    assert_eq!(kept, Some((0..=u8::MAX).collect()));
    let full = host.block_on(bridge.set("full".into(), vec![0; 11 << 20]));
    assert!(full.is_err(), "more than any browser keeps");
    bridge.0.eval(OWN_CLIPBOARD).unwrap();
    bridge.0.eval("navigator.clipboard.refuses = true").unwrap();
    let refused = host.block_on(bridge.read_text()).unwrap_err().to_string();
    assert!(refused.contains("not allowed"), "{refused}");
    assert!(host.block_on(bridge.write_text("a".into())).is_err());
}

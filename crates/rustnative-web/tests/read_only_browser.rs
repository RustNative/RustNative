//! A read-only control in a real browser, of each kind the shared suites have
//! (`rustnative_conformance::suites::read_only`): HTML holds a field a person
//! types in, and does nothing with `readonly` on the others.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::time::Duration;

use rustnative_conformance::suites::read_only::Kind;
use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_web::form::form;
use rustnative_web::page::{Page as WebPage, PageContext, render};
use rustnative_web::{Head, RequestInfo};
use rustnative_web_testing::{Page, Response, StaticServer, browser_or_skip, browser_with_or_skip};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(10);

/// The keys of the two controls of `kind`.
fn keys(kind: Kind) -> [String; 2] {
    ["open", "held"].map(|which| format!("{which}-{kind:?}").to_lowercase())
}

/// Two controls of each kind, one editable and one read-only, in a form.
struct Both;

impl Component for Both {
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
        Node::column("empty", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        // Each in a group of its own, for the radios.
        let controls = Kind::ALL.into_iter().flat_map(|kind| {
            let [open, held] = keys(kind);
            let of = |key: &str, value, read_only| {
                Node::column(format!("of-{key}"), [kind.node(key, value, read_only)])
            };
            let first = kind.first();
            [
                of(&open, &first, false),
                of(&held, &first, true),
                // One that is on, for what a tick posts.
                of(&format!("given-{held}"), &kind.given(), true),
            ]
        });
        form(context, "form", "/save", controls.collect::<Vec<_>>())
    }
}

fn markup() -> String {
    let mut request = RequestInfo::get("/");
    request.nonce = "n0nce".into();
    request.csrf = "t0ken".into();
    let head = Head::new("Read-only", "Controls that are read and not changed.");
    render(WebPage::new::<Both>(head, ()), &PageContext::new(Some(request))).html
}

/// The page, with the runtime or with no script at all.
fn open(browser: &rustnative_web_testing::Browser, server: &StaticServer, runtime: bool) -> Page {
    let mut html = markup();
    assert!(!html.contains("<script"), "a page with no island has none: {html}");
    if runtime {
        let scripts = "<script type=\"application/json\" id=\"rn-data\">{}</script>\
                       <script type=\"module\" src=\"/rn.js\"></script></body>";
        html = html.replace("</body>", scripts);
        server.set("/rn.js", Response::ok("text/javascript", rustnative_web::runtime::RUNTIME_JS));
    }
    server.set("/", Response::ok("text/html; charset=utf-8", html));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    if runtime {
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    }
    // What a host of an island hears, which listens below the document.
    page.eval(
        "globalThis.heard = []; \
         for (const type of ['input', 'change']) document.body.addEventListener(type, ({ target }) => heard.push(target.id)); \
         globalThis.shown = (id) => { const it = document.getElementById(id); \
           return it.type === 'checkbox' || it.type === 'radio' ? it.checked : it.localName === 'select' ? it.selectedIndex : it.value; }; \
         globalThis.posted = () => [...new FormData(document.querySelector('form'))].filter(([name]) => name !== '_csrf'); 0",
    )
    .unwrap();
    page
}

/// What a person does to change the control `key` of `kind`, with real input.
fn change(page: &Page, kind: Kind, key: &str) {
    let selector = format!("#{key}");
    let press = |key: &str, code: &str, number: u32, text: &str| {
        for (kind, text) in [("keyDown", text), ("keyUp", "")] {
            let mut event = json!({
                "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": number,
            });
            if !text.is_empty() {
                event["text"] = text.into();
            }
            page.call("Input.dispatchKeyEvent", event).unwrap();
        }
    };
    match kind {
        Kind::Text | Kind::Masked | Kind::Multiline => {
            page.click(&selector).unwrap();
            // One letter stays: a masked field starts empty in the page.
            page.type_text("cd").unwrap();
            press("Backspace", "Backspace", 8, "");
        }
        Kind::Number => {
            page.click(&selector).unwrap();
            press("ArrowUp", "ArrowUp", 38, "");
        }
        Kind::Date => {
            page.focus(&selector).unwrap();
            press("ArrowUp", "ArrowUp", 38, "");
        }
        Kind::Checkbox | Kind::Toggle | Kind::Radio => {
            page.focus(&selector).unwrap();
            press(" ", "Space", 32, " ");
            // A second press takes the first one back.
            if kind == Kind::Radio {
                page.click(&selector).unwrap();
            }
        }
        Kind::Slider => {
            // Its middle is where it is: a press at its start, and a key.
            let (_, y) = page.center(&selector).unwrap();
            let x = page
                .eval(&format!("document.getElementById('{key}').getBoundingClientRect().x + 4"))
                .unwrap()
                .as_f64()
                .unwrap();
            page.mouse("mousePressed", x, y, 1).unwrap();
            page.mouse("mouseReleased", x, y, 1).unwrap();
            press("ArrowRight", "ArrowRight", 39, "");
        }
        // To the item that begins so.
        Kind::Select => {
            page.focus(&selector).unwrap();
            press("b", "KeyB", 66, "b");
        }
        Kind::ListBox => {
            page.focus(&selector).unwrap();
            press("ArrowUp", "ArrowUp", 38, "");
            press("Home", "Home", 36, "");
            press("b", "KeyB", 66, "b");
        }
    }
    // A field that was changed says so once more as it is left: here, and not
    // while the next control is tried.
    page.eval("document.activeElement.blur(); 0").unwrap();
}

fn shown(page: &Page, key: &str) -> Value {
    page.eval(&format!("shown('{key}')")).unwrap()
}

/// Changes every control; what is wrong with one that is read-only, if it
/// may show nothing else.
fn change_all(page: &Page) -> Vec<String> {
    let mut problems = Vec::new();
    for kind in Kind::ALL {
        for key in keys(kind) {
            let before = shown(page, &key);
            page.eval("heard.length = 0").unwrap();
            change(page, kind, &key);
            let (after, heard) = (shown(page, &key), page.eval("heard").unwrap());
            let changed = after != before && heard != json!([]);
            if key.starts_with("open") {
                assert!(changed, "{key} takes a change: {before} to {after}, heard {heard}");
            } else if after != before || heard != json!([]) {
                problems.push(format!("{key}: {before} to {after}, heard {heard}"));
            }
        }
    }
    problems
}

#[test]
fn a_read_only_control_takes_no_change_in_a_page_with_the_runtime() {
    let name = "a_read_only_control_takes_no_change_in_a_page_with_the_runtime";
    let Some(browser) = browser_with_or_skip(name, &["Input.dispatchKeyEvent"]) else { return };
    let server = StaticServer::start().unwrap();
    let page = open(&browser, &server, true);
    assert_eq!(change_all(&page), Vec::<String>::new());

    // A press on its text is one on the box.
    page.eval("document.getElementById('held-checkbox').closest('label').click()").unwrap();
    assert_eq!(shown(&page, "held-checkbox"), json!(false));
    // The page itself gives it another value, and it holds that one.
    page.eval(
        "document.getElementById('held-slider').setAttribute('value', '9'); \
         document.getElementById('held-slider').value = '9'",
    )
    .unwrap();
    change(&page, Kind::Slider, "held-slider");
    assert_eq!(shown(&page, "held-slider"), json!("9"));

    // Each is still in the way of the Tab key.
    page.eval(
        "document.activeElement.blur(); globalThis.met = new Set(); \
               document.addEventListener('focusin', ({ target }) => met.add(target.id)); 0",
    )
    .unwrap();
    // A date has three stops.
    for _ in 0..Kind::ALL.len() * 3 + 9 {
        page.press("Tab").unwrap();
    }
    for [_, held] in Kind::ALL.map(keys) {
        assert_eq!(page.eval(&format!("met.has('{held}')")).unwrap(), json!(true), "{held}");
    }
}

#[test]
fn a_control_that_turns_read_only_while_it_is_shown_is_held_until_it_is_not() {
    let name = "a_control_that_turns_read_only_while_it_is_shown_is_held_until_it_is_not";
    let Some(browser) = browser_with_or_skip(name, &["Input.dispatchKeyEvent"]) else { return };
    let server = StaticServer::start().unwrap();
    let page = open(&browser, &server, true);
    // What the runtime patches: each control as the page has it, and as the
    // page has its read-only twin, under the first one's names.
    page.eval(
        "import('/rn.js').then((rn) => { \
           const read = (dom) => dom.nodeType === 3 ? dom.data : \
             { t: dom.localName, a: [...dom.attributes].map(({ name, value }) => [name, value]), c: [...dom.childNodes].map(read) }; \
           const own = ['id', 'name', 'aria-label', 'aria-labelledby']; \
           const views = {}; \
           globalThis.turn = (id, twin, held) => { \
             const dom = document.getElementById(id); \
             const [open, other] = views[id] ??= [read(dom), read(document.getElementById(twin))]; \
             const names = open.a.filter(([name]) => own.includes(name)); \
             const closed = { ...other, a: [...names, ...other.a.filter(([name]) => !own.includes(name))] }; \
             const same = rn.patch(dom, held ? open : closed, held ? closed : open) === dom; \
             return same && document.getElementById(id) === dom; }; \
           return 0; })",
    )
    .unwrap();
    for kind in Kind::ALL {
        let [open, held] = keys(kind);
        for read_only in [true, false] {
            let turned = page.eval(&format!("turn('{open}', '{held}', {read_only})")).unwrap();
            assert_eq!(turned, json!(true), "{open} is the same element");
            let before = shown(&page, &open);
            page.eval("heard.length = 0").unwrap();
            change(&page, kind, &open);
            let (after, heard) = (shown(&page, &open), page.eval("heard").unwrap());
            if read_only {
                assert_eq!((after, heard), (before, json!([])), "{open} is read-only now");
            } else {
                assert!(after != before && heard != json!([]), "{open}: {after}, heard {heard}");
            }
        }
    }
}

// Without JavaScript nothing holds a tick or a slider: a form posted what the
// person had made of it.
#[test]
fn a_form_posts_a_read_only_control_as_the_page_gave_it() {
    let name = "a_form_posts_a_read_only_control_as_the_page_gave_it";
    let Some(browser) = browser_with_or_skip(name, &["Input.dispatchKeyEvent"]) else { return };
    let server = StaticServer::start().unwrap();
    for runtime in [false, true] {
        let page = open(&browser, &server, runtime);
        let held = |page: &Page| {
            let mut pairs: Vec<(String, String)> =
                serde_json::from_value(page.eval("posted()").unwrap()).unwrap();
            pairs.retain(|(name, _)| name.contains("held"));
            pairs.sort();
            pairs
        };
        let given = held(&page);
        let of = |name: &str| {
            let found = given.iter().find(|(key, _)| key == name);
            found.map(|(_, value)| value.as_str())
        };
        // What is off posts nothing, as in any form.
        assert_eq!(of("held-checkbox"), None);
        for (name, value) in [
            ("held-text", "ab"),
            ("held-number", "5"),
            ("held-slider", "5"),
            ("held-select", "1"),
            ("held-listbox", "1"),
            ("held-date", "2026-03-15"),
            ("given-held-checkbox", "on"),
            ("given-held-toggle", "on"),
            ("of-given-held-radio", "given-held-radio"),
            ("given-held-slider", "9"),
        ] {
            assert_eq!(of(name), Some(value), "{name} of {given:?}");
        }
        let changed = change_all(&page);
        let changed: Vec<_> = changed.iter().filter_map(|key| key.split(':').next()).collect();
        // Without a script a person can still tick and slide, and see it so. A
        // select has nothing else to choose.
        let without = ["held-checkbox", "held-radio", "held-toggle", "held-slider"];
        assert_eq!(changed, if runtime { &[][..] } else { &without[..] });
        for key in ["checkbox", "toggle"] {
            change(&page, Kind::Checkbox, &format!("given-held-{key}"));
        }
        assert_eq!(held(&page), given, "with the runtime: {runtime}");
    }
}

#[test]
fn a_browser_tells_assistive_technology_which_control_is_read_only() {
    let name = "a_browser_tells_assistive_technology_which_control_is_read_only";
    let Some(browser) = browser_with_or_skip(name, &["Accessibility.enable"]) else { return };
    let server = StaticServer::start().unwrap();
    let page = open(&browser, &server, false);
    let tree = page.accessibility_tree().unwrap();
    for kind in Kind::ALL {
        for (key, read_only) in keys(kind).into_iter().zip([false, true]) {
            let node = tree
                .iter()
                .find(|node| !node.ignored && node.name == key && node.role != "StaticText")
                .unwrap_or_else(|| panic!("nothing is called {key}: {tree:?}"));
            let says = |property: &str| {
                node.properties.iter().any(|(name, value)| name == property && value == "true")
            };
            let told = match kind {
                Kind::Text | Kind::Masked | Kind::Multiline => says("readonly"),
                // ARIA has no read-only radio: it is one that cannot be used now.
                Kind::Radio => says("disabled"),
                // Chromium's own list has `readonly` of a text field alone. Of
                // these it says whether assistive technology may set the value,
                Kind::Number | Kind::Slider | Kind::Date => !says("settable"),
                // and of these nothing: what the page says is all there is.
                Kind::Checkbox | Kind::Toggle | Kind::Select | Kind::ListBox => {
                    let said = format!("document.getElementById('{key}').ariaReadOnly");
                    page.eval(&said).unwrap() == json!("true")
                }
            };
            assert_eq!(told, read_only, "{key}: {node:?}");
        }
    }
}

#[test]
fn a_read_only_fields_text_is_selected_for_a_copy() {
    let Some(browser) = browser_or_skip("a_read_only_fields_text_is_selected_for_a_copy") else {
        return;
    };
    let server = StaticServer::start().unwrap();
    let page = open(&browser, &server, true);
    for key in ["held-text", "held-multiline"] {
        // Not the session's own clipboard: the selection, and that the page
        // refuses no copy of it.
        let copied = page
            .eval(&format!(
                "(() => {{ const field = document.getElementById('{key}'); field.focus(); field.select(); \
                 return [field.value.slice(field.selectionStart, field.selectionEnd), \
                         field.dispatchEvent(new ClipboardEvent('copy', {{ bubbles: true, cancelable: true }}))]; }})()"
            ))
            .unwrap();
        assert_eq!(copied, json!(["ab", true]), "{key}");
    }
}

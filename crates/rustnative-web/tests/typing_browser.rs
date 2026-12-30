//! Typing in editors that draw their own text, in a real browser without an
//! `EditContext` (as Safari and Firefox are), where a hidden field takes what
//! is typed: where that field lies, and that no order of what a keyboard, the
//! pointer and the focus do loses a letter.

#![allow(clippy::unwrap_used, reason = "a failed step in an integration test is the test failing")]

use std::time::Duration;

use rustnative_web_testing::{
    Browser, Page, Response, StaticServer, browser_or_skip, browser_with_or_skip,
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(10);
const EDITORS: &str = include_str!("fixtures/typing/editors.js");
const RANDOM: &str = include_str!("fixtures/typing/random.js");
const REMOVED: &str = include_str!("fixtures/typing/removed.js");
const SECRET: &str = include_str!("fixtures/typing/secret.js");

/// A page with the island `module` in `state`, as `host`.
fn island(browser: &Browser, module: &str, state: &Value) -> (StaticServer, Page) {
    let server = StaticServer::start().unwrap();
    for (path, script) in [
        ("/rn.js", rustnative_web::runtime::RUNTIME_JS),
        ("/rn-live.js", rustnative_web::runtime::RUNTIME_LIVE_JS),
        ("/m.js", module),
    ] {
        server.set(path, Response::ok("text/javascript", script));
    }
    let island = json!({ "i": 0, "kind": "client", "name": "editors", "m": "/m.js", "fresh": true, "persist": state.get("persist"), "s": state });
    let data = json!({ "config": { "version": "v1" }, "islands": [island] });
    let html = format!(
        "<!doctype html><html lang=\"en\" data-rn-build=\"v1\"><head><title>editors</title>\
         <link rel=\"icon\" href=\"data:,\"><style>body{{margin:0}}{}</style></head>\
         <body><div data-rn-i=\"0\"></div>\
         <script type=\"application/json\" id=\"rn-data\">{data}</script>\
         <script type=\"module\" src=\"/rn.js\"></script></body></html>",
        rustnative_web::css::BASE_CSS
    );
    server.set("/", Response::ok("text/html; charset=utf-8", html));
    let page = browser.page().unwrap();
    page.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).unwrap();
    let without = "delete HTMLElement.prototype.editContext; delete globalThis.EditContext;";
    page.goto(&server.url("/")).unwrap();
    // Safari has none to take away, and its driver no such call.
    if page.eval("'EditContext' in globalThis").unwrap() == true {
        page.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": without })).unwrap();
        page.goto(&server.url("/")).unwrap();
    }
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.eval("(async () => { globalThis.host = (await import('/rn.js')).islands[0]; })()")
        .unwrap();
    (server, page)
}

/// The page with the two editors of [`EDITORS`].
fn editors(browser: &Browser) -> (StaticServer, Page) {
    let state = json!({
        "text": ["", ""], "composed": ["", ""], "gone": [false, false], "elsewhere": 0, "heard": 0,
        "focus": null,
    });
    let (server, page) = island(browser, EDITORS, &state);
    page.eval(
        "(() => { globalThis.editor = document.getElementById('i0-e0'); \
           globalThis.shows = async (text) => { host.deliver((state) => { state.text[0] = text; }); \
             await new Promise((done) => setTimeout(done, 5)); }; })()",
    )
    .unwrap();
    (server, page)
}

// U41b round 4, 1: the field that lay at the end of a scrolled editor kept the
// room there, and the shorter text was out of sight.
#[test]
fn a_scrolled_editor_shows_its_text_when_that_gets_shorter() {
    let Some(browser) = browser_or_skip("a_scrolled_editor_shows_its_text_when_that_gets_shorter")
    else {
        return;
    };
    let (_server, page) = editors(&browser);
    page.eval(
        "editor.style.cssText = 'height:100px;overflow:auto;flex:none'; \
         editor.firstChild.style.cssText = 'white-space:pre;flex:none;line-height:20px'",
    )
    .unwrap();
    // Whether the caret is named, whether the editor has the focus still, and
    // whether a word was begun in it that no browser ends (the last one: its
    // field stays).
    for (named, stays, open) in
        [(false, true, false), (true, true, false), (false, false, false), (false, false, true)]
    {
        let shown = page
            .eval(&format!(
                "(async () => {{ \
                   host.carets = new Map({named} ? [['e0', [0, 75, 1, 20]]] : []); \
                   await shows('x\\n'.repeat(200)); \
                   editor.focus(); editor.scrollTop = 99999; host.edit(); \
                   const before = editor.scrollTop; \
                   if ({open}) editor.shadowRoot.firstChild.dispatchEvent( \
                     new CompositionEvent('compositionstart', {{ bubbles: true, composed: true }})); \
                   if (!{stays}) document.activeElement.blur(); \
                   host.release(); await shows('new'); \
                   return [before > 3000, editor.scrollTop, editor.scrollHeight]; }})()"
            ))
            .unwrap();
        assert_eq!(shown, json!([true, 0, 100]), "named {named}, focused {stays}, begun {open}");
    }
    // Shorter without a render, as in a window that gets wider: a field that is
    // left, also in the middle of a word, or that was pressed and got no focus
    // (from a host that has ended, or as the browser made a scroll of the press
    // or the page kept the focus from it, or gave it to another), keeps no room
    // for that long. Nor does one that was pressed with the focus in it, and
    // then left.
    for how in ["left", "drawn", "begun", "pointercancel", "click", "again", "other", "ended"] {
        let shown = page
            .eval(&format!(
                "(async () => {{ \
                   const how = '{how}'; const text = editor.firstChild.style; \
                   document.activeElement.blur(); text.lineHeight = '20px'; \
                   await shows('x\\n'.repeat(200)); editor.scrollTop = 99999; \
                   const before = editor.scrollTop; \
                   editor.dispatchEvent(new PointerEvent('pointerdown', {{ bubbles: true }})); \
                   if (how === 'ended') host.end(); \
                   else if (how === 'other') document.getElementById('i0-e1').focus(); \
                   else if (/^[pc]/.test(how)) editor.dispatchEvent(new PointerEvent(how, {{ bubbles: true }})); \
                   else editor.focus({{ preventScroll: true }}); \
                   if (how === 'again') editor.dispatchEvent(new PointerEvent('pointerdown', {{ bubbles: true }})); \
                   if (how === 'begun') editor.shadowRoot.firstChild.dispatchEvent( \
                     new CompositionEvent('compositionstart', {{ bubbles: true, composed: true }})); \
                   document.activeElement.blur(); \
                   if (!/^(left|begun|ended)/.test(how)) host.edit(); \
                   text.lineHeight = '0'; \
                   return [before > 3000, editor.scrollTop, editor.scrollHeight]; }})()"
            ))
            .unwrap();
        assert_eq!(shown, json!([true, 0, 100]), "without a render: {how}");
    }
}

// U41b round 4, 4: the first letter in a wide editor whose caret is not known
// scrolled its list back to the side the editor begins at.
#[test]
fn a_wide_editor_stays_where_it_is_scrolled_to() {
    let Some(browser) = browser_or_skip("a_wide_editor_stays_where_it_is_scrolled_to") else {
        return;
    };
    let (_server, page) = editors(&browser);
    for (direction, to) in [("ltr", 900), ("rtl", -900)] {
        page.eval(&format!(
            "document.activeElement.blur(); \
             host.root.style.cssText = \
               'flex:none;width:300px;height:200px;overflow:auto;border:7px solid;direction:{direction}'; \
             editor.style.cssText = 'width:2000px;height:900px;flex:none'; \
             editor.focus({{ preventScroll: true }}); \
             host.root.scrollLeft = {to}; host.root.scrollTop = 300; host.edit()"
        ))
        .unwrap();
        // Several: Safari went a pixel on with each.
        for (letter, text) in [("a", "a"), ("b", "ab"), ("c", "abc")] {
            page.call("Input.insertText", json!({ "text": letter })).unwrap();
            page.wait_until(&format!("host.state.text[0] === '{text}'"), WAIT).unwrap();
        }
        // A scroll, if there is one, comes soon. No frame is waited for: none
        // is drawn while the screen is locked.
        let at = page
            .eval(
                "new Promise((done) => setTimeout(() => \
                   done([host.root.scrollLeft, host.root.scrollTop]), 100))",
            )
            .unwrap();
        assert_eq!(at, json!([to, 300]), "{direction}");
        // Safari shows a caret with the pixel before it, and went on by one
        // with each letter.
        let inside = page
            .eval(
                "editor.shadowRoot.firstChild.getBoundingClientRect().x \
                   > host.root.getBoundingClientRect().x + host.root.clientLeft",
            )
            .unwrap();
        assert_eq!(inside, json!(true), "{direction}");
        page.eval("shows('')").unwrap();
    }
}

// U41b, iPhone round 3, 1: an editor low on the page stayed under the
// keyboard until the first letter. Safari shows a field over it as that gets
// the focus, but none that is wholly transparent, nor one that is given the
// focus again without a scroll in the meantime.
#[test]
fn safari_can_show_the_hidden_field_over_its_keyboard() {
    let Some(browser) = browser_or_skip("safari_can_show_the_hidden_field_over_its_keyboard")
    else {
        return;
    };
    let (_server, page) = editors(&browser);
    let seen = page
        .eval(
            "(async () => { \
               editor.focus(); \
               const field = editor.shadowRoot.firstChild; \
               const { opacity, caretColor } = getComputedStyle(field); \
               let again = 0; \
               field.focus = () => { again++; }; \
               host.edit(); await shows('drawn'); \
               editor.click(); await shows('drawn again'); \
               return [opacity > .01 && opacity < .05, caretColor, again, \
                 document.activeElement === editor]; })()",
        )
        .unwrap();
    assert_eq!(seen, json!([true, "rgba(0, 0, 0, 0)", 0, true]));
}

// U41b, iPhone round 3, 2: an editor that is scrolled sideways itself went on
// by a pixel with each letter or two, at any place where text is before it.
#[test]
fn a_letter_does_not_scroll_an_editor_sideways() {
    let Some(browser) = browser_or_skip("a_letter_does_not_scroll_an_editor_sideways") else {
        return;
    };
    let (_server, page) = editors(&browser);
    for (direction, places) in [("ltr", [0, 600, 1700]), ("rtl", [0, -600, -1700])] {
        for to in places {
            let lies = page
                .eval(&format!(
                    "(() => {{ document.activeElement.blur(); \
                       editor.style.cssText = \
                         'flex:none;width:300px;height:100px;overflow:auto;direction:{direction}'; \
                       editor.firstChild.style.cssText = 'flex:none;width:2000px;height:20px'; \
                       editor.scrollLeft = {to}; \
                       editor.focus({{ preventScroll: true }}); host.edit(); \
                       const x = editor.shadowRoot.firstChild.getBoundingClientRect().x \
                         - editor.getBoundingClientRect().x; \
                       return [editor.scrollLeft, x >= 1 && x < 299]; }})()"
                ))
                .unwrap();
            assert_eq!(lies, json!([to, true]), "{direction} at {to}");
        }
    }
}

// U41b's editors with U20c's rule for what stops scrolling: nothing moves an
// editor that a person types or composes in, however it or the window changes,
// for as long as it scrolls. What stops it, as the window gets another size,
// puts it at its start; its hidden field stayed behind, and the next letter
// scrolled it back there, where nobody could scroll it.
#[test]
fn an_editor_that_is_typed_in_moves_only_when_it_stops_scrolling() {
    const NAME: &str = "an_editor_that_is_typed_in_moves_only_when_it_stops_scrolling";
    let needs = ["Emulation.setDeviceMetricsOverride", "Input.imeSetComposition"];
    let Some(browser) = browser_with_or_skip(NAME, &needs) else { return };
    let (_server, page) = editors(&browser);
    let size = |width: u32, height: u32| {
        let metrics =
            json!({ "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false });
        page.call("Emulation.setDeviceMetricsOverride", metrics).unwrap();
        page.eval("settled()").unwrap();
    };
    let types = |text: &str| {
        page.call("Input.insertText", json!({ "text": text })).unwrap();
        page.eval("settled()").unwrap();
    };
    let composes = |text: &str| {
        let end = text.chars().count();
        let word = json!({ "text": text, "selectionStart": end, "selectionEnd": end });
        page.call("Input.imeSetComposition", word).unwrap();
        page.eval("settled()").unwrap();
    };
    page.eval(
        "(() => { \
           const sheet = new CSSStyleSheet(); \
           sheet.replaceSync('#i0-e0 { height: 100px; flex: none; overflow: auto } \
             #i0-e0 > * { white-space: pre-wrap; flex: none; line-height: 20px } \
             @media (max-width: 500px) { #i0-e0 { overflow: hidden } } \
             @media (min-width: 1200px) { #i0-e0 { overflow: visible } }'); \
           document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet]; \
           globalThis.settled = async () => { \
             for (let frame = 0; frame < 3; frame++) await new Promise(requestAnimationFrame); \
             await new Promise((done) => setTimeout(done, 5)); }; \
           globalThis.tall = async (height) => { editor.style.height = height; await settled(); }; \
           globalThis.lines = async (count) => { await shows('x\\n'.repeat(count)); await settled(); }; \
           globalThis.begin = async (caret) => { \
             document.activeElement.blur(); await lines(200); \
             host.carets = new Map(caret === null ? [] : [['e0', [0, caret, 1, 20]]]); \
             editor.focus({ preventScroll: true }); editor.scrollTop = 1000; await settled(); }; \
         })()",
    )
    .unwrap();
    // How far the editor and the page are scrolled, how far down in the editor
    // the field is that is typed in, whether the focus is the editor's still,
    // and what was typed.
    let seen = || {
        page.eval(
            "(() => { \
               const at = (element) => element.getBoundingClientRect().top; \
               const { text: [text], composed: [composed] } = host.state; \
               return [editor.scrollTop, scrollY, \
                 Math.round(at(editor.shadowRoot.firstChild) - at(editor)), \
                 document.activeElement === editor, text.replaceAll('x\\n', '') + '|' + composed]; })()",
        )
        .unwrap()
    };
    // The caret the component names, or none: the field is at the first of the
    // editor that can be seen then.
    for (caret, field) in [(Some(40), 40), (None, 0)] {
        let is = |scrolled: i64, typed: &str, when: &str| {
            assert_eq!(seen(), json!([scrolled, 0, field, true, typed]), "{caret:?}: {when}");
        };
        let begin = || page.eval(&format!("begin({})", json!(caret))).unwrap();
        size(800, 700);
        begin();
        types("a");
        is(1000, "a|", "typed");
        composes("に");
        is(1000, "a|に", "composing");
        page.eval("tall('160px')").unwrap();
        is(1000, "a|に", "higher");
        page.eval("tall('60px')").unwrap();
        is(1000, "a|に", "lower");
        size(600, 400);
        is(1000, "a|に", "in a smaller window");
        composes("にほ");
        is(1000, "a|にほ", "composing on");
        types("日本");
        is(1000, "a日本|", "committed");
        for count in [100, 300] {
            page.eval(&format!("lines({count})")).unwrap();
            is(1000, "|", "other text");
        }
        page.eval("tall('')").unwrap();
        for width in [400, 1300] {
            for word in [false, true] {
                size(800, 700);
                begin();
                types("a");
                if word {
                    composes("に");
                }
                is(1000, if word { "a|に" } else { "a|" }, "before it stops");
                size(width, 700);
                is(0, if word { "a|に" } else { "a|" }, "stopped");
                if word {
                    composes("にほ");
                    is(0, "a|にほ", "stopped, composing on");
                    types("日本");
                    is(0, "a日本|", "stopped, committed");
                } else {
                    types("b");
                    is(0, "ab|", "stopped, typed on");
                }
                size(800, 700);
                types("c");
                is(0, if word { "a日本c|" } else { "abc|" }, "scrolls again");
            }
        }
    }
}

// The same with a box around the editor, which stops scrolling for it: the
// field of an editor whose caret is not known lay at the first of it that was
// seen. In the page, and in a shadow root that is not the runtime's.
#[test]
fn an_editor_is_typed_in_at_the_start_of_a_box_that_stopped_scrolling() {
    const NAME: &str = "an_editor_is_typed_in_at_the_start_of_a_box_that_stopped_scrolling";
    let needs = ["Emulation.setDeviceMetricsOverride"];
    let Some(browser) = browser_with_or_skip(NAME, &needs) else { return };
    let (_server, page) = editors(&browser);
    let size = |width: u32| {
        let metrics =
            json!({ "width": width, "height": 700, "deviceScaleFactor": 1, "mobile": false });
        page.call("Emulation.setDeviceMetricsOverride", metrics).unwrap();
        page.eval("settled()").unwrap();
    };
    page.eval(
        "(async () => { \
           const sheet = new CSSStyleSheet(); \
           sheet.replaceSync('.box { height: 200px; flex: none; overflow: auto } \
             @media (max-width: 500px) { .box { overflow: hidden } } \
             @media (min-width: 1200px) { .box { overflow: visible } }'); \
           document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet]; \
           globalThis.settled = async () => { \
             for (let frame = 0; frame < 3; frame++) await new Promise(requestAnimationFrame); \
             await new Promise((done) => setTimeout(done, 5)); }; \
           const rn = await import('/rn.js'); \
           await rn.defineElement('x-ed', (await import('/m.js')).default, structuredClone(host.state)); \
           globalThis.begin = async (shadow) => { \
             globalThis.box?.remove(); \
             globalThis.box = document.createElement('div'); \
             box.className = 'box'; document.body.prepend(box); \
             const own = document.createElement('x-ed'); \
             if (shadow) box.appendChild(document.createElement('div')).attachShadow({ mode: 'open' }).append(own); \
             else box.append(own); \
             await settled(); \
             globalThis.typed = own.querySelector('[role=textbox]'); \
             typed.style.cssText = 'position:relative;flex:none;height:3000px'; \
             typed.focus({ preventScroll: true }); box.scrollTop = 1000; \
             await settled(); own.island.edit(); }; })()",
    )
    .unwrap();
    let types = |text: &str| {
        page.call("Input.insertText", json!({ "text": text })).unwrap();
        page.eval("settled()").unwrap();
        page.eval("[box.scrollTop, scrollY, typed.textContent]").unwrap()
    };
    for shadow in [false, true] {
        for width in [400, 1300] {
            size(800);
            page.eval(&format!("begin({shadow})")).unwrap();
            assert_eq!(types("a"), json!([1000, 0, "a"]), "{shadow}, scrolled");
            size(width);
            assert_eq!(types("b"), json!([0, 0, "ab"]), "{shadow}, stopped at {width}");
            size(800);
            assert_eq!(types("c"), json!([0, 0, "abc"]), "{shadow}, scrolls again");
        }
    }
}

// U41b, iPhone round 3, 3: to end a word that was given up, Safari gives its
// field the focus and shows it: an editor that was scrolled went back to its
// start, for the field had been put there. It stays where it was seen, but in
// the half of the window that no keyboard covers.
#[test]
fn a_field_that_was_given_up_is_in_sight_and_keeps_no_room() {
    let Some(browser) = browser_or_skip("a_field_that_was_given_up_is_in_sight_and_keeps_no_room")
    else {
        return;
    };
    let (_server, page) = editors(&browser);
    for (how, down) in [("pressed", 0), ("left", 0), ("pressed", 60), ("left", 60)] {
        let shown = page
            .eval(&format!(
                "(async () => {{ \
                   editor.style.cssText = \
                     'height:100px;overflow:auto;flex:none;margin-top:{down}vh'; \
                   editor.firstChild.style.cssText = 'white-space:pre;flex:none;line-height:20px'; \
                   await shows('x\\n'.repeat(200)); \
                   editor.scrollTop = 2000; editor.focus({{ preventScroll: true }}); host.edit(); \
                   const field = editor.shadowRoot.firstChild; \
                   const was = field.getBoundingClientRect().y; \
                   field.dispatchEvent(new CompositionEvent('compositionstart', \
                     {{ bubbles: true, composed: true }})); \
                   if ('{how}' === 'left') document.activeElement.blur(); \
                   else editor.dispatchEvent(new PointerEvent('pointerdown', {{ bubbles: true }})); \
                   host.edit(); \
                   const {{ y, x }} = field.getBoundingClientRect(); \
                   const seen = [field.isConnected, field !== editor.shadowRoot.firstChild, \
                     x === 0 && Math.abs(y - Math.min(was, innerHeight / 2)) < 1]; \
                   field.focus(); \
                   const top = editor.scrollTop; \
                   document.activeElement.blur(); \
                   host.release(); await shows('new'); \
                   return [...seen, top, editor.scrollHeight]; }})()"
            ))
            .unwrap();
        assert_eq!(shown, json!([true, true, true, 2000, 100]), "{how}, {down} down");
    }
}

// U41b round 6: the hidden field was where the caret was before a press as the
// press gave it the focus, and Safari's page went there. It lies in sight by
// then: at the caret, if that can be seen, or at the first of the editor that
// can. A caret that is named after the press is followed again.
#[test]
fn a_press_finds_the_hidden_field_in_sight() {
    let Some(browser) = browser_or_skip("a_press_finds_the_hidden_field_in_sight") else {
        return;
    };
    let (_server, page) = editors(&browser);
    page.eval(
        "host.root.style.cssText = 'padding:2000px 0 3000px;height:auto'; \
         editor.style.cssText = 'flex:none;height:2500px'; \
         globalThis.lies = () => Math.round(editor.shadowRoot.firstChild.getBoundingClientRect().y); \
         globalThis.inside = () => lies() >= 0 && lies() + 20 <= innerHeight; \
         addEventListener('focusin', () => { globalThis.met = editor.shadowRoot && lies(); }, true)",
    )
    .unwrap();
    // The press comes from another editor, whose caret says nothing of this one's.
    page.eval("(host.caret('e1', [1, 2, 3, 4]), 0)").unwrap();
    // What the caret was: not known, or far above, in sight or far below, in
    // the editor's own measure. Its top is 900 above the window. The field is
    // where the press is: Safari scrolls the page so that it is seen over the
    // keyboard, and with it what was pressed.
    for caret in ["null", "5", "1000", "2300"] {
        page.eval(&format!(
            "(() => {{ document.getElementById('i0-e1').focus({{ preventScroll: true }}); \
               const caret = {caret}; if (caret) host.caret('e0', [20, caret, 1, 14]); \
               scrollTo(0, scrollY + editor.getBoundingClientRect().top + 900); \
               globalThis.was = scrollY; }})()"
        ))
        .unwrap();
        let left = page.eval("editor.getBoundingClientRect().left + 40").unwrap().as_f64().unwrap();
        page.mouse("mouseMoved", left, 200.0, 0).unwrap();
        page.mouse("mousePressed", left, 200.0, 1).unwrap();
        page.mouse("mouseReleased", left, 200.0, 1).unwrap();
        page.wait_until("document.activeElement === editor", WAIT).unwrap();
        assert_eq!(page.eval("[met, scrollY - was]").unwrap(), json!([200, 0]), "caret {caret}");
        // The component draws for the press, and the caret is still that of before.
        page.eval("shows('drawn')").unwrap();
        assert_eq!(page.eval("inside()").unwrap(), json!(true), "caret {caret}");
        page.eval("(host.caret('e0', [40, 1100, 1, 14]), 0)").unwrap();
        assert_eq!(page.eval("lies()").unwrap(), json!(200), "caret {caret}");
        page.eval("(host.caret('e0', [40, 30, 1, 14]), 0)").unwrap();
        assert_eq!(page.eval("lies()").unwrap(), json!(-870), "caret {caret}");
        // Also where it was before the press, once it has been elsewhere.
        if let Ok(caret) = caret.parse::<i32>() {
            page.eval(&format!("(host.caret('e0', [20, {caret}, 1, 14]), 0)")).unwrap();
            assert_eq!(page.eval("lies()").unwrap(), json!(caret - 900), "caret {caret} again");
        }
    }
    // A press in the last line that is seen, which has no room for the field
    // below it: the field lies at the end of the window, or of a box that
    // scrolls, not at the top, which a keyboard leaves in sight.
    for list in [false, true] {
        if list {
            page.eval("host.root.style.cssText = 'display:block;height:300px;overflow:auto'")
                .unwrap();
        }
        for up in [21.0_f64, 19.0, 3.0] {
            let place = page
                .eval(&format!(
                    "(() => {{ document.getElementById('i0-e1').focus({{ preventScroll: true }}); \
                       const scrolls = {list} ? host.root : document.scrollingElement; \
                       scrolls.scrollTop += editor.getBoundingClientRect().top + 900; \
                       return [editor.getBoundingClientRect().left + 40, \
                               {list} ? host.root.getBoundingClientRect().bottom : innerHeight]; }})()"
                ))
                .unwrap();
            let (left, end) = (place[0].as_f64().unwrap(), place[1].as_f64().unwrap());
            page.mouse("mouseMoved", left, end - up, 0).unwrap();
            page.mouse("mousePressed", left, end - up, 1).unwrap();
            page.mouse("mouseReleased", left, end - up, 1).unwrap();
            page.wait_until("document.activeElement === editor", WAIT).unwrap();
            let lies = end - page.eval("met").unwrap().as_f64().unwrap();
            assert!((lies - up.max(20.0)).abs() <= 1.0, "{up} from the end, {lies}, list: {list}");
        }
    }
}

// U41b: with a word open in one editor, a press on another gave the focus to a
// new field of the first, and Safari on an iPhone scrolled the page there
// under the finger: the press landed on what was there then. The focus is left
// alone until the press is over, whatever ends it, and then it is right.
#[test]
fn a_press_elsewhere_moves_no_focus_before_it_is_over() {
    const NAME: &str = "a_press_elsewhere_moves_no_focus_before_it_is_over";
    let Some(browser) = browser_or_skip(NAME) else { return };
    let (_server, page) = editors(&browser);
    page.eval(
        "(() => { \
           globalThis.wait = (time) => new Promise((done) => setTimeout(done, time)); \
           globalThis.fires = (id, type) => document.getElementById(id) \
             .dispatchEvent(new PointerEvent(type, { bubbles: true, composed: true })); \
           globalThis.press = async (id) => { \
             document.activeElement.blur(); editor.focus(); await wait(5); \
             globalThis.old = editor.shadowRoot.firstChild; \
             old.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, composed: true })); \
             fires(id, 'pointerdown'); }; \
           globalThis.stays = () => editor.shadowRoot.activeElement === old \
             && old !== editor.shadowRoot.firstChild; \
           globalThis.goes = () => document.activeElement === editor \
             && editor.shadowRoot.activeElement === editor.shadowRoot.firstChild; })()",
    )
    .unwrap();
    for pressed in ["i0-e1", "i0-b"] {
        // What a session or the window does in the meantime ends no press.
        let kept = page
            .eval(&format!(
                "(async () => {{ await press('{pressed}'); const seen = [stays()]; \
                   await shows('drawn ' + Math.random()); seen.push(stays()); \
                   editor.dispatchEvent(new Event('rn:size', {{ bubbles: true }})); seen.push(stays()); \
                   return seen; }})()"
            ))
            .unwrap();
        assert_eq!(kept, json!([true, true, true]), "{pressed} is pressed");
        for ends in ["click", "pointercancel"] {
            let over = page
                .eval(&format!(
                    "(async () => {{ await press('{pressed}'); const seen = [stays()]; \
                       fires('{pressed}', '{ends}'); return [...seen, goes()]; }})()"
                ))
                .unwrap();
            assert_eq!(over, json!([true, true]), "{pressed}: {ends}");
        }
        // A finger that moved a little lifts with neither, also elsewhere.
        for lifts in [pressed, "rn-data"] {
            let over = page
                .eval(&format!(
                    "(async () => {{ await press('{pressed}'); fires('{lifts}', 'pointerup'); \
                       await wait(40); const seen = [stays()]; \
                       await wait(600); return [...seen, goes()]; }})()"
                ))
                .unwrap();
            assert_eq!(over, json!([true, true]), "{pressed}: lifted over {lifts}");
        }
        // The end is heard also where the page keeps it from the island.
        for ends in ["pointercancel", "pointerup"] {
            let over = page
                .eval(&format!(
                    "(async () => {{ const keeps = (event) => event.stopPropagation(); \
                       document.body.addEventListener('{ends}', keeps); \
                       await press('{pressed}'); const seen = [stays()]; \
                       document.body.dispatchEvent(new PointerEvent('{ends}', {{ bubbles: true }})); \
                       await wait(600); document.body.removeEventListener('{ends}', keeps); \
                       return [...seen, goes()]; }})()"
                ))
                .unwrap();
            assert_eq!(over, json!([true, true]), "{pressed}: {ends} is kept by the page");
        }
        // The next press is not ended by the lift of the one before.
        let next = page
            .eval(&format!(
                "(async () => {{ await press('{pressed}'); fires('{pressed}', 'pointerup'); \
                   fires('{pressed}', 'pointerdown'); await wait(600); return stays(); }})()"
            ))
            .unwrap();
        assert_eq!(next, json!(true), "{pressed} is pressed again");
        page.eval("(fires('i0-b', 'pointercancel'), 0)").unwrap();
    }
    // The focus itself comes to the editor that is pressed.
    let came = page
        .eval(
            "(async () => { await press('i0-e1'); const other = document.getElementById('i0-e1'); \
               other.focus(); await wait(5); return [document.activeElement === other, \
                 other.shadowRoot.activeElement === other.shadowRoot.firstChild]; })()",
        )
        .unwrap();
    assert_eq!(came, json!([true, true]));
}

/// The seeds of the random runs, in calls of 200, each for a fresh page. One
/// call may take 30 s (`Browser`), and with all the seeds in one that ran out
/// on a busy machine.
fn seeds() -> Vec<Vec<u32>> {
    (1..=2400).collect::<Vec<u32>>().chunks(200).map(<[u32]>::to_vec).collect()
}

// U41b round 4, 3, and all that Safari's first run found: in no order of keys,
// words, presses, moves of the focus and late ends does an editor have another
// text than what was typed. With seed 2298 a word of one editor ends late,
// while another is composed in the other.
#[test]
fn no_order_of_what_a_keyboard_does_loses_a_letter() {
    let Some(browser) = browser_or_skip("no_order_of_what_a_keyboard_does_loses_a_letter") else {
        return;
    };
    for live in [false, true] {
        for seeds in seeds() {
            let (_server, page) = editors(&browser);
            let failed = page
                .eval(&format!("({RANDOM})({live}, {})", json!(seeds)))
                .unwrap_or_else(|error| panic!("live: {live}, seeds from {}: {error}", seeds[0]));
            assert_eq!(failed, Value::from(""), "live: {live}");
        }
    }
}

// U41b round 6: a tap while a word is composed, as Safari has it. Whatever is
// tapped and whenever Safari ends the word, that word is there once, the focus
// is where the person went, no field is left over, and nobody is told of the
// end, for which Safari gives the old field the focus back, however long it
// takes for that.
#[test]
fn a_tap_ends_a_word_once_and_the_focus_stays_where_the_person_went() {
    let Some(browser) =
        browser_or_skip("a_tap_ends_a_word_once_and_the_focus_stays_where_the_person_went")
    else {
        return;
    };
    let mut runs: Vec<Value> =
        (0..4).flat_map(|what| (0..5).map(move |when| json!([[what, when]]))).collect();
    // One page for a delay: what follows a word that came late is seen too.
    runs.extend(
        [60, 95, 105, 150, 400]
            .map(|delay| json!((0..16).map(|tap| [tap / 4, tap % 4, delay]).collect::<Vec<_>>())),
    );
    runs.extend(seeds().into_iter().map(|seeds| json!(seeds)));
    let mut failed = Vec::new();
    for live in [false, true] {
        // A run that failed is not to be seen in the next: a page for each.
        for seeds in &runs {
            let (_server, page) = editors(&browser);
            let failure = page
                .eval(&format!("({RANDOM})({live}, {seeds}, true)"))
                .unwrap_or_else(|error| panic!("live: {live}, seeds from {}: {error}", seeds[0]));
            if failure != "" {
                failed.push(format!("live: {live}: {}", failure.as_str().unwrap()));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

// The same with a browser's own keys and presses, for what its events alone do
// not show. An input method's are sent, since a driver has none.
#[test]
fn a_browsers_own_keys_and_presses_reach_the_editor_they_are_for() {
    const NAME: &str = "a_browsers_own_keys_and_presses_reach_the_editor_they_are_for";
    let Some(browser) = browser_or_skip(NAME) else { return };
    let (_server, page) = editors(&browser);
    let shown = |text: [&str; 2], elsewhere: u32| {
        let state = "JSON.stringify([host.state.text, host.state.elsewhere])";
        let want = json!([text, elsewhere]).to_string();
        page.wait_until(&format!("{state} === {}", json!(want)), WAIT)
            .unwrap_or_else(|_| panic!("{} is not {want}", page.eval(state).unwrap()));
    };

    // A press on the editor that has the focus already, and then a letter.
    page.click("#i0-e0").unwrap();
    page.press("a").unwrap();
    page.press("b").unwrap();
    shown(["ab", ""], 0);
    for (key, text) in [("c", "abc"), ("d", "abcd")] {
        page.click("#i0-e0").unwrap();
        page.press(key).unwrap();
        shown([text, ""], 0);
    }

    // A Backspace on the button after it is the button's, and the next one in
    // the editor the editor's.
    page.focus("#i0-b").unwrap();
    page.press("Backspace").unwrap();
    shown(["abcd", ""], 1);
    page.click("#i0-e0").unwrap();
    page.press("Backspace").unwrap();
    shown(["abc", ""], 1);

    // Left by a press in the middle of a word, for a word in the other at once.
    // What the input method says late of the first is of neither.
    page.eval(
        "(() => { globalThis.fieldOf = (index) => document.getElementById(`i0-e${index}`).shadowRoot.firstChild; \
           globalThis.send = (at, type, data) => at.dispatchEvent(new (type === 'input' ? InputEvent : CompositionEvent)(type, \
             { bubbles: true, composed: true, data, isComposing: type === 'input' })); \
           globalThis.compose = (at, text) => { send(at, 'compositionstart', ''); at.value += text; send(at, 'input', text); }; \
           globalThis.first = fieldOf(0); compose(first, 'に'); })()",
    )
    .unwrap();
    page.wait_until("host.state.composed[0] === 'に'", WAIT).unwrap();
    page.click("#i0-e1").unwrap();
    page.eval("(globalThis.second = fieldOf(1), compose(second, 'ほ'), 0)").unwrap();
    page.wait_until("host.state.composed[1] === 'ほ'", WAIT).unwrap();
    page.eval(
        "(() => { first.value += 'x'; send(first, 'input', 'x'); send(first, 'compositionend', 'に'); })()",
    )
    .unwrap();
    // After a press its field is another and this one goes.
    page.wait_until("!first.isConnected", WAIT).unwrap();
    shown(["abcに", ""], 1);
    assert_eq!(page.eval("host.state.composed").unwrap(), json!(["", "ほ"]));
    page.eval("(second.value += 'ん', send(second, 'input', 'ほん'), send(second, 'compositionend', 'ほん'), 0)")
        .unwrap();
    shown(["abcに", "ほん"], 1);
    page.press("e").unwrap();
    shown(["abcに", "ほんe"], 1);

    // Pressed at the end of a text that scrolls, cleared, and typed in.
    page.eval(
        "(async () => { editor.style.cssText = 'height:100px;overflow:auto;flex:none'; \
           editor.firstChild.style.cssText = 'white-space:pre;flex:none;line-height:20px'; \
           await shows('x\\n'.repeat(200)); editor.scrollTop = 99999; })()",
    )
    .unwrap();
    page.click("#i0-e0").unwrap();
    assert_eq!(page.eval("editor.scrollTop > 3000").unwrap(), true);
    page.eval("shows('')").unwrap();
    assert_eq!(page.eval("[editor.scrollTop, editor.scrollHeight]").unwrap(), json!([0, 100]));
    page.press("n").unwrap();
    shown(["n", "ほんe"], 1);
    assert_eq!(page.eval("[editor.scrollTop, editor.scrollHeight]").unwrap(), json!([0, 100]));
}

// An editor could not say that its text is a secret, and the runtime kept it in
// the browser's storage: a `persist` island's as it was typed, any other's as
// the page was left.
#[test]
fn what_is_typed_in_a_secret_editor_reaches_no_storage() {
    const NAME: &str = "what_is_typed_in_a_secret_editor_reaches_no_storage";
    let Some(browser) = browser_or_skip(NAME) else { return };
    for (masked, kept) in [(true, false), (false, true)] {
        let state = json!({ "anything": "", "masked": masked, "persist": true });
        let (_server, page) = island(&browser, SECRET, &state);
        page.click("#i0-e").unwrap();
        for key in ["z", "q", "x"] {
            page.press(key).unwrap();
        }
        page.wait_until("host.state.anything === 'zqx'", WAIT).unwrap();
        let has = |what: &str| {
            page.eval(&format!("JSON.stringify(Object.entries({what})).includes('zqx')")).unwrap()
        };
        assert_eq!(has("localStorage"), json!(kept), "masked {masked}: as it is typed");
        page.eval("(dispatchEvent(new Event('pagehide')), 0)").unwrap();
        assert_eq!(has("sessionStorage"), json!(kept), "masked {masked}: as the page is left");
        // Nor is it an accessible value, which is an attribute of the page.
        let markup = page.eval("document.documentElement.outerHTML.includes('zqx')").unwrap();
        assert_eq!(markup, json!(kept), "masked {masked}: in the page's markup");
    }
}

// What a browser says of an element that is removed with the focus is its own:
// nothing in Safari. The component hears once that the focus is lost, whatever
// the element was and however it went, and nothing of one that is only moved.
#[test]
fn a_component_hears_once_that_a_render_took_the_focus() {
    let Some(browser) = browser_or_skip("a_component_hears_once_that_a_render_took_the_focus")
    else {
        return;
    };
    let nodes =
        json!([["a", "button"], ["x", "button"], ["i", "input"], ["g", "group"], ["z", "label"]]);
    // The element with the focus, what the render makes of the nodes, whether
    // something is composed, and what is heard. A word is committed if its
    // editor is still there, whatever the browser says of its element, and
    // else it goes with it.
    let cases = [
        ("x", "s.nodes.splice(1, 1)", false, json!(["FocusLost x"])),
        ("i", "s.nodes.splice(2, 1)", false, json!(["FocusLost i"])),
        ("e", "s.nodes.splice(3, 1)", false, json!(["FocusLost e"])),
        ("e", "s.nodes.splice(3, 1)", true, json!(["Cancelled", "FocusLost e"])),
        // Another kind with the same key, and another root.
        ("x", "s.nodes[1][1] = 'input'", false, json!(["FocusLost x"])),
        ("e", "s.nodes[3] = ['e', 'editor']", false, json!(["FocusLost e"])),
        ("e", "s.nodes[3] = ['e', 'editor']", true, json!(["Committed", "FocusLost e"])),
        ("e", "s.nodes[3] = ['e', 'button']", true, json!(["Cancelled", "FocusLost e"])),
        ("e", "s.nodes[3] = ['e', 'still']", true, json!(["Cancelled", "FocusLost e"])),
        ("e", "s.nodes[3][0] = 'h'", true, json!(["Committed", "FocusLost e"])),
        ("e", "s.root = 'other'", true, json!(["Committed", "FocusLost e"])),
        ("e", "s.root = 'other'; s.nodes.splice(3, 1)", true, json!(["Cancelled", "FocusLost e"])),
        ("i", "s.root = 'other'", false, json!(["FocusLost i"])),
        // Moved, and others about it.
        ("x", "s.nodes.reverse()", false, json!([])),
        ("e", "s.nodes.reverse()", false, json!([])),
        ("e", "s.nodes.reverse()", true, json!([])),
        ("i", "s.nodes = [s.nodes[4], s.nodes[2], s.nodes[0]]", false, json!([])),
    ];
    let mut failed = Vec::new();
    for browsers in ["own", "silent", "loud"] {
        for (focused, change, composing, heard) in &cases {
            let state = json!({ "root": "root", "nodes": nodes, "heard": [] });
            let (_server, page) = island(&browser, REMOVED, &state);
            // `silent`: no event comes of a removal, and nothing moves with its
            // focus. `loud`: the focus goes before the element, with its events.
            let got = page
                .eval(&format!(
                    "(async () => {{ \
                       const browsers = '{browsers}'; let removing = false; \
                       if (browsers !== 'own') delete Element.prototype.moveBefore; \
                       for (const name of browsers === 'own' ? [] : ['remove', 'replaceWith']) {{ \
                         const was = Element.prototype[name]; \
                         Element.prototype[name] = function (...more) {{ \
                           if (browsers === 'loud' && this.contains(document.activeElement)) document.activeElement.blur(); \
                           removing = browsers === 'silent'; \
                           try {{ was.apply(this, more); }} finally {{ removing = false; }} }}; }} \
                       for (const type of ['blur', 'focusout']) addEventListener(type, (event) => {{ if (removing) event.stopImmediatePropagation(); }}, true); \
                       const node = document.getElementById('i0-{focused}'); node.focus(); \
                       if ({composing}) {{ const field = node.shadowRoot.firstChild; \
                         field.dispatchEvent(new CompositionEvent('compositionstart', {{ bubbles: true, composed: true }})); \
                         field.value += 'x'; field.dispatchEvent(new InputEvent('input', {{ bubbles: true, composed: true }})); }} \
                       await new Promise((done) => setTimeout(done, 5)); \
                       const before = host.state.heard.length; \
                       host.deliver((s) => {{ {change}; }}); \
                       await new Promise((done) => setTimeout(done, 20)); \
                       host.deliver(() => {{}}); \
                       await new Promise((done) => setTimeout(done, 5)); \
                       return [host.state.heard.slice(before), node === document.activeElement]; }})()"
                ))
                .unwrap();
            if got != json!([heard, *heard == json!([])]) {
                failed
                    .push(format!("{browsers}: {focused}: {change}: composing {composing}: {got}"));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

// Review of the join of bar-keys: Tab reached a tool that is not its bar's stop,
// the runtime moved on to the stop, and the component heard of the stop first
// and of the other last. What it lost next was the other, and never the stop.
#[test]
fn a_component_hears_only_of_the_stop_that_tab_comes_to_in_a_bar() {
    const SHIFT: u8 = 8;
    let Some(browser) = browser_with_or_skip(
        "a_component_hears_only_of_the_stop_that_tab_comes_to_in_a_bar",
        &["Input.dispatchKeyEvent"],
    ) else {
        return;
    };
    for (bar, stop) in [("tools", "b0"), ("tabs", "b1")] {
        let nodes = json!([["a", "button"], ["b", bar], ["z", "button"]]);
        let state = json!({ "root": "root", "nodes": nodes, "heard": [] });
        let (_server, page) = island(&browser, REMOVED, &state);
        page.focus("#i0-z").unwrap();
        for modifiers in [SHIFT, SHIFT, 0, 0] {
            page.press_with("Tab", modifiers).unwrap();
        }
        let ways = [["z", stop], [stop, "a"], ["a", stop], [stop, "z"]];
        let moves = ways
            .iter()
            .flat_map(|[from, to]| [format!("FocusLost {from}"), format!("FocusGained {to}")]);
        let heard: Vec<String> = std::iter::once("FocusGained z".to_owned()).chain(moves).collect();
        assert_eq!(page.eval("host.state.heard").unwrap(), json!(heard), "{bar}");
    }
}

/// A page in which a word was given up in each of `editors_with_a_word`, and
/// the person is in what `then` gives the focus. No time passes unless it is
/// told to: `after` is what waits for it. Not the longest waits: Safari's
/// driver ends a script by one, set in the page as well.
fn old_fields(browser: &Browser, editors_with_a_word: &str, then: &str) -> (StaticServer, Page) {
    let (server, page) = editors(browser);
    page.eval(&format!(
        "(async () => {{ \
           globalThis.after = []; const set = setTimeout; \
           globalThis.setTimeout = (run, wait) => wait < 50 || wait > 5000 ? set(run, wait) : after.push(run); \
           globalThis.settled = () => new Promise((done) => {{ for (const run of after.splice(0)) run(); set(done, 20); }}); \
           globalThis.settledSoon = () => new Promise((done) => set(done, 20)); \
           customElements.define('x-two', class extends HTMLElement {{ connectedCallback() {{ \
             this.attachShadow({{ mode: 'open' }}).append(document.createElement('input'), document.createElement('input')); }} }}); \
           document.body.append(document.createElement('x-two')); \
           globalThis.two = document.querySelector('x-two').shadowRoot; \
           globalThis.at = (id) => document.getElementById(`i0-${{id}}`); \
           globalThis.old = {editors_with_a_word}.map((id) => {{ \
             at(id).dispatchEvent(new PointerEvent('pointerdown', {{ bubbles: true }})); \
             at(id).focus(); at(id).dispatchEvent(new MouseEvent('click', {{ bubbles: true }})); \
             const field = at(id).shadowRoot.activeElement; \
             field.dispatchEvent(new CompositionEvent('compositionstart', {{ bubbles: true, composed: true }})); \
             return field; }}); \
           ({then}).focus(); \
           await new Promise((done) => set(done, 20)); \
           host.release(); globalThis.heard = []; \
           const {{ dispatch }} = host; \
           host.dispatch = function (event) {{ heard.push(`${{event.type}} ${{event.target}}`); dispatch.call(this, event); }}; }})()"
    ))
    .unwrap();
    (server, page)
}

// Real Safari on group 4's tip: it sends what has the focus `blur` and `focus`
// alone as its window is left and come back to, and the page heard of neither.
#[test]
fn a_window_that_is_left_takes_the_focus_though_a_browser_says_only_blur() {
    let Some(browser) =
        browser_or_skip("a_window_that_is_left_takes_the_focus_though_a_browser_says_only_blur")
    else {
        return;
    };
    // Safari's events, sent by the page: no driver leaves a window everywhere.
    // `whole` is what other browsers send.
    let events = "globalThis.inner = () => { let at = document.activeElement; \
           while (at.shadowRoot?.activeElement) at = at.shadowRoot.activeElement; return at; }; \
         globalThis.send = (at, type, bubbles) => at.dispatchEvent(new FocusEvent(type, { bubbles, composed: true })); \
         globalThis.leave = (whole) => { const at = inner(); \
           if (at !== document.body) { send(at, 'blur'); if (whole) send(at, 'focusout', true); } send(window, 'blur'); }; \
         globalThis.back = (whole) => { send(window, 'focus'); const at = inner(); \
           if (at !== document.body) { send(at, 'focus'); if (whole) send(at, 'focusin', true); } }; \
         const composed = (at, type, data) => at.dispatchEvent(new CompositionEvent(type, { bubbles: true, composed: true, data })); \
         globalThis.word = () => { const at = inner(); composed(at, 'compositionstart', ''); at.value = 'ni'; \
           at.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true })); return at; }; \
         globalThis.ended = (at) => composed(at, 'compositionend', 'ni'); \
         globalThis.hide = () => { Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true }); \
           document.dispatchEvent(new Event('visibilitychange')); }; 0";
    let (lost, gained) = ("FocusLost o", "FocusGained o");
    for (words, then, what, told) in [
        (
            "[]",
            "at('o')",
            "leave(); await settledSoon(); say(); back()",
            json!([lost, "-", gained]),
        ),
        ("[]", "at('b')", "leave(); say(); back(); leave(); back()", {
            let (lost, gained) = ("FocusLost b", "FocusGained b");
            json!([lost, "-", gained, lost, gained])
        }),
        ("[]", "at('o')", "leave(true); back(true)", json!([lost, gained])),
        // An editor, whose field is in a shadow, and an old field that has the
        // focus for a moment: the person is in the ordinary one.
        (
            "[]",
            "at('e0')",
            "leave(); say(); back()",
            json!(["FocusLost e0", "-", "FocusGained e0"]),
        ),
        ("['e0']", "at('o')", "old[0].focus(); leave(); await settled(); back()", {
            json!([lost, gained])
        }),
        // A word is open: the browser ends it, and the focus comes back to a new
        // field. If the browser never does, the word is waited for: then it is
        // told, and after it the window's leaving and the return. Nor does a
        // page wait that goes away.
        (
            "[]",
            "at('e0')",
            "const field = word(); leave(); ended(field); await settled(); say(); back(); if (inner() === field) say()",
            json!(["TextInput e0", "FocusLost e0", "-", "FocusGained e0"]),
        ),
        (
            "[]",
            "at('e0')",
            "word(); leave(); await settled(); back(); say(); while (!heard.includes('FocusGained e0')) await settledSoon()",
            json!(["-", "TextInput e0", "FocusLost e0", "FocusGained e0"]),
        ),
        (
            "[]",
            "at('e0')",
            "word(); leave(); say(); hide(); say()",
            json!(["-", "TextInput e0", "FocusLost e0", "-"]),
        ),
        // It had left before, or goes elsewhere or nowhere in the meantime.
        ("[]", "at('o')", "at('o').blur(); say(); leave(); back()", json!([lost, "-"])),
        ("[]", "at('o')", "leave(); at('b').focus(); say(); back()", {
            json!([lost, "FocusGained b", "-"])
        }),
        ("[]", "at('o')", "leave(); at('b').focus(); at('o').focus(); say(); back()", {
            json!([lost, "FocusGained b", "FocusLost b", gained, "-"])
        }),
        ("[]", "at('o')", "leave(); at('o').blur(); say(); back()", json!([lost, "-"])),
    ] {
        let (_server, page) = old_fields(&browser, words, then);
        page.eval(events).unwrap();
        let got = page
            .eval(&format!(
                "(async () => {{ const say = () => heard.push('Focus-'); {what}; await settledSoon(); \
                   return heard.filter((event) => /^(Focus|TextInput)/.test(event)).map((event) => event.replace('Focus-', '-')); }})()"
            ))
            .unwrap();
        assert_eq!(got, told, "{words}, then {then}: {what}");
    }
    // What is the page's own hears nothing that its browser did not say.
    let (_server, page) = old_fields(&browser, "[]", "at('o')");
    page.eval(events).unwrap();
    let got = page
        .eval(
            "(() => { const own = document.body.appendChild(document.createElement('input')); own.focus(); \
               const told = []; for (const type of ['focusin', 'focusout']) addEventListener(type, () => told.push(type)); \
               leave(); back(); return told; })()",
        )
        .unwrap();
    assert_eq!(got, json!([]), "a field of the page's own");
}

// U41b round 6, review: what is left of a word that was given up, and the
// moment in which Safari gives its field the focus back, take nothing from the
// person: not where they are, a press, a key, nor what the page hears.
#[test]
fn the_focus_a_browser_gives_an_old_field_is_nobodys() {
    let Some(browser) = browser_or_skip("the_focus_a_browser_gives_an_old_field_is_nobodys") else {
        return;
    };
    let page = |words: &str, then: &str| old_fields(&browser, words, then);

    // It goes back to what had it: in the shadow of another element, and also
    // after two old fields one after the other.
    for (words, then) in [
        ("['e0']", "two.lastChild"),
        ("['e0', 'e1']", "at('o')"),
        ("['e0', 'e1']", "two.lastChild"),
        ("['e0', 'e0']", "at('o')"),
        ("['e0', 'e0', 'e1', 'e0']", "two.lastChild"),
        ("['e1', 'e0', 'e0']", "at('e1').shadowRoot.firstChild"),
    ] {
        let (_server, page) = page(words, then);
        let got = page
            .eval(&format!(
                "(async () => {{ for (const field of old) field.focus(); await settled(); \
                   const {{ activeElement }} = ({then}).getRootNode(); \
                   return [activeElement === {then}, heard]; }})()"
            ))
            .unwrap();
        assert_eq!(got, json!([true, []]), "{words}, then {then}");
    }

    // Nowhere is a place too.
    for words in ["['e0', 'e1']", "['e0', 'e0']"] {
        let (_server, page) = page(words, "({ focus: () => document.activeElement.blur() })");
        let got = page
            .eval(
                "(async () => { for (const field of old) field.focus(); await settled(); \
                   return [document.activeElement === document.body, heard]; })()",
            )
            .unwrap();
        assert_eq!(got, json!([true, []]), "{words}, then nowhere");
    }
    // The window is left in that moment, and come back to: the person was told
    // that the focus went, and is told that it is where it was, once it is. (A
    // Chromium without a screen never leaves one.) What the browser said of it
    // stands with a failure.
    let (_server, page_) = page("['e0']", "at('o')");
    page_
        .eval(
            "(() => { globalThis.raw = [['at first', document.hasFocus()]]; \
               const name = (at) => at === window ? 'window' : at && (at.id || at.localName); \
               for (const type of ['focus', 'blur', 'focusin', 'focusout']) addEventListener(type, (event) => { \
                 raw.push([type, name(event.composedPath()[0]), name(event.relatedTarget), event.isTrusted]); }, true); \
               old[0].focus(); })()",
        )
        .unwrap();
    browser.page().unwrap().eval("new Promise((done) => setTimeout(done, 50))").unwrap();
    let got = page_
        .eval(
            "(async () => { await settledSoon(); await settled(); \
               const told = heard.filter((event) => event.startsWith('Focus')); \
               const gone = raw.findIndex(([type, at]) => type === 'blur' && at === 'window'); \
               const back = raw.slice(gone).some(([type, at]) => type === 'focus' && at === 'window' || type === 'focusin' && at === 'i0-o'); \
               raw.push(['at last', document.hasFocus()]); \
               const right = gone < 0 ? '' : back ? 'FocusLost o,FocusGained o' : 'FocusLost o'; \
               return [document.activeElement === at('o'), told.join() === right, told, raw]; })()",
        )
        .unwrap();
    // Also of a run that is green: where no window was left, nothing is shown.
    println!("the window is left: {got}");
    assert_eq!([&got[0], &got[1]], [true, true], "the window is left: {got}");
    // An old field that a render takes away with the focus, of which Safari
    // says nothing.
    let (_server, page_) = page("['e0']", "at('o')");
    let got = page_
        .eval(
            "(async () => { old[0].focus(); \
               for (const type of ['blur', 'focusout']) addEventListener(type, (event) => event.stopImmediatePropagation(), { capture: true, once: true }); \
               host.deliver((state) => { state.gone[0] = true; }); \
               while (old[0].isConnected) await settledSoon(); await settled(); \
               return [old[0].isConnected, document.activeElement === at('o'), heard]; })()",
        )
        .unwrap();
    assert_eq!(got, json!([false, true, []]), "removed with the focus");
    // One that the page takes out or moves with the focus, of which Safari says
    // nothing either, unless the page gave the focus to another element since:
    // in a window that is not in front no browser says anything of that.
    for (how, then) in [
        ("node.remove()", "o"),
        ("document.body.prepend(node)", "o"),
        ("document.body.prepend(node); at('b').focus()", "b"),
    ] {
        let (_server, page_) = page("[]", "at('b')");
        let got = page_
            .eval(&format!(
                "(async () => {{ const rn = await import('/rn.js'); \
                   await rn.defineElement('x-ed', (await import('/m.js')).default, host.state); \
                   const node = document.body.appendChild(document.createElement('x-ed')); \
                   const editor = node.querySelector('[role=textbox]'); \
                   editor.focus(); const field = editor.shadowRoot.activeElement; \
                   field.dispatchEvent(new CompositionEvent('compositionstart', {{ bubbles: true, composed: true }})); \
                   at('o').focus(); field.focus(); \
                   const hush = (event) => event.stopImmediatePropagation(); \
                   const types = ['blur', 'focusout', 'focus', 'focusin']; \
                   for (const type of types) addEventListener(type, hush, true); \
                   {how}; \
                   for (const type of types) removeEventListener(type, hush, true); \
                   await settled(); \
                   return document.activeElement.id; }})()"
            ))
            .unwrap();
        assert_eq!(got, format!("i0-{then}"), "moved with the focus: {how}");
    }
    // An editor in a shadow of the page's: what the person was in is outside
    // it, so it was told that the focus went, and is told that it came back.
    let (_server, page_) = page("['e0']", "at('b')");
    let got = page_
        .eval(
            "(async () => { const rn = await import('/rn.js'); \
               await rn.defineElement('x-ed', (await import('/m.js')).default, host.state); \
               const shadow = document.body.appendChild(document.createElement('div')).attachShadow({ mode: 'open' }); \
               const node = shadow.appendChild(document.createElement('x-ed')).querySelector('[role=textbox]'); \
               node.focus(); const field = node.shadowRoot.activeElement; \
               field.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, composed: true })); \
               at('o').focus(); field.focus(); await settled(); \
               return [document.activeElement === at('o'), heard]; })()",
        )
        .unwrap();
    let told = ["FocusLost b", "FocusGained o", "FocusLost o", "FocusGained o"];
    assert_eq!(got, json!([true, told]), "in another shadow");

    // A press on the editor whose old field has it, and a letter.
    let (_server, page_) = page("['e0']", "at('o')");
    page_.eval("(old[0].focus(), 0)").unwrap();
    page_.click("#i0-e0").unwrap();
    page_.press("a").unwrap();
    page_
        .wait_until("host.state.text[0] === 'a' && host.state.focus === 'e0'", WAIT)
        .unwrap_or_else(|_| {
            panic!("pressed: {}", page_.eval("JSON.stringify([host.state, heard])").unwrap())
        });

    // A key that goes down there is no key of the editor's, and what it types
    // is where the person is.
    let (_server, page_) = page("['e0']", "at('o')");
    page_
        .eval(
            "(old[0].focus(), old[0].dispatchEvent(new KeyboardEvent('keyup', { key: 'b', bubbles: true, composed: true })), 0)",
        )
        .unwrap();
    page_.press("a").unwrap();
    page_
        .wait_until("['TextChanged o', 'KeyUp o'].every((one) => heard.includes(one))", WAIT)
        .unwrap_or_else(|_| panic!("a key: {}", page_.eval("JSON.stringify(heard)").unwrap()));
    assert_eq!(page_.eval("heard.filter((event) => !event.endsWith(' o'))").unwrap(), json!([]));

    // Also a key that types nothing is told where the person is, and what they
    // or the page do with it is done to the key itself. A browser does nothing
    // for the copy that is told: this page is still there after a Backspace.
    for (then, target, key, prevented) in [
        ("at('o')", "o", "Enter", false),
        ("at('o')", "o", "ArrowLeft", false),
        ("at('o')", "o", "Tab", false),
        ("at('e1')", "e1", "Enter", true),
        ("at('e1')", "e1", "ArrowLeft", true),
        ("at('b')", "b", "Backspace", false),
    ] {
        let (_server, page) = page("['e0']", then);
        page.eval(
            "(() => { globalThis.keys = []; globalThis.found = []; \
               addEventListener('keydown', (event) => { if (event.isTrusted) keys.push(event); }, true); \
               host.root.addEventListener('keydown', (event) => found.push(event.defaultPrevented)); \
               const { dispatch } = host; host.dispatch = function (event, from) { \
                 if (event.type === 'KeyDown') heard.push(JSON.stringify(event.key)); return dispatch.call(this, event, from); }; \
               old[0].focus(); })()",
        )
        .unwrap();
        page.press(key).unwrap();
        page.wait_until(&format!("heard.includes('KeyDown {target}')"), WAIT).unwrap_or_else(
            |_| panic!("{key} in {target}: {}", page.eval("JSON.stringify(heard)").unwrap()),
        );
        let got =
            page.eval("[heard[0], found, keys.map((event) => event.defaultPrevented)]").unwrap();
        let named = json!(key).to_string();
        assert_eq!(got, json!([named, [prevented], [prevented]]), "{key} in {target}");
    }

    // What the page's own listeners are told of the way: where the focus went,
    // nothing if it left the page, and what a script sends at once.
    let (_server, page_) = page("['e0']", "at('o')");
    let told = page_
        .eval(
            "(() => { const told = []; \
               at('o').addEventListener('focusout', (event) => told.push([event.relatedTarget?.id ?? null, event.isTrusted])); \
               at('o').dispatchEvent(new FocusEvent('focusout', { bubbles: true, composed: true, relatedTarget: at('e0') })); \
               const sent = told.length; \
               at('e0').focus(); at('o').focus(); old[0].focus(); old[0].blur(); \
               return [sent, told]; })()",
        )
        .unwrap();
    assert_eq!(told, json!([1, [["i0-e0", false], ["i0-e0", false], [null, false]]]));

    // An island that begins meanwhile hears where the person is.
    let (_server, page_) = page("['e0']", "at('o')");
    let heard = page_
        .eval(
            "(async () => { const rn = await import('/rn.js'); \
               const module = (await import('/m.js')).default(rn); \
               old[0].focus(); host.end(); \
               const next = new rn.Island(0, module, host.state, host.root, { t: 'root' }); \
               const said = []; const { dispatch } = next; \
               next.dispatch = function (event) { said.push(`${event.type} ${event.target}`); dispatch.call(this, event); }; \
               next.attach(); await settled(); at('b').focus(); \
               return said; })()",
        )
        .unwrap();
    assert_eq!(heard, json!(["FocusGained o", "FocusLost o", "FocusGained b"]));
    // Also one that is not the old field's.
    let (_server, page_) = page("['e0']", "at('o')");
    let heard = page_
        .eval(
            "(async () => { const rn = await import('/rn.js'); const said = []; \
               document.body.append(document.createElement('div')); \
               const begin = (root, fresh) => { const next = new rn.Island(1, { name: 'two', \
                   update: (state, event) => { said.push(`${event.type} ${event.target}`); }, \
                   view: () => rn.column('root', [rn.textInput('q', '')]) }, {}, root, { t: 'root' }); \
                 next.attach(fresh); return next; }; \
               const first = begin(document.body.lastChild, true); first.end(); \
               document.getElementById('i1-q').focus(); old[0].focus(); \
               begin(first.root, false); await settled(); at('o').focus(); \
               return said; })()",
        )
        .unwrap();
    assert_eq!(heard, json!(["FocusGained q", "FocusLost q"]));
}

// U41b rounds 6 and 7, review: whether a word that Safari puts in the ordinary
// field now, or takes out there, is refused.
#[test]
fn a_word_that_was_given_up_goes_into_no_field_but_its_own() {
    let Some(browser) = browser_or_skip("a_word_that_was_given_up_goes_into_no_field_but_its_own")
    else {
        return;
    };
    let page = |words: &str, then: &str| old_fields(&browser, words, then);
    // Of an editor that a render took away and no event told of, and of one
    // that was ended late, after another was begun and ended elsewhere.
    let put = "const put = (inputType = 'insertFromComposition', at_ = at('o')) => { \
        const event = new InputEvent('beforeinput', { bubbles: true, cancelable: true, composed: true }); \
        Object.defineProperty(event, 'inputType', { value: inputType }); \
        at_.dispatchEvent(event); return event.defaultPrevented; }; \
        const say = (field, type) => field.dispatchEvent(new CompositionEvent(type, { bubbles: true, composed: true }));";
    let (_server, page_) = page("[]", "at('e0')");
    let refused = page_
        .eval(&format!(
            "(async () => {{ {put} const field = at('e0').shadowRoot.activeElement; \
               say(field, 'compositionstart'); \
               addEventListener('focusout', (event) => event.stopImmediatePropagation(), true); \
               host.deliver((state) => {{ state.gone[0] = true; }}); await settled(); at('o').focus(); \
               return [field.isConnected, put()]; }})()"
        ))
        .unwrap();
    assert_eq!(refused, json!([false, true]), "removed");
    let (_server, page_) = page("['e0']", "at('e1')");
    let refused = page_
        .eval(&format!(
            "(async () => {{ {put} const field = at('e1').shadowRoot.activeElement; \
               say(field, 'compositionstart'); say(field, 'compositionend'); at('o').focus(); \
               old[0].focus(); await settled(); \
               const got = [document.activeElement === at('o'), put()]; await settled(); \
               return [...got, old[0].isConnected]; }})()"
        ))
        .unwrap();
    assert_eq!(refused, json!([true, true, false]), "late");
    // The focus is back as soon as the word has ended, in the same step: a
    // timer of a busy page is late, and an iPhone closes its keyboard by then.
    for (then, place) in [("at('o')", "at('o')"), ("at('e1')", "at('e1').shadowRoot.firstChild")] {
        let (_server, page) = page("['e0']", then);
        let got = page
            .eval(&format!(
                "(() => {{ const place = {place}; old[0].focus(); \
                   const had = at('e0').shadowRoot.activeElement === old[0]; \
                   old[0].dispatchEvent(new CompositionEvent('compositionend', {{ bubbles: true, composed: true }})); \
                   return [had, place.getRootNode().activeElement === place, old[0].isConnected, heard]; }})()"
            ))
            .unwrap();
        assert_eq!(got, json!([true, true, true, []]), "at once: {then}");
    }
    // Not where the word ends as the focus leaves: that is on its way to what
    // was pressed, and a browser drops its own move for one that is made in it.
    for (then, next) in [("at('e1')", "at('o')"), ("at('o')", "at('b')")] {
        let (_server, page) = page("['e0']", then);
        let got = page
            .eval(&format!(
                "(async () => {{ old[0].focus(); \
                   old[0].addEventListener('blur', () => old[0].dispatchEvent( \
                     new CompositionEvent('compositionend', {{ bubbles: true, composed: true }})), {{ once: true }}); \
                   {next}.focus(); const at_once = document.activeElement === {next}; await settledSoon(); \
                   return [at_once, document.activeElement === {next}]; }})()"
            ))
            .unwrap();
        assert_eq!(got, json!([true, true]), "as the focus leaves: {next}");
    }
    // Of two old ones it is the one that has the focus that is over with that.
    let (_server, page_) = page("['e0', 'e1']", "at('o')");
    let got = page_
        .eval(&format!(
            "(async () => {{ {put} old[0].focus(); await settled(); \
               return [put(), ...old.map((field) => field.isConnected)]; }})()"
        ))
        .unwrap();
    assert_eq!(got, json!([true, false, true]), "which one");
    // Not a word that is open where it is put in: begun while the old one had
    // not ended, in an editor or an ordinary field. Once that is over, the old
    // one is refused there still, until it has ended itself.
    for (then, field) in [("at('o')", "at('o')"), ("at('e1')", "at('e1').shadowRoot.firstChild")] {
        let (_server, page) = page("['e0']", then);
        let refused = page
            .eval(&format!(
                "(async () => {{ {put} const field = {field}; say(field, 'compositionstart'); \
                   old[0].focus(); await settled(); const got = ['deleteByComposition', undefined].map((type) => put(type, field)); \
                   say(field, 'compositionend'); got.push(put('deleteByComposition', field)); \
                   say(old[0], 'compositionend'); got.push(put(undefined, field)); \
                   return got; }})()"
            ))
            .unwrap();
        assert_eq!(refused, json!([false, false, true, false]), "a word is open: {then}");
    }
    // Nor is what the person selected in the ordinary field taken out for the
    // word, which is refused after that all the same. While Safari is at it a
    // render moves nothing.
    let (_server, page_) = page("['e0']", "at('o')");
    let refused = page_
        .eval(&format!(
            "(async () => {{ {put} old[0].focus(); host.deliver(() => {{}}); await settledSoon(); \
               const stays = at('e0').shadowRoot.activeElement === old[0]; await settled(); \
               return [stays, document.activeElement === at('o'), put('deleteByComposition'), put(), put()]; }})()"
        ))
        .unwrap();
    assert_eq!(refused, json!([true, true, true, true, false]), "taken out");
}

// U41b, the iPhone rounds of the press: the letter typed last before a press
// came when the word had been told and its field given up, and was lost. A
// press, and what comes after it, is told once the word is over: with that
// letter, in its editor only, and before what the press did.
#[test]
fn a_letter_that_comes_after_the_press_is_in_the_word_it_was_typed_in() {
    const NAME: &str = "a_letter_that_comes_after_the_press_is_in_the_word_it_was_typed_in";
    let Some(browser) = browser_or_skip(NAME) else { return };
    let begin = "globalThis.at = (id) => document.getElementById(`i0-${id}`); \
        globalThis.heard = []; const { dispatch } = host; \
        host.dispatch = function (event) { \
          const { type, target, composition } = event; \
          heard.push(`${type === 'Composition' ? Object.keys(composition)[0] === '0' ? composition : Object.keys(composition)[0] : type} ${target}`); \
          return dispatch.call(this, event); }; \
        globalThis.soon = (time = 5) => new Promise((done) => setTimeout(done, time)); \
        const send = (field, Kind, type) => field.dispatchEvent(new Kind(type, { bubbles: true, composed: true })); \
        globalThis.word = (field, text) => { field.value = ` ${text}`; send(field, InputEvent, 'input'); }; \
        globalThis.over = (field) => send(field, CompositionEvent, 'compositionend'); \
        globalThis.type = (id, text) => { at(id).focus(); const field = at(id).shadowRoot.activeElement; \
          send(field, CompositionEvent, 'compositionstart'); word(field, text); return field; }; \
        globalThis.press = (id) => at(id).dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); \
        globalThis.lift = (id) => { at(id).focus(); at(id).click(); }; \
        globalThis.field = type('e0', 'k'); await soon(); heard.length = 0;";
    let run = |body: &str| {
        let (_server, page) = editors(&browser);
        page.eval(&format!("(async () => {{ {begin} {body} }})()")).unwrap()
    };
    let state = "[host.state.text, host.state.composed]";

    // The letter comes before the focus goes, after it, and after the click:
    // Safari gives the old field the focus then. The press is on the other
    // editor, on the same one, and on the ordinary field; and the page was
    // busy so long that a clock would have run out.
    let busy =
        "for (const end = performance.now() + 1500; performance.now() < end;); await soon(0);";
    for (to, rest) in [("e1", "Click e1"), ("e0", "Click e0"), ("o", "FocusGained o")] {
        for (when, steps) in [
            ("before the focus goes", "word(field, 'か'); await soon(); lift(to); await soon();"),
            (
                "after it",
                "at(to).focus(); await soon(); word(field, 'か'); lift(to); await soon();",
            ),
            (
                "after the click",
                "lift(to); await soon(); field.focus(); word(field, 'か'); await soon();",
            ),
            ("to a busy page", &format!("lift(to); {busy} field.focus(); word(field, 'か');")),
        ] {
            let got = run(&format!(
                "const to = '{to}'; press(to); {steps} const early = [...heard]; \
                 over(field); await soon(60); \
                 return [early, heard[0], heard[1], heard.includes('{rest}'), \
                   heard.filter((what) => /^(Committed|Cancelled|TextInput)/.test(what)).length, {state}]; "
            ));
            assert_eq!(
                got,
                json!([[], "Committed e0", "TextInput e0", true, 2, [["か", ""], ["", ""]]]),
                "{when}, a press on {to}"
            );
        }
    }

    // What is typed there meanwhile follows the word, and is its own.
    let got = run(&format!(
        "press('e1'); lift('e1'); await soon(); const next = type('e1', 'na'); word(next, 'な'); \
         word(field, 'か'); over(field); over(next); await soon(60); \
         return [{state}, heard.indexOf('Committed e0'), heard.indexOf('FocusLost e0') < heard.indexOf('Started e1')];"
    ));
    assert_eq!(got, json!([[["か", "な"], ["", ""]], 0, true]), "the next word");
    // So does a second word that is given up while the first is waited for.
    let got = run(&format!(
        "press('e1'); lift('e1'); await soon(); const next = type('e1', 'n'); press('o'); at('o').focus(); \
         word(next, 'な'); over(next); word(field, 'か'); over(field); await soon(90); \
         return [{state}, heard.filter((what) => /^Committed/.test(what)), heard.at(-1)];"
    ));
    let both = json!(["Committed e0", "Committed e1"]);
    assert_eq!(got, json!([[["か", "な"], ["", ""]], both, "FocusGained o"]), "two words");

    let got = run(&format!(
        "press('e1'); lift('e1'); await soon(); type('e1', 'n'); press('o'); at('o').focus(); host.release(); \
         return [{state}, heard.at(-1)];"
    ));
    assert_eq!(got, json!([[["k", "n"], ["", ""]], "FocusGained o"]), "two words, let go");
    // A view that comes meanwhile takes nothing back that was typed since.
    let got = run("press('o'); at('o').focus(); at('o').value = 'x'; \
         at('o').dispatchEvent(new InputEvent('input', { bubbles: true })); host.deliver(() => {}); await soon(40); \
         const value = at('o').value; over(field); await soon(60); return [value, heard.at(-1)];");
    assert_eq!(got, json!(["x", "TextChanged o"]), "a view meanwhile");

    // A button of the page, outside the island: the focus alone says so.
    let got = run(&format!(
        "const out = document.createElement('button'); document.body.append(out); \
         out.dispatchEvent(new PointerEvent('pointerdown', {{ bubbles: true }})); out.focus(); out.click(); await soon(40); \
         const early = heard.length; word(field, 'か'); over(field); await soon(60); return [early, {state}, heard];"
    ));
    let told = json!(["Committed e0", "TextInput e0", "FocusLost e0"]);
    assert_eq!(got, json!([0, [["か", ""], ["", ""]], told]), "a button outside");
    // Of a field that is taken out of the page no more is heard.
    let got = run(&format!(
        "press('e1'); lift('e1'); await soon(); field.remove(); await soon(60); return [{state}, heard[0], heard.at(-1)];"
    ));
    assert_eq!(got, json!([[["k", ""], ["", ""]], "Committed e0", "Click e1"]), "a field removed");

    // A Backspace that comes late takes the letter: no word is left. One that
    // Safari only took out to put it in elsewhere is what the person saw. It
    // is told as the word ends, not at the next turn.
    for (steps, text, told) in [
        ("field.value = ' '; over(field);", "", "Cancelled e0"),
        (
            "field.value = ' '; const put = new InputEvent('beforeinput', { bubbles: true, cancelable: true, composed: true }); \
             Object.defineProperty(put, 'inputType', { value: 'insertFromComposition' }); \
             at('e1').shadowRoot.activeElement.dispatchEvent(put);",
            "k",
            "Committed e0",
        ),
    ] {
        let got = run(&format!(
            "press('e1'); lift('e1'); {steps} const at_once = heard[0]; await soon(60); return [{state}, at_once];"
        ));
        assert_eq!(got, json!([[[text, ""], ["", ""]], told]), "{steps}");
    }

    // Nobody waits for good for a word that no browser ends: 120 turns of
    // the page, or 60 while the finger is down.
    for (lift, turns, last) in [("lift('e1');", 120, "Click e1"), ("", 60, "PointerDown e1")] {
        let got = run(&format!(
            "const set = setTimeout; let turns = 0; \
             globalThis.setTimeout = (run, wait) => set(run, wait === 25 ? (turns++, 0) : wait); \
             press('e1'); {lift} while (!heard.length) await new Promise((done) => set(done, 0)); \
             return [turns, {state}, heard[0], heard.at(-1)];"
        ));
        let want = json!([turns, [["k", ""], ["", ""]], "Committed e0", last]);
        assert_eq!(got, want, "no end, {lift}");
    }
    // Nor when a page is hidden, a form sent, or a button pressed, which may
    // need the press.
    for (what, last) in [
        ("lift('b')", "Click b"),
        ("document.dispatchEvent(new Event('visibilitychange'))", "Lifecycle undefined"),
        (
            "host.root.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))",
            "PointerDown b",
        ),
        ("host.end()", "PointerDown b"),
    ] {
        let got = run(&format!(
            "press('b'); await soon(); const early = heard.length; {what}; \
             return [early, heard[0], heard.at(-1), host.state.text[0]];"
        ));
        assert_eq!(got, json!([0, "Committed e0", last, "k"]), "{what}");
    }
}

// The same of a Live session: what is sent is in that order, also where the
// focus is, and a button waits, for no press of a session's needs the browser.
#[test]
fn a_session_is_sent_a_word_with_its_last_letter_and_then_the_press() {
    const NAME: &str = "a_session_is_sent_a_word_with_its_last_letter_and_then_the_press";
    let Some(browser) = browser_or_skip(NAME) else { return };
    for (to, again, denied) in
        [("e1", false, false), ("b", false, false), ("e1", true, false), ("e1", false, true)]
    {
        let (_server, page) = editors(&browser);
        let got = page
            .eval(&format!(
                "(async () => {{ const rn = await import('/rn.js'); const element = host.realize(); host.end(); \
                   const live = new ((await import('/rn-live.js')).default(rn))({{ i: 0, s: null }}, host.root); const sent = []; let was = null; \
                   globalThis.WebSocket = class {{ readyState = 1; close() {{}} send(text) {{ \
                     const {{ frame, event, focused }} = JSON.parse(text); \
                     if (frame === 'event') sent.push(event.composition?.Committed?.text ?? event.event); \
                     else if (frame === 'host' && focused !== was) sent.push(`at ${{was = focused}}`); }} }}; \
                   live.connect(); const {{ socket }} = live, hears = (frame) => socket.onmessage({{ data: JSON.stringify(frame) }}); \
                   hears({{ frame: 'welcome', session: 's', secret: 't' }}); live.listen(); \
                   hears({{ frame: 'dom', acknowledged: 0, element }}); \
                   const at = (id) => document.getElementById(`i0-${{id}}`); \
                   const say = (field, Kind, type) => field.dispatchEvent(new Kind(type, {{ bubbles: true, composed: true }})); \
                   const soon = (time) => new Promise((done) => setTimeout(done, time)); \
                   at('e0').focus(); const field = at('e0').shadowRoot.activeElement; \
                   say(field, CompositionEvent, 'compositionstart'); field.value = ' k'; say(field, InputEvent, 'input'); \
                   await soon(40); sent.length = 0; \
                   at('{to}').dispatchEvent(new PointerEvent('pointerdown', {{ bubbles: true }})); \
                   at('{to}').focus(); at('{to}').click(); live.tellHost(); \
                   hears({{ frame: 'dom', acknowledged: 0, element: {{ ...element, c: [] }} }}); if ({again}) live.connect(); \
                   await soon(40); const early = [...sent, at('e0')?.isConnected]; \
                   if ({denied}) {{ hears({{ frame: 'denied', status: 403 }}); \
                     return [early, sent.slice(0, 3), !!at('e0') || !document.querySelector('[data-rn-denied]')]; }} \
                   field.value = ' か'; say(field, InputEvent, 'input'); say(field, CompositionEvent, 'compositionend'); \
                   await soon(60); return [early, sent.slice(0, 3), at('e0')?.isConnected ?? false]; }})()"
            ))
            .unwrap();
        // With another connection a frame of the one before is of no use, and
        // what was done waits for its welcome.
        // What the person may not see is gone at once, with the word as it was.
        let word = if denied { "k" } else { "か" };
        let sent = if again { json!([]) } else { json!([word, format!("at {to}"), "click"]) };
        assert_eq!(got, json!([[true], sent, again]), "{to}, {again}, denied: {denied}");
    }
}

// U41b round 7, 1: a custom element that the page takes out or moves while a
// word is composed in it lost the word where no event tells of that, and went
// on believing that it had the focus. The word ends as it is. Where the focus
// goes along with a move, both go on.
#[test]
fn a_custom_element_that_is_moved_keeps_its_word_and_knows_where_the_focus_is() {
    const NAME: &str = "a_custom_element_that_is_moved_keeps_its_word_and_knows_where_the_focus_is";
    let Some(browser) = browser_or_skip(NAME) else { return };
    let ended = json!(["に", "", null]);
    for silent in [false, true] {
        for (how, after) in [
            ("node.remove()", &ended),
            ("node.remove(); document.body.append(node)", &ended),
            ("document.body.prepend(node)", &ended),
            ("document.body.moveBefore(node, document.body.firstChild)", &json!(["", "に", "e0"])),
        ] {
            let (_server, page) = editors(&browser);
            if how.contains("moveBefore")
                && page.eval("'moveBefore' in Element.prototype").unwrap() == false
            {
                continue;
            }
            let got = page
                .eval(&format!(
                    "(async () => {{ const rn = await import('/rn.js'); let removing = false; \
                       await rn.defineElement('x-ed', (await import('/m.js')).default, JSON.parse(JSON.stringify(host.state))); \
                       if ({silent}) for (const type of ['blur', 'focusout']) addEventListener(type, (event) => {{ if (removing) event.stopImmediatePropagation(); }}, true); \
                       const node = document.createElement('x-ed'); document.body.append(node); \
                       const editor = node.querySelector('[role=textbox]'); editor.focus(); \
                       const field = editor.shadowRoot.activeElement; const send = (Kind, type) => field.dispatchEvent(new Kind(type, {{ bubbles: true, composed: true }})); \
                       send(CompositionEvent, 'compositionstart'); field.value += 'に'; send(InputEvent, 'input'); \
                       const {{ island }} = node; const now = () => [island.state.text[0], island.state.composed[0], island.state.focus]; \
                       removing = true; {how}; removing = false; const got = [now()]; \
                       await new Promise((done) => setTimeout(done, 20)); \
                       if (field.isConnected) send(CompositionEvent, 'compositionend'); \
                       got.push(node.isConnected ? now()[0] : 'に'); \
                       if (!node.isConnected || got[0][1]) return [...got, true]; \
                       editor.focus(); return [...got, editor.shadowRoot.activeElement !== field]; }})()"
                ))
                .unwrap();
            assert_eq!(got, json!([after, "に", true]), "{how}, silent: {silent}");
        }
    }
}

// A Live session that starts from another view than the page's markup: a word
// that is composed in that goes with its editor, by the same rule.
#[test]
fn a_first_frame_that_replaces_the_page_ends_a_word_by_the_same_rule() {
    let Some(browser) =
        browser_or_skip("a_first_frame_that_replaces_the_page_ends_a_word_by_the_same_rule")
    else {
        return;
    };
    for (left, ended) in [("['e', 'editor']", "Committed"), ("['i', 'input']", "Cancelled")] {
        let state = json!({ "root": "root", "nodes": [["e", "editor"]], "heard": [] });
        let (_server, page) = island(&browser, REMOVED, &state);
        let told = page
            .eval(&format!(
                "(async () => {{ const rn = await import('/rn.js'); \
                   host.state.root = 'other'; host.state.nodes = [{left}]; const element = host.realize(); \
                   host.end(); \
                   const live = new ((await import('/rn-live.js')).default(rn))({{ i: 0, s: null }}, host.root); const told = []; \
                   live.socket = {{ readyState: 1, close() {{}}, send(frame) {{ \
                     const {{ event }} = JSON.parse(frame); \
                     if (event?.event === 'composition') told.push(Object.keys(event.composition)[0] === '0' ? event.composition : Object.keys(event.composition)[0]); }} }}; \
                   live.receive({{ frame: 'welcome', session: 's', secret: 't' }}); live.listen(); \
                   const node = document.getElementById('i0-e'); node.focus(); \
                   const field = node.shadowRoot.activeElement; \
                   field.dispatchEvent(new CompositionEvent('compositionstart', {{ bubbles: true, composed: true }})); \
                   field.value += 'x'; field.dispatchEvent(new InputEvent('input', {{ bubbles: true, composed: true }})); \
                   live.receive({{ frame: 'dom', acknowledged: 0, element }}); \
                   return [told, node.isConnected]; }})()"
            ))
            .unwrap();
        assert_eq!(told, json!([["Started", "Updated", ended], false]), "{left}");
    }
}

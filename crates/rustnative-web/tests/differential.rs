//! A differential oracle for the declaration vocabulary's values (plan Task
//! 2.2, step 4): for generated value texts in the Web-facing subset, where
//! both the browser's own CSS parser and `rustnative_style::value::parse_value`
//! accept a text, they agree on what it means — the length in pixels, the
//! number, or the 8-bit sRGB colour.
//!
//! The browser stands in for `cssparser`/`lightningcss`: `cssparser` is in
//! the registry cache, but its licence (MPL-2.0) is outside `deny.toml`'s
//! list, and the browser is the parser the Web backend's output actually
//! meets.

#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    reason = "a failed expectation in an integration test is the test failing; channels are rounded into 0–255 first"
)]

use rustnative_style::value::parse_value;
use rustnative_style::{StyleValue, ValueKind};
use rustnative_web_testing::{Response, StaticServer, browser_or_skip};
use serde_json::{Value, json};

/// Value texts for each kind: a small generated grid of spellings.
fn texts() -> Vec<(ValueKind, &'static str, String)> {
    let mut out = Vec::new();
    let numbers = ["0", "1", "1.5", "-2", ".5", "1e1", "+3", "0.125", "10.0005", "2.", "007"];
    for number in numbers {
        for unit in ["px", "rem", "em", "PX", "%", ""] {
            out.push((ValueKind::Length, "padding-top", format!("{number}{unit}")));
        }
        out.push((ValueKind::Ratio, "opacity", number.to_owned()));
        out.push((ValueKind::Ratio, "opacity", format!("{number}%")));
        out.push((ValueKind::Weight, "font-weight", format!("{number}00")));
    }
    for calc in [
        "calc(1px + 2px)",
        "calc(2 * 1.5rem)",
        "calc((1rem + 2rem) / 2)",
        "calc(10px - 4px)",
        "calc(calc(1px * 3) + 1px)",
        "calc(1rem - 1rem)",
    ] {
        out.push((ValueKind::Length, "padding-top", calc.to_owned()));
    }
    for color in [
        "#1e90ff",
        "#ABC",
        "#11223344",
        "rgb(30 144 255)",
        "rgb(30, 144, 255)",
        "rgba(30, 144, 255, 0.5)",
        "rgb(10% 20% 30%)",
        "rgb(300 0 0)",
        "hsl(210 100% 56%)",
        "hsl(120deg, 100%, 25%)",
        "hsl(-30 50% 50%)",
        "oklch(62.8% 0.2577 29.23)",
        "oklch(0.7 0.1 200)",
        "oklch(50% 0.05 90 / 0.5)",
        "color-mix(in srgb, #ff0000 25%, #0000ff)",
        "color-mix(in srgb, red, blue)",
        // CSS Color 5 normalisation: a sum under 100% scales the alpha, a
        // sum over 100% is normalised, and both 0% is invalid.
        "color-mix(in srgb, #ff0000 25%, #0000ff 25%)",
        "color-mix(in srgb, #ff0000 80%, #0000ff 40%)",
        "color-mix(in srgb, #ff0000 0%, #0000ff 0%)",
        "color-mix(in oklab, #ff0000 30%, transparent 30%)",
        "transparent",
        "white",
        "black",
    ] {
        out.push((ValueKind::Color, "color", color.to_owned()));
    }
    out
}

/// What ours makes of `text`, in the browser's terms, or `None` when ours
/// refuses it.
fn ours(kind: ValueKind, text: &str) -> Option<Value> {
    match parse_value(kind, text).ok()? {
        StyleValue::Length(length) => Some(json!(length.to_px_f64(16.0, 16.0))),
        StyleValue::Number(number) => Some(json!(number.to_f64())),
        StyleValue::Color(color) => {
            Some(json!([color.red, color.green, color.blue, f64::from(color.alpha) / 255.0]))
        }
        other => panic!("{text}: an unexpected value {other:?}"),
    }
}

/// For each `[property, text]`: `null` when the browser refuses the text,
/// otherwise its computed length in px, number, or `[r, g, b, a]`.
const BROWSER: &str = r"(cases) => cases.map(([property, text]) => {
  if (!CSS.supports(property, text)) return null;
  const element = document.createElement('div');
  element.style.fontSize = '16px';
  element.style.setProperty(property, text);
  document.body.append(element);
  const computed = getComputedStyle(element).getPropertyValue(property);
  element.remove();
  if (property === 'color') {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    const context = canvas.getContext('2d', { colorSpace: 'srgb' });
    context.fillStyle = text;
    context.fillRect(0, 0, 1, 1);
    const [r, g, b, a] = context.getImageData(0, 0, 1, 1).data;
    return [r, g, b, a / 255];
  }
  return parseFloat(computed);
})";

#[test]
fn where_the_browser_and_the_vocabulary_both_accept_a_value_they_agree() {
    let Some(browser) =
        browser_or_skip("where_the_browser_and_the_vocabulary_both_accept_a_value_they_agree")
    else {
        return;
    };
    let server = StaticServer::start().unwrap();
    server.set(
        "/",
        Response::ok("text/html; charset=utf-8", "<!doctype html><title>t</title><body>"),
    );
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();

    let texts = texts();
    let cases: Vec<Value> =
        texts.iter().map(|(_, property, text)| json!([property, text])).collect();
    let answers = page.eval(&format!("({BROWSER})({})", Value::Array(cases))).unwrap();
    let mut compared = 0;
    for ((kind, property, text), browser) in texts.iter().zip(answers.as_array().unwrap()) {
        let Some(ours) = ours(*kind, text) else { continue };
        if browser.is_null() {
            continue;
        }
        compared += 1;
        let agree = match (&ours, browser) {
            (Value::Array(ours), Value::Array(theirs)) => {
                // Alpha is compared at the canvas's premultiplied precision.
                let opaque = theirs[3].as_f64().unwrap() > 0.99;
                ours.iter().zip(theirs).enumerate().all(|(index, (a, b))| {
                    let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
                    if index == 3 {
                        (a - b).abs() <= 1.0 / 255.0 + 1e-9
                    } else {
                        !opaque || (a - b).abs() <= 1.0
                    }
                })
            }
            (ours, theirs) => {
                let (a, b) = (ours.as_f64().unwrap(), theirs.as_f64().unwrap());
                // The model keeps 1/1000 of the written unit, so a length
                // in `rem` or `em` may round by up to 16/1000 px.
                (a - b).abs() <= 0.016 + 1e-9
            }
        };
        assert!(agree, "{property}: `{text}`: ours {ours}, the browser's {browser}");
    }
    assert!(compared > 60, "enough texts are accepted by both: {compared}");
}

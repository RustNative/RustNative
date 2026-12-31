//! A form's rules mean the same in the browser as on the server (L8.8).
//!
//! `src/forms/rules.rs` is the one definition: this translates it to
//! JavaScript with the client translator, runs it in Node on generated
//! input, and holds every answer to [`Schema::check`]'s on the same input.
//! It is `rustnative-web/tests/client_subset_generated.rs`'s harness, with
//! the rules for its program. The generated inputs are the same in every run.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use proptest::prelude::*;
use proptest::strategy::ValueTree as _;
use proptest::test_runner::TestRunner;
use quote::ToTokens as _;
use rustnative_data::{Field, Rule, Schema};

/// What the client asks of the rules, in the client subset: one line for each
/// input, with the verdict of each field of [`schema`] on it.
const CLIENT: &str = r#"
    #[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    pub struct State { pub raw: Vec<String>, pub out: String }

    pub fn verdict(wrong: bool, code: &str) -> String {
        if wrong { code.to_string() } else { "ok".to_string() }
    }

    pub fn verdicts(raw: &str) -> String {
        let text = raw.trim();
        if text.is_empty() {
            return "ok ok ok blank false".to_string();
        }
        let short = verdict(too_short(text, 3), "form-too-short");
        let long = verdict(too_long(text, 8), "form-too-long");
        let email = verdict(!looks_like_email(text), "form-email");
        let age = match whole_number(text) {
            Some(number) => if outside(number, -5, 130) { "form-range".to_string() } else { format!("{number}") },
            None => "form-not-a-number".to_string(),
        };
        let choice = match yes_or_no(text) {
            Some(yes) => format!("{yes}"),
            None => "form-not-a-choice".to_string(),
        };
        format!("{short} {long} {email} {age} {choice}")
    }

    impl State {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {
            let mut out = String::new();
            for raw in &self.raw {
                out.push_str(&verdicts(raw));
                out.push_str("\n");
            }
            self.out = out;
        }
        pub fn view(&self) -> Node { Node::label("out", self.out.clone()) }
    }
"#;

const SHORT: Field<String> = Field::text("short");
const LONG: Field<String> = Field::text("long");
const EMAIL: Field<String> = Field::text("email");
const AGE: Field<i64> = Field::integer("age");
const CHOICE: Field<bool> = Field::boolean("choice");

/// The server's answer, in the client's words.
fn server(raw: &str) -> String {
    /// The first error's code, or the checked value.
    fn verdict(
        schema: &Schema,
        raw: &str,
        value: impl Fn(&rustnative_data::Valid) -> String,
    ) -> String {
        let name = schema.names().next().unwrap();
        match schema.check(&BTreeMap::from([(name.to_owned(), raw.to_owned())])) {
            Ok(valid) => value(&valid),
            Err(errors) => errors.get(name).unwrap()[0].code.clone(),
        }
    }
    let ok = |_: &rustnative_data::Valid| "ok".to_owned();
    [
        verdict(&Schema::new().field(SHORT, [Rule::MinLength(3)]), raw, ok),
        verdict(&Schema::new().field(LONG, [Rule::MaxLength(8)]), raw, ok),
        verdict(&Schema::new().field(EMAIL, [Rule::Email]), raw, ok),
        verdict(&Schema::new().field(AGE, [Rule::Range(-5, 130)]), raw, |valid| {
            valid.get(AGE).map_or_else(|_| "blank".to_owned(), |age| age.to_string())
        }),
        verdict(&Schema::new().field(CHOICE, []), raw, |valid| {
            valid.get(CHOICE).unwrap().to_string()
        }),
    ]
    .join(" ")
}

const HARNESS: &str = r#"
import * as rn from "./rn.mjs";
import client from "./rules.mjs";
import { readFileSync } from "node:fs";
const { raw, event } = JSON.parse(readFileSync(process.argv[2], "utf8"));
const nothing = new Proxy({}, { get: () => () => {} });
const answers = raw.map((text) => {
  try {
    return client(rn, {}).update({ raw: [text], out: "" }, event, nothing).out.trimEnd();
  } catch (error) {
    if (error instanceof rn.Panic) return `panic: ${error.message}`;
    throw error;
  }
});
process.stdout.write(JSON.stringify(answers));
"#;

fn browser(node: &Path, raw: &[String]) -> Vec<String> {
    let rules = syn::parse_file(include_str!("../src/forms/rules.rs")).unwrap();
    let rules = rules.items.iter().map(|item| item.to_token_stream().to_string());
    let module = format!(
        "mod client {{ use rustnative_core::{{Event, Node}}; use rustnative_web::Effects; {} {CLIENT} }}",
        rules.collect::<Vec<_>>().join("\n")
    );
    let mut module: syn::ItemMod = syn::parse_str(&module).unwrap();
    let translation = rustnative_webgen::translate(&mut module)
        .unwrap_or_else(|errors| panic!("the rules left the client subset: {errors:?}"));

    let directory = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("rn-forms-client-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("rn.mjs"), rustnative_web::runtime::RUNTIME_JS).unwrap();
    std::fs::write(directory.join("rules.mjs"), translation.js).unwrap();
    std::fs::write(directory.join("harness.mjs"), HARNESS).unwrap();
    let event = rustnative_web::client::event_json(&rustnative_core::Event::Click {
        target: rustnative_core::NodeId::from_key("go"),
    })
    .unwrap();
    let input = serde_json::json!({ "raw": raw, "event": event }).to_string();
    std::fs::write(directory.join("input.json"), input).unwrap();
    let output = Command::new(node)
        .arg(directory.join("harness.mjs"))
        .arg(directory.join("input.json"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    std::fs::remove_dir_all(&directory).unwrap();
    serde_json::from_slice(&output.stdout).unwrap()
}

fn input() -> impl Strategy<Value = String> {
    let pieces = vec![
        "@",
        ".",
        "a",
        "bc",
        "example.com",
        "é",
        "😀",
        " ",
        "\t",
        "\n",
        "\u{a0}",
        "\u{feff}",
        "-",
        "+",
        "0",
        "7",
        "13",
        "130",
        "true",
        "on",
        "off",
    ];
    prop_oneof![
        4 => prop::collection::vec(prop::sample::select(pieces), 0..7)
            .prop_map(|pieces| pieces.concat()),
        1 => (-10_i64..140).prop_map(|number| number.to_string()),
        1 => any::<i64>().prop_map(|number| number.to_string()),
        1 => prop::sample::select(vec!["true", "false", "on", "off", "1", "0", "TRUE", "yes"])
            .prop_map(str::to_owned),
        1 => "\\PC{0,12}",
    ]
}

/// Whether `raw` is a whole number the server reads and a JavaScript number
/// cannot hold exactly: the documented difference (`src/forms/rules.rs`).
fn beyond_javascript(raw: &str) -> bool {
    raw.trim().parse::<i64>().is_ok_and(|number| number.unsigned_abs() > (1 << 53) - 1)
}

#[test]
fn the_rules_answer_the_same_in_the_browser_and_on_the_server() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: Node is not installed");
        return;
    };
    let mut runner = TestRunner::deterministic();
    let mut raw =
        ["", " ", "a@b.c", "a@b", "@b.c", "a@.c", "a@b.", "a @b.c", "a@b@c.d", "+5", "-6", "éa"]
            .map(str::to_owned)
            .to_vec();
    raw.extend((0..2000).map(|_| input().new_tree(&mut runner).unwrap().current()));
    let edge = 1_i64 << 53;
    for number in [edge - 1, edge, 1 - edge, -edge, i64::MAX, i64::MIN] {
        raw.push(number.to_string());
    }
    raw.push("9223372036854775808".to_owned()); // no `i64`: refused by both
    // White space to both trims, and a control character, which `\PC` never
    // makes (U46 review).
    raw.extend(["\u{85}5\u{85}", "\u{b}5", "\u{c}5\u{2028}"].map(str::to_owned));
    let answers = browser(&node, &raw);
    assert_eq!(answers.len(), raw.len());
    for (raw, browser) in raw.iter().zip(answers) {
        let server = server(raw);
        if beyond_javascript(raw) {
            assert!(server.contains("form-range"), "the server reads {raw:?}: {server}");
            let refused = server.replace("form-range", "form-not-a-number");
            assert_eq!(browser, refused, "the browser refuses {raw:?} as no whole number");
        } else {
            assert_eq!(browser, server, "the browser's answer (left) for {raw:?}");
        }
    }
}

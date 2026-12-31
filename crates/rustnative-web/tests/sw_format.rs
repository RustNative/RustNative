//! The service worker's `IndexedDB` database `rn-sw`, version 2
//! (`docs/formats.md`): the calls a page made offline, queued by one worker
//! and replayed by the next, perhaps a later build's. No `IndexedDB` runs in
//! these tests, so the frozen record is checked against the worker's source:
//! it opens version 2 with the fixture's stores, writes a call with exactly
//! the fixture's fields, and reads none the fixture lacks. A change to the
//! record is a version 3, an upgrade step in `onupgradeneeded`, and a new
//! fixture. Another value of `stale` is not: every version 2 worker leaves a
//! call alone, and tells the pages of it, for any value that is true.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::BTreeSet;

use rustnative_web::runtime::SW_JS;
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/sw/rn-sw-v2.json")).unwrap()
}

/// The names of an object literal's fields, from `{ a: x, b, c: y }`.
fn literal_fields(literal: &str) -> BTreeSet<String> {
    let mut depth = 0;
    let mut fields = BTreeSet::new();
    let mut start = true;
    let mut name = String::new();
    for c in literal.chars() {
        match c {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => depth -= 1,
            ',' if depth == 1 => {
                fields.insert(std::mem::take(&mut name));
                start = true;
            }
            ':' if depth == 1 => start = false,
            _ if depth == 1 && start && (c.is_alphanumeric() || c == '_') => name.push(c),
            _ => {}
        }
    }
    if !name.is_empty() {
        fields.insert(name);
    }
    fields
}

#[test]
fn rn_sw_v2_is_what_the_worker_opens_writes_and_reads() {
    let frozen = fixture();
    assert!(SW_JS.contains(r#"indexedDB.open("rn-sw", 2)"#), "the worker opens rn-sw version 2");
    assert_eq!(frozen["version"], 2);
    assert!(
        SW_JS.contains(r#"createObjectStore("calls", { keyPath: "id", autoIncrement: true })"#)
    );
    assert!(SW_JS.contains(r#"createObjectStore("meta")"#));
    assert!(SW_JS.contains(r#"meta.put(owner, "owner")"#), "meta holds the owner under `owner`");
    assert_eq!(frozen["meta"]["owner"], "ada");
    // Beside it, and never under it: an earlier worker takes that for a person.
    assert!(
        SW_JS.contains(r#"meta.put([VERSION, ...names], "nobody")"#),
        "meta holds that nobody is known"
    );

    let call = frozen["call"].as_object().unwrap();
    let fixture_fields: BTreeSet<String> = call.keys().cloned().collect();
    // What `keep` writes, with `tries` and `next` when an attempt still runs.
    let start = SW_JS.find("const saved = {").unwrap() + "const saved = ".len();
    let rest = SW_JS.get(start..).unwrap();
    let literal = rest.get(..=rest.find("};").unwrap()).unwrap();
    let mut written = literal_fields(literal);
    written.extend(["tries", "next"].map(String::from));
    assert!(SW_JS.contains("saved.tries = 1; saved.next = now + 5000;"));
    // The store's key, and the mark a stale call gets.
    written.extend(["id", "stale"].map(String::from));
    // Written back through `putBack`, which checks the call is still
    // queued in the same transaction.
    assert!(SW_JS.contains("putBack({ ...saved, stale: true })"));
    assert_eq!(written, fixture_fields, "a queued call has exactly the fixture's fields");

    // Every field the worker reads from a stored call is one a version-2
    // call has: as `saved` in the replay, and as `call` where it picks out
    // the stale ones (`calls.filter((call) => call.stale)`).
    let mut read_fields = BTreeSet::new();
    for name in ["saved.", "call."] {
        for read in SW_JS.split(name).skip(1) {
            let field: String = read.chars().take_while(|c| c.is_alphanumeric()).collect();
            assert!(fixture_fields.contains(&field), "the worker reads `{name}{field}`, not in v2");
            read_fields.insert(format!("{name}{field}"));
        }
    }
    assert!(read_fields.contains("call.stale"), "{read_fields:?}");
    assert!(call["headers"].as_array().unwrap().iter().any(|pair| pair[0] == "x-rn-owner"));
}

// U47 re-review 3, T1: a call whose outcome is unknown was not marked, so the
// next replay sent it again.
#[test]
fn a_call_marked_unknown_is_a_version_2_call_that_is_never_sent() {
    let unknown: Value =
        serde_json::from_str(include_str!("fixtures/sw/rn-sw-v2-unknown.json")).unwrap();
    let mut expected = fixture();
    expected["call"]["stale"] = "unknown".into();
    assert_eq!(unknown, expected, "the same record, but for the mark");

    assert!(SW_JS.contains(r#"putBack({ ...saved, stale: "unknown" })"#), "the worker marks it");
    // Any mark that is true keeps the call from being sent, and from being
    // dropped for its age.
    let skipped = SW_JS.find("if (saved.stale) continue;").unwrap();
    let expiry = SW_JS.find("if (!(saved.expires > now))").unwrap();
    let sent = SW_JS.find("await fetch(saved.url").unwrap();
    assert!(skipped < expiry && expiry < sent);
    assert!(SW_JS.contains(r#"saved.stale === "unknown" ? "rn:unknown-calls" : "rn:stale-calls""#));
}

//! Every version of the inspection protocol still reads (Task 1.9): the
//! lines in `tests/fixtures/inspect/` are frozen, never edited — requests
//! a `rustnative inspect` of that version sent, and replies it read. A
//! protocol change is a new `PROTOCOL_VERSION` and a new fixture.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use rustnative_core::inspect::{Hello, PROTOCOL_VERSION, Reply, Request};
use serde_json::Value;

#[test]
fn fixture_v1_still_loads() {
    let lines: Vec<&str> = include_str!("fixtures/inspect/v1.jsonl").lines().collect();
    let (requests, replies) = lines.split_at(7);
    let requests: Vec<Request> = requests
        .iter()
        .map(|line| {
            let envelope: Value = serde_json::from_str(line).unwrap();
            assert_eq!(envelope["version"], 1);
            assert_eq!(envelope["token"], "0123456789abcdef");
            serde_json::from_value(envelope["request"].clone()).unwrap()
        })
        .collect();
    assert_eq!(requests[0], Request::Hello);
    assert_eq!(requests[1], Request::Tree { window: Some(2) });
    assert_eq!(requests[2], Request::State { path: "main/editor".into(), window: None });
    assert_eq!(
        requests[3],
        Request::SetState {
            path: "main/editor".into(),
            field: "draft".into(),
            value: Value::from("Dear Ada,"),
            window: None,
        }
    );
    assert_eq!(requests[4], Request::Trace { since: 40 });
    assert_eq!(requests[5], Request::StartRecording { redact: vec!["password".into()] });
    assert_eq!(requests[6], Request::Quit);

    let Reply::Ok(hello) = serde_json::from_str(replies[0]).unwrap() else { panic!("not ok") };
    let hello: Hello = serde_json::from_value(hello).unwrap();
    assert_eq!((hello.version, hello.backend.as_str(), hello.windows), (1, "headless", vec![1, 2]));
    assert_eq!(
        serde_json::from_str::<Reply>(replies[1]).unwrap(),
        Reply::Error("wrong token".into())
    );
}

/// The fixture above is the current version's: a protocol change must add
/// `v2.jsonl` and its test before this can move.
#[test]
fn the_current_protocol_has_a_fixture() {
    assert_eq!(PROTOCOL_VERSION, 1);
}

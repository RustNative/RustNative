//! Every version of the inspection protocol still reads (Task 1.9): the
//! lines in `tests/fixtures/inspect/` are frozen, never edited — requests
//! a `rustnative inspect` of that version sent, and replies it read. A
//! protocol change is a new `PROTOCOL_VERSION` and a new fixture.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use rustnative_core::inspect::{
    CapabilityReport, ComponentInfo, Endpoint, Hello, HistoryEntry, LayoutExplanation, NodeInfo,
    PROTOCOL_VERSION, RealizedObject, Recording, Reply, Request, StyleExplanation, TraceEntry,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// `value` reads as a `T` and writes back exactly as frozen: no field the
/// CLI reads was renamed, dropped, or reshaped.
fn reads_back<T: DeserializeOwned + Serialize>(value: &Value) -> T {
    let read: T = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(&serde_json::to_value(&read).unwrap(), value);
    read
}

fn ok(line: &str) -> Value {
    let Reply::Ok(value) = serde_json::from_str(line).unwrap() else { panic!("not ok: {line}") };
    value
}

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
    assert_eq!(
        requests[5],
        Request::StartRecording { redact: vec!["password".into()], reveal: Vec::new() }
    );
    assert_eq!(requests[6], Request::Quit);

    let Reply::Ok(hello) = serde_json::from_str(replies[0]).unwrap() else { panic!("not ok") };
    let hello: Hello = serde_json::from_value(hello).unwrap();
    assert_eq!((hello.version, hello.backend.as_str(), hello.windows), (1, "headless", vec![1, 2]));
    assert_eq!(
        serde_json::from_str::<Reply>(replies[1]).unwrap(),
        Reply::Error("wrong token".into())
    );

    // One reply of each shape `rustnative inspect` renders.
    let tree: NodeInfo = reads_back(&ok(replies[2]));
    assert_eq!(tree.children[0].text.as_deref(), Some("Hello"));
    let components: Vec<ComponentInfo> = reads_back(&ok(replies[3]));
    assert_eq!(components[0].path, "main/editor");
    let realized: Vec<RealizedObject> = reads_back(&ok(replies[4]));
    assert_eq!(realized[0].rect, Some([0, 0, 120, 24]));
    let layout: LayoutExplanation = reads_back(&ok(replies[5]));
    assert_eq!(layout.reasons.len(), 1);
    let style: StyleExplanation = reads_back(&ok(replies[6]));
    assert_eq!(style.sources.len(), 2);
    let trace: Vec<TraceEntry> = reads_back(&ok(replies[7]));
    assert_eq!(trace[1].seq, 41);
    let caps: CapabilityReport = reads_back(&ok(replies[8]));
    assert_eq!(caps.refused[0].what, "menus");
    let history: Vec<HistoryEntry> = reads_back(&ok(replies[9]));
    assert_eq!(history[0].cause, "event");
    assert_eq!(replies.len(), 10, "a new reply line needs its check here");
}

/// A recording as `rustnative inspect stop` writes it, which `to-test`
/// reads back and turns into a test.
#[test]
fn recording_v1_still_reads_and_becomes_a_test() {
    let value: Value =
        serde_json::from_str(include_str!("fixtures/inspect/recording-v1.json")).unwrap();
    let recording: Recording = reads_back(&value);
    assert_eq!((recording.version, recording.inputs.len()), (1, 3));
    let test = recording.to_test("replays_v1", "app::Root::new(())");
    assert!(test.contains("fn replays_v1"), "{test}");
}

/// The endpoint file `<pid>.json` an inspectable application publishes and
/// `rustnative inspect` reads.
#[test]
fn endpoint_file_v1_still_reads() {
    let frozen = include_str!("fixtures/inspect/endpoint-v1.json").trim();
    let endpoint = Endpoint::from_file(frozen.as_bytes()).unwrap().unwrap();
    assert_eq!((endpoint.pid, endpoint.addr.port()), (4242, 52811));
    assert_eq!(endpoint.to_file().unwrap(), frozen.as_bytes());
    // Not all of it is written yet.
    assert_eq!(Endpoint::from_file(&frozen.as_bytes()[..40]).unwrap(), None);
    for (other, said) in [
        (frozen.replace("\"format\":1", "\"format\":2"), "in format 2"),
        (frozen.replace("\"format\":1,", ""), "names no format"),
    ] {
        let refused = Endpoint::from_file(other.as_bytes()).unwrap_err().to_string();
        assert!(refused.contains(said) && refused.contains("reads format 1"), "{refused}");
        assert!(!refused.contains("0123456789abcdef"), "the token is a secret: {refused}");
    }
}

/// The fixture above is the current version's: a protocol change must add
/// `v2.jsonl` and its test before this can move.
#[test]
fn the_current_protocol_has_a_fixture() {
    assert_eq!(PROTOCOL_VERSION, 1);
}

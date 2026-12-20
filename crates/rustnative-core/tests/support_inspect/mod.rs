//! Generated inspection-protocol messages (plan task 3.12): `proptest`
//! strategies for every [`Request`] and [`Reply`], kept here so the public
//! types carry no test-only derive.

use proptest::prelude::*;
use rustnative_core::inspect::{OverlayMode, Reply, Request};
use serde_json::Value;

fn text() -> impl Strategy<Value = String> {
    // Any characters, quotes, backslashes, and controls included.
    proptest::collection::vec(any::<char>(), 0..12).prop_map(|chars| chars.into_iter().collect())
}

fn window() -> impl Strategy<Value = Option<u64>> {
    proptest::option::of(any::<u64>())
}

fn json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        text().prop_map(Value::String),
    ];
    leaf.prop_recursive(3, 16, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            proptest::collection::btree_map(text(), inner, 0..4)
                .prop_map(|map| Value::Object(map.into_iter().collect())),
        ]
    })
}

fn overlay() -> impl Strategy<Value = Option<OverlayMode>> {
    proptest::option::of(prop_oneof![
        Just(OverlayMode::Layout),
        Just(OverlayMode::Events),
        Just(OverlayMode::FrameCost),
    ])
}

/// Every request the protocol has.
pub fn request() -> impl Strategy<Value = Request> {
    prop_oneof![
        Just(Request::Hello),
        window().prop_map(|window| Request::Tree { window }),
        window().prop_map(|window| Request::Components { window }),
        window().prop_map(|window| Request::Realized { window }),
        (text(), window()).prop_map(|(path, window)| Request::State { path, window }),
        (text(), text(), json(), window()).prop_map(|(path, field, value, window)| {
            Request::SetState { path, field, value, window }
        }),
        (text(), window()).prop_map(|(node, window)| Request::ExplainLayout { node, window }),
        (text(), window()).prop_map(|(node, window)| Request::ExplainStyle { node, window }),
        any::<u64>().prop_map(|since| Request::Trace { since }),
        window().prop_map(|window| Request::Tasks { window }),
        Just(Request::Lifetimes),
        Just(Request::Capabilities),
        Just(Request::Mappers),
        proptest::option::of(text()).prop_map(|component| Request::History { component }),
        overlay().prop_map(|mode| Request::Overlay { mode }),
        (proptest::collection::vec(text(), 0..3), proptest::collection::vec(text(), 0..3))
            .prop_map(|(redact, reveal)| Request::StartRecording { redact, reveal }),
        Just(Request::StopRecording),
        text().prop_map(|css| Request::SetStyleFile { css }),
        (text(), text()).prop_map(|(locale, ftl)| Request::SetCatalogue { locale, ftl }),
        Just(Request::Quit),
        Just(Request::Stores),
        Just(Request::Jobs),
    ]
}

/// Every reply.
pub fn reply() -> impl Strategy<Value = Reply> {
    prop_oneof![json().prop_map(Reply::Ok), text().prop_map(Reply::Error)]
}

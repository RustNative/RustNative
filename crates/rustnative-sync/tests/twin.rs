//! A twin refuses a report ahead of its desire, device payloads fail with
//! a typed error, and the payload format is pinned by a frozen fixture
//! (L9-F34, Task 2.4, Task L9b.5).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_sync::Hlc;
use rustnative_sync::device::{DeviceError, Twin, Versioned, decode, encode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Thermostat {
    target: i32,
}

fn stamp(wall: u64) -> Hlc {
    Hlc { wall, counter: 0, replica: 2 }
}

// L9-F34
#[test]
fn a_report_ahead_of_the_desire_is_refused() {
    let mut twin = Twin::new(Thermostat { target: 21 }, stamp(1));
    let forged = Versioned { value: Thermostat { target: 21 }, version: 9, stamp: stamp(5) };
    assert_eq!(twin.report(forged), Err(DeviceError::AheadOfDesired { reported: 9, desired: 1 }));
    assert!(!twin.converged());
    let honest = Versioned { value: Thermostat { target: 21 }, version: 1, stamp: stamp(6) };
    assert_eq!(twin.report(honest), Ok(()));
    assert!(twin.converged());
}

// Task 2.4
#[test]
fn an_unreadable_payload_is_a_typed_error() {
    let error = decode::<Thermostat>(b"not json").unwrap_err();
    assert!(matches!(error, DeviceError::Decode(_)), "{error:?}");
    // U46, after U36 N2: it quoted the payload.
    let payload = br#"{"value":{"target":"typed"},"version":1,"stamp":null}"#;
    let error = decode::<Thermostat>(payload).unwrap_err().to_string();
    assert!(error.contains("Data error at line 1") && !error.contains("typed"), "{error}");
}

// Task L9b.5: version 1 of the desired/reported payload, frozen.
#[test]
fn the_version_1_payload_still_reads_and_writes_the_same() {
    let frozen = include_bytes!("fixtures/device/versioned-v1.json");
    let state = decode::<Thermostat>(frozen).unwrap();
    assert_eq!(
        state,
        Versioned {
            value: Thermostat { target: 21 },
            version: 3,
            stamp: Hlc { wall: 1_700_000_000_000, counter: 2, replica: 1 },
        }
    );
    assert_eq!(encode(&state).unwrap(), frozen.to_vec());
}

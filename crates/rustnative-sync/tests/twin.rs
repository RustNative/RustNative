//! A twin refuses a report ahead of its desire or far ahead of its clock,
//! device payloads fail with a typed error, and the payload format is pinned by a frozen fixture
//! (L9-F34, Task 2.4, Task L9b.5).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;
use std::time::Duration;

use rustnative_core::{AppError, ManualClock};
use rustnative_sync::device::{
    Actuate, DeviceAgent, DeviceError, DevicePolicy, Reported, Twin, Versioned, decode, encode,
};
use rustnative_sync::{ClockDrift, Hlc, HlcClock};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Thermostat {
    target: i32,
}

fn stamp(wall: u64) -> Hlc {
    Hlc { wall, counter: 0, replica: 2 }
}

/// The cloud's clock, at 1 000 000 ms.
fn cloud() -> HlcClock {
    HlcClock::with_clock(1, Arc::new(ManualClock::new()), Duration::from_secs(1_000))
}

fn report(target: i32, stamp: Hlc) -> Versioned<Thermostat> {
    Versioned { value: Thermostat { target }, version: 1, stamp }
}

// L9-F34
#[test]
fn a_report_ahead_of_the_desire_is_refused() {
    let mut twin = Twin::new(Thermostat { target: 21 }, stamp(1));
    let forged = Versioned { value: Thermostat { target: 21 }, version: 9, stamp: stamp(5) };
    assert_eq!(
        twin.report(forged, &cloud()),
        Err(DeviceError::AheadOfDesired { reported: 9, desired: 1 })
    );
    assert!(!twin.converged());
    let honest = Versioned { value: Thermostat { target: 21 }, version: 1, stamp: stamp(6) };
    assert_eq!(twin.report(honest, &cloud()), Ok(Reported::Newest));
    assert!(twin.converged());
}

// L9-F12
#[test]
fn a_report_from_a_clock_far_ahead_is_refused_and_the_next_one_counts() {
    let cloud = cloud();
    let mut twin = Twin::new(Thermostat { target: 21 }, cloud.now());
    let far = stamp(u64::MAX);
    let drift = ClockDrift { remote: far, physical: 1_000_000 };
    assert_eq!(twin.report(report(18, far), &cloud), Err(DeviceError::Drift(drift)));
    assert_eq!(twin.reported, None, "nothing is recorded");
    // Its clock is set, and it reports again.
    assert_eq!(twin.report(report(21, stamp(1_000_001)), &cloud), Ok(Reported::Newest));
    assert!(twin.converged());
    // The bound itself is believed, and the next desire comes after it.
    let edge = stamp(1_060_000);
    assert_eq!(twin.report(report(20, edge), &cloud), Ok(Reported::Newest));
    assert_eq!(twin.reported.as_ref().unwrap().stamp, edge);
    assert!(cloud.now() > edge);
}

// L9-F12
#[test]
fn a_twin_that_holds_a_report_from_the_future_takes_the_next_one() {
    let mut twin = Twin::new(Thermostat { target: 21 }, stamp(1));
    twin.reported = Some(report(18, stamp(u64::MAX)));
    assert_eq!(twin.report(report(21, stamp(1_000_001)), &cloud()), Ok(Reported::Newest));
    assert_eq!(twin.reported, Some(report(21, stamp(1_000_001))));
    // An honest one still outranks an earlier one that comes late.
    assert_eq!(twin.report(report(18, stamp(1_000_000)), &cloud()), Ok(Reported::NoNews));
    assert_eq!(twin.reported, Some(report(21, stamp(1_000_001))));
}

struct Obeys;

impl Actuate<Thermostat> for Obeys {
    fn apply(&mut self, desired: &Thermostat) -> Result<Thermostat, AppError> {
        Ok(desired.clone())
    }
}

// L9-F12, on the device: what it wrote while its clock was wrong would
// outrank every desire.
#[test]
fn a_local_change_from_the_future_does_not_outrank_a_desire() {
    // (the local change's stamp, what the device is after the desire)
    for (local, target) in [(u64::MAX, 21), (1_070_001, 21), (1_070_000, 18), (1_009_000, 18)] {
        let mut agent = DeviceAgent::new(Thermostat { target: 16 }, stamp(1));
        agent.local_change(Thermostat { target: 18 }, stamp(local));
        let desired = report(21, stamp(1_005_000));
        let now = stamp(1_010_000);
        agent.reconcile(&desired, DevicePolicy::LastWriterWins, &mut Obeys, now).unwrap();
        assert_eq!(agent.current().value.target, target, "a change at {local}");
        assert_eq!(agent.current().version, 1);
    }
}

// Server and sync review, 17: a device without a battery for its clock starts
// in 1970. The cloud took none of its reports, and said so to nobody.
#[test]
fn a_device_whose_clock_fell_back_is_heard() {
    let cloud = cloud();
    let mut twin = Twin::new(Thermostat { target: 21 }, cloud.now());
    let mut agent = DeviceAgent::new(Thermostat { target: 16 }, stamp(0));
    let hear = |agent: &mut DeviceAgent<Thermostat>, twin: &mut Twin<Thermostat>| {
        let report = agent.report().unwrap().clone();
        agent.sent(&report);
        assert_eq!(twin.report(report.clone(), &cloud), Ok(Reported::Newest));
        assert_eq!(twin.report(report, &cloud), Ok(Reported::NoNews), "again");
        twin.reported.as_ref().unwrap().value.target
    };
    let obey = |agent: &mut DeviceAgent<Thermostat>, twin: &Twin<Thermostat>, now| {
        agent
            .reconcile(&twin.desired, DevicePolicy::LastWriterWins, &mut Obeys, stamp(now))
            .unwrap();
    };
    // Its clock is right, and somebody turns the knob a while later.
    obey(&mut agent, &twin, 1_000_100);
    assert_eq!(hear(&mut agent, &mut twin), 21);
    agent.local_change(Thermostat { target: 18 }, stamp(1_050_000));
    assert_eq!(hear(&mut agent, &mut twin), 18);
    // It starts again, in 1970, from what it stored.
    let stored = serde_json::to_string(&agent).unwrap();
    let mut agent: DeviceAgent<Thermostat> = serde_json::from_str(&stored).unwrap();
    agent.local_change(Thermostat { target: 19 }, stamp(5));
    assert_eq!(hear(&mut agent, &mut twin), 19);
    twin.desire(Thermostat { target: 22 }, cloud.now());
    obey(&mut agent, &twin, 60);
    assert_eq!(hear(&mut agent, &mut twin), 22);
    assert!(twin.converged());
    agent.local_change(Thermostat { target: 17 }, stamp(70));
    assert_eq!(hear(&mut agent, &mut twin), 17);
}

#[test]
fn a_report_on_a_newer_desire_counts_whatever_its_stamp() {
    let mut twin = Twin::new(Thermostat { target: 21 }, stamp(1));
    assert_eq!(twin.report(report(18, stamp(1_000_001)), &cloud()), Ok(Reported::Newest));
    twin.desire(Thermostat { target: 22 }, stamp(1_000_002));
    // Made by an agent of an earlier version, in 1970.
    let on_it = Versioned { version: 2, ..report(22, stamp(7)) };
    assert_eq!(twin.report(on_it, &cloud()), Ok(Reported::Newest));
    assert!(twin.converged());
    // One on the desire before comes late.
    assert_eq!(twin.report(report(18, stamp(1_000_050)), &cloud()), Ok(Reported::NoNews));
    assert!(twin.converged());
}

// Server and sync review, 16: a report was gone from the agent before it was
// sent, and every change made offline was kept though only the last is sent.
#[test]
fn the_newest_report_waits_until_it_is_sent() {
    let mut agent = DeviceAgent::new(Thermostat { target: 16 }, stamp(1));
    assert_eq!(agent.report(), None);
    for n in 2..100 {
        agent.local_change(Thermostat { target: 18 }, stamp(n));
    }
    // It could not be sent, and the device starts again from what it stored.
    let stored = serde_json::to_string(&agent).unwrap();
    assert!(stored.len() < 300, "one report and not 98: {stored}");
    let mut agent: DeviceAgent<Thermostat> = serde_json::from_str(&stored).unwrap();
    let report = agent.report().unwrap().clone();
    assert_eq!(report.stamp, stamp(99));
    // The knob is turned while it is under way.
    agent.local_change(Thermostat { target: 19 }, stamp(100));
    agent.sent(&report);
    let report = agent.report().unwrap().clone();
    assert_eq!(report.value.target, 19);
    agent.sent(&report);
    assert_eq!(agent.report(), None);
}

// It was never equal to the one that was sent, and was sent for ever.
#[test]
fn a_report_of_no_number_is_sent_once() {
    let mut agent = DeviceAgent::new(20.5, stamp(1));
    agent.local_change(f64::NAN, stamp(2));
    let report = agent.report().unwrap().clone();
    agent.sent(&report);
    assert!(agent.report().is_none());
}

#[test]
fn an_agent_stored_with_many_reports_sends_the_last() {
    let state = |target, wall| {
        format!(
            r#"{{"value":{{"target":{target}}},"version":0,"stamp":{{"wall":{wall},"counter":0,"replica":2}}}}"#
        )
    };
    let (first, last) = (state(17, 5), state(18, 6));
    let stored = format!(r#"{{"current":{last},"outbox":[{first},{last}],"applications":0}}"#);
    let mut agent: DeviceAgent<Thermostat> = serde_json::from_str(&stored).unwrap();
    let report = agent.report().unwrap().clone();
    assert_eq!(report.value.target, 18);
    agent.sent(&report);
    assert_eq!(agent.report(), None);
}

// Task 2.4
#[test]
fn an_unreadable_payload_is_a_typed_error() {
    let error = decode::<Thermostat>(b"not json").unwrap_err();
    assert!(matches!(error, DeviceError::Decode(_)), "{error:?}");
    // U46, after U36 N2: it quoted the payload.
    let payload = br#"{"format":1,"value":{"target":"typed"},"version":1,"stamp":null}"#;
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

#[test]
fn a_payload_of_another_format_is_refused_by_its_number() {
    let frozen = include_str!("fixtures/device/versioned-v1.json");
    let refused = |format: &str| {
        let other = frozen.replacen("\"format\":1,", format, 1);
        assert_ne!(other, frozen);
        decode::<Thermostat>(other.as_bytes()).unwrap_err().to_string()
    };
    let newer = refused("\"format\":2,");
    assert!(newer.contains("has format 2, and this version reads format 1 only"), "{newer}");
    let unnumbered = refused("");
    assert!(unnumbered.contains("no format number"), "{unnumbered}");
    assert!(unnumbered.contains("reads format 1 only"), "{unnumbered}");
}

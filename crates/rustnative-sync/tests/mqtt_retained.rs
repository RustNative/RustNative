//! Retained values reach a new subscriber however many there are, each once,
//! and as fast as it reads them.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::Duration;

use rustnative_sync::bus::{Broker, BrokerLimits, BusMessage, Connect, LocalBus, QoS};
use rustnative_sync::mqtt::{Anonymous, MqttClient, MqttLimits, MqttServer};
use tokio::sync::mpsc::error::TryRecvError;

fn retained(topic: impl Into<String>, payload: &str, qos: QoS) -> BusMessage {
    BusMessage { topic: topic.into(), payload: payload.into(), qos, retain: true }
}

fn connect(client_id: &str, clean_session: bool) -> Connect {
    Connect { client_id: client_id.into(), clean_session, will: None }
}

/// A broker whose buffers hold ten messages.
fn small() -> Broker {
    Broker::with_limits(BrokerLimits { max_queued: 10, ..BrokerLimits::default() })
}

/// What `bus` has to read by now.
fn read(bus: &mut LocalBus) -> Vec<(String, Vec<u8>)> {
    std::iter::from_fn(|| bus.incoming.try_recv().ok())
        .map(|message| (message.topic, message.payload))
        .collect()
}

// L9: more of them than the connection's buffer ended an at-least-once
// subscriber, and were dropped for an at-most-once one.
#[tokio::test]
async fn every_retained_value_arrives_however_many_there_are() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let broker = small();
    for n in 0..300 {
        broker.publish(&retained(format!("rooms/{n:03}"), "on", QoS::AtLeastOnce));
    }
    tokio::spawn(MqttServer::new(broker.clone(), Anonymous, MqttLimits::default()).serve(listener));
    for (client, qos) in [("most", QoS::AtMostOnce), ("least", QoS::AtLeastOnce)] {
        let mut device = MqttClient::connect(&address, connect(client, true), None).await.unwrap();
        device.subscribe("rooms/#", qos).await.unwrap();
        for n in 0..300 {
            let next = tokio::time::timeout(Duration::from_secs(10), device.incoming.recv());
            let message = next.await.unwrap().unwrap_or_else(|| panic!("{client} ended at {n}"));
            assert_eq!(message.topic, format!("rooms/{n:03}"), "{client}");
            assert!(message.retain && message.qos == qos, "{client}: {message:?}");
        }
        assert_eq!(broker.dropped(client), 0, "{client}");
        device.disconnect().await;
    }
}

// The buffer was not touched until the last of them was read, so who read all
// the time was disconnected as one that takes nothing.
#[test]
fn what_is_published_meanwhile_comes_between_the_retained_values() {
    let broker = small();
    for n in 0..30 {
        broker.publish(&retained(format!("old/{n}"), "on", QoS::AtLeastOnce));
    }
    let mut bus = LocalBus::connect(&broker, connect("reader", true)).unwrap();
    assert!(bus.subscribe("#", QoS::AtLeastOnce));
    let mut topics = Vec::new();
    for n in 0..30 {
        let live =
            BusMessage { retain: false, ..retained(format!("new/{n}"), "", QoS::AtLeastOnce) };
        broker.publish(&live);
        topics.extend((0..2).map(|_| bus.incoming.try_recv().unwrap().topic));
    }
    assert_eq!(bus.incoming.try_recv(), Err(TryRecvError::Empty), "it is attached still");
    topics.retain(|topic| topic.starts_with("new/"));
    assert_eq!(topics, (0..30).map(|n| format!("new/{n}")).collect::<Vec<_>>());
    assert_eq!(broker.dropped("reader"), 0);
}

#[test]
fn a_value_that_changed_before_it_was_read_comes_once_and_as_it_is_now() {
    let broker = Broker::new();
    for topic in ["a", "b", "c"] {
        broker.publish(&retained(topic, "old", QoS::ExactlyOnce));
    }
    let mut bus = LocalBus::connect(&broker, connect("reader", true)).unwrap();
    assert!(bus.subscribe("#", QoS::ExactlyOnce));
    broker.publish(&retained("b", "new", QoS::ExactlyOnce));
    broker.publish(&retained("c", "", QoS::ExactlyOnce));
    let of = |topic: &str, payload: &str| (topic.to_owned(), payload.as_bytes().to_vec());
    assert_eq!(read(&mut bus), [of("a", "old"), of("b", "new"), of("c", "")]);
    assert_eq!(bus.incoming.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn a_persistent_session_goes_on_with_the_retained_values_it_had_not_read() {
    let broker = small();
    for n in 10..40 {
        broker.publish(&retained(n.to_string(), "on", QoS::AtLeastOnce));
    }
    let attach = || LocalBus::connect(&broker, connect("reader", false)).unwrap();
    let mut first = attach();
    assert!(first.subscribe("+", QoS::AtLeastOnce));
    for n in 10..15 {
        assert_eq!(first.incoming.try_recv().unwrap().topic, n.to_string());
    }
    let mut second = attach();
    assert_eq!(first.incoming.try_recv(), Err(TryRecvError::Disconnected), "it was taken over");
    let topics: Vec<_> = read(&mut second).into_iter().map(|(topic, _)| topic).collect();
    assert_eq!(topics, (15..40).map(|n| n.to_string()).collect::<Vec<_>>());
    second.disconnect();
    assert!(read(&mut attach()).is_empty(), "each once");
}

#[test]
fn each_filter_finds_the_values_it_matches() {
    let broker = Broker::new();
    for topic in ["$SYS/up", "a", "a/b", "a/b/c", "ab", "b/b"] {
        broker.publish(&retained(topic, "on", QoS::AtLeastOnce));
    }
    for (filter, expected) in [
        ("a", &["a"][..]),
        ("a/#", &["a", "a/b", "a/b/c"]),
        ("a/+", &["a/b"]),
        ("+/b", &["a/b", "b/b"]),
        ("#", &["a", "a/b", "a/b/c", "ab", "b/b"]),
        ("$SYS/#", &["$SYS/up"]),
        ("c/#", &[]),
    ] {
        let mut bus = LocalBus::connect(&broker, connect("reader", true)).unwrap();
        assert!(bus.subscribe(filter, QoS::AtLeastOnce));
        let topics: Vec<_> = read(&mut bus).into_iter().map(|(topic, _)| topic).collect();
        assert_eq!(topics, expected, "{filter}");
    }
}

#[test]
fn a_filter_given_up_brings_no_more_of_its_values() {
    let broker = Broker::new();
    for topic in ["a/1", "a/2", "b"] {
        broker.publish(&retained(topic, "on", QoS::AtLeastOnce));
    }
    let mut bus = LocalBus::connect(&broker, connect("reader", true)).unwrap();
    assert!(bus.subscribe("a/+", QoS::AtLeastOnce) && bus.subscribe("b", QoS::AtLeastOnce));
    assert_eq!(bus.incoming.try_recv().unwrap().topic, "a/1");
    bus.unsubscribe("a/+");
    bus.unsubscribe("never/+");
    assert_eq!(read(&mut bus), [("b".to_owned(), b"on".to_vec())]);
}

//! The MQTT codec and connection keep the protocol's promises: an
//! exactly-once packet id is reusable once released, a field MQTT cannot
//! carry is refused rather than truncated, malformed input is refused with
//! the offset at fault, and a packet split around a delivery is read whole.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::Duration;

use rustnative_sync::bus::{Broker, BusMessage, Connect, QoS};
use rustnative_sync::mqtt::{Anonymous, MqttClient, MqttError, MqttLimits, MqttServer, Packet};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn broker(broker: Broker) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(MqttServer::new(broker, Anonymous, MqttLimits::default()).serve(listener));
    address
}

async fn raw(address: &str, id: &str) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let connect = Packet::Connect {
        client_id: id.into(),
        clean_session: true,
        keep_alive: 30,
        will: None,
        login: None,
    };
    stream.write_all(&connect.encode().unwrap()).await.unwrap();
    let mut ack = [0u8; 4];
    stream.read_exact(&mut ack).await.unwrap();
    stream
}

fn message(topic: &str, payload: &[u8], qos: QoS) -> BusMessage {
    BusMessage { topic: topic.into(), payload: payload.to_vec(), qos, retain: false }
}

fn connect(id: &str) -> Connect {
    Connect { client_id: id.into(), clean_session: true, will: None }
}

async fn received(client: &mut MqttClient) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Ok(Some(message)) =
        tokio::time::timeout(Duration::from_millis(300), client.incoming.recv()).await
    {
        out.push(message.payload);
    }
    out
}

// L9-F37
#[tokio::test]
async fn an_exactly_once_id_reused_after_its_release_carries_a_new_message() {
    let address = broker(Broker::new()).await;
    let mut subscriber = MqttClient::connect(&address, connect("sub"), None).await.unwrap();
    subscriber.subscribe("t", QoS::ExactlyOnce).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut publisher = raw(&address, "pub").await;
    let publish = |payload: &[u8], duplicate| {
        Packet::Publish { message: message("t", payload, QoS::ExactlyOnce), id: Some(7), duplicate }
            .encode()
            .unwrap()
    };
    let mut reply = [0u8; 4];
    // A retransmission before PUBREL is not delivered twice...
    publisher.write_all(&publish(b"one", false)).await.unwrap();
    publisher.read_exact(&mut reply).await.unwrap();
    publisher.write_all(&publish(b"one", true)).await.unwrap();
    publisher.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply, [0x50, 2, 0, 7], "PUBREC again");
    publisher.write_all(&Packet::PubRel(7).encode().unwrap()).await.unwrap();
    publisher.read_exact(&mut reply).await.unwrap();
    // ...and after it, the id is free for a new message.
    publisher.write_all(&publish(b"two", false)).await.unwrap();
    publisher.read_exact(&mut reply).await.unwrap();
    assert_eq!(received(&mut subscriber).await, [b"one".to_vec(), b"two".to_vec()]);
}

// L9-F37, Task 0.19: every id of the 16-bit space, and the first reused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sixty_five_thousand_five_hundred_and_thirty_seven_exactly_once_publishes_all_arrive() {
    const COUNT: u32 = 65_537;
    // Default limits: the subscriber's buffer (1 000) is far smaller than
    // the burst, so the publisher is slowed, never told "delivered" for a
    // message that is then dropped (review 2).
    let broker_state = Broker::new();
    let address = broker(broker_state.clone()).await;
    let mut subscriber = MqttClient::connect(&address, connect("sub"), None).await.unwrap();
    subscriber.subscribe("t", QoS::ExactlyOnce).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut publisher = MqttClient::connect(&address, connect("pub"), None).await.unwrap();
    let counting = tokio::spawn(async move {
        let mut count = 0u32;
        while count < COUNT {
            match tokio::time::timeout(Duration::from_secs(10), subscriber.incoming.recv()).await {
                Ok(Some(_)) => count += 1,
                _ => break,
            }
        }
        count
    });
    for index in 0..COUNT {
        let payload = index.to_be_bytes();
        publisher.publish(message("t", &payload, QoS::ExactlyOnce)).await.unwrap();
    }
    assert_eq!(counting.await.unwrap(), COUNT, "no exactly-once message was lost to id reuse");
    assert_eq!(broker_state.dropped("sub"), 0);
}

// L9-F42, L9-F10
#[test]
fn a_field_longer_than_mqtt_can_carry_is_refused_not_truncated() {
    let long_will = Packet::Connect {
        client_id: "c".into(),
        clean_session: true,
        keep_alive: 30,
        will: Some(message("w", &vec![7u8; 70_000], QoS::AtMostOnce)),
        login: None,
    };
    assert!(matches!(
        long_will.encode(),
        Err(MqttError::FieldTooLong { what: "will payload", length: 70_000 })
    ));
    // A topic past 65 535 bytes, ending in a multi-byte character.
    let topic = format!("{}é", "a".repeat(65_534));
    let long_topic = Packet::Publish {
        message: message(&topic, b"", QoS::AtMostOnce),
        id: None,
        duplicate: false,
    };
    assert!(matches!(long_topic.encode(), Err(MqttError::FieldTooLong { what: "topic", .. })));
    // A payload is limited only by the packet.
    let large = Packet::Publish {
        message: message("t", &vec![1; 70_000], QoS::AtMostOnce),
        id: None,
        duplicate: false,
    };
    let bytes = large.encode().unwrap();
    assert_eq!(Packet::decode(bytes[0], &bytes[4..]).unwrap(), large);
}

// Task 2.4: typed errors with the offset.
#[test]
fn malformed_packets_are_refused_with_the_offset_at_fault() {
    let cases: [(u8, &[u8], &str); 9] = [
        // PUBLISH with a wildcard topic.
        (0x30, b"\x00\x03a/#", "malformed topic at byte 0"),
        // PUBLISH whose topic is not UTF-8.
        (0x30, b"\x00\x02\xff\xfe", "malformed topic at byte 0"),
        // QoS 1 PUBLISH with packet id 0.
        (0x32, b"\x00\x01t\x00\x00", "malformed packet id 0 at byte 3"),
        // SUBSCRIBE with `#` not last.
        (0x82, b"\x00\x01\x00\x03#/a\x00", "malformed topic filter at byte 2"),
        // SUBSCRIBE with no filter.
        (0x82, b"\x00\x01", "malformed SUBSCRIBE without a filter at byte 2"),
        // UNSUBSCRIBE with `+` within a level, and with no filter.
        (0xA2, b"\x00\x01\x00\x02a+", "malformed topic filter at byte 2"),
        (0xA2, b"\x00\x01", "malformed UNSUBSCRIBE without a filter at byte 2"),
        // CONNECT of another protocol level.
        (
            0x10,
            b"\x00\x04MQTT\x05\x02\x00\x1e\x00\x01c",
            "malformed protocol (only MQTT 3.1.1, level 4) at byte 0",
        ),
        // CONNECT whose client id length runs past the body.
        (0x10, b"\x00\x04MQTT\x04\x02\x00\x1e\x00\x09c", "truncated packet at byte 12"),
    ];
    let header_cases: [(u8, &[u8], &str); 5] = [
        // SUBSCRIBE without its fixed 0b0010 flags.
        (0x80, b"\x00\x01\x00\x01t\x00", "malformed fixed header flags at byte 0"),
        // UNSUBSCRIBE without them.
        (0xA0, b"\x00\x01\x00\x01t", "malformed fixed header flags at byte 0"),
        // PUBREL without its fixed flags.
        (0x60, b"\x00\x01", "malformed fixed header flags at byte 0"),
        // PINGREQ with a flag set.
        (0xC1, b"", "malformed fixed header flags at byte 0"),
        // DUP on QoS 0.
        (0x38, b"\x00\x01t", "malformed DUP on an at-most-once PUBLISH at byte 0"),
    ];
    for (header, body, expected) in cases.into_iter().chain(header_cases) {
        let error = Packet::decode(header, body).unwrap_err();
        assert_eq!(error.to_string(), expected, "{body:?}");
    }
    assert!(matches!(Packet::decode(0xF0, b""), Err(MqttError::Unsupported { kind: 15 })));
}

// Found in U10: a packet half-read when a delivery won the connection's
// `select!` lost its bytes, and the stream desynchronised.
#[tokio::test]
async fn a_packet_split_around_a_delivery_is_read_whole() {
    let address = broker(Broker::new()).await;
    let mut other = MqttClient::connect(&address, connect("other"), None).await.unwrap();
    other.subscribe("u", QoS::AtMostOnce).await.unwrap();
    let mut client = raw(&address, "split").await;
    let subscribe = Packet::Subscribe { id: 1, filters: vec![("t".into(), QoS::AtMostOnce)] };
    client.write_all(&subscribe.encode().unwrap()).await.unwrap();
    let mut suback = [0u8; 5];
    client.read_exact(&mut suback).await.unwrap();
    let publish = Packet::Publish {
        message: message("u", b"whole", QoS::AtMostOnce),
        id: None,
        duplicate: false,
    }
    .encode()
    .unwrap();
    client.write_all(&publish[..3]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    other.publish(message("t", b"interrupt", QoS::AtMostOnce)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    client.write_all(&publish[3..]).await.unwrap();
    assert_eq!(received(&mut other).await, [b"whole".to_vec()]);
}

// Server and sync review, 22: the packet ended the connection, and a persistent
// session kept a filter for ever.
#[tokio::test]
async fn a_persistent_session_gets_rid_of_a_filter() {
    let shared = Broker::new();
    let address = broker(shared.clone()).await;
    let persistent = || Connect { clean_session: false, ..connect("device") };
    let mut device = MqttClient::connect(&address, persistent(), None).await.unwrap();
    device.subscribe("a/+", QoS::AtLeastOnce).await.unwrap();
    device.subscribe("b", QoS::AtLeastOnce).await.unwrap();
    device.unsubscribe("a/+").await.unwrap();
    device.unsubscribe("never/#").await.unwrap();
    shared.publish(&message("a/1", b"a", QoS::AtLeastOnce));
    shared.publish(&message("b", b"b", QoS::AtLeastOnce));
    assert_eq!(received(&mut device).await, [b"b"]);
    device.disconnect().await;
    shared.publish(&message("a/1", b"while away", QoS::AtLeastOnce));
    shared.publish(&message("b", b"b again", QoS::AtLeastOnce));
    let mut back = MqttClient::connect(&address, persistent(), None).await.unwrap();
    assert_eq!(received(&mut back).await, [b"b again"]);
}

#[tokio::test]
async fn an_unsubscribe_is_answered_under_its_id() {
    let mut client = raw(&broker(Broker::new()).await, "raw").await;
    let packet = Packet::Unsubscribe { id: 0x0102, filters: vec!["a".into(), "b/#".into()] };
    let bytes = packet.encode().unwrap();
    assert_eq!(bytes, b"\xA2\x0A\x01\x02\x00\x01a\x00\x03b/#");
    assert_eq!(Packet::decode(bytes[0], &bytes[2..]).unwrap(), packet);
    client.write_all(&bytes).await.unwrap();
    let mut answer = [0u8; 4];
    client.read_exact(&mut answer).await.unwrap();
    assert_eq!(answer, [0xB0, 2, 1, 2]);
    assert_eq!(Packet::decode(answer[0], &answer[2..]).unwrap(), Packet::UnsubAck(0x0102));
}

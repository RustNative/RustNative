//! How an MQTT connection ends, and what its session and its owner know of
//! it (L9-F10): a message past the client's limit says so, one that MQTT
//! cannot carry is counted, and a panic of the authority leaves no session
//! attached. Time is paused and nothing goes over a network.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::Duration;

use rustnative_sync::bus::{Broker, BrokerLimits, BusMessage, Connect, LocalBus, Principal, QoS};
use rustnative_sync::mqtt::{
    Anonymous, Authority, DEFAULT_MAX_PACKET_SIZE, Login, MqttClient, MqttClientOptions, MqttError,
    MqttLimits, MqttServer,
};

fn message(topic: &str, payload: &[u8]) -> BusMessage {
    let (topic, payload) = (topic.to_owned(), payload.to_vec());
    BusMessage { topic, payload, qos: QoS::AtLeastOnce, retain: false }
}

fn session(id: &str, clean_session: bool) -> Connect {
    Connect { client_id: id.into(), clean_session, will: None }
}

async fn open(
    server: &MqttServer,
    connect: Connect,
    options: MqttClientOptions,
) -> Result<MqttClient, MqttError> {
    let (mine, theirs) = tokio::io::duplex(64 * 1024);
    let server = server.clone();
    tokio::spawn(async move { server.serve_stream(theirs).await });
    MqttClient::over_with(mine, connect, options).await
}

/// What arrives within a second: a payload, or `None` when the connection
/// has ended.
async fn next(client: &mut MqttClient) -> Option<Vec<u8>> {
    let next = tokio::time::timeout(Duration::from_secs(1), client.incoming.recv());
    next.await.expect("a message, or the end").map(|message| message.payload)
}

// L9-F10: `incoming` ended without a word, at each connection again.
#[tokio::test(start_paused = true)]
async fn a_message_past_the_clients_limit_says_so_and_waits_for_a_larger_one() {
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let device = || session("device", false);
    let large = vec![7; DEFAULT_MAX_PACKET_SIZE];
    let length = large.len() + "t".len() + 4;

    let mut client = open(&server, device(), MqttClientOptions::default()).await.unwrap();
    client.subscribe("t", QoS::AtLeastOnce).await.unwrap();
    broker.publish(&message("t", b"small"));
    assert_eq!(next(&mut client).await.unwrap(), b"small");
    assert!(client.closed().is_none(), "it is open");
    broker.publish(&message("t", &large));
    for attempt in ["first", "again"] {
        assert_eq!(next(&mut client).await, None, "{attempt}");
        let too_large = MqttError::TooLarge { length, limit: DEFAULT_MAX_PACKET_SIZE };
        let why = client.closed().expect("it says why").to_string();
        assert_eq!(why, too_large.to_string(), "{attempt}");
        client = open(&server, device(), MqttClientOptions::default()).await.unwrap();
    }

    let options = MqttClientOptions { max_packet_size: length, ..MqttClientOptions::default() };
    let mut client = open(&server, device(), options).await.unwrap();
    assert_eq!(next(&mut client).await.unwrap().len(), large.len(), "kept until now");
    assert_eq!(broker.dropped("device"), 0);
}

// L9-F10: the client stopped reading and went on pinging, so its session
// stayed attached and its will unpublished.
#[tokio::test(start_paused = true)]
async fn a_client_that_stops_reading_ends_its_connection() {
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let mut watcher = LocalBus::connect(&broker, session("watcher", true)).unwrap();
    assert!(watcher.subscribe("status", QoS::AtLeastOnce));
    let will = Some(message("status", b"offline"));
    let options = MqttClientOptions { max_packet_size: 64, ..MqttClientOptions::default() };
    let device = Connect { will, ..session("device", true) };
    let mut client = open(&server, device, options).await.unwrap();
    client.subscribe("t", QoS::AtLeastOnce).await.unwrap();
    broker.publish(&message("t", &[0; 65]));
    let told = tokio::time::timeout(Duration::from_secs(1), watcher.incoming.recv()).await;
    assert_eq!(told.expect("the broker knows").unwrap().payload, b"offline");
    assert!(client.publish(message("t", b"x")).await.is_err(), "nobody would acknowledge it");
}

// L9-F10: such a message was passed over without a word.
#[tokio::test(start_paused = true)]
async fn a_message_that_mqtt_cannot_carry_is_counted_and_the_next_one_arrives() {
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let mut client =
        open(&server, session("device", true), MqttClientOptions::default()).await.unwrap();
    client.subscribe("#", QoS::AtLeastOnce).await.unwrap();
    broker.publish(&message(&"t".repeat(65_536), b"lost"));
    broker.publish(&message("t", b"next"));
    assert_eq!(next(&mut client).await.unwrap(), b"next");
    assert_eq!(broker.dropped("device"), 1);
}

// Beside it: the client kept the packet id of a message that it could not
// send, and with the last one taken it waited for ever.
#[tokio::test(start_paused = true)]
async fn a_message_that_cannot_be_sent_takes_no_packet_id() {
    let server = MqttServer::new(Broker::new(), Anonymous, MqttLimits::default());
    let options = MqttClientOptions::default();
    let mut client = open(&server, session("device", true), options).await.unwrap();
    let long = "t".repeat(65_536);
    let publishing = async {
        for _ in 0..=u16::MAX {
            let error = client.publish(message(&long, b"")).await.unwrap_err();
            assert!(matches!(error, MqttError::FieldTooLong { .. }), "{error}");
        }
        client.publish(message("t", b"x")).await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(1), publishing).await.expect("an id is free");
}

/// Lets anyone in, and panics at a message to `boom`.
struct Panics;

impl Authority for Panics {
    fn authenticate(&self, _: &str, _: Option<&Login>) -> Option<Principal> {
        Some(Principal::anonymous())
    }

    fn may_publish(&self, _: &Principal, topic: &str) -> bool {
        assert_ne!(topic, "boom", "a mistake of the application's");
        true
    }

    fn may_subscribe(&self, _: &Principal, _: &str) -> bool {
        true
    }
}

// L9-F10: the session stayed attached, and held its place, for ever.
#[tokio::test(start_paused = true)]
async fn a_panic_of_the_authority_leaves_no_session_attached() {
    let broker = Broker::with_limits(BrokerLimits { max_sessions: 1, ..BrokerLimits::default() });
    let server = MqttServer::new(broker, Panics, MqttLimits::default());
    let options = MqttClientOptions::default;
    let mut first = open(&server, session("first", true), options()).await.unwrap();
    first.publish(message("boom", b"")).await.unwrap();
    assert_eq!(next(&mut first).await, None, "its connection ends at once");
    let second = open(&server, session("second", true), options()).await;
    second.expect("the place is free").disconnect().await;
}

// L9-F10
#[test]
fn a_bus_that_is_dropped_leaves_its_session() {
    let broker = Broker::new();
    let mut watcher = LocalBus::connect(&broker, session("watcher", true)).unwrap();
    assert!(watcher.subscribe("status", QoS::AtLeastOnce));
    let attach = |will: &[u8]| {
        let will = Some(message("status", will));
        LocalBus::connect(&broker, Connect { will, ..session("device", false) }).unwrap()
    };

    let mut device = attach(b"dropped");
    assert!(device.subscribe("t", QoS::AtLeastOnce));
    for payload in [b"1", b"2", b"3"] {
        broker.publish(&message("t", payload));
    }
    assert_eq!(device.incoming.try_recv().unwrap().payload, b"1");
    drop(device);
    assert_eq!(watcher.incoming.try_recv().unwrap().payload, b"dropped", "its will");
    broker.publish(&message("t", b"4"));

    let mut device = attach(b"disconnected");
    assert!(device.session_present());
    let kept: Vec<_> = std::iter::from_fn(|| device.incoming.try_recv().ok())
        .map(|message| message.payload)
        .collect();
    assert_eq!(kept, [b"2", b"3", b"4"], "what it had not taken comes first");
    device.disconnect();
    assert!(watcher.incoming.try_recv().is_err(), "no will after a disconnect");

    // One that was taken over leaves the newer one alone.
    let older = attach(b"older");
    let mut newer = attach(b"newer");
    drop(older);
    broker.publish(&message("t", b"5"));
    assert_eq!(newer.incoming.try_recv().unwrap().payload, b"5");
    assert!(watcher.incoming.try_recv().is_err());
}

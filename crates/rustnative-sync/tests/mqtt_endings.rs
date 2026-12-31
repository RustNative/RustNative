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

use rustnative_core::AppError;
use rustnative_sync::bus::{Broker, BrokerLimits, BusMessage, Connect, LocalBus, Principal, QoS};
use rustnative_sync::mqtt::{
    Anonymous, Authority, DEFAULT_MAX_PACKET_SIZE, Login, MqttClient, MqttClientOptions, MqttError,
    MqttLimits, MqttServer, Packet,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};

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

/// A client, and the broker's end of its connection, which holds `room`
/// bytes that were not read.
async fn alone(room: usize) -> (MqttClient, DuplexStream) {
    let (mine, mut theirs) = tokio::io::duplex(room);
    let options = MqttClientOptions::default();
    let connecting = MqttClient::over_with(mine, session("device", true), options);
    let answering = async {
        assert!(matches!(Packet::read(&mut theirs).await.unwrap(), Packet::Connect { .. }));
        answer(&mut theirs, &Packet::ConnAck { session_present: false, code: 0 }).await;
    };
    let (client, ()) = tokio::join!(connecting, answering);
    (client.unwrap(), theirs)
}

async fn answer(stream: &mut DuplexStream, packet: &Packet) {
    stream.write_all(&packet.encode().unwrap()).await.unwrap();
}

/// What it comes to within a second.
async fn soon<T>(what: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(1), what).await.expect("it does not wait for ever")
}

// Server and sync review 13: `publish` returns once a message is written.
#[tokio::test(start_paused = true)]
async fn a_confirmed_message_is_with_the_broker() {
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let mut watcher = LocalBus::connect(&broker, session("watcher", true)).unwrap();
    assert!(watcher.subscribe("t", QoS::ExactlyOnce));
    let options = MqttClientOptions::default();
    let mut client = open(&server, session("device", true), options).await.unwrap();
    for qos in [QoS::AtLeastOnce, QoS::ExactlyOnce] {
        let sent = BusMessage { qos, ..message("t", b"x") };
        soon(client.publish_confirmed(sent)).await.unwrap();
        assert_eq!(watcher.incoming.try_recv().unwrap().payload, b"x", "{qos:?}");
    }
    let unanswered = BusMessage { qos: QoS::AtMostOnce, ..message("t", b"x") };
    soon(client.publish_confirmed(unanswered)).await.unwrap();
}

// Server and sync review 13: nobody heard of it.
#[tokio::test(start_paused = true)]
async fn a_message_the_broker_never_acknowledged_is_an_error() {
    for (qos, received) in
        [(QoS::AtLeastOnce, false), (QoS::ExactlyOnce, false), (QoS::ExactlyOnce, true)]
    {
        let (mut client, mut broker) = alone(1024).await;
        let sent = BusMessage { qos, ..message("t", b"x") };
        let ending = async {
            let Packet::Publish { id: Some(id), .. } = Packet::read(&mut broker).await.unwrap()
            else {
                panic!("a message that wants an answer")
            };
            if received {
                answer(&mut broker, &Packet::PubRec(id)).await;
                assert_eq!(Packet::read(&mut broker).await.unwrap(), Packet::PubRel(id));
            }
            drop(broker);
        };
        let (outcome, ()) =
            soon(async { tokio::join!(client.publish_confirmed(sent), ending) }).await;
        assert!(matches!(outcome, Err(MqttError::Io(_))), "{qos:?}, {received}: {outcome:?}");
    }
}

// Who waits for the broker has the client, and nobody else could empty its
// buffer: the client read nothing more, the answer neither.
#[tokio::test(start_paused = true)]
async fn a_full_buffer_keeps_no_answer_from_who_waits_for_it() {
    for publishing in [true, false] {
        let (mut client, mut broker) = alone(1024).await;
        let answering = async {
            let asked = Packet::read(&mut broker).await.unwrap();
            for n in 0..3_000 {
                let message =
                    BusMessage { qos: QoS::AtMostOnce, ..message("t", n.to_string().as_bytes()) };
                let packet = Packet::Publish { message, id: None, duplicate: false };
                answer(&mut broker, &packet).await;
            }
            let reply = match asked {
                Packet::Publish { id: Some(id), .. } => Packet::PubAck(id),
                Packet::Subscribe { id, .. } => Packet::SubAck { id, granted: vec![1] },
                other => panic!("{other:?}"),
            };
            answer(&mut broker, &reply).await;
        };
        let asking = async {
            if publishing {
                client.publish_confirmed(message("t", b"x")).await
            } else {
                client.subscribe("t", QoS::AtLeastOnce).await
            }
        };
        let (outcome, ()) = soon(async { tokio::join!(asking, answering) }).await;
        outcome.unwrap();
        for n in 0..3_000 {
            assert_eq!(next(&mut client).await.unwrap(), n.to_string().as_bytes(), "in order");
        }
    }
}

// What a call took in is not the call's: it is there when that was given up,
// and when the connection has ended.
#[tokio::test(start_paused = true)]
async fn what_came_while_a_call_waited_outlives_it() {
    let (mut client, mut broker) = alone(1024).await;
    let answering = async {
        for n in 0..2_000 {
            let message =
                BusMessage { qos: QoS::AtMostOnce, ..message("t", n.to_string().as_bytes()) };
            answer(&mut broker, &Packet::Publish { message, id: None, duplicate: false }).await;
        }
    };
    let waiting =
        tokio::time::timeout(Duration::from_secs(1), client.publish_confirmed(message("t", b"x")));
    let (outcome, ()) = tokio::join!(waiting, answering);
    assert!(outcome.is_err(), "given up");
    drop(broker);
    for n in 0..2_000 {
        assert_eq!(next(&mut client).await.unwrap(), n.to_string().as_bytes());
    }
    assert_eq!(next(&mut client).await, None);
}

// The end of a connection is not always heard of.
#[tokio::test(start_paused = true)]
async fn a_broker_that_is_silent_is_an_error_too() {
    let (mut client, _broker) = alone(1024).await;
    let publishing = client.publish_confirmed(message("t", b"x"));
    let outcome = tokio::time::timeout(Duration::from_secs(11), publishing).await;
    let Ok(Err(MqttError::Io(error))) = outcome else { panic!("{outcome:?}") };
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}

// The broker took it for the repeat of an older message under the same packet
// id, whose end the earlier connection had not heard of: it was confirmed, and
// nobody got it.
#[tokio::test(start_paused = true)]
async fn a_message_confirmed_in_a_resumed_session_was_delivered() {
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let mut watcher = LocalBus::connect(&broker, session("watcher", true)).unwrap();
    assert!(watcher.subscribe("t", QoS::ExactlyOnce));
    let once = |payload: &[u8]| BusMessage { qos: QoS::ExactlyOnce, ..message("t", payload) };

    let (mut lost, theirs) = tokio::io::duplex(1024);
    let serving = tokio::spawn({
        let server = server.clone();
        async move { server.serve_stream(theirs).await }
    });
    let Connect { client_id, clean_session, will } = session("device", false);
    let connect = Packet::Connect { client_id, clean_session, keep_alive: 30, will, login: None };
    answer(&mut lost, &connect).await;
    assert!(matches!(Packet::read(&mut lost).await.unwrap(), Packet::ConnAck { code: 0, .. }));
    let first = Packet::Publish { message: once(b"first"), id: Some(1), duplicate: false };
    answer(&mut lost, &first).await;
    assert_eq!(soon(Packet::read(&mut lost)).await.unwrap(), Packet::PubRec(1));
    drop(lost);
    soon(serving).await.unwrap();

    let options = MqttClientOptions::default();
    let mut client = open(&server, session("device", false), options).await.unwrap();
    for payload in [b"second", b"third_"] {
        soon(client.publish_confirmed(once(payload))).await.unwrap();
    }
    let got: Vec<_> = std::iter::from_fn(|| watcher.incoming.try_recv().ok())
        .map(|message| message.payload)
        .collect();
    assert_eq!(got, [&b"first"[..], b"second", b"third_"]);
}

// One that was dropped as it waited to write kept its packet id.
#[tokio::test(start_paused = true)]
async fn a_message_given_up_before_it_was_written_takes_no_packet_id() {
    // The client's answer to this does not fit, and is in the way.
    let (mut client, mut broker) = alone(2).await;
    let packet = Packet::Publish { message: message("t", b""), id: Some(9), duplicate: false };
    answer(&mut broker, &packet).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    for _ in 0..u16::MAX {
        tokio::select! {
            biased;
            _ = client.publish(message("t", b"given up")) => panic!("it is written"),
            () = std::future::ready(()) => {}
        }
    }
    let reading = async {
        assert_eq!(Packet::read(&mut broker).await.unwrap(), Packet::PubAck(9));
        Packet::read(&mut broker).await.unwrap()
    };
    let publishing = client.publish(message("t", b"next"));
    let (published, packet) = soon(async { tokio::join!(publishing, reading) }).await;
    published.unwrap();
    let Packet::Publish { message, .. } = packet else { panic!("{packet:?}") };
    assert_eq!(message.payload, b"next");
}

// Beside it: with every id in use, a publisher waited for ever for one that
// nobody was left to free.
#[tokio::test(start_paused = true)]
async fn who_waits_for_a_packet_id_hears_that_the_connection_ended() {
    let (mut client, mut broker) = alone(64 * 1024).await;
    let ending = async {
        for _ in 0..u16::MAX {
            Packet::read(&mut broker).await.unwrap();
        }
        // The next one waits by now.
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(broker);
    };
    let publishing = async {
        for _ in 0..u16::MAX {
            client.publish(message("t", b"")).await.unwrap();
        }
        client.publish(message("t", b"one more")).await
    };
    let (outcome, ()) = soon(async { tokio::join!(publishing, ending) }).await;
    assert!(matches!(outcome, Err(MqttError::Io(_))), "{outcome:?}");
}

// Beside it: the next packet was written into the middle of one whose
// `publish` was dropped, and the broker took it for that one's payload.
#[tokio::test(start_paused = true)]
async fn nothing_follows_a_packet_that_was_cut_off() {
    let (mut client, mut broker) = alone(64).await;
    let long = client.publish(message("t", &[7; 200]));
    tokio::time::timeout(Duration::from_millis(10), long).await.expect_err("nobody reads");
    let reading = async {
        let mut got = Vec::new();
        broker.read_to_end(&mut got).await.unwrap();
        got
    };
    let publishing = async {
        let outcome = client.publish(message("t", b"next")).await;
        client.disconnect().await;
        outcome
    };
    let (outcome, got) = soon(async { tokio::join!(publishing, reading) }).await;
    assert!(matches!(outcome, Err(MqttError::Io(_))), "{outcome:?}");
    assert_eq!(got.len(), 64, "the start of the long one, and nothing else");
}

/// Lets anyone in, and panics at a message to `boom`.
struct Panics;

impl Authority for Panics {
    fn authenticate(&self, _: &str, _: Option<&Login>) -> Result<Option<Principal>, AppError> {
        Ok(Some(Principal::anonymous()))
    }

    fn may_publish(&self, _: &Principal, topic: &str) -> Result<bool, AppError> {
        assert_ne!(topic, "boom", "a mistake of the application's");
        Ok(true)
    }

    fn may_subscribe(&self, _: &Principal, _: &str) -> Result<bool, AppError> {
        Ok(true)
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

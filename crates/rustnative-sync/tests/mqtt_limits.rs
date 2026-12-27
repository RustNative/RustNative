//! The MQTT broker's limits on what a client can make it do: a declared
//! packet length past the maximum is refused before anything is allocated
//! for it, a connection that never says CONNECT is closed, and one past
//! the connection cap is closed on accept, a silent client is closed
//! within the capped keep-alive, and a session's queue is bounded.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustnative_sync::bus::{Broker, BrokerLimits, BusMessage, Connect, QoS};
use rustnative_sync::mqtt::{
    Anonymous, DEFAULT_MAX_PACKET_SIZE, MqttClient, MqttError, MqttLimits, MqttServer, Packet,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The system allocator, remembering the largest single allocation.
struct Largest;

static LARGEST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is forwarded unchanged to `System`, which upholds
// `GlobalAlloc`'s contract; the only addition is an atomic store.
unsafe impl GlobalAlloc for Largest {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's obligations for `alloc` pass through as is.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's obligations for `alloc_zeroed` pass through.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System` with this `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LARGEST.fetch_max(new_size, Ordering::Relaxed);
        // SAFETY: the caller's obligations for `realloc` pass through.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Largest = Largest;

/// Waits for the broker to close `stream`, failing after two seconds.
async fn closed(mut stream: TcpStream) {
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut byte))
        .await
        .expect("the broker closes the connection");
    assert!(matches!(read, Ok(0) | Err(_)), "nothing is sent before closing");
}

#[tokio::test]
async fn an_oversized_length_is_refused_without_allocating() {
    // PUBLISH, declaring the largest remaining length MQTT can encode
    // (268,435,455 bytes), then no body at all.
    let declared: &[u8] = &[0x30, 0xFF, 0xFF, 0xFF, 0x7F];
    LARGEST.store(0, Ordering::Relaxed);
    let error = Packet::read(&mut { declared }).await.unwrap_err();
    assert!(
        matches!(
            error,
            MqttError::TooLarge { length: 268_435_455, limit: DEFAULT_MAX_PACKET_SIZE }
        ),
        "refused for its size, not the missing body: {error}"
    );
    assert!(
        LARGEST.load(Ordering::Relaxed) < 2 * DEFAULT_MAX_PACKET_SIZE,
        "no buffer of the declared size was allocated"
    );

    let small: &[u8] = &[0x30, 0x81, 0x01];
    let error = Packet::read_limited(&mut { small }, 128).await.unwrap_err();
    assert_eq!(error.to_string(), "a packet of 129 bytes, over the limit of 128");
}

#[tokio::test]
async fn a_connection_that_never_connects_is_closed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let limits =
        MqttLimits { connect_timeout: Duration::from_millis(100), ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(Broker::new(), Anonymous, limits).serve(listener));
    closed(TcpStream::connect(address).await.unwrap()).await;
}

#[tokio::test]
async fn an_oversized_connect_closes_the_connection() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(MqttServer::new(Broker::new(), Anonymous, MqttLimits::default()).serve(listener));
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(&[0x10, 0xFF, 0xFF, 0xFF, 0x7F]).await.unwrap();
    closed(stream).await;
}

#[tokio::test]
async fn a_connection_past_the_cap_is_closed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let limits = MqttLimits { max_connections: 1, ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(Broker::new(), Anonymous, limits).serve(listener));
    let first = MqttClient::connect(
        &address.to_string(),
        Connect { client_id: "first".into(), clean_session: true, will: None },
        None,
    )
    .await
    .unwrap();
    closed(TcpStream::connect(address).await.unwrap()).await;
    first.disconnect().await;
}

/// A raw client: CONNECT with `keep_alive`, CONNACK read.
async fn raw(address: std::net::SocketAddr, id: &str, keep_alive: u16) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let connect = Packet::Connect {
        client_id: id.into(),
        clean_session: true,
        keep_alive,
        will: None,
        login: None,
    };
    stream.write_all(&connect.encode().unwrap()).await.unwrap();
    let mut ack = [0u8; 4];
    stream.read_exact(&mut ack).await.unwrap();
    assert_eq!(ack, [0x20, 2, 0, 0], "accepted");
    stream
}

// L9-F44, U34
#[tokio::test]
async fn a_client_asking_for_no_keep_alive_is_closed_at_the_cap_and_its_slot_reclaimed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let limits = MqttLimits {
        max_connections: 1,
        max_keep_alive: Duration::from_millis(200),
        ..MqttLimits::default()
    };
    tokio::spawn(MqttServer::new(Broker::new(), Anonymous, limits).serve(listener));

    // Keep-alive 0 ("none"), then silence: held for 1.5 x the cap, no more.
    closed(raw(address, "silent", 0).await).await;
    // Asking for more than the cap gets the cap.
    closed(raw(address, "sleepy", u16::MAX).await).await;
    // The slot is free again.
    let next = MqttClient::connect(
        &address.to_string(),
        Connect { client_id: "next".into(), clean_session: true, will: None },
        None,
    )
    .await
    .unwrap();
    next.disconnect().await;
}

// L9-F10
#[tokio::test]
async fn an_offline_session_keeps_at_most_its_queue_and_counts_the_rest() {
    let broker = Broker::with_limits(BrokerLimits { max_queued: 3, ..BrokerLimits::default() });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(MqttServer::new(broker.clone(), Anonymous, MqttLimits::default()).serve(listener));
    let persistent = || Connect { client_id: "away".into(), clean_session: false, will: None };

    let mut away = MqttClient::connect(&address, persistent(), None).await.unwrap();
    away.subscribe("t", QoS::AtLeastOnce).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    away.disconnect().await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    for index in 0..10u8 {
        broker.publish(&BusMessage {
            topic: "t".into(),
            payload: vec![index],
            qos: QoS::AtLeastOnce,
            retain: false,
        });
    }
    assert_eq!(broker.dropped("away"), 7, "past the queue, dropped and counted");

    let mut back = MqttClient::connect(&address, persistent(), None).await.unwrap();
    let mut received = Vec::new();
    while let Ok(Some(message)) =
        tokio::time::timeout(Duration::from_millis(300), back.incoming.recv()).await
    {
        received.extend(message.payload);
    }
    assert_eq!(received, [0, 1, 2], "the oldest three, in order");
    back.disconnect().await;
}

// L9-F42: the broker's in-flight deliveries are bounded and never share an id.
#[tokio::test]
async fn unacknowledged_deliveries_stop_at_the_in_flight_bound() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let broker = Broker::new();
    let limits = MqttLimits { max_inflight: 4, ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(broker.clone(), Anonymous, limits).serve(listener));

    let mut stream = raw(address, "slow", 30).await;
    let subscribe = Packet::Subscribe { id: 1, filters: vec![("t".into(), QoS::AtLeastOnce)] };
    stream.write_all(&subscribe.encode().unwrap()).await.unwrap();
    let mut suback = [0u8; 5];
    stream.read_exact(&mut suback).await.unwrap();
    for index in 0..10u8 {
        broker.publish(&BusMessage {
            topic: "t".into(),
            payload: vec![index],
            qos: QoS::AtLeastOnce,
            retain: false,
        });
    }
    // Never acknowledging: four deliveries arrive, then nothing.
    let mut ids = Vec::new();
    while let Ok(Ok(Packet::Publish { id: Some(id), .. })) =
        tokio::time::timeout(Duration::from_millis(300), Packet::read(&mut stream)).await
    {
        ids.push(id);
    }
    assert_eq!(ids, [1, 2, 3, 4]);
    // One acknowledgement lets exactly one more through.
    stream.write_all(&Packet::PubAck(2).encode().unwrap()).await.unwrap();
    let next = tokio::time::timeout(Duration::from_secs(1), Packet::read(&mut stream))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(next, Packet::Publish { id: Some(5), .. }), "{next:?}");
}

// Task 8.4: the remaining length is at most four bytes.
#[tokio::test]
async fn a_remaining_length_of_five_bytes_is_refused() {
    let declared: &[u8] = &[0x30, 0x80, 0x80, 0x80, 0x80, 0x01];
    let error = Packet::read(&mut { declared }).await.unwrap_err();
    assert!(matches!(error, MqttError::LengthTooLong), "{error}");
}

/// A raw persistent client that subscribes to `t` at `QoS` 1 and never
/// acknowledges anything.
async fn raw_persistent_subscriber(address: std::net::SocketAddr, id: &str) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let connect = Packet::Connect {
        client_id: id.into(),
        clean_session: false,
        keep_alive: 30,
        will: None,
        login: None,
    };
    stream.write_all(&connect.encode().unwrap()).await.unwrap();
    let mut ack = [0u8; 4];
    stream.read_exact(&mut ack).await.unwrap();
    let subscribe = Packet::Subscribe { id: 1, filters: vec![("t".into(), QoS::AtLeastOnce)] };
    stream.write_all(&subscribe.encode().unwrap()).await.unwrap();
    let mut suback = [0u8; 5];
    stream.read_exact(&mut suback).await.unwrap();
    stream
}

fn numbered(index: u8) -> BusMessage {
    BusMessage { topic: "t".into(), payload: vec![index], qos: QoS::AtLeastOnce, retain: false }
}

async fn payloads(client: &mut MqttClient) -> Vec<u8> {
    let mut received = Vec::new();
    while let Ok(Some(message)) =
        tokio::time::timeout(Duration::from_millis(300), client.incoming.recv()).await
    {
        received.extend(message.payload);
    }
    received
}

// Review 1: what a dropped connection had not delivered (unacknowledged,
// and still buffered behind the in-flight bound) returns to its session.
#[tokio::test]
async fn unacknowledged_and_buffered_deliveries_return_to_a_persistent_session() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let broker = Broker::new();
    let limits = MqttLimits { max_inflight: 1, ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(broker.clone(), Anonymous, limits).serve(listener));

    let stream = raw_persistent_subscriber(address, "device").await;
    for index in 0..5 {
        broker.publish(&numbered(index));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(stream);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let persistent = Connect { client_id: "device".into(), clean_session: false, will: None };
    let mut back = MqttClient::connect(&address.to_string(), persistent, None).await.unwrap();
    assert_eq!(payloads(&mut back).await, [0, 1, 2, 3, 4], "all five, in order");
    assert_eq!(broker.dropped("device"), 0);
}

// Review 2: a subscriber that takes nothing slows its publisher for at
// most `max_delivery_wait`, is then disconnected, and its persistent
// session keeps what it was not sent; nothing acknowledged is lost.
#[tokio::test]
async fn a_subscriber_that_takes_nothing_is_disconnected_and_keeps_its_messages() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let broker = Broker::with_limits(BrokerLimits {
        max_queued: 2,
        max_delivery_wait: Duration::from_millis(200),
        ..BrokerLimits::default()
    });
    let limits = MqttLimits { max_inflight: 1, ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(broker.clone(), Anonymous, limits).serve(listener));

    let stream = raw_persistent_subscriber(address, "slow").await;
    let mut publisher = MqttClient::connect(
        &address.to_string(),
        Connect { client_id: "publisher".into(), clean_session: true, will: None },
        None,
    )
    .await
    .unwrap();
    // One in flight, two buffered; the fourth waits, then the subscriber
    // is disconnected and its session keeps what it had not delivered.
    for index in 0..4 {
        publisher.publish(numbered(index)).await.unwrap();
    }
    until_closed(stream).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let persistent = Connect { client_id: "slow".into(), clean_session: false, will: None };
    let mut back = MqttClient::connect(&address.to_string(), persistent, None).await.unwrap();
    // The queue keeps the oldest two; the other two are counted, not lost
    // silently.
    assert_eq!(payloads(&mut back).await, [0, 1]);
    assert_eq!(broker.dropped("slow"), 2);
}

// L9-F47: a clean session under the same id ended the older connection only
// once that took its next delivery, and one that waits for an
// acknowledgement takes none.
#[tokio::test]
async fn a_clean_session_ends_the_connection_it_takes_over_at_once() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let broker = Broker::new();
    let limits = MqttLimits { max_inflight: 1, ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(broker.clone(), Anonymous, limits).serve(listener));
    let mut older = raw_persistent_subscriber(address, "device").await;
    broker.publish(&numbered(0));
    let sent = Packet::read(&mut older).await.unwrap();
    assert!(matches!(sent, Packet::Publish { .. }), "{sent:?}");
    let newer = raw(address, "device", 30).await;
    until_closed(older).await;
    drop(newer);
}

/// Reads whatever the broker sends until it closes `stream`, failing
/// after three seconds.
async fn until_closed(mut stream: TcpStream) {
    let mut buffer = [0u8; 256];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let read = tokio::time::timeout_at(deadline, stream.read(&mut buffer))
            .await
            .expect("the broker closes the connection");
        if matches!(read, Ok(0) | Err(_)) {
            return;
        }
    }
}

// Re-review New-1: one publish waits at most one `max_delivery_wait` in
// all, however many of its subscribers are stuck.
#[tokio::test]
async fn a_publish_waits_one_delivery_wait_for_all_its_stuck_subscribers() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let wait = Duration::from_millis(400);
    let broker = Broker::with_limits(BrokerLimits {
        max_queued: 1,
        max_delivery_wait: wait,
        ..BrokerLimits::default()
    });
    let limits = MqttLimits { max_inflight: 1, ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(broker, Anonymous, limits).serve(listener));
    let mut stuck = Vec::new();
    for index in 0..3 {
        stuck.push(raw_persistent_subscriber(address, &format!("stuck-{index}")).await);
    }

    let mut publisher = raw(address, "publisher", 30).await;
    // The first fills each subscriber's in-flight window, the second its
    // buffer; neither waits.
    assert!(acknowledged(&mut publisher, 1).await < wait, "no wait for the first");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(acknowledged(&mut publisher, 2).await < wait, "no wait for the second");
    // The third finds all three full.
    let waited = acknowledged(&mut publisher, 3).await;
    assert!(waited >= wait * 3 / 4, "it did wait: {waited:?}");
    assert!(waited < wait * 2, "one wait for all three, not three: {waited:?}");
    drop(stuck);
}

/// Publishes at `QoS` 1 with `id` on `stream`, and how long its PUBACK took.
async fn acknowledged(stream: &mut TcpStream, id: u16) -> Duration {
    let publish = Packet::Publish { message: numbered(0), id: Some(id), duplicate: false };
    stream.write_all(&publish.encode().unwrap()).await.unwrap();
    let started = tokio::time::Instant::now();
    assert_eq!(Packet::read(stream).await.unwrap(), Packet::PubAck(id));
    started.elapsed()
}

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
use std::cell::Cell;
use std::time::Duration;

use rustnative_core::listen::WRITE_WINDOW;
use rustnative_sync::bus::{Broker, BrokerLimits, BusMessage, Connect, LocalBus, QoS};
use rustnative_sync::mqtt::{
    Anonymous, DEFAULT_MAX_PACKET_SIZE, MqttClient, MqttError, MqttLimits, MqttServer, Packet,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufStream, DuplexStream};
use tokio::net::TcpStream;

/// The system allocator, remembering each thread's largest single
/// allocation: other tests send large messages at the same time.
struct Largest;

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    LARGEST.with(|largest| largest.set(largest.get().max(size)));
}

// SAFETY: every call is forwarded unchanged to `System`, which upholds
// `GlobalAlloc`'s contract; the only addition is a store to a
// thread-local that needs neither memory nor a destructor.
unsafe impl GlobalAlloc for Largest {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: the caller's obligations for `alloc` pass through as is.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: the caller's obligations for `alloc_zeroed` pass through.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System` with this `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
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
    LARGEST.set(0);
    let error = Packet::read(&mut { declared }).await.unwrap_err();
    assert!(
        matches!(
            error,
            MqttError::TooLarge { length: 268_435_455, limit: DEFAULT_MAX_PACKET_SIZE }
        ),
        "refused for its size, not the missing body: {error}"
    );
    assert!(
        LARGEST.get() < 2 * DEFAULT_MAX_PACKET_SIZE,
        "no buffer of the declared size was allocated"
    );
    drop(std::hint::black_box(vec![1_u8; 2 * DEFAULT_MAX_PACKET_SIZE]));
    assert!(LARGEST.get() >= 2 * DEFAULT_MAX_PACKET_SIZE, "one would have been seen");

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

// Server and sync review, 18: one client that never logged in held every place,
// for as long as a CONNECT may take, and again.
#[tokio::test]
async fn an_address_has_a_share_of_the_places_before_it_logs_in() {
    let limits = MqttLimits {
        max_connecting_per_address: 2,
        connect_timeout: Duration::from_secs(600),
        ..MqttLimits::default()
    };
    let server = MqttServer::new(Broker::new(), Anonymous, limits);
    let arrive = |address: &str| {
        let (ours, theirs) = tokio::io::duplex(1024);
        let (server, address) = (server.clone(), address.parse().unwrap());
        (ours, tokio::spawn(async move { server.serve_stream_from(theirs, address).await }))
    };
    let login = |address: &str| MqttClient::over(arrive(address).0, named(address), None);
    // Who has logged in counts no more.
    let mut devices = Vec::new();
    for n in 0..5 {
        let connect = Connect { client_id: format!("device {n}"), ..named("") };
        devices.push(MqttClient::over(arrive("192.0.2.1").0, connect, None).await.unwrap());
    }
    let (silent, first) = arrive("192.0.2.1");
    let (_silent_too, _second) = arrive("::ffff:192.0.2.1");
    tokio::task::yield_now().await;
    assert!(login("192.0.2.1").await.is_err(), "the third of one address");
    login("192.0.2.2").await.expect("another address has its own share");
    drop(silent);
    first.await.unwrap();
    login("192.0.2.1").await.expect("a place is free again");
    // Of IPv6, one host commonly has a whole /64.
    let _both = (arrive("2001:db8::1"), arrive("2001:db8::2"));
    tokio::task::yield_now().await;
    assert!(login("2001:db8::3").await.is_err());
    login("2001:db8:0:1::1").await.expect("another network");
}

fn named(client_id: &str) -> Connect {
    Connect { client_id: client_id.into(), clean_session: true, will: None }
}

#[tokio::test]
async fn a_listener_gives_each_address_its_share() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let limits = MqttLimits { max_connecting_per_address: 1, ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(Broker::new(), Anonymous, limits).serve(listener));
    let _silent = TcpStream::connect(address).await.unwrap();
    closed(TcpStream::connect(address).await.unwrap()).await;
}

/// A raw client: CONNECT with `keep_alive`, CONNACK read.
async fn raw(address: std::net::SocketAddr, id: &str, keep_alive: u16) -> TcpStream {
    connected(TcpStream::connect(address).await.unwrap(), id, keep_alive).await
}

/// CONNECT over `stream`, with a will on the topic `gone`; CONNACK read.
async fn connected<S>(mut stream: S, id: &str, keep_alive: u16) -> S
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let gone = BusMessage {
        topic: "gone".into(),
        payload: id.into(),
        qos: QoS::AtMostOnce,
        retain: false,
    };
    let connect = Packet::Connect {
        client_id: id.into(),
        clean_session: true,
        keep_alive,
        will: Some(gone),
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
    let mut stream = persistent(TcpStream::connect(address).await.unwrap(), id).await;
    let subscribe = Packet::Subscribe { id: 1, filters: vec![("t".into(), QoS::AtLeastOnce)] };
    stream.write_all(&subscribe.encode().unwrap()).await.unwrap();
    let mut suback = [0u8; 5];
    stream.read_exact(&mut suback).await.unwrap();
    stream
}

/// CONNECT over `stream` to a session that is kept; CONNACK read.
async fn persistent<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, id: &str) -> S {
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

/// Subscribes to `news` on `stream`, a raw client's.
async fn subscribe(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) {
    let subscribe = Packet::Subscribe { id: 1, filters: vec![("news".into(), QoS::AtMostOnce)] };
    stream.write_all(&subscribe.encode().unwrap()).await.unwrap();
    assert!(matches!(Packet::read(stream).await.unwrap(), Packet::SubAck { id: 1, .. }));
}

/// `payload` for whoever subscribes to `news`.
fn news(payload: Vec<u8>) -> BusMessage {
    BusMessage { topic: "news".into(), payload, qos: QoS::AtMostOnce, retain: false }
}

// Windows takes one write of any size whole: the limit on it never began, and
// the machine held all that the client did not read.
#[tokio::test]
async fn a_client_that_reads_nothing_of_a_large_message_is_cut_off() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let broker = Broker::new();
    // Not what ends it: a silent client may stay for as long as it asks to.
    let limits =
        MqttLimits { max_keep_alive: Duration::from_secs(36_000), ..MqttLimits::default() };
    tokio::spawn(MqttServer::new(broker.clone(), Anonymous, limits).serve(listener));
    let watching = Connect { client_id: "watch".into(), clean_session: true, will: None };
    let mut watch = LocalBus::connect(&broker, watching).unwrap();
    assert!(watch.subscribe("gone", QoS::AtMostOnce));
    let mut client = raw(address, "stalled", 36_000).await;
    subscribe(&mut client).await;

    let size = 64 << 20;
    broker.publish(&news(vec![7; size]));
    // The clock stands while anything is done, and runs on by itself then. How
    // many windows it takes is the system's affair: it may make room more than
    // once, up to megabytes on macOS.
    tokio::time::pause();
    let gone = tokio::time::timeout(WRITE_WINDOW * 120, watch.incoming.recv()).await;
    tokio::time::resume();
    assert_eq!(gone.expect("cut off for reading nothing").unwrap().payload, b"stalled");
    // Closed over what was not sent, it may also end in a reset.
    let (mut held, mut part) = (0, vec![0; 64 << 10]);
    while let Ok(more @ 1..) = client.read(&mut part).await {
        held += more;
    }
    assert!(held < size / 4, "the system held {held} bytes nobody read");
}

/// A raw client of a server of its own over a stream in memory, which holds
/// 64 KiB either way. The server's end keeps back what it is not told to flush,
/// as a TLS stream may.
async fn in_memory(server: &MqttServer, id: &str) -> DuplexStream {
    connected(served(server), id, 60).await
}

/// The client's end of such a stream.
fn served(server: &MqttServer) -> DuplexStream {
    let (client, end) = tokio::io::duplex(64 << 10);
    let server = server.clone();
    tokio::spawn(async move { server.serve_stream(BufStream::new(end)).await });
    client
}

// The limit is on how fast a client reads, not on how long a message takes it.
#[tokio::test(start_paused = true)]
async fn a_client_that_reads_slowly_but_steadily_gets_all_of_a_large_message() {
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let mut client = in_memory(&server, "slow").await;
    subscribe(&mut client).await;
    let message = news((0_u8..251).cycle().take(2 << 20).collect());
    broker.publish(&message);
    let sent = Packet::Publish { message, id: None, duplicate: false }.encode().unwrap();
    let mut got = vec![0; sent.len()];
    // 8 KiB a second: over four minutes, past 1.5 times its keep-alive.
    for (second, part) in got.chunks_mut(8 << 10).enumerate() {
        client.read_exact(part).await.unwrap();
        if second % 30 == 0 {
            client.write_all(&Packet::PingReq.encode().unwrap()).await.unwrap();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(got == sent, "every byte once, in its place");
    assert_eq!(Packet::read(&mut client).await.unwrap(), Packet::PingResp);
}

// A device on a line slower than the default limit was cut off in every large
// message, and sent it from its beginning again.
#[tokio::test(start_paused = true)]
async fn a_slower_line_gets_a_large_message_where_the_broker_allows_it() {
    let message = news((0_u8..251).cycle().take(1 << 20).collect());
    let sent = Packet::Publish { message: message.clone(), id: None, duplicate: false };
    let sent = sent.encode().unwrap();
    let default = MqttLimits::default();
    for (limits, all) in [(default, false), (MqttLimits { min_send_rate: 512, ..default }, true)] {
        let broker = Broker::new();
        let server = MqttServer::new(broker.clone(), Anonymous, limits);
        let mut client = in_memory(&server, "slower").await;
        subscribe(&mut client).await;
        broker.publish(&message);
        let mut got = Vec::new();
        for second in 0.. {
            // 1 KiB a second, and nothing of what comes after the message.
            let left = sent.len() - got.len();
            let mut part = Vec::new();
            let most = u64::try_from(left.min(1 << 10)).unwrap();
            (&mut client).take(most).read_to_end(&mut part).await.unwrap();
            got.extend(&part);
            if part.is_empty() || got.len() == sent.len() {
                break;
            }
            if second % 30 == 0 {
                // One that is cut off may not take it any more.
                client.write_all(&Packet::PingReq.encode().unwrap()).await.ok();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(got == sent, all, "{} of {} bytes: {limits:?}", got.len(), sent.len());
        assert!(sent.starts_with(&got), "each byte once, in its place");
    }
}

// A slow client can take long over one message; its session need not wait.
#[tokio::test(start_paused = true)]
async fn a_client_that_is_replaced_while_it_is_written_to_is_let_go_at_once() {
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let mut old = in_memory(&server, "one").await;
    subscribe(&mut old).await;
    let size = 2 << 20;
    broker.publish(&news(vec![7; size]));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _new = in_memory(&server, "one").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut rest = Vec::new();
    old.read_to_end(&mut rest).await.unwrap();
    assert!(rest.len() < size / 4, "{} bytes to a connection that was replaced", rest.len());
}

// What a session's last connection left unacknowledged comes first on the next,
// which may be replaced over it just so.
#[tokio::test(start_paused = true)]
async fn a_client_that_is_replaced_while_it_is_sent_a_message_again_is_let_go_at_once() {
    let second = || tokio::time::sleep(Duration::from_secs(1));
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let mut first = persistent(served(&server), "one").await;
    let subscribe = Packet::Subscribe { id: 1, filters: vec![("news".into(), QoS::AtLeastOnce)] };
    first.write_all(&subscribe.encode().unwrap()).await.unwrap();
    assert!(matches!(Packet::read(&mut first).await.unwrap(), Packet::SubAck { id: 1, .. }));
    let size = 2 << 20;
    broker.publish(&BusMessage { qos: QoS::AtLeastOnce, ..news(vec![7; size]) });
    second().await;
    drop(first);
    second().await;
    let mut old = persistent(served(&server), "one").await;
    second().await;
    let _new = persistent(served(&server), "one").await;
    second().await;
    let mut rest = Vec::new();
    old.read_to_end(&mut rest).await.unwrap();
    assert!(!rest.is_empty(), "the message was on its way");
    assert!(rest.len() < size / 4, "{} bytes to a connection that was replaced", rest.len());
}

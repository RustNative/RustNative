//! An exactly-once message arrives exactly once, wherever connections break
//! and whichever connection takes a session over (L9-F37): the broker holds
//! its side of each exchange with the session, under the packet id it began
//! with. The clients here remember their side across connections, as MQTT
//! 3.1.1 (§4.4) has it. Time is paused and nothing goes over a network.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_core::AppError;
use rustnative_sync::bus::{Broker, BrokerLimits, BusMessage, Connect, LocalBus, Principal, QoS};
use rustnative_sync::mqtt::{Anonymous, Authority, Login, MqttLimits, MqttServer, Packet};
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc::error::TryRecvError;

fn message(payload: u8) -> BusMessage {
    BusMessage { topic: "t".into(), payload: vec![payload], qos: QoS::ExactlyOnce, retain: false }
}

fn server(broker: &Broker) -> MqttServer {
    // A small window, so that messages wait behind it too.
    let limits = MqttLimits { max_inflight: 2, ..MqttLimits::default() };
    MqttServer::new(broker.clone(), Anonymous, limits)
}

/// Opens a connection and asks for the persistent session `id`.
async fn open(server: &MqttServer, id: &str) -> DuplexStream {
    let (mut mine, theirs) = tokio::io::duplex(64 * 1024);
    let server = server.clone();
    tokio::spawn(async move { server.serve_stream(theirs).await });
    write(&mut mine, &connect(id)).await;
    mine
}

fn connect(id: &str) -> Packet {
    Packet::Connect {
        client_id: id.into(),
        clean_session: false,
        keep_alive: 30,
        will: None,
        login: None,
    }
}

/// Writes `packet`; a connection that the broker has closed takes nothing.
async fn write(stream: &mut DuplexStream, packet: &Packet) {
    #[expect(clippy::let_underscore_must_use, reason = "a closed connection takes nothing")]
    let _ = stream.write_all(&packet.encode().unwrap()).await;
}

/// The next packet, or `None` once nothing more comes.
async fn next(stream: &mut DuplexStream) -> Option<Packet> {
    tokio::time::timeout(Duration::from_millis(50), Packet::read(stream)).await.ok()?.ok()
}

async fn subscribe(stream: &mut DuplexStream) {
    let filters = vec![("t".into(), QoS::ExactlyOnce)];
    write(stream, &Packet::Subscribe { id: 1, filters }).await;
    assert_eq!(next(stream).await, Some(Packet::SubAck { id: 1, granted: vec![2] }));
}

const ACCEPTED: Packet = Packet::ConnAck { session_present: false, code: 0 };
const RESUMED: Packet = Packet::ConnAck { session_present: true, code: 0 };

// L9-F37
#[tokio::test(start_paused = true)]
async fn a_resumed_session_repeats_a_message_under_its_id_until_the_client_has_it() {
    let broker = Broker::new();
    let server = server(&broker);
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(ACCEPTED));
    subscribe(&mut device).await;
    broker.publish(&message(7));
    let publish = |duplicate| Some(Packet::Publish { message: message(7), id: Some(1), duplicate });
    assert_eq!(next(&mut device).await, publish(false));

    // It breaks before PUBREC: the client may have the message or not.
    drop(device);
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(RESUMED));
    assert_eq!(next(&mut device).await, publish(true), "the same id, and marked as a repeat");
    write(&mut device, &Packet::PubRec(1)).await;
    assert_eq!(next(&mut device).await, Some(Packet::PubRel(1)));

    // It breaks before PUBCOMP: the client has the message.
    drop(device);
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(RESUMED));
    assert_eq!(next(&mut device).await, Some(Packet::PubRel(1)), "never the message again");
    assert_eq!(next(&mut device).await, None);
    // The id is taken until then.
    broker.publish(&message(8));
    let second = Packet::Publish { message: message(8), id: Some(2), duplicate: false };
    assert_eq!(next(&mut device).await, Some(second));
    write(&mut device, &Packet::PubComp(1)).await;
    write(&mut device, &Packet::PubRec(2)).await;
    assert_eq!(next(&mut device).await, Some(Packet::PubRel(2)));
    write(&mut device, &Packet::PubComp(2)).await;
    assert_eq!(next(&mut device).await, None);

    drop(device);
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(RESUMED));
    assert_eq!(next(&mut device).await, None, "nothing is left");
}

// L9-F37: the packet id was recorded before a subscriber with a full buffer
// had the message. A connection dropped as it waited left the id behind, so
// the message sent again was answered, and delivered to nobody.
#[tokio::test(start_paused = true)]
async fn a_connection_dropped_as_it_delivers_loses_no_exactly_once_message() {
    let broker = Broker::with_limits(BrokerLimits { max_queued: 1, ..BrokerLimits::default() });
    let server = server(&broker);
    let slow = || {
        let connect = Connect { client_id: "slow".into(), clean_session: false, will: None };
        LocalBus::connect(&broker, connect).unwrap()
    };
    let mut subscriber = slow();
    assert!(subscriber.subscribe("t", QoS::ExactlyOnce));
    broker.publish(&message(1));

    let (mut device, theirs) = tokio::io::duplex(64 * 1024);
    let connection = tokio::spawn({
        let server = server.clone();
        async move { server.serve_stream(theirs).await }
    });
    write(&mut device, &connect("device")).await;
    assert_eq!(next(&mut device).await, Some(ACCEPTED));
    let publish = |duplicate| Packet::Publish { message: message(2), id: Some(1), duplicate };
    write(&mut device, &publish(false)).await;
    assert_eq!(next(&mut device).await, None, "it waits for the subscriber");
    connection.abort();
    assert!(connection.await.unwrap_err().is_cancelled());

    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(RESUMED));
    write(&mut device, &publish(true)).await;
    assert_eq!(next(&mut device).await, Some(Packet::PubRec(1)));
    // It fell behind: its session has the message.
    assert_eq!(subscriber.incoming.try_recv(), Ok(message(1)));
    assert_eq!(subscriber.incoming.try_recv(), Err(TryRecvError::Disconnected));
    drop(subscriber);
    assert_eq!(slow().incoming.try_recv().unwrap(), message(2), "once, and not never");
}

// L9-F37: whoever published and left at once could disconnect each subscriber
// that was full for a moment.
#[tokio::test(start_paused = true)]
async fn a_publish_dropped_as_it_waits_disconnects_only_who_has_no_room() {
    let broker = Broker::with_limits(BrokerLimits { max_queued: 1, ..BrokerLimits::default() });
    let attach = |id: &str| {
        let connect = Connect { client_id: id.into(), clean_session: false, will: None };
        LocalBus::connect(&broker, connect).unwrap()
    };
    let (mut stuck, mut quick) = (attach("stuck"), attach("quick"));
    assert!(stuck.subscribe("t", QoS::ExactlyOnce) && quick.subscribe("t", QoS::ExactlyOnce));
    broker.publish(&message(1));
    let publisher = attach("publisher");
    let publishing = tokio::spawn(async move { publisher.publish_waiting(&message(2)).await });
    tokio::task::yield_now().await;
    assert!(!publishing.is_finished(), "both are full");
    assert_eq!(quick.incoming.try_recv().unwrap(), message(1));
    publishing.abort();
    assert!(publishing.await.unwrap_err().is_cancelled());

    assert_eq!(quick.incoming.try_recv().unwrap(), message(2));
    broker.publish(&message(3));
    assert_eq!(quick.incoming.try_recv().unwrap(), message(3), "it is still connected");
    assert_eq!(stuck.incoming.try_recv(), Ok(message(1)));
    assert_eq!(stuck.incoming.try_recv(), Err(TryRecvError::Disconnected), "it fell behind");
    drop(stuck);
    assert_eq!(attach("stuck").incoming.try_recv().unwrap(), message(2), "and has it still");
}

/// A fixed sequence of numbers for each seed (`xorshift64`).
struct Random(u64);

impl Random {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

/// A client, with what MQTT has it remember across its connections.
struct Client {
    id: &'static str,
    server: MqttServer,
    random: Random,
    link: Option<DuplexStream>,
    /// What it has yet to publish.
    waiting: VecDeque<u8>,
    /// Published and not over, by id: the message until PUBREC, then `None`.
    sent: BTreeMap<u16, Option<BusMessage>>,
    /// Ids received and not released.
    seen: BTreeSet<u16>,
    received: Vec<u8>,
}

impl Client {
    fn new(id: &'static str, server: &MqttServer, seed: u64) -> Self {
        Self {
            id,
            server: server.clone(),
            random: Random(seed),
            link: None,
            waiting: VecDeque::new(),
            sent: BTreeMap::new(),
            seen: BTreeSet::new(),
            received: Vec::new(),
        }
    }

    /// Takes in a packet, and says what to answer.
    fn take(&mut self, packet: &Packet) -> Option<Packet> {
        match packet {
            Packet::Publish { message, id: Some(id), .. } => {
                if self.seen.insert(*id) {
                    self.received.extend(&message.payload);
                }
                Some(Packet::PubRec(*id))
            }
            Packet::PubRel(id) => {
                self.seen.remove(id);
                Some(Packet::PubComp(*id))
            }
            Packet::PubRec(id) => {
                self.sent.entry(*id).and_modify(|message| *message = None);
                Some(Packet::PubRel(*id))
            }
            Packet::PubComp(id) => {
                self.sent.remove(id);
                None
            }
            _ => None,
        }
    }

    /// Connects anew and goes on until nothing more comes, or for `steps`
    /// steps: then it breaks off, before or after it took in a packet, and
    /// before or after it sent one.
    async fn connection(&mut self, mut steps: usize) {
        let old = self.link.take();
        let mut link = if self.random.below(2) == 0 {
            // The old connection is gone before the new one comes.
            drop(old);
            open(&self.server, self.id).await
        } else {
            // The new one comes while the old one still works: what the old
            // one says until it ends, counts.
            let link = open(&self.server, self.id).await;
            if let Some(mut old) = old {
                while let Some(packet) = next(&mut old).await {
                    let answer = self.take(&packet);
                    if let Some(answer) = answer {
                        write(&mut old, &answer).await;
                    }
                }
            }
            link
        };
        assert!(matches!(next(&mut link).await, Some(Packet::ConnAck { code: 0, .. })));
        for (id, message) in &self.sent {
            let packet = match message.clone() {
                Some(message) => Packet::Publish { message, id: Some(*id), duplicate: true },
                None => Packet::PubRel(*id),
            };
            write(&mut link, &packet).await;
        }
        while steps > 0 {
            steps -= 1;
            if !self.waiting.is_empty() && self.random.below(2) == 0 {
                let message = message(self.waiting.pop_front().unwrap());
                // An id is used again as soon as it is free: one that the
                // broker still held as taken would swallow the message.
                let id = (1..=u16::MAX).find(|id| !self.sent.contains_key(id)).unwrap();
                self.sent.insert(id, Some(message.clone()));
                let packet = Packet::Publish { message, id: Some(id), duplicate: false };
                write(&mut link, &packet).await;
                continue;
            }
            let Some(packet) = next(&mut link).await else {
                if self.waiting.is_empty() {
                    break;
                }
                continue;
            };
            if steps == 0 {
                break;
            }
            let answer = self.take(&packet);
            steps -= 1;
            if let (Some(answer), true) = (answer, steps > 0) {
                write(&mut link, &answer).await;
            }
        }
        self.link = Some(link);
    }
}

// L9-F37
#[tokio::test(start_paused = true)]
async fn each_message_arrives_once_wherever_the_connections_break() {
    const MESSAGES: u8 = 12;
    let mut failures = Vec::new();
    for seed in 1..=300_u64 {
        let broker = Broker::new();
        let server = server(&broker);
        let mut publisher = Client::new("publisher", &server, seed.wrapping_mul(0x9E37_79B9));
        let mut subscriber = Client::new("subscriber", &server, seed.wrapping_mul(0x85EB_CA6B));
        let mut first = open(&server, "subscriber").await;
        assert_eq!(next(&mut first).await, Some(ACCEPTED));
        subscribe(&mut first).await;
        subscriber.link = Some(first);
        publisher.waiting.extend(0..MESSAGES);
        for _ in 0..12 {
            let steps = |random: &mut Random| usize::try_from(random.below(8)).unwrap();
            let (sends, takes) = (steps(&mut publisher.random), steps(&mut subscriber.random));
            tokio::join!(publisher.connection(sends), subscriber.connection(takes));
        }
        // Then nothing breaks any more.
        publisher.connection(usize::MAX).await;
        subscriber.connection(usize::MAX).await;
        let mut received = subscriber.received;
        received.sort_unstable();
        if !received.iter().copied().eq(0..MESSAGES) || !publisher.sent.is_empty() {
            failures.push((seed, received));
        }
        assert_eq!(broker.dropped("subscriber"), 0);
    }
    assert!(failures.is_empty(), "{} of 300: {:?}", failures.len(), failures.first());
}

/// Lets anyone in, and to every filter but those it was told of since. What
/// it knows of `t/own` can be away for one question.
#[derive(Clone, Default)]
struct Withdrawn(Arc<Mutex<BTreeSet<&'static str>>>, Arc<AtomicBool>);

impl Authority for Withdrawn {
    fn authenticate(&self, _: &str, _: Option<&Login>) -> Result<Option<Principal>, AppError> {
        Ok(Some(Principal::named("ada")))
    }
    fn may_publish(&self, _: &Principal, _: &str) -> Result<bool, AppError> {
        Ok(true)
    }
    fn may_subscribe(&self, _: &Principal, filter: &str) -> Result<bool, AppError> {
        if filter == "t/own" && self.1.swap(false, Ordering::Relaxed) {
            return Err("the rights cannot be read".into());
        }
        Ok(!self.0.lock().unwrap().contains(filter))
    }
}

/// A connection of `device` with the filters `t/#` and `t/own`, whose
/// authority can take one away.
async fn withdrawing(broker: &Broker) -> (MqttServer, Withdrawn, DuplexStream) {
    let withdrawn = Withdrawn::default();
    let limits = MqttLimits { max_inflight: 2, ..MqttLimits::default() };
    let server = MqttServer::new(broker.clone(), withdrawn.clone(), limits);
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(ACCEPTED));
    let filters = vec![("t/#".into(), QoS::ExactlyOnce), ("t/own".into(), QoS::ExactlyOnce)];
    write(&mut device, &Packet::Subscribe { id: 1, filters }).await;
    assert_eq!(next(&mut device).await, Some(Packet::SubAck { id: 1, granted: vec![2, 2] }));
    (server, withdrawn, device)
}

fn to(topic: &str, payload: u8, qos: QoS) -> BusMessage {
    BusMessage { topic: topic.into(), payload: vec![payload], qos, retain: false }
}

fn sent(topic: &str, payload: u8, qos: QoS, id: u16) -> Packet {
    Packet::Publish { message: to(topic, payload, qos), id: Some(id), duplicate: false }
}

// A right that was withdrawn while the client was away held on: the filter
// was asked about at SUBSCRIBE only, and the session kept it.
#[tokio::test(start_paused = true)]
async fn a_resumed_session_loses_a_filter_it_may_no_longer_have_and_what_waited_for_it() {
    let broker = Broker::new();
    let (server, withdrawn, mut device) = withdrawing(&broker).await;
    broker.publish(&to("t/x", 1, QoS::ExactlyOnce));
    broker.publish(&to("t/x", 2, QoS::AtLeastOnce));
    assert_eq!(next(&mut device).await, Some(sent("t/x", 1, QoS::ExactlyOnce, 1)));
    assert_eq!(next(&mut device).await, Some(sent("t/x", 2, QoS::AtLeastOnce, 2)));
    // Neither is acknowledged when it goes, and more comes meanwhile.
    drop(device);
    tokio::time::sleep(Duration::from_millis(50)).await;
    broker.publish(&to("t/x", 3, QoS::AtLeastOnce));
    broker.publish(&to("t/own", 4, QoS::AtLeastOnce));

    withdrawn.0.lock().unwrap().insert("t/#");
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(RESUMED));
    // The client may have the exactly-once message, and would take the next
    // one under its id for it: so the exchange is ended, without the message.
    assert_eq!(next(&mut device).await, Some(Packet::PubRel(1)));
    assert_eq!(
        next(&mut device).await,
        Some(sent("t/own", 4, QoS::AtLeastOnce, 3)),
        "still its own"
    );
    assert_eq!(next(&mut device).await, None, "nothing of what it may not read");
    assert_eq!(broker.dropped("device"), 3);
    write(&mut device, &Packet::PubComp(1)).await;
    write(&mut device, &Packet::PubAck(3)).await;
    broker.publish(&to("t/x", 5, QoS::AtLeastOnce));
    assert_eq!(next(&mut device).await, None, "the filter is gone");

    // The right alone does not bring it back; asking for it does.
    withdrawn.0.lock().unwrap().clear();
    drop(device);
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(RESUMED));
    broker.publish(&to("t/x", 6, QoS::AtLeastOnce));
    assert_eq!(next(&mut device).await, None);
    let filters = vec![("t/#".into(), QoS::AtLeastOnce)];
    write(&mut device, &Packet::Subscribe { id: 2, filters }).await;
    assert_eq!(next(&mut device).await, Some(Packet::SubAck { id: 2, granted: vec![1] }));
    broker.publish(&to("t/x", 7, QoS::AtLeastOnce));
    assert_eq!(next(&mut device).await, Some(sent("t/x", 7, QoS::AtLeastOnce, 4)));
}

// A database that was down as a device came back would have cost it its filters
// and what waited for them.
#[tokio::test(start_paused = true)]
async fn a_session_whose_rights_could_not_be_asked_about_loses_nothing() {
    let broker = Broker::new();
    let (server, authority, mut device) = withdrawing(&broker).await;
    broker.publish(&to("t/x", 1, QoS::AtLeastOnce));
    assert_eq!(next(&mut device).await, Some(sent("t/x", 1, QoS::AtLeastOnce, 1)));
    drop(device);
    tokio::time::sleep(Duration::from_millis(50)).await;
    broker.publish(&to("t/own", 2, QoS::AtLeastOnce));

    // It says "no" to the first filter, and does not know about the second:
    // the "no" does nothing by itself either.
    authority.0.lock().unwrap().insert("t/#");
    authority.1.store(true, Ordering::Relaxed);
    let mut device = open(&server, "device").await;
    let not_now = Packet::ConnAck { session_present: false, code: 3 };
    assert_eq!(next(&mut device).await, Some(not_now));
    assert!(Packet::read(&mut device).await.is_err(), "the connection is over");
    assert_eq!(broker.dropped("device"), 0);
    broker.publish(&to("t/x", 3, QoS::AtLeastOnce));

    authority.0.lock().unwrap().clear();
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(RESUMED));
    let Some(Packet::Publish { message, id: Some(1), duplicate: true }) = next(&mut device).await
    else {
        panic!("the unacknowledged one comes again")
    };
    assert_eq!(message, to("t/x", 1, QoS::AtLeastOnce));
    write(&mut device, &Packet::PubAck(1)).await;
    assert_eq!(next(&mut device).await, Some(sent("t/own", 2, QoS::AtLeastOnce, 2)));
    write(&mut device, &Packet::PubAck(2)).await;
    assert_eq!(next(&mut device).await, Some(sent("t/x", 3, QoS::AtLeastOnce, 3)));
    assert_eq!(broker.dropped("device"), 0);
}

// The same for what an older connection hands to the one that takes over.
#[tokio::test(start_paused = true)]
async fn a_connection_taken_over_hands_on_nothing_the_client_may_no_longer_read() {
    let broker = Broker::new();
    let (server, withdrawn, mut older) = withdrawing(&broker).await;
    for payload in 1..=2 {
        broker.publish(&to("t/own", payload, QoS::AtLeastOnce));
        assert_eq!(
            next(&mut older).await,
            Some(sent("t/own", payload, QoS::AtLeastOnce, payload.into()))
        );
    }
    // Its window is full: these wait in its buffer.
    broker.publish(&to("t/x", 3, QoS::AtLeastOnce));
    broker.publish(&to("t/own", 4, QoS::AtLeastOnce));
    tokio::time::sleep(Duration::from_millis(50)).await;

    withdrawn.0.lock().unwrap().insert("t/#");
    let mut newer = open(&server, "device").await;
    assert_eq!(next(&mut newer).await, Some(RESUMED));
    for id in 1..=2 {
        let Some(Packet::Publish { duplicate: true, .. }) = next(&mut newer).await else {
            panic!("the unacknowledged ones come again")
        };
        write(&mut newer, &Packet::PubAck(id)).await;
    }
    assert_eq!(next(&mut newer).await, Some(sent("t/own", 4, QoS::AtLeastOnce, 3)));
    assert_eq!(next(&mut newer).await, None);
}

// `docs/sync.md`: how a program has the rights of an open connection asked
// again.
#[tokio::test(start_paused = true)]
async fn a_program_that_takes_the_session_over_ends_the_connection_and_loses_nothing() {
    let broker = Broker::new();
    let (server, withdrawn, mut device) = withdrawing(&broker).await;
    withdrawn.0.lock().unwrap().insert("t/#");
    broker.publish(&to("t/x", 1, QoS::AtLeastOnce));
    let still = Some(sent("t/x", 1, QoS::AtLeastOnce, 1));
    assert_eq!(next(&mut device).await, still, "an open connection is not asked about");
    write(&mut device, &Packet::PubAck(1)).await;
    assert_eq!(next(&mut device).await, None);

    let connect = Connect { client_id: "device".into(), clean_session: false, will: None };
    broker.attach(&Principal::named("ada"), connect).unwrap().disconnect();
    assert!(Packet::read(&mut device).await.is_err(), "the connection is over");
    broker.publish(&to("t/x", 2, QoS::AtLeastOnce));
    broker.publish(&to("t/own", 3, QoS::AtLeastOnce));
    let mut device = open(&server, "device").await;
    assert_eq!(next(&mut device).await, Some(RESUMED));
    assert_eq!(next(&mut device).await, Some(sent("t/own", 3, QoS::AtLeastOnce, 2)));
    assert_eq!(next(&mut device).await, None);
}

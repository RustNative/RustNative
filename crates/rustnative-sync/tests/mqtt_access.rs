//! Who may use the MQTT broker, and for what: credentials from `CONNECT`,
//! topic rules for publishing and subscribing, a client id that only its
//! owner can take over, a reconnect that keeps the newer connection, and
//! plain TCP refused beyond loopback.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::Duration;

use rustnative_sync::bus::{
    Broker, BrokerLimits, BusMessage, Connect, LocalBus, Principal, QoS, Refused, topic_matches,
};
use rustnative_sync::mqtt::{
    Acl, Anonymous, Authority, Login, MqttClient, MqttClientOptions, MqttError, MqttLimits,
    MqttServer,
};
use tokio::sync::mpsc::error::TryRecvError;

fn acl() -> Acl {
    Acl::new()
        .user("sensor-7", b"s3cret", &["devices/sensor-7/#"], &["devices/sensor-7/desired"])
        .user(
            "cloud",
            b"cl0ud",
            &["devices/+/desired"],
            &["devices/+/reported", "devices/+/status"],
        )
        .user("observer", b"0bs", &[], &["devices/#"])
}

async fn broker(authority: impl Authority) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(MqttServer::new(Broker::new(), authority, MqttLimits::default()).serve(listener));
    address
}

#[allow(clippy::unnecessary_wraps, reason = "`MqttClient::connect` takes an optional login")]
fn login(username: &str, password: &[u8]) -> Option<Login> {
    Some(Login { username: username.into(), password: Some(password.to_vec()) })
}

fn connect(id: &str) -> Connect {
    Connect { client_id: id.into(), clean_session: true, will: None }
}

fn message(topic: &str, payload: &[u8]) -> BusMessage {
    BusMessage {
        topic: topic.into(),
        payload: payload.to_vec(),
        qos: QoS::AtLeastOnce,
        retain: false,
    }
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

fn refused(result: Result<MqttClient, MqttError>) -> u8 {
    match result {
        Err(MqttError::Refused { code }) => code,
        Err(other) => panic!("refused for another reason: {other}"),
        Ok(_) => panic!("accepted"),
    }
}

// It stands for another machine: the rule does not know that form of this one,
// and the system does, so the listener hears whatever goes out. Windows takes
// no short form of an address.
const ANOTHER: &str = if cfg!(windows) { "localhost." } else { "127.1" };

#[tokio::test]
async fn a_login_stays_on_this_machine_in_plain_tcp_unless_asked() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let there = format!("{ANOTHER}:{}", listener.local_addr().unwrap().port());
    let refused = MqttClient::connect(&there, connect("sensor-7"), login("sensor-7", b"s3cret"));
    // One that goes out waits for an answer that never comes.
    let refused = tokio::time::timeout(std::time::Duration::from_secs(5), refused).await;
    let error = refused.expect("it is refused at once").err().expect("it is refused");
    assert!(matches!(&error, MqttError::PlainText { host } if host == ANOTHER), "{error}");
    let listener = listener.into_std().unwrap();
    let heard = listener.accept().map_err(|error| error.kind());
    assert_eq!(heard.err(), Some(std::io::ErrorKind::WouldBlock), "something went out");
    // A URL's host would end at each of these, as this machine's name.
    for host in
        ["localhost#.broker.invalid", "localhost/.broker.invalid", "localhost?.broker.invalid"]
    {
        let there = format!("{host}:1883");
        let refused = MqttClient::connect(&there, connect("a"), login("sensor-7", b"s3cret")).await;
        let error = refused.err().expect("it is refused");
        assert!(matches!(&error, MqttError::PlainText { host: said } if said == host), "{error}");
    }

    // It is the login that stays: with the word it goes, and without a login
    // nothing is asked.
    let address = broker(acl()).await.replace("127.0.0.1", ANOTHER);
    let options = MqttClientOptions {
        login: login("sensor-7", b"s3cret"),
        allow_plain_http: true,
        ..MqttClientOptions::default()
    };
    let client = MqttClient::connect_with(&address, connect("sensor-7"), options).await.unwrap();
    client.disconnect().await;
    let nobody = MqttClient::connect(&address, connect("a"), None).await;
    assert!(matches!(nobody, Err(MqttError::Refused { .. })), "the broker was asked");
}

// L9-F7
#[tokio::test]
async fn only_known_credentials_connect() {
    let address = broker(acl()).await;
    let none = MqttClient::connect(&address, connect("a"), None).await;
    assert_eq!(refused(none), 5, "no credentials: not authorized");
    let wrong = MqttClient::connect(&address, connect("b"), login("sensor-7", b"guess")).await;
    assert_eq!(refused(wrong), 4, "a wrong password: bad user name or password");
    let unknown = MqttClient::connect(&address, connect("c"), login("nobody", b"s3cret")).await;
    assert_eq!(refused(unknown), 4);
    let right =
        MqttClient::connect(&address, connect("sensor-7"), login("sensor-7", b"s3cret")).await;
    right.unwrap().disconnect().await;
}

// L9-F7
#[tokio::test]
async fn a_principal_reads_and_writes_only_the_topics_its_rules_allow() {
    let address = broker(acl()).await;
    let mut cloud =
        MqttClient::connect(&address, connect("cloud"), login("cloud", b"cl0ud")).await.unwrap();
    // `#` is wider than the cloud's rules: refused, so nothing leaks to it.
    let wide = cloud.subscribe("#", QoS::AtLeastOnce).await;
    assert!(matches!(wide, Err(MqttError::SubscriptionRefused)), "{wide:?}");
    cloud.subscribe("devices/+/reported", QoS::AtLeastOnce).await.unwrap();
    let mut sensor =
        MqttClient::connect(&address, connect("sensor-7"), login("sensor-7", b"s3cret"))
            .await
            .unwrap();
    sensor.subscribe("devices/sensor-7/desired", QoS::AtLeastOnce).await.unwrap();

    sensor.publish(message("devices/sensor-7/reported", b"21")).await.unwrap();
    sensor.publish(message("devices/sensor-7/log", b"private")).await.unwrap();
    cloud.publish(message("devices/sensor-7/desired", b"25")).await.unwrap();
    assert_eq!(received(&mut cloud).await, [b"21".to_vec()], "only what it may subscribe to");
    assert_eq!(received(&mut sensor).await, [b"25".to_vec()]);

    // Publishing outside its rules closes the sensor's connection; the
    // message goes nowhere.
    sensor.publish(message("devices/sensor-8/desired", b"forged")).await.unwrap();
    assert_eq!(received(&mut sensor).await, Vec::<Vec<u8>>::new());
    let mut other = MqttClient::connect(&address, connect("observer"), login("observer", b"0bs"))
        .await
        .unwrap();
    other.subscribe("devices/+/desired", QoS::AtLeastOnce).await.unwrap();
    assert_eq!(received(&mut other).await, Vec::<Vec<u8>>::new(), "the forged desire is gone");
}

// L9-F7: a will is a publish, held to the same rules.
#[tokio::test]
async fn a_will_outside_the_rules_is_refused_at_connect() {
    let address = broker(acl()).await;
    let will = Connect {
        client_id: "sensor-7".into(),
        clean_session: true,
        will: Some(message("devices/sensor-8/status", b"offline")),
    };
    let result = MqttClient::connect(&address, will, login("sensor-7", b"s3cret")).await;
    assert_eq!(refused(result), 5);
}

// L9-F7, U24 extension
#[tokio::test]
async fn a_client_id_can_be_taken_over_only_by_its_owner() {
    let address = broker(acl()).await;
    let persistent = || Connect { client_id: "sensor-7".into(), clean_session: false, will: None };
    let mut owner =
        MqttClient::connect(&address, persistent(), login("sensor-7", b"s3cret")).await.unwrap();
    owner.subscribe("devices/sensor-7/desired", QoS::AtLeastOnce).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    owner.disconnect().await;

    let cloud = || login("cloud", b"cl0ud");
    let mut publisher = MqttClient::connect(&address, connect("cloud"), cloud()).await.unwrap();
    publisher.publish(message("devices/sensor-7/desired", b"queued")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Another user cannot use the sensor's client id at all (review 4),
    // to resume the session or to wipe it with a clean one.
    let thief = MqttClient::connect(&address, persistent(), cloud()).await;
    assert_eq!(refused(thief), 4);
    let wiper = Connect { clean_session: true, ..persistent() };
    assert_eq!(refused(MqttClient::connect(&address, wiper, cloud()).await), 4);
    // `cloud/…` ids are the cloud's own.
    let worker = MqttClient::connect(&address, connect("cloud/worker-2"), cloud()).await;
    worker.unwrap().disconnect().await;

    let mut back =
        MqttClient::connect(&address, persistent(), login("sensor-7", b"s3cret")).await.unwrap();
    assert_eq!(received(&mut back).await, [b"queued".to_vec()], "the queue is still the owner's");
}

// L9-F47, L9.19
#[tokio::test]
async fn a_reconnect_while_the_old_connection_is_open_keeps_the_new_one() {
    let address = broker(Anonymous).await;
    let will = message("status", b"offline");
    let dev = || Connect { client_id: "dev".into(), clean_session: true, will: Some(will.clone()) };
    let mut old = MqttClient::connect(&address, dev(), None).await.unwrap();
    let mut watcher = MqttClient::connect(&address, connect("watcher"), None).await.unwrap();
    watcher.subscribe("status", QoS::AtLeastOnce).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut new = MqttClient::connect(&address, dev(), None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    new.subscribe("cmd", QoS::AtLeastOnce).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    watcher.publish(message("cmd", b"unlock")).await.unwrap();

    assert_eq!(received(&mut new).await, [b"unlock".to_vec()], "the new connection is served");
    assert_eq!(received(&mut watcher).await, Vec::<Vec<u8>>::new(), "no will while online");
    assert!(old.incoming.recv().await.is_none(), "the broker closed the old connection");

    // The new connection's own teardown still publishes its will.
    new.vanish();
    assert_eq!(received(&mut watcher).await, [b"offline".to_vec()]);
}

// L9-F7, L9.5
#[tokio::test]
async fn plain_tcp_beyond_loopback_is_refused_unless_asked_for() {
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let refused =
        MqttServer::new(Broker::new(), acl(), MqttLimits::default()).serve(listener).await;
    assert_eq!(refused.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);

    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = MqttServer::new(Broker::new(), Anonymous, MqttLimits::default())
        .insecure_plaintext_beyond_loopback();
    tokio::spawn(server.serve(listener));
    let client = MqttClient::connect(&format!("127.0.0.1:{port}"), connect("x"), None).await;
    client.unwrap().disconnect().await;
}

// L9-F7: the application's TLS goes in front of `serve_stream`; here an
// in-memory duplex stands in for the TLS stream on both sides.
#[tokio::test]
async fn the_broker_serves_a_stream_the_application_wrapped() {
    let server = MqttServer::new(Broker::new(), acl(), MqttLimits::default());
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let serving = server.clone();
    tokio::spawn(async move { serving.serve_stream(server_side).await });
    let mut sensor =
        MqttClient::over(client_side, connect("sensor-7"), login("sensor-7", b"s3cret"))
            .await
            .unwrap();
    sensor.subscribe("devices/sensor-7/desired", QoS::AtLeastOnce).await.unwrap();

    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move { server.serve_stream(server_side).await });
    let mut cloud =
        MqttClient::over(client_side, connect("cloud"), login("cloud", b"cl0ud")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    cloud.publish(message("devices/sensor-7/desired", b"25")).await.unwrap();
    assert_eq!(received(&mut sensor).await, [b"25".to_vec()]);
}

// The password never reaches a log through `Debug`.
#[test]
fn a_login_prints_without_its_password() {
    let printed = format!("{:?}", login("sensor-7", b"s3cret").unwrap());
    assert!(printed.contains("sensor-7") && !printed.contains("s3cret"), "{printed}");
}

// L9-F7, U24 extension: under any authority, the broker refuses a client
// id another principal holds, and the built-in principals are not names.
#[test]
fn the_broker_gives_a_client_id_only_to_its_owner() {
    let broker = Broker::new();
    let persistent = || Connect { client_id: "shared".into(), clean_session: false, will: None };
    let first = broker.attach(&Principal::named("a"), persistent()).unwrap();
    first.disconnect();
    let other = broker.attach(&Principal::named("b"), persistent());
    assert_eq!(other.err(), Some(Refused::TakenByAnother));
    let wipe =
        broker.attach(&Principal::named("b"), Connect { clean_session: true, ..persistent() });
    assert_eq!(wipe.err(), Some(Refused::TakenByAnother));
    assert_ne!(Principal::named("local"), Principal::local());
    assert_ne!(Principal::named("anonymous"), Principal::anonymous());
}

// Review 4: one principal cannot fill every session slot, and an unused
// persistent session expires.
#[test]
fn a_principal_holds_a_bounded_number_of_sessions_that_expire() {
    let broker = Broker::with_limits(BrokerLimits {
        max_sessions_per_principal: 1,
        session_expiry: Duration::from_millis(100),
        ..BrokerLimits::default()
    });
    let user = Principal::named("user");
    let persistent = |id: &str| Connect { client_id: id.into(), clean_session: false, will: None };
    broker.attach(&user, persistent("user/1")).unwrap().disconnect();
    assert_eq!(
        broker.attach(&user, persistent("user/2")).err(),
        Some(Refused::TooManySessionsForPrincipal)
    );
    // Another principal is not affected.
    broker.attach(&Principal::named("other"), persistent("other/1")).unwrap().disconnect();
    std::thread::sleep(Duration::from_millis(150));
    broker.attach(&user, persistent("user/2")).unwrap().disconnect();
}

// Server and sync review, 18: the 101st device of a broker without users was
// refused, and so was the program's own 101st bus.
#[test]
fn who_is_no_user_is_not_held_to_a_users_share_of_sessions() {
    let broker = Broker::with_limits(BrokerLimits {
        max_sessions: 7,
        max_sessions_per_principal: 1,
        max_anonymous_sessions: 3,
        ..BrokerLimits::default()
    });
    let mut held = Vec::new();
    let mut attach = |who: Principal| {
        let connect =
            Connect { client_id: held.len().to_string(), clean_session: true, will: None };
        broker.attach(&who, connect).map(|bus| held.push(bus)).err()
    };
    for _ in 0..3 {
        assert_eq!(attach(Principal::anonymous()), None);
        assert_eq!(attach(Principal::local()), None);
    }
    // One of them can take all of their places, and no more.
    let one_more = attach(Principal::anonymous());
    assert_eq!(one_more, Some(Refused::TooManySessionsForPrincipal));
    assert_eq!(attach(Principal::named("ada")), None);
    assert_eq!(attach(Principal::local()), Some(Refused::TooManySessions));
}

// Review 3, MQTT 3.1.1 §4.7.2: wildcards at the first level do not reach
// `$` topics, in delivery or in `Acl` rules.
#[tokio::test]
async fn first_level_wildcards_do_not_reach_dollar_topics() {
    assert!(!topic_matches("#", "$sys/broker/load"));
    assert!(!topic_matches("+/broker/load", "$sys/broker/load"));
    assert!(topic_matches("$sys/#", "$sys/broker/load"));
    assert!(topic_matches("a/#", "a/$b"), "only the first level is special");

    let acl = Acl::new().user("all", b"pw", &["#"], &["#"]);
    let address = broker(acl).await;
    let mut all = MqttClient::connect(&address, connect("all"), login("all", b"pw")).await.unwrap();
    let dollar = all.subscribe("$sys/#", QoS::AtLeastOnce).await;
    assert!(matches!(dollar, Err(MqttError::SubscriptionRefused)), "`#` does not cover `$sys/#`");
    all.subscribe("#", QoS::AtLeastOnce).await.unwrap();
    // Publishing to `$sys/…` is outside `#`: the connection is closed.
    all.publish(message("$sys/x", b"forged")).await.unwrap();
    assert!(all.incoming.recv().await.is_none(), "closed for publishing to a `$` topic");
}

// Re-review: with users `a` and `a/b`, an id under `a/b/` is `a/b`'s
// alone, and `a` keeps its other ids.
#[tokio::test]
async fn a_client_id_belongs_to_the_longest_user_name_that_claims_it() {
    let acl = Acl::new().user("a", b"pa", &[], &[]).user("a/b", b"pb", &[], &[]);
    let address = broker(acl).await;
    let as_a = || login("a", b"pa");
    let as_ab = || login("a/b", b"pb");
    assert_eq!(refused(MqttClient::connect(&address, connect("a/b"), as_a()).await), 4);
    assert_eq!(refused(MqttClient::connect(&address, connect("a/b/c"), as_a()).await), 4);
    MqttClient::connect(&address, connect("a/b/c"), as_ab()).await.unwrap().disconnect().await;
    MqttClient::connect(&address, connect("a/c"), as_a()).await.unwrap().disconnect().await;
    assert_eq!(refused(MqttClient::connect(&address, connect("a/c"), as_ab()).await), 4);
}

// L9-F47: what waited for room in one session, or was buffered in it, went to
// whoever had the client id by then, whatever that one may read.
#[tokio::test(start_paused = true)]
async fn a_message_goes_to_no_other_session_that_has_the_client_id_by_now() {
    for clean_session in [true, false] {
        let limits = BrokerLimits { max_queued: 1, ..BrokerLimits::default() };
        let broker = Broker::with_limits(limits);
        let (alice, bob) = (Principal::named("alice"), Principal::named("bob"));
        let bobs = || Connect { clean_session, ..connect("x") };
        let secret = |payload: &[u8]| BusMessage {
            topic: "alice/secret".into(),
            payload: payload.to_vec(),
            qos: QoS::AtLeastOnce,
            retain: false,
        };

        // One publisher waits for room as she leaves.
        let hers = broker.attach(&alice, connect("x")).unwrap();
        assert!(hers.subscribe("alice/#", QoS::AtLeastOnce));
        broker.publish(&secret(b"buffered"));
        let publisher = LocalBus::connect(&broker, connect("publisher")).unwrap();
        let waiting = secret(b"waiting");
        let publishing = tokio::spawn(async move { publisher.publish_waiting(&waiting).await });
        tokio::task::yield_now().await;
        assert!(!publishing.is_finished(), "it waits");
        hers.disconnect();
        let mut his = broker.attach(&bob, bobs()).unwrap();
        publishing.await.unwrap();
        assert!(his.incoming.try_recv().is_err(), "clean: {clean_session}");
        his.disconnect();
        assert!(broker.attach(&bob, bobs()).unwrap().incoming.try_recv().is_err());
        drop(broker.attach(&bob, connect("x")).unwrap());

        // An older connection of hers ends after her newest has.
        let older = broker.attach(&alice, connect("x")).unwrap();
        assert!(older.subscribe("alice/#", QoS::AtLeastOnce));
        broker.publish(&secret(b"buffered"));
        broker.attach(&alice, connect("x")).unwrap().disconnect();
        let mut his = broker.attach(&bob, bobs()).unwrap();
        drop(older);
        assert!(his.incoming.try_recv().is_err(), "clean: {clean_session}");
    }
}

// MQTT 3.1.1 §3.1.2.4: the state of a clean session is in no later one.
#[test]
fn a_clean_session_is_not_resumed_while_it_is_open() {
    let broker = Broker::new();
    let message = BusMessage {
        topic: "t".into(),
        payload: b"x".to_vec(),
        qos: QoS::AtLeastOnce,
        retain: false,
    };
    let mut clean = LocalBus::connect(&broker, connect("x")).unwrap();
    assert!(clean.subscribe("t", QoS::AtLeastOnce));
    let persistent = Connect { clean_session: false, ..connect("x") };
    let mut later = LocalBus::connect(&broker, persistent).unwrap();
    assert!(!later.session_present());
    broker.publish(&message);
    assert!(later.incoming.try_recv().is_err(), "it subscribed to nothing");
    assert!(matches!(clean.incoming.try_recv(), Err(TryRecvError::Disconnected)), "it is over");
}

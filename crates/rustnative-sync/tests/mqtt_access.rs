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
    Broker, BrokerLimits, BusMessage, Connect, Principal, QoS, Refused, topic_matches,
};
use rustnative_sync::mqtt::{
    Acl, Anonymous, Authority, Login, MqttClient, MqttError, MqttLimits, MqttServer,
};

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
    let Ok(listener) = tokio::net::TcpListener::bind("0.0.0.0:0").await else { return };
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

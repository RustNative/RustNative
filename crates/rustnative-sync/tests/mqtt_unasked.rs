//! An MQTT authority that could not be asked is not one that says "no": nobody
//! gets in and nothing goes through, the client learns that it may come again,
//! and the log says why. (One test: the log is the process's.)

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustnative_core::AppError;
use rustnative_sync::bus::{Broker, BusMessage, Connect, Principal, QoS};
use rustnative_sync::mqtt::{Acl, Authority, Login, MqttClient, MqttError, MqttLimits, MqttServer};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

/// A table of users in a database that can be down.
struct Database {
    users: Acl,
    down: Arc<AtomicBool>,
}

impl Database {
    fn up(&self) -> Result<&Acl, AppError> {
        if self.down.load(Ordering::Relaxed) {
            Err("the users' database is down".into())
        } else {
            Ok(&self.users)
        }
    }
}

impl Authority for Database {
    fn authenticate(&self, id: &str, login: Option<&Login>) -> Result<Option<Principal>, AppError> {
        // Only who may do what can be away while a login goes on.
        if id == "ada/will" {
            self.users.authenticate(id, login)
        } else {
            self.up()?.authenticate(id, login)
        }
    }
    fn may_publish(&self, principal: &Principal, topic: &str) -> Result<bool, AppError> {
        self.up()?.may_publish(principal, topic)
    }
    fn may_subscribe(&self, principal: &Principal, filter: &str) -> Result<bool, AppError> {
        self.up()?.may_subscribe(principal, filter)
    }
}

fn message(topic: &str) -> BusMessage {
    let (topic, payload) = (topic.to_owned(), b"on".to_vec());
    BusMessage { topic, payload, qos: QoS::AtLeastOnce, retain: false }
}

async fn open(
    server: &MqttServer,
    id: &str,
    password: &[u8],
    will: Option<BusMessage>,
) -> Result<MqttClient, MqttError> {
    let (mine, theirs) = tokio::io::duplex(64 * 1024);
    let server = server.clone();
    tokio::spawn(async move { server.serve_stream(theirs).await });
    let login = Login { username: "ada".into(), password: Some(password.to_vec()) };
    let connect = Connect { client_id: id.into(), clean_session: true, will };
    MqttClient::over(mine, connect, Some(login)).await
}

fn code(result: Result<MqttClient, MqttError>) -> u8 {
    match result {
        Err(MqttError::Refused { code }) => code,
        Err(other) => panic!("refused for another reason: {other}"),
        Ok(_) => panic!("accepted"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_login_or_a_right_that_could_not_be_checked_is_no_refusal_and_lets_nothing_through() {
    rustnative_core::log::set_error_log(write);
    let down = Arc::new(AtomicBool::new(false));
    let users = Acl::new().user("ada", b"right", &["lamp"], &["lamp"]);
    let broker = Broker::new();
    let database = Database { users, down: Arc::clone(&down) };
    let server = MqttServer::new(broker.clone(), database, MqttLimits::default());
    let mut listener = open(&server, "ada/listens", b"right", None).await.unwrap();
    listener.subscribe("lamp", QoS::AtLeastOnce).await.unwrap();
    let mut publisher = open(&server, "ada/publishes", b"right", None).await.unwrap();
    let mut subscriber = open(&server, "ada/subscribes", b"right", None).await.unwrap();
    assert_eq!(code(open(&server, "ada/x", b"wrong", None).await), 4, "no");
    let refused = subscriber.subscribe("other", QoS::AtLeastOnce).await;
    assert!(matches!(refused, Err(MqttError::SubscriptionRefused)), "no: {refused:?}");

    down.store(true, Ordering::Relaxed);
    for password in [&b"right"[..], b"wrong"] {
        let answered = open(&server, "ada/x", password, None).await;
        assert_eq!(code(answered), 3, "not now, whatever the password is");
    }
    let willed = open(&server, "ada/will", b"right", Some(message("lamp"))).await;
    assert_eq!(code(willed), 3, "nor is a will refused for good");
    let sent = publisher.publish_confirmed(message("lamp")).await;
    assert!(sent.is_err(), "nobody says that it arrived: {sent:?}");
    let heard = tokio::time::timeout(Duration::from_secs(1), listener.incoming.recv()).await;
    assert!(heard.is_err(), "and nobody hears it: {heard:?}");
    let asked = subscriber.subscribe("lamp", QoS::AtLeastOnce).await;
    assert!(asked.is_err(), "{asked:?}");
    assert!(!matches!(asked, Err(MqttError::SubscriptionRefused)), "it is not told no");

    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let told: Vec<_> = lines.iter().filter(|line| line.contains("database is down")).collect();
    assert_eq!(told.len(), 2, "each once a minute at most, however often they come: {lines:?}");
    assert!(told[0].contains("a login was refused as not possible now"), "{lines:?}");
    assert!(told[1].contains("a login with a will was refused"), "what they may do: {lines:?}");

    down.store(false, Ordering::Relaxed);
    let mut again = open(&server, "ada/publishes", b"right", None).await.unwrap();
    again.publish_confirmed(message("lamp")).await.unwrap();
    let heard = tokio::time::timeout(Duration::from_secs(1), listener.incoming.recv()).await;
    assert_eq!(heard.unwrap().unwrap().payload, b"on", "what is asked again goes through");
}

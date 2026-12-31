//! What says who somebody is goes encrypted or stays on this machine, with
//! every client that can carry it (`rustnative_core::services::in_the_clear`).
//! `logins/places.rs` names them, and `architecture.rs` holds the sources to
//! that list: a new client is red there until it is named, and red here until
//! it is tried.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_core::server_fn::{ServerComponentDef, ServerFn, call, fetch_component};
use rustnative_core::services::CallerHeaders;
use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError, Services};
use rustnative_data::{BearerAuth, HttpClient};
use rustnative_sync::bus::Connect;
use rustnative_sync::http::HttpSync;
use rustnative_sync::live::LiveConnect;
use rustnative_sync::mqtt::{Login, MqttClient, MqttClientOptions};
use rustnative_web::client::{ClientConfig, Effects};

#[path = "logins/places.rs"]
mod places;

const HEADER: (&str, &str) = ("Authorization", "Bearer ada");

/// Keeps what would go out.
#[derive(Default)]
struct Wire(Mutex<Vec<HttpRequest>>);

#[async_trait::async_trait]
impl HttpService for Wire {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        self.0.lock().unwrap().push(request);
        Ok(HttpResponse::new(200, Vec::new(), b"null".to_vec()))
    }
}

struct Count;
impl ServerFn for Count {
    const PATH: &'static str = "count";
    type Input = u32;
    type Output = u32;
}

struct Card;
impl ServerComponentDef for Card {
    const NAME: &'static str = "card";
    type Props = u32;
}

fn ada(allowed: bool) -> CallerHeaders {
    let headers = CallerHeaders::from(&[HEADER]);
    if allowed { headers.allow_plain_http() } else { headers }
}

/// Has the client called `name` ask the server at `base` who carries a login,
/// with the word that lets it go in plain text if `allowed`. What it says.
async fn ask(name: &str, wire: Arc<Wire>, base: &str, allowed: bool) -> Result<(), String> {
    let http = &*wire;
    let said = |error: &dyn std::fmt::Display| error.to_string();
    match name {
        "call" => call::<Count>(http, base, &1, ada(allowed)).await.map(drop).map_err(|e| said(&e)),
        "fetch_component" => fetch_component::<Card>(http, base, &1, ada(allowed))
            .await
            .map(drop)
            .map_err(|e| said(&e)),
        "follow" => {
            let pause = Duration::from_millis(1);
            let asked = rustnative_durable::operations::follow(
                http,
                base,
                "id",
                ada(allowed),
                pause,
                |_| {},
            );
            asked.await.map(drop).map_err(|e| said(&e))
        }
        "cancel" => rustnative_durable::operations::cancel(http, base, "id", ada(allowed))
            .await
            .map_err(|e| said(&e)),
        "HttpSync" => {
            let sync = HttpSync::new(wire, base, ada(allowed));
            sync.wait("notes", 0, 0).await.map(drop).map_err(|e| said(&e))
        }
        "BearerAuth" => {
            let refresh = || -> rustnative_data::http::SendFuture<Result<String, ServiceError>> {
                Box::pin(async { Err(ServiceError::new("none")) })
            };
            let auth = BearerAuth::new("ada", refresh);
            let auth = if allowed { auth.allow_plain_http() } else { auth };
            let client = HttpClient::new(wire, base).with(auth);
            let request = HttpRequest::get(client.url("/notes"));
            client.execute(request).await.map(drop).map_err(|e| said(&e))
        }
        "Effects::call" => {
            let config = ClientConfig {
                server: base.to_owned(),
                headers: vec![(HEADER.0.to_owned(), HEADER.1.to_owned())],
                allow_plain_http: allowed,
            };
            let services = Services::default().with_http(wire).with_extension(Arc::new(config));
            let mut effects = Effects::new();
            effects.call::<Count>(1, |answer| answer);
            let effect = effects.take().remove(0).perform(&services).unwrap();
            effect.await.unwrap().map(drop).map_err(|e| said(&e))
        }
        other => panic!("`{other}` is in places.rs and is not tried here"),
    }
}

/// The clients that open their own connections, tried by [`dial`].
const DIAL: [&str; 2] = ["LiveClient", "MqttClient"];

fn named() -> BTreeSet<&'static str> {
    let logins = places::PLACES.iter().filter_map(|(_, _, carries)| match carries {
        places::Carries::Login(names) => Some(*names),
        places::Carries::Not(why) => {
            assert!(!why.is_empty(), "the list says why");
            None
        }
    });
    logins.flatten().copied().collect()
}

#[tokio::test]
async fn no_client_says_who_somebody_is_in_plain_text_to_another_machine() {
    let mut tried = 0;
    for name in named().into_iter().filter(|name| !DIAL.contains(name)) {
        for (base, allowed, goes) in [
            ("http://10.0.0.7", false, false),
            ("http://localhost.example.com", false, false),
            ("http://10.0.0.7", true, true),
            ("http://127.0.0.1:8080", false, true),
            ("https://api.example.com", false, true),
        ] {
            let wire = Arc::new(Wire::default());
            let said = ask(name, Arc::clone(&wire), base, allowed).await;
            let went = wire.0.lock().unwrap();
            if goes {
                let with_it = |request: &HttpRequest| {
                    let mut headers = request.headers().iter();
                    headers.any(|(name, value)| {
                        name.eq_ignore_ascii_case(HEADER.0) && value == HEADER.1
                    })
                };
                assert!(went.len() == 1 && with_it(&went[0]), "{name}, {base}: {said:?}");
            } else {
                assert!(went.is_empty(), "{name} sent {went:?} to {base}");
                let said = said.unwrap_err();
                assert!(said.contains("allow_plain_http"), "{name} says the way out: {said}");
            }
        }
        tried += 1;
    }
    assert!(tried > 5, "the list is read: {tried}");
}

/// Has the client called `name` go to `address` with a login.
async fn dial(name: &str, address: &str, allowed: bool) -> Result<(), String> {
    match name {
        "LiveClient" => {
            let who = vec![(HEADER.0.to_owned(), HEADER.1.to_owned())];
            let how =
                LiveConnect::to(&format!("ws://{address}/live")).signed_in(move || who.clone());
            let how = if allowed { how.allow_plain_http() } else { how };
            let client = how.connect().map_err(|error| error.to_string())?;
            // Until the listener has heard it.
            std::future::pending::<()>().await;
            drop(client);
            Ok(())
        }
        "MqttClient" => {
            let connect = Connect { client_id: "ada".into(), clean_session: true, will: None };
            let options = MqttClientOptions {
                login: Some(Login { username: "ada".into(), password: Some(b"s3cret".to_vec()) }),
                allow_plain_http: allowed,
                ..MqttClientOptions::default()
            };
            let client = MqttClient::connect_with(address, connect, options).await;
            client.map(drop).map_err(|error| error.to_string())
        }
        other => panic!("`{other}` is not tried here"),
    }
}

// A name that is this machine to the system and another one to the rule, so
// what would go out is heard here. Windows takes no short form of an address.
const ANOTHER: &str = if cfg!(windows) { "localhost." } else { "127.1" };

#[tokio::test]
async fn no_client_opens_a_connection_in_plain_text_to_another_machine() {
    let names = named();
    for name in DIAL {
        assert!(names.contains(name), "{name} is in places.rs");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("{ANOTHER}:{}", listener.local_addr().unwrap().port());
        let said = tokio::time::timeout(Duration::from_secs(10), dial(name, &address, false)).await;
        let said = said.expect("it is refused at once").unwrap_err();
        assert!(said.contains("allow_plain_http"), "{name} says the way out: {said}");
        let heard = listener.accept().map_err(|error| error.kind());
        assert_eq!(heard.err(), Some(ErrorKind::WouldBlock), "{name} connected");

        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let going = dial(name, &address, true);
        tokio::select! {
            said = going => panic!("{name} ended before anyone heard it: {said:?}"),
            heard = tokio::time::timeout(Duration::from_secs(10), listener.accept()) => {
                heard.expect("it comes").unwrap();
            }
        }
    }
}

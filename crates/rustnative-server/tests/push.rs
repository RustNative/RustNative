//! Push delivery sends the server's credentials only to the push service
//! they belong to, over TLS (`L9-F15`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Mutex;

use base64::Engine;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use rustnative_core::{HttpRequest, HttpResponse, HttpService, Redirects, ServiceError};
use rustnative_server::config::Secret;
use rustnative_server::push::{
    Subscription, SubscriptionKeys, Vapid, WEB_PUSH_PROVIDERS, apns_request, fcm_request,
    wns_request,
};

/// Records every request it is asked to send.
#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

#[async_trait::async_trait]
impl HttpService for Recorder {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        self.0.lock().unwrap().push(request.url().to_owned());
        Ok(HttpResponse::new(201, Vec::new(), Vec::new()))
    }
}

fn subscription(endpoint: &str) -> Subscription {
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let ua = p256::SecretKey::from_slice(&[5; 32]).unwrap();
    Subscription {
        endpoint: endpoint.to_owned(),
        keys: SubscriptionKeys {
            p256dh: engine.encode(ua.public_key().to_encoded_point(false).as_bytes()),
            auth: engine.encode([9u8; 16]),
        },
    }
}

fn vapid() -> Vapid {
    Vapid::new(Secret::new([3; 32]), "mailto:ops@example.com")
}

/// Endpoints no push credential may reach: not TLS, a foreign host, a host
/// that only looks like a provider's, user info, another port, an IP.
const HOSTILE: [&str; 14] = [
    "https://attacker.example/w/?token=x",
    "http://wns2-par02p.notify.windows.com/w/?token=x",
    "HTTP://fcm.googleapis.com/fcm/send/x",
    "https://notify.windows.com.attacker.example/w/",
    "https://attacker.example/.notify.windows.com/w/",
    "https://attacker.example?.notify.windows.com",
    "https://attacker.example#.notify.windows.com",
    "https://wns2-par02p.notify.windows.com@attacker.example/w/",
    "https://attacker.example\\.notify.windows.com/w/",
    "https://wns2-par02p.notify.windows.com:8443/w/",
    "https://wns2-par02p.notify.windows.com./w/",
    "https://10.0.0.1/w/",
    "https://[::1]/w/",
    "https://wns2-par02p.notify.windows.com/w/\r\nhost: attacker.example",
];

// L9-F15
#[test]
fn a_wns_channel_outside_notify_windows_com_never_gets_the_token() {
    let token = Secret::new("wns-token".to_owned());
    for channel in HOSTILE {
        assert!(wns_request(channel, &token, b"raw").is_err(), "{channel} was accepted");
    }
    assert!(wns_request("https://notify.windows.com/w/", &token, b"raw").is_err());
    assert!(wns_request("https://fcm.googleapis.com/fcm/send/x", &token, b"raw").is_err());

    let request =
        wns_request("https://wns2-par02p.notify.windows.com/w/?token=x", &token, b"raw").unwrap();
    assert_eq!(request.url(), "https://wns2-par02p.notify.windows.com/w/?token=x");
    let upper =
        wns_request("https://WNS2-PAR02P.Notify.Windows.COM/w/?token=x", &token, b"raw").unwrap();
    assert!(upper.headers().iter().any(|(name, _)| name == "authorization"));
}

// L9-F15
#[tokio::test]
async fn a_web_push_endpoint_outside_the_provider_list_is_never_sent_to() {
    let vapid = vapid();
    let http = Recorder::default();
    let internal = [
        "https://push.example.net/send/abc",
        "https://localhost/send",
        "https://metadata.google.internal/computeMetadata/v1/",
        "https://fcm.googleapis.com.attacker.example/fcm/send/x",
    ];
    for endpoint in HOSTILE.iter().chain(&internal) {
        assert!(vapid.authorization(endpoint).is_err(), "{endpoint} was signed for");
        assert!(vapid.request(&subscription(endpoint), b"hi", 60).is_err(), "{endpoint}");
        assert!(vapid.send(&http, &subscription(endpoint), b"hi").await.is_err(), "{endpoint}");
    }
    assert!(http.0.lock().unwrap().is_empty(), "sent to {:?}", http.0.lock().unwrap());

    // The providers browsers subscribe with are accepted.
    for endpoint in [
        "https://fcm.googleapis.com/fcm/send/abc",
        "https://updates.push.services.mozilla.com/wpush/v2/abc",
        "https://web.push.apple.com/QGabc",
        "https://wns2-par02p.notify.windows.com/w/?token=abc",
    ] {
        vapid.send(&http, &subscription(endpoint), b"hi").await.unwrap();
    }
    assert_eq!(http.0.lock().unwrap().len(), 4);
}

// L9-F15
#[test]
fn an_app_configured_allow_list_admits_its_own_push_service() {
    let endpoint = "https://push.example.net/send/abc";
    let own = vapid().with_hosts(["push.example.net"]);
    assert!(own.request(&subscription(endpoint), b"hi", 60).is_ok());
    // Replacing the list drops the providers; extending it keeps them.
    assert!(own.request(&subscription("https://fcm.googleapis.com/fcm/send/x"), b"", 60).is_err());
    let extended = vapid().with_hosts(WEB_PUSH_PROVIDERS.into_iter().chain(["*.example.net"]));
    assert!(extended.request(&subscription(endpoint), b"hi", 60).is_ok());
    assert!(
        extended.request(&subscription("https://fcm.googleapis.com/fcm/send/x"), b"", 60).is_ok()
    );
    // A wildcard is for subdomains only, and never relaxes TLS.
    assert!(extended.request(&subscription("https://example.net/x"), b"", 60).is_err());
    assert!(extended.request(&subscription("http://push.example.net/x"), b"", 60).is_err());
}

// L9-F15
#[test]
fn apns_and_fcm_identifiers_cannot_rewrite_the_request_path() {
    let token = Secret::new("t0k".to_owned());
    for device in ["", "../../2/other", "abc/def", "abc?x=1", "abc%2F", "abc#x", "zz"] {
        assert!(apns_request(device, "com.example.notes", &token, "Hi").is_err(), "{device}");
    }
    assert!(apns_request("00fc13adff78512", "com.example.notes", &token, "Hi").is_ok());
    for project in ["", "..", "../other", "a/b", "a?b", "a#b", "a%2Fb", "-a", "A b"] {
        assert!(fcm_request(project, "device", &token, "T", "B").is_err(), "{project}");
    }
    assert!(fcm_request("notes-app", "device", &token, "T", "B").is_ok());
    assert!(fcm_request("example.com:notes-app", "device", &token, "T", "B").is_ok());
}

// L9-F15
#[test]
fn push_requests_never_follow_a_redirect() {
    let token = Secret::new("t0k".to_owned());
    let requests = [
        wns_request("https://wns2-par02p.notify.windows.com/w/?token=x", &token, b"raw").unwrap(),
        apns_request("abc123", "com.example.notes", &token, "Hi").unwrap(),
        fcm_request("notes-app", "device", &token, "Title", "Body").unwrap(),
        vapid().request(&subscription("https://fcm.googleapis.com/fcm/send/x"), b"", 60).unwrap(),
    ];
    for request in requests {
        assert_eq!(request.redirect_policy(), Redirects::Stop, "{}", request.url());
    }
}

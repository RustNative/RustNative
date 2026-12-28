//! Server-side push sending (`C54-1`).
//!
//! - **Web Push** (RFC 8030/8291/8292): the payload encrypted for the
//!   subscription (`aes128gcm`, ECDH P-256 and HKDF), authorized with a
//!   VAPID token (ES256 JWT), sent through the `HttpService` contract.
//! - **WNS, APNs, FCM**: the requests each service expects, built from
//!   credentials the application obtains (an OAuth token for WNS and FCM,
//!   a provider JWT for APNs). Sending them needs those credentials, so the
//!   builders are tested against the services' documented formats.
//!
//! Every request carries a credential, so each builder sends it only to the
//! service it belongs to, over TLS (`L9-F15`): a Web Push endpoint must be
//! an `https` URL on a known push service's host ([`WEB_PUSH_PROVIDERS`],
//! or the application's own list, [`Vapid::with_hosts`]), a WNS channel
//! must be under `notify.windows.com`, and the APNs device token and FCM
//! project must be single path segments. No request follows a redirect. A
//! refused URL builds no request at all.
//!
//! Migration: `wns_request`, `apns_request`, and `fcm_request` return
//! [`PushError`] (they returned `ServiceError`), and a [`Vapid`] refuses an
//! endpoint outside [`WEB_PUSH_PROVIDERS`] unless
//! [`with_hosts`](Vapid::with_hosts) admits it. `with_hosts` returns a
//! `Result` (2026-12): it refuses a pattern that is no DNS name, or that
//! covers a whole top-level domain (`*.com`). [`encrypt_with`] takes the
//! `SecretKey` of p256 0.14 (2026-12; it was 0.13's).

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::Engine;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use rustnative_core::{HttpRequest, HttpResponse, HttpService, Method, Redirects, ServiceError};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::config::Secret;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// A browser's push subscription, as `PushSubscription.toJSON()` gives it. Its
/// `Debug` does not print the endpoint, which may carry a token of its own.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    /// The push service endpoint.
    pub endpoint: String,
    /// The keys.
    pub keys: SubscriptionKeys,
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("endpoint", &"[redacted]")
            .field("keys", &self.keys)
            .finish()
    }
}

/// A subscription's keys, base64url. Its `Debug` does not print the secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionKeys {
    /// The user agent's public key (65 bytes, uncompressed).
    pub p256dh: String,
    /// The authentication secret (16 bytes).
    pub auth: String,
}

impl std::fmt::Debug for SubscriptionKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubscriptionKeys")
            .field("p256dh", &self.p256dh)
            .field("auth", &"[redacted]")
            .finish()
    }
}

/// Why a push could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushError(pub String);

impl std::fmt::Display for PushError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "push: {}", self.0)
    }
}

impl std::error::Error for PushError {}

fn error(message: impl Into<String>) -> PushError {
    PushError(message.into())
}

fn random<const N: usize>() -> Result<[u8; N], PushError> {
    let mut bytes = [0u8; N];
    getrandom::getrandom(&mut bytes).map_err(|failure| error(failure.to_string()))?;
    Ok(bytes)
}

/// The hosts browsers' push services hand out Web Push endpoints on:
/// Google's (Chrome, Android), Mozilla's (Firefox), Apple's (Safari), and
/// Microsoft's (Edge). A pattern is an exact host, or `*.` and a domain
/// for every host under that domain (not the domain itself).
pub const WEB_PUSH_PROVIDERS: [&str; 4] = [
    "fcm.googleapis.com",
    "*.push.services.mozilla.com",
    "*.push.apple.com",
    "*.notify.windows.com",
];

/// The hosts WNS channel URIs are on: Microsoft's guidance is to send to a
/// channel only after checking it is under `notify.windows.com`.
const WNS_HOSTS: [&str; 1] = ["*.notify.windows.com"];

/// The origin (`https://host`) of `url`, if it is an `https` URL whose host
/// one of `hosts` admits (`L9-F15`). Every builder that sends a credential
/// to a URL the server did not configure calls it first, so the credential
/// goes to no other host and never in the clear.
///
/// The URL must have no user info, no port but 443, a [`dns_name`], and no
/// whitespace, control character, or backslash anywhere, so no parser
/// downstream reads another host out of it.
fn admitted_origin<S: AsRef<str>>(url: &str, hosts: &[S]) -> Result<String, PushError> {
    let refuse = || error("the endpoint is not an https URL on an allowed push host");
    if url.chars().any(|character| character.is_whitespace() || character.is_control())
        || url.contains('\\')
    {
        return Err(refuse());
    }
    let rest = url
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .and_then(|_| url.get(8..))
        .ok_or_else(refuse)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(refuse());
    }
    let host = match authority.split_once(':') {
        Some((host, "443")) => host,
        Some(_) => return Err(refuse()),
        None => authority,
    }
    .to_ascii_lowercase();
    if !dns_name(&host) {
        return Err(refuse());
    }
    let admitted = hosts.iter().any(|pattern| {
        let pattern = pattern.as_ref().to_ascii_lowercase();
        match pattern.strip_prefix("*.") {
            Some(domain) => {
                host.strip_suffix(domain).is_some_and(|sub| sub.len() > 1 && sub.ends_with('.'))
            }
            None => host == pattern,
        }
    });
    if admitted { Ok(format!("https://{host}")) } else { Err(refuse()) }
}

/// Whether `host` is a DNS name in ASCII (an international one as `xn--`),
/// without a trailing dot, and not an IP address.
fn dns_name(host: &str) -> bool {
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    // Labels, and a last one that is not all digits: no IPv4 form.
    let last = host.rsplit('.').next().unwrap_or_default();
    host.len() <= 253
        && host.split('.').all(label)
        && !last.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `value` is one path segment of `allowed` bytes that starts with
/// an ASCII letter or digit (so neither `.` nor `..`).
fn segment(value: &str, allowed: impl Fn(u8) -> bool) -> bool {
    (1..=200).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(allowed)
}

/// A credential-carrying push request to `url`. It follows no redirect, so
/// neither the credential nor the body reaches a host but the admitted one.
fn post(url: impl Into<String>) -> HttpRequest {
    HttpRequest::new(Method::Post, url).redirects(Redirects::Stop)
}

/// Encrypts `payload` for a subscriber (RFC 8291), with the given
/// ephemeral key and salt: the `aes128gcm` body.
///
/// # Errors
///
/// The subscriber's keys are malformed.
pub fn encrypt_with(
    payload: &[u8],
    ua_public: &[u8],
    auth_secret: &[u8],
    ephemeral: &SecretKey,
    salt: [u8; 16],
) -> Result<Vec<u8>, PushError> {
    let ua_key =
        PublicKey::from_sec1_bytes(ua_public).map_err(|_| error("the subscriber's key"))?;
    let as_public = ephemeral.public_key().to_sec1_point(false);
    let shared = p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), ua_key.as_affine());

    let mut info = b"WebPush: info\0".to_vec();
    info.extend_from_slice(ua_public);
    info.extend_from_slice(as_public.as_bytes());
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth_secret), shared.raw_secret_bytes())
        .expand(&info, &mut ikm)
        .map_err(|_| error("key derivation"))?;
    let prk = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut key = [0u8; 16];
    let mut nonce = [0u8; 12];
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut key).map_err(|_| error("key derivation"))?;
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| error("key derivation"))?;

    let mut plain = payload.to_vec();
    plain.push(0x02); // The last (and only) record's delimiter.
    let cipher = Aes128Gcm::new(&key.into());
    let sealed =
        cipher.encrypt(&Nonce::from(nonce), plain.as_slice()).map_err(|_| error("encryption"))?;

    let mut body = salt.to_vec();
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(65);
    body.extend_from_slice(as_public.as_bytes());
    body.extend(sealed);
    Ok(body)
}

/// A VAPID identity: the application server's signing key and contact,
/// and the push service hosts it sends to.
#[derive(Clone)]
pub struct Vapid {
    key: Secret<[u8; 32]>,
    subject: String,
    hosts: Vec<String>,
}

impl Vapid {
    /// A VAPID identity from its 32-byte private key and a `mailto:` or
    /// `https:` contact, sending to the [`WEB_PUSH_PROVIDERS`].
    #[must_use]
    pub fn new(key: Secret<[u8; 32]>, subject: impl Into<String>) -> Self {
        let hosts = WEB_PUSH_PROVIDERS.map(str::to_owned).to_vec();
        Self { key, subject: subject.into(), hosts }
    }

    /// The same identity, sending only to endpoints on `hosts` (patterns as
    /// in [`WEB_PUSH_PROVIDERS`]) in place of the browsers' push services:
    /// for an application with its own push service. Chain
    /// [`WEB_PUSH_PROVIDERS`] in to keep the browsers' too.
    ///
    /// A subscription's endpoint comes from whoever subscribes, so a pattern
    /// must cover hosts of one owner: `*.co.uk` would admit anyone's, and is
    /// not recognized here.
    ///
    /// # Errors
    ///
    /// A pattern is not a DNS name, with or without `*.` before it, or its
    /// `*.` is before a top-level domain alone.
    pub fn with_hosts(
        mut self,
        hosts: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, PushError> {
        self.hosts = hosts.into_iter().map(Into::into).collect();
        let wrong = |pattern: &&String| match pattern.strip_prefix("*.") {
            Some(domain) => !dns_name(domain) || !domain.contains('.'),
            None => !dns_name(pattern),
        };
        match self.hosts.iter().find(wrong) {
            Some(pattern) => Err(error(format!(
                "{pattern:?} is not a host, or \"*.\" and a domain of at least two labels"
            ))),
            None => Ok(self),
        }
    }

    fn signing_key(&self) -> Result<SigningKey, PushError> {
        SigningKey::from_slice(self.key.expose()).map_err(|_| error("the VAPID key"))
    }

    /// The public key a browser subscribes with (`applicationServerKey`),
    /// base64url.
    ///
    /// # Errors
    ///
    /// The private key is not a P-256 scalar.
    pub fn public_key(&self) -> Result<String, PushError> {
        Ok(B64.encode(self.signing_key()?.verifying_key().to_sec1_point(false).as_bytes()))
    }

    /// The `Authorization` header for a push to `endpoint` (RFC 8292).
    ///
    /// # Errors
    ///
    /// The key is unusable, the clock is not set, or the endpoint is not an
    /// `https` URL on one of this identity's hosts.
    pub fn authorization(&self, endpoint: &str) -> Result<String, PushError> {
        let origin = admitted_origin(endpoint, &self.hosts)?;
        let expires = crate::auth::token::now()
            .ok_or_else(|| error("the clock is before 1970"))?
            .saturating_add(12 * 3600);
        let header = B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = B64.encode(
            serde_json::json!({ "aud": origin, "exp": expires, "sub": self.subject }).to_string(),
        );
        let signing_input = format!("{header}.{claims}");
        let signature: Signature = self.signing_key()?.sign(signing_input.as_bytes());
        let jwt = format!("{signing_input}.{}", B64.encode(signature.to_bytes()));
        Ok(format!("vapid t={jwt}, k={}", self.public_key()?))
    }

    /// The request that delivers `payload` to `subscription`, valid for
    /// `ttl` seconds.
    ///
    /// # Errors
    ///
    /// The subscription or key is malformed, or the endpoint is not an
    /// `https` URL on one of this identity's hosts.
    pub fn request(
        &self,
        subscription: &Subscription,
        payload: &[u8],
        ttl: u32,
    ) -> Result<HttpRequest, PushError> {
        let authorization = self.authorization(&subscription.endpoint)?;
        let ua_public = B64
            .decode(subscription.keys.p256dh.trim_end_matches('='))
            .map_err(|_| error("p256dh"))?;
        let auth =
            B64.decode(subscription.keys.auth.trim_end_matches('=')).map_err(|_| error("auth"))?;
        let ephemeral =
            SecretKey::from_slice(&random::<32>()?).map_err(|_| error("an ephemeral key"))?;
        let body = encrypt_with(payload, &ua_public, &auth, &ephemeral, random::<16>()?)?;
        Ok(post(subscription.endpoint.clone())
            .header("authorization", authorization)
            .and_then(|request| request.header("content-encoding", "aes128gcm"))
            .and_then(|request| request.header("content-type", "application/octet-stream"))
            .and_then(|request| request.header("ttl", ttl.to_string()))
            .map_err(|failure| error(failure.to_string()))?
            .body(body))
    }

    /// Sends `payload` to `subscription`. A `404` or `410` means the
    /// subscription is gone: delete it.
    ///
    /// # Errors
    ///
    /// The request could not be built or sent.
    pub async fn send(
        &self,
        http: &dyn HttpService,
        subscription: &Subscription,
        payload: &[u8],
    ) -> Result<HttpResponse, PushError> {
        let request = self.request(subscription, payload, 24 * 3600)?;
        http.execute(request).await.map_err(|failure: ServiceError| error(failure.to_string()))
    }
}

/// A Windows Push Notification Services request: a raw notification to
/// `channel_uri`, authorized by the access token WNS issued the app.
///
/// The channel URI comes from the client, so it must be an `https` URL
/// under `notify.windows.com`: anywhere else, the token would let its
/// holder push to every user of the app.
///
/// # Errors
///
/// The channel is not an `https` URL on a WNS host, or the access token
/// holds a line break or another control character.
pub fn wns_request(
    channel_uri: &str,
    access_token: &Secret<String>,
    payload: &[u8],
) -> Result<HttpRequest, PushError> {
    admitted_origin(channel_uri, &WNS_HOSTS)?;
    Ok(post(channel_uri)
        .header("authorization", format!("Bearer {}", access_token.expose()))
        .and_then(|request| request.header("x-wns-type", "wns/raw"))
        .and_then(|request| request.header("content-type", "application/octet-stream"))
        .map_err(|failure| error(failure.to_string()))?
        .body(payload.to_vec()))
}

/// An Apple Push Notification service request (HTTP/2) to `device_token`
/// for the app `topic`, authorized by a provider token (ES256 JWT).
///
/// # Errors
///
/// The device token is not hexadecimal, or the provider token or the topic
/// holds a line break or another control character.
pub fn apns_request(
    device_token: &str,
    topic: &str,
    provider_token: &Secret<String>,
    alert: &str,
) -> Result<HttpRequest, PushError> {
    if !segment(device_token, |byte| byte.is_ascii_hexdigit()) {
        return Err(error("the APNs device token is not hexadecimal"));
    }
    let body = serde_json::json!({ "aps": { "alert": alert } }).to_string();
    Ok(post(format!("https://api.push.apple.com/3/device/{device_token}"))
        .header("authorization", format!("bearer {}", provider_token.expose()))
        .and_then(|request| request.header("apns-topic", topic))
        .and_then(|request| request.header("apns-push-type", "alert"))
        .and_then(|request| request.header("content-type", "application/json"))
        .map_err(|failure| error(failure.to_string()))?
        .body(body.into_bytes()))
}

/// A Firebase Cloud Messaging (HTTP v1) request for `project` to a
/// registration `token`.
///
/// # Errors
///
/// The project is not a Google Cloud project ID (lowercase letters,
/// digits, `-`, and a domain-scoped one's `.` and `:`), or the access token
/// holds a line break or another control character.
pub fn fcm_request(
    project: &str,
    token: &str,
    access_token: &Secret<String>,
    title: &str,
    body: &str,
) -> Result<HttpRequest, PushError> {
    let project_byte = |byte: u8| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.' | b':')
    };
    if !segment(project, project_byte) {
        return Err(error("the FCM project is not a project ID"));
    }
    let message = serde_json::json!({ "message": { "token": token, "notification": { "title": title, "body": body } } });
    Ok(post(format!("https://fcm.googleapis.com/v1/projects/{project}/messages:send"))
        .header("authorization", format!("Bearer {}", access_token.expose()))
        .and_then(|request| request.header("content-type", "application/json"))
        .map_err(|failure| error(failure.to_string()))?
        .body(message.to_string().into_bytes()))
}

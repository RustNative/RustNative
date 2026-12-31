//! Authentication and authorization (`PLAN.md` Milestone 49): sessions,
//! tokens, passkeys, federation, and policies checked before handlers.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::Duration;

use base64::Engine;
use bytes::Bytes;
use http::{HeaderValue, Request, StatusCode};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{DerSignature, SigningKey};
use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError};
use rustnative_server::auth::oauth::{Callback, OAuthClient, OAuthError, Tokens};
use rustnative_server::auth::passkey::{Assertion, Credential, PasskeyError, Passkeys};
use rustnative_server::auth::password::{self, PasswordError};
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::auth::token::TokenSigner;
use rustnative_server::auth::{Authentication, PRINCIPAL_KEY, Policy, Principal};
use rustnative_server::config::Secret;
use rustnative_server::{AppService, RequestContext, ServerApp, ServerError, get, post};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct User {
    name: String,
    admin: bool,
}

struct Admins;

impl Policy<User> for Admins {
    const NAME: &'static str = "admins";
    fn allows(user: &User, _: &RequestContext) -> Result<bool, ServerError> {
        Ok(user.admin)
    }
}

async fn sign_in(session: Session) -> &'static str {
    session.set(PRINCIPAL_KEY, &User { name: "Ada".into(), admin: false });
    "signed in"
}

async fn me(Principal(user): Principal<User>) -> String {
    user.name
}

async fn admin() -> &'static str {
    "the admin page"
}

fn service(signer: TokenSigner) -> AppService {
    let (before, after) =
        Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).middleware();
    ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<User>::sessions().tokens(signer).middleware())
        .route("/sign-in", post(sign_in).csrf_exempt().public())
        .route("/me", get(me).signed_in::<User>())
        .route("/admin", get(admin).authorized::<User, Admins>())
        .into_service()
}

fn signer() -> TokenSigner {
    TokenSigner::new(Secret::new([9; 32]))
}

async fn get_with(
    service: &AppService,
    uri: &str,
    header: Option<(&str, String)>,
) -> http::Response<Bytes> {
    let mut request = Request::get(uri);
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    service.handle(request.body(Bytes::new()).unwrap(), None).await
}

#[tokio::test]
async fn a_session_signs_in_and_policies_guard_routes() {
    let service = service(signer());
    assert_eq!(get_with(&service, "/me", None).await.status(), StatusCode::UNAUTHORIZED);

    let signed_in =
        service.handle(Request::post("/sign-in").body(Bytes::new()).unwrap(), None).await;
    let cookie = signed_in
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|value| value.starts_with("__Host-session="))
        .unwrap()
        .to_owned();
    assert!(cookie.contains("HttpOnly") && cookie.contains("Secure"), "{cookie}");
    let session = cookie.split(';').next().unwrap().to_owned();
    assert!(!session.contains("Ada"), "the session is encrypted");

    let me = get_with(&service, "/me", Some(("cookie", session.clone()))).await;
    assert_eq!(me.body(), "Ada");
    let forbidden = get_with(&service, "/admin", Some(("cookie", session.clone()))).await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN, "signed in, but the policy refuses");

    let mut tampered = session.into_bytes();
    let last = tampered.len() - 2;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();
    assert_eq!(
        get_with(&service, "/me", Some(("cookie", tampered))).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

/// A person whose type is read from JSON and never written.
#[derive(Clone, Deserialize)]
struct ReadOnly {
    #[expect(dead_code, reason = "read from the token, to tell two people apart")]
    name: String,
}

impl Serialize for ReadOnly {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("never written"))
    }
}

// L7-F7: the service worker goes by it: whoever signs in or out by a server
// call is known, or gone, before they load a page.
#[tokio::test]
async fn the_answer_of_a_call_names_who_is_there_after_it() {
    async fn come(session: Session) -> &'static str {
        session.set(PRINCIPAL_KEY, &"ada");
        "in"
    }
    async fn leave(session: Session) -> &'static str {
        session.clear();
        "out"
    }
    async fn stay() -> &'static str {
        "here"
    }
    let (before, after) =
        Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).middleware();
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .route("/come", post(come).csrf_exempt().public())
        .route("/leave", post(leave).csrf_exempt().public())
        .route("/stay", post(stay).csrf_exempt().public())
        .into_service();
    let ask = async |path: &str, cookie: &str| {
        let request = Request::post(path).header("cookie", cookie).body(Bytes::new()).unwrap();
        let answer = service.handle(request, None).await;
        let cookie = answer.headers().get("set-cookie").and_then(|it| it.to_str().ok());
        let cookie = cookie.and_then(|it| it.split(';').next()).unwrap_or_default().to_owned();
        (answer.headers()["x-rn-owner"].clone(), cookie)
    };
    let (came, cookie) = ask("/come", "").await;
    assert_eq!(came, ask("/stay", &cookie).await.0, "signed in");
    let (left, _) = ask("/leave", &cookie).await;
    assert_eq!(left, ask("/stay", "").await.0, "signed out");
    assert_ne!(came, left);
}

// L8-F7 (sibling): both had the owner of everyone signed out, so a write one
// of them queued was run as the other.
#[tokio::test]
async fn people_whose_principal_does_not_serialize_have_an_owner_each() {
    let (before, after) =
        Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).middleware();
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<ReadOnly>::sessions().tokens(signer()).middleware())
        .route("/write", post(admin).csrf_exempt().signed_in::<ReadOnly>())
        .into_service();
    // A write's answer names its owner; a page that may be shared does not.
    let write = |name: &str, minutes: u64, owner: Option<HeaderValue>| {
        let lifetime = Duration::from_secs(60 * minutes);
        let token = signer().issue(format!(r#"{{"name":"{name}"}}"#), lifetime);
        let mut request =
            Request::post("/write").header("authorization", format!("Bearer {token}"));
        if let Some(owner) = owner {
            request = request.header("x-rn-owner", owner);
        }
        service.handle(request.body(Bytes::new()).unwrap(), None)
    };
    let mut owners = Vec::new();
    for (name, minutes) in [("Ada", 1), ("Bob", 1), ("Ada", 2)] {
        let answer = write(name, minutes, None).await;
        assert_eq!(answer.status(), StatusCode::OK);
        owners.push(answer.headers()["x-rn-owner"].clone());
    }
    assert_ne!(owners[0], owners[1]);
    assert_eq!(owners[0], owners[2], "the same after her token was renewed");
    // It reaches queues and pages: a keyed digest, not who she is.
    let ada = owners[0].to_str().unwrap();
    assert!(ada.len() == 32 && ada.bytes().all(|byte| byte.is_ascii_hexdigit()), "{ada}");

    // What Ada queued runs for her, and not for Bob.
    for (name, status) in [("Bob", StatusCode::FORBIDDEN), ("Ada", StatusCode::OK)] {
        let answer = write(name, 1, Some(owners[0].clone())).await;
        assert_eq!(answer.status(), status, "{name}");
    }
}

#[tokio::test]
async fn bearer_tokens_carry_a_principal() {
    let signer = signer();
    let admin = serde_json::to_string(&User { name: "Grace".into(), admin: true }).unwrap();
    let token = signer.issue(admin, Duration::from_secs(60));
    let service = service(signer.clone());
    let response =
        get_with(&service, "/admin", Some(("authorization", format!("Bearer {token}")))).await;
    assert_eq!(response.body(), "the admin page");

    let forged = format!("{token}x");
    let response =
        get_with(&service, "/admin", Some(("authorization", format!("Bearer {forged}")))).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(signer.verify(&signer.issue("x", Duration::ZERO)).is_none(), "an expired token");
}

#[test]
fn the_route_listing_names_each_routes_access() {
    let (before, _) = Sessions::new(&Secret::new([1; 32]), Duration::from_secs(60)).middleware();
    let app = ServerApp::new()
        .before(before)
        .route("/me", get(me).signed_in::<User>())
        .route("/admin", get(admin).authorized::<User, Admins>());
    let access: Vec<_> = app.routes().into_iter().map(|route| route.access).collect();
    assert_eq!(access, ["signed in", "admins"]);
}

fn session_service(sessions: Sessions) -> AppService {
    let (before, after) = sessions.middleware();
    ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<User>::sessions().middleware())
        .route("/sign-in", post(sign_in).csrf_exempt().public())
        .route("/me", get(me).signed_in::<User>())
        .into_service()
}

fn session_cookie(response: &http::Response<Bytes>) -> Option<String> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|value| value.starts_with("__Host-session="))
        .map(|value| value.split(';').next().unwrap().to_owned())
}

#[tokio::test]
async fn a_rotated_key_keeps_sessions_and_reseals_them() {
    let old = Sessions::new(&Secret::new([1; 32]), Duration::from_secs(3600));
    let signed_in = session_service(old)
        .handle(Request::post("/sign-in").body(Bytes::new()).unwrap(), None)
        .await;
    let cookie = session_cookie(&signed_in).unwrap();

    let rotated = Sessions::new(&Secret::new([2; 32]), Duration::from_secs(3600))
        .with_previous_keys(&[Secret::new([1; 32])]);
    let service = session_service(rotated);
    let answered = get_with(&service, "/me", Some(("cookie", cookie.clone()))).await;
    assert_eq!(answered.status(), StatusCode::OK, "the old key's session still opens");
    let resealed = session_cookie(&answered).expect("resealed with the current key");
    assert_ne!(resealed, cookie);

    let without_old =
        session_service(Sessions::new(&Secret::new([2; 32]), Duration::from_secs(3600)));
    assert_eq!(
        get_with(&without_old, "/me", Some(("cookie", cookie))).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get_with(&without_old, "/me", Some(("cookie", resealed))).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_revoked_session_opens_as_none() {
    let revoked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let check = revoked.clone();
    let sessions = Sessions::new(&Secret::new([3; 32]), Duration::from_secs(3600)).with_revocation(
        std::sync::Arc::new(move |info| Ok(check.lock().unwrap().contains(&info.id))),
    );
    let service = session_service(sessions);
    let signed_in =
        service.handle(Request::post("/sign-in").body(Bytes::new()).unwrap(), None).await;
    let cookie = session_cookie(&signed_in).unwrap();
    assert_eq!(
        get_with(&service, "/me", Some(("cookie", cookie.clone()))).await.status(),
        StatusCode::OK
    );

    // Revoke every session there is: the record names ids, which only the
    // server could learn from a cookie it opened.
    let id = {
        let probe = Sessions::new(&Secret::new([3; 32]), Duration::from_secs(3600))
            .with_revocation(std::sync::Arc::new({
                let revoked = revoked.clone();
                move |info| {
                    revoked.lock().unwrap().push(info.id.clone());
                    Ok(false)
                }
            }));
        let _ = get_with(&session_service(probe), "/me", Some(("cookie", cookie.clone()))).await;
        revoked.lock().unwrap().last().cloned().unwrap()
    };
    assert_ne!(id, "");
    assert_eq!(
        get_with(&service, "/me", Some(("cookie", cookie))).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

// --- Passwords -----------------------------------------------------------

#[test]
fn only_the_password_that_was_hashed_is_taken_and_no_damaged_hash() {
    let stored = password::hash("correct horse").unwrap();
    assert!(password::verify("correct horse", &stored));
    for wrong in ["", "correct hors", "correct horse ", "Correct horse"] {
        assert!(!password::verify(wrong, &stored), "{wrong:?}");
    }
    let (head, hash) = stored.rsplit_once('$').unwrap();
    let (first, rest) = hash.split_at(1);
    let (cut, _) = hash.split_at(hash.len() - 2);
    let other = if first == "A" { "B" } else { "A" };
    for damaged in [
        String::new(),
        "correct horse".to_owned(),
        head.to_owned(),
        format!("{head}$"),
        format!("{head}${cut}"),
        format!("{head}${other}{rest}"),
        stored.replace("$argon2id$", "$argon2i$"),
        stored.replace("$argon2id$", "$plain$"),
    ] {
        assert!(!password::verify("correct horse", &damaged), "{damaged}");
    }
}

// What an operator reads in the log.
#[test]
fn a_password_that_could_not_be_hashed_says_why() {
    let why = || rustnative_core::AppError::from("the system has no randomness");
    for error in [PasswordError::NoRandomness(why()), PasswordError::Unusable(why())] {
        assert_eq!(error.to_string(), "the system has no randomness");
        let source = std::error::Error::source(&error).unwrap();
        assert_eq!(source.to_string(), "the system has no randomness");
    }
}

// --- Passkeys ------------------------------------------------------------

fn cbor_head(major: u8, value: usize) -> Vec<u8> {
    let value = u16::try_from(value).unwrap();
    if value < 24 {
        vec![(major << 5) | u8::try_from(value).unwrap()]
    } else if value < 256 {
        vec![(major << 5) | 0x18, u8::try_from(value).unwrap()]
    } else {
        let [high, low] = value.to_be_bytes();
        vec![(major << 5) | 0x19, high, low]
    }
}

fn cbor_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = cbor_head(2, bytes.len());
    out.extend_from_slice(bytes);
    out
}

fn cbor_text(text: &str) -> Vec<u8> {
    let mut out = cbor_head(3, text.len());
    out.extend_from_slice(text.as_bytes());
    out
}

fn cbor_int(value: i64) -> Vec<u8> {
    if value >= 0 {
        cbor_head(0, usize::try_from(value).unwrap())
    } else {
        cbor_head(1, usize::try_from(-1 - value).unwrap())
    }
}

fn client_data(kind: &str, challenge: &str) -> Vec<u8> {
    format!(r#"{{"type":"{kind}","challenge":"{challenge}","origin":"https://example.com"}}"#)
        .into_bytes()
}

fn auth_data(flags: u8, count: u32) -> Vec<u8> {
    let mut data = Sha256::digest(b"example.com").to_vec();
    data.push(flags);
    data.extend_from_slice(&count.to_be_bytes());
    data
}

/// An attestation (`none`) of the credential `cred`, whose COSE key says
/// `algorithm` of its P-256 `point`: kty, alg, and crv.
fn attestation(algorithm: [i64; 3], point: &p256::Sec1Point) -> Vec<u8> {
    // Flags: present, verified, attested.
    attested(&registration(0x45, b"cred", algorithm, point))
}

/// The authenticator's data for the new credential `id`.
fn registration(flags: u8, id: &[u8], algorithm: [i64; 3], point: &p256::Sec1Point) -> Vec<u8> {
    let mut registration = auth_data(flags, 0);
    registration.extend_from_slice(&[0; 16]); // AAGUID
    registration.extend_from_slice(&u16::try_from(id.len()).unwrap().to_be_bytes());
    registration.extend_from_slice(id);
    let mut cose = cbor_head(5, 5);
    for (label, value) in [1, 3, -1].into_iter().zip(algorithm) {
        cose.extend(cbor_int(label));
        cose.extend(cbor_int(value));
    }
    cose.extend(cbor_int(-2));
    cose.extend(cbor_bytes(point.x().unwrap()));
    cose.extend(cbor_int(-3));
    cose.extend(cbor_bytes(point.y().unwrap()));
    registration.extend(cose);
    registration
}

/// The attestation (`none`) of what the authenticator says.
fn attested(registration: &[u8]) -> Vec<u8> {
    let mut attestation = cbor_head(5, 3);
    attestation.extend(cbor_text("fmt"));
    attestation.extend(cbor_text("none"));
    attestation.extend(cbor_text("attStmt"));
    attestation.extend(cbor_head(5, 0));
    attestation.extend(cbor_text("authData"));
    attestation.extend(cbor_bytes(registration));
    attestation
}

// L9-F13 (sibling): the key type and curve a credential says were not read.
#[test]
fn a_passkey_key_that_is_not_es256_on_p256_is_refused() {
    let key = SigningKey::from_slice(&[3; 32]).unwrap();
    let point = key.verifying_key().to_sec1_point(false);
    let passkeys = Passkeys::new("example.com", "https://example.com");
    let register = |algorithm| {
        let session = Session::default();
        let challenge = passkeys.start_registration(&session, b"ada").unwrap();
        let client = client_data("webauthn.create", &challenge);
        passkeys.register(&session, b"ada", &client, &attestation(algorithm, &point)).is_ok()
    };
    assert!(register([2, -7, 1]));
    for (what, algorithm) in
        [("kty", [1, -7, 1]), ("alg", [2, -257, 1]), ("crv P-384", [2, -7, 2]), ("crv", [2, -7, 8])]
    {
        assert!(!register(algorithm), "{what}");
    }
}

#[test]
fn a_registration_without_a_whole_credential_is_refused() {
    let key = SigningKey::from_slice(&[3; 32]).unwrap();
    let point = key.verifying_key().to_sec1_point(false);
    let passkeys = Passkeys::new("example.com", "https://example.com");
    let with = |flags, id: &[u8]| registration(flags, id, [2, -7, 1], &point);
    let register = |registration: &[u8]| {
        let session = Session::default();
        let challenge = passkeys.start_registration(&session, b"ada").unwrap();
        let client = client_data("webauthn.create", &challenge);
        passkeys.register(&session, b"ada", &client, &attested(registration))
    };
    let whole = with(0x45, b"cred");
    let refused: [(&str, &[u8], &'static str); 6] = [
        ("nobody was there", &with(0x44, b"cred"), "user not present"),
        ("it says that there is none", &with(0x05, b"cred"), "no credential"),
        ("cut in the length of its id", &whole[..54], "no credential"),
        ("cut in its id", &whole[..58], "credential id"),
        ("cut before its key", &with(0x45, b"")[..55], "public key"),
        ("an id longer than the standard has", &with(0x45, &[7; 1024]), "credential id"),
    ];
    for (what, registration, why) in refused {
        assert_eq!(register(registration), Err(PasskeyError::Refused(why)), "{what}");
    }
    assert_eq!(register(&with(0x45, &[7; 1023])).unwrap().id, [7; 1023], "the longest");
}

// L9-F13: a challenge another server issued fails as a replay does; the
// message says what to set up.
#[test]
fn an_unknown_challenge_s_refusal_names_the_shared_store() {
    let passkeys = Passkeys::new("example.com", "https://example.com");
    let session = Session::default();
    let elsewhere = Passkeys::new("example.com", "https://example.com")
        .start_registration(&session, b"ada")
        .unwrap();
    let key = SigningKey::from_slice(&[3; 32]).unwrap();
    let point = key.verifying_key().to_sec1_point(false);
    let client = client_data("webauthn.create", &elsewhere);
    let refused =
        passkeys.register(&session, b"ada", &client, &attestation([2, -7, 1], &point)).unwrap_err();
    assert!(refused.to_string().contains("ChallengeStore"), "{refused}");
}

/// What an authenticator holding `key` answers `challenge` with.
struct Signed {
    client: Vec<u8>,
    data: Vec<u8>,
    signature: Vec<u8>,
}

impl Signed {
    fn new(key: &SigningKey, flags: u8, count: u32, client: Vec<u8>) -> Self {
        Self::of(key, auth_data(flags, count), client)
    }

    fn of(key: &SigningKey, data: Vec<u8>, client: Vec<u8>) -> Self {
        let mut signed = data.clone();
        signed.extend_from_slice(&Sha256::digest(&client));
        let signature: DerSignature = key.sign(&signed);
        Self { client, data, signature: signature.as_bytes().to_vec() }
    }

    fn assertion<'a>(&'a self, user_handle: Option<&'a [u8]>) -> Assertion<'a> {
        Assertion {
            client_data: &self.client,
            auth_data: &self.data,
            signature: &self.signature,
            user_handle,
        }
    }
}

fn credential(key: &SigningKey) -> Credential {
    let point = key.verifying_key().to_sec1_point(false);
    Credential { id: b"synced".to_vec(), public_key: point.as_bytes().to_vec(), sign_count: 0 }
}

#[test]
fn a_passkey_registers_then_signs_in_once_per_counter() {
    let key = SigningKey::from_slice(&[3; 32]).unwrap();
    let point = key.verifying_key().to_sec1_point(false);
    let passkeys = Passkeys::new("example.com", "https://example.com");
    let session = Session::default();

    // Registration: authData with the attested credential and its COSE key.
    let attestation = attestation([2, -7, 1], &point);
    let challenge = passkeys.start_registration(&session, b"ada").unwrap();
    let client = client_data("webauthn.create", &challenge);
    let mut credential = passkeys.register(&session, b"ada", &client, &attestation).unwrap();
    assert_eq!(credential.id, b"cred");
    passkeys.start_registration(&session, b"ada").unwrap();
    let other = client_data("webauthn.create", "other");
    assert_eq!(
        passkeys.register(&session, b"ada", &other, &attestation),
        Err(PasskeyError::Refused("challenge"))
    );

    let mut sign_in = |flags: u8, count: u32, spoil: bool| {
        let challenge = passkeys.start_sign_in(&session, Some(b"ada")).unwrap();
        let client = client_data("webauthn.get", &challenge);
        let mut signed = Signed::new(&key, flags, count, client);
        if spoil {
            *signed.signature.last_mut().unwrap() ^= 1;
        }
        passkeys
            .verify(&session, b"ada", &mut credential, &signed.assertion(None))
            .map(|()| credential.sign_count)
    };
    assert_eq!(sign_in(0x05, 1, false), Ok(1));
    assert_eq!(
        sign_in(0x05, 1, false),
        Err(PasskeyError::Refused("counter went backwards: a cloned authenticator"))
    );
    assert_eq!(sign_in(0x05, 2, true), Err(PasskeyError::Refused("signature")));
    assert_eq!(sign_in(0x01, 3, false), Err(PasskeyError::Refused("user not verified")));
    assert_eq!(sign_in(0x04, 3, false), Err(PasskeyError::Refused("user not present")));
    // Backed up without being eligible to be: no authenticator says so.
    assert_eq!(
        sign_in(0x15, 4, false),
        Err(PasskeyError::Refused("backed up, but not eligible to be"))
    );
    assert_eq!(sign_in(0x1d, 5, false), Ok(5), "a synced passkey");
    assert_eq!(
        sign_in(0x1d, 0, false),
        Err(PasskeyError::Refused("counter went backwards: a cloned authenticator")),
        "one that counted does not stop"
    );
}

/// Answers a ceremony, a registration if `new`, with what is wrong in one thing
/// alone and signed as it is, so that nothing else refuses what another site had
/// its visitor sign.
fn answer_for_another_site_or_use(new: bool) {
    let key = SigningKey::from_slice(&[5; 32]).unwrap();
    let point = key.verifying_key().to_sec1_point(false);
    let passkeys = Passkeys::new("example.com", "https://example.com");
    let answer = |kind: &str, origin: &str, site: &str, length: usize| {
        let session = Session::default();
        let challenge = if new {
            passkeys.start_registration(&session, b"ada").unwrap()
        } else {
            passkeys.start_sign_in(&session, Some(b"ada")).unwrap()
        };
        let client =
            format!(r#"{{"type":"{kind}","challenge":"{challenge}","origin":"{origin}"}}"#)
                .into_bytes();
        let mut data =
            if new { registration(0x45, b"cred", [2, -7, 1], &point) } else { auth_data(0x05, 1) };
        data.splice(..32, Sha256::digest(site.as_bytes()));
        data.truncate(length);
        if new {
            return passkeys.register(&session, b"ada", &client, &attested(&data)).map(drop);
        }
        let signed = Signed::of(&key, data, client);
        passkeys.verify(&session, b"ada", &mut credential(&key), &signed.assertion(None))
    };
    let (kind, other) =
        if new { ("webauthn.create", "webauthn.get") } else { ("webauthn.get", "webauthn.create") };
    let (origin, site, whole) = ("https://example.com", "example.com", usize::MAX);
    assert_eq!(answer(kind, origin, site, whole), Ok(()));
    for (kind, origin, site, length, why) in [
        (other, origin, site, whole, "wrong ceremony"),
        ("payment.get", origin, site, whole, "wrong ceremony"),
        (kind, "https://evil.example", site, whole, "origin"),
        (kind, "http://example.com", site, whole, "origin"),
        (kind, "https://example.com:8443", site, whole, "origin"),
        (kind, "https://example.com.evil.example", site, whole, "origin"),
        (kind, origin, "evil.example", whole, "relying party"),
        (kind, origin, "login.example.com", whole, "relying party"),
        (kind, origin, site, 36, "authenticator data"),
    ] {
        let answered = answer(kind, origin, site, length);
        assert_eq!(answered, Err(PasskeyError::Refused(why)), "{kind}, {origin}, {site}");
    }
}

#[test]
fn a_new_passkey_for_another_site_or_another_use_is_refused() {
    answer_for_another_site_or_use(true);
}

#[test]
fn a_sign_in_for_another_site_or_another_use_is_refused() {
    answer_for_another_site_or_use(false);
}

#[test]
fn a_synced_passkey_s_assertion_cannot_be_replayed() {
    // A synced passkey reports a zero counter every time, so only the
    // server's record of issued challenges stops a replay — however the
    // client kept its session.
    let key = SigningKey::from_slice(&[5; 32]).unwrap();
    let passkeys = Passkeys::new("example.com", "https://example.com");
    let mut credential = credential(&key);
    let session = Session::default();
    let challenge = passkeys.start_sign_in(&session, None).unwrap();
    // The cookie from before the sign-in, sent again after it.
    let kept: serde_json::Value = session.get("passkey").unwrap();
    let signed = Signed::new(&key, 0x05, 0, client_data("webauthn.get", &challenge));
    let assertion = signed.assertion(Some(b"ada"));
    passkeys.verify(&session, b"ada", &mut credential, &assertion).unwrap();
    assert!(session.get::<serde_json::Value>("passkey").is_none(), "used once in the session");
    session.set("passkey", &kept);
    let replayed = passkeys.verify(&session, b"ada", &mut credential, &assertion).unwrap_err();
    assert!(replayed.to_string().contains("already used"), "{replayed}");
    let never = passkeys.verify(&Session::default(), b"ada", &mut credential, &assertion);
    assert_eq!(never, Err(PasskeyError::Refused("no ceremony was started in this session")));
}

/// Starts a ceremony, and returns its challenge.
type Start = fn(&Passkeys, &Session) -> String;

/// What is asked, how it starts, whose the passkey is, the handle sent, and
/// the answer.
type Ceremony<'a> = (&'a str, Start, &'a [u8], Option<&'a [u8]>, Result<(), PasskeyError>);

// L9-F13: a challenge was good for any browser, ceremony, and person.
#[test]
fn a_passkey_challenge_is_for_one_session_one_ceremony_and_one_person() {
    let key = SigningKey::from_slice(&[5; 32]).unwrap();
    let passkeys = Passkeys::new("example.com", "https://example.com");
    let point = key.verifying_key().to_sec1_point(false);
    let attestation = attestation([2, -7, 1], &point);
    let register: Start = |passkeys, session| passkeys.start_registration(session, b"ada").unwrap();
    let ada: Start = |passkeys, session| passkeys.start_sign_in(session, Some(b"ada")).unwrap();
    let anyone: Start = |passkeys, session| passkeys.start_sign_in(session, None).unwrap();
    let someone_elses = Err(PasskeyError::Refused("the credential is someone else's"));
    let cases: [Ceremony<'_>; 8] = [
        ("as asked", ada, b"ada", None, Ok(())),
        ("named by the authenticator", anyone, b"ada", Some(b"ada"), Ok(())),
        ("both", ada, b"ada", Some(b"ada"), Ok(())),
        (
            "issued to register",
            register,
            b"ada",
            None,
            Err(PasskeyError::Refused("the challenge was issued for another ceremony")),
        ),
        ("another's passkey", ada, b"grace", None, someone_elses.clone()),
        ("another's handle", ada, b"ada", Some(b"grace"), someone_elses.clone()),
        ("an owner nobody named", anyone, b"ada", Some(b"grace"), someone_elses),
        (
            "nobody",
            anyone,
            b"ada",
            None,
            Err(PasskeyError::Refused("nothing says who is signing in")),
        ),
    ];
    for (what, start, owner, handle, expected) in cases {
        let session = Session::default();
        let challenge = start(&passkeys, &session);
        let signed = Signed::new(&key, 0x05, 0, client_data("webauthn.get", &challenge));
        let verified =
            passkeys.verify(&session, owner, &mut credential(&key), &signed.assertion(handle));
        assert_eq!(verified, expected, "{what}");
    }
    // Registration, the same way round.
    let cases: [(&str, Start, &[u8], &'static str); 2] = [
        ("someone else", register, b"grace", "the registration was started for someone else"),
        ("issued to sign in", ada, b"ada", "the challenge was issued for another ceremony"),
    ];
    for (what, start, user, expected) in cases {
        let session = Session::default();
        let client = client_data("webauthn.create", &start(&passkeys, &session));
        assert_eq!(
            passkeys.register(&session, user, &client, &attestation),
            Err(PasskeyError::Refused(expected)),
            "{what}"
        );
    }
    // In a frame of another site.
    let session = Session::default();
    let challenge = ada(&passkeys, &session);
    let framed = format!(
        r#"{{"type":"webauthn.get","challenge":"{challenge}","origin":"https://example.com","crossOrigin":true}}"#
    );
    let signed = Signed::new(&key, 0x05, 0, framed.into_bytes());
    let verified =
        passkeys.verify(&session, b"ada", &mut credential(&key), &signed.assertion(None));
    assert_eq!(verified, Err(PasskeyError::Refused("origin")));
}

// L9-F5: whichever answer comes last, a signed-out session stays signed
// out, through the whole service.
#[tokio::test]
async fn an_answer_that_was_under_way_does_not_undo_a_sign_out() {
    let (started, release) = (
        std::sync::Arc::new(tokio::sync::Notify::new()),
        std::sync::Arc::new(tokio::sync::Notify::new()),
    );
    let (begun, go) = (started.clone(), release.clone());
    let (before, after) =
        Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).middleware();
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<User>::sessions().middleware())
        .route("/sign-in", post(sign_in).csrf_exempt().public())
        .route("/me", get(me).signed_in::<User>())
        .route(
            "/sign-out",
            get(|session: Session| async move {
                session.clear();
                "signed out"
            })
            .public(),
        )
        .route(
            "/slow",
            get(move |session: Session| {
                let (begun, go) = (begun.clone(), go.clone());
                async move {
                    begun.notify_one();
                    go.notified().await;
                    session.set("theme", &"dark");
                    "kept"
                }
            })
            .public(),
        )
        .into_service();
    let signed_in =
        service.handle(Request::post("/sign-in").body(Bytes::new()).unwrap(), None).await;
    let cookie = session_cookie(&signed_in).unwrap();
    let slow = {
        let (service, cookie) = (service.clone(), cookie.clone());
        tokio::spawn(async move { get_with(&service, "/slow", Some(("cookie", cookie))).await })
    };
    started.notified().await;
    let out = get_with(&service, "/sign-out", Some(("cookie", cookie.clone()))).await;
    assert_eq!(session_cookie(&out).as_deref(), Some("__Host-session="));
    release.notify_one();
    let late = slow.await.unwrap();
    assert_eq!(late.status(), StatusCode::OK);
    assert_eq!(session_cookie(&late), None, "it sets no session cookie");
    let copied = get_with(&service, "/me", Some(("cookie", cookie))).await;
    assert_eq!(copied.status(), StatusCode::UNAUTHORIZED, "a copy of the old cookie");
}

// --- Federation -------------------------------------------------------------

/// A provider that answers with `answer`, and keeps what it was sent.
struct Provider {
    status: u16,
    answer: serde_json::Value,
    asked: std::sync::Mutex<Vec<String>>,
}

/// The longest token answer a client takes, in bytes.
const LONGEST_ANSWER: usize = 256 * 1024;

impl Provider {
    fn new(status: u16, answer: serde_json::Value) -> Self {
        Self { status, answer, asked: std::sync::Mutex::default() }
    }
}

#[async_trait::async_trait]
impl HttpService for Provider {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        assert_eq!(request.response_limit(), LONGEST_ANSWER);
        let body = String::from_utf8(request.body_bytes().to_vec()).unwrap();
        self.asked.lock().unwrap().push(body);
        Ok(HttpResponse::new(self.status, Vec::new(), self.answer.to_string().into_bytes()))
    }
}

fn client() -> OAuthClient {
    OAuthClient {
        authorize_url: "https://id.example.com/authorize?tenant=a".into(),
        token_url: "https://id.example.com/token".into(),
        client_id: "app".into(),
        redirect_uri: "https://example.com/callback".into(),
        scopes: vec!["openid".into(), "email".into()],
        issuer: Some("https://id.example.com".into()),
        sends_iss: false,
    }
}

/// A sign-in `client` started: the browser's session, and where it went.
fn started(client: &OAuthClient) -> (Session, String) {
    let session = Session::default();
    let url = client.start(&session).unwrap();
    (session, url)
}

/// `name`'s value in the query of `url`.
fn parameter(url: &str, name: &str) -> Option<String> {
    let (_, query) = url.split_once('?').unwrap();
    let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    let found = pairs.find(|(key, _)| *key == name).map(|(_, value)| value.to_owned());
    assert!(pairs.all(|(key, _)| key != name), "{name} is given once");
    found
}

fn callback(state: Option<String>) -> Callback {
    Callback { code: Some("the code&x=1".into()), state, ..Callback::default() }
}

#[test]
fn a_printed_callback_or_relying_party_says_whose_it_is_and_no_secret() {
    let callback = Callback {
        iss: Some("https://id.example.com".into()),
        error: Some("access_denied".into()),
        ..callback(Some("the state".into()))
    };
    let printed = format!("{callback:?}");
    assert!(printed.contains("id.example.com") && printed.contains("access_denied"), "{printed}");
    assert!(!printed.contains("the state") && !printed.contains("the code"), "{printed}");
    let printed = format!("{:?}", Passkeys::new("example.com", "https://login.example.com"));
    assert!(printed.contains("\"example.com\"") && printed.contains("login."), "{printed}");
}

fn identity_token(nonce: &str) -> String {
    let part = |json: serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.to_string())
    };
    format!(
        "{}.{}.c2ln",
        part(serde_json::json!({ "alg": "RS256" })),
        part(serde_json::json!({
            "iss": "https://id.example.com", "aud": "app", "sub": "ada-1",
            // 2001 to 2100: this test is not about the time.
            "iat": 1_000_000_000, "exp": 4_102_444_800_u64, "nonce": nonce,
        }))
    )
}

fn answer(id_token: &str) -> serde_json::Value {
    serde_json::json!({
        "access_token": "at", "token_type": "Bearer", "refresh_token": "rt", "id_token": id_token,
    })
}

// L9-F22
#[tokio::test]
async fn federation_uses_pkce_and_checks_the_state() {
    let client = client();
    let (session, url) = started(&client);
    let url = url.as_str();
    assert!(url.starts_with("https://id.example.com/authorize?tenant=a&"), "{url}");
    assert_eq!(parameter(url, "code_challenge_method").as_deref(), Some("S256"));
    assert_eq!(parameter(url, "scope").as_deref(), Some("openid%20email"));
    let state = parameter(url, "state");
    let provider = Provider::new(200, answer(&identity_token(&parameter(url, "nonce").unwrap())));

    for forged in [None, Some(String::new()), Some("forged".to_owned())] {
        let refused = client.finish(&provider, &session, &callback(forged)).await;
        assert_eq!(refused.unwrap_err(), OAuthError::State);
    }
    let elsewhere = client.finish(&provider, &Session::default(), &callback(state.clone())).await;
    assert_eq!(elsewhere.unwrap_err(), OAuthError::State, "another browser");
    assert!(provider.asked.lock().unwrap().is_empty(), "a forged callback's code is not sent");

    // The forged ones did not end the sign-in under way.
    let tokens: Tokens =
        client.finish(&provider, &session, &callback(state.clone())).await.unwrap();
    let who = tokens.identity.unwrap();
    assert_eq!((who.issuer.as_str(), who.subject.as_str()), ("https://id.example.com", "ada-1"));
    assert_eq!(tokens.access_token.expose(), "at");
    let again = client.finish(&provider, &session, &callback(state)).await;
    assert_eq!(again.unwrap_err(), OAuthError::State, "a sign-in finishes once");
    let asked = provider.asked.lock().unwrap().join("\n");
    assert!(asked.contains("code=the%20code%26x%3D1&"), "{asked}");
    // RFC 7636: the verifier sent is the one the challenge was made from.
    let verifier = asked.split("code_verifier=").nth(1).unwrap();
    let challenge =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
    assert_eq!(parameter(url, "code_challenge"), Some(challenge));
}

// An application that only wants to reach the provider's files names its issuer
// for the `iss` of the callback (RFC 9207), and is given no identity token.
#[tokio::test]
async fn a_client_that_does_not_ask_who_it_is_needs_no_identity() {
    let client = OAuthClient { scopes: vec!["files".into()], sends_iss: true, ..client() };
    for given in [
        serde_json::json!({ "access_token": "at", "token_type": "Bearer" }),
        // Nobody asked for it, so nobody vouches for it.
        answer("not a token"),
    ] {
        let (session, url) = started(&client);
        assert_eq!(parameter(&url, "nonce"), None);
        let back = Callback { iss: client.issuer.clone(), ..callback(parameter(&url, "state")) };
        let tokens = client.finish(&Provider::new(200, given), &session, &back).await.unwrap();
        assert_eq!((tokens.access_token.expose().as_str(), tokens.identity), ("at", None));
    }
}

#[test]
fn a_sign_in_goes_to_the_endpoint_with_the_query_it_has() {
    for (endpoint, begins) in [
        ("/authorize", "/authorize?response_type="),
        ("/authorize?", "/authorize?response_type="),
        ("/authorize?tenant=a", "/authorize?tenant=a&response_type="),
        ("/authorize?tenant=a&", "/authorize?tenant=a&response_type="),
    ] {
        let at = |path: &str| format!("https://id.example.com{path}");
        let (_, url) = started(&OAuthClient { authorize_url: at(endpoint), ..client() });
        assert!(url.starts_with(&at(begins)), "{url}");
    }
}

// U46, after U36 N2: a token answer must never be quoted, and serde does.
#[tokio::test]
async fn a_token_answer_that_does_not_decode_is_not_quoted() {
    let client = client();
    for odd in [
        serde_json::json!("secret"),
        serde_json::json!({ "access_token": "secret", "token_type": 7 }),
        serde_json::json!({ "access_token": "at", "token_type": "Bearer", "id_token": ["secret"] }),
        serde_json::json!({ "access_token": "at", "token_type": "secret" }),
    ] {
        let (session, url) = started(&client);
        let provider = Provider::new(200, odd);
        let refused = client.finish(&provider, &session, &callback(parameter(&url, "state"))).await;
        let error = refused.unwrap_err();
        assert!(matches!(error, OAuthError::Response(_)), "{error:?}");
        assert!(!format!("{error} {error:?}").contains("secret"), "{error}");
    }
}

/// Makes a provider's answer of the good one.
type Given = fn(serde_json::Value) -> serde_json::Value;

// L9-F22: the raw identity token was handed on, unverified.
#[tokio::test]
async fn a_sign_in_without_a_verified_identity_is_refused() {
    let client = client();
    let good = |nonce: &str| answer(&identity_token(nonce));
    let same: Given = |good| good;
    let cases: [(u16, Given, &str); 7] = [
        (200, |_| answer("it"), "the identity token: it is not a signed token"),
        (
            200,
            |_| answer(&identity_token("another sign-in's")),
            "the identity token: it answers another sign-in",
        ),
        (
            200,
            |mut good| {
                good.as_object_mut().unwrap().remove("id_token");
                good
            },
            "the identity token: there is none",
        ),
        (
            200,
            |mut good| {
                good["token_type"] = "mac".into();
                good
            },
            "not a bearer token",
        ),
        (200, |_| serde_json::json!({ "error": "x" }), "not a token answer"),
        (302, same, "refused: 302"),
        (400, same, "refused: 400"),
    ];
    for (status, given, refused) in cases {
        let (session, url) = started(&client);
        let provider = Provider::new(status, given(good(&parameter(&url, "nonce").unwrap())));
        let right = callback(parameter(&url, "state"));
        let error = client.finish(&provider, &session, &right).await.unwrap_err();
        assert!(error.to_string().contains(refused), "{error}");
    }
}

// L9-F22 (RFC 9207 §2.4): one provider's code and verifier could be sent to
// another, and an `iss` that did not fit was not always seen.
#[tokio::test]
async fn a_sign_in_finishes_only_with_the_provider_it_was_started_with() {
    let a = client();
    let says = OAuthClient { sends_iss: true, ..a.clone() };
    let plain = OAuthClient { scopes: vec!["files".into()], issuer: None, ..a.clone() };
    let from = |iss: Option<&str>| iss.map(str::to_owned);
    let evil = from(Some("https://evil.example"));
    let mut wrong = Vec::new();
    for (what, starts, finishes, iss) in [
        ("another client", &a, OAuthClient { client_id: "b".into(), ..a.clone() }, None),
        (
            "another token endpoint",
            &a,
            OAuthClient { token_url: "https://b.example/token".into(), ..a.clone() },
            None,
        ),
        ("another issuer", &a, OAuthClient { issuer: evil.clone(), ..a.clone() }, None),
        ("another iss", &a, a.clone(), evil.clone()),
        ("no iss where it is always sent", &says, says.clone(), None),
        ("an iss with nothing to compare", &plain, plain.clone(), evil.clone()),
    ] {
        let (session, url) = started(starts);
        let given = Callback { iss, ..callback(parameter(&url, "state")) };
        let provider = Provider::new(200, answer("x"));
        let refused = finishes.finish(&provider, &session, &given).await.unwrap_err();
        if refused != OAuthError::Issuer || !provider.asked.lock().unwrap().is_empty() {
            wrong.push(what);
        }
    }
    assert!(wrong.is_empty(), "the code went to a provider all the same: {wrong:?}");
    // Its own name, where it is sent, passes.
    let (session, url) = started(&says);
    let given = Callback { iss: says.issuer.clone(), ..callback(parameter(&url, "state")) };
    let token = identity_token(&parameter(&url, "nonce").unwrap());
    assert!(says.finish(&Provider::new(200, answer(&token)), &session, &given).await.is_ok());
    // The provider's refusal is cut to what a log can hold.
    let (session, url) = started(&a);
    let denied = Callback {
        code: None,
        error: Some("access_denied\n<b>".into()),
        ..callback(parameter(&url, "state"))
    };
    let refused = a.finish(&Provider::new(200, answer("x")), &session, &denied).await;
    assert_eq!(refused.unwrap_err(), OAuthError::Denied("access_denied<b>".into()));
}

#[test]
fn a_client_set_up_wrongly_starts_no_sign_in() {
    let good = client();
    let session = Session::default();
    for wrong in [
        OAuthClient { token_url: "http://id.example.com/token".into(), ..good.clone() },
        OAuthClient { authorize_url: "http://id.example.com/".into(), ..good.clone() },
        OAuthClient { authorize_url: "https://id.example.com/?state=x".into(), ..good.clone() },
        OAuthClient { issuer: None, ..good.clone() },
        OAuthClient { issuer: None, scopes: Vec::new(), sends_iss: true, ..good.clone() },
    ] {
        assert!(matches!(wrong.start(&session), Err(OAuthError::Configuration(_))), "{wrong:?}");
    }
    good.start(&session).unwrap();
    let verbose = format!("{session:?}");
    assert!(verbose.contains("oauth") && !verbose.contains("verifier"), "{verbose}");
}

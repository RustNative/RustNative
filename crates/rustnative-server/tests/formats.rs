//! The server's frozen formats (`docs/formats.md`), each a fixture written
//! once that today's reader must still accept: the job queue and migrations
//! tables, the ended sessions, a server function's bodies, a signed bearer token, a stored passkey
//! credential and what it signed, and Web Push's. A change to any of them is a new version and a new
//! fixture, never an edit to these.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::{Request, StatusCode};
use rustnative_core::api_schema::{ApiSchema, object};
use rustnative_core::server_fn::{ServerFn, ServerFnError, call};
use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError};
use rustnative_server::auth::passkey::{Assertion, ChallengeStore, Credential, Passkeys};
use rustnative_server::auth::session::{DatabaseEnded, EndedSessions as _, Session};
use rustnative_server::auth::token::{Claims, TokenSigner};
use rustnative_server::config::Secret;
use rustnative_server::db::Db;
use rustnative_server::db::migrate::{Migration, Migrations};
use rustnative_server::functions::server_fn;
use rustnative_server::jobs::{Job, JobContext, Jobs};
use rustnative_server::push::{Vapid, encrypt_with};
use rustnative_server::{ServerApp, ServerError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

static MAILED: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize, Deserialize)]
struct Mail {
    to: String,
}

#[async_trait::async_trait]
impl Job for Mail {
    const KIND: &'static str = "mail";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        assert!(self.to.ends_with("@example.com"), "the payload is read as written");
        MAILED.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn jobs_v2_still_run() {
    let db = Db::memory("formats-jobs-v2", 2).unwrap();
    db.blocking_writer()
        .unwrap()
        .execute_batch(include_str!("fixtures/formats/jobs-v2.sql"))
        .unwrap();
    let clock = Arc::new(AtomicU64::new(2_000));
    let jobs = Jobs::new(db.clone()).unwrap().with_clock(clock).register::<Mail>();
    jobs.work_until_idle().await.unwrap();
    assert_eq!(MAILED.load(Ordering::SeqCst), 2, "the queued job and the dead worker's run");
    let records = jobs.inspect().unwrap();
    assert_eq!(records.len(), 3);
    assert!(records.iter().all(|record| record.status == "done"), "{records:?}");
    let dead_workers = records.iter().find(|record| record.id == 3).unwrap();
    assert_eq!(dead_workers.attempts, 2, "its first attempt is counted");
}

// L9-F24: a database that recorded checksums is still current with the
// migration it ran, and refuses another text under that name.
#[test]
fn migrations_v2_still_apply_once_and_verify_what_ran() {
    let db = Db::memory("formats-migrations-v2", 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    connection.execute_batch(include_str!("fixtures/formats/migrations-v2.sql")).unwrap();
    let with = |up: &str| {
        Migrations(vec![Migration {
            name: "0001_create_notes".into(),
            up: up.into(),
            down: "DROP TABLE notes".into(),
        }])
    };
    let ran = with("CREATE TABLE notes (id INTEGER PRIMARY KEY)");
    assert_eq!(ran.apply(&mut connection).unwrap(), [] as [&str; 0]);
    assert!(with("CREATE TABLE notes (id TEXT)").apply(&mut connection).is_err());

    connection.execute("UPDATE _formats SET format = 3", []).unwrap();
    let refused = ran.apply(&mut connection).unwrap_err().to_string();
    assert!(refused.contains("in format 3") && refused.contains("reads 2"), "{refused}");
    assert_eq!(ran.pending(&connection).unwrap_err().to_string(), refused, "the dry run too");
}

#[derive(Debug, Serialize, Deserialize)]
struct Add {
    a: i64,
    b: i64,
}

impl ApiSchema for Add {
    fn schema() -> Value {
        object("Add", [("a", i64::schema(), true), ("b", i64::schema(), true)])
    }
}

struct Sum;
impl ServerFn for Sum {
    const PATH: &'static str = "math/sum";
    type Input = Add;
    type Output = i64;
}

#[tokio::test]
async fn server_fn_v1_bodies_are_still_what_a_call_sends_and_reads() {
    let frozen: Value =
        serde_json::from_str(include_str!("fixtures/formats/server-fn-v1.json")).unwrap();
    let service = ServerApp::new()
        .function::<Sum>(
            server_fn::<Sum, _, _>(|add: Add| async move {
                if add.a == 0 && add.b == 0 {
                    Err(ServerError::bad_request("nothing to add"))
                } else {
                    Ok(add.a + add.b)
                }
            })
            .csrf_exempt()
            .public(),
        )
        .into_service();
    let path = frozen["path"].as_str().unwrap();
    assert_eq!(Sum::url(""), path);
    // The headers `rustnative_core::server_fn::call` sends.
    let post = |body: &Value| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(Bytes::from(body.to_string()))
            .unwrap()
    };
    let answered = service.handle(post(&frozen["request"]), None).await;
    assert_eq!(answered.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(answered.body()).unwrap();
    assert_eq!(body, frozen["response"]);
    let refused = service.handle(post(&frozen["refused_request"]), None).await;
    assert_eq!(refused.status().as_u16(), frozen["refused_status"]);
    let body: Value = serde_json::from_slice(refused.body()).unwrap();
    assert_eq!(body, frozen["refused"], "a refusal's body is `{{\"error\": …}}`");
}

/// Answers a client call with the frozen bodies, after checking the call
/// sent the frozen request to the frozen path: no server in between, so
/// the client's encoding and decoding are what is checked.
struct Frozen(Value);

#[async_trait::async_trait]
impl HttpService for Frozen {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let frozen = &self.0;
        assert_eq!(
            request.url(),
            format!("https://example.com{}", frozen["path"].as_str().unwrap())
        );
        let has = |name: &str| {
            request.headers().iter().any(|(key, value)| key == name && value == "application/json")
        };
        assert!(has("content-type") && has("accept"), "{:?}", request.headers());
        let sent: Value = serde_json::from_slice(request.body_bytes()).unwrap();
        let (status, body) = if sent == frozen["request"] {
            (200, &frozen["response"])
        } else {
            assert_eq!(sent, frozen["refused_request"], "the call encodes its input as frozen");
            (u16::try_from(frozen["refused_status"].as_u64().unwrap()).unwrap(), &frozen["refused"])
        };
        Ok(HttpResponse::new(status, Vec::new(), body.to_string().into_bytes()))
    }
}

#[tokio::test]
async fn server_fn_v1_bodies_are_what_the_client_sends_and_reads() {
    let frozen: Value =
        serde_json::from_str(include_str!("fixtures/formats/server-fn-v1.json")).unwrap();
    let http = Frozen(frozen);
    let base = "https://example.com";
    assert_eq!(call::<Sum>(&http, base, &Add { a: 2, b: 3 }, &[]).await, Ok(5));
    assert_eq!(
        call::<Sum>(&http, base, &Add { a: 0, b: 0 }, &[]).await,
        Err(ServerFnError::Server { status: 400, message: "nothing to add".into() }),
        "the client reads a refusal's `error`"
    );
}

#[test]
fn ended_sessions_v1_stay_ended_and_another_format_is_refused() {
    let db = Db::memory("formats-ended-v1", 2).unwrap();
    let stored = include_str!("fixtures/formats/ended-sessions-v1.sql");
    db.blocking_writer().unwrap().execute_batch(stored).unwrap();
    let ended = DatabaseEnded::new(db.clone()).unwrap();
    assert!(ended.has_ended("ada").unwrap());
    assert!(!ended.has_ended("grace").unwrap());

    let later = "UPDATE _formats SET format = 2 WHERE name = 'ended-sessions'";
    db.blocking_writer().unwrap().execute(later, []).unwrap();
    let refused = DatabaseEnded::new(db).unwrap_err().to_string();
    assert!(refused.contains("format 2") && refused.contains("_ended_sessions"), "{refused}");
}

#[test]
fn bearer_token_v1_still_verifies() {
    let token = include_str!("fixtures/formats/bearer-token-v1.txt").trim();
    let signer = TokenSigner::new(Secret::new([7; 32]));
    assert_eq!(
        signer.verify(token),
        Some(Claims { subject: "ada".into(), expires: 4_102_444_800 }),
        "a token issued by this format (until 2100) still verifies"
    );
}

#[test]
fn passkey_credential_v1_still_reads_and_writes_the_same() {
    let frozen = include_str!("fixtures/formats/passkey-credential-v1.json").trim();
    let credential: Credential = serde_json::from_str(frozen).unwrap();
    assert_eq!(credential.id, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!((credential.public_key.len(), credential.public_key[0]), (65, 4));
    assert_eq!(credential.sign_count, 42);
    assert_eq!(serde_json::to_string(&credential).unwrap(), frozen);
    let refused = |other: &str| {
        let other = frozen.replacen("\"format\":1,", other, 1);
        serde_json::from_str::<Credential>(&other).unwrap_err().to_string()
    };
    // Named otherwise there, so only the number says why.
    let later = refused("\"format\":2,\"key\":[4],");
    assert!(later.contains("format 2") && later.contains("reads format 1"), "{later}");
    assert!(refused("").contains("missing field `format`"));
}

// Task 1.9: the queue says its format, and refuses another one, or one from
// before its leases, without a change.
#[test]
fn a_job_queue_in_another_format_is_refused_and_unchanged() {
    let v2 = include_str!("fixtures/formats/jobs-v2.sql");
    let v1 =
        "CREATE TABLE _jobs (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, payload TEXT NOT NULL,
            idempotency_key TEXT UNIQUE, attempts INTEGER NOT NULL DEFAULT 0,
            max_attempts INTEGER NOT NULL, run_at INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'queued', last_error TEXT);
        CREATE TABLE _job_schedules (name TEXT PRIMARY KEY, next INTEGER NOT NULL);
        INSERT INTO _jobs (kind, payload, max_attempts, run_at) VALUES ('mail', '{}', 3, 0);";
    let everything = |db: &Db| {
        let connection = db.get().unwrap();
        let mut statement =
            connection.prepare("SELECT sql FROM sqlite_schema ORDER BY name").unwrap();
        let schema = statement.query_map([], |row| row.get::<_, Option<String>>(0)).unwrap();
        let schema: Vec<_> = schema.collect::<Result<_, _>>().unwrap();
        let rows: i64 =
            connection.query_row("SELECT COUNT(*) FROM _jobs", [], |row| row.get(0)).unwrap();
        (schema, rows)
    };

    let db = Db::memory("formats-jobs-later", 2).unwrap();
    db.blocking_writer().unwrap().execute_batch(v2).unwrap();
    Jobs::new(db.clone()).expect("exactly today's columns are today's format");
    let later = "UPDATE _formats SET format = format + 1 WHERE name = 'jobs' AND format = 2";
    assert_eq!(db.blocking_writer().unwrap().execute(later, []).unwrap(), 1, "it is recorded");
    let before = everything(&db);
    let refused = Jobs::new(db.clone()).err().unwrap().to_string();
    assert!(refused.contains("in format 3") && refused.contains("reads 2"), "{refused}");
    assert_eq!(everything(&db), before);

    let db = Db::memory("formats-jobs-v1", 2).unwrap();
    db.blocking_writer().unwrap().execute_batch(v1).unwrap();
    let before = everything(&db);
    let refused = Jobs::new(db.clone()).err().unwrap().to_string();
    assert!(refused.contains("from before formats were recorded"), "{refused}");
    assert_eq!(everything(&db), before);
}

/// Accepts any challenge: the frozen one was issued long ago.
struct Issued;

impl ChallengeStore for Issued {
    fn issue(&self, _: &str, _: std::time::Duration) -> Result<(), ServerError> {
        Ok(())
    }
    fn take(&self, _: &str) -> Result<bool, ServerError> {
        Ok(true)
    }
}

/// Signed with `p256` 0.13. An authenticator may answer with either of the
/// two halves an ECDSA signature's `s` can be in, so there is one of each.
#[test]
fn passkey_assertion_v1_still_signs_in() {
    let frozen: Value =
        serde_json::from_str(include_str!("fixtures/formats/passkey-assertion-v1.json")).unwrap();
    let bytes = |value: &Value| URL_SAFE_NO_PAD.decode(value.as_str().unwrap()).unwrap();
    let passkeys =
        Passkeys::new("example.com", "https://example.com").with_challenge_store(Arc::new(Issued));
    for half in ["low_s", "high_s"] {
        let signed = &frozen[half];
        let mut signature = bytes(&signed["signature"]);
        let sign_in = |signature: &[u8]| {
            let session = Session::default();
            session.set(
                "passkey",
                &serde_json::json!({ "challenge": "frozen", "purpose": "SignIn", "user": b"ada" }),
            );
            let mut credential =
                Credential { id: vec![1], public_key: bytes(&frozen["public_key"]), sign_count: 0 };
            let assertion = Assertion {
                client_data: &bytes(&frozen["client_data"]),
                auth_data: &bytes(&signed["auth_data"]),
                signature,
                user_handle: None,
            };
            passkeys.verify(&session, b"ada", &mut credential, &assertion)?;
            Ok::<_, rustnative_server::auth::passkey::PasskeyError>(credential.sign_count)
        };
        assert_eq!(
            sign_in(&signature).map(Value::from),
            Ok(signed["sign_count"].clone()),
            "{half}"
        );
        *signature.last_mut().unwrap() ^= 1;
        assert!(sign_in(&signature).is_err(), "{half}, changed");
    }
}

/// A browser subscribed with the key it was given: another one from the same
/// secret would end every subscription.
#[test]
fn vapid_v1_keeps_its_public_key_and_its_tokens_still_verify() {
    use p256::ecdsa::signature::Verifier;
    let frozen = include_str!("fixtures/formats/vapid-v1.txt").trim();
    let (token, key) = frozen.strip_prefix("vapid t=").unwrap().split_once(", k=").unwrap();
    let vapid = Vapid::new(Secret::new([3; 32]), "mailto:ops@example.com");
    assert_eq!(vapid.public_key().unwrap(), key);
    let (signed, signature) = token.rsplit_once('.').unwrap();
    let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
    p256::ecdsa::VerifyingKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(key).unwrap())
        .unwrap()
        .verify(signed.as_bytes(), &p256::ecdsa::Signature::from_slice(&signature).unwrap())
        .unwrap();
}

/// RFC 8291's own example (section 5 and appendix A).
#[test]
fn a_web_push_body_is_the_one_the_standard_gives() {
    let bytes = |text: &str| URL_SAFE_NO_PAD.decode(text).unwrap();
    let ephemeral = bytes("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw");
    let body = encrypt_with(
        b"When I grow up, I want to be a watermelon",
        &bytes(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        ),
        &bytes("BTBZMqHH6r4Tts7J_aSIgg"),
        &p256::SecretKey::from_slice(&ephemeral).unwrap(),
        bytes("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap(),
    )
    .unwrap();
    assert_eq!(
        URL_SAFE_NO_PAD.encode(body),
        "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6Tlz\
         AC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
    );
}

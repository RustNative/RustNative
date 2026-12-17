//! The server's frozen formats (`docs/formats.md`), each a fixture written
//! once that today's reader must still accept: the job queue and migrations
//! tables, a server function's bodies, a signed bearer token, and a stored
//! passkey credential. A change to any of them is a new version and a new
//! fixture, never an edit to these.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use http::{Request, StatusCode};
use rustnative_core::api_schema::{ApiSchema, object};
use rustnative_core::server_fn::ServerFn;
use rustnative_server::auth::passkey::Credential;
use rustnative_server::auth::token::{Claims, TokenSigner};
use rustnative_server::config::Secret;
use rustnative_server::db::Db;
use rustnative_server::db::migrate::{Migration, Migrations};
use rustnative_server::functions::server_fn;
use rustnative_server::jobs::{Job, JobContext, Jobs};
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
    async fn run(&self, _: &JobContext) -> Result<(), String> {
        assert!(self.to.ends_with("@example.com"), "the payload is read as written");
        MAILED.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn jobs_v2_still_run_and_migrations_still_apply_once() {
    let db = Db::memory("formats-jobs-v2", 2).unwrap();
    db.get().execute_batch(include_str!("fixtures/formats/jobs-v2.sql")).unwrap();
    let clock = Arc::new(AtomicU64::new(2_000));
    let jobs = Jobs::new(db.clone()).unwrap().with_clock(clock).register::<Mail>();
    jobs.work_until_idle().await.unwrap();
    assert_eq!(MAILED.load(Ordering::SeqCst), 2, "the queued job and the dead worker's run");
    let records = jobs.inspect().unwrap();
    assert_eq!(records.len(), 3);
    assert!(records.iter().all(|record| record.status == "done"), "{records:?}");
    let dead_workers = records.iter().find(|record| record.id == 3).unwrap();
    assert_eq!(dead_workers.attempts, 2, "its first attempt is counted");

    let note = |name: &str, table: &str| Migration {
        name: name.into(),
        up: format!("CREATE TABLE {table} (id INTEGER PRIMARY KEY)"),
        down: format!("DROP TABLE {table}"),
    };
    let migrations = Migrations(vec![
        note("0001_create_notes", "notes_again"),
        note("0002_create_tags", "tags"),
    ]);
    let mut connection = db.get();
    assert_eq!(Migrations::applied(&connection).unwrap(), ["0001_create_notes"]);
    assert_eq!(migrations.apply(&mut connection).unwrap(), ["0002_create_tags"]);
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
}

//! What a refused body, and a session value that cannot be written, leave in
//! the error log (one test: the log is the process's).

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode};
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::config::Secret;
use rustnative_server::{Json, ServerApp, ServerError, get, post};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

async fn count(Json(count): Json<u32>) -> String {
    count.to_string()
}

async fn broken() -> Result<&'static str, ServerError> {
    Err(ServerError::internal("the disk is full"))
}

/// Keeps what JSON cannot hold: a map whose keys are tuples.
async fn keep(session: Session) -> &'static str {
    session.set("cart", &HashMap::from([(("secret", 1), 2)]));
    "kept"
}

// U46, after U36 N2: the sender is told what was wrong with what it sent, in
// serde's words; nobody else is.
#[tokio::test]
async fn a_body_that_does_not_decode_is_quoted_to_its_sender_only() {
    rustnative_core::log::set_error_log(write);
    let (before, after) =
        Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).middleware();
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .route("/keep", post(keep).csrf_exempt().public())
        .route("/count", post(count).csrf_exempt().public())
        .route("/broken", get(broken).public())
        .into_service();
    let request = Request::post("/count")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(Bytes::from_static(br#""typed""#))
        .unwrap();
    let answer = service.handle(request, None).await;
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    let body = String::from_utf8_lossy(answer.body()).into_owned();
    assert!(body.contains("typed") && body.contains("expected u32"), "{body}");
    // The log is written to, but not with that.
    service.handle(Request::get("/broken").body(Bytes::new()).unwrap(), None).await;
    // L8-F7 (sibling): nobody was told that the value was not kept.
    service.handle(Request::post("/keep").body(Bytes::new()).unwrap(), None).await;
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    assert!(lines.iter().any(|line| line.contains("the disk is full")), "{lines:?}");
    assert!(lines.iter().any(|line| line.contains("\"cart\" cannot be written")), "{lines:?}");
    assert!(!lines.iter().any(|line| line.contains("secret")), "{lines:?}");
    assert!(!lines.iter().any(|line| line.contains("typed")), "{lines:?}");
}

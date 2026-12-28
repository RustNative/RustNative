//! What the crate says of work it cannot do. The log is the process's, so
//! each test looks for its own lines.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustnative_durable::events::sqs_batch;
use rustnative_durable::{
    BatchResult, EventEnvelope, EventHandler, LocalEngine, Status, Workflow, WorkflowContext,
    WorkflowEngine, WorkflowError,
};
use rustnative_server::RequestScope;
use rustnative_server::db::Db;
use serde_json::json;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

fn lines(about: &str) -> Vec<String> {
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    lines.iter().filter(|line| line.contains(about)).cloned().collect()
}

struct Renamed;

#[async_trait::async_trait]
impl Workflow for Renamed {
    const KIND: &'static str = "old-name";
    type Input = ();
    type Output = ();

    async fn run(&self, _: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        Ok(())
    }
}

// Durable review D3: such an execution waited for ever, and nothing said so.
#[tokio::test]
async fn a_workflow_that_is_not_registered_is_named_once() {
    rustnative_core::log::set_error_log(write);
    let db = Db::memory("workflow-unregistered", 2).unwrap();
    let old = LocalEngine::new(db.clone()).unwrap().register(Renamed);
    for id in ["a", "b"] {
        old.start::<Renamed>(id, &()).await.unwrap();
    }
    let new = LocalEngine::new(db).unwrap();
    for _ in 0..2 {
        new.run_until_idle().await;
        new.clone().run_until_idle().await;
    }
    let said = lines("`old-name` is not registered here");
    assert_eq!(said.len(), 1, "{said:?}");
    // It is left to the server that has it.
    assert_eq!(new.status("a").unwrap(), Some(Status::Running));
    old.run_until_idle().await;
    assert_eq!(new.status("a").unwrap(), Some(Status::Completed("null".into())));
}

struct Refuses;

#[async_trait::async_trait]
impl EventHandler for Refuses {
    async fn handle(&self, batch: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        let mut result = BatchResult::default();
        for event in batch.iter().filter(|event| event.data == "bad") {
            result.failed.push((event.id.clone(), "the address has no town".into()));
        }
        result
    }
}

// Durable review D5: a queue is told which message failed, and nothing said
// why.
#[test]
fn a_failed_record_is_logged_with_its_reason() {
    rustnative_core::log::set_error_log(write);
    let records = json!([
        { "messageId": "good-record", "body": "fine" },
        { "messageId": "bad-record", "body": "bad" },
    ]);
    let hook = sqs_batch(Arc::new(Refuses));
    let reply = hook(json!({ "Records": records }), Duration::from_secs(30));
    assert_eq!(reply, json!({ "batchItemFailures": [{ "itemIdentifier": "bad-record" }] }));
    let said = lines("-record");
    assert_eq!(said, ["rustnative-durable: events: bad-record: the address has no town"]);
}

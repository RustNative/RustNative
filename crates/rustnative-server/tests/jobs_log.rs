//! What a worker says of work it was not built for (one test: the log is the
//! process's).

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rustnative_server::db::Db;
use rustnative_server::jobs::{Job, JobContext, Jobs, Schedule};
use serde::{Deserialize, Serialize};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

macro_rules! kinds {
    ($($name:ident $kind:literal),*) => {$(
        #[derive(Serialize, Deserialize)]
        struct $name;

        #[async_trait::async_trait]
        impl Job for $name {
            const KIND: &'static str = $kind;
            async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
                Ok(())
            }
        }
    )*};
}

kinds!(Known "known-kind", Scheduled "scheduled-kind", Waiting "waiting-kind");

// L9-F18: what a worker leaves to the others is no error of a job, so its
// start is where it is said.
#[tokio::test]
async fn a_worker_names_the_kinds_it_does_not_have_once() {
    rustnative_core::log::set_error_log(write);
    let db = Db::memory("jobs-unregistered", 2).unwrap();
    let other = Jobs::new(db.clone()).unwrap().register::<Waiting>().register::<Known>();
    other.enqueue(&Waiting, None).await.unwrap();
    other.enqueue(&Known, None).await.unwrap();
    // Due at once, whatever the time is: it is passed over, not tried.
    let every_minute = Schedule::parse("* * * * *").unwrap();
    let worker =
        Jobs::new(db).unwrap().register::<Known>().every(every_minute.clone(), &Scheduled).unwrap();
    let worker = worker.every(every_minute, &Known).unwrap();
    // Several passes.
    worker.run(Duration::from_millis(1), tokio::time::sleep(Duration::from_millis(50))).await;
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("not registered scheduled-kind, waiting-kind:"), "{lines:?}");
}

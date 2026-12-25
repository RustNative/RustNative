//! What the data layer writes to the error log (one test: the log is the
//! process's).

#![allow(
    clippy::unwrap_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::sync::{Arc, Mutex, PoisonError};

use rustnative_core::{MemoryStateStore, StateStore};
use rustnative_data::{LocalTable, Row};
use serde::{Deserialize, Serialize};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Note {
    id: String,
    count: u32,
}

impl Row for Note {
    fn id(&self) -> String {
        self.id.clone()
    }
}

// U36 N2: the log quoted the value that did not decode, and URLs whole.
#[test]
fn the_error_log_keeps_no_stored_value_and_no_secret_of_a_url() {
    rustnative_core::log::set_error_log(write);
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::default());
    store.save("notes", br#"{"a":{"id":"a","count":"typed"}}"#).unwrap();
    let table = LocalTable::<Note>::persisted("notes", store, "notes").unwrap();
    drop(table);
    rustnative_core::log::error("could not cache https://ann:typed@host/a?sig=typed");
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("table notes no longer decodes"), "{lines:?}");
    assert!(!lines.iter().any(|line| line.contains("typed")), "{lines:?}");
}

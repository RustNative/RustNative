//! What the data layer writes to the error log (one test: the log is the
//! process's).

#![allow(
    clippy::unwrap_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::RefCell;
use std::sync::{Arc, Mutex, PoisonError};

use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, MemoryStateStore, Node,
    StateStore,
};
use rustnative_data::mutation::OFFLINE_QUEUE_KEY;
use rustnative_data::{ConflictPolicy, LocalTable, QueryClient, Row};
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

thread_local! {
    static BACKGROUND: RefCell<Option<Background>> = const { RefCell::new(None) };
}

/// What a table saves its changes with.
struct Host;

impl Component for Host {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("host", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        BACKGROUND.set(Some(context.background()));
        self.view()
    }
    fn update(&mut self, _: Event) {}
}

// U36 N2: the log quoted the value that did not decode, and URLs whole.
#[test]
fn the_error_log_keeps_no_stored_value_and_no_secret_of_a_url() {
    rustnative_core::log::set_error_log(write);
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::default());
    store.save("notes", br#"{"a":{"id":"a","count":"typed"}}"#).unwrap();
    let _tree = ComponentTree::new(Host);
    let background = BACKGROUND.take().unwrap();
    let table = LocalTable::<Note>::persisted("notes", store, "notes", &background).unwrap();
    drop(table);
    // The offline queue: one that is none, and a later version's.
    for queue in [r#"{"version":2,"mutations":"typed"}"#, r#"{"version":3,"mutations":[]}"#] {
        let store = Arc::new(MemoryStateStore::default());
        store.save(OFFLINE_QUEUE_KEY, queue.as_bytes()).unwrap();
        let client = QueryClient::new().with_offline_queue(store, ConflictPolicy::ServerWins);
        assert_eq!(client.queued_mutations(), []);
    }
    rustnative_core::log::error("could not cache https://ann:typed@host/a?sig=typed");
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(lines[0].contains("under notes does not decode"), "{lines:?}");
    assert!(lines[0].contains("Data error at line 1, column 30"), "where it is: {lines:?}");
    assert!(lines[1].contains("Data error at line 1"), "{lines:?}");
    assert!(lines[2].contains("a queue of version 3"), "{lines:?}");
    assert!(!lines.iter().any(|line| line.contains("typed")), "{lines:?}");
}

//! What the data layer writes to the error log. The log is the process's, and
//! each test keeps the lines written on its own thread.

#![allow(
    clippy::unwrap_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::RefCell;
use std::sync::Arc;

use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, MemoryStateStore, Node,
    StateStore,
};
use rustnative_data::mutation::OFFLINE_QUEUE_KEY;
use rustnative_data::{ConflictPolicy, LocalTable, MachineState, QueryClient, Row, StateMachine};
use serde::{Deserialize, Serialize};

fn write(line: &str) {
    LINES.with_borrow_mut(|lines| lines.push(line.to_owned()));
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
    static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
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
    let mut tree = ComponentTree::new(Host);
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
    // A kind without a handler is told of once the queue is loaded, before
    // anything could be sent: nobody has signed in. Not one that gets its
    // handler in the same turn.
    let store = Arc::new(MemoryStateStore::default());
    let entry = |kind, key| {
        format!(
            r#"{{"kind":"{kind}","payload":"typed","invalidates":[],"key":"{key}","expires":{}}}"#,
            u64::MAX
        )
    };
    let queue = [entry("rename", 1), entry("add", 2), entry("rename", 3)].join(",");
    let queue = format!(r#"{{"version":2,"mutations":[{queue}]}}"#);
    store.save(OFFLINE_QUEUE_KEY, queue.as_bytes()).unwrap();
    let client = QueryClient::new().with_offline_queue(store, ConflictPolicy::ServerWins);
    client.bind(background);
    client.register_mutation("add", |_| async { Ok(()) });
    for _ in 0..3 {
        tree.pump_tasks();
    }
    rustnative_core::log::error("could not cache https://ann:typed@host/a?sig=typed");
    let lines = LINES.take();
    assert_eq!(lines.len(), 5, "{lines:?}");
    assert!(lines[0].contains("under notes does not decode"), "{lines:?}");
    assert!(lines[0].contains("Data error at line 1, column 30"), "where it is: {lines:?}");
    assert!(lines[1].contains("Data error at line 1"), "{lines:?}");
    assert!(lines[2].contains("a queue of version 3"), "{lines:?}");
    assert!(
        lines[3].contains(r#"a mutation of kind "rename", and this client has no handler"#),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|line| line.contains("typed")), "{lines:?}");
}

/// A machine that is in the named state, and goes where it is told.
#[derive(Debug, Clone, PartialEq)]
struct At(&'static str);

impl MachineState for At {
    type Event = &'static str;
    fn next(&self, to: &&'static str) -> Option<Self> {
        Some(Self(to))
    }
    fn name(&self) -> &'static str {
        self.0
    }
    fn transitions() -> &'static [(&'static str, &'static str, &'static str)] {
        &[("Idle", "start", "Busy"), ("Busy", "stop", "Idle"), ("Paused", "resume", "Busy")]
    }
}

// L8.7: `check` finds these; a program that never calls it is told all the same.
#[test]
fn a_debug_build_is_told_what_is_wrong_with_a_machine_it_makes() {
    rustnative_core::log::set_error_log(write);
    let told = |expected: &[&str]| {
        let lines = LINES.take();
        // A release build is told nothing.
        let expected = if cfg!(debug_assertions) { expected } else { &[] };
        assert_eq!(lines.len(), expected.len(), "{lines:?}");
        for (line, expected) in lines.iter().zip(expected) {
            assert!(line.contains(expected) && line.contains("At"), "{expected}: {lines:?}");
        }
    };
    let mut machine = StateMachine::new(At("Idle"), None);
    let problems = StateMachine::check(&At("Idle"));
    let [unreachable, dead] = &problems[..] else {
        panic!("`Paused` is not reached, so it is not left either")
    };
    told(&[&format!("starting at Idle: {unreachable}"), &format!("starting at Idle: {dead}")]);
    // From `Paused` every state is reached.
    drop(StateMachine::new(At("Paused"), None));
    told(&[]);

    machine.send(&"Busy");
    told(&[]);
    machine.send(&"Paused");
    told(&["went from Busy to Paused, which its transitions() does not declare"]);
}

//! What the offline queue tells the log about its store: in a binary of its
//! own, as the log is the process's.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::cell::RefCell;
use std::sync::{Arc, Mutex, PoisonError};

use rustnative_core::services::FileStateStore;
use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, ManualExecutor,
    MemoryStateStore, Node, Scheduler, Services, StateStore, Theme,
};
use rustnative_data::mutation::{OFFLINE_QUEUE_KEY, Process};
use rustnative_data::{ConflictPolicy, Mutation, Owner, QueryClient};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

thread_local! {
    static BACKGROUND: RefCell<Option<Background>> = const { RefCell::new(None) };
}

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

// The review of c247a218: the file store says once that its files were damaged,
// and what asked it then threw the error away.
#[test]
fn a_stored_queue_that_was_damaged_is_told_of_and_put_back() {
    rustnative_core::log::set_error_log(write);
    let directory = std::env::temp_dir().join(format!("rustnative-log-{}", std::process::id()));
    let store = Arc::new(FileStateStore::in_directory(&directory).unwrap());
    let executor = ManualExecutor::new();
    let mut tree = ComponentTree::with_scheduler(
        Host,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    );
    let client = QueryClient::new().with_offline_queue(store, ConflictPolicy::ServerWins);
    client.register_mutation("add", |_| async { Ok(()) });
    client.set_owner(Owner::SignedOut);
    client.bind(BACKGROUND.take().unwrap());
    client.mutate(Mutation::new("add", "a secret")).unwrap();
    for file in std::fs::read_dir(&directory).unwrap().flatten().map(|file| file.path()) {
        if file.extension().is_some_and(|extension| extension != "lock") && file.is_file() {
            std::fs::write(file, b"torn").unwrap();
        }
    }
    for _ in 0..20 {
        executor.run_until_stalled();
        tree.pump_tasks();
    }
    assert_eq!(client.queued_mutations(), []);
    std::fs::remove_dir_all(&directory).ok();
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("was damaged; it was moved to"), "{lines:?}");
    assert!(lines[1].contains("1 of this process's mutations are put back"), "{lines:?}");
    assert!(!lines.iter().any(|line| line.contains("secret")), "{lines:?}");
    lines.clear();
    drop(lines);
    a_loss_that_cannot_be_told_from_sending_is_told_of();
}

/// The review of c75058c8: after more writes than the queue names, or one of
/// an earlier version, a mutation that was lost was gone without a word.
fn a_loss_that_cannot_be_told_from_sending_is_told_of() {
    for (writes, older, told) in [(1, false, "put back"), (20, false, "tell"), (1, true, "tell")] {
        let store = Arc::new(MemoryStateStore::new());
        let on = |owner: Owner| {
            let client = QueryClient::new()
                .in_process(Process::another())
                .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
            client.set_owner(owner);
            client
        };
        let here = on(Owner::SignedOut);
        here.mutate(Mutation::new("add", "stays")).unwrap();
        let mut before = store.load(OFFLINE_QUEUE_KEY).unwrap().unwrap();
        here.mutate(Mutation::new("add", "a secret")).unwrap();
        if older {
            let mut queue: serde_json::Value = serde_json::from_slice(&before).unwrap();
            queue.as_object_mut().unwrap().remove("written").unwrap();
            before = serde_json::to_vec(&queue).unwrap();
        }
        store.save(OFFLINE_QUEUE_KEY, &before).unwrap();
        let there = on(Owner::Principal("bob".into()));
        for _ in 0..writes {
            there.mutate(Mutation::new("add", "bob's")).unwrap();
        }
        for _ in 0..2 {
            here.set_online(false);
            here.set_online(true); // looks; what it found it does not repeat
        }
        let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(lines.len(), 1, "{writes} {older}: {lines:?}");
        assert!(lines[0].contains("1 of this process's mutations"), "{lines:?}");
        assert!(lines[0].contains(told) && !lines[0].contains("secret"), "{lines:?}");
        lines.clear();
    }
}

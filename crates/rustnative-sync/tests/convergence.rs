//! Convergence under perturbation (Task 8.4): three to five replicas make
//! random edits while their states travel by a random schedule (reordered,
//! duplicated, delayed); once everything is delivered, every replica holds
//! the same value. The same for the sync service, with replicas going
//! offline and pushes delivered twice.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use proptest::prelude::*;
use rustnative_sync::{
    Access, ConflictPolicy, Crdt, Hlc, HlcClock, InMemory, LwwMap, OrSet, PnCounter, Pull,
    PullReply, Push, PushReply, Record, Rga, SyncError, SyncServer, SyncTransport,
    SyncedCollection,
};
use serde::{Deserialize, Serialize};

/// One replica's state: one of each replicated type.
#[derive(Debug, Clone, PartialEq, Default)]
struct State {
    counter: PnCounter,
    set: OrSet<u8>,
    map: LwwMap<u8, u8>,
    text: Rga<char>,
}

impl Crdt for State {
    fn merge(&mut self, other: &Self) {
        self.counter.merge(&other.counter);
        self.set.merge(&other.set);
        self.map.merge(&other.map);
        self.text.merge(&other.text);
    }
}

impl State {
    fn edit(&mut self, kind: u8, value: u8, at: Hlc) {
        match kind % 6 {
            0 => self.counter.add(at.replica, i64::from(value) - 3),
            1 => self.set.add(value, at),
            2 => self.set.remove(&value),
            3 => self.map.insert(value % 4, value, at),
            4 => {
                let length = self.text.to_vec().len();
                self.text.insert(usize::from(value) % (length + 1), char::from(b'a' + value), at);
            }
            _ => {
                let length = self.text.to_vec().len();
                if length > 0 {
                    self.text.delete(usize::from(value) % length);
                }
            }
        }
    }
}

/// A step of the schedule.
#[derive(Debug, Clone)]
enum Step {
    /// Replica `.0` edits.
    Edit(usize, u8, u8),
    /// Replica `.0` sends its state towards `.1` (queued, not delivered).
    Send(usize, usize),
    /// The queued message at `.0` (modulo the queue) is delivered; with
    /// `.1`, it stays queued too (a duplicate).
    Deliver(usize, bool),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0usize..5, any::<u8>(), 0u8..8).prop_map(|(r, k, v)| Step::Edit(r, k, v)),
        (0usize..5, 0usize..5).prop_map(|(from, to)| Step::Send(from, to)),
        (any::<usize>(), any::<bool>()).prop_map(|(at, keep)| Step::Deliver(at, keep)),
    ]
}

mod property {
    use super::*;

    proptest! {
        #[test]
        fn replicated_types_converge_under_any_delivery(
            replicas in 3usize..=5,
            steps in prop::collection::vec(step(), 1..120),
        ) {
            let mut states = vec![State::default(); replicas];
            let mut wall = vec![0u64; replicas];
            let mut queue: Vec<(usize, State)> = Vec::new();
            for step in steps {
                match step {
                    Step::Edit(replica, kind, value) => {
                        let replica = replica % replicas;
                        wall[replica] += 1;
                        let at = Hlc { wall: wall[replica], counter: 0, replica: replica as u64 + 1 };
                        states[replica].edit(kind, value, at);
                    }
                    Step::Send(from, to) => queue.push((to % replicas, states[from % replicas].clone())),
                    Step::Deliver(at, keep) => {
                        if !queue.is_empty() {
                            let at = at % queue.len();
                            let (to, state) =
                                if keep { queue[at].clone() } else { queue.swap_remove(at) };
                            states[to].merge(&state);
                        }
                    }
                }
            }
            // Deliver what is still in flight, then one round of anti-entropy.
            for (to, state) in queue {
                states[to].merge(&state);
            }
            let mut all = State::default();
            for state in &states {
                all.merge(state);
            }
            for state in &mut states {
                state.merge(&all);
            }
            for state in &states[1..] {
                prop_assert_eq!(state, &states[0]);
                prop_assert_eq!(state.text.text(), states[0].text.text());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Note {
    id: String,
    text: String,
}

impl Record for Note {
    const COLLECTION: &'static str = "notes";
    fn id(&self) -> String {
        self.id.clone()
    }
}

/// A transport that can deliver each push twice, and whose user can write a
/// note while a push is on its way.
struct Twice {
    inner: InMemory,
    repeats: AtomicBool,
    notes: Arc<Mutex<SyncedCollection<Note>>>,
    meanwhile: Mutex<Option<Note>>,
}

#[async_trait::async_trait]
impl SyncTransport for Twice {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        if let Some(note) = self.meanwhile.lock().unwrap().take() {
            self.notes.lock().unwrap().put(&note).unwrap();
        }
        if self.repeats.load(Ordering::SeqCst) {
            self.inner.push(push.clone()).await?;
        }
        self.inner.push(push).await
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.inner.pull(pull).await
    }
}

/// A step for the sync service.
#[derive(Debug, Clone)]
enum SyncStep {
    Put(usize, u8, u8),
    Delete(usize, u8),
    Sync(usize, bool, Option<(u8, u8)>),
    Online(usize, bool),
}

fn sync_step() -> impl Strategy<Value = SyncStep> {
    prop_oneof![
        (0usize..5, 0u8..6, any::<u8>()).prop_map(|(r, id, v)| SyncStep::Put(r, id, v)),
        (0usize..5, 0u8..6).prop_map(|(r, id)| SyncStep::Delete(r, id)),
        (0usize..5, any::<bool>(), prop::option::of((0u8..6, any::<u8>())))
            .prop_map(|(r, twice, meanwhile)| SyncStep::Sync(r, twice, meanwhile)),
        (0usize..5, any::<bool>()).prop_map(|(r, online)| SyncStep::Online(r, online)),
    ]
}

mod property_synced {
    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

        #[test]
        fn synced_collections_converge_whatever_the_order_of_syncs(
            replicas in 3usize..=5,
            authority in any::<bool>(),
            steps in prop::collection::vec(sync_step(), 1..60),
        ) {
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            runtime.block_on(async {
                let policy = if authority {
                    ConflictPolicy::ServerAuthority
                } else {
                    ConflictPolicy::LastWriterWins
                };
                let server = Arc::new(Mutex::new(
                    SyncServer::new().collection::<Note>(policy, 1, Access::Everyone),
                ));
                let collections: Vec<Arc<Mutex<SyncedCollection<Note>>>> = (0..replicas)
                    .map(|index| Arc::new(HlcClock::new(index as u64 + 1)))
                    .map(|clock| Arc::new(Mutex::new(SyncedCollection::new(clock))))
                    .collect();
                let links: Vec<Twice> = collections.iter().enumerate()
                    .map(|(index, notes)| Twice {
                        inner: InMemory::new(Arc::clone(&server), format!("user-{index}")),
                        repeats: AtomicBool::new(false),
                        notes: Arc::clone(notes),
                        meanwhile: Mutex::new(None),
                    })
                    .collect();
                // Who wrote each note, and what the last write was.
                let mut written = BTreeMap::<String, (BTreeSet<usize>, Option<Note>)>::new();
                for step in steps {
                    match step {
                        SyncStep::Put(replica, id, value) => {
                            let note = Note { id: format!("n{id}"), text: format!("{value}") };
                            collections[replica % replicas].lock().unwrap().put(&note).unwrap();
                            let (who, last) = written.entry(note.id.clone()).or_default();
                            who.insert(replica % replicas);
                            *last = Some(note);
                        }
                        SyncStep::Delete(replica, id) => {
                            collections[replica % replicas].lock().unwrap().delete(&format!("n{id}"));
                            let (who, last) = written.entry(format!("n{id}")).or_default();
                            who.insert(replica % replicas);
                            *last = None;
                        }
                        SyncStep::Sync(replica, twice, meanwhile) => {
                            let replica = replica % replicas;
                            links[replica].repeats.store(twice, Ordering::SeqCst);
                            let note = meanwhile
                                .map(|(id, value)| Note { id: format!("n{id}"), text: format!("{value}") });
                            links[replica].meanwhile.lock().unwrap().clone_from(&note);
                            #[expect(clippy::let_underscore_must_use, reason = "a round may fail while links are partitioned; convergence is asserted after")]
                            let _ = SyncedCollection::sync_shared(&collections[replica], &links[replica]).await;
                            // Nothing was sent: then nobody wrote meanwhile.
                            let left = links[replica].meanwhile.lock().unwrap().take();
                            if let Some(note) = note.filter(|_| left.is_none()) {
                                let (who, last) = written.entry(note.id.clone()).or_default();
                                who.insert(replica);
                                *last = Some(note);
                            }
                        }
                        SyncStep::Online(replica, online) => {
                            links[replica % replicas].inner.set_online(online);
                        }
                    }
                }
                for (collection, link) in collections.iter().zip(&links) {
                    link.inner.set_online(true);
                    SyncedCollection::sync_shared(collection, link).await.unwrap();
                }
                for (collection, link) in collections.iter().zip(&links) {
                    SyncedCollection::sync_shared(collection, link).await.unwrap();
                    assert_eq!(collection.lock().unwrap().pending(), 0);
                }
                let collections: Vec<_> =
                    collections.iter().map(|collection| collection.lock().unwrap()).collect();
                for collection in &collections[1..] {
                    assert_eq!(collection.list(), collections[0].list());
                }
                // What nobody else wrote is as its one writer left it. (All
                // answers arrive here: a write that was accepted and whose
                // answer is lost makes the next one of its writer a conflict.)
                for (id, (who, last)) in written {
                    if who.len() == 1 {
                        assert_eq!(collections[0].get(&id), last, "{id}, written by {who:?} alone");
                        for collection in &collections {
                            assert!(collection.conflicts().iter().all(|refused| refused.id != id));
                        }
                    }
                }
            });
        }
    }
}

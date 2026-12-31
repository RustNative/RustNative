//! Channels and presence, as service contracts every mode uses — a local
//! component, a server-interactive screen, a device.
//!
//! A [`Channel`] carries messages on topics. [`Presence`] says who is on a
//! topic: members join with their metadata, heartbeat to stay, and are
//! dropped when their heartbeats stop (a closed laptop leaves without
//! saying so). [`LocalHub`] implements both in process, and publishes a
//! topic's members on `presence:<topic>` whenever they change.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

/// Publish and subscribe on named topics.
///
/// Sealed: [`LocalHub`] has it. A hub over a network would have to say that it
/// could not send, and to wait.
pub trait Channel: sealed::Sealed + Send + Sync {
    /// Sends `message` to everyone subscribed to `topic`; how many received it.
    fn publish(&self, topic: &str, message: Value) -> usize;
    /// Subscribes to `topic`.
    fn subscribe(&self, topic: &str) -> broadcast::Receiver<Value>;
}

/// Who is on a topic.
///
/// Sealed, as [`Channel`] is.
pub trait Presence: sealed::Sealed + Send + Sync {
    /// `member` joins `topic` with `meta`.
    fn join(&self, topic: &str, member: &str, meta: Value);
    /// `member` is still there. One that was dropped is not brought back: it
    /// has to [`join`](Self::join) again, and [`members`](Self::members) tells
    /// whether it is still among them.
    fn heartbeat(&self, topic: &str, member: &str);
    /// `member` leaves.
    fn leave(&self, topic: &str, member: &str);
    /// The members present now, with their metadata.
    fn members(&self, topic: &str) -> BTreeMap<String, Value>;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::LocalHub {}
}

/// Each topic's members: their metadata and when they were last seen.
type Members = HashMap<String, BTreeMap<String, (Value, Instant)>>;

type Topics = HashMap<String, broadcast::Sender<Value>>;

/// Who is present, and the task that drops who stopped.
#[derive(Default)]
struct Present {
    members: Members,
    watch: Option<JoinHandle<()>>,
}

/// An in-process hub implementing [`Channel`] and [`Presence`].
///
/// A member whose heartbeats stop is dropped, and the others are told, by a
/// task on the tokio runtime `join` was called on. Joined outside a runtime,
/// it is dropped when somebody next asks for the topic's members.
#[derive(Clone)]
pub struct LocalHub {
    topics: Arc<Mutex<Topics>>,
    present: Arc<Mutex<Present>>,
    timeout: Duration,
}

impl LocalHub {
    /// A hub dropping members `timeout` after their last heartbeat.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        Self { topics: Arc::default(), present: Arc::default(), timeout }
    }

    fn topics(&self) -> MutexGuard<'_, Topics> {
        self.topics.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn present(&self) -> MutexGuard<'_, Present> {
        self.present.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells who listens who is on `topic` now. The list is read under the
    /// lock it is sent under, so that the last one sent is the newest.
    fn announce(&self, topic: &str) {
        let topics = &mut *self.topics();
        let (members, _) = self.current(topic);
        let members = Value::Object(members.into_iter().collect());
        send(topics, &format!("presence:{topic}"), members);
    }

    /// The members of `topic`, without those whose heartbeats stopped, and
    /// whether there were such.
    fn current(&self, topic: &str) -> (BTreeMap<String, Value>, bool) {
        let topics = &mut self.present().members;
        let Some(members) = topics.get_mut(topic) else { return (BTreeMap::new(), false) };
        let before = members.len();
        members.retain(|_, (_, seen)| seen.elapsed() < self.timeout);
        let now = members.iter().map(|(name, (meta, _))| (name.clone(), meta.clone())).collect();
        let gone = members.len() < before;
        if members.is_empty() {
            topics.remove(topic);
        }
        (now, gone)
    }

    /// Drops everyone whose heartbeats stopped and tells the others; how long
    /// until the next can be due, or `None` when nobody is left, and then the
    /// task that called this ends.
    fn expire(&self) -> Option<Duration> {
        let mut changed = Vec::new();
        let mut next = None::<Duration>;
        {
            let Present { members: topics, watch } = &mut *self.present();
            topics.retain(|topic, members| {
                let before = members.len();
                members.retain(|_, (_, seen)| {
                    let left =
                        self.timeout.checked_sub(seen.elapsed()).filter(|left| !left.is_zero());
                    next = next.into_iter().chain(left).min();
                    left.is_some()
                });
                if members.len() < before {
                    changed.push(topic.clone());
                }
                !members.is_empty()
            });
            if next.is_none() {
                *watch = None;
            }
        }
        for topic in changed {
            self.announce(&topic);
        }
        next
    }

    /// Has a task call [`Self::expire`] for as long as somebody is present.
    /// It does not keep the hub.
    fn watch(&self, watch: &mut Option<JoinHandle<()>>) {
        if watch.as_ref().is_some_and(|watch| !watch.is_finished()) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let (topics, present) = (Arc::downgrade(&self.topics), Arc::downgrade(&self.present));
        let timeout = self.timeout;
        *watch = Some(runtime.spawn(async move {
            let mut wait = timeout;
            loop {
                tokio::time::sleep(wait.max(Duration::from_millis(1))).await;
                let (Some(topics), Some(present)) = (topics.upgrade(), present.upgrade()) else {
                    return;
                };
                let Some(next) = (Self { topics, present, timeout }).expire() else { return };
                wait = next;
            }
        }));
    }
}

/// Sends `message` to who listens to `topic`; how many.
fn send(topics: &mut Topics, topic: &str, message: Value) -> usize {
    let Some(sender) = topics.get(topic) else { return 0 };
    let received = sender.send(message).unwrap_or(0);
    if received == 0 {
        // Every subscriber has gone: the topic goes too.
        topics.remove(topic);
    }
    received
}

impl Channel for LocalHub {
    fn publish(&self, topic: &str, message: Value) -> usize {
        send(&mut self.topics(), topic, message)
    }

    fn subscribe(&self, topic: &str) -> broadcast::Receiver<Value> {
        let mut topics = self.topics();
        // A topic is kept while someone listens: memory follows the
        // subscribers, not every topic ever named.
        topics.retain(|_, sender| sender.receiver_count() > 0);
        topics.entry(topic.to_owned()).or_insert_with(|| broadcast::channel(256).0).subscribe()
    }
}

impl Presence for LocalHub {
    fn join(&self, topic: &str, member: &str, meta: Value) {
        {
            let Present { members, watch } = &mut *self.present();
            members
                .entry(topic.to_owned())
                .or_default()
                .insert(member.to_owned(), (meta, Instant::now()));
            self.watch(watch);
        }
        self.announce(topic);
    }

    fn heartbeat(&self, topic: &str, member: &str) {
        if let Some(entry) =
            self.present().members.get_mut(topic).and_then(|members| members.get_mut(member))
        {
            entry.1 = Instant::now();
        }
    }

    fn leave(&self, topic: &str, member: &str) {
        if let Some(members) = self.present().members.get_mut(topic) {
            members.remove(member);
        }
        self.announce(topic);
    }

    fn members(&self, topic: &str) -> BTreeMap<String, Value> {
        let (members, gone) = self.current(topic);
        if gone {
            self.announce(topic);
        }
        members
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L9-F34: a topic nobody listens to does not stay in memory.
    #[test]
    fn topics_and_presence_are_dropped_when_nobody_is_left() {
        let hub = LocalHub::new(Duration::from_secs(60));
        for index in 0..100 {
            let topic = format!("room-{index}");
            let receiver = hub.subscribe(&topic);
            assert_eq!(hub.publish(&topic, Value::Null), 1);
            drop(receiver);
            hub.join(&topic, "ada", Value::Null);
            hub.leave(&topic, "ada");
        }
        assert_eq!(hub.publish("never-subscribed", Value::Null), 0);
        let _last = hub.subscribe("last");
        assert_eq!(hub.topics().len(), 1);
        assert!(hub.present().members.is_empty());
    }

    /// Who the next announcement names; it comes, or this fails.
    async fn told(listener: &mut broadcast::Receiver<Value>) -> Vec<String> {
        let said = tokio::time::timeout(Duration::from_secs(10), listener.recv());
        let said = said.await.expect("an announcement within 10 s").unwrap();
        said.as_object().unwrap().keys().cloned().collect()
    }

    // Review of server and sync, 19: a member expired only when somebody
    // asked for the members, and nobody was told.
    #[tokio::test]
    async fn who_listens_is_told_of_a_member_that_went_silent() {
        // Fifty heartbeats long, for a machine that is busy for a while.
        let hub = LocalHub::new(Duration::from_secs(1));
        let mut listener = hub.subscribe("presence:doc");
        hub.join("doc", "ada", Value::Null);
        assert_eq!(told(&mut listener).await, ["ada"]);
        hub.join("doc", "grace", Value::Null);
        assert_eq!(told(&mut listener).await, ["ada", "grace"]);
        let staying = hub.clone();
        let heart = tokio::spawn(async move {
            loop {
                staying.heartbeat("doc", "ada");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        assert_eq!(told(&mut listener).await, ["ada"], "Grace went silent, Ada did not");
        heart.abort();
        assert_eq!(told(&mut listener).await, [""; 0]);
        assert!(hub.present().members.is_empty(), "and nothing is kept of the topic");
        // The task ended with the last member; the next one is watched too.
        hub.join("doc", "eve", Value::Null);
        assert_eq!(told(&mut listener).await, ["eve"]);
        assert_eq!(told(&mut listener).await, [""; 0]);
    }

    #[test]
    fn without_a_runtime_asking_drops_the_silent_and_tells_the_others() {
        let hub = LocalHub::new(Duration::from_secs(3600));
        // The same hub once that hour is over.
        let later = LocalHub { timeout: Duration::ZERO, ..hub.clone() };
        let mut listener = hub.subscribe("presence:doc");
        hub.join("doc", "ada", Value::Null);
        assert_eq!(listener.try_recv().unwrap(), serde_json::json!({ "ada": null }));
        assert_eq!(hub.members("doc").len(), 1);
        assert!(listener.try_recv().is_err(), "nobody went");
        assert!(later.members("doc").is_empty());
        assert_eq!(listener.try_recv().unwrap(), serde_json::json!({}));
        // Whoever is silent for too long before the first list is sent is not
        // in it, and is told of once.
        later.join("doc", "grace", Value::Null);
        assert_eq!(listener.try_recv().unwrap(), serde_json::json!({}));
        assert!(later.members("doc").is_empty());
        assert!(listener.try_recv().is_err(), "it is known");
    }
}

//! The messages that had an idempotency key: each takes effect once, with
//! its answer. The [module documentation](super) says how.

use rustnative_server::deferred::WINDOW;
use serde::{Deserialize, Serialize};

use super::{AlarmClock, EdgeAnswer};
use crate::actor::{StorageError, Unsaved};
use crate::clock::ms_i64;

/// How many keys an actor keeps. The oldest is forgotten for a new one.
pub const KEYS: usize = 256;

/// The largest reply that is kept to be given again, in bytes.
pub const REPLY_BYTES: usize = 64 * 1024;

/// The name of an actor's record among its notes; a kept answer has the
/// [`name`] of its key.
const RECORD: &str = "";

/// The format of what is stored here (`docs/formats.md`); any other is refused,
/// not overwritten.
const FORMAT: u32 = 1;

/// A stored value and its format.
#[derive(Serialize, Deserialize)]
struct Note<T> {
    format: u32,
    #[serde(flatten)]
    note: T,
}

/// The format alone, read before the rest.
#[derive(Deserialize)]
struct Format {
    format: u32,
}

/// What an actor's keys are, and the message whose effect is stored here and
/// not yet everywhere.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Record {
    /// Each key kept, the oldest first, and when it ran. In the record, as a
    /// store lists names without times.
    keys: Vec<(String, i64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    done: Option<Done>,
}

/// A message that has run.
#[derive(Debug, Serialize, Deserialize)]
struct Done {
    key: String,
    kept: Kept,
    /// What it stored, and the alarm it set.
    effect: Unsaved,
    /// The keys forgotten for it.
    forget: Vec<String>,
}

/// The answer to a message that has run.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Kept {
    /// Of the message: the same key with another one is refused.
    digest: [u8; 32],
    status: u16,
    /// `None` where it cannot be given again.
    reply: Option<String>,
}

impl Kept {
    pub(super) const fn new(digest: [u8; 32], status: u16, reply: Option<String>) -> Self {
        Self { digest, status, reply }
    }

    /// The answer to a repeat whose message has the digest `digest`.
    pub(super) fn answer(self, digest: &[u8; 32]) -> EdgeAnswer {
        if self.digest != *digest {
            return EdgeAnswer::error(422, "this idempotency key was used for another message");
        }
        let answer = match self.reply {
            Some(reply) => EdgeAnswer::new(self.status, reply),
            None => EdgeAnswer::error(
                409,
                "this message was handled before, and its reply cannot be given again",
            ),
        };
        answer.ran(self.status)
    }
}

/// Whether `key` can be one, as the server has it.
pub(super) fn is_key(key: &str) -> bool {
    (1..=128).contains(&key.len()) && key.bytes().all(|byte| (b' '..=b'~').contains(&byte))
}

/// What stands for `key` in the store. The client chooses the key: as a name
/// it could be longer than the store takes, or hold `/`.
pub(super) fn name(key: &str) -> String {
    let digest = rustnative_server::deferred::fingerprint("KEY", key, "", &[]);
    let digits = digest.iter().flat_map(|byte| [byte >> 4, byte & 15]);
    digits.filter_map(|digit| char::from_digit(digit.into(), 16)).collect()
}

fn encoded(note: &impl Serialize) -> Result<String, StorageError> {
    serde_json::to_string(&Note { format: FORMAT, note })
        .map_err(|error| StorageError(error.to_string().into()))
}

async fn read<T: serde::de::DeserializeOwned>(
    backend: &dyn AlarmClock,
    actor: &str,
    name: &str,
) -> Result<Option<T>, StorageError> {
    let Some(text) = backend.noted(actor, name).await? else { return Ok(None) };
    let unread = |error: &serde_json::Error| {
        StorageError(
            format!(
                "what is kept of a message with a key: {}",
                rustnative_core::log::json_error(error)
            )
            .into(),
        )
    };
    let Format { format } = serde_json::from_str(&text).map_err(|error| unread(&error))?;
    if format != FORMAT {
        let why = format!(
            "what is kept of a message with a key is in format {format}, and this program reads \
             {FORMAT}"
        );
        return Err(StorageError(why.into()));
    }
    let Note { note, .. } = serde_json::from_str(&text).map_err(|error| unread(&error))?;
    Ok(Some(note))
}

/// `actor`'s record, once what its last message with a key did is stored
/// everywhere. Every request for the actor begins with this.
pub(super) async fn recover(backend: &dyn AlarmClock, actor: &str) -> Result<Record, StorageError> {
    let mut record: Record = read(backend, actor, RECORD).await?.unwrap_or_default();
    finish(backend, actor, &mut record).await?;
    Ok(record)
}

/// The answer kept of `key`, if it has run.
pub(super) async fn kept(
    backend: &dyn AlarmClock,
    actor: &str,
    key: &str,
) -> Result<Option<Kept>, StorageError> {
    read(backend, actor, key).await
}

/// Copies what `record` holds of a message to where it belongs. Done again
/// after it was cut off, it writes the same: nothing ran in between.
async fn finish(
    backend: &dyn AlarmClock,
    actor: &str,
    record: &mut Record,
) -> Result<(), StorageError> {
    let Some(done) = &record.done else { return Ok(()) };
    // First, as only the store tells the host's scheduler of it.
    if let Some(at) = done.effect.alarm {
        backend.set_alarm(actor, at).await?;
    }
    for (key, value) in &done.effect.values {
        backend.put(actor, key, value).await?;
    }
    backend.note(actor, &done.key, Some(&encoded(&done.kept)?)).await?;
    for key in &done.forget {
        // Not an error of the actor's: an answer that stays behind is given
        // to a repeat, and a store that refuses only this would stop it.
        if let Err(failure) = backend.note(actor, key, None).await {
            rustnative_core::log::error(&format!(
                "rustnative-durable: the answer kept for a forgotten key of actor {actor:?} stays \
                 in the store ({failure})"
            ));
        }
    }
    record.done = None;
    backend.note(actor, RECORD, Some(&encoded(record)?)).await
}

/// Stores that the message with `key` had `effect` and was answered with
/// `kept`, in one write. Whether that forgot a key a client may still send.
///
/// # Errors
///
/// The store refused that write: the message has had no effect.
pub(super) async fn commit(
    backend: &dyn AlarmClock,
    actor: &str,
    mut record: Record,
    key: &str,
    kept: Kept,
    effect: Unsaved,
    now: i64,
) -> Result<bool, StorageError> {
    let (forget, early) = make_room(&mut record.keys, now);
    record.keys.push((key.to_owned(), now));
    record.done = Some(Done { key: key.to_owned(), kept, effect, forget });
    backend.note(actor, RECORD, Some(&encoded(&record)?)).await?;
    if early {
        rustnative_core::log::error(&format!(
            "rustnative-durable: actor {actor:?} had {KEYS} messages with a key within a day; \
             the oldest key is forgotten, and its message would run again if it were sent again"
        ));
    }
    // It has happened; the next request finishes what fails from here on.
    if let Err(failure) = finish(backend, actor, &mut record).await {
        rustnative_core::log::error(&format!(
            "rustnative-durable: what a message did to actor {actor:?} is stored, and is copied \
             to its place by the next request ({failure})"
        ));
    }
    Ok(early)
}

/// Takes the keys out of `keys` that no client sends any more, and as many of
/// the oldest as one more needs. The second is whether there were any of
/// those.
fn make_room(keys: &mut Vec<(String, i64)>, now: i64) -> (Vec<String>, bool) {
    let window = ms_i64(WINDOW);
    let mut forget = Vec::new();
    // By how long ago, not by the order: the clock may have been set.
    keys.retain(|(key, at)| {
        let lapsed = now.saturating_sub(*at) > window;
        if lapsed {
            forget.push(key.clone());
        }
        !lapsed
    });
    let early = (keys.len() + 1).saturating_sub(KEYS);
    forget.extend(keys.drain(..early).map(|(key, _)| key));
    (forget, early > 0)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use rustnative_server::deferred::{FIRST_STATUS, FORGOT, REPLAYED};
    use rustnative_server::serverless::block_on;

    use super::super::{EdgeRequest, answer};
    use super::*;
    use crate::{Actor, ActorContext, Backend, Storage};

    /// A store that takes `left` more writes and then none (its process has
    /// stopped), and no value larger than `largest`; `keeps` deletes nothing.
    /// It fails to read the value at `unread`.
    struct Store {
        values: Mutex<BTreeMap<String, String>>,
        left: Mutex<usize>,
        largest: usize,
        keeps: bool,
        unread: Mutex<&'static str>,
    }

    impl Store {
        fn new(largest: usize) -> Arc<Self> {
            let left = Mutex::new(usize::MAX);
            let (values, unread) = Default::default();
            Arc::new(Self { values, left, largest, keeps: false, unread })
        }

        /// A store that refuses every delete.
        fn keeping() -> Arc<Self> {
            let left = Mutex::new(usize::MAX);
            let (values, unread) = Default::default();
            Arc::new(Self { values, left, largest: usize::MAX, keeps: true, unread })
        }

        /// This store as it is, taking `left` more writes.
        fn stopping_after(&self, left: usize) -> Arc<Self> {
            let values = Mutex::new(self.values.lock().unwrap().clone());
            Arc::new(Self {
                values,
                left: Mutex::new(left),
                largest: self.largest,
                keeps: self.keeps,
                unread: Mutex::default(),
            })
        }

        fn write(&self, key: String, value: Option<&str>) -> Result<(), StorageError> {
            let mut left = self.left.lock().unwrap();
            if *left == 0 {
                return Err(StorageError("stopped".into()));
            }
            if self.keeps && value.is_none() {
                return Err(StorageError("this store deletes nothing".into()));
            }
            if value.is_some_and(|value| value.len() > self.largest) {
                return Err(StorageError("the value is too large".into()));
            }
            *left -= 1;
            let mut values = self.values.lock().unwrap();
            match value {
                Some(value) => values.insert(key, value.to_owned()),
                None => values.remove(&key),
            };
            Ok(())
        }

        fn read(&self, key: &str) -> Option<String> {
            self.values.lock().unwrap().get(key).cloned()
        }

        fn count(&self, key: &str) -> u32 {
            self.read(&format!("actor/a/{key}")).map_or(0, |count| count.parse().unwrap())
        }
    }

    #[async_trait::async_trait]
    impl Backend for Store {
        async fn get(&self, actor: &str, key: &str) -> Result<Option<String>, StorageError> {
            Ok(self.read(&format!("actor/{actor}/{key}")))
        }
        async fn put(&self, actor: &str, key: &str, value: &str) -> Result<(), StorageError> {
            self.write(format!("actor/{actor}/{key}"), Some(value))
        }
        async fn set_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError> {
            self.write(format!("alarm/{actor}"), Some(&at.to_string()))
        }
    }

    #[async_trait::async_trait]
    impl AlarmClock for Store {
        async fn due_alarm(&self, actor: &str, now: i64) -> Result<Option<i64>, StorageError> {
            let at = self.read(&format!("alarm/{actor}")).map(|at| at.parse().unwrap());
            Ok(at.filter(|at| *at <= now))
        }
        async fn finish_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError> {
            let key = format!("alarm/{actor}");
            if self.read(&key) == Some(at.to_string()) { self.write(key, None) } else { Ok(()) }
        }
        async fn noted(&self, actor: &str, name: &str) -> Result<Option<String>, StorageError> {
            let key = format!("replay/{actor}/{name}");
            if *self.unread.lock().unwrap() == key {
                return Err(StorageError("the host did not answer".into()));
            }
            Ok(self.read(&key))
        }
        async fn note(
            &self,
            actor: &str,
            name: &str,
            note: Option<&str>,
        ) -> Result<(), StorageError> {
            // As a store that is asked over a network: other tasks run.
            tokio::task::yield_now().await;
            self.write(format!("replay/{actor}/{name}"), note)
        }
        fn as_backend(self: Arc<Self>) -> Arc<dyn Backend> {
            self
        }
    }

    /// Counts each word it is sent, twice over, and sets an alarm; replies
    /// with the count. `large` has a reply too large to keep, and `odd` one
    /// that JSON cannot hold.
    struct Words(Storage);

    impl Words {
        async fn count(&self, word: &str) -> u32 {
            let mut count = 0;
            for copy in ["one", "two"] {
                let key = format!("{copy} {word}");
                count = self.0.get::<u32>(&key).await.unwrap().unwrap_or_default() + 1;
                // One that is refused is not stored: the store has stopped.
                drop(self.0.put(&key, &count).await);
            }
            count
        }
    }

    #[derive(serde::Serialize)]
    #[serde(untagged)]
    enum Reply {
        Count(u32),
        Large(String),
        Odd(BTreeMap<(u8, u8), u8>),
    }

    #[async_trait::async_trait]
    impl Actor for Words {
        type Message = String;
        type Reply = Reply;
        async fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
            Ok(Self(storage.clone()))
        }
        async fn handle(&mut self, word: String, context: &ActorContext) -> Reply {
            let count = self.count(&word).await;
            drop(context.set_alarm(std::time::Duration::ZERO).await);
            match word.as_str() {
                "large" => Reply::Large("x".repeat(REPLY_BYTES)),
                "odd" => Reply::Odd(BTreeMap::from([((1, 2), 3)])),
                _ => Reply::Count(count),
            }
        }
        async fn alarm(&mut self, _: &ActorContext) {
            self.count("alarm").await;
        }
    }

    fn send(store: &Arc<Store>, path: &str, word: &str, key: Option<&str>) -> EdgeAnswer {
        let backend: Arc<dyn AlarmClock> = store.clone();
        let body = serde_json::to_vec(word).unwrap();
        let request =
            EdgeRequest { method: "POST", path, authorization: Some("ada"), key, body: &body };
        answer::<Words>(&backend, "/actors/", &request, &|_, who| Ok(who == Some("ada")))
    }

    fn message(store: &Arc<Store>, word: &str, key: Option<&str>) -> EdgeAnswer {
        send(store, "/actors/a", word, key)
    }

    fn header<'a>(answer: &'a EdgeAnswer, name: &str) -> Option<&'a str> {
        let mut headers = answer.headers.iter();
        headers.find(|(named, _)| *named == name).map(|(_, value)| value.as_str())
    }

    #[test]
    fn a_message_sent_again_under_its_key_runs_once_and_gets_the_first_answer() {
        let store = Store::new(usize::MAX);
        let first = message(&store, "tea", Some("k-1"));
        assert_eq!((first.status, first.body.as_str()), (200, "1"));
        assert_eq!(first.headers, []);
        message(&store, "tea", Some("k-2"));
        message(&store, "tea", None);
        assert_eq!(store.count("one tea"), 3, "another key, or none, is another message");

        let again = message(&store, "tea", Some("k-1"));
        assert_eq!((again.status, again.body.as_str()), (200, "1"));
        assert_eq!(header(&again, REPLAYED), Some("1"));
        assert_eq!(header(&again, FIRST_STATUS), Some("200"));
        // The same key for something else is neither run nor answered.
        assert_eq!(message(&store, "salt", Some("k-1")).status, 422);
        assert_eq!((store.count("one tea"), store.count("one salt")), (3, 0));
        // Another actor has keys of its own.
        assert_eq!(send(&store, "/actors/b", "tea", Some("k-1")).headers, []);

        let long = "k".repeat(129);
        for key in ["", "k\n1", "ké", &long] {
            assert_eq!(message(&store, "tea", Some(key)).status, 400, "{key:?}");
        }
        assert_eq!(store.count("one tea"), 3);
    }

    // A read that failed looked like "no record": the message ran again, and
    // its record was written over.
    #[test]
    fn a_record_that_cannot_be_read_is_not_a_message_that_never_ran() {
        let store = Store::new(usize::MAX);
        assert_eq!(message(&store, "tea", Some("k")).body, "1");
        let stored = store.values.lock().unwrap().clone();
        let kept: &'static str = format!("replay/a/{}", name("k")).leak();
        for unread in ["replay/a/", kept] {
            *store.unread.lock().unwrap() = unread;
            let again = message(&store, "tea", Some("k"));
            assert_eq!(again.status, 503, "{unread}: {}", again.body);
            assert_eq!(*store.values.lock().unwrap(), stored, "{unread}: nothing is written");
        }
        // Nor does any other request go by a record it could not read.
        *store.unread.lock().unwrap() = "replay/a/";
        assert_eq!(message(&store, "tea", Some("new")).status, 503);
        assert_eq!(message(&store, "tea", None).status, 503);
        assert_eq!(send(&store, "/actors/a/alarm", "", None).status, 503);
        assert_eq!(*store.values.lock().unwrap(), stored);

        *store.unread.lock().unwrap() = "";
        let again = message(&store, "tea", Some("k"));
        assert_eq!((again.status, again.body.as_str()), (200, "1"));
        assert_eq!(header(&again, REPLAYED), Some("1"));
    }

    #[test]
    fn a_store_that_does_not_delete_does_not_stop_the_actor() {
        let store = Store::keeping();
        for number in 0..=KEYS {
            message(&store, "tea", Some(&number.to_string()));
        }
        // The first key is forgotten, and its answer is still there.
        let next = message(&store, "tea", None);
        assert_eq!((next.status, next.body), (200, (KEYS + 2).to_string()));
        let again = message(&store, "tea", Some("0"));
        assert_eq!((again.status, again.body.as_str()), (200, "1"));
        assert_eq!(header(&again, REPLAYED), Some("1"));
    }

    /// Leaves a task behind that goes on writing.
    struct Leaves;

    #[async_trait::async_trait]
    impl Actor for Leaves {
        type Message = ();
        type Reply = ();
        async fn start(_: &str, _: &Storage) -> Result<Self, StorageError> {
            Ok(Self)
        }
        async fn handle(&mut self, (): (), context: &ActorContext) {
            context.storage().put("in time", &1).await.unwrap();
            let storage = context.storage().clone();
            tokio::spawn(async move {
                loop {
                    drop(storage.put("late", &1).await);
                    tokio::task::yield_now().await;
                }
            });
        }
    }

    // The answer is stored while other tasks run: what one wrote then was
    // stored beside the one write, and before it.
    #[test]
    fn a_task_the_handler_left_behind_writes_nothing_beside_the_one_write() {
        let store = Store::new(usize::MAX);
        let backend: Arc<dyn AlarmClock> = store.clone();
        let request = EdgeRequest {
            method: "POST",
            path: "/actors/a",
            authorization: None,
            key: Some("k-1"),
            body: b"null",
        };
        let sent = answer::<Leaves>(&backend, "/actors/", &request, &|_, _| Ok(true));
        assert_eq!((sent.status, store.count("in time")), (200, 1));
        assert_eq!(store.read("actor/a/late"), None);
    }

    // As it was sent, it was a part of a name in the store: `/` and all.
    #[test]
    fn a_key_is_in_the_store_as_a_name_of_one_form() {
        let store = Store::new(usize::MAX);
        let long = "k".repeat(128);
        for key in ["../b/k", &long] {
            assert_eq!(message(&store, "tea", Some(key)).status, 200);
            assert_eq!(header(&message(&store, "tea", Some(key)), REPLAYED), Some("1"));
        }
        let names = store.values.lock().unwrap().clone().into_iter();
        let names: Vec<_> =
            names.filter_map(|(key, _)| Some(key.strip_prefix("replay/a/")?.to_owned())).collect();
        assert_eq!(names.len(), 3, "the record and two answers: {names:?}");
        for name in names.iter().filter(|name| !name.is_empty()) {
            assert!(name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
        }
    }

    #[test]
    fn a_kept_answer_is_only_for_who_may_send_to_the_actor() {
        let store = Store::new(usize::MAX);
        message(&store, "tea", Some("k-1"));
        let backend: Arc<dyn AlarmClock> = store;
        let eve = EdgeRequest {
            method: "POST",
            path: "/actors/a",
            authorization: Some("eve"),
            key: Some("k-1"),
            body: br#""tea""#,
        };
        let refused = answer::<Words>(&backend, "/actors/", &eve, &|_, who| Ok(who == Some("ada")));
        assert_eq!((refused.status, refused.headers), (403, vec![]));
    }

    #[test]
    fn a_reply_that_is_not_kept_is_not_a_reason_to_run_the_message_again() {
        for (word, first_status) in [("large", 200), ("odd", 500)] {
            let store = Store::new(usize::MAX);
            assert_eq!(message(&store, word, Some("k-1")).status, first_status, "{word}");
            let again = message(&store, word, Some("k-1"));
            assert_eq!(again.status, 409, "{word}");
            assert_eq!(header(&again, REPLAYED), Some("1"), "{word}");
            let first = first_status.to_string();
            assert_eq!(header(&again, FIRST_STATUS), Some(first.as_str()), "{word}");
            assert_eq!(store.count(&format!("one {word}")), 1);
        }
    }

    /// More writes than one message of [`Words`] makes.
    const MANY: usize = 50;

    /// The store is stopped after each single write of the message, and then
    /// after each single write of whatever comes next, which finishes the
    /// copying: a repeat, an alarm, or a message with no key or another one.
    #[test]
    fn a_message_with_a_key_has_its_effect_once_wherever_the_store_stops() {
        type Next = fn(&Arc<Store>) -> EdgeAnswer;
        let nexts: [(&str, Next); 4] = [
            ("the repeat", |store| message(store, "tea", Some("k-1"))),
            ("the alarm", |store| send(store, "/actors/a/alarm", "", None)),
            ("no key", |store| message(store, "salt", None)),
            ("another key", |store| message(store, "salt", Some("k-2"))),
        ];
        let before = Store::new(usize::MAX);
        message(&before, "milk", None);
        send(&before, "/actors/a/alarm", "", None);
        assert_eq!((before.count("one alarm"), before.read("alarm/a")), (1, None));
        let mut committed = 0;
        for (name, next) in nexts {
            for first in 0.. {
                assert!(first < MANY, "{name}: the message writes without an end");
                let store = before.stopping_after(first);
                let sent = message(&store, "tea", Some("k-1"));
                let whole = *store.left.lock().unwrap() > 0;
                assert_eq!(sent.status == 200, first > 0, "{first}: {sent:?}");
                committed += usize::from(first > 0);
                for second in 0.. {
                    assert!(second < MANY, "{name}: it writes without an end");
                    let at = format!("{name}, stopped after {first} and {second} writes");
                    let cut = store.stopping_after(second);
                    next(&cut);
                    let ended = *cut.left.lock().unwrap() > 0;
                    let store = cut.stopping_after(usize::MAX);
                    // An alarm that was set is not lost, whoever comes first.
                    let fired = send(&store, "/actors/a/alarm", "", None);
                    assert_eq!(fired.status, 200, "{at}: {fired:?}");
                    assert!(first == 0 || store.count("one alarm") > 1, "{at}");
                    // The client had no answer, or lost it.
                    let again = message(&store, "tea", Some("k-1"));
                    assert_eq!((again.status, again.body.as_str()), (200, "1"), "{at}");
                    assert_eq!((store.count("one tea"), store.count("two tea")), (1, 1), "{at}");
                    let record = store.read("replay/a/").unwrap();
                    assert!(!record.contains("done"), "{at}: {record}");
                    if ended {
                        break;
                    }
                }
                if whole {
                    break;
                }
            }
        }
        assert!(committed > 4 * 4, "each write was a place to stop: {committed}");
    }

    /// It would read a count from before the copying, and the copying would then
    /// put back the older one over what it stored.
    #[test]
    fn a_message_without_a_key_goes_on_from_the_one_before_wherever_that_stopped() {
        for first in 1..MANY {
            let cut = Store::new(usize::MAX).stopping_after(first);
            assert_eq!(message(&cut, "tea", Some("k-1")).status, 200);
            let whole = *cut.left.lock().unwrap() > 0;
            let store = cut.stopping_after(usize::MAX);
            let at = format!("stopped after {first} writes");
            assert_eq!(message(&store, "tea", None).body, "2", "{at}");
            assert_eq!(message(&store, "tea", Some("k-1")).body, "1", "{at}");
            assert_eq!((store.count("one tea"), store.count("two tea")), (2, 2), "{at}");
            if whole {
                assert!(first > 4, "each write was a place to stop: {first}");
                return;
            }
        }
        panic!("the message writes without an end");
    }

    #[test]
    fn a_message_whose_writes_do_not_fit_in_one_value_has_no_effect() {
        let store = Store::new(100);
        // Each write by itself fits.
        assert_eq!(message(&store, "tea", None).status, 200);
        let values = store.values.lock().unwrap().clone();
        for _ in 0..2 {
            let refused = message(&store, "tea", Some("k-1"));
            assert_eq!(refused.status, 503);
            assert!(refused.body.contains("too large"), "{}", refused.body);
            assert_eq!(refused.headers, [], "it may be sent again");
            assert_eq!(*store.values.lock().unwrap(), values);
        }
        assert_eq!(message(&store, "tea", None).body, "2", "the actor goes on");
    }

    #[test]
    fn an_actor_keeps_a_bounded_number_of_keys_and_forgets_the_oldest() {
        let store = Store::new(usize::MAX);
        let key = |index: usize| format!("k-{index}");
        for index in 0..KEYS {
            assert_eq!(message(&store, "tea", Some(&key(index))).headers, [], "{index}");
        }
        let one_more = message(&store, "tea", Some(&key(KEYS)));
        assert_eq!(header(&one_more, FORGOT), Some("1"));
        let kept = store
            .values
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with("replay/a/") && *key != "replay/a/")
            .count();
        assert_eq!(kept, KEYS);
        assert!(store.read(&format!("replay/a/{}", name("k-0"))).is_none());
        assert_eq!(header(&message(&store, "tea", Some("k-1")), REPLAYED), Some("1"));
    }

    /// The frozen form: a record whose message is not copied yet.
    const V1: &str = include_str!("../../tests/fixtures/edge-replay/v1.json");

    #[test]
    fn the_frozen_record_of_a_message_with_a_key_still_loads() {
        let store = Store::new(usize::MAX);
        block_on(store.note("a", RECORD, Some(V1.trim()))).unwrap();
        let again = message(&store, "tea", Some("k-1"));
        assert_eq!((again.status, again.body.as_str()), (200, "1"));
        assert_eq!(header(&again, REPLAYED), Some("1"));
        assert_eq!((store.count("one tea"), store.count("two tea")), (1, 1));
        // This version writes it so.
        let written: serde_json::Value =
            serde_json::from_str(&store.read("replay/a/").unwrap()).unwrap();
        let mut frozen: serde_json::Value = serde_json::from_str(V1).unwrap();
        frozen.as_object_mut().unwrap().remove("done");
        assert_eq!(written, frozen);
    }

    #[test]
    fn a_record_of_a_later_format_is_refused_and_kept() {
        let store = Store::new(usize::MAX);
        block_on(store.note("a", RECORD, Some(r#"{"format":2,"keys":"other"}"#))).unwrap();
        let values = store.values.lock().unwrap().clone();
        for key in [Some("k-1"), None] {
            let refused = message(&store, "tea", key);
            assert_eq!(refused.status, 503);
            assert!(refused.body.contains("format 2"), "{}", refused.body);
        }
        assert_eq!(send(&store, "/actors/a/alarm", "", None).status, 503);
        assert_eq!(*store.values.lock().unwrap(), values);
    }

    #[test]
    fn a_key_is_forgotten_once_no_client_sends_it_any_more() {
        let window = ms_i64(WINDOW);
        let mut keys = vec![("old".to_owned(), 0), ("new".to_owned(), 1)];
        assert_eq!(make_room(&mut keys, window), (vec![], false));
        assert_eq!(make_room(&mut keys, window + 1), (vec!["old".to_owned()], false));
        assert_eq!(keys, [("new".to_owned(), 1)]);
        // A clock set back forgets nothing.
        assert_eq!(make_room(&mut keys, -window), (vec![], false));
    }
}

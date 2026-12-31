//! Messaging with stated semantics: delivery guarantee per message
//! ([`QoS`]), retained values, a last will, and persistent sessions.
//!
//! [`Broker`] holds the semantics; [`LocalBus`] is one attachment of a
//! client to it (in the same process, or the broker's side of an MQTT
//! connection), and `mqtt` carries the same broker over MQTT 3.1.1.
//!
//! A session belongs to the [`Principal`] that created it, and to its
//! newest attachment: an older connection under the same client id is
//! ended by the newer one and can no longer change the session. What the
//! broker holds is bounded ([`BrokerLimits`]). It does not ask who may
//! subscribe to what: [`crate::mqtt::MqttServer`] does, for its clients, also
//! as one resumes a session. A filter that is refused then is taken from the
//! session, and what was held for it is dropped and counted
//! ([`Broker::dropped`]).
//!
//! # A subscriber that falls behind
//!
//! Each session's connection has a bounded buffer. A publisher whose
//! message finds it full at `QoS` 1 or 2 waits for room
//! ([`LocalBus::publish_waiting`], which the MQTT broker uses before it
//! acknowledges), so a slow subscriber slows its publishers instead of
//! losing what they were told was delivered. A subscriber that takes
//! nothing for [`BrokerLimits::max_delivery_wait`] is disconnected: a
//! persistent session keeps the message in its queue for its return. The
//! queue itself is bounded; past it a message is dropped for that session
//! and counted ([`Broker::dropped`]), as is a message for a clean session
//! that was disconnected for falling behind, an at-most-once message
//! that finds the buffer full, and one that MQTT cannot carry (a topic past
//! 65 535 bytes, published by the server itself).
//!
//! The retained values of a new subscription take no room in the buffer: they
//! are read one at a time, in turn with what is in it ([`Incoming`]). One that
//! is replaced before it was read comes as the new message only, so where that
//! one is dropped, nothing comes for its topic: an at-most-once message to a
//! full buffer, or to a session that is away.
//!
//! Migration, 2026-12: a [`LocalBus`] that is dropped is detached, as by
//! [`LocalBus::vanish`]; before, its session stayed attached for ever. End
//! one with [`LocalBus::disconnect`] when its will must not be published, and
//! keep it for as long as its `incoming` is read: the receiver can no longer
//! be moved out of it. It is an [`Incoming`] in place of tokio's receiver, with
//! the same `recv` and `try_recv`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::convert::Infallible;
use std::ops::{Bound, ControlFlow};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, mpsc};

/// How hard a message is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QoS {
    /// Once or not at all.
    AtMostOnce,
    /// At least once; duplicates possible.
    AtLeastOnce,
    /// Exactly once, to a client that remembers its packet ids across
    /// connections. [`crate::mqtt::MqttClient`] does not: with it this holds
    /// within one connection, and a command that must not run twice needs an
    /// id of its own.
    ExactlyOnce,
}

impl QoS {
    /// The MQTT level.
    #[must_use]
    pub const fn level(self) -> u8 {
        match self {
            Self::AtMostOnce => 0,
            Self::AtLeastOnce => 1,
            Self::ExactlyOnce => 2,
        }
    }

    /// From an MQTT level.
    #[must_use]
    pub const fn from_level(level: u8) -> Option<Self> {
        match level {
            0 => Some(Self::AtMostOnce),
            1 => Some(Self::AtLeastOnce),
            2 => Some(Self::ExactlyOnce),
            _ => None,
        }
    }
}

/// A message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusMessage {
    /// Its topic.
    pub topic: String,
    /// Its payload.
    pub payload: Vec<u8>,
    /// Its delivery guarantee.
    pub qos: QoS,
    /// Whether the broker keeps it as the topic's current value.
    pub retain: bool,
}

/// What a client says when it connects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connect {
    /// Its identity (the session's key).
    pub client_id: String,
    /// Whether the broker forgets its session on disconnect.
    pub clean_session: bool,
    /// Published for it if it disconnects without saying so.
    pub will: Option<BusMessage>,
}

/// Whether `filter` (with `+` and `#` wildcards) matches `topic`. A
/// filter whose first level is a wildcard does not match a topic that
/// starts with `$` (MQTT 3.1.1 §4.7.2).
#[must_use]
pub fn topic_matches(filter: &str, topic: &str) -> bool {
    if topic.starts_with('$') && (filter.starts_with('+') || filter.starts_with('#')) {
        return false;
    }
    let mut filter = filter.split('/');
    let mut topic = topic.split('/');
    loop {
        match (filter.next(), topic.next()) {
            (Some("#"), _) | (None, None) => return true,
            (Some(expected), Some(actual)) if expected == "+" || expected == actual => {}
            _ => return false,
        }
    }
}

/// Who a client is, as the server established it (for MQTT, the
/// [`crate::mqtt::Authority`] decides it from `CONNECT`). A session
/// belongs to the principal that created it: a client id one principal
/// holds cannot be attached, or its session taken over, by another. The
/// built-in principals ([`Principal::local`], [`Principal::anonymous`])
/// are never equal to a named one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Principal(Kind);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Kind {
    Local,
    Anonymous,
    Named(String),
}

impl Principal {
    /// A principal an authority named, such as a user.
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self(Kind::Named(name.into()))
    }

    /// The principal of every [`LocalBus::connect`]: code in this process.
    #[must_use]
    pub fn local() -> Self {
        Self(Kind::Local)
    }

    /// The principal of a client nobody authenticated.
    #[must_use]
    pub fn anonymous() -> Self {
        Self(Kind::Anonymous)
    }

    /// The name of a [`Principal::named`] principal.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match &self.0 {
            Kind::Named(name) => Some(name),
            Kind::Local | Kind::Anonymous => None,
        }
    }
}

/// Why [`Broker::attach`] refused a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refused {
    /// The client id is empty.
    EmptyClientId,
    /// Another principal holds a session under this client id.
    TakenByAnother,
    /// The broker holds [`BrokerLimits::max_sessions`] sessions already.
    TooManySessions,
    /// The principal holds [`BrokerLimits::max_sessions_per_principal`]
    /// sessions already; or all clients that nobody authenticated together,
    /// [`BrokerLimits::max_anonymous_sessions`].
    TooManySessionsForPrincipal,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::EmptyClientId => "the client id is empty",
            Self::TakenByAnother => "another principal holds this client id",
            Self::TooManySessions => "the broker holds as many sessions as it allows",
            Self::TooManySessionsForPrincipal => "the principal holds as many sessions as it may",
        })
    }
}

impl std::error::Error for Refused {}

/// What a broker holds at most. Each bound counts messages, sessions, or
/// filters, not bytes; one message is bounded by its transport (for MQTT,
/// [`crate::mqtt::MqttLimits::max_packet_size`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrokerLimits {
    /// Sessions, online or persistent (default 10 000); a new client id
    /// past it is refused ([`Refused::TooManySessions`]).
    pub max_sessions: usize,
    /// Sessions one named principal may hold (default 100); one more is
    /// refused ([`Refused::TooManySessionsForPrincipal`]), so one user cannot
    /// fill every slot. [`Principal::local`], the program's own buses, is no
    /// user: only [`Self::max_sessions`] bounds it.
    pub max_sessions_per_principal: usize,
    /// Sessions that all clients nobody authenticated ([`Principal::anonymous`])
    /// may hold together (default 5 000); one more is refused as for a user. Any
    /// of them can make as many, under names of its choice: keep it below
    /// [`Self::max_sessions`], or they leave no place for users and the program.
    pub max_anonymous_sessions: usize,
    /// How long a persistent session is kept while nobody is attached
    /// (default 7 days); then it is forgotten with its queue.
    pub session_expiry: Duration,
    /// Messages buffered for one session: its connection's buffer, and
    /// separately its queue while it is away, with what it had not
    /// acknowledged (default 1 000 each). See the module docs for what
    /// happens past it.
    pub max_queued: usize,
    /// How long one publish waits for room in its subscribers' buffers,
    /// all of them together, before those still full are disconnected
    /// (default 5 s).
    pub max_delivery_wait: Duration,
    /// Topics with a retained value (default 10 000). A retained message
    /// for a new topic past it is delivered but not retained.
    pub max_retained: usize,
    /// Filters one session may subscribe to (default 1 000); one more is
    /// refused ([`LocalBus::subscribe`] returns `false`).
    pub max_subscriptions: usize,
}

impl Default for BrokerLimits {
    fn default() -> Self {
        Self {
            max_sessions: 10_000,
            max_sessions_per_principal: 100,
            max_anonymous_sessions: 5_000,
            session_expiry: Duration::from_hours(168),
            max_queued: 1_000,
            max_delivery_wait: Duration::from_secs(5),
            max_retained: 10_000,
            max_subscriptions: 1_000,
        }
    }
}

struct Session {
    /// Which session this is, of all that ever had its client id. What was on
    /// its way to one is not another's, who may have the id by now (L9-F47).
    identity: u64,
    owner: Principal,
    /// Which attachment owns the session now. Subscribing, releasing an
    /// exactly-once id, and teardown (the will, forgetting a clean
    /// session) act only for this attachment, so an older connection's
    /// teardown cannot touch a newer one (L9-F47).
    generation: u64,
    subscriptions: BTreeMap<String, QoS>,
    /// The filters taken from it since it asked for them, as its owner may not
    /// have them any more. An older attachment may still hand back what it had
    /// for one ([`Session::may_not_have`]).
    withdrawn: BTreeSet<String>,
    /// The subscriptions, by filter, whose retained values are not all read.
    catching_up: BTreeMap<String, CatchUp>,
    queued: VecDeque<BusMessage>,
    online: Option<mpsc::Sender<BusMessage>>,
    /// Ends the current attachment's connection (it was taken over, or
    /// fell behind) even while it waits for acknowledgements.
    kick: Arc<Notify>,
    /// When the last attachment left (for [`BrokerLimits::session_expiry`]).
    away_since: Option<Instant>,
    will: Option<BusMessage>,
    clean: bool,
    /// Exactly-once packet ids received and not yet released (`PUBREL`).
    awaiting_release: BTreeSet<u16>,
    /// What was sent over MQTT and is not acknowledged. The session holds it
    /// and not the connection: the next one repeats it under the same ids,
    /// by which the client knows what it has already (MQTT 3.1.1 §4.4).
    inflight: Inflight,
    dropped: u64,
}

/// How far a subscription is with the values that were retained before it. They
/// are looked up as they are read: a copy of each beforehand would be as many
/// messages as the broker retains, for every filter that anyone names.
struct CatchUp {
    qos: QoS,
    /// The values retained after this one come as messages of their own.
    until: u64,
    /// The topic of the last one read.
    after: Option<String>,
}

/// The deliveries of a session that its client has not acknowledged.
#[derive(Default)]
struct Inflight {
    /// By packet id: when it was sent, and the message, or `None` once the
    /// client has it (`PUBREC`) and only the end of the exchange is open.
    unacknowledged: BTreeMap<u16, (u64, Option<BusMessage>)>,
    last_id: u16,
    sent: u64,
}

impl Inflight {
    /// Keeps `message`, or the end of its exchange, as the newest under `id`.
    fn keep(&mut self, id: u16, message: Option<BusMessage>) {
        self.sent += 1;
        self.unacknowledged.insert(id, (self.sent, message));
    }

    /// How many messages the client may not have yet.
    fn messages(&self) -> usize {
        self.unacknowledged.values().filter(|(_, message)| message.is_some()).count()
    }
}

/// A delivery that found its session's buffer full: the publisher waits
/// for room ([`LocalBus::publish_waiting`]) or the session is
/// disconnected.
struct Blocked {
    client_id: String,
    session: u64,
    generation: u64,
    sender: mpsc::Sender<BusMessage>,
    message: BusMessage,
}

impl Session {
    fn new(identity: u64, owner: Principal, clean: bool) -> Self {
        Self {
            identity,
            owner,
            generation: 0,
            subscriptions: BTreeMap::new(),
            withdrawn: BTreeSet::new(),
            catching_up: BTreeMap::new(),
            queued: VecDeque::new(),
            online: None,
            kick: Arc::new(Notify::new()),
            away_since: None,
            will: None,
            clean,
            awaiting_release: BTreeSet::new(),
            inflight: Inflight::default(),
            dropped: 0,
        }
    }

    /// Sends `message` to the connection, or keeps it for a persistent
    /// session's return. A full buffer at `QoS` 1 or 2 hands the delivery
    /// back to wait for room.
    fn deliver(
        &mut self,
        client_id: &str,
        mut message: BusMessage,
        max_queued: usize,
    ) -> Option<Blocked> {
        if let Some(online) = &self.online {
            match online.try_send(message) {
                Ok(()) => return None,
                Err(mpsc::error::TrySendError::Full(returned)) => {
                    if returned.qos == QoS::AtMostOnce {
                        self.dropped += 1;
                        return None;
                    }
                    return Some(Blocked {
                        client_id: client_id.to_owned(),
                        session: self.identity,
                        generation: self.generation,
                        sender: online.clone(),
                        message: returned,
                    });
                }
                Err(mpsc::error::TrySendError::Closed(returned)) => {
                    self.online = None;
                    message = returned;
                }
            }
        }
        self.keep(message, max_queued);
        None
    }

    /// Whether `message` came for a filter that was withdrawn, and for no other.
    fn may_not_have(&self, message: &BusMessage) -> bool {
        let matches = |filter: &String| topic_matches(filter, &message.topic);
        self.withdrawn.iter().any(matches) && !self.subscriptions.keys().any(matches)
    }

    /// Takes `filters` from the session, with what it holds for them and for
    /// no other. Returns how many messages that were.
    fn withdraw(&mut self, filters: Vec<String>, max_subscriptions: usize) -> usize {
        for filter in filters {
            self.subscriptions.remove(&filter);
            self.catching_up.remove(&filter);
            self.withdrawn.insert(filter);
        }
        while self.withdrawn.len() > max_subscriptions.max(1) {
            self.withdrawn.pop_first();
        }
        let before = self.held();
        let mut queued = std::mem::take(&mut self.queued);
        queued.retain(|message| !self.may_not_have(message));
        self.queued = queued;
        let mut unacknowledged = std::mem::take(&mut self.inflight.unacknowledged);
        unacknowledged.retain(|_, (_, message)| {
            let Some(sent) = message.as_ref().filter(|sent| self.may_not_have(sent)) else {
                return true;
            };
            // The client may have an exactly-once message, and then takes the
            // next one under its id for the same: the exchange is ended first.
            let exchange = sent.qos == QoS::ExactlyOnce;
            *message = None;
            exchange
        });
        self.inflight.unacknowledged = unacknowledged;
        let dropped = before - self.held();
        self.dropped += u64::try_from(dropped).unwrap_or(u64::MAX);
        dropped
    }

    /// How many messages the session holds for its return: its queue, and
    /// what was sent and not acknowledged.
    fn held(&self) -> usize {
        self.queued.len() + self.inflight.messages()
    }

    /// Queues `message` for a persistent session's return, within bound.
    fn keep(&mut self, message: BusMessage, max_queued: usize) {
        if !self.clean && message.qos != QoS::AtMostOnce {
            if self.held() < max_queued {
                self.queued.push_back(message);
                return;
            }
            self.dropped += 1;
        } else if message.qos != QoS::AtMostOnce {
            // A clean session that is not attached gets nothing more.
            self.dropped += 1;
        }
    }
}

/// The broker: sessions, subscriptions, retained values.
#[derive(Clone, Default)]
pub struct Broker {
    inner: Arc<Mutex<BrokerState>>,
}

#[derive(Default)]
struct BrokerState {
    limits: BrokerLimits,
    sessions: HashMap<String, Session>,
    /// By topic, each with its place in the order they were retained in.
    retained: BTreeMap<String, (u64, BusMessage)>,
    last_retained: u64,
    next_generation: u64,
}

impl BrokerState {
    fn route(&mut self, message: &BusMessage) -> Vec<Blocked> {
        if message.retain {
            if message.payload.is_empty() {
                self.retained.remove(&message.topic);
            } else if self.retained.contains_key(&message.topic)
                || self.retained.len() < self.limits.max_retained
            {
                self.last_retained += 1;
                self.retained.insert(message.topic.clone(), (self.last_retained, message.clone()));
            }
        }
        let max_queued = self.limits.max_queued;
        let mut blocked = Vec::new();
        for (client_id, session) in &mut self.sessions {
            let Some(qos) = session
                .subscriptions
                .iter()
                .filter(|(filter, _)| topic_matches(filter, &message.topic))
                .map(|(_, qos)| *qos)
                .max()
            else {
                continue;
            };
            let delivered =
                BusMessage { qos: message.qos.min(qos), retain: false, ..message.clone() };
            blocked.extend(session.deliver(client_id, delivered, max_queued));
        }
        blocked
    }

    /// The next retained value that a subscription of `client_id` has not
    /// read, or `Break(None)` when there is none left. It continues when one
    /// filter has no more, but another may.
    fn next_retained(
        &mut self,
        client_id: &str,
        generation: u64,
    ) -> ControlFlow<Option<BusMessage>> {
        let session = self.sessions.get_mut(client_id);
        let session = session.filter(|session| session.generation == generation);
        let Some(mut first) = session.and_then(|session| session.catching_up.first_entry()) else {
            return ControlFlow::Break(None);
        };
        // Every topic a filter matches begins with what is before its first
        // wildcard, but for the `/` there: `a/#` matches `a`.
        let begin = first.key().split(['+', '#']).next().unwrap_or_default();
        let begin = begin.strip_suffix('/').unwrap_or(begin);
        let catch_up = first.get();
        let from = catch_up.after.as_deref().map_or(Bound::Included(begin), Bound::Excluded);
        let next = self
            .retained
            .range::<str, _>((from, Bound::Unbounded))
            .take_while(|(topic, _)| topic.starts_with(begin))
            .find(|(topic, (order, _))| {
                *order <= catch_up.until && topic_matches(first.key(), topic)
            });
        let Some((topic, (_, message))) = next else {
            first.remove();
            return ControlFlow::Continue(());
        };
        let message = BusMessage { qos: message.qos.min(catch_up.qos), ..message.clone() };
        first.get_mut().after = Some(topic.clone());
        ControlFlow::Break(Some(message))
    }

    /// The session `client_id`, if `generation` still owns it.
    fn owned(&mut self, client_id: &str, generation: u64) -> Option<&mut Session> {
        self.sessions.get_mut(client_id).filter(|session| session.generation == generation)
    }

    /// `blocked` could not be delivered in time: its session is
    /// disconnected (its connection ends once it has taken what it was
    /// sent), and a persistent one keeps the message.
    fn give_up(&mut self, blocked: Blocked) {
        let max_queued = self.limits.max_queued;
        // A session that is gone takes nothing, whoever has its id now.
        let session = self.sessions.get_mut(&blocked.client_id);
        let Some(session) = session.filter(|session| session.identity == blocked.session) else {
            return;
        };
        if session.generation == blocked.generation {
            session.online = None;
            session.kick.notify_one();
            session.keep(blocked.message, max_queued);
        } else if session.may_not_have(&blocked.message) {
            session.dropped += 1;
        } else if let Some(again) = session.deliver(&blocked.client_id, blocked.message, max_queued)
        {
            // A newer attachment took the session meanwhile, and its
            // buffer is full too: keep it for later.
            session.keep(again.message, max_queued);
        }
    }

    /// Forgets persistent sessions nobody has attached to for longer than
    /// the expiry.
    fn expire(&mut self) {
        // ponytail: a scan per attach, O(sessions); a timer wheel if
        // `max_sessions` grows past tens of thousands.
        let expiry = self.limits.session_expiry;
        self.sessions
            .retain(|_, session| session.away_since.is_none_or(|since| since.elapsed() < expiry));
    }
}

impl Broker {
    /// An empty broker with the default [`BrokerLimits`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty broker holding at most `limits`.
    #[must_use]
    pub fn with_limits(limits: BrokerLimits) -> Self {
        let broker = Self::default();
        broker.state().limits = limits;
        broker
    }

    fn state(&self) -> std::sync::MutexGuard<'_, BrokerState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Attaches a client as `principal`; its deliveries arrive on the
    /// returned bus. A persistent session gets what was queued while it
    /// was away. A client id already attached is taken over (the older
    /// attachment's deliveries end, its will is not published, and nothing
    /// it does afterwards changes the session), but only by the principal
    /// that owns it.
    ///
    /// It keeps the session's filters without asking whether `principal` may
    /// still have them: an [`MqttServer`](crate::mqtt::MqttServer) asks its
    /// [`Authority`](crate::mqtt::Authority).
    ///
    /// # Errors
    ///
    /// An empty client id, a client id another principal holds, or a new
    /// session past [`BrokerLimits::max_sessions`],
    /// [`BrokerLimits::max_sessions_per_principal`] or
    /// [`BrokerLimits::max_anonymous_sessions`].
    pub fn attach(&self, principal: &Principal, connect: Connect) -> Result<LocalBus, Refused> {
        let allowed = |_: &str| Ok::<_, Infallible>(true);
        match self.attach_asking(principal, connect, allowed) {
            Ok(attached) => attached,
            Err(never) => match never {},
        }
    }

    /// [`Self::attach`], where a session that is resumed keeps only the filters
    /// that `may_subscribe` allows now.
    ///
    /// # Errors
    ///
    /// That of `may_subscribe`: nothing is attached and nothing changed, for a
    /// filter is not taken away because nobody could say whose it is. Inside,
    /// as [`Self::attach`].
    pub(crate) fn attach_asking<E>(
        &self,
        principal: &Principal,
        connect: Connect,
        may_subscribe: impl Fn(&str) -> Result<bool, E>,
    ) -> Result<Result<LocalBus, Refused>, E> {
        // The application's answer may take its time, so the broker is free
        // meanwhile. A filter that an older attachment adds until then was
        // asked about as it did.
        let filters: Vec<String> = match self.state().sessions.get(&connect.client_id) {
            Some(session) if !connect.clean_session && session.owner == *principal => {
                session.subscriptions.keys().cloned().collect()
            }
            _ => Vec::new(),
        };
        let mut withdrawn = Vec::new();
        for filter in filters {
            if !may_subscribe(&filter)? {
                withdrawn.push(filter);
            }
        }
        Ok(self.attach_without(principal, connect, withdrawn))
    }

    /// [`Self::attach`], where a session that is resumed loses `withdrawn`.
    fn attach_without(
        &self,
        principal: &Principal,
        connect: Connect,
        withdrawn: Vec<String>,
    ) -> Result<LocalBus, Refused> {
        if connect.client_id.is_empty() {
            return Err(Refused::EmptyClientId);
        }
        let mut state = self.state();
        state.expire();
        match state.sessions.get(&connect.client_id) {
            Some(session) if session.owner != *principal => return Err(Refused::TakenByAnother),
            Some(_) => {}
            None => {
                if state.sessions.len() >= state.limits.max_sessions {
                    return Err(Refused::TooManySessions);
                }
                let held =
                    state.sessions.values().filter(|session| session.owner == *principal).count();
                let most = match principal.0 {
                    Kind::Local => usize::MAX,
                    Kind::Anonymous => state.limits.max_anonymous_sessions,
                    Kind::Named(_) => state.limits.max_sessions_per_principal,
                };
                if held >= most {
                    return Err(Refused::TooManySessionsForPrincipal);
                }
            }
        }
        state.next_generation += 1;
        let generation = state.next_generation;
        let capacity = state.limits.max_queued.max(1);
        let max_subscriptions = state.limits.max_subscriptions;
        // A clean session lasts as long as its connection (MQTT 3.1.1
        // §3.1.2.4): neither kind of attachment goes on with one.
        let goes_on = !connect.clean_session
            && state.sessions.get(&connect.client_id).is_some_and(|session| !session.clean);
        if !goes_on && let Some(ended) = state.sessions.remove(&connect.client_id) {
            ended.kick.notify_one();
        }
        let session_present = state.sessions.contains_key(&connect.client_id);
        let session = state
            .sessions
            .entry(connect.client_id.clone())
            .or_insert_with(|| Session::new(generation, principal.clone(), connect.clean_session));
        session.generation = generation;
        session.kick.notify_one();
        session.kick = Arc::new(Notify::new());
        let kick = Arc::clone(&session.kick);
        session.will = connect.will;
        session.away_since = None;
        let taken = withdrawn.len();
        let lost = if taken == 0 { 0 } else { session.withdraw(withdrawn, max_subscriptions) };
        let (sender, receiver) = mpsc::channel(capacity);
        while let Some(message) = session.queued.pop_front() {
            if let Err(mpsc::error::TrySendError::Full(message)) = sender.try_send(message) {
                session.queued.push_front(message);
                break;
            }
        }
        // Dropping the older attachment's sender ends its deliveries, so
        // its connection closes and hands back what it had not delivered.
        session.online = Some(sender);
        let session = session.identity;
        drop(state);
        if taken > 0 {
            rustnative_core::log::error(&format!(
                "the MQTT client {:?} may no longer subscribe to {taken} of the filters its \
                 session had: they were taken from it (messages dropped with them: {lost})",
                connect.client_id
            ));
        }
        let incoming = Incoming {
            broker: self.clone(),
            client_id: connect.client_id.clone(),
            generation,
            messages: receiver,
            buffer_next: false,
        };
        Ok(LocalBus {
            broker: self.clone(),
            client_id: connect.client_id,
            session,
            generation,
            session_present,
            kick,
            incoming,
        })
    }

    /// Publishes from the server itself (no client, no exactly-once id).
    /// It does not wait: a subscriber whose buffer is full is disconnected
    /// (see the module docs).
    pub fn publish(&self, message: &BusMessage) {
        let mut state = self.state();
        for blocked in state.route(message) {
            state.give_up(blocked);
        }
    }

    /// Waits for room for each blocked delivery, up to the limit, and
    /// gives up on the subscribers that take nothing.
    /// One deadline for the whole publish, so N stuck subscribers cost
    /// the publisher one wait, not N.
    async fn wait_for(&self, blocked: Vec<Blocked>) {
        let deadline = tokio::time::Instant::now() + self.state().limits.max_delivery_wait;
        let mut owed = Owed { broker: self, blocked: blocked.into() };
        while let Some(blocked) = owed.blocked.front() {
            let sending = blocked.sender.send(blocked.message.clone());
            let sent = tokio::time::timeout_at(deadline, sending).await;
            if let (Some(blocked), false) = (owed.blocked.pop_front(), matches!(sent, Ok(Ok(())))) {
                self.state().give_up(blocked);
            }
        }
    }

    /// How many messages were dropped for `client_id`'s session (see the
    /// module docs).
    #[must_use]
    pub fn dropped(&self, client_id: &str) -> u64 {
        self.state().sessions.get(client_id).map_or(0, |session| session.dropped)
    }
}

/// The deliveries a publish still waits for. One that is dropped as it waits
/// ends as when the time is over: who has room by now gets the message, and
/// the others are given up. The sender of an exactly-once
/// message is never asked for it again, so nobody else would deliver them
/// (L9-F37).
struct Owed<'a> {
    broker: &'a Broker,
    blocked: VecDeque<Blocked>,
}

impl Drop for Owed<'_> {
    fn drop(&mut self) {
        for blocked in std::mem::take(&mut self.blocked) {
            if blocked.sender.try_send(blocked.message.clone()).is_err() {
                self.broker.state().give_up(blocked);
            }
        }
    }
}

/// One attachment of a client to a broker: a client in the same process
/// ([`LocalBus::connect`]), or the broker's side of an MQTT connection.
/// What it does to its session (subscribing, its teardown and will) takes
/// effect only while it is the session's newest attachment.
///
/// Dropped, it is detached as by [`LocalBus::vanish`]: whatever ends its
/// owner, a panic too, the session is not left attached.
pub struct LocalBus {
    broker: Broker,
    client_id: String,
    session: u64,
    generation: u64,
    session_present: bool,
    kick: Arc<Notify>,
    /// What arrives; it ends when a newer attachment takes the session or
    /// the session is disconnected for falling behind.
    pub incoming: Incoming,
}

/// What arrives at a [`LocalBus`]: the retained values of its subscriptions,
/// each looked up as it is read, and in turn with them the messages in its
/// buffer. A value that another one took the place of meanwhile comes only as
/// that one's message; one that was not replaced may come after a newer message
/// that is not retained.
pub struct Incoming {
    broker: Broker,
    client_id: String,
    generation: u64,
    messages: mpsc::Receiver<BusMessage>,
    /// The last one was a retained value, so it is the buffer's turn: who has
    /// many of them to read must not seem to take nothing from it.
    buffer_next: bool,
}

impl Incoming {
    /// The next message, or `None` once the attachment is over. It may be
    /// dropped while it waits (as by `select!`): nothing is lost by that.
    pub async fn recv(&mut self) -> Option<BusMessage> {
        match self.in_turn() {
            Some(message) => Some(message),
            None => self.messages.recv().await,
        }
    }

    /// The next message, if there is one now.
    ///
    /// # Errors
    ///
    /// There is none yet, or the attachment is over.
    pub fn try_recv(&mut self) -> Result<BusMessage, mpsc::error::TryRecvError> {
        self.in_turn().map_or_else(|| self.messages.try_recv(), Ok)
    }

    /// The next message, but `None` where only the buffer is left to ask.
    fn in_turn(&mut self) -> Option<BusMessage> {
        if std::mem::take(&mut self.buffer_next)
            && let Ok(message) = self.messages.try_recv()
        {
            return Some(message);
        }
        let message = self.retained();
        self.buffer_next = message.is_some();
        message
    }

    fn retained(&self) -> Option<BusMessage> {
        // The broker is free for others between two filters.
        loop {
            let next = self.broker.state().next_retained(&self.client_id, self.generation);
            if let ControlFlow::Break(message) = next {
                return message;
            }
        }
    }
}

impl LocalBus {
    /// Connects to `broker` as [`Principal::local`].
    ///
    /// # Errors
    ///
    /// As [`Broker::attach`].
    pub fn connect(broker: &Broker, connect: Connect) -> Result<Self, Refused> {
        broker.attach(&Principal::local(), connect)
    }

    /// Whether a persistent session was resumed.
    #[must_use]
    pub fn session_present(&self) -> bool {
        self.session_present
    }

    /// Notified when this attachment must end: a newer one took the
    /// session, or it fell behind ([`BrokerLimits::max_delivery_wait`]).
    pub(crate) fn kicked(&self) -> Arc<Notify> {
        Arc::clone(&self.kick)
    }

    /// Subscribes; the filter's retained values are the next to be read.
    /// `false` when refused: past [`BrokerLimits::max_subscriptions`], or
    /// a newer attachment holds the session.
    #[must_use]
    pub fn subscribe(&self, filter: &str, qos: QoS) -> bool {
        let mut state = self.broker.state();
        let (limits, until) = (state.limits, state.last_retained);
        let Some(session) = state.owned(&self.client_id, self.generation) else { return false };
        if !session.subscriptions.contains_key(filter)
            && session.subscriptions.len() >= limits.max_subscriptions
        {
            return false;
        }
        session.withdrawn.remove(filter);
        session.subscriptions.insert(filter.to_owned(), qos);
        session.catching_up.insert(filter.to_owned(), CatchUp { qos, until, after: None });
        true
    }

    /// Ends the subscription to `filter`, as it was subscribed to: nothing
    /// published from now on comes for it. What is in the buffer still does.
    pub fn unsubscribe(&self, filter: &str) {
        if let Some(session) = self.broker.state().owned(&self.client_id, self.generation) {
            session.catching_up.remove(filter);
            session.subscriptions.remove(filter);
        }
    }

    /// Publishes without waiting (see [`Broker::publish`]).
    pub fn publish(&self, message: &BusMessage) {
        self.broker.publish(message);
    }

    /// Publishes, waiting while a subscriber's buffer is full (up to
    /// [`BrokerLimits::max_delivery_wait`] in all, one deadline shared by
    /// every subscriber of this publish): when it
    /// returns, every subscriber has the message or has been disconnected
    /// with its persistent session keeping it.
    pub async fn publish_waiting(&self, message: &BusMessage) {
        let blocked = self.broker.state().route(message);
        self.broker.wait_for(blocked).await;
    }

    /// Publishes an exactly-once message the client sent with `packet_id`,
    /// as [`LocalBus::publish_waiting`]: a retransmission while the id is
    /// unreleased is not delivered again. `false` when a newer attachment
    /// holds the session: nothing was delivered, and the client must not be
    /// told that it was (it sends the message again there).
    #[must_use]
    pub(crate) async fn publish_exactly_once(&self, message: &BusMessage, packet_id: u16) -> bool {
        let blocked = {
            let mut state = self.broker.state();
            let Some(session) = state.owned(&self.client_id, self.generation) else {
                return false;
            };
            if !session.awaiting_release.insert(packet_id) {
                return true;
            }
            state.route(message)
        };
        self.broker.wait_for(blocked).await;
        true
    }

    /// Runs `work` on the session; `None` when a newer attachment holds it.
    fn session<T>(&self, work: impl FnOnce(&mut Session) -> T) -> Option<T> {
        self.broker.state().owned(&self.client_id, self.generation).map(work)
    }

    /// The client released `packet_id` (`PUBREL`): the id may carry a new
    /// message now (L9-F37). `false` when a newer attachment holds the
    /// session, where the id is still taken.
    #[must_use]
    pub(crate) fn release(&self, packet_id: u16) -> bool {
        self.session(|session| session.awaiting_release.remove(&packet_id)).is_some()
    }

    /// What earlier attachments sent and the client has not acknowledged, in
    /// the order to repeat it: a message, or `None` for the end (`PUBREL`)
    /// of an exchange whose message the client has.
    pub(crate) fn unacknowledged(&self) -> Vec<(u16, Option<BusMessage>)> {
        let mut unacknowledged: Vec<_> = self
            .session(|session| {
                let held = &session.inflight.unacknowledged;
                held.iter().map(|(id, (order, message))| (*order, *id, message.clone())).collect()
            })
            .unwrap_or_default();
        unacknowledged.sort_by_key(|(order, ..)| *order);
        unacknowledged.into_iter().map(|(_, id, message)| (id, message)).collect()
    }

    /// How many deliveries wait for an acknowledgement.
    pub(crate) fn inflight(&self) -> usize {
        self.session(|session| session.inflight.unacknowledged.len()).unwrap_or(0)
    }

    /// A packet id that no unacknowledged delivery has; `None` when a newer
    /// attachment holds the session.
    pub(crate) fn next_id(&self) -> Option<u16> {
        self.session(|session| {
            let inflight = &mut session.inflight;
            loop {
                inflight.last_id = inflight.last_id.wrapping_add(1).max(1);
                if !inflight.unacknowledged.contains_key(&inflight.last_id) {
                    break inflight.last_id;
                }
            }
        })
    }

    /// Keeps `message`, about to be sent as `packet_id`, until the client
    /// acknowledges it.
    ///
    /// # Errors
    ///
    /// The message, when a newer attachment holds the session: it must not
    /// be sent here.
    pub(crate) fn sending(&self, packet_id: u16, message: BusMessage) -> Result<(), BusMessage> {
        let mut state = self.broker.state();
        match state.owned(&self.client_id, self.generation) {
            Some(session) => {
                session.inflight.keep(packet_id, Some(message));
                Ok(())
            }
            None => Err(message),
        }
    }

    /// The client has the exactly-once message `packet_id` (`PUBREC`): it is
    /// never sent again, only the end of its exchange is (`PUBREL`). `false`
    /// when a newer attachment holds the session: that one repeats the
    /// message, so the client must not be told to forget the id.
    #[must_use]
    pub(crate) fn received(&self, packet_id: u16) -> bool {
        self.session(|session| {
            if session.inflight.unacknowledged.contains_key(&packet_id) {
                session.inflight.keep(packet_id, None);
            }
        })
        .is_some()
    }

    /// The exchange of `packet_id` is over (`PUBACK`, `PUBCOMP`).
    pub(crate) fn acknowledged(&self, packet_id: u16) {
        self.session(|session| session.inflight.unacknowledged.remove(&packet_id));
    }

    /// Ends this attachment's deliveries and puts back what it had not
    /// sent: `unsent`, then what was still buffered. A persistent session
    /// gets them back, ahead of anything queued since (or redelivered to its
    /// newer attachment); a clean session gets nothing back, and neither does
    /// another one that has the client id by now.
    pub(crate) fn hand_back(&mut self, unsent: Option<BusMessage>) {
        self.incoming.messages.close();
        let mut messages: Vec<BusMessage> = unsent.into_iter().collect();
        while let Ok(message) = self.incoming.messages.try_recv() {
            messages.push(message);
        }
        let mut state = self.broker.state();
        let max_queued = state.limits.max_queued;
        let session = state.sessions.get_mut(&self.client_id);
        let Some(session) = session.filter(|session| session.identity == self.session) else {
            return;
        };
        if session.clean {
            return;
        }
        let handed = messages.len();
        messages.retain(|message| !session.may_not_have(message));
        session.dropped += u64::try_from(handed - messages.len()).unwrap_or(u64::MAX);
        if session.generation != self.generation && session.online.is_some() {
            // A newer attachment holds the session: redeliver to it.
            for message in messages {
                if let Some(blocked) = session.deliver(&self.client_id, message, max_queued) {
                    session.keep(blocked.message, max_queued);
                }
            }
            return;
        }
        session.online = None;
        // Older than anything queued since, so they go in front; past the
        // bound the newest are dropped, as for any full queue.
        for message in messages.into_iter().rev() {
            session.queued.push_front(message);
        }
        while session.held() > max_queued && session.queued.pop_back().is_some() {
            session.dropped += 1;
        }
    }

    /// `why` says what makes a message for this session one that cannot be
    /// sent: it is counted ([`Broker::dropped`]) and logged.
    pub(crate) fn undeliverable(&self, why: &dyn std::error::Error) {
        self.session(|session| session.dropped += 1);
        rustnative_core::log::error(&format!(
            "a message for the MQTT client {:?} was dropped: {why}",
            self.client_id
        ));
    }

    /// Disconnects cleanly: no will.
    pub fn disconnect(mut self) {
        self.detach(false);
    }

    /// Vanishes (the network went away): the will is published.
    pub fn vanish(self) {
        drop(self);
    }

    /// Leaves the session, which gets back what was still buffered. A second
    /// time it changes nothing.
    fn detach(&mut self, publish_will: bool) {
        self.hand_back(None);
        let mut state = self.broker.state();
        let Some(session) = state.owned(&self.client_id, self.generation) else { return };
        session.online = None;
        session.away_since = Some(Instant::now());
        let will = session.will.take();
        if session.clean {
            state.sessions.remove(&self.client_id);
        }
        if let (true, Some(will)) = (publish_will, will) {
            for blocked in state.route(&will) {
                state.give_up(blocked);
            }
        }
    }
}

impl Drop for LocalBus {
    fn drop(&mut self) {
        self.detach(true);
    }
}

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
//! broker holds is bounded ([`BrokerLimits`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::mpsc;

/// How hard a message is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QoS {
    /// Once or not at all.
    AtMostOnce,
    /// At least once; duplicates possible.
    AtLeastOnce,
    /// Exactly once.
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

/// Whether `filter` (with `+` and `#` wildcards) matches `topic`.
#[must_use]
pub fn topic_matches(filter: &str, topic: &str) -> bool {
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
/// [`crate::mqtt::Authority`] decides it from the credentials in
/// `CONNECT`). A session belongs to the principal that created it: a
/// client id one principal holds cannot be attached, or its session taken
/// over, by another.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Principal(pub String);

impl Principal {
    /// The principal of every [`LocalBus::connect`]: code in this process.
    #[must_use]
    pub fn local() -> Self {
        Self("local".into())
    }
}

/// Why [`Broker::attach`] refused a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The client id is empty.
    EmptyClientId,
    /// Another principal holds a session under this client id.
    TakenByAnother,
    /// The broker holds [`BrokerLimits::max_sessions`] sessions already.
    TooManySessions,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::EmptyClientId => "the client id is empty",
            Self::TakenByAnother => "another principal holds this client id",
            Self::TooManySessions => "the broker holds as many sessions as it allows",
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
    /// Messages waiting for one session, while it is away or while its
    /// connection is not keeping up (default 1 000). A message past it is
    /// dropped for that session and counted ([`Broker::dropped`]).
    pub max_queued: usize,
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
            max_queued: 1_000,
            max_retained: 10_000,
            max_subscriptions: 1_000,
        }
    }
}

struct Session {
    owner: Principal,
    /// Which attachment owns the session now. Subscribing, releasing an
    /// exactly-once id, and teardown (the will, forgetting a clean
    /// session) act only for this attachment, so an older connection's
    /// teardown cannot touch a newer one (L9-F47).
    generation: u64,
    subscriptions: BTreeMap<String, QoS>,
    queued: Vec<BusMessage>,
    online: Option<mpsc::Sender<BusMessage>>,
    will: Option<BusMessage>,
    clean: bool,
    /// Exactly-once packet ids received and not yet released (`PUBREL`).
    awaiting_release: BTreeSet<u16>,
    dropped: u64,
}

impl Session {
    fn new(owner: Principal) -> Self {
        Self {
            owner,
            generation: 0,
            subscriptions: BTreeMap::new(),
            queued: Vec::new(),
            online: None,
            will: None,
            clean: true,
            awaiting_release: BTreeSet::new(),
            dropped: 0,
        }
    }

    /// Sends `message` to the connection, or keeps it for a persistent
    /// session's return; past the bound it is dropped and counted.
    fn deliver(&mut self, mut message: BusMessage, max_queued: usize) {
        if let Some(online) = &self.online {
            match online.try_send(message) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.dropped += 1;
                    return;
                }
                Err(mpsc::error::TrySendError::Closed(returned)) => {
                    self.online = None;
                    message = returned;
                }
            }
        }
        if !self.clean && message.qos != QoS::AtMostOnce {
            if self.queued.len() < max_queued {
                self.queued.push(message);
            } else {
                self.dropped += 1;
            }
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
    retained: BTreeMap<String, BusMessage>,
    next_generation: u64,
}

impl BrokerState {
    fn route(&mut self, message: &BusMessage) {
        if message.retain {
            if message.payload.is_empty() {
                self.retained.remove(&message.topic);
            } else if self.retained.contains_key(&message.topic)
                || self.retained.len() < self.limits.max_retained
            {
                self.retained.insert(message.topic.clone(), message.clone());
            }
        }
        let max_queued = self.limits.max_queued;
        for session in self.sessions.values_mut() {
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
            session.deliver(delivered, max_queued);
        }
    }

    /// The session `client_id`, if `generation` still owns it.
    fn owned(&mut self, client_id: &str, generation: u64) -> Option<&mut Session> {
        self.sessions.get_mut(client_id).filter(|session| session.generation == generation)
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
    /// attachment's deliveries end, and nothing it does afterwards changes
    /// the session), but only by the principal that owns it.
    ///
    /// # Errors
    ///
    /// An empty client id, a client id another principal holds, or a new
    /// session past [`BrokerLimits::max_sessions`].
    pub fn attach(&self, principal: &Principal, connect: Connect) -> Result<LocalBus, Refused> {
        if connect.client_id.is_empty() {
            return Err(Refused::EmptyClientId);
        }
        let mut state = self.state();
        match state.sessions.get(&connect.client_id) {
            Some(session) if session.owner != *principal => return Err(Refused::TakenByAnother),
            None if state.sessions.len() >= state.limits.max_sessions => {
                return Err(Refused::TooManySessions);
            }
            _ => {}
        }
        state.next_generation += 1;
        let generation = state.next_generation;
        let capacity = state.limits.max_queued.max(1);
        if connect.clean_session {
            state.sessions.remove(&connect.client_id);
        }
        let session_present = state.sessions.contains_key(&connect.client_id);
        let session = state
            .sessions
            .entry(connect.client_id.clone())
            .or_insert_with(|| Session::new(principal.clone()));
        session.generation = generation;
        session.clean = connect.clean_session;
        session.will = connect.will;
        let (sender, receiver) = mpsc::channel(capacity);
        for message in session.queued.drain(..) {
            let _ = sender.try_send(message);
        }
        // Dropping the older attachment's sender ends its deliveries, so
        // its connection closes.
        session.online = Some(sender);
        drop(state);
        Ok(LocalBus {
            broker: self.clone(),
            client_id: connect.client_id,
            generation,
            session_present,
            incoming: receiver,
        })
    }

    /// Publishes from the server itself (no client, no exactly-once id).
    pub fn publish(&self, message: &BusMessage) {
        self.state().route(message);
    }

    /// How many messages were dropped for `client_id`'s session because its
    /// queue was full ([`BrokerLimits::max_queued`]).
    #[must_use]
    pub fn dropped(&self, client_id: &str) -> u64 {
        self.state().sessions.get(client_id).map_or(0, |session| session.dropped)
    }
}

/// One attachment of a client to a broker: a client in the same process
/// ([`LocalBus::connect`]), or the broker's side of an MQTT connection.
/// What it does to its session (subscribing, its teardown and will) takes
/// effect only while it is the session's newest attachment.
pub struct LocalBus {
    broker: Broker,
    client_id: String,
    generation: u64,
    session_present: bool,
    /// What arrives; it ends when a newer attachment takes the session.
    pub incoming: mpsc::Receiver<BusMessage>,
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

    /// Subscribes; the topic's retained values are delivered at once.
    /// `false` when refused: past [`BrokerLimits::max_subscriptions`], or
    /// a newer attachment holds the session.
    #[must_use]
    pub fn subscribe(&self, filter: &str, qos: QoS) -> bool {
        let mut state = self.broker.state();
        let limits = state.limits;
        let retained: Vec<BusMessage> = state
            .retained
            .values()
            .filter(|message| topic_matches(filter, &message.topic))
            .cloned()
            .collect();
        let Some(session) = state.owned(&self.client_id, self.generation) else { return false };
        if !session.subscriptions.contains_key(filter)
            && session.subscriptions.len() >= limits.max_subscriptions
        {
            return false;
        }
        session.subscriptions.insert(filter.to_owned(), qos);
        for message in retained {
            session.deliver(BusMessage { qos: message.qos.min(qos), ..message }, limits.max_queued);
        }
        true
    }

    /// Publishes.
    pub fn publish(&self, message: &BusMessage) {
        self.broker.publish(message);
    }

    /// Publishes an exactly-once message the client sent with `packet_id`:
    /// a retransmission while the id is unreleased is not delivered again.
    pub(crate) fn publish_exactly_once(&self, message: &BusMessage, packet_id: u16) {
        let mut state = self.broker.state();
        let Some(session) = state.owned(&self.client_id, self.generation) else { return };
        if session.awaiting_release.insert(packet_id) {
            state.route(message);
        }
    }

    /// The client released `packet_id` (`PUBREL`): the id may carry a new
    /// message now (L9-F37).
    pub(crate) fn release(&self, packet_id: u16) {
        if let Some(session) = self.broker.state().owned(&self.client_id, self.generation) {
            session.awaiting_release.remove(&packet_id);
        }
    }

    /// Puts deliveries a connection did not get acknowledged back into a
    /// persistent session: to its newest connection, or its queue.
    pub(crate) fn requeue(&self, messages: Vec<BusMessage>) {
        let mut state = self.broker.state();
        let max_queued = state.limits.max_queued;
        if let Some(session) = state.sessions.get_mut(&self.client_id) {
            if !session.clean {
                for message in messages {
                    session.deliver(message, max_queued);
                }
            }
        }
    }

    /// Disconnects cleanly: no will.
    pub fn disconnect(self) {
        self.detach(false);
    }

    /// Vanishes (the network went away): the will is published.
    pub fn vanish(self) {
        self.detach(true);
    }

    fn detach(self, publish_will: bool) {
        let mut state = self.broker.state();
        let Some(session) = state.owned(&self.client_id, self.generation) else { return };
        session.online = None;
        let will = session.will.take();
        if session.clean {
            state.sessions.remove(&self.client_id);
        }
        if let (true, Some(will)) = (publish_will, will) {
            state.route(&will);
        }
    }
}

# Reconciliation beyond the screen

`PLAN.md` Milestone 55. The framework's core idea is to declare the desired
state and reconcile reality towards it. `rustnative-sync` applies that idea
in three places:

1. Data replicated between devices and a server.
2. A UI tree held on a server.
3. A device fleet.

## Sync

```rust
let server = Arc::new(Mutex::new(
    SyncServer::new().collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Owner),
));
let mut notes = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(replica)));
notes.put(&note);              // local first; works offline
notes.sync(&transport).await?; // push what changed, pull what others changed
```

- **Local first.** Reads and writes use the local copy. Writes made
  offline stay pending until a sync succeeds. `snapshot` and `restore`
  persist the copy across restarts (`restore` refuses what is not a
  snapshot).
- **Access.** Every push and pull is made as a principal (over HTTP, the
  request's `Principal<P>`; `InMemory::new(server, principal)` in
  process). The collection's `Access` decides, record by record: `Owner`
  (only the principal that created a record; each principal has its own
  namespace of ids, so a write to an id never says whether someone else
  uses it), `Everyone`, or a `Rule(principal, owner, operation)` (ids are
  shared: use unguessable ids). A `Filter` is a preference, not access
  control.
- **Conflict policy.** The server declares one per collection, and
  bounds what a client's conflict metadata can do.
  - `ServerAuthority`: a write is accepted only if its base is the
    sequence the server gave the record; otherwise it is refused, and the
    writer receives the server's copy (or the record's absence, if it may
    not read it).
  - `LastWriterWins`: the later-written edit wins, by its writer's hybrid
    logical clock stamp, whichever edit reaches the server first: an edit
    made offline earlier and synced later loses to a newer one. The server
    clamps a stamp to at most its own wall time plus its drift bound, so a
    forged far-future stamp wins for that long at most. `HlcClock::new` reads the system's wall time;
    `HlcClock::with_clock(replica, clock, epoch)` reads a core `Clock`
    instead (`Services::clock`, or a `ManualClock` a test advances). A
    clock refuses a remote stamp more than `max_drift` (60 s) ahead.
  - `Merge(fn)`: the two values are combined. For collaborative text,
    merge the CRDTs inside them, as `examples/collab-notes` does. A writer
    that may not read a record may not merge into it (the merge is sent
    back).
- **Every write is settled.** A write to an unknown collection, one the
  writer may not make, or one with no schema upgrade is refused, never
  left pending to be resent forever.
- **Partial replication.** A `Filter` (a field equal to a value) limits
  what a replica pulls.
- **Paged pulls.** A pull returns at most `PAGE` (1000) changes; `sync`
  pulls until nothing more is waiting.
- **Restarts.** The server has an epoch, chosen when it starts. A replica
  whose cursor is from another epoch reads everything again. It keeps its
  own writes not yet accepted (and sends them as usual) and drops its
  copies of what the new server lacks: those may be another principal's,
  older than what was lost, or deleted since, so sending them back would
  hand over ownership, roll back, or resurrect. The server keeps its
  records in memory only, so a restart loses what it held; persisting it
  is still open.
- **Server push.** `SyncServer::subscribe` signals every accepted write.
  Over HTTP, `GET /_sync/wait?since=N&epoch=E` long-polls for it, as a
  signed-in principal (`SyncedCollection::cursor` and `epoch` give `N` and
  `E`). It answers at once when the server is in another epoch. It tells
  any signed-in waiter the server-wide write count, and any write wakes
  every waiter.
- **Schema versions.**
  - Records carry the version they were written at.
  - `Record::upgrade` brings an older record up to date, on the server and
    on a newer client.
  - A client older than the collection's minimum is told `NeedsUpgrade`.
- **Transports.**
  - `InMemory`: can be taken offline, for tests.
  - `HttpSync`: over the core `HttpService`, so it works through `WinHttp`.
  - With the `server` feature, `http::server::mount` adds the endpoints to
    a `rustnative-server` application.

## Replicated types

`GCounter`, `PnCounter`, `LwwRegister`, `OrSet` (an add wins over a
concurrent remove), `LwwMap`, and `Rga` (a sequence, for lists and
collaborative text). Property tests (`tests/crdt.rs`) check that every
merge is commutative, associative, and idempotent; `tests/convergence.rs`
runs three to five replicas through random edits and a random delivery
schedule (reordered, duplicated, delayed) and checks they end equal, for
the replicated types and for synced collections.

- `OrSet::add(value, stamp)` takes the replica's `HlcClock::now()`, so a
  replica restarted with an empty set never reuses a dot it already
  issued.
- `LwwRegister` and `LwwMap` settle equal stamps by the values' JSON, the
  same way everywhere.
- `Rga` keeps its document order as elements arrive (a local edit scans
  the sequence once; it does not re-order it). An element that arrives
  before its predecessor is held until that one arrives. Deleted elements
  stay as tombstones: a concurrent insert may name one as its place.

## Server-interactive mode

```rust
// Server
LiveServer::new(CounterApp, Duration::from_secs(30)).serve(listener).await;

// Windows client
let client = LiveClient::connect("ws://127.0.0.1:8095");
Application::new(RemoteView::new(client), window)
```

- **Session.** Each connection is a session. Its `ComponentTree` runs on
  its own thread on the server, and the tree travels as a
  `rustnative_core::wire::WireNode`. The client reconciles each arrival like
  any tree. A thread per session means a ceiling: `set_max_sessions`
  (default 1,024) bounds how many a server holds, and a connection past it
  is closed — the page keeps its server-rendered content — while a
  reconnect to a held session always gets in. Clicks, text, toggles,
  values, and a virtual list's scrolled range travel; other events stay in
  the browser.
- **Events.** Events travel back numbered, and each tree says the last
  event it reflects. An event not yet reflected is sent again after a
  reconnect, and the server applies each number once. Nothing is lost or
  doubled. A control's new value (a text, a number, a tick, a choice, a tab,
  a date) shows locally at once until the server acknowledges it; then the
  server's shows, the old one if it refused the new.
- **Ownership.** A session's id and secret are 128-bit random tokens sent
  only to the connection that started it (`welcome`). A resume must
  present both; an id alone, guessed or observed, gets a fresh session.
  One client address holds at most 64 sessions
  (`set_max_sessions_per_client`); a connection sending more than 200
  frames a second is closed; a wire key over 1 KiB is dropped.
- **Events are checked by the server.** The core refuses input at a node
  that is disabled, hidden (itself or through a container), or absent from
  the session's tree, in `ComponentTree::dispatch`: one place for every
  backend and wire, so a client naming a disabled "Delete" never reaches
  `update`.
- **Reconnection.** The client reconnects with its session id and secret.
  Within the grace period the tree is still there, and nothing is lost.
  After it, the client offers the sealed state it last received, and the
  new session starts from that. The root component's `inspect` supplies
  the state; `LiveServer::seal_snapshots(sealer, lifetime)` (`server`
  feature, a `rustnative_server::auth::session::Sealer` with the
  deployment's key) seals it with AES-256-GCM, bound to the session, its
  secret, and an expiry. Without a key no state leaves the server, and a
  session the server no longer holds starts fresh.
- **Deployment draining.** `LiveServer::drain(new_url, pause)` sends each
  client its sealed state and the new address. The clients move to the new
  instance (which must share the key) without losing state.
- **Render mode per subtree.** `Subtree` has four modes:
  - `Static`: rendered once.
  - `ServerInteractive`.
  - `ClientInteractive`: the component from `ClientModules`.
  - `Auto`: server-interactive until the client registers the component,
    then client-interactive, starting from what `LiveApp::handoff` gives
    of the server session's state. It is sent to the client readable, so
    the default gives nothing, and such a session stays on the server.

  The state transfer is tested (`tests/live.rs`).
- **Protocol.** WebSocket frames of JSON:
  - client to server: `hello` and `event`;
  - server to client: `welcome`, `tree`, `acknowledged` (events were
    applied and the tree is as it was), and `drain`.
  - **Migration (layer-solidity U01).** `hello` lost `snapshot` and gained
    `secret` and `sealed`; `welcome` gained `secret`; `tree` and `dom`
    gained `sealed`; `drain`'s `snapshot` became `sealed`. A server never
    starts a session from client JSON any more: `LiveApp::root` gets
    `None` for a new session, so a page's live props are only its first
    paint. To keep state across a restart or deploy, call
    `seal_snapshots` with the key every instance shares.
    `rustnative_server::Upgrade` handlers now receive the client's address
    (resolved through trusted proxies) instead of the peer's socket
    address.
  - **Migration (layer-solidity U41).** `tree` and `dom` carried the root's
    `inspect` state to every client in `snapshot`. They carry only what
    `LiveApp::handoff` returns now: an application that uses `Auto`
    implements it (`Some(state.clone())` is the old behaviour).
    `selection_changed`, `tab_selected` and `date_changed` are new events. A
    client resends its unacknowledged events after `welcome`, only to the
    session they were for, and keeps at most `MAX_UNACKNOWLEDGED` of them;
    past that the last value of each control waits for room, and anything
    else (a click) is refused: `LiveClient::refused` counts those, `changed`
    answers when it grows, and a development run says so on standard error.
    An application should show it. `LiveClient::view` has every value not yet
    acknowledged, where it had only text. `sealed` is left out of a frame when
    it is the one that connection was sent last. `ServerFrame::Acknowledged` is new: a client of
    an earlier build passes over it and, as before, sends such events again
    after a reconnect, which the server applies once.
    Every client frame with a `sequence` is answered: one the server cannot
    read (a number no `i64` holds, an event of another build) does nothing,
    is acknowledged, and is named by its number on standard error in a
    development run. A client takes `acknowledged` from any frame that has
    it, one it cannot read otherwise too.
  - The browser client is built (Web milestone H): `LiveIsland` in the
    runtime, with reconnect and the automatic hand-over to the client
    module (`docs/web/wire-format.md`, `pages_in_a_browser`).

## Channels and presence

`Channel` (publish and subscribe) and `Presence` (join, heartbeat, leave,
and members) are service contracts. `LocalHub` implements both in
process. A member whose heartbeats stop is dropped after the timeout.

## Device desired state

- **Twin.** A `Twin<T>` holds the versioned desired state and the last
  reported state.
- **Agent.** The device's `DeviceAgent` reconciles through the
  application's `Actuate`. The hardware may clamp a value, and the report
  says what the device actually is.
  - Offline, the agent keeps the newest desire. Catching up applies only
    that one, not every desire it missed.
  - A change made on the device itself is settled by `DevicePolicy`
    (`DesiredWins` or `LastWriterWins`).
- **Messaging** (`bus`). Each message has a delivery guarantee
  (`AtMostOnce`, `AtLeastOnce`, or `ExactlyOnce`). The bus also supports
  retained values, a last will, and persistent sessions that queue while
  the device is away.
  - `Broker` holds these semantics.
  - `LocalBus` is an in-process client.
  - `mqtt` carries the same broker over MQTT 3.1.1: a packet codec, a
    broker (`MqttServer`), and a client with acknowledgement and
    redelivery.
  - **Access.** An `MqttServer` is made with an `mqtt::Authority`: it
    turns the user name and password in `CONNECT` into a `Principal` and
    decides what that principal may publish and subscribe to. `mqtt::Acl` is
    a table of users with topic-filter rules; `mqtt::Anonymous` admits
    anyone and is for loopback. A client id belongs to the principal whose
    session it is, so another principal cannot resume or wipe it. A
    reconnect under the same client id closes the older connection, which
    can no longer change the session or publish its will.
  - **Transport.** There is no TLS stack in the crate. `MqttServer::serve`
    serves plain TCP and refuses a listener beyond loopback unless
    `insecure_plaintext_beyond_loopback` is set; for TLS, the application
    wraps each accepted connection and hands it to `serve_stream`
    (`MqttClient::over` on the device side).
  - **Bounds.** `mqtt::MqttLimits`: a largest packet (refused before its
    body is allocated), a connection cap, a deadline for CONNECT, a capped
    keep-alive (0 means the cap, not forever), a write deadline, and a
    bound on unacknowledged deliveries per connection. `bus::BrokerLimits`:
    sessions (overall and per principal, with persistent sessions expiring
    while unused), messages buffered per session, retained topics, and
    filters per session. A publisher at `QoS` 1 or 2 is acknowledged only
    once every subscriber has the message: it waits for a slow
    subscriber's room, and a subscriber that takes nothing for
    `max_delivery_wait` is disconnected, its persistent session keeping
    what it had not delivered. A full persistent queue keeps its oldest
    messages; the rest are counted by `Broker::dropped`.
  - **`$` topics.** A filter whose first level is `#` or `+` matches no
    topic starting with `$`, and an `Acl` rule like that grants none.
    An `Acl` user connects only with client ids under its own name.
- **Data models.** `DeviceModel` maps typed state to a standard data
  model's resource paths (LwM2M/IPSO `object/instance/resource`).
- **Commissioning.** Joining a network and provisioning credentials are
  delegated to the existing stacks (Matter, LwM2M bootstrap, cloud device
  provisioning). This framework starts once the device can reach its
  broker.

## Examples

| Example | Shows |
|---|---|
| `examples/collab-notes` | Two devices edit one document offline and converge. `serve` runs the sync server. |
| `examples/live-counter` | A server-held counter that survives a reconnect and a deploy, shown by the Windows client |
| `examples/device-desired` | A device over MQTT that converges on its desired configuration after being offline |

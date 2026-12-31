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
  snapshot, and one that is somebody else's or names nobody: see "Whose copy
  it is"). `sync` has the collection to itself for as long as the network
  takes. An application that shows it meanwhile keeps it in an
  `Arc<Mutex<_>>` and calls `SyncedCollection::sync_shared(&notes,
  &transport)`, which locks it to make a request and to settle the answer
  only. What is written in between is sent by the next sync. For another
  person's copy put a new collection in its place: a sync under way ends then,
  and takes nothing into the new one.
- **Whose copy it is.** Where people sign in, call `notes.set_owner(owner)`
  before `restore`, with a name that is one person's (what the server's
  answers have in `x-rn-owner`, say). A snapshot then says whose it is. **Where
  nobody signs in, call `restore_unowned` in place of `restore`.**
  - `restore` takes nothing of another person's: it answers
    `SyncError::AnotherOwner`, shows none of their records and sends none of
    their edits.
  - **Keep a file for each person.** What somebody did not send yet is only
    there. It is theirs again when they come back, unless the next person's
    snapshot was written over it.
  - The rule is that of `QueryClient::set_owner` ([data.md](data.md)). The
    first owner named takes over what is in the collection. Naming another one
    after that starts over with nothing, and ends a sync that is under way.
  - `restore` refuses a snapshot that names nobody with `SyncError::NoOwner`,
    also in a collection without an owner. So an application that people sign
    in to, and that forgot `set_owner`, is told at its first restart, and does
    not show one person's records to the next.
  - Where people sign in, such a snapshot is one from before December 2026, or
    was made before the owner was named. `restore_unowned` takes it as this
    owner's: call it only if you know that it is.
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
  - **Stamps in a value.** An `LwwRegister` and each entry of an `LwwMap`
    keep a stamp of their own. The server clamps those as it does the
    write's, under every policy, so a device whose clock is far ahead wins
    an entry for 60 s and not for good. It knows them by their JSON: a
    register inside a string or bytes that the application encoded itself
    is not seen, and neither is a stamp that a merge function of the
    application compares by itself. Bound those in that function.
- **Every write is settled.** A write to an unknown collection, one the
  writer may not make, or one with no schema upgrade is refused, never
  left pending to be resent forever.
  What was written is not lost with it: `SyncReport::refused` counts the
  writes that the server refused, and `SyncedCollection::conflicts()` has each
  with its text beside the server's copy (`get`), also after a restart, until
  the application calls `dismiss_conflict(id)`. An application that shows
  neither loses a person's text without a word. `Conflict::wrote` tells a
  record from a deletion, and from a value that an updated application can no
  longer read, which it hands over as it was written.
- **Partial replication.** A `Filter` (a field equal to a value) limits
  what a replica pulls. A record that is changed so that the filter does not
  select it any more leaves the replica, as a deleted one does: the server
  names its id, without the value. A replica restored with another filter
  than its snapshot was read with reads everything again at the next sync.
- **In parts.** A pull returns at most `PAGE` (1000) changes, and about
  `PAGE_BYTES` (512 KiB) of them; `sync` pulls until nothing more is waiting.
  It pushes in parts of that size too, or in smaller ones to a server that
  takes less, and settles each before the next.
- **The largest record.** A record travels whole, so it has to fit in one
  request: 1 MiB of JSON by default (`Security::body_limit`). One character of
  an `Rga<char>` is over 100 bytes of it. A record that the server does not
  take stops no other: it stays pending, and `SyncedCollection::too_large()`
  names it until it is written again. Tell the person: nobody else has it. A
  server with a higher limit has clients that take answers as large (16 MiB
  by default).
- **Restarts.** The server's records have an epoch. A replica
  whose cursor is from another epoch reads everything again. It keeps its
  own writes not yet accepted (and sends them as usual) and drops its
  copies of what the new server lacks: those may be another principal's,
  older than what was lost, or deleted since, so sending them back would
  hand over ownership, roll back, or resurrect.
  - Until the last page is read, the replica shows what it had. A reading that
    is cut off goes on at the next sync from the page it had, also in an app
    started again from a snapshot; nothing is dropped, and no write is held
    against the old numbers, half-way. A first sync has nothing to show
    meanwhile, so it shows the pages as they arrive.
    `SyncedCollection::is_complete()` is `false` until the last page.
  - In memory (the default) each start is a new epoch, with no records.
  - `SyncServer::with_database(db)` (`server` feature, after the
    collections are declared) keeps records, owners, and the epoch in the
    server's `Db`: a restart loses nothing and resets no replica, and a
    write sent again after one keeps its first owner. What a push was
    answered for is stored whole or not at all, in memory too. A server that has accepted
    writes in memory cannot be given one: that is an error. Several servers may share the database; each
    wakes only those who wait at itself, so a waiter at another one hears
    when its wait ends (25 s). After a backup is put back, delete the row
    of `_sync_server` before the start, so that replicas read again. A
    collection cannot change between `Access::Owner` and the others while
    it has a store: its records would mix, so that is refused.
- **Numbers.** Records are numbered per collection, and under
  `Access::Owner` per principal in it. Under `Access::Rule` principals
  share one numbering, so a gap says that something was written which this
  one may not read; not what, or whose.
- **Server push.** `HttpSync::wait(collection, cursor, epoch)`
  (`POST /_sync/wait`) ends when that collection has something new that the
  principal may read, when the server is in another epoch, or after 25 s.
  It answers `Waited { epoch, sequence }`: sync when either differs from
  what was asked. The sequence is lower when the records are an older copy
  than the replica has read. In process, `SyncServer::subscribe(principal, collection)`
  and `newest`.
- **Formats.** Every body is `{"format": 1, "body": …}`, asked and
  answered. An application and a server from different releases may talk to
  each other, so either refuses another number before it reads the rest. The
  server does it with a `415` and stores nothing; the replica keeps its edits
  and says which of the two is older (`docs/formats.md`).
- **A clock that is behind.** Under `LastWriterWins` an edit loses to any
  with a later stamp. A device moves its clock past every stamp it is sent,
  and `restore` past those the replica holds, within its drift bound (60 s);
  one further behind adopts none, and its edits lose until its clock is set.
  `SyncReport::skewed` counts the stamps it refused: tell the person to check
  the clock.
- **Migration (layer-solidity U51).** `SyncServer::push` and `pull` return
  a `Result` (a database can fail; nothing was stored then).
  `SyncServer::sequence` is gone. `subscribe` takes the principal and the
  collection, and `HttpSync::wait` the collection. `/_sync/wait` was a
  `GET` that answered a number: a client from before gets an error there,
  and its pushes and pulls work as they did. Replicas of a server that
  restarts into this version read everything again, as after any restart.
- **Migration, 2026-12.** `SyncError` has `TooLarge`, for a `413`, which was
  `Unreachable`. A `PushReply` may answer for the first of the writes only;
  push the rest again, as `sync` does. It has a new field, `epoch`, the one of
  the server that answered: code that builds a `PushReply` names it
  (`SyncServer::epoch`).
- **A filter and a new server.** What a filtered replica wrote and its
  filter does not want, or what it deleted, is not among what it reads when it
  begins with a server. The next edit of such a record is based on the number
  that the push was answered with. A server from before 2026-12 does not say
  whose number that is: under `ServerAuthority` it still refuses that edit,
  which stays in `conflicts()`.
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
  stay as tombstones: a concurrent insert may name one as its place. An
  element inserted by a clock that is far ahead stays before what others
  insert at the same place later, until that time comes; no text is lost.

## Server-interactive mode

```rust
// Server
LiveServer::new(CounterApp, Duration::from_secs(30)).serve(listener).await;

// Windows client
let client = LiveClient::connect("ws://127.0.0.1:8095")?;
Application::new(RemoteView::new(client), window)
```

To a server on another machine a client goes encrypted. The crate has no TLS of
its own, so the application gives a function that opens the stream, here with
`tokio-rustls`. The client calls it for each connection:

```rust
let client = LiveConnect::to("wss://live.example.com")
    .over(move |host, port| {
        let tls = tls.clone(); // a `tokio_rustls::TlsConnector`
        async move {
            let stream = TcpStream::connect((host.as_str(), port)).await?;
            let name = ServerName::try_from(host).map_err(|error| {
                io::Error::new(io::ErrorKind::InvalidInput, error)
            })?;
            tls.connect(name, stream).await
        }
    })
    .signed_in(move || vec![("authorization".into(), format!("Bearer {}", token()))])
    // The other addresses that a deploy drains to, below.
    .instances(["wss://live-2.example.com"])
    .connect()?;
```

- **Encryption.** `ws://` goes to this machine only (`localhost`, `127.0.0.0/8`,
  `::1`): to any other `connect` gives an error, and nothing is sent, unless
  `LiveConnect::allow_plain_http()` was called. Anyone on the network can then
  read the session's secret, who the person is, and what they see. It is the
  rule for all that says who somebody is
  ([data.md](data.md#what-is-not-sent-in-plain-text)). A server that was reached
  by `wss://` cannot send its clients on to `ws://`, whatever was called.
- **What ends a client, and what it tries again.** An address that can never work
  is an error: of `connect` at once, and later of `LiveClient::failed()`, at which
  the wait of `LiveClient::now` ends. What was shown stays, and what is done then
  is counted by `LiveClient::refused()`. An application should show it.
  - It ends for good: an address that is none, `ws://` as above, `wss://` without
    `over`, an unnamed address that does not let the client in ("Deployment
    draining"), and an error of `over`'s function of the kind `InvalidInput` or
    `Unsupported`. A `401` or `403` of the application's own server ends it too:
    `LiveClient::denied()`.
  - It is tried again, less and less often: no network, a name that does not
    resolve, a server that is away or silent, any other answer, and any other
    error of `over`'s function, a certificate that does not fit among them: the
    network of a hotel gives one until somebody has signed in there. The last is
    logged, once for each reason.
- **Session.** Each connection is a session. Its `ComponentTree` runs on
  its own thread on the server, which sleeps until the client, a task or a
  timer has something for it and then renders what that changed. The tree
  travels as a
  `rustnative_core::wire::WireNode`. The client reconciles each arrival like
  any tree. A control that is read-only is one at a native client too, and
  assistive technology hears it there; a client from before 2026-12-31 shows
  it as one to change, and the server refuses the change. A thread per session means a ceiling: `set_max_sessions`
  (default 1,024) bounds how many a server holds, and a connection past it
  is closed — the page keeps its server-rendered content — while a
  reconnect to a held session always gets in. (The thread of a session just
  let go or replaced may take some seconds to end, and is not counted.)
  What travels back: clicks, text (what is being composed too, where a node
  draws its own), toggles, values, choices, tabs, dates, a virtual list's
  scrolled range, the keys of declared shortcuts, and accessibility actions.
  The node in focus travels with the window's size. Other events stay in the
  browser.
- **Services.** A session renders with what `LiveServer::set_services` was
  given: the message catalogues above all, without which a message shows its
  key (`⟦id⟧`). Give it the `Services` the pages have
  (`ServerApp::page_services`), so that a session writes what the page around
  it was served with. Numbers, money, and dates are the locale's as on a page
  ([`i18n.md`](i18n.md#formatting)). Who is there and the page's request are
  added to them ("Who is served").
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
  (`set_max_sessions_per_client`) and has at most 128 connections
  (`set_max_connections_per_client`), of the 4,096 a server serves
  (`set_max_connections`). Both count a connection from the moment it is
  accepted, before its handshake and its hello. On `LiveServer::serve` behind
  a proxy all clients have the proxy's address: raise both shares there, or
  mount the server on a `ServerApp` that knows its proxies. A connection sending more than 200
  frames a second is closed; a wire key over 1 KiB is dropped.
- **A client that does not read, or is gone.** Each change is sent whole, so a
  session keeps none back: while its connection has not taken the last one it
  makes no other, and then sends what it shows by then. A client that takes
  less than 4 KiB a second for 30 s of waiting is cut off
  (`rustnative_core::listen::WriteDeadline`, the bound a `ServerApp` has; one
  a server is mounted on uses its own `header_timeout` and `min_send_rate`).
  On Linux a person whose line has a few times that speed can be cut
  off too: in tests, some lines of 8 and 16 KiB a second were
  (`docs/server.md`).
  A client that says nothing for 20 s is asked with a WebSocket ping, which a
  browser and `LiveClient` answer by themselves. It has 40 s for its answer, and
  the time that reading what it was sent and has not answered yet takes at
  4 KiB a second, counted up to 1 MiB (256 s): the ping comes behind that on a
  slow line. So one that is gone keeps its connection about a minute, and
  5 minutes 16 seconds at most. What is sent after the ping gives it no more
  time. A connection is cut off at once when its client has come back on
  another. What a client sends waits for its session up to 4 MiB; then the
  connection is not read until there is room. The session of a client that was
  cut off stays for the grace period, as after any lost connection, and then
  ends, whether or not anyone connects again.
- **Events are checked by the server.** The core refuses input at a node
  that is disabled, hidden (itself or through a container), or absent from
  the session's tree, in `ComponentTree::dispatch`: one place for every
  backend and wire, so a client naming a disabled "Delete" never reaches
  `update`. Nor does it by the command's shortcut. In
  `ComponentTree::handle_shortcut`, which every host uses, the declaration a
  key press reaches answers only while one of the controls that invoke it
  could be pressed: not disabled, not hidden, and in a window no other is
  modal to. One that no control invokes answers by its own `enabled`. So a
  component that declares an enabled "Delete" and shows no control for it
  does answer, though a control elsewhere, which invokes another component's
  "Delete", is disabled: disable the command itself.

  A session also asks `ComponentTree::could_send` of each event: whether the
  node it names, as last rendered, could have sent it. A read-only control
  takes no new value, whoever writes the frame; a choice, a tab and a number
  are ones the control has; a virtual list is asked for items it has, and for
  4,096 besides its overscan at most; an accessibility action is one the
  element declares. An event that fails is acknowledged and dropped, so an
  honest client that was a moment late shows what the server has. (Migration,
  2026-12: a virtual list that is not bounded by what it scrolls in, and so
  shows more items than that, stays at its first ones.)

  This holds a client to what the interface offers, and no more. Whether this
  person may delete is still to be checked where the deleting is done.
- **Who is served.** A live part of a page is served to whoever gets the page:
  mount it on the page's route, and the application's middleware and the
  route's guard are its rule too. There is no way to mount one without saying
  who may have it.

  ```rust
  // The page, and its live part `table` at the page's own address.
  app.route("/salaries/:team",
      get(page).authorized::<User, Payroll>().live::<User>("table", &salaries))
  // In the page: Live::<Salaries> with LiveProps::here("table", props)
  ```

  A component asks who is there by the type a handler takes:
  `context.services().extension::<Principal<User>>()`, and
  `extension::<RequestInfo>()` for the page's path, parameters and query.

  - *Not let in.* Nothing is mounted, no state is opened, and nothing of the
    page is sent. A browser is told by one frame, `denied` with `401` or `403`,
    since a page's script cannot read why a connection was refused; every other
    client gets the status as the answer to its handshake. The browser takes the
    live part out of the page, leaves the rest as it is, and tells the page:
    `rn:live-denied` (`docs/web/wire-format.md`). It does not reload, and does
    not ask again. `LiveClient::denied` is the same for a native client.
    `RemoteView` and `Subtree` then say "You are not signed in" or "You may not
    see this", and `RenderMode::Auto` starts no component of the client's in its
    place; to show something else, ask `LiveClient::now` for `ended`. Any
    other refusal, a `404` from an instance that has not the route yet, is asked
    again, less and less often.
  - *From which page.* A browser says from which page it connects, and only one
    of the same scheme, host and port is let in: another is answered `403`. The
    port may be missing where it is the usual one. The server speaks no TLS, so
    whether the site is served over `https` is told by the request:
    - a cookie whose name begins with `__Host-` or `__Secure-`, as the
      framework's session has, which a browser sends over `https` only (and to
      `localhost`, which is let in);
    - `X-Forwarded-Proto: https` (or `wss`), from the proxy in front that ends
      TLS.

    With either, a page at `http://` is refused, since anybody on the person's
    network can answer for one. The log says it, once. **Do you sign people in
    with a cookie of another name, or by something else than a cookie? Then
    have the proxy send `X-Forwarded-Proto`** (nginx: `proxy_set_header
    X-Forwarded-Proto $scheme;`, in the proxy that ends TLS). Without it such a
    page is not told from yours. A site over plain `http` needs nothing. The
    proxy has to pass `Host` on as the browser sent it, as before. (Migration,
    2026-12: the scheme was not compared.)
  - *Not any more.* Signing out ends the person's connections on that instance
    at once. All else is found by asking again: by default every 10 s, so
    **somebody whose session is revoked, runs out, or is ended on another
    instance may see changes for up to 10 s more**.
    `LiveServer::set_check_every` sets another time; each check costs one run of
    the middleware and the guard for each connection. What such a person *does*
    is never handled on an answer older than one second. When the check itself
    fails (the store of ended sessions is down), the connection ends too, and
    the client comes back until it can be answered. The content already on the
    screen stays there for as long as the server cannot be reached.
  - *Whose session.* A session is of one person, as `User` is written to JSON,
    and one page with its query. Somebody else, or the same person with other
    rights in `User`, gets a fresh one, whatever id, secret and sealed state
    they bring. The same person signed in anew goes on. So `User` holds only
    what says who somebody is and what they may do: with a field that changes by
    itself, a time of the last visit, every connection gets a fresh session. A
    `HashSet` in it is the same set in any order for as long as the person stays
    signed in; signing in anew may write it in another, and then starts afresh,
    which a `BTreeSet` does not. Two people whose `User` says the same are one.
  - *What it does not see.* A right that is not in `User` and that the guard's
    `Policy` does not look up is not checked: a `Policy` that reads the database
    is asked each time, and a role written into the session when signing in is
    as old as that. A live page also does not lengthen a session: once it runs
    out, the part leaves the page, however busy it is. In `Auto` mode what the
    client module took over is the browser's, and stays.
  - *Parts for everybody*, or with a rule of their own:
    `server.mount::<()>(app, "/live/clock", |route| route.public())`.
    `LiveServer::serve` and `accept` have no application and ask nobody:
    whoever reaches the listener is served, and a development run says so.
- **The end.** A `LiveClient` ends with its last clone: it sends what was done,
  if its connection is up, and closes with the code 1000, on which the server
  lets the session go. The browser runtime does so when its page is left for
  another. Any other end is a lost connection, and the session waits for the
  grace period.
- **What was begun when somebody leaves.** The tasks that a person's input began,
  and those that these begin, run to their end after the person has left, for the
  grace period at most; what is not done by then is dropped, and the log names
  the page. Work that must be done whatever happens (the process may end at any
  time) belongs in a [durable run](durable.md).
  - What a screen does by itself keeps no session: a clock, a stream
    (`collect`), a task of `SuspendRule::Defer`, which pauses, and the cache of
    `rustnative-data`. But a clock that a click started or set back counts as
    begun by it, and so does a task that every render starts anew: such a session
    stays for the whole grace period. Give periodic work `SuspendRule::Defer`.
  - A task of `SuspendRule::Cancel` is cancelled when the person leaves.
  - What only waits for its time is not waited for, and goes with the session
    without a word in the log: a mutation of `rustnative-data` that is to be
    tried again after a failure, and a job of `BackgroundWork` whose constraints
    do not hold yet.
  - Such a session takes no input, shows nobody anything, and counts against
    `set_max_sessions` and `set_max_sessions_per_client` until it ends.
  - It ends at once where it was known as they left that their right to be there
    had been withdrawn. Otherwise what they had started runs on, for the grace
    period at most: a task that needs the right at its end asks for it itself.
    A check that could not be made (`5xx`, `429`) ends the connection, and says
    nothing about the right.
- **A connection that is gone.** Often nothing says so. The server asks a client
  that is silent, and a `LiveClient` a server that is: after 20 s, and it leaves
  the connection when no answer comes within 40 s and the time a slow line needs
  for what is on its way. It tries again after 0.1 s, then after twice as long
  each time up to 5 s, until a server has it.
- **A connection that the server ends**, as at a drain or when somebody signs out.
  It says so, and waits for the client to close too, for ten seconds at most:
  closed at once, the connection could take the server's last words with it. All
  of them wait at the same time, each in its place among the connections. What
  the client sends meanwhile is not done and not acknowledged, so it sends it
  again where it goes on. Closed at once is one that floods the server, one past
  the ceiling, one that never said hello, and one whose client has come back on
  another.
- **Reconnection.** The client reconnects with its session id and secret.
  Within the grace period the tree is still there, and nothing is lost. A
  client that was on another instance meanwhile brings that one's newer
  seal, and goes on from it instead of the tree that waited; that one goes
  only once the other has started, and a task still running in it is
  stopped. Which seal is newer goes by the last event in it, by the client's
  own number, and not by what a clock or a task changed since: so every event
  the client was told of is there wherever it comes back to, while a change a
  clock or a task made may not be. Two pages that use one session at once can
  still undo each other's events. After the grace
  period, the client offers the sealed state it last received, and the
  new session starts from that. The root component's `inspect` supplies
  the state; `LiveServer::seal_snapshots(sealer, lifetime)` (`server`
  feature, a `rustnative_server::auth::session::Sealer` with the
  deployment's key) seals it with AES-256-GCM, bound to the session, its
  secret, and an expiry. An instance that never saw the session, or was
  restarted, opens any seal of it once within `lifetime` (use 120 s or so),
  so a client can go back that far. Without a key no state leaves the
  server, and a session the server no longer holds starts fresh. When no seal
  can be made (the system gives no random numbers), events are acknowledged
  all the same and the error log says so: until the next seal, the client's
  own lacks them. An event numbered 2^31 or higher closes its connection; no
  client counts that far.
- **What was done offline** is sent once the client is back in the same session,
  and only then. If the server answers with a new session, none of it is sent, and
  the person is not told. The session is the same within the grace period on the
  instance that has it. After a restart, or on another instance, it is the same
  where all of these hold: every instance seals with one key
  (`seal_snapshots`), the root's `inspect` gives its state, the seal that the
  client has is not older than `lifetime`, and the same person asks for the same
  page ("Whose session"). With `seal_snapshots_once` also: no other instance has
  used the seal up, and the database can be read. A client has a seal from the
  last change of the state, the last answer to an event, its last connection or a
  drain, whichever was latest, and gets none while nothing happens. After a drain
  that seal is good for at least half of `lifetime`. After a crash, or a drain
  while the client was away, `lifetime` has to be longer than the time since then:
  who had only read for longer loses the session's state.
- **What a seal costs.** Each answer to an event has a new one, though the
  event changed nothing, since the seal names the event. It holds the whole
  state: a third more than its JSON, plus some 270 bytes, and one use of the
  key. Measured, for one event:

  | State | Answer without a key | Answer with one | At 60 events a second |
  | --- | --- | --- | --- |
  | 10 kB | 58 bytes | 14 kB | 0.8 MB/s |
  | 100 kB | 58 bytes | 138 kB | 8.3 MB/s |

  So keep what `inspect` gives small for a component whose events are frequent
  (a slider, a text field).
- **What must count once.** A client can carry its own session on in more
  than one place, and from one state as often as it asks, for as long as an
  instance holds the session: each answer and each new connection there gives
  that state a new seal, which another instance opens. A payment or a voucher
  therefore belongs in the application's database, with a rule that holds there,
  and not in a component's state. This is so with `seal_snapshots_once` too.
- **A seal used once.** `seal_snapshots_once(sealer, lifetime, db)` records
  the seals used in the server's `Db`. A resume alone uses nothing up: the
  same seal opens again, on any instance, until the client does something.
  So a connection that fails right after a resume, a drain, or a crash loses
  no state. The first event uses the seal up, with every one that lacks
  that event, in one step before it is applied; where another instance was first, that session
  ends and its client starts fresh. A session that ends records the seal
  that followed its last event, so no older one opens. It is not the last
  seal made: what a clock or a task changed after the event may never have
  reached the client, whose own seal then still opens, without that change.
  Records go some minutes
  after the seals they name have expired (the instances' clocks may differ),
  and a client that did nothing leaves none.

  Three limits stay. State is lost when an event was answered, even one that
  changed nothing or could not be read, and the client never received that
  answer (the server was killed, or the connection failed), once the grace
  period is over: the seal it has is used up. A client can go back to an older
  seal of a session whose instance still holds it or was killed; while one holds
  it, again with each newer seal it gets there. And a state that was resumed at a
  second instance and left alone there can be acted on again once the record of
  its use is gone (`lifetime` and some minutes later). While the database cannot be
  read, a session to be resumed starts fresh; where the instance holds an
  older state of it, the connection is closed instead, and the client tries
  again with its seal; if the database stays away until that state's grace
  period is over, the client starts fresh after all. While it cannot be written, a
  resumed session takes no event: its connection is closed, and the client,
  which still has the event, tries again.
- **Deployment draining.** `LiveServer::drain(new_url, pause)` sends each
  client its sealed state and the new address. The clients move to the new
  instance (which must share the key) without losing state. The server must have
  been given that address: `LiveServer::instances(["wss://live-2.example.com"])`,
  or `drain` gives an error that names it and drains nothing. An empty `new_url`
  is the address each client has: the one to use behind a load balancer that
  knows which instances are left.
  **A page stays at its own origin**: it takes the path from a `new_url` with its
  host and port, where its session begins anew, as it is of its address; and for
  any other it asks again where it was. A live part of a page (`LiveProps::here`)
  stays at its page's address. So pages move with their sessions by the load
  balancer alone.
  **A native client must know the new address beforehand**:
  `LiveConnect::instances(["wss://live-2.example.com"])`. Only there, and at its
  first address, it presents its session and its secret and says who the person
  is; the scheme, the host and the port must be the same. To any other address it
  goes as somebody new, and logs which: the session starts afresh there, or, if
  that server lets nobody in who is not signed in, the client ends with
  `LiveError::Unnamed` and leaves the screen as it was. With
  `seal_snapshots_once` and thousands of sessions some last seals may stay
  unrecorded (logged), so an older one opens once, and the application's own
  `Db::blocking_writer` calls may meet their limit meanwhile. Nothing waits for these
  records: give the process some seconds before it exits.
  What a person had begun goes on in the old instance ("What was begun when
  somebody leaves"), and what it changes in the component does not reach the new
  one. And each connection stays until its client has heard where to go and closed
  it, for ten seconds at most once that is sent, however long the pause is: who has
  heard waits by themselves.
  An application the server is mounted on waits for both as it shuts down, so tell
  it to right after `drain`, and keep its runtime until `serve` has returned. It
  waits for `Security::shutdown_grace` at most: leave that at ten seconds or more.
  **With a listener of its own, keep the process until `LiveServer::sessions` is 0,
  for a minute at most.** What was queued for a client goes first, and one that does
  not read holds that up for 30 s; one that reads slowly can take longer than the
  minute, and so can what a person had begun.
  A process that ends sooner can leave a client without its new seal and the
  address. It tries again where it was, with the seal it had, and if nothing has
  happened for longer than `lifetime`, the session's state is lost.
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
  - client to server: `hello`, `event`, and `host` (the window's size and
    safe area, the sizes of the watched nodes, the node in focus, and the
    person's colour scheme, motion, contrast and pointer). A page's `hello`
    says its language and direction, in which the session's tree begins;
  - server to client: `welcome`, `outdated` (the server does not speak the
    client's version), `denied` (to a browser: the person may not see this),
    `tree` (`dom` to a browser, with elements), `acknowledged` (events were
    applied and the tree is as it was), `watch` (the nodes to measure),
    `caret` (where an editor that draws its own text draws it), `shortcuts`
    (the keys that the enabled commands answer), and `drain`.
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
    else (a click) is refused. So is what is done on the screen of a session
    that is over, until the next one has sent its own (but not
    `visible_range_changed`: which rows a list shows that one has to know);
    before `welcome` a `LiveClient` shows nothing. `LiveClient::refused` counts those, the wait of
    `LiveClient::now` ends when it grows, and a development run says so on
    standard error.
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
  - **Migration (layer-solidity U51).** While old and new instances run side
    by side in the deploy that brings this version, an old one can still lose
    acknowledged events, as before.
  - **Migration (layer-solidity U41b).** A native `LiveClient` sends host
    facts. Pass it every event as before: `send` takes
    `Event::FocusGained` and `Event::FocusLost` now, and the session's
    components hear them in their place among the other events, every one of
    them, also those of a time without a connection (the last 64). What is
    typed or composed then in one node that takes raw text is one event for
    each stay in it (less than 4,096 bytes each); of a composition the session
    heard begin it hears the last state and the end too. A session hears `Backspace` from a browser's raw-text editor whether
    or not it is a declared shortcut, and what is pasted there. A host that
    wants the session to lay out for its window calls
    `LiveClient::report_host` with the window's size, its insets, and the
    size of each node `LiveClient::watched` names; without it the session
    keeps the medium size class it started with. `WireEvent::Composition` and
    `ServerFrame::Caret` are new variants, which an exhaustive `match` has to
    name. An older client passes over a `caret` frame, and an older server
    acknowledges a `composition` event and does nothing. `RemoteView` and
    `Subtree` tell their host the caret; a component of your own that shows
    `LiveClient::now` gives it `Seen::carets` with
    `InputRequests::set_arrived_caret_area`, when they change.
  - **Migration (second pass, C1).** A session can move the keyboard
    (`InputRequests::focus`): `ServerFrame::Focus` is a new variant, sent once,
    after the frame that shows the node, and an older client passes over it. A
    client moves the keyboard if it is still where it was as the component
    asked, so an answer that is late on a slow line takes it from nobody.
    `RemoteView` and `Subtree` do this; a component of your own that shows
    `LiveClient::now` gives `Seen::focus` to `InputRequests::focus_arrived`,
    when its number is another. A browser sends as `key_down` also the keys that
    go along a list or a tree of which one row takes the focus; while such a key
    is held on, the next is sent when the last was answered.
  - **Migration (layer-solidity A51).** A `dom` frame names an image by its
    address in the application's image store instead of carrying it, where the
    server is mounted on one (`LiveServer::mount`, which says who can fetch
    it). `BrowserEncoding` and `rustnative_web::live::encode` take one
    more argument, the last, an `Option<&mut LiveImages>`: `set_browser_encoding(Arc::new(rustnative_web::live::encode))`
    is as before, a closure passes it on, and a direct call gives `None`.
    Without this crate's `server` feature there are no such images and the
    type is another one: `set_browser_encoding(Arc::new(|view, names, options, _| rustnative_web::live::encode(view, names, options, None)))`.
  - **Migration (layer-solidity A51, the first frame).** `BrowserEncoding`
    and `rustnative_web::live::encode` take the names of the components in the
    view too, after the view: `Fn(&Node, &ComponentNames, &Value,
    Option<&mut LiveImages>) -> Value`. `Arc::new(rustnative_web::live::encode)`
    is as before, a closure passes them on, and a direct call gives
    `&ComponentNames::default()`. An encoding of your own keys each element by
    `names.key_of(id)`, no longer by `wire::key_of(id)`: the session finds an
    event's target by that.
    A session gives a name to one component only, so an event on its way to a
    row that went finds nothing, though another row came under its key. Two
    limits: it remembers this for its first 4096 names, and a component mounted
    after them goes by a number, so after a deploy it is drawn anew and an event
    sent again to it is lost. And the next instance does not know the names of
    the one before: an event not yet taken when that one ended can reach the
    row that came under the same key.
  - **Migration (layer-solidity L9-F4).** `LiveServer::accept` and
    `accept_from` take the upgraded connection itself, and not a
    `WebSocketStream` on it, so that a listener of your own has the same
    bounds: pass what you gave `WebSocketStream::from_raw_socket`. A client
    of your own has to answer a ping, which a WebSocket library does when it
    is read from. Its answer has to repeat what the ping says, as RFC 6455 asks:
    the server knows by it how much the client has read.
  - **Migration (layer-solidity L3-F30).** A session rendered its whole tree
    some 40 times a second, whether or not anything had changed. It renders
    what changed now, when it changes, as every other host does. A `render`
    that reads the wall clock, a global, or state that sessions share, and
    counted on being called again, shows an old value: have the component
    hear of the change, by a task that sends it a message
    (`context.sleep`, a channel) or by a `Store`. Work left for later
    (`Priority::Deferrable`) is delivered in a session too.
  - **Migration (whole-branch review, finding 3).** `LiveServer::mount` takes
    who is let in: `mount::<User>(app, path, |route| route.signed_in::<User>())`,
    or `mount::<()>(app, path, |route| route.public())` for what it did before.
    Prefer `LiveRoute::live` on the page's route, with `LiveProps::here`.
    `ServerFrame` has a new kind, `Denied`. A session sealed before this by a
    mounted server starts fresh once.
  - **Migration (whole-branch review, finding 5).** Dropping the last clone of a
    `LiveClient` ends its connection and its session, which went on for ever:
    keep it for as long as something shows it, as `RemoteView` does. A client of
    another make that closes with 1000 and means to come back should close with
    another code, or none.
  - **Migration (layer-solidity, live-input).** A session whose client has left
    ended there and then, in the middle of a save that its last click had begun.
    It goes on until that is done, for the grace period at most, and
    `LiveServer::sessions` counts it until then.
  - **Migration (layer-solidity, live-ways).** `LiveClient::connect` and
    `connect_as` give a `Result`: put a `?` after them. A client of a server on
    another machine needs `wss://` and `LiveConnect::over`, or
    `LiveConnect::allow_plain_http()`: `ws://` went out unencrypted, with the
    session's secret and the person's cookie, and `wss://` never connected and
    never said so. If you drain to another address, name it in
    `LiveConnect::instances`, or each client starts afresh there.
  - **Migration (layer-solidity, live-guard).** `LiveClient::changed` is gone,
    and `LiveClient::now` in its place gives what there is and the wait for
    what comes after it in one step. `changed` counted from the first poll of
    its future, so a frame between a look at `view` and that poll was not
    shown until the next one. Write `let (seen, changed) = client.now();`,
    show `seen.view`, await `changed`, and begin again. `RemoteView` and
    `Subtree` do so.
  - The browser client is built (Web milestone H): `LiveIsland` in the
    runtime (`rn-live.js`, which only a page with a live subtree loads), with
    reconnect and the automatic hand-over to the client
    module (`docs/web/wire-format.md`, `pages_in_a_browser`).

## Channels and presence

`Channel` (publish and subscribe) and `Presence` (join, heartbeat, leave,
and members) are service contracts. `LocalHub` implements both in
process, and nothing else can: the traits are sealed. A member whose
heartbeats stop is dropped after the timeout.
Whenever a topic's members change, by a join, a leave, or a member that went
silent, `LocalHub` publishes all of them on the channel `presence:<topic>`.
It notices the silent ones by a task on the tokio runtime `join` was called
on; joined outside a runtime, they go when somebody asks for the members.
A heartbeat does not bring back a member that was dropped, a laptop that
slept for example: it has to join again.

## Device desired state

- **Twin.** A `Twin<T>` holds the versioned desired state and the last
  reported state. `Twin::report(report, clock)` refuses a report stamped more
  than the clock's drift bound (60 s) ahead with `DeviceError::Drift`: the
  device's clock is wrong, and its later reports would never count. A twin
  that holds such a report takes the next good one. (Migration, 2026-12: the
  clock is new; pass the one that stamps the desires.) It says whether the
  report was newer than the one held (`Reported`): one on a newer desire is,
  whatever its stamp, and of two on the same desire the one stamped later.
- **Agent.** The device's `DeviceAgent` reconciles through the
  application's `Actuate`. The hardware may clamp a value, and the report
  says what the device actually is.
  - Offline, the agent keeps the newest desire. Catching up applies only
    that one, not every desire it missed.
  - `report` is the newest report to send, and it stays until `sent` is told
    of it: one that could not be sent is sent later. Store the agent, and a
    restart loses none either. (Migration, 2026-12: `take_reports` took it out
    before it was sent.)
  - A change made on the device itself is settled by `DevicePolicy`
    (`DesiredWins` or `LastWriterWins`). A change stamped more than 60 s ahead
    of the device's own clock, from a time when that was wrong, does not
    count as the later one.
  - A device whose clock fell back, as one without a battery does when it
    starts, stamps after its last stamp and after the last desire, so it is
    heard. Store the agent for that: it holds both.
- **Messaging** (`bus`). Each message has a delivery guarantee
  (`AtMostOnce`, `AtLeastOnce`, or `ExactlyOnce`). The bus also supports
  retained values, a last will, and persistent sessions that queue while
  the device is away.
  - **Exactly once** is kept by the broker across broken connections: a
    persistent session repeats a message under its first packet id until the
    client has said it has it, and never after. It takes a client that
    remembers its ids too. `MqttClient` does not: with it, exactly once
    holds within one connection, and after a break a message may arrive
    again, or one it was publishing not at all. A new message is never taken
    for an old one: in a resumed session the client first has the broker
    forget what it holds under that packet id. Give a command that must not
    run twice an id of its own, and have the device pass over an id it has
    seen.
  - **Whether a message arrived.** `MqttClient::publish` returns when the
    message is written, and sends nothing again. `publish_confirmed` returns
    when the broker has it, and fails if the connection ends first or no
    answer comes within 10 s: keep the message until then, and publish it
    again. While a call waits for the broker, the client takes in what
    arrives, 16 384 messages past its buffer of 1 024. If nobody reads
    `incoming` past that, the calls fail. The broker has been told of what
    is in there, so a program that crashes loses what it had not read. The
    10 s begin when the message is written: a broker that takes no bytes
    holds the call until the connection ends.
    (Migration, 2026-12: `MqttClient::incoming` is an `mqtt::Incoming`, with
    the same `recv` and `try_recv` as tokio's receiver.)
  - `Broker` holds these semantics.
  - `LocalBus` is an in-process client. Dropped, it is detached and its will
    is published; `disconnect` ends it without the will. (Migration, 2026-12:
    a dropped one used to stay attached, and its `incoming` could be moved
    out of it.)
  - `mqtt` carries the same broker over MQTT 3.1.1: a packet codec, a
    broker (`MqttServer`), which delivers again what a client has not
    acknowledged, and a client (`MqttClient`). A persistent session keeps its filters across connections;
    `unsubscribe` takes one from it.
  - **Access.** An `MqttServer` is made with an `mqtt::Authority`: it
    turns the user name and password in `CONNECT` into a `Principal` and
    decides what that principal may publish and subscribe to. `mqtt::Acl` is
    a table of users with topic-filter rules; `mqtt::Anonymous` admits
    anyone and is for loopback. An authority that cannot find out (its
    database is down) answers an error, not "no": a login is refused with
    return code 3, "server unavailable", a message or a subscription ends
    the connection, and the log says why, once a minute at most. A client id belongs to the principal whose
    session it is, so another principal cannot resume or wipe it. A
    reconnect under the same client id closes the older connection, which
    can no longer change the session or publish its will.
    - What a client may subscribe to is asked when it subscribes, and again
      for each filter of a persistent session when it comes back to it. A
      filter it may no longer have is taken from the session then, with the
      messages that waited for it and for no other one: they are never
      delivered. They are counted in `Broker::dropped`, and the log has a line.
      The client is not told, as MQTT has no word for it. Where the
      authority cannot say, the session loses nothing: the client is refused
      with code 3 and finds everything when it comes again.
    - **A connection that is open keeps its filters until it ends**, whatever
      the `Authority` says meanwhile. To take a right away at once, end the
      connection: `broker.attach(&principal, connect)` with the client's own
      principal, its client id and `clean_session: false`, and drop what that
      returns. Nothing is lost by it, and the client is asked about when it
      connects again. What it may publish is asked for each message.
    - `Broker::attach` itself asks nobody.
  - **Transport.** There is no TLS stack in the crate. `MqttServer::serve`
    serves plain TCP and refuses a listener beyond loopback unless
    `insecure_plaintext_beyond_loopback` is set; for TLS, the application
    wraps each accepted connection and hands it to `serve_stream_from`
    (`MqttClient::over` on the device side). `MqttClient::connect` is plain TCP
    too, and gives `MqttError::PlainText` for a login beyond this machine, before
    anything is sent, unless `MqttClientOptions::allow_plain_http` is set.
    (Migration, 2027-01: the login went out unencrypted.)
  - **Large messages.** `MqttClient` takes packets of up to 256 KiB, or
    `MqttClientOptions::max_packet_size` (`connect_with`, `over_with`). A
    larger one ends the connection: `incoming` ends and
    `MqttClient::closed()` is `MqttError::TooLarge` with the length. A
    persistent session keeps such a message, so connect again with a larger
    limit. A message that MQTT cannot carry at all (a topic past 65 535
    bytes) is logged and counted in `Broker::dropped`.
  - **Bounds.** `mqtt::MqttLimits`: a largest packet (refused before its
    body is allocated), a connection cap, a smaller one for the connections
    of one address that have not logged in, a deadline for CONNECT, a capped
    keep-alive (0 means the cap, not forever), a write deadline
    (`min_send_rate`), and a bound on unacknowledged deliveries per
    connection. A client that takes less than `min_send_rate` (4 KiB a
    second) over 30 s of waiting is cut off, and a message begins anew on its
    next connection. So a device on a slower line never gets one that is
    larger than what the connection's buffers hold and its line takes in that
    time (at the default that can be well under 120 KiB), unless the rate is
    set well below its line's. On Linux a line of a few times the rate can be
    cut off too, because the system takes a message in lumps
    ([server.md](server.md)); one so slow that a lump takes it over 30 s can
    be at any rate, also at 0. `bus::BrokerLimits`:
    sessions (overall, per named principal, and for all clients that nobody
    authenticated together, with persistent sessions expiring while unused),
    messages buffered per session, retained topics, and
    filters per session. A publisher at `QoS` 1 or 2 is acknowledged only
    once every subscriber has the message: it waits for a slow
    subscriber's room, and a subscriber that takes nothing for
    `max_delivery_wait` is disconnected, its persistent session keeping
    what it had not delivered. A full persistent queue keeps its oldest
    messages; the rest are counted by `Broker::dropped`.
    The retained values of a new subscription take no room in the buffer:
    they are read one at a time, in turn with what is in it, so all of them
    arrive however many there are. One that is replaced before it was read
    comes as the new message only: for a session that is away, an
    `AtMostOnce` one is not kept, and nothing comes for that topic. (Migration, 2026-12: `LocalBus::incoming` is a
    `bus::Incoming`, with the same `recv` and `try_recv` as tokio's receiver.)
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

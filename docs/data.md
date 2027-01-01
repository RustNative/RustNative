# State, resilience, and data

`PLAN.md` Milestone 47. The worked example is `examples/data-demo`, a task
board over an in-process server. Its tests run it on the headless backend;
`rustnative-windows`'s `native::data_integration` runs the same machinery on
native controls.

The pieces every component can use are in `rustnative-core`: shared state,
error boundaries, supervision, and streams. The data layer is in
`rustnative-data`.

## Shared state

A `Store<T>` holds a value that two distant components both need. It is
provided to a subtree, not made global, and read by *slice*:

```rust
// The provider, once for its lifetime:
let cart = context.provide_scoped_with(|| Store::new("cart", Cart::default()));

// Any descendant:
let cart = context.scoped::<Store<Cart>>().unwrap();
let count = context.select(&cart, |cart| cart.items.len());
```

- `select` records what it read. After an update, the selector runs again,
  and the component re-renders only when its slice is unequal to what it
  saw (`C08`). An update that leaves every slice equal renders nothing.
- Updates apply in the order they are made. An update made from inside
  another is queued and applied right after it.
- `Derived<I, O>` caches a value computed from an input and recomputes it
  only when the input changes by value. Use it inside a selector.
- `Store::inspectable` stores are listed by `rustnative inspect stores`,
  with their values.
- `History<T>` (in `rustnative-data`) gives undo and redo. It can fold a run
  of changes (typing, say) into one step. Bind it to `CommandId::UNDO` and
  `CommandId::REDO`.

`provide_scoped` is also how a service with a narrower lifetime than the
application is scoped (`C16`):

- **Application** scope: `Services`.
- **Window** scope: provided by the window's root.
- **Destination** scope: provided by a navigation entry's screen.
- **Request** scope: on the server, `rustnative_server::RequestScope`
  ([`server.md`](server.md)).

A scoped value is dropped when its provider unmounts.

## Error boundaries and supervision

```rust
context.boundary::<Feed>("feed", props, SupervisionPolicy::RestartWithBackoff {
    initial: Duration::from_millis(200),
    max: Duration::from_secs(5),
    attempts: 3,
}, |failure| Node::column("failed", [
    Node::label("why", failure.message.clone()),
    Node::button("retry", "Try again"),
]))
```

A boundary contains a panic anywhere in its subtree: while rendering, while
handling an event, or while receiving a message. Containing it does four
things:

1. The subtree is removed. Its tasks are cancelled and its effects cleaned
   up, as on unmount, so nothing the panic left inconsistent keeps running.
2. The fallback is shown in its place.
3. The failure is reported, in `ComponentTree::take_failures` and
   `Application::take_failures`, and in the inspection trace.
4. The policy decides what happens next:
   - **Restart with backoff** rebuilds the subtree from new state after a
     delay that doubles each time.
   - **Isolate** waits for a person to press the fallback's `retry` node.
   - **Escalate** passes the failure to the enclosing boundary.

A panic with no boundary above it still reaches the application's
`PanicPolicy`.

The same policies supervise tasks (`TaskScope::spawn_supervised`). A
failure never cancels its siblings. A task that ran for longer than the
longest delay, and than a minute, before it failed has all its attempts
again, and so has a boundary whose subtree stood for that long.

## Streams and off-thread preparation

- `context.collect(stream, map)` delivers each item of a stream as a
  message, for as long as the component is mounted (`C12`).
  - Framework streams are hot.
  - Collection pulls as fast as the stream yields.
  - A producer that must not run ahead of the UI sends through a bounded
    channel.
- `context.prepare(|| build_index(rows))` computes off the UI thread and
  delivers the result, moved, as one message. The component applies it in
  one update (`C09-2`).
  - It runs as blocking work, as `Background::compute` and `deferred` do:
    a few pieces at once (one per core but one, at least two), the rest in
    line.
  - The work must not wait for other blocking work of the same executor.
    Pieces that wait for each other can take every place and wait forever.

## Queries

```rust
let client = context.scoped::<QueryClient>().unwrap();
match client.use_query(context, Query::new(["todos"], fetch_todos).empty_when(Vec::is_empty)) {
    QueryState::Loading => …,
    QueryState::Empty => …,
    QueryState::Failure(error) => …,
    QueryState::Success(todos) | QueryState::Refreshing(todos) => …,
}
```

- **Exhaustive states** (`C29`). A failure with an earlier value keeps
  showing that value.
- **Keys** are hierarchical paths. `invalidate("todos")` marks everything
  under `todos/` stale and refetches what is observed. A fetch already in
  flight may have read the server before the change, so when it settles its
  result stays stale and is fetched again.
- **Deduplication.** One request per key is in flight, however many
  components ask.
- **Two lifetimes** (`C30`). `stale_time` is how long a result is fresh.
  `retain_time` is how long it is kept after its last observer leaves;
  then it is collected.
- **Stale-while-revalidate.** A stale result shows as `Refreshing` while it
  is fetched again. The `Revalidate` policy declares when: on mount, on
  focus (`window_focused`), on reconnect (`set_online(true)`), and on an
  interval.
- **Retries** use exponential backoff with seeded jitter, so the delays are
  deterministic under a `ManualExecutor`.
- **Written data wins.** What `set_data` or an optimistic update wrote is
  not replaced by the answer to a fetch that began before it. The query is
  asked again, once an optimistic update is settled.
- **Cancellation.** A fetch nobody observes any more is cancelled.
- **Structural sharing.** An equal result keeps the cached value's
  identity, so no component re-renders.
- **Pagination.** `Query::infinite` plus `fetch_next_page`. Revalidating it
  loads again every page it had, one after another, and shows them once the
  last has arrived.
- **Windows.** A client belongs to no window: its work runs in the window
  that used it last. When that window closes, the work goes on in another one
  that uses the client. Without one it stops, and the next window to use the
  client goes on with it.
- **Prefetch.** `QueryClient::prefetch`. A result nothing observes is kept
  for its `retain_time` from its arrival; data set under a key no query asks
  for is kept for five minutes.
- **Batching.** A `BatchLoader` gathers the keys that components ask for
  while the UI thread is busy, and loads them in one request. Each
  component receives only its own item.

## Mutations and the offline queue

```rust
let made = client.mutate(
    Mutation::new("add", &task)
        .optimistic::<Pages<Task, u32>>(["tasks"], move |pages| {
            pages.items.push(task.clone()); // it can run again, on newer data
        })
        .invalidates("tasks"),
);
if let Err(refused) = made {
    self.problem = Some(refused.to_string()); // keep the input, tell the person
}
```

- A mutation is data: a kind and a JSON payload. The code that sends each
  kind is registered once with `register_mutation`.
- A payload that JSON cannot hold (a map whose keys are tuples, say) is
  refused: `mutate` returns a `PayloadError`, and nothing is shown, stored,
  or sent. A `NaN` or an infinite number is not refused: it is written as
  `null`, which a server refuses for an `f64` and reads as `None` for an
  `Option<f64>`.
  - Migration, 2026-12 (breaking): `mutate` returned nothing, and sent `null`
    for such a payload.
- Optimistic updates apply at once. When the server rejects the mutation
  each is rolled back, unless newer data has replaced it, and its query is
  fetched again.
- **One queue, in order.** Every mutation joins the queue, made online or
  not. They are sent one at a time, in the order they were made.
  - `with_offline_queue` keeps the queue in the state store, so it survives
    a restart.
  - A mutation that is not accepted yet stays the first, and nothing overtakes
    it. It is sent again after a growing delay: five seconds at first, an hour
    at most.
  - That is so when the server was not reached, when it answered that it
    cannot accept it now, when something the handler needed first failed (an
    interceptor, say), and when it did not answer in time (two minutes;
    `with_send_limit`).
  - After `set_online(false)` nothing is sent until `set_online(true)`.
  - `Cache::held_up` says which mutation holds the queue up (the oldest that
    does not wait for one without a handler, below), its last error,
    and how often it was tried. It is `None` again, and the next mutation is
    sent, as soon as that one leaves the queue, whatever took it out.
    `discard(key)` takes one out of the queue and rolls it back. `queued_mutations` lists them, with the one being sent.
  - An entry leaves the queue once the server accepts or rejects it, or when
    it is a day old. One being sent when the process ends is sent again by
    the next run.
  - A handler that panics rejects its mutation, and the next one is sent.
- **A kind without a handler is kept.** A new version renamed the kind, say, or
  registers its handler late. The mutation stays in the queue, unsent, until a
  handler is registered, which starts it, or until it is a day old.
  - What is made after it and may be about the same thing waits for it: sent
    first, it would be overwritten by the older change later on. Everything else
    is sent.
  - Two mutations may be about the same thing when a query that one names, in
    `invalidates` or `optimistic`, is one of the other's, or above or below it
    (`todos` and `todos/1`). What waits is waited for in its turn.
  - A mutation that names no query may be about anything, so it holds up
    everything made after it. Name the queries, as narrowly as they are.
  - No hold lasts. Every mutation expires a day after it was made, and is then
    dropped, counted in `dropped`; what waited for it is sent, unless it has
    expired too. What was made a minute after it has a minute left. If the
    clock was ahead when it was made and is set back later, the hold is longer
    by as much.
  - `MutationStatus::unhandled` counts them, `unhandled_mutations` lists them,
    both without those that another client of the process sends, and
    `Cache::waiting` says which mutation waits for which, those included. The log
    names each such kind once, as soon as the queue is loaded in a tree, online
    or not.
  - When you rename a kind, keep a handler of the old name, or move each over:

    ```rust
    for old in client.unhandled_mutations() {
        if old.kind == "rename" {
            let _moved = client.rename_mutation(&old.key, "retitle", old.payload);
        }
    }
    ```

  - `discard(key)` drops one. A renamed one keeps its idempotency key: if an
    earlier version had sent it and the server ran it, a Rust Native server
    refuses the new request (`422`) rather than run it twice. It then counts as
    rejected and is rolled back, though the first request had its effect; the
    queries it names are asked for again and show it.
  - Where several windows or processes share the store, one that has the handler
    sends it, after the earlier ones that another window sends and that may be
    about the same thing. A version from before 2026-12 on the same store rejects it.
- **One key for each request.** So that a mutation sent twice runs once, its
  handler's writes carry an idempotency key, the same on every attempt.
  - `Endpoint::write` and `Endpoint::call` send it, to the client's own
    origin. A handler that sends another way sends `MutationRequest::key` as
    the `idempotency-key` header.
  - `Endpoint::write` also says what the answer means for the mutation:

    ```rust
    client.register_mutation("add", move |request| {
        let http = http.clone();
        async move { ADD.write(&http, &[], Some(&request.payload)).await }
    });
    ```

  - The server must honour the key. A Rust Native server does.
- **When no one knows whether it ran.** A handler on the server can be cut
  off, or fail after it has changed something. Sent again, the mutation is
  then told only that it ran before (`x-rn-replayed`) and how that ended
  (`x-rn-first-status`: a `5xx`, or `interrupted`).
  - `Endpoint::write` answers `MutationError::OutcomeUnknown`. That is
    neither success nor a conflict, and the mutation is not sent again: the
    same key gets the same answer, and another key could run it twice.
  - It leaves the queue and is rolled back. The queries it updated and those
    it names in `invalidates` are fetched again, so the screen shows what the
    server has.
  - `MutationStatus::unknown` counts these, apart from `rejected`. Tell the
    person to check before they do it again.
  - A server that says it ran before and names no first status (an older one)
    is read the same way.
- **Signing in or out is not a mutation.** Call it directly, and show its
  answer. The queue sends later, when the person may have gone on or left. And
  the answer to a repeated request does not bring the first one's cookie
  again, so a sign-in could count as accepted with no one signed in.
- **Another person.** `set_owner` with another owner than the one named
  before empties the query cache, cancels the fetches and mutations in
  flight, and drops the previous owner's queue from memory and the store.
  The images they fetched go from the disk cache of every `ImageLoader` made
  with the client.
  Local tables, a `ResponseCache`, and the `HttpClient` with the previous
  token (in an `ImageLoader` too) are the application's to replace. Replace them in the same event
  handler as `set_owner`, in either order.
  - If the store refuses at that moment, what this client knew of is dropped
    once it accepts. What the same person makes after signing in again stays.
    If the store could not be read, so does what the client had not seen
    (another process's).
  - What was made signed out goes the same way: it is dropped when someone
    signs in. Another process that shares the session may not know yet that
    they did. What it still sends says that it was made signed out, and a Rust
    Native server refuses it: it is rejected and rolled back, and never runs as
    the person. A handler that does not send through an `Endpoint` sends
    `MutationRequest::owner` as `x-rn-owner`, or `x-rn-signed-out: 1` when
    there is none.
  - For a client in a browser and an API on another origin, that API's
    `Access-Control-Allow-Headers` has to name `idempotency-key`, `x-rn-owner`
    and `x-rn-signed-out`, or the browser does not send the write.
- **Nothing of another person's shows.** What an earlier run left of someone
  else's stays stored until it expires. It is neither listed nor counted.
- **Several clients on one store** (one for each window, say) keep each
  other's mutations, and each sends its own. A client takes over what a
  closed one left.
- **Two processes on one store** share its queue, and neither loses what the
  other writes. The one that sends a mutation claims it in the store for 30
  seconds, and renews that every ten. It begins no handler on a claim that
  has lapsed: after the computer slept, say, it claims the mutation again, or
  leaves it to the other.
  - "Begins" is the first poll of the future the handler returned, not the
    first byte on the network. A token renewed first, a retry in the handler,
    and its second write are not checked again.
  - The handler can be called more than once for one attempt, so do the work
    inside the future, not before returning it.
- **The other sends the mutation again**, under the same key, when the process
  that claimed it ends, or does not renew its claim in time while its request
  is on its way: it is suspended, its UI thread stands still for about 20
  seconds, it cannot write to the store, or the system clock is set by more
  than ten seconds. A server that ignores the key can then see that write
  twice.
- **Two machines on one store** are not supported, even where the file system
  shares its locks between them. A claim is judged by the system clock: when
  one machine's clock is more than ten seconds off the other's, both can send
  the same mutation. Give each machine a store of its own.
- **When the store fails,** the queue stays in memory, `MutationStatus::unsaved`
  is true, and the store is tried again within half a minute. If a mutation
  waits for that, `Cache::held_up` has the store's error. The log has it too.
- **When the store loses the queue** (its file is deleted, or damaged and an
  older one read), a running client puts back what its process made, or found
  there when it started. The log says so.
  - What a sign-out dropped, or the person gave up, is not put back, even if it
    was in another process: it is noted under a key of its own.
  - A mutation that another process has sent since this one last looked can then
    be sent again, under the same key.
  - A loss cannot always be told from sending, and its mutations are then gone,
    unsent: if the store went back to an older queue and others wrote more than
    16 times before this client looked, or if an older version of the
    application, which names no writes, wrote in between. The log then says how
    many mutations are not there any more, and that it cannot tell why.
- **To wipe the queue,** call `set_owner` with another owner
  (`Owner::SignedOut`, say), or `discard` each of `queued_mutations`, in each
  window and each process. Removing `OFFLINE_QUEUE_KEY` from the store does not
  wipe it: a running client takes that for a loss, and puts the queue back.
- **Conflicts** follow the client's `ConflictPolicy`:
  - `ServerWins`: roll back.
  - `ClientWins`: send again with `force`.
  - `Merge(fn)`: send the merged payload with `force`. The server's version
    is `None` when its answer had none in it (a version that is `null` is
    `Some`). What is sent then overwrites a version the function has not seen,
    so a merge that cannot be done safely refuses: it returns `None`, and the
    mutation is rejected and rolled back.

    ```rust
    ConflictPolicy::Merge(|mine, theirs| {
        let mut merged = theirs?.clone(); // no version: refuse
        merged["title"] = mine["title"].clone();
        Some(merged)
    })
    ```

    The function must be deterministic: a run that is repeated must merge the
    same way.
  - The forced request is another request, so it has its own key, made from
    the first one's.

## Forms

```rust
const EMAIL: Field<String> = Field::text("email");
const AGE: Field<i64> = Field::integer("age");
let schema = Schema::new()
    .field(EMAIL, [Rule::Required, Rule::Email])
    .field(AGE, [Rule::Range(13, 130)])
    .constraint("users_email_key", EMAIL, "is already registered");
```

- A `Changeset` holds raw input as typed. It is bound two ways: `set` from
  the field's change event, and `raw` for the text shown.
- It tracks what is dirty.
- `validate` returns typed output (`Valid::get(AGE)` is a
  `Result<i64, NoValue>`) or per-field errors. Each error has a stable code
  for translation. A field the schema does not have, or has with another
  type, was not checked, so `get` is an error; so is a number that is not
  required and was left empty.
- The server checks raw input with the same `Schema::check`. The errors and
  messages are the same.
- What each rule means is one file, `src/forms/rules.rs`, written in the
  client subset. A test translates it to JavaScript and holds the browser's
  answers to the server's (`tests/forms_client.rs`). They differ in one
  case: a whole number past ±(2^53 - 1), which JavaScript cannot hold
  exactly. The server and native clients read it. In the browser the field
  has the error of a value that is no whole number.
- A storage constraint violation maps back to its field. One the schema does
  not map fails the submission without showing its database name, which is
  written to the framework's log.
- `Form` adds the submission lifecycle: `Idle`, `Submitting`, `Succeeded`,
  and `Failed`.

## Persisted state across versions

`Migrations::new().step(2, up, down)` moves a value up or down one
version.

- `VersionedStore` wraps the state store. It writes an envelope carrying
  the version, and migrates on load. Milestone 30's persisted component
  state therefore survives an update that changes its shape.
- A value written before versioning counts as version 1.
- A value that this version cannot read is never replaced or removed.
  `load`, `save`, `update`, and `remove` all refuse it. That is a value from
  a newer version (so rolling an update back and then forward again finds it
  intact), one that a migration step fails on, and stored bytes that are not
  JSON. `quarantine` sets such a value aside, and keeps it.
- `save` refuses bytes that are not JSON once there are migrations. With no
  migrations, bytes that are not JSON pass through untouched.
- `dry_run` reports what a migration would do without writing anything. It
  names a key that the store could not read, with the reason, and leaves out
  only one under which nothing is stored.

## Navigation state

The navigation stack is typed state. Its saved state is each destination's
route: the subset a destination declares worth restoring (`C14`).

`NavigationStack::saved_state(SAVED_STATE_BUDGET)` refuses anything over
64 KiB and names the largest entry. An oversized destination is therefore
found in development, not dropped by the host.

## Local tables

A `LocalTable<T>` is kept in memory, and in the state store if asked.

- Its `live(context, filter, order)` query re-renders its component only
  when the result changes. Use it as a virtual list's source.
- The **repository pattern** (`C31`): the network writes to the table, and
  the UI reads from it.
- A `PagingSource` loads the pages a list's visible range needs and does
  not have. It fills gaps and never refetches what it holds, until
  `refresh()` forgets every page, those still loading included.
- `LocalTable::persisted` takes the component's `Background`. A save writes
  the whole table, so the first change of a UI-thread turn is saved at once
  and the later ones together when the turn ends. A process killed before
  the turn ends loses those later ones; `flush()` saves them now. A save that
  fails is still owed, and `flush()` returns its error. It is tried again after
  5 s, then after pauses that double up to 30 s, and once more when the
  component tree is dropped. `upsert` does not say whether the row was
  stored: call `flush()` where that matters, and on `Lifecycle::Suspending`
  and `Lifecycle::Terminating`, after which the system may end the process.
  A change that was refused counts from when it is saved, so it can replace a
  later one of another table to the same row. To empty a table, remove its rows,
  not its key in the store: a save still owed writes all of them again.

## HTTP

`HttpClient` wraps any `HttpService` with interceptors:

- `BearerAuth` adds the access token, and refreshes it once on a 401.
  - The token goes only to the origin of the client's base URL. A request to
    any other (a "next page" link in an answer, say) carries none.
  - Over plain `http` to another machine a request fails instead, unless
    `allow_plain_http()` was called ([below](#what-is-not-sent-in-plain-text)).
  - Requests answered 401 together share one refresh. `refresh` must not send
    through the same client: a 401 to that request is an error.
  - A base URL without an origin (no scheme, or a `user@`) makes every
    request fail, rather than go out without the token.
  - A mutation refused for either reason is kept, and `Cache::held_up` says
    why: nothing was sent, and an update of the application can put it right.
  - The token is one person's. On signing in as another, make a new
    `BearerAuth` and `HttpClient`.
- `Retry` retries idempotent requests on a transport error or a 5xx.
- `Logging` records the latest 1000 requests, without their queries.
- `ResponseCache` revalidates with the `ETag` and answers a 304 from cache.
  - It caches per URL and headers, so one account never uses or revalidates
    another's response. It runs last, wherever it was added.
  - It keeps 256 responses (`with_capacity`) and 32 MiB, and nothing marked
    `no-store`. It does not see cookies the host adds: call `clear()` when a
    person signs in or out.

An interceptor of your own that adds a credential asks
`next.to_own_origin(request.url())` first.

**An HTTP request to a plain `http://` address** is refused by Android unless the
application's own manifest allows it ([android.md](android.md#services)); Windows
and Linux send it as asked. The same on all three: a host with pins is refused over
plain `http`, a redirect never goes from `https` to `http`, and `BearerAuth`
sends no token over it to another machine unless `allow_plain_http()` was called.

`Endpoint::get("todos/{id}")` declares a typed call. Each value is
percent-encoded, so it stays one path segment; a missing value, an empty
segment, and `.` or `..` are errors. So is every call through a client whose
base URL is neither one with an origin, nor empty, nor a path such as `/api`:
nothing is sent, and a mutation is kept.

**What each host does by itself** with a request and its answer (read in our
code and the hosts' own):

| | Windows (`WinHttp`) | Linux (`SoupHttp`) | Android (`AndroidHttp`) |
|---|---|---|---|
| Cookies an answer sets | Never kept | Never kept | Never kept, unless the application sets a `CookieHandler` for its process |
| A body without a `Content-Type` | Sent without one | Sent without one | A POST, PUT or PATCH is sent as `application/x-www-form-urlencoded` |
| Compression | Asks for none. An answer that comes compressed is handed over as it came, with its `Content-Encoding` | Asks for it, also where the request does not, and hands over the text; the answer's `Content-Encoding` stays | Asks for gzip where the request has no `Accept-Encoding`, and hands over the text without a `Content-Encoding`; where the request has one, as it came |
| A GET or HEAD with a body | Sent | Sent | An error, and nothing is sent: Android would make a POST of it |

So name the `Content-Type` of every body (the calls of `Endpoint` do), send no
body with a GET, set a cookie as a header of the request that needs it, and
leave `Accept-Encoding` alone. `response_limit` counts the text that is handed
over.

The host services of Windows (`WinHttp`), Linux (`SoupHttp`) and Android
(`AndroidHttp`) enforce `CertificatePins`. A pin is the SHA-256 digest of a
public key (the certificate's subject public key info), so a certificate
renewed for the same key passes. Each host has two: the key it uses, and a
backup. Pins come on top of the system's own check of the certificate, and
hold for the HTTP service alone: a web page, a video or an MQTT client opens
connections of its own, which know nothing of them.

```rust
let pins = CertificatePins::new().pin("api.example.com", KEY, BACKUP_KEY)?;
```

```sh
# KEY, from the certificate the server uses now
openssl x509 -in server.pem -noout -pubkey | openssl pkey -pubin -outform der | openssl dgst -sha256
# BACKUP_KEY, from a private key kept for later
openssl pkey -in backup-key.pem -pubout -outform der | openssl dgst -sha256
```

- **Renew for the same key.** Some tools make a new key each time unless they
  are told not to (Certbot: `--reuse-key`). Applications already out refuse a
  key they do not know.
- **Make the backup key now**, and keep it apart from the server. When the
  key in use is lost, get a certificate for the backup key. Applications
  already out accept it. Ship an update that pins a new backup.
- **A backup that is no real key is none.** Two pins that are the same are
  refused; two that differ cannot be checked further.

The key is checked before anything of a request to a pinned host is sent: its
address, its headers, its body. On Windows it is checked at every request, over
a kept connection too, and where WinHTTP sends a request again by itself.
Microsoft does not promise that nothing is sent before the check: it is
measured, on Windows 11 (build 26100), and a test counts it at the server at
each run. Should WinHTTP ever send the headers without the check, the body is
not sent and the answer is refused. A request it sent again without the check,
after a key had passed, would not be caught.

An answer that did not come over a connection with a pinned key, such as a
proxy's own, is refused; on Windows the error says that no certificate was
seen. Plain HTTP and redirects are refused for a pinned host.

On Windows a server that asks for a client certificate is told that there is
none. (Migration, 2026-12: such a request failed.)

A response that breaks off is an error on every host, never the part of it
that came. `WinHttp` also refuses one that names both a `Content-Length` and a
`Transfer-Encoding`, since nothing there tells whether all of it came.

`WinHttp` signs in nowhere by itself: a server's 401 or a proxy's 407 is the
application's to answer. (Migration, 2026-12: Windows answered Negotiate and
NTLM with the account of the person at the machine: by its documentation to
servers of the local intranet, and in our test on one machine to a proxy too.
Behind a proxy that wants such a sign-in, requests now end with its 407; there
is no way yet to ask for the old answer.) Of a 407 to an `https` request the
application gets the status and the headers, not the text. A proxy that refuses
with a chunked answer ends the request in an error (WinHTTP's 12152).

A client that has any pins connects only to hosts written plainly: ASCII
letters, digits, `-`, `_` and `.`, or an IP address. Another spelling
(`api%2Eexample.com`, full-width letters) could reach a pinned host without
its pins. Write an internationalized name in its ASCII form (`xn--…`).
`CertificatePins::pin` refuses a host that is not plain.

### What is not sent in plain text

What says who somebody is goes encrypted, or stays on this machine
(`localhost`, a name under it, `127.0.0.0/8`, `::1`). To any other machine over
`http://`, `ws://` or plain TCP it is an error, and nothing is sent. The way out
has one name everywhere, for a network that you trust: `allow_plain_http`. It
holds for

- the token of `BearerAuth`;
- the headers given to `server_fn::call`, `fetch_component`, `HttpSync`, and
  `follow` and `cancel` of `rustnative-durable`: a `CallerHeaders`, which a slice
  or a `Vec` of headers is made into;
- the headers of a native client component's calls (`ClientConfig`);
- a `LiveClient`, signed in or not, as its session has a secret
  ([sync.md](sync.md#server-interactive-mode));
- the login of an `MqttClient`;
- what the `TrafficSplitter` passes on for visitors
  ([deploy.md](deploy.md#a-long-lived-server)).

```rust
let who = CallerHeaders::from(&[("Authorization", bearer.as_str())]).allow_plain_http();
let notes = call::<ListNotes>(&*http, "http://10.0.0.7:8080", &(), who).await?;
```

The rule is one function, `rustnative_core::services::in_the_clear`. In a client
of your own, put the headers on with `CallerHeaders::on`, or ask the function
itself. The framework sees what is in the headers: a password in the input of a
call is yours to keep off plain `http`. Requests that carry nothing of the kind
go out as they are written.

A name under `localhost` counts as this machine. `LiveClient` and `MqttClient` see
to that themselves. For an HTTP request the system looks the name up, and some ask
the network: write `localhost`.

## Long-running work

- `Operation<P, R>` covers a long-running operation (`C87`). It has a goal,
  progress reports, cancellation, a result, and a store for components to
  select. Work that fails leaves its own error in the state
  (`OperationState::Failed`, a `rustnative_core::AppError`). Starting a new goal pre-empts the running one, whose progress
  reports then go nowhere.
- `StateMachine<S>` is a state machine on an enum (`C10`).
  - Entering a state can start work in its `StateScope`, and leaving the
    state cancels that work.
  - `to_mermaid()` draws the machine.
  - `StateMachine::check(&first)` lists the states no path reaches and the
    transitions never taken; assert that it is empty in a test. A debug build
    also writes them to the framework's log when the machine is made.
- `BackgroundWork` runs a job once its `Constraints` hold: the network,
  external power, or `max_delay` after it was scheduled, whichever comes first.
  - On Windows, `WindowsConditions` answers with `GetSystemPowerStatus`
    and `WinINet`.
  - When the host cannot say whether there is a network or power, a job that
    needs it waits, until `max_delay` if it has one, and the log says so once.
  - A desktop application has no scheduler outside its process, so jobs
    run while it runs.

## Images

`ImageLoader::use_image(context, url, Some((w, h)))` is an image query,
keyed by URL and size, so it is deduplicated, retained, and cancelled like
any query.

- Fetched bytes are also kept in a disk cache. Each entry records its URL
  and the owner it was fetched for, and is served for those only; an entry
  that cannot be read or decoded is fetched again. Entries are written
  atomically, readable by the user alone.
- A picture that is one person's is never shown to another: `set_owner`
  empties the memory and removes the previous owner's entries from the disk.
  Tell a client that is there for images alone the owner too, and name the
  owner before the first picture that is theirs: what was fetched before that
  is nobody's, and is removed from the disk once an owner is named.
- An answer marked `no-store` is not written to the disk. `ImageLoader::clear`
  forgets every image.
- The formats are those of the platform's decoder. PNG and JPEG are the two to
  use for a picture that is shown everywhere:

  | format | Windows (`WicDecoder`) | Android (`BitmapDecoder`) | Linux (`PixbufDecoder`) |
  |---|---|---|---|
  | PNG, JPEG | yes | yes | yes |
  | GIF (its first picture), BMP | yes | yes | yes |
  | ICO | yes | yes | yes |
  | TIFF (its first page) | yes | no | yes, but not with more than 64 bits for a pixel |
  | SVG | no | no | yes, where librsvg's loader is installed |
  | WebP | with the WebP Image Extension | yes | **no** |
  | HEIC | with the HEIF Image Extensions | from Android 9, on devices that have it | **no** |
  | AVIF | with the HEIF and AV1 extensions | from Android 12 | **no** |
  | TGA, PNM, XPM, XBM | no | no | no |

  What Windows and Android read is from Microsoft's and Google's documentation,
  and was not tried for each format. A format that is not read is refused with
  an error that names it. Neither a terminal nor a server has a decoder of its
  own: give the loader one (`ImageDecoder`). `PortableDecoder` reads PPM, for
  tests.
- A photo (a JPEG) is shown as its camera was held, which the camera wrote into
  it (Exif's orientation): Windows' and Linux' decoders turn it, and
  `ImageDecoder::dimensions` tells the size it has then. A decoder of your own has
  to do the same.
- Both caches are bounded in bytes: the disk cache by
  `ImageLoader::disk_budget` (default 256 MiB, least recently used first),
  decoded images by `memory_budget` (default 128 MiB). Past the memory
  budget, images nothing shows are dropped before their retention time;
  images on screen are never dropped.
- No image is decoded larger than `ImageLoader::MAX_SIDE` (8192) on a side
  or `MAX_PIXELS` (4096 × 4096) in all. The limit is in the size each
  decoder is asked for, sized from the image's declared dimensions, and the
  decoders keep to it before they allocate:
  - `PortableDecoder` allocates the fitted size only.
  - Android's `BitmapDecoder` subsamples while decoding, so the bitmap is
    within `MAX_PIXELS` before it is allocated.
  - Linux's `PixbufDecoder` decodes PNG, JPEG, GIF, BMP, TIFF, ICO and SVG
    images; any other format is refused outright. It reads the size from the
    header itself, before any loader has the image: a newer gdk-pixbuf (seen
    with 2.44.5 on Ubuntu) leaves the decoding to glycin, in a process of its
    own, which says the size only with the whole image decoded. It refuses an
    image declaring more than `MAX_PIXELS` unless its loader scales while
    decoding (SVG and JPEG). JPEG scales by at most 1/8 while decoding, so it
    can briefly hold up to 8192 × 8192 (four times `MAX_PIXELS`) whatever size
    was asked for. Of a GIF each frame counts at its own size, of an ICO each
    picture in it, and of a TIFF the first page, with its tiles; a TIFF of
    more than 64 bits for a pixel is refused, and so are a BigTIFF and one
    packed in a way not named in TIFF 6.0 or its supplements (WebP, JPEG
    2000).
  - An SVG on Linux may hold pictures (`data:` addresses in `image` and
    `feImage`) of the same formats. Each is decoded at its own size, however
    small it is shown, so all together may declare no more than
    `MAX_WHOLE_PIXELS` (below). Nothing outside the SVG is loaded. An SVG that
    cannot be read for sure is refused: one with a picture of another format
    (WebP, AVIF); one that names an encoding other than UTF-8, ASCII, ISO 8859
    and Windows 1250 to 1258; one with a `data:` address anywhere else, as in a
    `use`, a fill or a style, unless it is a font's in base64; one with an
    `include`; and one that uses an entity of its DOCTYPE in the text, in a
    picture's address or as a part of an attribute.
  - Windows's `WicDecoder` scales while it copies pixels.
- A decoder has to keep all of some images before it has the first row,
  whatever size is asked for: a progressive JPEG, one with each color in a
  scan of its own, and an interlaced PNG. Such an image may declare at most
  `ImageLoader::MAX_WHOLE_PIXELS` (67,108,864, as many as 8192 × 8192 has);
  the decoders of Windows, Linux and Android refuse a larger one by its header.
  Without that, Windows' decoder took 514 MB for a gray progressive JPEG of
  16384 × 16384, in a file of 0.5 MB, and 386 MB for an interlaced PNG of that
  size, to show either at 256 × 256. An image of another format counts as one
  that is kept whole, so a TIFF, WebP or HEIC image of more pixels is refused,
  and so does one whose header cannot be read for sure; on Windows and Android
  a plain PNG or JPEG may be larger. On Linux no JPEG may, since glycin keeps
  each whole, and a PNG or JPEG whose header cannot be read for sure is refused
  at any size: one with stray bytes between its segments too, for example.
- **That limit bounds the memory; it does not make it small.** A file of half a
  megabyte that declares 67 million pixels still costs several hundred MiB for
  as long as it is decoded, whatever size it is shown at. The most that was
  measured for one image, a progressive JPEG with four colors: 942 MiB on Linux
  (the peaks of glycin's process, 711 MiB, and of the application's, 231 MiB,
  added up), and 517 MiB on Windows. With three colors it was 814 MiB (583 and
  231) and 387 MiB. Images are decoded on the application's executor, and the
  shared one has two threads: by calculation from that, two such images at once
  take 1 GiB on Windows and near 2 GiB on Linux. An executor of your own with
  more threads raises that. What a TIFF takes on Windows was not measured.
  On Ubuntu an SVG with one progressive JPEG of 8192 × 8192 in it, as many
  pixels as it may have, took 724 MiB in glycin's process, and one with four
  different ones of 4096 × 4096 387 MiB.
- An application that shows strangers' pictures cannot set that limit lower. It
  can give the loader a decoder of its own (`ImageDecoder`) that asks the
  platform's for the `dimensions`, refuses what is too large for it, and leaves
  the rest to the platform's. That does not reach the pictures in an SVG: refuse
  SVGs from strangers there, or have your server make small PNG or JPEG files
  of what they send.

## Owed

- A hidden subtree's stream collection pauses (Milestone 54). A query's
  interval revalidation still runs while its only observers are hidden.

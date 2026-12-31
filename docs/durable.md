# Durable and event-driven execution

`PLAN.md` Milestone 56. `rustnative-durable` runs work that must survive
restarts, and work that arrives as events rather than as requests. It keeps
its records in SQLite, through `rustnative-server`'s data layer.

## Workflows

```rust
struct Fulfil;

#[async_trait::async_trait]
impl Workflow for Fulfil {
    const KIND: &'static str = "fulfil";
    type Input = Order;
    type Output = String;

    async fn run(&self, context: &mut WorkflowContext, order: Order) -> Result<String, WorkflowError> {
        let paid = order.clone();
        context.transactional_step("charge", move |tx| charge(tx, &paid)).await?; // exactly once
        context.sleep(Duration::from_secs(86_400)).await?;            // a durable timer
        let approved: bool = context.signal("approve").await?;       // a person decides
        context.step("ship", |key| book_courier(&order, key)).await?; // with an idempotency key
        context.compensate("refund", move |key| refund(order, key));  // undone if a later step fails
        Ok("shipped".into())
    }
}

let engine = LocalEngine::new(db)?.register(Fulfil);
engine.start::<Fulfil>("order-42", &order).await?;
engine.run_until_idle().await;
let sent = engine.signal("order-42", "approve", &true).await?;
assert_eq!(sent, Signalled::Taken); // `Refused`: nobody has it
```

- **Replay.** Every step's result is recorded. After a restart the
  workflow runs again from the top, and each recorded step returns its
  recorded result instead of running.
  - `examples/workflow-crash` kills its own process twice: after a step,
    and in the middle of one.
  - The next run completes, and each step has run exactly once.
- **Exactly once.**
  - `transactional_step` commits the step's database effect together with
    its journal entry. Its work runs on the database's own thread, so it
    owns what it uses. Pass on the errors of its statements: at some of them
    (a full disk) SQLite rolls the whole transaction back, and a step that
    succeeds all the same is not recorded, and runs again.
  - `step` covers effects outside the database. It gives the work an
    idempotency key (`execution:position`) to pass to the system it calls,
    so a retry after a crash repeats the same key. This stays true
    whatever the engine does: a step whose work ran and whose result was not
    recorded (a crash, a lost lease, a busy database) runs its work again.
    The system it calls has to do the work of one key once.
  - A time limit belongs inside the step's work, where running out of it is
    a recorded failure. Around the step (`tokio::time::timeout`, `select!`)
    it stops the work at a point nobody knows: the run is over, nothing is
    undone, and the step runs again later with the same key. A limit that
    is always too short does not go on for ever: each run counts as an
    attempt and waits longer, and after five the execution is parked, with
    the step whose end is unknown in its reason, and still nothing undone.
  - A compensation gets such a key too (`execution:position:undo`), the
    same on every attempt and never a step's: pass it on, so that a refund
    whose runner died before the record is not made twice.
- **Timers and signals.**
  - `sleep` counts from when the execution first comes to it, however long
    the steps before it took, and records its wake time, so after a restart
    the workflow waits only for the time that is left. `now` is the time at
    that moment too, and the same on every replay.
  - What an execution has recorded stays: a new version of the application
    changes neither a wake time nor a `now` that is in its journal.
  - `signal` waits for `LocalEngine::signal`. An approval is a signal that
    carries `true` or `false`.
  - Start first, then signal. `LocalEngine::signal` answers `Signalled`:
    `Refused` means that nothing was kept, since there is no such execution
    (yet), it finished, or it is being undone. The compiler warns where the
    answer is not looked at.
  - A signal wakes only an execution that waits for one. One that sleeps, or
    waits for its next try after a failure, reads it when that time comes.
  - A waiting workflow does no work until it is due: a sleeping one until
    its wake time, one waiting for a signal until the signal is sent.
- **Failures are journaled.** A step whose work fails records the failure,
  and a replay returns that failure again, so a workflow that handles it
  takes the same branch every time. The work's error is a
  `rustnative_core::AppError`: `?` makes one of every error, and `.into()`
  of a text. The journal keeps what the error says, not its type, so the
  first run has the error itself (`source()`) and a replay only its text:
  branch on what `WorkflowError::Failed` says, never on the type it holds.
- **Compensation.** If the workflow fails, each `compensate` registered
  for a completed step runs, newest first. A compensation that succeeds is
  journaled. The runner renews its lease while they run, so a slow one is
  not run by a second runner; if the lease is lost anyway, it is stopped at
  its next await. One that fails leaves the execution `Status::Compensating`,
  and it is retried with backoff (2, 4, 8 … seconds, at most an hour);
  once it succeeds the execution is `Failed`. A compensation that fails on
  five attempts parks the execution (`Status::Parked`, with its error);
  `LocalEngine::resume` runs the compensations again. An execution whose
  undoing has begun can only end as `Failed`: code that completes, or runs
  another step, where it had failed is parked again, also after `resume`.
- **One runner at a time.** Several runners may share one database: a
  clone of the engine, a second server instance, a timer beside a "run
  now" call. A runner claims an execution with a lease (60 seconds,
  renewed every quarter of it while it runs, off the async thread, on a
  connection reserved beside the pool, so a runner whose work holds every
  pooled connection still renews in time; a renewal that finds the
  database busy is retried until just before the lease would run out)
  before replaying it. A runner that cannot renew in time stops the run
  and records nothing: a write transaction held for longer than the lease
  causes that, and is an application error. Every journal write and
  status change holds only while the runner holds the lease, so only one
  runner records a step, and a runner that lost the lease stops with
  `WorkflowError::Interrupted` instead of failing the execution. A runner
  that died leaves a lease that expires; the next runner carries on from
  the journal, and a step interrupted mid-way runs again with the same
  idempotency key. A process restarted after a crash is such a runner: it
  resumes its executions once their leases expire
  (`LocalEngine::with_lease` shortens the wait). Where a runner stood still
  (the machine slept, a virtual machine was paused), the next one may have
  begun, and the work of a step that was not recorded can overlap for a
  moment when the first wakes: no lease can rule that out, so that work has
  to bear a repeat.
- **Crashes.** A workflow that panics, or whose run is interrupted, is
  retried with backoff. Each claim counts as an attempt before the run
  starts, so one that keeps killing its runner is parked after five
  attempts (`Status::Parked`, with the last reason noted) instead of
  looping.
- **Divergence parks.** A replay that disagrees with the journal (another
  step than the recorded one, or an end before the last one) parks the
  execution: nothing is compensated for what is a deploy bug. Fix the
  code, then `LocalEngine::resume(id)` replays it.
- **So does what the code cannot read.** A new version that reads an input,
  a step's result, or a signal as another type meets those the version
  before stored (`WorkflowError::Unreadable`). The execution is parked,
  nothing is compensated, and a signal is kept. Make the new type read the
  old text too (`#[serde(default)]`, an untagged `enum`), then resume it.
  An answer that JSON cannot hold (a map whose keys are no text) parks it
  the same way.
- **What a workflow may handle.** Only `WorkflowError::Failed`, a step that
  failed. After any other error the run is over, whatever the workflow makes
  of it (a failure, a success without the step, a panic): every later call
  answers the same error and runs nothing, nothing is compensated, and the
  engine parks the execution (`Divergence`, `Unreadable`), tries it again
  (`Interrupted`), or waits (`Suspended`).
- **Retention.** A completed or failed execution and its journal are
  deleted 30 days after it finished (`LocalEngine::retain`). Starting the
  same id again within that window does nothing; after it, the id starts a
  new execution. Parked executions are kept.
- **Unknown workflows.** An execution whose workflow is not registered on
  this server (renamed, removed, or newer than it) waits for a server that
  has it. An engine and its clones log each such name once.
- **Versioning.** `version("change", oldest, newest)` gives a new
  execution `newest`. An execution that was already past that point when
  the change shipped gets `oldest`. The answer is recorded, so it never
  changes during an execution.

### Waiting to write

Every write of this crate (`start`, `signal`, `resume`, a step's record,
`publish`, an actor's `put`) waits for its turn among the writers of its
database without holding a thread, so other tasks go on meanwhile. Each is
one transaction: a call whose future is dropped has had its effect whole, or
none.

To store an execution, an event or a job with the row it is for, use the
application's own transaction on the same database: `LocalEngine::start_in`,
`EventRunner::publish_in`, `Jobs::enqueue_in`. All of it is stored, or
nothing, and no runner sees it before the commit:

```rust
db.transaction(&scope, move |tx| {
    insert_order(tx, &order)?;
    runner.publish_in(tx, &EventEnvelope::new(order.id, "shop", "order.placed", data))?;
    Ok(())
})
.await?;
```

### Journal versions

The journal is in format 2, which `_formats` records
([formats.md](formats.md)). `LocalEngine::new` refuses another one and
changes nothing in it. BREAKING (2026-12): a version 1 journal (before
leases), which was migrated in place, is refused too; finish its executions
with the program that wrote them, or start them again in a new database.

Migrating code (breaking, 2026-12, `L9-F40`): these are async now, and wait
for their turn to write without holding the thread: `LocalEngine::start`,
`signal`, `resume`, `WorkflowEngine::start_raw`, `signal_raw`,
`WorkflowContext::transactional_step`, `version`, `EventRunner::publish`,
`Backend::get`, `put`, `set_alarm`, `AlarmClock::due_alarm`, `finish_alarm`,
`Storage::get`, `put`, `ActorContext::set_alarm`,
`LocalActorSystem::fire_alarms`, and `Actor::start`, which every actor
implements: write `async fn start`, and `.await` after each `storage.get`.
The work of a `transactional_step` moves to another thread, so it takes what
it uses along:

```rust
// before
context.transactional_step("charge", |tx| charge(tx, &order))?;
// after: `order` is used again below, so the step gets a clone
let paid = order.clone();
context.transactional_step("charge", move |tx| charge(tx, &paid)).await?;
```

Such work that panics ends the run, which is tried again later; it does not
unwind into the workflow.

Migrating code (breaking, 2026-12): `LocalEngine::signal` and
`WorkflowEngine::signal_raw` return `Signalled`, `Refused` where the signal
reached nobody. One sent before its execution was started was kept for it,
or for a later one of that id, and is refused now: start the execution first,
or answer whoever sent it, so that it is sent again.

Migrating code (breaking, layer-solidity U14): `WorkflowEngine::status`
returns `Result<Option<Status>, WorkflowError>` (a read error is not "no
such execution"); `Status` gained
`Compensating` and `Parked`; `WorkflowError` gained `Interrupted`, and a
`DbError` converts to it rather than to `Failed`; a divergence is parked
rather than failed and compensated. Since 2026-12, `Failed` and
`Interrupted` hold an `AppError` rather than a `String`, and a step's work
fails with one.

Migrating code (breaking, 2026-12): `WorkflowContext::compensate` takes a
closure that gets an idempotency key: `|| refund()` is now `|key| refund(key)`,
or `|_| refund()` where a refund made twice does no harm. `WorkflowError`
gained `Unreadable`: an input, a step's result, or a signal that does not
decode parks the execution, where it failed and compensated it before. A
time limit around a step (`timeout(limit, context.step(…))`) ends the run,
which starts again later, where the workflow went on as it liked: move the
limit into the step's work. Two kinds of execution from before stay parked
after each `resume`, and a person has to settle them, by what their steps in
`_workflow_steps` say: one that was being undone because such a limit ran
out (its code asks for the step that was never recorded), and one that
crashed or diverged while it was undone (its undos are recorded, but not
that it was being undone).

### Determinism

Replay works only if the workflow makes the same decisions each time it
runs.

- Time, randomness, and I/O are reachable only through the context
  (`now`, `random`, and `step`). The context exposes no services.
- If a replay asks for a different step than the one recorded at that
  position, the execution is parked (`Status::Parked`) with
  `WorkflowError::Divergence`, naming both steps. It does not continue on
  a history that is wrong, and nothing is compensated.
- The compiler cannot stop a workflow from calling the standard library's
  clock or random source directly. Put this `clippy.toml` beside the
  workflow module so such calls fail lint:

```toml
disallowed-methods = [
  { path = "std::time::SystemTime::now", reason = "use WorkflowContext::now" },
  { path = "std::time::Instant::now", reason = "use WorkflowContext::now" },
]
disallowed-types = [
  { path = "std::collections::hash_map::RandomState", reason = "use WorkflowContext::random" },
]
```

### Engines

- `WorkflowEngine` is the engine contract: start, signal, status, and run.
- `LocalEngine` implements it on SQLite.
- A hosted engine's adapter implements the same contract. It is owed
  until a deployment target hosts one.

## Event handlers

```rust
let runner = EventRunner::new(db, Arc::new(handler), /* batch */ 10, /* attempts */ 3)?;
runner.publish(&EventEnvelope::new("evt-1", "shop", "order.placed", data)).await?;
runner.run_until_idle().await?;
```

- **Envelope.** An `EventEnvelope` carries an id, source, kind, time,
  data, and attempt number, close to CloudEvents.
- **Partial failure.** A handler receives a batch and returns the events
  that failed (`BatchResult`). The rest are done, and only the failed ones
  are retried.
- **Retries.** Retries back off exponentially. After its last attempt, an
  event goes to the dead-letter table with its error.
- **Poison and leases.** A runner claims an event with a lease (a minute,
  renewed while the handler runs) and counts the attempt when it hands the
  event to the handler, before that runs. A handler that panics fails its
  batch's events; a runner that dies leaves leases that expire. Either way
  the attempt is used, so a poison event reaches the dead letters instead
  of blocking the queue, and the events claimed behind it keep theirs. An
  event that was handed out before runs in a batch of its own, and a row that
  no longer decodes is dead-lettered at once as an `undecodable` event.
- **Deduplication.** An id published twice within the retention window
  (`EventRunner::retain`, seven days) is one event. Finished rows are
  then deleted; dead letters are kept. A handler may still be given an event
  again after it began: its runner died, lost the lease, or stood still, and
  then the two can overlap for a moment. So what it does has to bear a repeat;
  the event's id is the key to pass on.
- **Task scope.** Each invocation runs in a task scope that is cancelled
  when the invocation ends.
- **Serverless platforms.** `events::sqs_batch(handler)` runs a handler as
  a function's entry point: an SQS batch in, `batchItemFailures` out, so
  only the failed records are redelivered (Web milestone K,
  `a_function_batch_reports_its_partial_failures`). The handler contract
  does not change. Records that carry one event id are handed to the
  handler once, and a failure of that event fails every one of them. The
  queue is told only which failed; the event's id and the error are logged.
  Deduplication across invocations is the queue's, or a key the handler
  checks against its data service.

## Actors

```rust
let documents = LocalActorSystem::<Document>::new(db, Duration::from_secs(60))?;
documents.ask("doc-1", Edit::Append(who, words)).await?;
```

- **One message at a time.** Each actor id has one instance, and it
  handles one message at a time. A read-modify-write inside `handle`
  cannot lose an update.
- **Durable storage.** An actor's storage (`context.storage()`) is
  durable. An idle actor is evicted. Its next message starts a new
  instance, which finds its storage as the last instance left it. A `put`
  whose future is dropped is done whole or not at all, and before the next
  `get` of the same actor.
- **Storage errors.** `Actor::start` returns a `Result`, and
  `Storage::get` returns `Result<Option<T>, StorageError>`: a read that
  fails, or a value that does not decode, is an error, never an empty
  state. An actor that cannot read its state does not start, and its
  messages are answered with the error (`AskError::Storage`), so it cannot
  overwrite what it could not read.
- **Alarms.** An alarm (`set_alarm`) is recorded, so it fires through
  `fire_alarms` even after a restart. It is deleted only after its actor
  has handled it, and only if the actor did not set a new one meanwhile;
  an alarm whose handler crashed is delivered again, after 2, 4, 8, …
  seconds, an hour at most; setting it starts over. In
  `LocalActorSystem`, what the handler stored, the alarm it set and the
  end of the alarm are one transaction, so a second delivery finds the
  state as it was before the first: its effect on the state happens once.
  Until then a `put` in `alarm` is seen by the actor alone, so do nothing
  there that relies on it being stored. An effect
  outside (a mail, a request) may happen again: give it a key made from
  the state. On the edge, whose store has no transactions, the state too
  may see an alarm twice.
- **Limits.** A mailbox holds at most 1024 messages and at most 10 000
  actors run at once (`LocalActorSystem::limits`); past either, `ask`
  answers with an error at once (`AskError::MailboxFull`,
  `AskError::TooManyActors`). A handler that panics answers with
  `AskError::Panicked`, and the actor restarts from its storage. An
  `Actor::start` that panics has failed too: whoever asked gets
  `AskError::Panicked`, and an alarm waits as after its handler's crash. A
  message sent as an idle actor is evicted is still handled.
- **Time.** `with_clock` gives an actor system, an `EventRunner`,
  `Operations` or a `LocalEngine` a clock that a test moves, in
  milliseconds since the epoch. Leases are renewed on tokio's time, so a
  test of one pauses that as well (`#[tokio::test(start_paused = true)]`).
  A paused clock moves to the next timer whenever no task can go on, also
  while a write is under way on the database's thread: let the test wait for
  what happened, not for a short time.
- **Two places.** `LocalActorSystem` is the single-process implementation,
  for development and single-node deployments. `edge::serve::<A>` runs the
  same actor on an edge host, an instance per request with its storage in
  the host's key-value store (Web milestone K, `C46`;
  `docs/web/deploy.md`). `examples/edge-actors` runs one collaborative
  document under both. Storage is a `Backend` (SQLite, or the edge store),
  and the crate builds for `wasm32-wasip1` without its `local` feature.
- **Who may ask on the edge.** `edge::serve::<A>(prefix, authorize)`
  passes every message through `authorize(actor_id, authorization)`
  first, with the request's `Authorization` header; a refused request is
  `403` and reaches no actor. An error of `authorize`, when it could not find
  out, is `503`: the message reaches no actor either, and may be sent again. The id is decoded once from the path
  (`docs/web/deploy.md`), and it is the one the storage and the alarm use.
- **A message sent to the edge again runs once if it has a key**: the header
  `idempotency-key`, which an `Endpoint` called by a mutation's handler
  sends. What the message stored, its key and its answer are stored in one
  write, and a repeat gets the first answer, marked `x-rn-replayed`.
  - The same key with another message is `422`. A reply over 64 KiB is not
    kept: the repeat gets `409`, with the first status in
    `x-rn-first-status`.
  - A key counts for one actor and is kept for a day and a margin, at most
    256 of them. Whoever may send to the actor, and knows a key, can be given
    its answer.
  - All that one such message writes must fit in one value of the host's
    store. If not, the answer is `503`, nothing has happened, and the log says
    why.
  - An effect outside the actor (a payment, a mail) can still happen twice,
    if the run is cut off before that write. Pass a key on.
  - Without a key it runs again each time it is sent.
- **What the edge answers.** `503`: nothing was stored, or the actor could not
  be read; a message without a key may have stored a part. `500`: the message
  ran, and its reply cannot be written as JSON (it used to be answered `200`
  with `null`); it is marked so that `Endpoint::write` and the service worker
  do not send it again. If you call `edge::answer` yourself, send the headers
  of its `EdgeAnswer`.

## What is logged

An execution's, an event's and an actor's id stand in the lines this crate
logs about them, and so does the text of an error that a step, a handler or a
worker returns. Neither should name a person: use a random id, or a key of
your own table, not an e-mail address. Inputs, results, signals and messages
are not logged.

## Supervision

`supervise(policy, make)` runs a long-lived worker, such as a job
processor, an event runner, or a device loop. If the worker fails or
panics, that is logged, and it is restarted after the delay its
`SupervisionPolicy` sets.

- `attempts` is for failures close together. A worker that ran for longer
  than the longest delay, and than a minute, before it failed has all its
  attempts again, and its delays begin from the shortest.
- When the attempts are used up, or the worker finishes, the function
  returns the worker's history: its last 64 events, with the error of each
  failure (`WorkerEvent::Failed`).

## Operations across the boundary

`Operations` on the server starts work that reports progress, for an
owner: `operations.start(owner, goal, work)` returns a random id. The
server serves the work's state at `GET /_ops/:id` and cancels it at
`POST /_ops/:id/cancel` (`mount(app, guard, owner_of)`): each request acts
as its signed-in `Principal<P>`, and an operation another principal
started is `404`, like one that does not exist. A client follows and
cancels it over the core `HttpService` (`follow`, `cancel`), and a
`RemoteError` says whether the server could not be reached, refused, or
answered with something else. The states
are the same as in `rustnative_data::OperationState`: running with
progress, succeeded, failed, and cancelled. A panicking operation is
failed. A finished operation is forgotten an hour after it finished
(`Operations::keep`).

Migrating code (breaking, layer-solidity U14): `start` takes an owner and
returns a `String` id; `state` and `cancel` take the owner; `mount` takes
the function that names a principal's owner; `follow` and `cancel` take
the id as `&str`. `Actor::start` and `Backend::get` return `Result`;
`edge::answer` takes an `EdgeRequest` and an `Authorize`.

Migrating code (breaking, 2026-12): `EdgeRequest` has a `key` (the
`idempotency-key` header, or `None`), `edge::answer` returns an `EdgeAnswer`
with headers to send, and an `AlarmClock` of your own keeps notes (`noted`,
`note`).

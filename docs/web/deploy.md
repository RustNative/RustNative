# Deploying a web application: static, server, function, edge

`PLAN.md` Web milestone K. One application, unchanged, deploys in four
shapes. What differs is how long an instance lives and what its host allows.

| Shape | Build | An instance lives | Run it locally |
|---|---|---|---|
| **Static** (client-side) | `rustnative build web --mode client` → `target/web/client` | — (files) | `rustnative serve static target/web/client` |
| **Server** | `rustnative build web --mode server`, `rustnative package web` | as long as the process | `rustnative run web`, `rustnative dev web` |
| **Function** (AWS Lambda's runtime API) | `rustnative build web --mode serverless --host lambda` → `target/web/lambda/bootstrap` | one invocation at a time, reused while warm | `rustnative serve lambda <binary>` |
| **Edge** (WAGI: CGI over WASI) | `rustnative build web --mode serverless --host wagi` → `target/web/wagi/<name>.wasm` | one request | `rustnative serve wagi <module>` |

`examples/web-notes` is the application in all four
(`crates/rustnative/tests/serverless.rs`): signed in, backed by SQLite,
indexing each new note in a background job, and — in the serverless shapes —
reaching its data through the server's data service over HTTP, because
SQLite is not available in an edge sandbox.

## The serverless entry point

```rust
fn main() -> std::process::ExitCode {
    rustnative_server::serverless::run(my_app::app())
}
```

`run` reads the environment. With `AWS_LAMBDA_RUNTIME_API` it takes
invocations from the function runtime; with `REQUEST_METHOD` it answers one
WAGI request. Both call the same `AppService::handle` as the server does, so
routing, security headers, sealing of sessions, CSRF, server functions, and
pages are the same code in every shape. What the application remembers
between two requests is not: by default that is one instance's memory, and an
instance of these shapes does not live long. **With the defaults a sign-out
does not hold on the edge, nor in a function beyond the instance that
answered it.** See [what an instance forgets](#what-an-instance-forgets)
before you deploy one.

- **Function** (`serverless::lambda`): API Gateway v2 and function-URL
  events become requests; cookies, base64 bodies, and multi-value headers
  round-trip. An invocation whose deadline passed before it started is
  refused as `DeadlineExceeded`. Other events (a queue's batch) go to an
  `EventHook`. For SQS use `rustnative_durable::events::sqs_batch(handler)`,
  which answers with `batchItemFailures`, so only the failed records are
  redelivered (`C44`).
- **Edge** (`serverless::wagi`): the request comes from the CGI variables
  and standard input, and the response goes to standard output.

### Stateless by construction

- Each invocation runs on a runtime of its own, which is dropped at the
  response. Work the invocation spawned and left running is cancelled then
  (`tests/serverless.rs::work_an_invocation_spawned_does_not_outlive_it`).
- Pages render on the invocation's thread. A streamed page is answered whole,
  because neither shape streams.
- An instance never rendered the page that asks for a client module, so the
  application declares each client component its pages use:
  `ServerApp::client::<T>()`. Without the declaration, the edge shape answers
  404 for the module. The equivalence test caught this.
- Sessions are sealed in a cookie with one key (`NOTES_SECRET_KEY` in the
  example). Any instance of any shape reads them. Which sessions have ended is
  not in the cookie ([below](#what-an-instance-forgets)). A release build without the key does not start; a debug build
  makes one for the run, which in these shapes is one instance or one
  request, so set the key to sign in.
- Configuration and secrets come from the environment per invocation. In the
  edge shape the host sets them (`serve wagi --env NAME` passes one
  of its own on).
- **Images** that pages register while rendering (`ImageStore`) have the
  same problem as modules. In the serverless shapes, serve images from the
  static export's files or a content network rather than through the
  application.

### What an instance forgets

These are kept in the instance's memory unless the application gives them a
place that every instance shares. A server forgets them when it restarts, a
function whenever its host starts or replaces an instance, and the edge after
every request.

| What | With the default, on the edge | Give it |
|---|---|---|
| Sessions that ended | A sign-out only removes the browser's cookie. A copy of that cookie is a valid session until its lifetime is over | `Sessions::with_ended` with a store the instances share |
| Idempotency keys of deferred writes | A write that is sent again runs again | `ServerApp::deferred_store` |
| The key that names a write's owner, in an application without sessions and bearer tokens | Every answer names another owner, so a write queued offline is refused | `ServerApp::owner_key`, from a secret |
| Passkey challenges | The answer to a challenge finds no challenge, so nobody signs in with a passkey | `Passkeys::with_challenge_store` |
| The rate limit | It never counts more than one request | The limit of the host in front; the framework has no shared one |
| The response cache | It never holds an answer for a second request | The cache of the host in front |

A function has the same gaps between its instances: two requests of one person
may reach two of them. `DatabaseEnded` keeps ended sessions in SQLite, which
serves several instances only where they share the database's file. For the
others, and on the edge, implement the store's trait (`EndedSessions`,
`DeferredStore`, `ChallengeStore`) over a service that all instances reach.
Each of their methods can answer an error: give it when that service cannot be
reached, in place of a "no". Nobody is signed in and no write runs then, and the
log says why. `DeferredStore` and `ChallengeStore` have no async methods yet;
their documentation says how to wait for a network in one. Give what waits a time limit
of its own, for anybody may cause such a question.

### Host limits as capabilities (`W-SL-2`)

What the host allows arrives in the request as `HostLimits`, so a page can
adapt. A long report can stream only its shell, or refuse a large upload
early.

```rust
let limits = rustnative_web::request(context).map(|r| r.limits().clone());
```

| | deadline | memory | file system | response | payload |
|---|---|---|---|---|---|
| function | the invocation's remaining time | `AWS_LAMBDA_FUNCTION_MEMORY_SIZE` | `/tmp`, this instance only | 6 MB | 6 MB |
| edge | `RUSTNATIVE_LIMIT_DEADLINE_MS` | `RUSTNATIVE_LIMIT_MEMORY_BYTES` | none | `RUSTNATIVE_LIMIT_RESPONSE_BYTES` | `RUSTNATIVE_LIMIT_PAYLOAD_BYTES` |
| server | none | none | read-write | none | the body limit |

### Outbound HTTP and storage

- `serverless::outbound::send` makes a plain HTTP request. Natively it goes
  over a socket. On the edge it goes through the host's `rn_http` import,
  and only to hosts the operator allows (`--allow-http host:port`), as an
  edge platform's outbound allow-list works.
- `serverless::kv` is the edge host's key-value store (`rn_kv`: `get`,
  `set`, `delete`, `list`). A host answers `-1` for a key it does not have
  and `-2` when it failed. The first is `None`, the second an error: an
  actor whose state could not be read is `503`, and never begins empty and
  writes over it. Migration, 2026-12: every call returns a `Result`.

These two imports are this framework's own, and so is the emulator that
provides them. A provider's WAGI executor offers neither; there, a module
that uses them needs the provider's HTTP and key-value interfaces bridged
to the same four operations. That bridge is owed. A module that uses
neither runs on any WAGI host as it is.

## The emulators

`rustnative serve lambda <binary>` runs the function behind an emulated
runtime API, with an HTTP front that turns each request into an API
Gateway v2 event:

- `--memory-mb` (reported, not enforced);
- `--timeout`: an invocation not answered in time is `504`, and the instance
  is replaced. The invocation is not delivered again;
- one invocation runs at a time, and the time of one that waits starts with
  its turn;
- a reply the host would not accept (not JSON, or a body that is not the
  base64 it says it is) is `502`;
- an event over 6 MiB is `413`, and a reply over 6 MiB ends its invocation
  with an error, as at the host: the caller is answered `502` at once;
- `POST /2015-03-31/functions/function/invocations` invokes the function with
  a raw event, which is how a queue batch is tested.

`rustnative serve wagi <module>` instantiates the module per request, in
an interpreter (`wasmi`), and enforces what an edge host enforces:

- **CPU in fuel.** `--fuel` sets the budget for every route, and
  `--route-fuel PREFIX=FUEL` sets one for a prefix. Out of fuel is `503`,
  `x-rn-limit: fuel`. Every response reports what it used in `x-rn-fuel`.
- **Memory.** `--memory-mb` is a ceiling on linear memory. A request that
  grows past it is `503`, `x-rn-limit: memory`.
- **Response size.** A response over `--response-kb` is `502`.
- **Request size.** A request body over 6 MiB is `413`, whatever
  `--response-kb` is. The module reads the limit in
  `RUSTNATIVE_LIMIT_PAYLOAD_BYTES`.
- **The path.** `PATH_INFO` is the path decoded, and `X_RAW_PATH_INFO` the
  path as it was sent. On a host that sets no `X_RAW_PATH_INFO`, the
  adapters encode `PATH_INFO` again (`serverless::path::sent`).
- **The deadline** bounds the module's sleeps.
- **Actors.** `--actors /actors/` runs requests for one actor id one at a
  time, however the id is spelled in the path.
- **Headers.** A request header reaches the module as `HTTP_<NAME>`. One
  with an underscore in its name is left out: `X-A_B` and `X-A-B` would be
  the same variable.
- **Configuration.** `--env NAME` passes a variable of the command's own
  environment on. A value on the command line is refused, because other
  programs can read it.

A route over its fuel budget has two ways forward:

- Serve it partially prerendered (`.strategy(Strategy::Streamed).partial()`).
  The shell is cached, and the expensive boundary is filled from the
  long-lived server or a function.
- Move the route to a function, where CPU is billed by time rather than
  capped.

`budgets/serverless.toml` holds the sign-in route's budget. `rustnative
bench --target serverless` measures both shapes' artifact size, cold and warm
latency, and memory.

## Edge actors (`C46`)

The actor contract (`rustnative_durable::Actor`: an identity, one message
at a time, private storage, alarms) runs in two places:

- the local actor system (SQLite);
- an edge host: `rustnative_durable::edge::serve::<A>("/actors/", &authorize)`
  in a `wasm32-wasip1` module, where `authorize(actor_id, authorization)`
  decides who may message which actor (`403` otherwise). Each request is an instance, the host routes one
  actor id to one instance at a time, storage is `rn_kv`
  (`actor/{id}/{key}`, `alarm/{id}`), and the host's scheduler calls
  `POST /actors/{id}/alarm`. The id is the path segment, decoded once: one
  that is empty, not UTF-8, or holds a `/` or a control character is `400`,
  before `authorize` is asked. A host that gives only the decoded path has
  lost that a `/` was sent as `%2F`; no actor takes that message either.

A message with an `idempotency-key` takes effect once, however often it is sent
(`docs/durable.md`), and its notes are at `replay/{id}` and `replay/{id}/{digest of the key}`.
For that the host must:

- store one `set` whole and durably before it returns, or not at all;
- run the requests for one actor one at a time, each seeing what the one before
  it wrote;
- refuse a value that is over its limit, not shorten it. All that one such
  message writes is one value, so this limit is a limit on a message.

`examples/edge-actors` runs one collaborative document under both:
`tests/local.rs`, and `crates/rustnative/tests/serverless.rs` on the edge.

The emulator has no alarm scheduler of its own. On a provider, its
per-object alarm calls the same path.

## Deploying: preview, promotion, rollback

`rustnative deploy local start --target static|function|edge|server` puts
the traffic splitter (`docs/deploy.md`) in front of revisions. Each revision
is `serve static`, `serve lambda`, or `serve wagi` (or a server) on its own
port. A revision is previewed by name (`x-revision`, with the run's
preview token in `x-preview-token`), promoted by
percentage, and rolled back without a restart. `GET /target` on the control
port states the target's limits
(`tests/serverless.rs::a_function_deployment_previews_promotes_and_rolls_back`).

For a provider:

- `rustnative deploy export sam` writes `deploy/template.yaml`: an AWS SAM
  template that runs the function on `provided.al2023` behind an HTTP API.
  Its `live` alias shifts traffic as a canary (`Canary10Percent5Minutes`),
  which is the provider's own preview, promotion, and rollback. It names no
  variable: add those the application reads under `Environment`, and make the
  secrets `NoEcho` parameters.
- `rustnative deploy export spin` writes `deploy/spin.toml`: a Spin manifest
  that runs the module under the WAGI executor on every route. It allows no
  outbound host and names no variable: add what the application needs.
- The static export's `_headers` is what static hosts such as Netlify and
  Cloudflare Pages read.

The function runs on Linux, so its binary must be built on Linux
(`x86_64-unknown-linux-gnu`; a glibc build runs on `provided.al2023`). The
template expects `bootstrap` in `target/web/lambda`. A static
`x86_64-unknown-linux-musl` build is not a supported target
(`docs/status.toml`): CI does not build it.

## Equivalence (`W-MF-5`)

One application, in the same state, loaded in Edge from the static export,
the server, the Lambda emulator, and the edge emulator, has an identical
page DOM in each, before and after the same interactions
(`crates/rustnative/tests/serverless.rs::the_ui_is_the_same_in_every_mode`).
The same client component as generated JavaScript and as WebAssembly has an
identical DOM after the same events
(`crates/rustnative-server/tests/wasm_browser.rs`).

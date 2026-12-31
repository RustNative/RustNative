# The server application model

`PLAN.md` Milestone 49. `rustnative-server` is built on the same contracts
as the client:

- Routes are `rustnative_core::Route` patterns.
- Work runs in a `RequestScope`, cancelled when the response is sent, just
  as a component's tasks are cancelled when it unmounts.
- Typed server functions and server-only components are defined in
  `rustnative-core`, so the Windows application calls the server with the
  same types it answers with.
- The application is a `tower::Service` over `http` types (`C37`). It is
  served by `hyper`, or mounted inside an existing service.

The example is three crates:

- `examples/notes-shared`: the definitions and the view.
- `examples/server-demo`: the server.
- `examples/server-client`: the Windows client.

## Routes and handlers

```rust
async fn user(Path(id): Path<u32>, State(db): State<Db>) -> Result<Json<User>, ServerError> { … }

ServerApp::new()
    .state(db)
    .route("/users/:id", get(user).signed_in::<Principal>())
```

- A handler is an `async fn`.
- Its parameters are extractors:
  - `Path`, `Query`, `Json`, and `Form`;
  - `State`, `Session`, `Principal`, and `RequestScope`;
  - `CsrfToken` and `CspNonce`.
- Its result is anything that implements `IntoResponse`.
- A parameter that does not parse is a `400` before the handler runs.
- Every route says who may use it: `.public()`, `.signed_in::<P>()`, or
  `.authorized::<P, Policy>()`. A route without one does not compile.
- Error pages are HTML or JSON, depending on the request's `Accept`. The status and
  the headers that a handler set on an error's response stay, but for a status that
  says success: `(StatusCode::CREATED, Err(error))` is sent with the error's own.
  An error is not for a cache to give to others: where the handler let one, with
  `Cache-Control: public` or a header like it, it is sent with `no-store`, and a
  development run logs that. For a `404` that a cache may keep, answer with a
  response of your own in place of an error.

### What a handler sets on a page

A handler can answer with a page and more than that: a status, cookies, headers
of its own.

```rust
async fn shop(CspNonce(nonce): CspNonce) -> Response {
    let mut response = (StatusCode::NOT_FOUND, not_found_page()).into_response();
    let headers = response.headers_mut();
    headers.append("set-cookie", cart);
    headers.append("set-cookie", theme);
    headers.insert("content-security-policy", policy(&nonce));
    response
}
```

All of it is sent, for a page rendered whole, streamed or partially prerendered,
except what the page says itself: `Content-Type`, `Content-Length`,
`Content-Encoding` and the like, `x-rn-offline`, and who may keep it: a page
carries its reader's nonce and token, so its `Cache-Control` is always `no-store`,
and an `Expires`, a `Surrogate-Control`, a `CDN-Cache-Control` or one of a cache's
own (`…-CDN-Cache-Control`, `Edge-Control`, nginx's `X-Accel-Expires`) is not sent.
A development run logs an error when a handler set one of these to something else.

- **A policy of your own takes the place of the framework's**, whether a handler
  or `after` middleware sets it: the two are not joined, and nothing is added to
  yours. The page's own styles and scripts carry the request's nonce, so without
  it the browser refuses them. Take `CspNonce` in the handler, or
  `context.value::<CspNonce>()` in `after`, and allow `'self' 'nonce-…'` in
  `script-src` and in `style-src`. Allow as well, unless your `default-src` does:
  `'self'` and `data:` in `img-src`, and `'self'` in `connect-src` for a live part
  or a server function. A WebAssembly subtree needs `'wasm-unsafe-eval'` in
  `script-src`. If both set a policy, `insert` in `after` replaces the handler's, and
  `append` has the browser hold the page to both.
- **One policy for all pages.** The browser holds a document to the policy it was
  loaded with. A link inside the application puts the next page into the document
  that is there, so there the policy of the page the person came from still holds:
  a stricter one on the next page does nothing, and what only the next page's allows
  is refused, until that page is loaded whole. Set the same policy on every page.
  Best in `after`, also for a page that is to work offline or to share its shell: a
  handler that takes `CspNonce` has read something of its reader's, and then its
  page does neither.
- **An answer that sets a cookie is one person's.** The shell of a partially
  prerendered page is then rendered for this answer alone, and the browser keeps
  the page for no offline use.
- **Only a page that succeeds shares its shell**: one answered `403` or `404` is
  rendered for each request.

## Middleware

`before` middleware runs in the order it was added, before the handler and
the route's policy. It attaches values, and may refuse. If it asks who is there
and refuses nobody for it, wrap it in `app::turns_nobody_away`, so that the pages
behind it still work offline (`docs/web/offline.md`).

`after` middleware runs once on every answer, in the order it was added, just
before the answer leaves: the handler's, a refusal, the health and metrics
pages, an asset, the `500` for a panic, the `503` for a handler that took too
long. `RequestContext::outcome()` says which. An error stays an error: a
status that `after` sets to anything else is put back. A success may be made
an error. An asset may be kept by a shared cache, so set no person's cookie
on one.

Middleware that panics makes the answer a `500`, and the headers that the
middleware before it had set are lost, a session cookie included. It is the same
when the session middleware cannot ask or write its store of ended sessions, or its
`Revocation`: the answer is that error, without what the handler had set, and the
browser keeps the session cookie it has. The answer to a `HEAD` request has no body,
a refusal's included.

A client that goes away does not end its request: the handler runs on, and
`after` sees the outcome. The metrics count the request, and `serve` waits
for it when it shuts down, up to `Security::shutdown_grace`. On the
application's own listener it runs to its deadline
(`Security::handler_timeout`) at most. Mounted in another server
(`AppService::handle`) there is no deadline but that server's. Its connection
is free as soon as the client leaves, so `Security::max_connections` does not
bound the handlers at work: the rate limit and the deadline together do.

A client that takes less than 4 KiB a second of its response, over 30 s of
waiting, is disconnected (`Security::min_send_rate`, `header_timeout`). On
Linux a person whose line has a few times that speed can be disconnected too,
because the system takes a response in lumps and a whole window can pass
between two. Measured on Ubuntu with this server and its default limit, over
slowed lines: 13 of 20 were disconnected at 5 KiB a second, 6 of 24 at 8 and 2
of 24 at 16. A program on the same machine that read at one of these speeds was
disconnected every time, 8 of 8 at each. (Earlier figures given here, with none
at 5, came from a model of the limit and not from the server. The servers of
the command line write another way, with other figures:
`rustnative_core::pace`.) Behind a proxy that takes the whole response in
first, it is the proxy's reading that counts; one that passes it on as it goes
is as slow as the person. The deploy proxy (`TrafficSplitter`) takes it in
first, and keeps the same limit towards the person.

### Writes that were queued

A write that a client queued says whose it is: `x-rn-owner` with the owner an
answer of this server named, or `x-rn-signed-out: 1` if it was made while no one
was signed in. If someone else is signed in when it arrives, or, for the second,
anyone, it gets `403` and nothing runs. The framework's own clients send these
headers.

- A write with neither header is not checked. It runs as whoever is signed in
  when it arrives, so a client of your own that queues writes must send them.
- Signed in means: under `auth::PRINCIPAL_KEY` in the framework's session, or
  by a bearer token that `Authentication` checked. An application that keeps
  its person elsewhere (a session key or a middleware of its own) is not
  seen to have one, and nothing is refused for `x-rn-signed-out`.

### Writes that are sent again

A write with an `Idempotency-Key` runs once. The key is settled by the answer
that leaves, not by what the handler returned. A repeat gets that answer if it
can be given again, and `409` if not. Both are marked `x-rn-replayed`, and
both say in `x-rn-first-status` how the first one left:

| The first attempt | A repeat gets | `x-rn-first-status` |
|---|---|---|
| a success | the same status and body | its status, `200` |
| a success that set a cookie (a sign-in), or whose body was not kept | `409` | its status, `200` |
| a redirect | `409`: its address is not kept | its status, `303` |
| a refusal (`4xx`) | the same status and body, without a cookie it set | its status, `422` |
| a refusal whose body was not kept | `409` | its status, `422` |
| the application's own `409` | the same `409` and body; an empty body if it was not kept | `409` |
| a success that `after` made a `4xx` | that `4xx` and its body | its status, `403`: a client reads a refusal, as it did the first time, though the write took effect |
| a success that `after` made a `5xx` (the session could not be ended) | `409` | `500` |
| a return value that no response could be made of (JSON that does not serialize, a `Redirect` that is refused, a page that does not render): `500` | `409` | `500` |
| a handler that panicked or ran out of time | `409` | `interrupted` |
| a handler that answered `5xx`, `408`, `425` or `429` | the write runs again | none: it is a new answer |
| still running | `409` with `Retry-After`, not marked | none: there is no first answer yet |
| any, while the store of the keys cannot be asked | `503` with `Retry-After`, not marked, and nothing runs; the first attempt of a write gets it too | none: nobody knows |

A body is not kept when it is streamed, larger than 64 KiB, or dropped for the
store's budget. The text of these `409`s is for people. A client decides by
the headers:

| A repeat (`x-rn-replayed`) whose first status is | Means |
|---|---|
| `2xx`, `3xx` | the write is done |
| `409` | a conflict; the body, if there is one, is the server's version |
| another `4xx`, `408`, `425` and `429` too | the write was refused |
| `5xx`, `interrupted` | unknown: it may have taken effect, and is not run again under this key |
| missing (an older server), on a `409` | unknown |

So nobody is told a second time of a sign-out that did not hold: the repeat
says `500`, they are still signed in, and sign out again with a new key.

- A handler that answers `5xx`, `408`, `425` or `429` must not have committed
  anything. The server cannot see that it did, and runs the write again.
  Middleware that changes a success to a `4xx` tells the client that nothing
  happened: make it a `5xx` if the write stands.
- The service worker tells the page of a queued call whose outcome is unknown
  (`rn:unknown-calls`, `docs/web/offline.md`).
- A server function called with the browser runtime or
  `rustnative_core::server_fn::call`, and `rustnative_data::Endpoint::call`,
  return an error for a `409`: the value they were to return is not there.
  The error of a generated TypeScript client has the `response`, with its
  headers.
- A `DeferredStore` of your own must let the claim of a process that died
  lapse, as `interrupted`, or a client waits behind it for as long as the key
  is kept. `MemoryStore` dies with its process.
- When such a store is down, it answers an error and never `Claim::Run`, which
  could make a payment twice. An error of `settle` is logged; the client has its
  answer all the same.

What a handler did to its session before it panicked or ran out of time is
dropped. What `before` middleware did is kept, on refusals too, so the
cookie of a session that it ended is removed with the `401`.

The function and edge shapes replace an answer that is larger than the host
allows, or streams for too long, after `after` has seen it. An upgraded
connection's answer is the upgrade handler's own.

Migration, 2026-12: `after` ran only when a handler had answered. It may now
see a request that no `before` saw (one for no route, or over the rate
limit), so read what `before` attached as a value that may be missing:

```rust
let after: After = Arc::new(|request, response| {
    let Some(Tenant(name)) = request.value::<Tenant>() else { return };
    …
});
```

## Security

Secure by default. See `docs/server/security-checklist.md`, which lists
each protection and the test that holds it.

## Authentication

| Piece | What it is |
|---|---|
| `Sessions` | Sessions in an AES-256-GCM sealed cookie. `Session::sign_in(&principal)` signs a person in, in a new session: nothing of the last one stays but what `sign_in_keeping` names. A session that ended stays ended for this process until it restarts; give several instances one store (`with_ended`, `DatabaseEnded`). When the store cannot be read, the answer to every request that comes with a session is its error, on public routes, sign-in and sign-out too; the browser keeps its cookie, and visitors without a session are answered. When it cannot be written, so is the answer to signing in or out |
| `password::hash` / `verify` | Argon2id. `hash` fails with a `PasswordError` |
| `TokenSigner` | HMAC-signed bearer tokens, for native clients |
| `Passkeys` | WebAuthn registration and sign-in, ES256 with `none` attestation (`C52-2`). A challenge is for one session, one ceremony, and one person, once. Store each credential's id as unique, and refuse a registration whose id is stored already: the application holds them, so `register` cannot check it |
| `OAuthClient` | Authorization code with PKCE, over the core `HttpService`; with the `openid` scope, who signed in, verified (`Tokens::identity`). `start` keeps what `finish` checks in the session. Public clients only: it sends no client secret. With several providers, give each its own `redirect_uri` and callback route, unless every one of them has `sends_iss`; this is not checked |
| `Authentication::<P>` | Finds the principal from the session or a token |
| `Policy<P>` | A named rule that routes and the admin surface require. `Ok(false)` is a `403`. An error, when who may do it could not be found out, is the request's answer; the handler does not run. Give a `5xx`, which is logged: a `4xx` is a refusal, and a queued write's last answer |

## Data

| Piece | What it is |
|---|---|
| `Db` | A SQLite connection pool (bundled SQLite), in WAL mode. `run` moves work to the blocking pool, at most the pool's size at once. `get` never waits: with every pooled connection in use it opens one more, and returns an error if SQLite cannot. |
| `Db::transaction(scope, …)` | Commits only while the request is still live. Takes the write lock at its start. One process's writes queue in order, for as long as their requests live, and hold up no read |
| `Db::write(…)`, `Db::blocking_writer()` | The connection that writes, in the same queue: for one statement in async code, and for synchronous code, which waits at most 5 seconds. A connection from `Db::run` or `Db::get` only reads |
| `query!("SELECT …", args)` | Checked against `migrations/*.up.sql` at compile time. The row type is inferred. The crate needs a `build.rs` that watches `migrations` |
| `Migrations` | Up and down migrations, applied in their own transactions, with `pending` as the dry run. An applied migration edited since is refused |
| `schema::diff`, `squash` | The next migration from `schema.toml`, with rename detection (`C38`) |
| `RowPolicies` | Row-level read policies with a fixture harness (`C39`). Tables and columns are names, quoted as names; a `Condition`'s SQL is written in the source |

The CLI commands:

```sh
rustnative db diff add_email            # asks about possible renames
rustnative db diff add_email --rename users.name:display_name
rustnative db diff add_email --no-prompt --drop users.name
rustnative db migrate app.db --create   # --create only for a new database
rustnative db migrate app.db --dry-run
rustnative db migrate app.db
rustnative db rollback app.db --to 0001_users --dry-run
rustnative db rollback app.db --to 0001_users
rustnative db rollback app.db --all     # every migration, and every row
rustnative db squash
rustnative db grant-admin app.db ada    # the auth kit's first administrator
```

- `migrate`, `rollback`, and `grant-admin` open only a file that starts
  with the SQLite header. A missing path, an empty file, or any other
  file is refused and left as it was, so a typo cannot create an empty
  database. A new database needs `migrate --create`, which still refuses
  an existing file that is not a database.
- `rollback` takes `--to` or `--all`, never neither (breaking, 2026-12:
  without `--to` it reversed everything). It runs as one transaction.
  `--to` with a name that is not an applied migration, a migration missing
  from `migrations/`, or a `down` that fails part-way all leave the
  database as it was. `--dry-run` prints each `down` it would run, newest
  first, and changes nothing.
- `diff` never drops a column that looks renamed unless told to: answer
  the question, or pass `--rename table.from:to` or `--drop table.column`.
  With `--no-prompt` (or with no answer on standard input), an unanswered
  one is an error. A `--drop` that names no such column is an error too.
- `diff` refuses a change to an existing column's type, `NOT NULL`,
  default, or primary key, which SQLite cannot make in place. It refuses a
  new column that a table with rows does not take: `NOT NULL` without a
  default, or a default that is an expression. It names each one, writes
  nothing (not the additions beside it either), and exits with an error:
  write that migration by hand, then run `diff` again.
- To rebuild a table by hand, make the new table, copy the rows, drop the
  old one, and rename, in that order, and make its indexes and triggers
  again. `migrate` and `rollback` turn foreign keys off while they run, so
  the drop takes no rows of other tables with it. What would leave a row
  that refers to a row that is gone is refused, with both tables and the
  number of rows. So is what would leave a table that no row can be written
  to: its parent dropped, renamed away before the drop, or made again
  without its key (`CREATE TABLE … AS SELECT` copies no key). Rows that were
  wrong before stop nothing, unless you copy them into a table of another
  name: they are named once in the error log.
- A dropped column that was `NOT NULL` without a default cannot come back to
  a table with rows. The `down` says so in a comment: give the column a
  default there before you roll back.
- `squash` makes the whole schema again, in the text the migrations gave it:
  constraints, indexes, views, and triggers. It refuses a history that
  leaves rows in a table, has moved an `AUTOINCREMENT` counter, or sets
  `user_version`, and names what it found.
- `squash` takes no name. The squashed migration keeps the newest
  migration's name, so a database already at the newest has nothing to
  apply. Bring any database that is behind up to date before squashing.

**Migration notes** for scripts written before these changes:

- `db diff --no-prompt` used to drop a column that looked renamed. It now
  fails and writes nothing. Pass `--rename table.from:to` to keep the
  data, or `--drop table.column` to drop it, in CI as well.
- `db migrate` on a path that does not exist used to create the database.
  Add `--create` where a new database is meant.
- `db squash <name>` is now `db squash`.
- `db diff` used to leave a changed column out of the migration without a
  word. It now fails and writes nothing.
- `db migrate` used to skip an applied migration whose text had changed. It
  now fails: put the applied text back, and make the change in a new
  migration. The format of the record is in `_formats` (`docs/formats.md`):
  a record without checksums, or in another format, is refused, and nothing
  is applied.
- `db diff` used to write a new `NOT NULL` column without a default. That
  migration failed on the first database with rows; `diff` now refuses it.
- Breaking: `db migrate`, `db rollback` and `Migrations::apply` used to run with foreign
  keys on. A `DELETE` in a migration no longer takes rows of other tables with
  it (`ON DELETE CASCADE`, `SET NULL`), and an `UPDATE` of a key no longer
  changes them (`ON UPDATE CASCADE`): change those rows in the migration too,
  or it is refused. A migration that drops a table others still refer to is
  refused as well.
- An old migration that is refused for this is refused on every new database,
  and by `db diff`, which runs them all. Mend its text, and write
  `-- replaces <checksum>` as its first line, with the SHA-256 of the text it
  had: databases that applied the old text then take it for the same.

**Migration notes** for code written before 2026-12:

- `query!`: add a `build.rs` with
  `println!("cargo:rerun-if-changed=migrations");`. A column that an outer
  join or an aggregate can leave `NULL` is now an `Option`. A column named
  as a keyword is a raw identifier (`row.r#type`).
- Under `rustnative dev` the session and forgery cookies are named `dev-session`
  and `dev-csrf`, not `__Host-session` and `__Host-csrf`. `auth::session::COOKIE`
  still names the session's for `RequestContext::cookie` and `Cookie`; code or
  a test that reads the `Cookie` or `Set-Cookie` header itself, and runs under
  `rustnative dev`, looks for the other name there.
- `param` and `Query::new` take and return a `Result` for each parameter: a
  value SQLite cannot hold is an error, not `NULL`.
- `Db::get` returns a `Result`: add `?`. A handler that returns the error
  answers `500`.
  When every pooled connection is in use it opens another, up to 64 past the
  pool's size, and is an error beyond that. It used to wait, so a pool's
  size was a limit on what ran at once; it still is for `Db::run`.
- `Db::open(":memory:", n)` is one database for its `n` connections. Each had
  its own. An empty path, and a `file:` address in memory, are refused: name
  a database in memory with `Db::memory`.
- `add_missing_columns` takes `&'static str` definitions.
- `schema::Table` has a `key_order`, for a key whose columns are in another
  order than the table's. Write `..Table::default()` where you make one.
- `/metrics` and `/openapi.json` are `404` until the application calls
  `ServerApp::operations_token(token)` or, to serve them to anyone,
  `ServerApp::serve_operations_publicly()`. They answered anyone.
- A session key: read it with `config::key("APP_KEY", value)`. A release
  build does not start without one.
- `Db::transaction` takes the write lock at its start. Use `Db::run` to only
  read.
- `Db::get` and `Db::run` only read, and SQLite refuses a write through them
  ("attempt to write a readonly database"). Write through `Db::write` in
  async code (`db.run(…)` becomes `db.write(…)`), `Db::transaction`, or, in
  synchronous code, `Db::blocking_writer` (`migrations.apply(&mut db.blocking_writer()?)`).
  Drop a writer before you ask for another, or enqueue a job: a second one on
  the same thread is refused at once, where it waited for itself.
- `Db::writer` is `Db::blocking_writer`: it holds its thread while it waits,
  so it is for code that is not async.
- `Jobs::enqueue` is async: `jobs.enqueue(&job, key).await?`. In a
  transaction of your own on the same database use `Jobs::enqueue_in`, so
  that the rows and their job are stored together or not at all.
- The job queue's tables are in format 2, recorded in `_formats`. A queue
  from before the columns `lease` and `finished_at` is refused and left as it
  is: finish its jobs with the version that wrote them, then delete `_jobs`
  and `_job_schedules`.
- The writes of one `Db`, transactions among them, run one at a time, in
  order. A caller waits
  as long as its request lives, where it failed with "database is locked"
  after 5 seconds. One whose request has ended does not run its work, which
  ran and was rolled back. One awaited inside another's work on the same
  database is refused. Another process on the file has a queue of its own:
  between processes SQLite's lock decides, and a write that does not get it
  in 5 seconds fails. Give a file with many writers one process.
- The work of `Db::write` and `Db::transaction` runs on one thread of the
  database's own, not on the runtime's blocking pool: a pool full of tasks
  that wait for the writer no longer keeps the writer from starting. Inside
  it `Handle::current()` still answers the caller's runtime. A runtime that
  shuts down does not wait for it. `Db::writers_waiting` is how many wait.
- `Migrations::pending` and `Migrations::applied` write nothing, so they work
  on a connection from `Db::get`, on a database without migrations too.
- `Vapid::with_hosts` returns a `Result`, and refuses a pattern that is not
  a DNS name or covers a top-level domain (`*.com`).
- `DbError::Cancelled` reads "the request ended; nothing was written".
- `RowPolicies`: a rule returns a `Condition`
  (`Condition::raw_sql("owner = ?", [id.into()])`), and `select` takes
  column names (`&["id", "title"]`).
- `schema::diff` returns a `Result`, and `Schema::parse` a `SchemaError`.
- `OAuthClient::start(&session)` returns the address and keeps the pending
  sign-in in the session; `finish(http, &session, &callback)` takes it from
  there, once, and only for the provider it was started with. Set
  `sends_iss` for a provider that says it sends `iss` (RFC 9207), and its
  absence is refused. `Tokens::identity` replaces `id_token`. A session that
  is not sent back (another browser, a blocked cookie) cannot finish.
  Several providers at one `redirect_uri` are safe from a mix-up only if every
  one has `sends_iss`; otherwise give each its own (RFC 9700, section 4.4).
- `Passkeys`: `start_registration(&session, user)` and
  `start_sign_in(&session, user)` replace the one that gave a bare challenge,
  and `register` and `verify` take the session and the person the passkey
  belongs to.
- `Session::sign_in`, `clear`, `renew`, and any change of the principal end
  the session there was. Its values are gone: name what to keep with
  `sign_in_keeping(&principal, &["cart"])`. The id is another one, so read
  `session.id()` again after signing in; the old one is in what they return,
  and in `Session::ended`, an `Option`: the session the request came with, if
  it has ended.
- `EndedSessions`: an error of `has_ended` is the answer to the request, on
  public routes too, and the cookie stays. It is not taken as nobody being signed in.
  The same goes for an error of a `Revocation`, whose answer is always `503`.
  `end` is async, and an answer that ends a session waits for it: a store of
  your own needs `#[async_trait::async_trait]` and `async fn end` (`L9-F40`).
- Let a `Revocation` judge by the session's id, its issue time or its principal, or
  by what the server itself keeps. The other values are kept in the cookie alone, and
  the browser may send an older one. A handler ends a session with `Session::clear`.
- A write repeated with its `Idempotency-Key` gets `409` instead of the first
  answer when that one set a cookie on a success, was a redirect, or had been
  made a `5xx` by `after`. Decide by `x-rn-first-status`, not by the body's
  text: it is on every answer marked `x-rn-replayed`. A handler's `408`, `425`
  or `429` is no longer kept: the write runs again.
- `deferred::Claim` has `Interrupted`, which a `DeferredStore` answers for a
  run settled as `Outcome::Interrupted`.
- `AppService::serve` waits, within the grace, for handlers whose client has
  gone away, and `/metrics` counts them.
- The admin surface answers `400` for a table with a column named `_shown` or
  `_csrf` that is not hidden.
- A session that no longer fits a cookie (4096 bytes) ends, and the log says
  so; the browser kept the cookie from before the change.
- `Redirect::see_other` and `temporary` take a path on this site. Use
  `Redirect::external` for another.
- `Secret<T>` needs `T: Zeroize`, has no `==` (use `constant_time_eq`), and
  in a settings type's defaults counts as missing, not as `[redacted]`. The
  type is `rustnative_core::secret::Secret`; `config::Secret` is the same one.
- `Chunks::send` is async (it was `send_async`).
- `Jobs::run` leaves the jobs that are still due in the queue at shutdown. It
  used to run them all first.
- `TrafficSplitter` passes on neither the fields about one connection
  (`Connection`, what it names, `Upgrade`, …) nor what a client says of where
  it came from (`Forwarded`, `X-Forwarded-*`, `X-Real-IP`); it writes
  `X-Forwarded-For` itself. A request or an answer whose length is stated
  twice is refused.
- In a function or on an edge host, a request that is not answered shortly
  before the host's deadline is a `503`, and its `RequestScope` ends. A
  handler that blocks its thread is not stopped, nor is work already on the
  blocking pool. The host's response limit is held to the reply as it is
  sent, base64 and escapes included.
- `serverless::outbound::send` refuses the headers it writes itself
  (`content-length`, `transfer-encoding`, `host`, `connection`, …), and a URL
  with a name or password in it. A `SendError` says which of them it was, or
  that no answer came.
- `breaking_changes` also compares map values, listed values, tuples, and who
  may call an operation, and names any keyword it does not know that differs.
- The TypeScript client's names: a title or an operation id that means
  something in TypeScript (`Record`, `delete`) gets a `_` before it, and two
  ids that are one name (`a-b`, `a_b`) are numbered.
- `query!`: an `INTEGER PRIMARY KEY DESC` column, and a nullable column named
  `rowid`, are `Option`s. A build script that only names `migrations` in a
  comment does not count as watching it.
- `X-Forwarded-For`: an entry that is no address (`unknown`) ends the search,
  and the peer's address is used. An entry may carry a port.
- A setting that holds the text `[redacted]` anywhere is refused, in an array
  as well. `Config` prints its keys and no value.
- `ServerApp::admin::<P, _>` needs `P: Serialize`, for the audit record.
- `/readyz` says `not ready` without naming the check, which is logged.

## The admin surface

`ServerApp::admin::<P, Policy>(Admin::new(db, schema))` serves list,
create, edit, and delete for each table of the model under `/admin` (below
`ServerApp::prefix`), 200 rows to a page. The framework's own tables (`_…`)
are not served. Each change is recorded in `_admin_audit`, in the
transaction that makes it: when, who, the table, the row's key, and the
names of the columns written, not their values. What the database does by
itself is not recorded: rows that a foreign key's `ON DELETE` or `ON UPDATE`
removes or changes in other tables, and what a trigger writes.

- Saving a form writes only what was changed in it. A `BLOB` is shown as its
  size and cannot be edited.
- A form carries a digest of the row it showed, of its hidden columns too. If
  the row has changed since, or another row has its place (SQLite gives a
  deleted row's id to a new one), saving and deleting are a `409` and write
  nothing. The page then links to the row as it is now, and shows what was
  typed (never what was sent for a hidden column); so does the `404` of a row
  that is gone. The digest is keyed as the owners of deferred writes are, so a hidden
  value cannot be guessed from it.
- A change without the digest (`_shown`) is a `400`. Before 2026-12 it was not
  checked. A script reads the row's form first, and sends the `_shown` it finds
  there with its change.
- A table with a column named `_shown` or `_csrf`, as the forms' own fields
  are, answers `400` unless `Admin::hiding` leaves that column out.
- A column whose name says that it holds a secret is hidden: its value is not
  shown, written, or recorded, and the pages say its name with
  "(hidden)". Such a name has one of these in it, as whole words: `password`,
  `passwd`, `pwd`, `passphrase`, `passcode`, `credential`, `secret`, `token`,
  `recovery`, `api_key`, `private_key`, `otp`, `totp`, `hash`, or the plural of
  one (`rustnative_server::admin::SECRET_NAMES`). It does not matter how the
  words are joined, but something must tell them apart: `password_hash`,
  `accessToken` and `"api-key"` are hidden, `hashtag` and `accesstoken` are not. In a table with such a name (`api_keys`, `recovery_codes`)
  a column that is called just `key`, `value` or `code` is hidden too.
- A column with a foreign key to a hidden one holds the same value, so it is
  hidden with it. A copy of a secret that no foreign key declares is not found,
  nor is the column with another name that a hidden one refers to (a `token_id`
  hides itself, not the `id` it holds): name it so, or leave it out with
  `Admin::hiding`.
- `tokens_used`, a number, is hidden too: `Admin::showing("files", "hash")`
  shows a column that is no secret.
- A row whose key is a hidden column is named by its row id. A table where that
  is the key itself (`otp INTEGER PRIMARY KEY`), or that has no row id, answers
  `400` until the column is shown.
- `Admin::hiding(&["salary"])` leaves other columns out of every table, and
  their names too.
- A row is named by its key, or by its row id if the key is several columns,
  or a column declared without a type. A table that then has no row id
  answers `400`. A row whose key is `NULL` or a `BLOB` is listed without a
  link.

## Jobs

`Jobs` is a queue in the database:

- It survives a restart. Running jobs are queued again.
- Normally one worker at a time runs a job. It may run again after it began:
  its worker died, or could not renew its lease in time. And where a worker
  stood still (the machine slept, a virtual machine was paused), the next one
  may have begun, and the two overlap for a moment when the first wakes. So
  what a job does has to bear a repeat. Give the systems it calls a key that
  is the same in every run, such as one in its payload.
- An idempotency key makes an enqueue happen at most once.
- `enqueue_in(transaction, …)` stores a job with the rows it belongs to, or
  neither.
- A failed job retries with exponential backoff, then is kept as `dead`
  with what its error said. `Job::run` fails with a
  `rustnative_core::AppError`: `?` makes one of every error, and `.into()`
  of a text.
- `Schedule` supports cron-style recurring work.
- `ServerApp::inspection` answers the Milestone 44 protocol's `jobs`
  request at `POST /__inspect`, to a policy's principals.

## Server functions and server-only components

- **Server functions.** A `ServerFn` in a shared crate has a path, an input
  type, and an output type.
  - The server serves it with `server_fn` or `server_fn_with`.
  - A client calls it with `rustnative_core::server_fn::call` over any
    `HttpService`: `WinHttp` on Windows, or `InProcess` in tests. The headers
    that say who calls go to another machine by `https` only
    ([data.md](data.md#what-is-not-sent-in-plain-text)).
- **Server-only components** (`C05`). A `ServerComponentDef` has a name
  and its props, which must be serializable.
  - Its rendering exists only in the server (`server_component`).
  - Its output is a `rustnative_core::wire::WireNode`. The client turns it
    back into a `Node` and merges it with the ordinary reconciler.
  - It nests at most `WireNode::MAX_DEPTH` (60) levels, which is what a client
    can read. Deeper output is a `500` that says so in the log.
  - Server-only code is out of the client's reach: the shared crate does
    not depend on the server crate, so reaching for it is a compile error.

## The API schema

- Server functions carry `ApiSchema` types. `openapi()` serves an
  OpenAPI 3.1 document at `/openapi.json`.
- `breaking_changes(published, current)` is the contract check, at every
  depth of the request and the answer. The notes
  server's test fails the build if `api/v1.json` would break.
- `typescript_client` generates a typed client for other languages. What it
  throws for an error status has the `response`.

## Web output

| Piece | What it is |
|---|---|
| `Head` | Title, description, canonical address, social card, and JSON-LD, with `validate()` for the build (`C41-1`) |
| `Sitemap` | A sitemap of the site's pages |
| `render::page` | A component tree as a document, styled under the strict CSP. The notes server serves the Windows client's own view this way. |

## Push

- **Web Push** (`Vapid`): the payload is encrypted with `aes128gcm`, and
  the request carries a VAPID ES256 token. It is sent only to the browsers'
  push services, or to the hosts of `Vapid::with_hosts`: exact names, or
  `*.` and a domain of at least two labels. Name a domain whose hosts are all
  yours; `*.co.uk` would be anyone's.
- **WNS, APNs, and FCM**: request builders for each service's documented
  format (`C54-1`).

## Configuration and operations

- **Configuration.** `Config` layers defaults, a TOML file, the
  environment, and a secrets directory, then validates the result into the
  application's own type. There is no global. `Secret<T>` never prints, and
  is overwritten when it is dropped; copies made of its value are not.
  `config::key(name, value)` reads a 32-byte key (64 hexadecimal digits).
  A missing key stops a release build, with how to make one, and is random
  for the run in a debug build. A malformed key stops both.
- **Health and metrics.** `/healthz`, `/readyz` (with `readiness` checks),
  and `/metrics` in Prometheus text. The `health` and `metrics` features
  control them. `/metrics` and `/openapi.json` are not served until
  `ServerApp::operations_token` names the bearer token they need, or
  `ServerApp::serve_operations_publicly` opens them to anyone; debug and
  release builds are alike.
- **Traces and logs.** `rustnative_observe::server::middleware` makes each
  request a span. Give its tracer `Telemetry::granted()`: the default waits
  for a person's consent and writes nothing, to standard output either
  (`docs/observability.md`).

  ```rust
  let telemetry = Telemetry::granted();
  let stdout = StdoutExporter::new()?;
  let tracer = Tracer::new("notes", &telemetry, vec![Box::new(stdout)]);
  let (before, after) = middleware(tracer, Caller::Untrusted);
  let app = ServerApp::new().before(before).after(after);
  ```

  For a collector, use `OtlpExporter` on `TokioExecutor::shared()` with an
  `HttpService` over your own client; hyper's and reqwest's sockets work
  there. Its documentation has an example. Call `flush(limit)` on shutdown.
- **Report** (`C40`). `ServerApp::report()` lists what was configured and
  why. The notes server prints it at start.

## Mounting

`ServerApp::prefix("/app")`, then `into_service()`, gives a
`tower::Service`. An existing hyper or tower service can hand it `/app/*`
on its own listener, as `it_mounts_inside_an_existing_service` shows.

## Owed

- **Web track: delivered.** Browser interactivity for server-rendered pages
  (islands), the web client half of server functions, and the serverless
  shapes (a function and an edge module, `serverless::run`) are built:
  `docs/web.md`, `docs/web/deploy.md`. `examples/web-notes` is this
  milestone's done-when in every shape.
- **Live push.** Live sending to WNS, APNs, and FCM needs credentials.

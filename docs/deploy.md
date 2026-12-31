# Deployment, updates, and fleet operations

`PLAN.md` Milestone 50. One application ships in several shapes:

- a Windows desktop package (a ZIP or MSIX);
- a long-lived server;
- a container description.

After it is deployed, it updates.

## The adapter contract

`rustnative_server::deploy::DeploymentAdapter` covers:

- `deploy` of an immutable `Revision`, which starts as a preview with no
  traffic;
- `promote` to a percentage of traffic;
- `rollback`;
- `status`;
- `limits`: what the host allows each request (deadline, memory, file
  system, payload).

Request scopes end with the response on every target, as Milestone 49
already guarantees.

## A long-lived server

```sh
rustnative deploy local start --port 8080 --control 8081   # the proxy, for this machine (--address 0.0.0.0 for others)
rustnative deploy local add r1 127.0.0.1:9001              # revision r1 takes all traffic
rustnative deploy local add r2 127.0.0.1:9002              # r2: a preview (x-revision: r2, with the preview token)
rustnative deploy local promote r2 --percent 10            # 10% of clients
rustnative deploy local promote r2 --percent 100
rustnative deploy local rollback                           # back to r1
rustnative deploy local status
```

- **The proxy.** The `TrafficSplitter` is a reverse proxy built on
  `rustnative-server`. It sends each client to a revision by a stable hash
  of the client's address, so a client stays on its revision. It marks
  each response with `x-served-by`.
- **Previews.** A request with `x-revision: <name>` reaches that revision
  before it takes any traffic, but only with the run's preview token in
  `x-preview-token`; without it the proxy answers `403`. `start` writes the
  token to `deploy-<control port>-preview.token`, next to the control token
  and as private. The preview token reaches revisions, not the control API,
  so it can be shared with testers. The proxy removes both headers before
  forwarding. In code, `TrafficSplitter::with_preview_token` turns previews
  on, and a splitter without a token serves none.
- **Revisions on other machines.** The proxy passes requests on over plain HTTP,
  cookies and all, so it takes revisions on this machine only: `add` refuses
  another address and names it. In a network that you trust, such as a private
  one of containers, say so when you start it, or in code with
  `allow_plain_http`:

  ```sh
  rustnative deploy local start --address 0.0.0.0 --port 8080 --allow-plain-http
  rustnative deploy local add r1 10.0.0.7:9001
  ```

  Add the proxy's address to `Security::trusted_proxies` of such a revision. The
  files of `rustnative deploy export` start the application alone, without this
  proxy, so they need nothing.
- **Live sessions.** Before you stop an instance that has some, call
  `LiveServer::drain` on it. Then let its application shut down: that waits until
  each client has heard where to go, for `Security::shutdown_grace` at most (ten
  seconds unless you set it). Give the process longer than that before you kill it.
  Killed sooner, it can lose the state of who had only read for a while
  ([sync.md](sync.md), "Deployment draining").
- **Moving traffic.** Promotions and rollbacks move traffic without
  restarting anything. What a promotion leaves goes to the heaviest of the
  other revisions, or to the last one before it where no other has traffic.
  Where there is neither, less than 100 percent is refused. A rollback goes to
  the revision that served most before the newest one got its first clients, so
  taking them back from a canary does not make the canary its goal.
- **Revisions are immutable.** A name used once cannot be deployed again.
- **The control API.** It listens on `127.0.0.1` only. Whoever drives it
  decides where the proxy sends every client, so `start` makes a random
  token for each run and writes it to `deploy-<control port>.token` in a
  directory only you can read (`$XDG_RUNTIME_DIR/rustnative`, else
  `~/.rustnative/run`; the file is `0600`). The other commands read it and
  send it as `Authorization: Bearer`. A request without the token, with a
  `Host` other than `127.0.0.1:<port>` or `localhost:<port>`, or from a
  web page (`Origin`, `Sec-Fetch-Site`) is refused. Bodies must be
  `application/json`.
- **Client addresses.** Behind the proxy, every request reaches a revision
  from the proxy's address. The proxy sends the client's address in
  `x-forwarded-for`, replacing any the client sent, and a revision believes
  it because the proxy is a trusted one: loopback is trusted by default
  (`Security::trusted_proxies`), so each revision's rate limit counts
  clients, not the proxy. Behind another proxy or load balancer, add its
  addresses to `trusted_proxies`.
- **A proxy that ends TLS** passes on the browser's `Host`, and says `https` in
  `X-Forwarded-Proto`. Live parts of a page need the first, and are safer with
  the second ([sync.md](sync.md), "Who is served").

## Container and infrastructure descriptions

```sh
rustnative deploy export container    # Dockerfile (distroless, non-root, /data a volume)
rustnative deploy export compose      # read-only root, the state on a named volume
rustnative deploy export kubernetes   # Deployment + PersistentVolumeClaim + Service, probes on /healthz and /readyz
rustnative deploy export systemd      # the system read-only to the service, its state in StateDirectory
```

- **Output.** The descriptions are written to `deploy/`. One that you
  edited, or that an older configuration wrote, is named and nothing is
  written: `--force` replaces it. The image is built from the project's
  directory (`docker build -f deploy/Dockerfile .`), where
  `target/release/` holds the binary; the Compose file says so.
- **Least privilege.** Each description asks only for what the server
  needs: the port, one writable place, a read-only root file system, and a
  non-root user.
- **Resources.** `[resources]` in `rustnative.toml` is for `rustnative dev`:
  a release build ignores `RUSTNATIVE_RESOURCE_<NAME>`, so no description
  names one. A release build takes its resources from the application's own
  configuration, such as the variables it reads with
  `rustnative_server::config::Config::env`. The operator sets those where
  the session key is set (below).
- **The session key.** Nothing exported holds a secret. An application that
  reads its key with `rustnative_server::config::key` does not start in a
  release build until the operator sets it: in Compose an override file, in
  Kubernetes a secret, under systemd `/etc/<name>/environment`.
- **`/metrics` and `/openapi.json`** are not served unless the application
  opens them (`ServerApp::operations_token`); the probes are.
- **One writable place.** The application's state — the SQLite database,
  the durable job queue, workflows, actors (`db` is a default feature) —
  lives in one directory each description makes writable: `/data` on a
  volume in a container, `/var/lib/<name>` (`StateDirectory`) under
  systemd. It is the working directory, so a relative path such as
  `app.db` lands there, and `RUSTNATIVE_DATA_DIR` names it
  (`rustnative_server::data_dir()`).
- **One instance.** That state belongs to one instance, so the
  descriptions run one (`replicas: 1`, a `Recreate` strategy for the
  volume). Move the state to a database the instances share before
  scaling out; the response cache, rate limiter, and server-interactive
  sessions are per instance too.
- **Deferred writes.** The record of idempotency keys that makes a
  replayed offline write run once (`rustnative_server::deferred`) is, by
  default, one process's memory: a service run as several instances, or
  one that must deduplicate across restarts (a deploy is when clients come
  back and replay), needs a shared store given to
  `ServerApp::deferred_store`. Without one, a write replayed to another
  instance, or after a restart, runs again. Such a store must let the claim
  of a process that died lapse (`DeferredStore::claim`). **Several instances also need
  the same `ServerApp::owner_key` on each** (from a secret, like the
  session key) unless every write comes with the framework's sessions or
  bearer tokens: without one each instance keys owners with its own random
  key, so behind a load balancer the service worker sees the owner change
  on almost every answer and drops its queued writes, and a replay reaching
  another instance is refused. Live sessions' images are named by that key too
  (`LiveServer::mount`), sessions or not. The service logs a warning at its first
  deferred write keyed by its own random key. A single instance without a
  stable key refuses the writes queued before each restart. The store
  keeps a key for a day plus a margin (`deferred::WINDOW`) and never
  refuses a write for want of room: full, it forgets settled keys early —
  first those of a client holding more than its fair share, else the
  oldest of all, so a flood from many addresses shortens everyone's
  window. Size `deferred::Limits::keys` above your writes per window, keep
  the rate limit on, and watch `MemoryStore::stats().forgotten` (keys
  forgotten early, each a write that would run again if replayed). Keys of
  writes from people not signed in count per client address: **behind a
  proxy or load balancer that is not on loopback, set
  `Security::trusted_proxies`**, or every such client is the proxy's
  address and they all share one bucket (as they share one rate limit).
- **Pinned images.** Images are tagged with `rustnative.toml`'s version,
  never `latest`, so a revision is what its name says.
- **The address.** The application must listen on `0.0.0.0:<port>` in a
  container. Give it that address in the environment variable it reads its
  own from; on `127.0.0.1` the published port reaches nothing.
- **Building the image.** This needs Docker. `rustnative deploy export
  container --build` runs `docker build`; without Docker it writes the
  Dockerfile and ends with an error, as there is no image.

## Single artifact

A build script calls `rustnative_build::embed_assets("assets")`, and the
server serves the result with `ServerApp::assets(ASSETS)`.

- **Names.** Each file is named by its content hash and served with
  `cache-control: immutable`.
- **Integrity.** `assets::stylesheet` and `assets::script` write the link
  with its subresource-integrity digest, and the script also carries the
  response's CSP nonce.
- **One file.** The binary is the whole deployment.

## Response caching

A route declares `get(page).public().cached(&["notes"], ttl)`, and
`ServerApp::response_cache().invalidate("notes")` regenerates every page
tagged `notes`. `cache_inspection::<P, Policy>()` serves the cache's state
at `/__cache`.

- **Public only.** Only public routes are cached.
- **No personal data.** A response that sets a cookie, or says it must not
  be shared (`Cache-Control: no-store` or `private`), is never stored. A
  rendered page is `no-store` — it carries its request's CSP nonce and
  request-forgery token — so a page route marked `cached` is rendered per
  request; a page's shareable part is cached as its prerendered shell
  (`Strategy::PartiallyPrerendered`). What the cache stores are the other
  public responses: JSON, feeds, generated assets. One kept shell cannot name
  each reader's keys, so a shortcut in such a page
  (`Shortcut::label_for`) has neutral names, `Ctrl` and `Meta`; any other
  page has its reader's.
- **Varies by language and format.** Entries are keyed by path, query,
  `Accept-Language`, and `Accept`, so one visitor's language is never served
  to another.
- **Bounded.** At most `ResponseCache::DEFAULT_CAPACITY` entries (or
  `ResponseCache::with_capacity`); past that, the entry nearest its expiry
  goes first.

## Desktop updates

See `docs/deploy/update-rules.md` for what each host permits.

In `rustnative.toml`:

```toml
[update]
public-key = "…"         # rustnative update keygen prints it
```

The CLI commands:

```sh
rustnative update keygen --out publisher.key   # readable by you only; never over a file that is there
rustnative update manifest --version 1.1.0 --url https://…/demo-1.1.0.zip \
    --package target/package/demo-1.1.0.zip --rollout 10 --expires-in-days 30 \
    --key publisher.key > latest.json
```

`rustnative update manifest` refuses a key whose public half is not the
`[update] public-key` in `rustnative.toml`, so a release cannot be signed
with a key the installed application does not trust.

The manifest format is `rustnative_update`'s, the same on every host that
updates itself. What is published is an envelope — the manifest's JSON as a
string, and an Ed25519 signature over exactly those bytes — so nothing is
re-serialized to be verified, and a field a later release adds does not break
an older installation. A verified manifest is still refused when it names
another application id than the installation's, or when it is past its
`expires` time (default 30 days): a stale manifest served by a compromised
mirror stops being believed, so republish `latest.json` before it expires.
Versions are Semantic Versioning 2.0.0, parsed strictly (`v1.0`, `1.2`, and
`01.0.0` are refused) and ordered by its precedence, pre-releases before
their release (`1.3.0-beta.2` < `1.3.0`). A version older than the one
installed is refused (`UpdateError::Downgrade`). The manifest signs the
package's size as well as its SHA-256, so a download stops at that size.
Installations trust a list of keys (`TrustedKey`), each retirable at a time,
so a key can be rotated by a release; `docs/deploy/update-rules.md` has the
rules and what they leave open.

An MSIX installed from a web page or a share updates through App Installer
instead: `rustnative package windows --format msix --appinstaller <url>`
also writes the `.appinstaller` file, which points App Installer at `<url>`
and asks it to check on every launch.

In the application: `Updater::check` reads the manifest and, for an update,
returns a `VerifiedManifest`; `stage(&taken, download)` reads the download
(any `std::io::Read`) up to its signed size, verifies the package, and
unpacks it beside the running version. Only the updater that checked a
manifest stages it. Version records written before the strict parser are
migrated once (`docs/deploy/update-rules.md`). Staging also removes the
versions older than the running one, except the one before it, so the disk
does not fill with every update there was. `activate`
switches versions atomically. `Launcher` starts the current version and
rolls back one that fails twice before `interactive`.

**The application has to say that it is interactive**, once its first screen
is up; nothing does it for it. Without that, the launcher knows a version is
good only by a clean exit, and rolls back one that ended badly twice in a
row, however long it had run:

```rust
fn started() {
    // The launcher sets both; an application started otherwise has neither.
    let (Ok(root), Ok(version)) =
        (std::env::var("RUSTNATIVE_UPDATE_ROOT"), std::env::var("RUSTNATIVE_VERSION"))
    else {
        return;
    };
    if let Ok(version) = version.parse() {
        if let Err(error) = update::mark_interactive(root.as_ref(), &version) {
            eprintln!("this version could not be marked: {error}");
        }
    }
}
```

Call it from the root component, for example in an effect without
dependencies: `context.effect("started", (), |_| { started(); Box::new(|| {}) })`.

When the current version cannot be started at all (its program is missing,
damaged or blocked), the one before it starts in the same launch and is
current from then on (`Launch::Ran` with the older version; the error log
says why the newer one did not start). When neither can be started, the
error names both programs and both reasons.

A package that was rolled back is remembered: `check` answers
`Decision::RolledBack` to it, and takes another package of that version, or
another version. It is not remembered when it is not to blame: the version had
reached `interactive` before and its program was damaged later, or another
program held the file as it was started. Then `check` offers it again.

## Generated native project files

`[package] capabilities = ["internetClient", "webcam"]` in
`rustnative.toml` goes into the MSIX manifest. A capability package
(Milestone 52) declares its own capabilities there the same way (`C63`).

## Build cache

`rustnative build windows --cache` builds through `sccache` when it is
installed (cargo's `build.rustc-wrapper`), so local and CI builds share
compiled crates. It says so and builds without the cache when `sccache` is
not installed (`C64`). Remote build and signing are owed. A remote build
would not count as a verification.

## Owed

- **Other targets: delivered for the Web.** Static-host, function, and edge
  targets (`deploy local start --target static|function|edge`), their
  emulators (`serve static`, `serve lambda`, `serve wagi`), and provider
  descriptions (`deploy export sam`, `deploy export spin`):
  `docs/web/deploy.md`. A real provider account is not exercised. Mobile
  store packs and firmware images are owed with Milestones 35–37 and 70.
- **Web loading path** (`C42`): delivered with Web milestone J
  (`docs/web.md`, `budgets/web.toml`).

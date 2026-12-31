# Offline applications (Web milestone I)

An application that declares a `Pwa` — in code, `ServerApp::pwa(Pwa::new("Notes"))`,
or from the `[web.pwa]` table of `rustnative.toml` through
`rustnative_server::web::pwa_config` — works offline and can be installed.

```toml
[web.pwa]
name = "Notes"
short_name = "Notes"
start_url = "/"
display = "standalone"
theme_color = "#1f6feb"
background_color = "#ffffff"
precache = ["/about"]
```

## What every page gets

- `<link rel="manifest">` and `<meta name="theme-color">` in its head, and the
  runtime, which registers the service worker (`/_rn/sw.js`, controlling the
  whole origin). An offline-capable application ships the runtime on every
  page, including pages with nothing interactive.
- `/manifest.webmanifest`, and plain icons in the theme colour at
  `/_rn/icon-192.{hash}.png` and `/_rn/icon-512.{hash}.png` when the application
  gives none.

## What the service worker does

| Request | Strategy |
|---|---|
| The framework's files (`/_rn/…`) | From the cache when it has them. It has the runtime's scripts from the install on (in an export, every file), and from its first load through the worker each file served `immutable`: client modules, WebAssembly modules, fonts. Their names carry the hash of their contents, so a kept page finds the modules of its own build or none. Images are not kept as they load: an application may show any number. |
| A page | Network first; the last copy when there is no network, then the offline page (`/_rn/offline`). Kept is only a page that nothing personal shaped (below). A page that arrived is shown even when the browser's storage is full or refused. |
| A server call (`POST /_fn/…`) with no network | Kept in IndexedDB and answered `503` (`x-rn-queued: 1`), so the client logic learns it did not go through; delivered, oldest first and each once, through Background Sync where the browser has it, whenever a page sees the network come back or starts, and by the worker itself: 5 seconds after the call was kept, then ever less often, for as long as the browser lets it run. An answer lost while the network stayed is made up for in the same way. An attempt that is not answered within two minutes is given up and made again with the same key; the server runs the call once. |

A copy of a page is shown to whoever is at the browser next, so the server
marks those the worker may keep (`x-rn-offline: keep`): neither the handler nor
a component, as it rendered, read what tells one person from another. That is a
cookie, the session, a middleware's value, the client's address, the page's
`owner`, or a header other than `Accept` and `Accept-Language`, since a proxy
that signs people in names them in one. A page streamed with parts that come
later is not kept either: its head has gone before anybody knows what they
read. Give a page that is to work offline a strategy that renders it whole.
A page whose handler set a cookie on it is not kept.
Migration, 2026-12: only what the handler read counted, and `headers` and
`owner` of `RequestInfo` are a `Personal<_>`, which is read as before and made
with `into`.

A page behind a guard is not kept, for anybody: the worker cannot show the
wrong person what it does not have. A guard is the route's own (`signed_in`,
`authorized`), also where the page has a live part, and any `before` middleware
that asked who is there. Where the page may stay in the browser, its route says
so:

```rust
.route("/timetable", get(timetable).signed_in::<User>().kept_on_device())
```

It is then kept like any other page, for whoever opened it, and not if it read
something personal. What you take on with the word: the page stays on the device
until the worker hears that somebody else is there. It hears that from the
server, so not while there is no network, and whoever can read the browser's
files does not ask it. Give the word to nothing that must not be read on a shared
computer. The start address and the pages of `precache` need it as well.

A refusal (`401`, `403`) says who is there, too, so that a session which ended
takes its person's pages with it at the next one. It has `Cache-Control: no-store`
for that, unless its handler says otherwise. One from middleware that runs before
`Sessions` says it not: nobody has read the session yet. Add such middleware after
it.

Middleware that asks who is there and refuses nobody for it (it reads a theme
from a cookie, say) is no guard. Say so, or the public pages behind it are not
kept either:

```rust
// Before: no page behind it is kept.
.before(Arc::new(|request| { request.insert(theme(request)); Ok(()) }))
// After: public pages are kept, as they were.
.before(turns_nobody_away(Arc::new(|request| { request.insert(theme(request)); Ok(()) })))
```

A development run says it once for each route: which middleware it is, by its
place in the source, and which of the two words helps. `turns_nobody_away` is a
promise. Around a guard it leaves the pages of those it lets in on their devices.
The first time such middleware does turn somebody away the server notices, says
so in the error log, and takes it for a guard from then on.

`Sessions`, `Authentication` and the tracing middleware are so already. The server
does not see a guard that stands in front of it (a proxy) or that refuses in
`after` middleware: give the pages behind one a guard of their own.
Migration, 2026-12: a page behind a guard was kept if its handler and its
components read nothing personal. Add `.kept_on_device()` to the routes that are
to work offline, and `app::turns_nobody_away` around middleware that is no guard.

The start address and the pages of `precache` are kept as the worker installs,
if they are marked so, and stay for whoever they name (or for everybody, if they
name nobody). When the person changes every kept page goes, and the worker
fetches these again, each once, for whoever is there now: a page that person
visited before works offline again only after another visit. Signing out is a
change too: the same addresses are fetched as the browser asks for them signed
out, and kept if the server marks them then. The worker hears of a change from
each page, also one that a link brings without a full load or that is the answer
to a form, and from each server call, whose answer names who is there after it.
A sign-in by a `fetch` of the application's own is heard of with the next page. Nothing waits for these fetches.
One that fails is not repeated: the page is kept when it is next visited, or
after the next change. A kept page that names another person than the one who is
known is not shown. Without the framework's sessions or bearer tokens a person is
told by the request's cookies, so each cookie that changes is a change of person
and fetches the pages again. A server that changes a cookie with every answer
has that at every page, and none of these pages is kept, since each answer names
the next person. Use `Sessions` there, or list few pages.
Migration, 2026-12: they went with the first page through the worker. A worker
from before that has no note that nobody was known, so its pages go once more.

A browser that gives the application no storage usually installs no worker,
since it could not keep the runtime. (A Safari that has lost its storage may
say that it kept a file and not have it; the worker then asks the network.)
Either way the application works online, and nobody is shown an error; with no
network it does not load. Each visit tries again.

Two kinds of queued call are not delivered, and the page hears of each as an
event on `document` with `detail: { url, body }`:

- `rn:stale-calls`: a new build refused it, and it will never run.
- `rn:unknown-calls`: it may or may not have taken effect. An attempt was cut
  short, or its success left as an error, and the server does not run it again
  (`docs/server.md`, "Writes that are sent again"). Ask the person to look
  before they send it again. Migration, 2026-12: such a call was dropped as
  delivered.

With no page open, either kind waits for the next page that starts, however
late, unless somebody else signs in first: that drops the queue.

A call queued by one person never runs as the next. That is about who was
signed in when it was queued, not about whom its page was made for: a tab left
open from the person before sends as whoever has signed in since in another
tab, online, as on any website with cookies, and queued as well. Where that
matters (a payment, say), let the call name the person its page was made for,
and refuse it on the server when somebody else is signed in.

The worker marks a call as soon as it reads such an answer, and never sends a
marked call again. Until then it asks by sending the call, which is safe for
as long as the server remembers the call's key. If the browser stops the
worker before the mark is written, the next replay asks once more and is told
the same. A server that has forgotten the key by then runs the call again: one
that restarted without a shared `ServerApp::deferred_store`, or whose store
was full.

A page that was open before the update to a build with `rn:unknown-calls`
still runs the old runtime, which ignores the message. If the new worker
tells only such a page, the call is removed and nobody hears of it. This ends
when the page reloads.

## Updates

The worker is versioned by the build (`ServerApp::version`, or the runtime's
hash). A new build's worker installs and waits; the runtime marks the page
(`data-rn-update`) and fires `rn:update`. The application offers the update,
and `rn.applyUpdate()` activates it and reloads the page with its islands'
state kept. `rn.checkUpdate()` asks for a new build at once;
`AppService::set_version` swaps the build in place (a deploy).

## Trying it in Safari

Over plain `http` Safari keeps no `__Host-` cookie, on `localhost` and
`127.0.0.1` either, so a production build tried that way signs nobody in, and
its server calls are answered `403`, online too. Try it under `rustnative dev`,
which names the cookies otherwise ([Cookies](../developer-loop.md#cookies)), or
over `https`.

## Verified

In headless Edge (`crates/rustnative-server/tests/offline_browser.rs`): the
worker installs and controls the page; with the network emulated offline for
the page and the worker, a visited page and its island load and work; a
server call made offline is queued, delivered after reconnecting, and
delivered once; a new build is announced and applied with the island's state
kept; `Page.getAppManifest` reports the manifest with no errors.
Installation itself (the browser's install prompt) is not exercised headless.

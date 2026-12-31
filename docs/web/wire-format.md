# The web wire format (Web milestone H)

What crosses between the server and the browser, and how a change to it is
survived. Everything is JSON with serde's default shapes: an `Option` is
`null` or the value, a unit variant is its name, a variant with data is
`{"Variant": data}`, a `Result` is `{"Ok": v}` or `{"Err": e}`.

## The page

A server-rendered page is ordinary HTML. When it has interactive subtrees,
the end of `<body>` holds the page data and a module script, the runtime. A page
with a live subtree has a second one before it, `rn-live.<hash>.js`, marked
`async`:

```html
<script type="application/json" id="rn-data">{ "config": {…}, "islands": [ … ] }</script>
<script type="module" src="/_rn/rn.<hash>.js" nonce="…"></script>
```

A page with no interactive subtree has none of it (selective attachment,
`W-IS-1`), unless the application can be installed: then every page has the data
and the runtime ([`offline.md`](offline.md)). `<`, `>`, `&`, U+2028 and U+2029 in the data are JSON escapes, so
nothing in it can end the element.

`config`:

| Field | Meaning |
|---|---|
| `base` | The application's path prefix; server calls go to `{base}/_fn/{path}`. |
| `assets` | Where the runtime and client modules are served (`/_rn/`). |
| `version` | The build's version, sent with every server call (below). |

Each island:

| Field | Meaning |
|---|---|
| `i` | Its index. Its root element has `data-rn-i="{i}"`, and every element inside has the id `i{i}-{key}`. |
| `kind` | `client` (generated JavaScript), `live` (held on the server), or `wasm` (a WebAssembly subtree). |
| `s` | Its state: the client component's state, or the props of a live subtree in `Auto` mode, for its client module to start from; `null` for one that stays on the server, whose props the browser never gets. |
| `flow` | How its parent lays it out: `{"t":"column","a":…}`, `{"t":"row","a":…}`, `{"t":"grid"}` or `{"t":"root"}`. |
| `m` | Its client module's URL (`/_rn/m/{name}.{hash}.js`), or its WebAssembly module's; for `live`, the module that takes over in `Auto` mode. |
| `env` | For `wasm` and `live`: what its place on the page knows and the module or the session does not, `{"locale":"de","dir":"ltr"}`, with `provided` where the page itself provides host traits around it (`{"dark":true}`); the runtime hands it on unread, with the browser's `platform` beside it. |
| `fns` | The server functions its module calls: type name to path. |
| `url` | For `live`: the WebSocket path of its sessions. |
| `fresh` | The server left its markup to the browser (a client-only page). |

The runtime and each module, a WebAssembly one (`/_rn/w/{name}.{hash}.wasm`) too, are served with `Cache-Control: public,
max-age=31536000, immutable`: their names carry the hash of their contents,
so a new build is a new URL. A page is served `Cache-Control: no-store`,
because it carries the request's nonce and token.

## Streamed boundaries

A streamed page sends its shell at once, each `pending` boundary showing its
fallback (marked `aria-busy`). Each boundary follows on the same response
when its data arrives:

```html
<style nonce="…">/* rules the new content needs */</style>
<template id="rn-f-{id}">…the boundary's element…</template>
<script nonce="…">rnFill("{id}")</script>
```

A boundary that came inside another's content follows in the same way. If the
page has no such boundary any more when its turn comes (a component around it
failed, or shows something else), the nearest element around it that the page
still has is sent again, whole, under that element's `id`. What a person typed
in that element by then is lost. A browser that runs no scripts goes on showing
the fallbacks.

`rnFill` is defined once, in the shell. The page data and runtime come
last, so islands inside a filled boundary attach with the rest.

## Server functions

A call is `POST {base}/_fn/{path}` with the input as its JSON body, and:

| Header | Value |
|---|---|
| `content-type` | `application/json` |
| `accept` | `application/json` |
| `x-csrf-token` | The value of the `__Host-csrf` cookie, or of `dev-csrf` when the page data says `dev` (request-forgery protection). |
| `x-rn-fn-version` | The page's build version, when the application sets one. |

The answer is `200` with the output as JSON, or an error status with
`{"error": "message"}`. In client logic it arrives as
`Result<Output, ServerFnError>`: `Server { status, message }` for an error
status, `Decode(..)` for an answer that did not parse, `Transport(..)` for a
request that did not complete.

### Versioning

The wire format of a server function is its input and output types. A page
loaded before a deploy can call a server of the next build: when the
application sets a version (`ServerApp::version`) and the call carries
another, the server answers `409` with `{"error": "version", "version":
"<the server's>"}` and does not run the function. The runtime reloads the
page, which then speaks the new format; once for each version, so a server
that keeps refusing makes the call fail instead of a page that never stops
reloading. A server function whose types
change in a compatible way (a new optional field) needs no new version.

## Forms without JavaScript

A `form` renders as `<form method="post" action="…">` with a hidden
`_csrf` field carrying the token. Its inputs and submit buttons are named
by their keys below the form (`dom-mapping.md`). The body is
`application/x-www-form-urlencoded`; the handler reads it with `Form<T>`.

## Live subtrees

A `live` island speaks `rustnative-sync`'s frames over a WebSocket at its
`url` (on the application's own port and origin; a connection from another
origin is refused, and so is one from the site's own name over `http` where it
is served over `https`). A part of its page's route has the page's own address with
`_rn_live` and its name added to the query.

| Frame | From | Fields |
|---|---|---|
| `hello` | browser | `protocol` (the version of these frames the browser speaks, 1; absent: 0), `session` (to resume, or `null`), `secret` (the session's, from its `welcome`), `sealed` (the last sealed state, to start from if the server no longer has the session), `dom` (`{scope, flow}`: send elements), `env` (the island's own, with the browser's `platform`: what a tree that this `hello` begins has before it renders; absent from an older page: the defaults; a `locale` that is no tag, or longer than 255 characters, counts as absent) |
| `event` | browser | `event` (`click`, `text_changed`, `toggled`, `value_changed`, `selection_changed`, `tab_selected`, `date_changed`, `visible_range_changed`, `key_down` for a declared shortcut, for `Backspace` in a node that draws its own text, and for the keys that go along a list or a tree of which one row takes the focus, with `repeated` (absent: `false`) where the key is held down since an earlier one, `accessibility_action`, `composition` (`"Started"`, `{"Updated": {text, cursor}}`, `{"Committed": {text}}` or `"Cancelled"`: text entered in a node that draws its own), with `target` the element id without the scope), `sequence` |
| `welcome` | server | `protocol` (the server's), `session`, `secret` (a resume must present it) |
| `outdated` | server | `protocol`: the server does not speak the browser's version, and closes the connection |
| `denied` | server | `status`: the person may not see this part, `401` for nobody signed in and `403` for somebody else. The only frame of its connection, sent whatever the `hello` says |
| `dom` | server | `element` (the subtree's element), `rules` (the `(class, rule)` pairs it needs), `acknowledged` (the last event applied), `snapshot` (what `LiveApp::handoff` gives `Auto` mode's client module, `null` by default; never read back), `sealed` |
| `acknowledged` | server | `acknowledged`, `snapshot`, `sealed`: events were applied and the subtree looks as it did. Here and in `dom`, `sealed` is absent while it is the one this connection was sent last, and `refused` has the numbers of events that were taken and given to no component |
| `caret` | server | `target`, `area` (`[left, top, width, height]` in the node): where a node that draws its own text draws the text being typed. Sent when it changes, and again on every connection |
| `watch` | server | `keys`: the nodes whose size a component reads, by element id without the scope. The browser tells their sizes in `host` |
| `shortcuts` | server | `keys` (each a key and its modifiers: what the session's enabled commands answer; the browser keeps these from its own defaults and sends them as `key_down`), `given` (those of them that a dialog gives a command; absent when there are none). Sent when they change |
| `focus` | server | `target`, `from`: a component asks for the keyboard at `target`. The browser moves it there if it is still at `from` (`null`: at no node of the page) and no word is being composed. Sent once, after the frame that shows the node |
| `drain` | server | `to`, `after_ms`, `sealed`, `acknowledged`, `refused` (as in `acknowledged`): this instance is going away. A page stays at its own origin: it takes the path and the query of a `to` that has its host and port, and nothing of any other, and a part of a page (`_rn_live` in its address) stays where it is. An empty `to` is the same address |

A `host` frame has the `viewport`, the `safe_area`, the `sizes` of the watched
nodes, the node `focused`, and `traits`: what the person's system is set to and
the window's width (`{"dark":true,"reduced":false,"contrast":false,"coarse":false,"width":1280}`;
absent from an older page). What the page provides around the subtree (`env`'s
`provided`) they do not change. It is sent in its place among the events: every move of the focus
is one, and those of a time without a connection (the last 64) come after the
events they followed; sizes that changed meanwhile come with the move before
them. Text committed then for one node, with no move of the
focus between, is joined into one `composition` event of less than 4,096
characters. Of text composed then the session is told only that: a
composition it has not heard begin sends what came of it, nothing if it was
cancelled, and one that goes on its `"Started"` and its last `Updated`. One it
has heard begin it hears end.

An image in `element`, drawn on a canvas or an `<img>`, is an address below
`/_rn/img/`, the one the page's markup of the subtree gives it, and the
browser fetches it once, whichever frame or session names it; its first
request for each does not count against the client's rate limit. A frame
carries an image (`data:`) of 64 by 64 pixels or fewer, one the application's
image store has no room for (`ServerApp::image_bytes`: live subtrees have at
most half of it, and what they show is not dropped; a session whose browser
is gone shows nothing until it is back), and every image where no application
serves the sessions (`LiveServer::serve`). A first frame that has an image
elsewhere than the page's markup draws only that image anew. While an image
has not come the rest of its canvas is drawn, and one that failed is asked
for again after 3 s, then after twice as long each time, nine times in 25
minutes. An address is an SHA-256 of a secret and the image's contents, and
asks for no session: whoever is told it can fetch it, nobody can find it by
drawing the image, and only the browser's own cache may keep it
(`LiveServer::mount`). The instance that named it has it, so several instances
need a proxy that keeps a client on one, and the same `ServerApp::owner_key`.

A page's own image outside a live subtree is named by the SHA-256 of its
contents alone, and any cache may keep it: whoever can draw it can ask whether
some page showed it lately. One that could tell a stranger something, because
it can only be one of a few, belongs in a live subtree, or in text.

A dropped connection reconnects with its session id and secret and, once
welcomed to the same session, resends the events not yet acknowledged; in a
fresh session they are dropped. Six events are the whole new value of a
control: `text_changed`, `value_changed`, `toggled`, `selection_changed`,
`tab_selected` and `date_changed`. What a control shows while its value is
not acknowledged stays when an element arrives, as does a composition in
progress and a number or date typed in part; then the control shows what the
server says, its old value if the server refused the new one. (A tab bar is
the exception: its page is the server's, so the tab changes with it.)

### Versions of the frames

`protocol` is one number for the frames, the events and the tree a native
client is sent. A new frame, a new kind of event or a new optional field does
not raise it: each side passes over what it does not know, and an event the
server cannot read is answered as refused. A shape that changes raises it, and
so does a new kind of node or a new name in the tree (a role, a control, a
cursor), since an older native client reads nothing of a tree that has one. A
server goes on speaking the version before, with only what that version has, so
that a page from before a deploy goes on.

A page that gets `outdated` stands as after a lost connection: it fires
`rn:live-disconnected`, keeps what was done, and asks again, after 5 s at the
most. If its version is the older one it also marks the page
(`data-rn-update`) and fires `rn:live-outdated`, once, for the application to
offer a reload. If it is the newer one, some servers have yet to be replaced,
and it says so only after a minute; the mark stays when a server then speaks
with it after all, because the service worker's own update sets the same one,
and a reload that is offered then does no harm but was not needed. The runtime never reloads the page for
this, since a reload starts a Live session afresh, as pressing F5 does: neither
the session's secret nor its sealed state is ever kept in the browser's storage.

### Who is refused

A connection is answered as a `GET` of the page would be. One without an
`Origin` header (no browser) that is not let in gets the status, `401` or `403`,
and no connection. A browser would hear only that it failed, so it is given a
connection with one frame, `denied`. In both cases no component is mounted and
no sealed state opened. Any other refusal (`5xx` when it cannot be told who is
there, `429` past the rate limit, `404` where the route is not there yet) every
client gets as the status, and asks again later.

On `denied` the runtime puts `<div data-rn-denied="401">` in the place of the
subtree, touches nothing else, dispatches `rn:live-denied` on the document with
`{island, status}`, and does not connect again. It never reloads the page, since
that loses what was typed: an application listens, and offers to sign in.

An open connection whose person may no longer be there is closed without a
frame. The browser comes back with the cookies it has now, which may be newer,
and is let in or refused then.

### What is refused

At most 128 events are kept. Past that, the last value of each control (and
the last visible range of each list) waits and goes out as events are
acknowledged, so no input is lost, and anything else (a click) is refused:
the runtime dispatches `rn:live-refused` on the document, with
`{island, event, target}` and never a value, and in development warns in the
console. It does the same for an event the server took and gave to no component:
one it could not read, one whose node was gone by then, as a late click's, or one
its node as rendered could not have sent, as text for a field that had become
read-only. Only of what a person did: the ranges a list tells and a composition
without text are not told of. An event that a component was given and ignored is not refused.
Nothing on the screen says so by itself, so an application whose
clicks matter should listen and show it. Within the grace period the session is still
there. An id without its secret resumes nothing: the connection gets
a fresh session. `sealed` is AES-256-GCM under the deployment's key, bound
to the session, its secret, and an expiry; the browser only carries it, and
a server without the key (or a forged value) starts the session fresh. No
client-supplied state is ever a session's state: the props a page renders
a live subtree with are its first paint, and the session starts from
`LiveApp::root(None)`. Input at a node that is disabled, hidden, or not in
the session's tree never reaches `update`. A connection sending more than
200 frames a second is closed.
In `Auto` mode, once the client module has loaded, the runtime starts it
from the last `snapshot`, once the server has acknowledged everything done,
and closes the socket. A session that sent a tree
and no `snapshot` stays on the server. So does one whose server is gone for
good with something done and not acknowledged: the island goes on
reconnecting, rather than start without what the person did.

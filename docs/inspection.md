# Inspection and diagnostics

`PLAN.md` Milestone 44. A compiled framework does not inherit introspection
from a runtime, so the runtime exposes its own: one protocol, answered by every
backend, spoken by the `rustnative inspect` client and by an overlay drawn
inside the application.

## The protocol

`rustnative_core::inspect`. A `Request` goes in and a `Reply` (`{"ok": …}` or
`{"error": "…"}`) comes out. `Application::inspect(request, backend)` answers
it. The core answers everything about the tree. The backend, through
`InspectBackend`, answers what only it knows: its objects, their rectangles, its
lifetimes, its capability and style tables, and its mappers.

| Request | Answer |
|---|---|
| `hello` | protocol version, backend, open windows |
| `tree` | the declarative tree: each node's key, kind, text, owning component's key path, and the classes or declarations applied to it as written |
| `components` | every component: key path, Rust type, parent, state (`Component::inspect`), unfinished tasks |
| `realized` | the host objects and the node each realizes. On Windows these are the window class, `HWND`, and the rectangle Win32 has |
| `state` / `set_state` | one component's state. Editing goes through the message the component names (`Component::edit`), so an edit is delivered and rendered like any other message |
| `explain_layout` | the node's rectangle and why: its parent and container style, its width and height modes against what it was given or measured, constraints, margin, alignment. Uses the backend's own rectangles when it has them |
| `explain_style` | each property's source by precedence level (`C18-2`): the **class** that set it (named as written), a **declaration** (`styles!`), a **typed override** set in code, or the **component default** (the theme's default for the kind). Also shows the token it references with its resolved value, the condition it is written under (`hover:`, `dark:`, `md:`), and whether it applies now |
| `trace` | events and task deliveries — and failures an error boundary contained — with their cost and the render pass each caused. Each component either **rendered**, with its cause (`event`, `message`, `props`, `environment(<key>)`, …), or was **skipped** because nothing it depends on changed (`C04-2`) |
| `tasks` | unfinished tasks per component, which are cancelled when it unmounts |
| `lifetimes` | host objects created, destroyed, and live, with the most recent of each |
| `stores` | every live `Store::inspectable`, with its version and value (`docs/data.md`) |
| `capabilities` | what the host advertises. Also what it does not, and which services the application did not provide, each with a reason. Includes the backend's style table (realized / approximated / unavailable, with its reason) and unit mapping |
| `mappers` | active per-property mapper customizations (`C24-2`) |
| `history` | inspectable state after each change, oldest first: stepping back through state |
| `overlay` | shows or hides the in-application overlay |
| `start_recording` / `stop_recording` | see below |

A node is named by its key (first match in document order), by
`<component path>::<key>`, or by the numeric id the tree reports.

Tracing and history cost nothing until something turns inspection on: a
server, an overlay, a recording, or any request.

## The transport

`InspectServer` carries line-delimited JSON over TCP. Each client line is
`{"token": …, "version": 1, "request": {"request": "tree", …}}`; each server
line is a `Reply`.

- **Off by default.** Starting the application with `RUSTNATIVE_INSPECT=1`
  listens on loopback, on a port the system picks.
  `RUSTNATIVE_INSPECT=127.0.0.1:<port>` picks the port. A release build ignores
  the variable unless the application enables core's `inspect-in-release`
  feature. An application can also call `Application::enable_inspection`, in
  any build, and hands the endpoint it gets to whoever inspects it
  (`rustnative inspect --addr <addr>`, the token in
  `RUSTNATIVE_INSPECT_TOKEN`). On Android the socket needs the permission
  `android.permission.INTERNET`, which `rustnative` gives to debug builds
  alone: a release build declares it (`[android] permissions`), or the call
  answers with an error.
- **Not in an application that cannot start it.** A release build that neither
  enables the feature nor calls `enable_inspection` does not contain the code
  that answers the protocol.
- **On loopback only.** The protocol is not encrypted, so an address that
  another machine could reach is refused, in every build, with an error that
  says so. To inspect another machine, forward the port:
  `ssh -L <port>:127.0.0.1:<port> <host>`; for an Android device,
  `rustnative inspect --android` does it with `adb forward`.
- **Authenticated.** The token is 128 bits, generated per process. It reaches
  the client out of band, in the endpoint file
  `rustnative-inspect/<pid>.json` in the user's own directory:
  `$XDG_RUNTIME_DIR` on Linux (else `$XDG_CACHE_HOME` or `~/.cache`), the
  per-user `$TMPDIR` on macOS, `%LOCALAPPDATA%` on Windows. The directory is
  mode `0700` and refused if another user owns it or can reach it; the file is
  created afresh with mode `0600`, never through a link. It is removed when the
  server stops. A connection that presents the wrong token gets one refusal and
  is closed (the comparison is constant-time). A client has one deadline, from
  the moment it connects, to present the token, however it spreads its bytes;
  an empty line before the token, or a first line over 4 KiB
  (`inspect::MAX_FIRST_LINE`), ends the connection. Send a long request second.
  At most 16 connections are served at once (`inspect::MAX_CONNECTIONS`): one
  more takes the place of the oldest that has not presented the token, and is
  refused when all of them have.
- **Versioned.** A request for another protocol version is refused, not
  answered wrongly. The endpoint file names its format too: use the
  `rustnative` of the application's own version for one it cannot read.
- **Answered on the UI thread.** Connections are served on their own threads.
  Requests wait for the UI thread, which the server wakes through the primary
  window's scheduler waker. On Windows that is the same `WM_FRAMEWORK_SCHEDULE`
  that delivers task results, so it is also answered inside the host's modal
  loops. The application is never touched off its thread.

## The client

```sh
rustnative inspect tree                      # the most recently started inspectable app
rustnative inspect --pid 4242 components
RUSTNATIVE_INSPECT_TOKEN=… rustnative inspect --addr 127.0.0.1:50111 hello
rustnative inspect explain save              # why `save` is where it is
rustnative inspect style heading             # where each style property came from
rustnative inspect set main/counter count 5   # `main` is the window's state key
rustnative inspect trace --since 40
rustnative inspect caps
rustnative inspect overlay layout            # layout | events | frame-cost | off
rustnative inspect record --reveal search   # text in other fields is withheld
rustnative inspect stop --out session.json
rustnative inspect to-test session.json --launch "my_app::Root::new(())" --out tests/session.rs
```

Output is text by default. `--json` prints the protocol's JSON. `--addr`
takes a loopback address, since the protocol is not encrypted: forward the
port over SSH to reach another machine. `inspect::request`, for a client of
your own, refuses any other address too, before it sends the token.

## The overlay

For a host an external client cannot attach to, `Application::set_overlay`
(or `inspect overlay`) draws the inspector's views over the application:

- `layout`: every node's rectangle and key;
- `events`: the latest event targets, newest brightest;
- `frame-cost`: one bar per recent change against a 16.7 ms line.

The core builds it as an ordinary `DrawList` (`Application::overlay_draw_list`).
The backend draws it the way it draws a canvas, so no backend needs a second
renderer:

- On Windows it is a canvas-class window, made a layered, click-through,
  topmost, non-activating popup over the client area, with its background
  keyed out. It follows the window and is destroyed when hidden.
- On headless it is `HeadlessApp::overlay()`.

## Record, replay, and time travel (`C61`)

State changes only through messages, time only through the clock service, and
work only through the executor. So the same input and the same service
responses, replayed against the same program, reach the same state.

- **Recording.** A recording holds:
  - the input: clicks, focus, text, keys, and resizes. Pointer streams and
    gestures are noted as unreplayable, and a key that a shortcut or the dialog
    on top took is not held: a replay does not run that command;
  - when each input arrived, by the clock service;
  - the HTTP exchanges seen by a `RecordingHttp`, which wraps the real service
    and hands its tape to `Application::record_http`;
  - the inspectable state it ended in.

  Nodes are named by key and by their component's path from the root, so a
  recording made by one binary replays in another.
- **Redaction.** A recording keeps only what it is told to (`L3-F41`). Text
  entered into a field is recorded as `[redacted]`, and the keys that type it
  (letters, the space bar, dead keys, an input method's composing) leave
  nothing, for an accent takes more of them than a letter. A field is recorded
  as it is typed in when its key holds a pattern the `RecordingPolicy` reveals,
  as whole words (`--reveal count` reveals `count` and `item-count`, not
  `account`; `--redact` withholds a key even then, matching anywhere in it).
  **How many letters were typed stays visible**, and when each was: so does the
  length of a password. Where no change of text tells of them (a container that
  takes keys itself, a number, a letter with Ctrl), letters and the space bar
  are `withheld`, and a replay stops there. Such a container still shows that a
  dead key was pressed, on hosts that name it (Windows); an input method's
  composing leaves nothing there either. A letter the field
  refused leaves nothing, and neither does one with Alt alone, which types on a
  Mac and is a shortcut on Windows and Linux: a component that hears such a key
  itself misses it in a replay, which does not stop there. Enter, Backspace, the
  arrows and the other keys that type nothing are recorded as they are, and so
  is the space bar on what it presses (a button, a check box, a select; not a
  list or a tree that has the focus itself). With nothing focused, letters and
  the space bar are withheld whatever the policy reveals. A paste, a drop, or an
  opened link is noted by its kind alone. The final state keeps what sits under a key
  the policy reveals; outside one, every string and number reads
  `[redacted]` and every map key `[redacted]<n>` (`n` its place in its
  map), so text a form turns into a key (a parsed PIN, a tag) stays out.
  The state's own keys are component key paths: a segment the policy does
  not reveal reads `[redacted]<n>` (`n` the path's place among the paths),
  so a component keyed by typed text stays out too. Reveal the state a
  replay test should compare, and the components it sits in: what is
  withheld is compared only by its shape. The HTTP tape keeps a request's URL without its query string
  (`?[redacted]`, which a replay matches against any query). Of a response's
  headers it keeps only the values of those that name no URL
  (`Content-Type`, `Content-Length`, `ETag`, `Cache-Control` and a few more),
  and only in a plain form; every other value, an authorization, a cookie,
  a `Location` or a `Link` included, is taped as `[redacted]`. It keeps no
  response body unless made `HttpTape::with_bodies()`, and no error text
  unless made `HttpTape::with_error_text()`: a failed request is taped as
  `"error": "[redacted]"`, and a replay fails it the same way.
  A recording keeps at most 100 000 inputs and a tape 10 000 exchanges. A
  redacted input refuses to replay, rather than typing `[redacted]` into the
  field. The trace keeps each event's kind and target key, never its
  payload, and a contained failure's boundary, never its panic message.
  **What a replay needs is kept as is, so never build these from private
  text:** each recorded input names its target by component key path and
  node key, the trace names targets by key, and the HTTP tape keeps each
  request's URL path. A key like `format!("del-{title}")`, a component
  keyed by an entered name, or a URL path holding an email address puts
  that text in the recording; key by an id instead.
- **Replay.**
  - `HeadlessApp::replay` is deterministic: virtual time advances between
    inputs, and the recorded HTTP responses stand in for the server.
  - `Recording::replay` drives any `Application`, including one on the
    originating backend.
- **Time travel.** The inspector's `history` holds each inspectable state
  after every change. Replaying a prefix of a recording on the headless backend
  reproduces any earlier point exactly.
- **To a test.** `Recording::to_test` (`inspect to-test`) writes a `#[test]`.
  The test replays the recording on the headless backend and asserts the final
  state. `crates/rustnative-headless/tests/replayed_session.rs` is one,
  generated and checked in; `RUSTNATIVE_BLESS=1` regenerates it.

## The reduced form (`inspect::compact`)

For a target with no second screen and no room for formatting code, each
diagnostic is a frame:

- the version of the format table (LEB128): a frame made with another
  version of it than the host's is refused, not shown with the wrong words;
- a message id (LEB128) from that table, which both sides share;
- the argument count;
- each argument, tagged as integer or UTF-8 text.

The host formats the frames. `encode_trace` and `format_trace` are the trace's
two sides, tested round trip against the JSON form (which is larger).

## Backends

GTK, Android and the terminal answer the protocol too, over the same transport,
each with its own objects: widgets, views, cells (`GtkInspect`, `AndroidInspect`,
`TuiInspect`). They draw the overlay over the window, or into the cells. Their
`lifetimes` are counts, without the most recent of each. Windows and headless in
detail:

| | Windows | Headless |
|---|---|---|
| Answers the protocol | yes (`native::inspect`, polled on the primary window's wake) | yes (`HeadlessInspect`, polled as it settles; `HeadlessApp::inspect`) |
| Realized objects | window class, `HWND`, Win32 rectangle | the model's node, kind, rectangle |
| Lifetimes | the renderer's registry: counts and recent creations/destructions | counts |
| Overlay | layered click-through canvas popup | `HeadlessApp::overlay()` |
| Replay | `Recording::replay` against the real `Application` | deterministic, with virtual time and recorded HTTP |
| Tests | `native::inspect_integration` (over the real transport) | `tests/inspection.rs`, `tests/replayed_session.rs` |

## Owed

- **Embedded backends** answer in the reduced form, over a probe or a serial
  line through `compact`. That is owed with the backend (Milestone 37). So are
  emitting the trace to existing embedded trace formats and debugger
  kernel-awareness (`C92`).
- **Device recordings** with sensor inputs, replayed in the host-side simulator
  (`C88`), are owed with the device backends.
- **Recorded services.** Only HTTP is recorded. Storage and clipboard
  responses are not yet.
- **Multi-window.** Only the primary window's runtime answers `realized` and
  `lifetimes` on Windows.
- **Scroll offsets** are not applied to the Windows overlay's
  rectangles.

# Moving to 0.1.0

What to change in an application that was written against an earlier state of
this repository. No version before 0.1.0 was published, so this page is one
list and not one for each version.

1. Do [what every application does](#what-every-application-does). The
   compiler finds each place.
2. Read [what the compiler does not say](#what-the-compiler-does-not-say).
   These compile as they are and then behave otherwise.
3. Look up [the parts you use](#by-part).
4. The crates' own notes have the details:
   [where they stand](#where-the-rest-stands).

`rustnative upgrade --from 0.0 --dry-run` lists what a codemod can rewrite and
what needs a person ([policy/stability.md](policy/stability.md), "Automated
migration"). There is none yet for the first change below.

## What every application does

### Give the platform the application itself

`run` takes the application and not a borrow of it. The `mut` is most often too
much then. Keep it where something is still set on the application, such as its
theme.

```rust
// before, on every platform
let mut application = Application::new(Root::new(()), Window::new("Notes", size));
HostPlatform::new().with_app_id(APP_ID)?.run(&mut application)?;

// after
let application = Application::new(Root::new(()), Window::new("Notes", size));
HostPlatform::new().with_app_id(APP_ID)?.run(application)?;
```

A project that `rustnative new` made has two such lines in `src/lib.rs`:

```rust
// before
platform.run(&mut application)?;
rustnative_host::run(&mut application, &identity)?;

// after
platform.run(application)?;
rustnative_host::run(application, &identity)?;
```

It is the same for each platform by itself:

| Platform | Before | After |
|---|---|---|
| Windows | `WindowsPlatform::new().run(&mut application)?` | `WindowsPlatform::new().run(application)?` |
| Linux | `LinuxPlatform::new().run(&mut application)?` | `LinuxPlatform::new().run(application)?` |
| Android | `AndroidPlatform::new().run(&mut application)?` | `AndroidPlatform::new().run(application)?` |
| a terminal | `TuiPlatform::new().with_channel(channel).run(&mut application)?` | `TuiPlatform::new().with_channel(channel).run(application)?` |
| headless | `HeadlessPlatform::new().run(&mut application)?` | `HeadlessPlatform::new().run(application)?` |

- **`?` goes on as before** into `Box<dyn Error>` and into the backend's own
  error. Into `Box<dyn Error + Send + Sync>` it needs
  `.map_err(RunError::into_error)?`.
- **A `match` on the error** goes by `RunError::error()` or `into_error()`.
  `RunError::Refused` has the application, for another platform:
  `second.run(*application)?`. After `RunError::Failed` it is gone.
- **After a run the application is gone**, on every backend. Who needs it
  afterwards runs the loop: `with_external` on Windows and Linux, `Session` in a
  terminal, `HeadlessApp` in a test.
- **A backend of your own** implements `fn run(&mut self, application:
  Application) -> Result<(), RunError<Self::Error>>`, and answers a refused start
  with `Err(RunError::refused(application, error))`. `Application::take` is gone.

### Say what a computed length is below zero

A padding, a gap and a bound are `u32`, so a negative one does not compile. A
margin may be negative and has a type of its own. A literal that is not negative
stays as it is.

```rust
// before
.margin(EdgeInsets::all(-4))
let padding = EdgeInsets::all(wide - 8); // `wide` was an i32

// after
.margin(Margin::all(-4))
let padding = EdgeInsets::all(wide.saturating_sub(8)); // `wide` is a u32
```

- `u32` now: `EdgeInsets`; the gap of `ColumnStyle`, `RowStyle` and `GridStyle`;
  the bounds of `Constraints` (`with_min_width` and the others); a client
  module's `Container::gap`; `GestureConfig::slop`; `IntrinsicMeasurer::scroll_gutter`; the
  headless driver's `set_keyboard_inset`.
- `LayoutStyle::margin` takes an `EdgeInsets` too, and is no `const fn` any more:
  a `const` layout sets the field.
- A line's width is read with `Paint::line_width` and set with
  `Paint::stroke_width`.
- What was stored or sent is read as before, a negative length as 0.

### Match on errors, not on their text

No public function answers with a `String` for an error any more. Each error says
what its text said, so code that only shows it calls `to_string`. Your own code
returns an `AppError` where it returned a `String`: `?` makes one of every error,
and `.into()` of a text.

`AppError` is no `Error` itself, so `?` does not turn one into a
`Box<dyn Error>`. Let such a function, a `main` for example, return an `AppError`.

| Crate | What | The error now |
|---|---|---|
| core | `app_id::check` | `AppIdError` |
| core | `panic::guarded` | `Panicked`, with the `message` |
| core | `Application::apply_style_file` | `StyleErrors` |
| core | `ComponentTree::edit_component` | `EditError` |
| observe | `SpanContext::try_from` | `NotATraceparent` |
| style | `family::parse_families` | `StyleError` |
| style | `design_tokens::import` | `ImportError` |
| i18n | `Catalogues::parse`, `from_bundles`, `with_file` | `CatalogueErrors`; each of its `errors()` has `locale`, `line` and `message` |
| interop | the functions and handle tables of `runtime`, `fail` | `CallError`, with `code` and `message`; generated code is the same |
| build | `BuildError::Manifest` | has `path` and `cause`; a file that cannot be read is `ManifestUnreadable` |
| build | `styles::style_path`, `style_file`, `theme_source` | `BuildError` |
| build | `AndroidProject::files`, `android::version_code` | `AndroidError` |
| build | `manifest::Version::parse` | `VersionError` |
| linux | `desktop::open_uri::open`, `notifications::notify`, `portal::request`, `tray::Tray::show` | `DesktopError` |
| update | `UpdateError::Io` | holds an `AppError` |
| web | `Font::new`, `subset`, `face`, and the server page's `font` | `FontError` |
| web | `form_pairs`, `from_pairs`, `query_as` | `FormError` |
| web | the reply of every effect | `CapabilityError` |
| data | `Document::read`, the functions of `Migrations::step`, `ImageDecoder::decode`, the work of `Operation::start` | `AppError` |
| data | `OperationState::Failed`, `DocumentError::Format` | hold an `AppError` |
| data | `MigrationError` | its `message` is `error`, an `AppError` |
| sync | `Actuate::apply`, `DeviceModel::from_resources`, `Record::upgrade` | `AppError` |
| sync | `DeviceAgent::reconcile` | `DeviceError`; what the actuator said is in `Refused` |
| sync | `SyncError::Unreachable` | holds an `AppError` |
| server | `Job::run` | `AppError` |
| server | the methods of `DeploymentAdapter` | `DeployError` |
| server | `password::hash` | `PasswordError` |
| server | `serverless::outbound::send` | `SendError` |
| durable | the work of `step`, `transactional_step`, `compensate`, `supervise` and `Operations::start` | `AppError` |
| durable | `WorkflowError::Failed` and `Interrupted`, `StorageError`, `WorkerEvent::Failed` | hold an `AppError` |
| durable | `LocalActorSystem::ask` | `AskError` |
| durable | `follow`, `cancel` | `RemoteError` |

- `IconError`, `DocumentError`, `BuildError` and `DeviceError` are
  `#[non_exhaustive]`: a `match` needs a `_` arm.
- Client logic cannot `unwrap` or `expect` a capability's reply any more. It
  matches on it.
- A few texts are other ones. A manifest's error begins with the file's path, and
  a catalogue's line is told as `pl.ftl:3: …`. A capability that is missing says
  "this capability is not available on this platform" everywhere.
- A workflow step that is replayed answers with its error's text, not its type.

### Rust 1.91

The minimum supported Rust version is 1.91. `rustnative doctor` checks it.

## What the compiler does not say

### Who is let in, and what is kept

- **Pages behind a guard are not kept for offline use** any more, unless their
  route says so after the guard. Before, such a page was kept if its handler and
  its components read nothing personal. Do not say it of what must not be read on
  a shared computer.

  ```rust
  // kept offline, before
  .route("/timetable", get(timetable).signed_in::<User>())
  // kept offline, after
  .route("/timetable", get(timetable).signed_in::<User>().kept_on_device())
  ```

  Middleware that asks who is there counts as a guard. Wrap it in
  `turns_nobody_away` if it turns nobody away, and never wrap a guard.
  **An application that copied the auth kit has its own `current_sessions` and
  needs the wrapper there.** A development run names each such middleware
  ([web/offline.md](web/offline.md)).
- **The state of a page's islands belongs to the person who left it.** When a
  page names somebody else, the tab drops it. An application without the
  framework's sessions or bearer tokens is known by its cookies alone, so there
  a page gone back to begins anew whenever any cookie has changed. Add
  `Sessions`, and set `PRINCIPAL_KEY` where the application knows the person.
- **Live sessions begin afresh once** after the update, as what a mounted server
  sealed before opens no more.
- **Writes that were queued under a bearer token** belong to the words of the
  token's subject. Issue the same person in the same words each time, with no
  time in them. Otherwise a write queued before the update is refused as
  another person's.
- **A Windows application behind a proxy that wants a Windows sign-in** ends each
  request with the proxy's `407`. Windows signs in nowhere by itself any more, and
  there is no way yet to ask for the old answer. For a pinned host, what a proxy
  answers in its place is an error ([data.md](data.md)).
- **A secret that Android cannot open** is an error of `get` ("the secret cannot
  be opened: …") and not `None`: its key is gone, or it came back from a backup
  without it. Treat that as signed out, and store the secret again. On Linux,
  `put` says "saved" only if the keyring made an item.
- **`{:?}` prints no values** of a request, a cookie, a token, a form or a
  configuration, and an error about a URL does not name it. A test or a log that
  compares such text changes.

### Dialogs, commands and shortcuts

- **`Dialog` does not declare its cancel command.** The component that performs
  the command declares it and then hears it, from the button and from Escape.
  Where nobody declares it, both do nothing.
- **Enter confirms a `Dialog`** that is not `destructive`, unless the control
  with the focus answers Enter itself. A component that answered Enter for its
  dialog should not any more.
- **A key that a dialog gives a command** (`bind_shortcut`) counts for the dialog
  on top alone. While that command is disabled the key does nothing, also in the
  page under the dialog.
- **Of several commands with one shortcut** the one declared nearest the focus
  gets the key. Where the focus does not decide between components that declare
  one command, the first on the page answers, also when it gives content it was
  handed as its own output; it came last before. Of several components at one
  place, the outer comes first.
- **A closed menu takes its items' shortcuts with it** if it is closed with
  `Node::hidden`. Leave the closed menu out of the view instead.

### Controls

- **`read_only` holds everywhere** and for every control with a value. On Windows,
  GTK and Android a person could change such a control, and the component heard of
  it. Take the mark away where you relied on that.
- **A `TreeView` shows as selected what its `selected` store holds.** With
  `..Default::default()` in a render, that store is a new one each time, and the
  selection is lost whenever the parent renders:

  ```rust
  // loses the selection
  TreeViewProps { items, ..Default::default() }
  // keeps it: `selected` and `activated` are stores that the component holds
  TreeViewProps { items, selected: self.selected.clone(), activated: self.activated.clone(), ..Default::default() }
  ```
- **A list or tree with nothing selected** selects the focused row with the first
  arrow key, where it went to the second.
- **The buttons of a toolbar and the tabs of a tab list** are one stop of Tab, with
  the arrow keys along them. On Android the buttons of a toolbar stay a stop
  each. On the web, `fx.focus` on a tab bar goes to its chosen tab.
- **A disabled link has no `href`** on the web. It says `aria-disabled` and goes
  nowhere, with script or without.
- **What a parent sets on a child's output lasts** until the parent renders again:
  `context.child::<PayForm>("pay").disabled(self.sending)`. Before, the child's
  next render took it away. Who relied on that renders again and sets something
  else.
- In a table, "NaN" and "inf" are text. An opacity in brackets is rounded to a
  whole percentage, where it was cut.
- `AdaptiveNavigation` shows whole names, and its sidebar is at least 240 wide.

### Focus, keys and text

- **When a render removes the node that has the focus**, its component hears it,
  once: `Composition::Cancelled` if a word was open, then `Event::FocusLost`. If
  the node is shown again before the host took the focus from it, a
  `FocusGained` comes before its next input. A component that counts or toggles
  on `FocusLost` expects these too.
- **Tab** arrives at no component on Android, as on the other hosts, and Windows
  tells nobody of its release. On GTK it leaves a field of several lines, where it
  wrote a tab. A shortcut on Tab works as before.
- **A tab bar on Android** tells `FocusGained` and `FocusLost`, and Tab stops there
  once instead of at each tab.
- **On Android, a key that a shortcut or a dialog took** is taken until it is up:
  no view hears its repeats or its release.
- **On Windows, a field of several lines** gives and takes `\n`, where what was
  typed came with `\r\n`. Drop a replacement of your own. Text that was stored
  with `\r\n` is shown right.

### Windows and the application's end

- **`Event::WindowStateChanged`** comes on Windows and GTK only when the state
  changes. It also came with every change of the size: listen to
  `Event::WindowResized` for that.
- **In a terminal, `Event::WindowResized`** comes only when the size changed, and
  not again after a stop and `fg`. Listen to `Lifecycle::Resuming` for that. After
  `Lifecycle::Terminating` a component hears no more input, unless it keeps its
  window open (`WindowRequests::keep_open`).

### How a page looks

A child is capped at what its parent offers, text gives way in a row that is too
narrow, and a column that scrolls gives way in one that is too low, as on the other
hosts. So a page may look different. Give a container `Overflow::Scroll` where all
of its content is to be reached, and a short text a minimum or a fixed width where
it is to stay whole ([web/layout-mapping.md](web/layout-mapping.md)).

### Texts and pictures

- **A locale's texts may come from its parent** before its plain language: `es-MX`
  reads `es-419`, `pt-AO` reads `pt-PT`, `nb` and `nn` read `no`, `hi-Latn` reads
  `en-IN`. Only an application that has such a catalogue changes
  ([i18n.md](i18n.md), "Fallback").
- **A picture of more than 67,108,864 pixels** (as many as 8192 x 8192) is refused,
  with an error that names its size, where its decoder may have to keep the
  whole picture in memory. Scale such pictures down before you ship or serve them.
  The limit bounds the memory and does not make it small: a small file that
  declares that many pixels still costs several hundred MiB while it is decoded.
  An application that shows strangers' pictures can put a decoder of its own in
  front, and refuse by the `dimensions`.
- **On Linux** the header is read before the picture is decoded, so TGA, PNM, XPM
  and XBM, unusual kinds of TIFF, and some SVGs are refused. The tables are in
  [data.md](data.md), "Images", and in `rustnative_linux`'s crate documentation.

### Tests

- **The headless driver reaches nothing behind an open dialog.** `click`, `toggle`,
  `set_value`, `type_text` and the others answer `NotInteractable`; `press` and
  `tab` panic. Answer the dialog first, or call `focus_window(dialog)`.
- `type_text` answers an error when the field stops taking text on the way.
- `press` acts as the key does: it changes a check box, follows a link, and writes
  into a text field. It panics on a key it does not act on, and names the method
  to call.
- `relaunch_with_deep_link` runs no destructor. Call `flush` before it, or
  `terminate_and_relaunch`.

## By part

What stops code in these parts, and what changes behaviour in a part of its own.

### Components

- `Strings` has the fields `percent`, `sorted_ascending` and `sorted_descending`.
- `TreeViewProps` has the stores `selected` and `activated`. `DataTableProps` has a
  `label`, and `SectionedViewProps` a `label` and `activated`; it is no longer `Eq`.
- `ListSelection::key`, `TreeNav::key`, `GridNav::key` and `DateEntry::key` take
  `rtl`, as `TabsBehaviour::key` does.
- `NavigationStyle`, `AdaptiveNavigation::style_for` and `mark_destructive` are
  gone. `Idioms` and `IDIOMS` are `rustnative_core`'s.
- `TreeSnapshot::next_radio` is `next_in_group`. `environment::keys::ALL` has 15
  names.

The rest: [components.md](components.md), "Migration notes".

### Client modules

A client module is refused where its JavaScript would not do what the Rust does.
The message prints the line to write ([web/client-subset.md](web/client-subset.md)).

- **A `&mut` kept as a value**: in a tuple, an array, an `Option` or a `Vec`, or out
  of an `if`, a `match`, a block or a closure.

  ```rust
  // before
  let pair = (&mut state.one, 1);
  pair.0.n = 5;
  // after
  let one = &mut state.one;
  one.n = 5;
  ```
- **A `Result` taken as a list** (`items.extend(result)`): write `.ok()` or a
  `match`. **`.eq()` and `.ne()` of an iterator**: collect both and compare with `==`.
- `==`, `contains`, `dedup` and `assert_eq!` on a type from outside the module, a
  sort key of an unknown type, and `<` on floats inside another value.
- A pattern that names a variant of an enum from outside the module, `#[cfg]`
  inside it, a block with a label, a `break` that gives an outer loop its value,
  and a second type with a `view` and an `update`.

### The web's runtime

- `live::encode` and `BrowserEncoding` take other arguments, and `event_from_json`
  has a second one.
- `dom::Marks` has `names`, `live`, and one field `notes` in place of `forms` and
  `links`. `Island` has `placed_by`, and `Flow::Grid` the number of columns.
- `client::ServerRender`: write `form::form`, `form::link` and `pending` for
  `note_form`, `note_link` and `note_pending`. `forms`, `links`, `boundaries`,
  `unresolved` and `revision` are not public.
- `IslandKind::Live` and `Wasm` have a field `env`, a `WirePlace`.
  `rustnative_web::client::Traits` is `rustnative_core::wire::WireTraits`.
- The ids of child components' elements are other ones.
- What an island publishes (`fx.publish`) ends with its page. Keep what several
  pages share in `fx.store`.
- `caps()` lists `notify` in Chrome on Android only with `ServerApp::pwa`.

### Live sessions

- `LiveServer::mount` takes who is let in:

  ```rust
  // before: everybody
  mount(app, path)
  // after: people who are signed in
  mount::<User>(app, path, |route| route.signed_in::<User>())
  // after: everybody
  mount::<()>(app, path, |route| route.public())
  ```

  Better still, `.live::<User>("table", &server)` on the page's own route, with
  `LiveProps::here("table", props)` in the page.
- Dropping the last clone of a `LiveClient` ends its connection and its session.
  Keep it for as long as something shows it, as `RemoteView` does.
- `ClientFrame::Hello` has `protocol` and `env`, `ServerFrame::Welcome` has `protocol`,
  and `HostFacts` has `traits` and `focused`. `Tree`, `Dom`, `Acknowledged` and
  `Drain` have `refused`, and `Shortcuts` has `given`. New variants: `Outdated`
  and `Denied`. `WireNode` has `secret`, and `live::Seen` has `carets`: a view of your own
  hands them on with `InputRequests::set_arrived_caret_area`.
- The names of live parts are ASCII letters, digits, `-` and `_`. Any other panics as
  the application is built.
- A client of another make that closes with code 1000 ends its session. A native
  client takes `401` and `403` alone as a final no, and asks again after any other
  answer.
- `LiveServer::drain(to, …)`: write `to` with `ws://` or `wss://`. A live part that
  is mounted with a page stays at its page's address.
- A component in a Live subtree renders in its page's language and direction, and
  hears the browser's traits.

### Sync, MQTT and devices

- `SyncError` has `TooLarge`, for a `413`. `PushReply` has `epoch`, and may answer for
  the first of the writes only: a transport of your own pushes the rest again. A
  pull with a filter may hold a `Change` without a value; treat it as deleted.
- `DeviceAgent::take_reports` is gone. The report stays until it is sent:

  ```rust
  // before
  if let Some(report) = agent.take_reports() {
      send(&report).await?;
  }
  // after
  if let Some(report) = agent.report().cloned() {
      send(&report).await?;
      agent.sent(&report);
  }
  ```
- `Twin::report` answers `Reported::Newest` or `Reported::NoNews`.
- `MqttClient::incoming` is an `mqtt::Incoming` and `LocalBus::incoming` a
  `bus::Incoming`, with the same `recv` and `try_recv`. `publish` returns when the
  message is written; `publish_confirmed` is new and returns when the broker has it.
- `MqttLimits` has `max_connecting_per_address`, and `BrokerLimits`
  `max_anonymous_sessions`. `Packet` has `Unsubscribe` and `UnsubAck`.
- A client that takes less than 4096 bytes a second over 30 s is cut off, whatever
  its keep-alive is. When a client takes over an id and asks for a clean session,
  the older connection ends at once.
- `LocalHub` drops a silent member at its timeout by itself, and publishes the new
  list. Such a member has to `join` again.

### Server and deployment

- A migration that leaves rows without the row they refer to is refused, and a
  `DELETE` in one no longer takes rows of other tables with it. Change those rows in
  the same migration. `diff` refuses a new `NOT NULL` column without a default, and
  `db::Unalterable` has `possible_renames` ([server.md](server.md)).
- `Jobs::run` leaves jobs that are still due in the queue at shutdown.
- `LocalAdapter::promote` to less than 100 percent is refused where no other
  revision can serve the rest (`DeployError::NoOther`).
- A `401` or `403`, and the answer to a sign-in or a sign-out, has
  `Cache-Control: no-store` unless its handler sets one.
- `rustnative deploy export` names no `RUSTNATIVE_RESOURCE_*`, which a release build
  never read. Your copy of the exported files can drop them.
- `rustnative compliance` lists the crates of one platform's build. In
  `privacy-manifest.json`, `resources` is `development_resources`, and `telemetry` is
  an object. In `dependency-inventory.json`, `source` is `crates.io`.

### Durable work

- `LocalEngine::signal` and `WorkflowEngine::signal_raw` answer `Signalled`. A signal
  that no execution can take is `Refused` and not kept, so start the execution first.
- `edge::EdgeRequest` has a `key`, and `edge::answer` returns an `EdgeAnswer` whose
  `headers` must be sent. An `AlarmClock` of your own implements `noted` and `note`.
- `Planned::from` is an `Option<u32>`. `None` says that the store could not read the
  key, and `outcome` says why.
- `supervise` and `spawn_supervised`, and an error boundary, give all restarts back
  after a run that was long enough. `supervise`'s history keeps its last 64 events.

The rest: [durable.md](durable.md).

### Files that programs exchange

What the command line and the server write begins with its `format`: the update
manifest, the bodies of `/_sync/*`, and the package index, which is an object. The
encoders take a table (`FormatTable::new(version, …)`), and a database of the
framework's own tables from before with other columns is refused
([formats.md](formats.md)).

### Linux and Windows

- `desktop::tray::Tray::show` takes a last argument, `refused`, and returns before the
  tray host has taken the icon. Handle it there, or pass `|_| {}` to go without.
- An answer that breaks off is an error on Windows, where the part that came was
  handed on. On Linux a request's own `User-Agent` goes out alone.
- The updater's `Decision` has a new variant, `RolledBack`.

### Backends and interop

- `rustnative-conformance` has new driver methods, each `Unsupported` unless written,
  and new suites: write the methods or name a gap for each suite. `Mutation` has
  `ClickTwice`.
- `RenderCause` has `Child`.
- `ServiceError` has a `kind`. A service of your own whose part of the platform is
  missing answers `ServiceError::unavailable`.
- `rustnative-interop`'s runtime, for who calls it by hand: a `Registration` comes from
  `Deliveries::register`, `Table::insert` takes the instance's `Deliveries`, and
  `deliver` takes nothing more. A host's `off_…` and `free` wait for a callback that
  runs on another thread, so do not hold a lock there that the callback needs.
- `rustnative-file-access` is a new crate, a part of the core. An application changes
  nothing; a list of allowed crates gets one name more.

## Where the rest stands

Each crate's documentation has "Migration" sections at its head, with every change of
that crate. These pages have their own:

| Page | What |
|---|---|
| [cli.md](cli.md) | the command line, packaging, projects |
| [components.md](components.md) | components and markup |
| [styling.md](styling.md) | classes, declarations and themes |
| [packages.md](packages.md) | the feature kits, with a security advisory |
| [server.md](server.md) | databases, middleware |
| [data.md](data.md) | requests, mutations, images |
| [sync.md](sync.md) | sync, Live sessions, MQTT, devices |
| [durable.md](durable.md) | workflows, events, edge |
| [web/client-subset.md](web/client-subset.md), [web/offline.md](web/offline.md) | client modules, offline use |
| [tui.md](tui.md) | the terminal |

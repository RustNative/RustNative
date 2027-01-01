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

`rustnative upgrade --from 0.0` goes through this page with you: it writes the first
change below, names each other place where your project's text shows something that
has changed, with its line and what to do, and lists what no text can show.
`--dry-run` writes nothing ([policy/stability.md](policy/stability.md), "Automated
migration").

## What every application does

### Give the platform the application itself

`run` takes the application and not a borrow of it. The `mut` is most often too
much then. Keep it where something is still set on the application, such as its
theme.

```rust
// before, on every platform
let mut application = Application::new(Root::new(()), Window::new("Notes", size));
HostPlatform::new().with_app_id(APP_ID).run(&mut application)?;

// after
let application = Application::new(Root::new(()), Window::new("Notes", size));
HostPlatform::new().with_app_id(APP_ID)?.run(application)?;
```

The application's id is checked as it is given, so `with_app_id` and
`AppIdentity::new` answer with a `Result`: a `?` more, or the error of an id
that is none.

A project that `rustnative new` made has three such lines in `src/lib.rs`:

```rust
// before
let identity = rustnative_host::AppIdentity::new(APP_ID, APP_NAME);
platform.run(&mut application)?;
rustnative_host::run(&mut application, &identity)?;

// after
let identity = rustnative_host::AppIdentity::new(APP_ID, APP_NAME)?;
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

### An enum that may grow, a trait that is ours

These enums are `#[non_exhaustive]` now, so that a new case breaks nobody. A `match`
in another crate needs a `_` arm, and a `let` on one case an `else`. Making a value is
as before.

| Crate | Enums |
|---|---|
| core | `AccessibleAction`, `AccessibleActionKind`, `AnimationOwner`, `BackEdge`, `Breakpoint`, `Contrast`, `Easing`, `Fill`, `GamepadAxis`, `GamepadButton`, `Gesture`, `GestureConflict`, `HostRole`, `ImageError`, `KeyNames`, `NavigationCommand`, `PermissionState`, `PointerPrecision`, `Posture`, `Priority`, `ReducedMotion`, `Relation`, `RenderCause`, `RouteError`, `RunError`, `SizeClass`, `SupervisionPolicy`, `SurfaceContent`, `SuspendRule`, `WindowMode`, `WindowPresentation`, `inspect::Origin`, `inspect::OverlayMode`, `inspect::TraceKind`, `inspect::compact::Arg`, `inspect::compact::CompactError`, `package::PackageError`, `perf::StartupPhase`, `server_fn::ServerFnError` |
| style | `Keyword`, `Length`, `StyleProperty`, `color::ParsedColor` |
| components | `ButtonVariant`, `ChartKind`, `SectionLayout`, `Tone`, `behaviour::Outcome` |
| markup | `AttrKind`, `Constructor` |
| data | `ConflictPolicy`, `Kind`, `MachineProblem`, `MutationError`, `NoValue`, `Rule`, `SubmitError`, `document::ExternalChange` |
| web | `Strategy`, `capability::PermissionState`, `capability::SocketEvent`, `client::StateError`, `dom::Child`, `mappers::MapperMode`, `mappers::MapperTarget` |
| web-testing | `Error` |
| server | `Body`, `db::DbError`, `deferred::Claim`, `deploy::Target`, `jobs::ScheduleError` |
| sync | `Access`, `ConflictPolicy`, `PullReply`, `SyncError`, `Wrote`, `bus::Refused`, `device::DevicePolicy`, `live::LiveImages` (without the feature `server`), `live::RenderMode` |
| durable | `RemoteState`, `Status`, `WorkerEvent`, `WorkflowError` |
| observe | `Level`, `SpanKind`, `server::Caller` |
| update | `Decision`, `UpdateError` |
| headless | `QueryError` |
| tui | `ColorDepth`, `Signal`, `services::UrlOpener` |
| interop | `idl::Receiver`, `idl::Threading`, `idl::Type`, `runtime::Affinity` |
| conformance | `mutants::Action`, `mutants::Mutation`, `services::Outcome`, `suites::read_only::Value` |
| android | `MapperMode`, `MapperTarget` |
| linux | `DisplayServer`, `MapperMode`, `MapperTarget`, `desktop::notifications::Delivered`, `desktop::open_uri::Opened`, `desktop::single_instance::Claim` |
| windows | `MapperMode`, `MapperTarget`, `update::Launch` |

The others are complete, or are matched in full by every backend, `Node`, `NodeKind`
and `DrawCommand` among them. A new kind of node may therefore break an application
that matches on a node in full, and that is meant: the compiler tells it of the kind.

These traits are sealed. They were for the framework's own types, and nobody else can
implement them any more:

- core: `IntoChildren`, `LocalExecutor`
- data: `FieldValue`
- server: `Handler`; write an `async fn` of extractors, as before
- sync: `Channel`, `Presence`; use `LocalHub`, as before
- sync, with the feature `server`: `live::LiveRoute`; call `live` on a guarded route, as
  before

### An answer that says that there is none

These answered "none" or "no" also when they could not find out. They answer a
`Result` now. Where you call one, handle the error or pass it on with `?`. Where you
implement one, wrap the answer in `Ok`, and give the error where your store or your
system failed, in place of a "no":

| Crate | What | The error |
|---|---|---|
| server | `Policy::allows` | `ServerError`; the request answers it, and its handler does not run |
| server | `ChallengeStore::issue` and `take` | `ServerError` |
| server | `Passkeys::start_registration` and `start_sign_in` | `PasskeyError::Store` |
| server | `DeferredStore::claim` and `settle` | `ServerError`; a write whose claim fails does not run and gets a `503` |
| server | `DeploymentAdapter::status` | `DeployError` |
| server | the function of `Sessions::with_revocation` (`session::Revocation`) | `ServerError`; the request gets a `503`, and the session and its cookie stay |
| durable | the function of `edge::serve` and `edge::answer` (`edge::Authorize`) | `AppError`; the message reaches no actor and gets a `503` |
| sync | `mqtt::Authority::authenticate`, `may_publish` and `may_subscribe` | `AppError`; nobody gets in and nothing goes through, and a session that could not be resumed keeps its filters and messages |
| core | `PrintService::printers`, `SerialService::ports`, `WorkScheduler::is_pending` | `ServiceError`; Android, which lists neither printers nor ports, says so |
| data | `Conditions::network` and `charging` | `ServiceError`; a job that needs it waits, as at a "no" |

```rust
// before
impl Policy<User> for Admins {
    const NAME: &'static str = "admins";
    fn allows(user: &User, _: &RequestContext) -> bool {
        user.admin
    }
}

// after
impl Policy<User> for Admins {
    const NAME: &'static str = "admins";
    fn allows(user: &User, _: &RequestContext) -> Result<bool, ServerError> {
        Ok(user.admin)
    }
}
```

`PasskeyError` is an enum, and `#[non_exhaustive]`. What was `PasskeyError(reason)`
is `PasskeyError::Refused(reason)`. `PasskeyError::Store(error)` says that the store of
the challenges could not be asked: answer that `error`, and not that the passkey is
wrong.

A project that copied the admin kit has a policy of its own in `src/kits/admin.rs`. Let
it return the database's error (`rustnative generate kit admin` shows how), where it
wrote it to the log and said `false`.

### What is not public any more

These were public without a reason. Nothing in the guides, the templates or the
examples used them, and an application should not have to:

- core: `affinity::NotSend`. A test of your own that a type is not `Send` can have the
  three lines itself (`crates/rustnative-core/tests/affinity.rs`).
- web: `client::{Island, IslandKind, Note}`, `ServerRender::register` and `islands`,
  `css::{Container, Display, Flow, Layer, layout_css, node_rules}`, `StyleSheet::add`,
  `Realizer::element` and the field `Marks::notes`. `dom::column_flow` is gone.

These can still be reached, by our own tools and tests and by what a macro writes, but
they are hidden from the documentation and are no promise: they may change in any
release.

- style: `sheet::{parse, Sheet, Item, UtilityItem, TokenDecl}`; `Vocabulary` reads a
  style file
- sync: `mqtt::Packet`
- tui: the modules `decode`, `edit`, `probe` and `term`. A test that sends a signal
  names it `rustnative_tui::Signal`
- web: the modules `css` and `client::rt`, `client::ClientMessage`,
  `dom::{Marks, Realizer}`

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
- **A Live part hands nothing over to its client by itself.** In `Auto` mode the
  root's state went to the client, all of it readable. Now `LiveApp::handoff` says
  what goes, and nothing goes by default, so the client's part takes over without
  the session's state. `Some(state.clone())` is what it was; give only what the
  person may see:

  ```rust
  fn handoff(&self, state: &Value) -> Option<Value> {
      Some(state.clone())
  }
  ```
- **A new Live session starts from no state of the client's.** `LiveApp::root` gets
  `None`, never the client's JSON. State outlives a restart or a deploy only with
  `LiveServer::seal_snapshots`, given the key that every instance shares
  ([sync.md](sync.md)).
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
- **A secret in a locked keyring on Linux** is never `None` now. Where `get` or
  `delete` finds nothing, it asks the person to open the locked keyrings that show
  none of their items, and is an error if one stays locked. The secret may still be
  there: ask again later, and store no new one in its place. Code that ends at any
  error of `get` has to expect this one ([linux.md](linux.md)).
- **The main activity on Android has no task affinity**, and nor has a `launcher`
  of the application's own. Nothing changes for an application without activities
  of its own. One of those that is started with `FLAG_ACTIVITY_NEW_TASK` no longer
  joins the application's task: leave the flag out. With a `launcher`, a link opens
  `RnActivity` in a task beside the launcher's
  ([android/lifecycle.md](android/lifecycle.md)).
- **A deep link on Android has a scheme that the application declared**, as
  [android.md](android.md) always said. An address that another application, or
  your own code, sent to the activity by name arrived whatever its scheme was;
  now it brings no event. Add the scheme to `url-schemes`, or the filter to the
  manifest of a Gradle project of your own.
- **A share on Android is of a type that the application declared**, and so is
  each document in it ([android/lifecycle.md](android/lifecycle.md)). Of a share
  of mixed documents (`*/*`) only those in `share-types` arrive, and text alone
  needs `text/plain` there, or the kind of text that the sender names.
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
- **Enter and Escape are the dialog's on top**, also where it gives them to
  nothing: a page's own command with one of the two keys does not answer under a
  dialog, nor does a button there that has the focus. Under a `destructive` dialog
  Enter ran the page's command before; it confirms there only with the focus on
  the confirming button, also where the page declares that command with Enter. If a page's key is to work in a dialog that
  it shows, put the command's button in the dialog. A component that shows a
  dialog and answers one of the two keys in `Event::KeyDown` hears it with no
  `target` where the focus is outside the dialog, and once for each press.
- **`CommandPaletteProps` has `dismiss`**, the command that Escape invokes: without
  one Escape does nothing while the palette is shown. Enter invokes the first
  command that is found.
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
- **The keyboard is at the current row of a `ListView` or a `TreeView`.** Tab stops
  there alone, and no more at the list and at each row; an arrow key takes the
  focus along, so its component hears `FocusLost` and `FocusGained`.
- **Enter and Space in a `ListView` or a `TreeView`** are a click on that row. On an
  item of a tree with children, Enter opens or closes it, and no longer writes
  `activated`. Before, Enter was answered twice: for the item the arrows had
  reached, and for the row that was clicked last. A list of your own whose rows
  are buttons has the same fault if it answers Enter in `KeyDown` too
  ([components.md](components.md), "The keyboard in a list and a tree").
- **The buttons of a toolbar and the tabs of a tab list** are one stop of Tab, with
  the arrow keys along them. On Android the buttons of a toolbar stay a stop
  each. On the web, `fx.focus` on a tab bar goes to its chosen tab.
- **A disabled link has no `href`** on the web. It says `aria-disabled` and goes
  nowhere, with script or without.
- **What a parent sets on a child's output lasts** until the parent renders again:
  `context.child::<PayForm>("pay").disabled(self.sending)`. Before, the child's
  next render took it away. Who relied on that renders again and sets something
  else. Mind that `disabled(false)` lasts as well: on a child whose root is a button
  that disables itself once it was pressed, it enables that button again
  ([invalidation.md](invalidation.md), "What a parent sets on a child").
- **A child's output that a component keeps in its state goes back** to what it was
  as soon as that component renders. Before, it did so when the page around it
  rendered, and was right until then:

  ```rust
  // the card copies the form that it is given first, and shows the copy
  context.child_with_props("card", vec![form], |props| Card { shown: props.clone(), props })
  // the card shows what is in its props: the form as it is now
  context.child_with_props("card", vec![form], |props| Card { props })
  ```

  In such a copy a field loses what is typed. Keep in state what decides the content,
  not the content
  ([invalidation.md](invalidation.md), "Content that gets there by another way than
  props").
- **A child that is asked for before its parent provides a value** reads what the
  parent provided the last time, and then the new one. Before, it read the default of
  the key first, or what is provided further up. Opened in the same render as the
  value changes, it has the old one in its first render, and keeps what it took from
  that. Provide first where that matters ([invalidation.md](invalidation.md), "A
  value that is provided after the asking").
- In a table, "NaN" and "inf" are text. An opacity in brackets is rounded to a
  whole percentage, where it was cut.
- `AdaptiveNavigation` shows whole names, and its sidebar is at least 240 wide.

### Focus, keys and text

- **`Event::KeyDown` has `repeated`**: whether the key is held down. Name it, or write
  `..`, in a pattern, build one with `Event::key_down`, and let a component that sends
  or deletes on a key answer the first press alone. `RecordedEvent::KeyDown` and
  `WireEvent::KeyDown` have it too; on the wire it may be left out, and is then `false`.
- **An Enter or a Space that is held down** presses a button, and runs a command, once
  ([components.md](components.md) names the hosts where it does not yet). A command
  that is to go on while it is held needs another key.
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
- **A button or another control that is not `focusable`** is no stop of Tab on
  Android any more, as on the other hosts. `AccessibilityInfo::new` starts as not
  focusable: add `.focusable(true)` where a keyboard is to reach it.
- **On Android, a key that a shortcut or a dialog took** is taken until it is up:
  no view hears its repeats or its release.
- **On Windows, a field of several lines** gives and takes `\n`, where what was
  typed came with `\r\n`. Drop a replacement of your own. Text that was stored
  with `\r\n` is shown right.
- **A key pressed while a list, a calendar or a menu is open** is that one's alone.
  On Windows it ran commands and dialogs' keys as well, and the component heard it;
  on GTK the component heard its release. Listen to what was chosen
  (`Event::SelectionChanged`, `Event::DateChanged`).
- **On Windows, a text field** takes typed and pasted text of any length. It took
  some 30,000 characters and dropped the rest without a word. Give an answer that
  must be short a limit in your own check. (On GTK a field of one line holds no
  more than 65,534 bytes, also of what the application sets: longer text needs a
  field of several lines.)
- **On GTK a button, check box or radio button that takes no focus** is no stop of
  Tab any more, and a click leaves the keyboard where it is. `AccessibilityInfo::new`
  makes one that takes none: a button named that way needs `.focusable(true)`, as on
  every other host.

### Windows and the application's end

- **`Event::WindowStateChanged`** comes on Windows and GTK only when the state
  changes. It also came with every change of the size: listen to
  `Event::WindowResized` for that.
- **In a terminal, `Event::WindowResized`** comes only when the size changed, and
  not again after a stop and `fg`. Listen to `Lifecycle::Resuming` for that. After
  `Lifecycle::Terminating` a component hears no more input, unless it keeps its
  window open (`WindowRequests::keep_open`).
- **A component that panics as it hears `Lifecycle::Terminating`**, on Windows and
  GTK, no longer unwinds `run`, `with_external` or `embed`: they return
  `Error::ComponentPanicked`, or what had failed before. After a `close` of your
  own, `close` says so, and `error` (Windows) or `take_error` (GTK).

- **A `HostExecutor` ends with its tree.** `Scheduler::with_host` is for one tree:
  as that is dropped, what still waits on the executor is dropped too, and it takes
  no more work. Give each tree one of its own, and put work that is to outlive the
  window on an executor with threads (`TokioExecutor::shared()`). An executor of
  your own that drops an aborted task only when it is driven overrides
  `Executor::tree_dropped`.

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
- **A photo is shown upright** on Windows and Linux, by the orientation its camera
  wrote into it, as a browser does. It lay on its side, or was mirrored. Drop a
  turning of your own; the width and the height that `dimensions` tells may have
  changed places.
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
- `TextFieldProps` has `masked`.
- The rows of `ListView` and `TreeView` are the stops of Tab, `list` and `tree` are
  not: a test gives the focus to a row.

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
- **Code that did something else in the browser, and said nothing.** It is refused
  now. Look at what such a page did until now, and at what it stored:

  | Before | Write |
  |---|---|
  | `text.contains(\|c: char\| c.is_ascii_digit())` found nothing | `text.chars().any(\|c\| c.is_ascii_digit())` |
  | `split`, `replace`, `starts_with` and `ends_with` of a closure, a function or an array found nothing | a text, once for each: `text.replace(';', ",").split(',')` |
  | `list.drain(..2)` took everything | `remove`, `truncate`, `retain`, or `drain(..)` for all |
  | `collect::<HashSet<_>>()` and `BTreeMap` gave a list with duplicates | a `Vec`, then `sort()` and `dedup()` |
  | `for c in 'a'..='e'` ran once or never | `for c in "abcde".chars()` |
  | `a.max(b)` of two vectors gave the greatest element of `a` | `if a < b { b } else { a }` |
  | `sum::<Option<i32>>()` gave a number | add in a loop, and say what a `None` does; `values.iter().flatten()` leaves it out |
  | `with_state_style(ControlState::Normal, style)` set nothing | `with_style(style)` |
  | `let bytes: Vec<u8> = text.into()` stayed a text, `u8::try_from('a')` was an `Err` | build the value; `u32::from(flag)` and the like work |

- **A value whose type the module does not show**, often one from outside it, needs
  its type first: `let last: u32 = page.last;`. That is so at the end of a range, in
  `extend`, `chain`, `zip`, `flat_map` and `for`, and with `{:>8}` or `{:.2}`.
  `collect`, `sum`, `product` and `Default::default()` need theirs written:
  `sum::<u32>()`.
- **A value that is written as text before a line says its type**, or compared with a
  float in a pattern, needs the type where the variable is made: `|x: f32|`, or
  `let mut last: Option<f32> = None;`. Only an `f32` came out wrong before, so this
  also refuses code that worked with integers and texts.
- The function of a `sort_by_key` or `sort_by` changes nothing outside itself and
  prints nothing: not through a method, a second name, or a `&mut` it hands to
  another function. Use `sort_by_cached_key`, or record outside the sort.
  **This also refuses code that worked**: a function that is a parameter (also
  an `impl Fn`, a `Box<dyn Fn>` or a `fn`), that a call returns, or that comes
  out of an `Option`, a tuple or a list. Write the closure in the sort, or name a
  function of the module; to choose between several, hand in a value and `match`
  it inside the closure. A method of the module's own that has the name of a
  built-in one (`position`, `map`) is held to what both do, unless it is called
  on `self` or on a variable: give it another name where that is refused.
- **An `impl` of a trait inside the module** is refused, except of `Default`,
  `ServerFn`, `ApiSchema` and a trait the module declares. A `Clone` or
  `PartialEq` that `use` had given another name was passed over before, and the
  page copied and compared field by field. **This also refuses code that
  worked**: move an `impl` that only the server uses outside the module. A
  method that a trait of the module has too cannot be called: write it in an
  `impl` of the type, under another name. Derive `Clone`, `Copy` and `PartialEq`
  by these names, and give a type's own `default()` beside its `Default` another.
  A macro called among the items of the module (`own!();`) is refused too, and a
  value of a module's type given where a `String` is taken.
- **`String::from_str` inside a client module** is refused. The browser had a plain
  text where Rust has a `Result`, so a `match` on it ended in a TypeError. Write
  `String::from(text)`, and `Ok(String::from(text))` where a `Result` is needed.
- **`into_iter()` of a `&mut` inside a client module** gives each item as a `&mut`,
  as in Rust and as `iter_mut()` does: a write to a `Copy` structure could be
  lost before. **This also refuses code that worked**, where such an item is kept
  (`let some: Vec<_> = list.into_iter().filter(..).collect();`, `Some(item)`, a
  tuple), handed to a function value that takes a `&T`
  (`list.into_iter().map(|item| f(item))`), or looked for with `max()` or `min()`.
  Write `list.iter()` where the items are only read, or `f(&*item)`.
- A constant whose computation goes beyond 2^53 - 1 at any step: write the number if
  it is not beyond that itself. Otherwise count in a larger unit, or compute it on
  the server.
- **Some pages show something else without a change**, as the browser does now what
  Rust does. `list.contains(&x)` was always true for a variable named `x`, and
  `self.n += self.bump()` lost what `bump` added. An `f32` prints `0.1`, not
  `0.10000000149011612`. The whole list is in "Migration notes" of
  [web/client-subset.md](web/client-subset.md).

### The web's runtime

- `live::encode` and `BrowserEncoding` take other arguments, and `event_from_json`
  has a second one.
- `client::ServerRender`: write `form::form`, `form::link` and `pending` for
  `note_form`, `note_link` and `note_pending`. `forms`, `links`, `boundaries`,
  `unresolved` and `revision` are not public.
- `rustnative_web::client::Traits` is `rustnative_core::wire::WireTraits`.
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
- The frames have other fields, for code that builds or matches them:
  - `ClientFrame::Hello` has `protocol`, `env`, `secret` and `sealed`, and no
    `snapshot`. `HostFacts` has `traits` and `focused`.
  - `ServerFrame::Welcome` has `protocol` and `secret`. `Tree` and `Dom` have `sealed`,
    and `Drain` has it in place of `snapshot`. Those three and `Acknowledged` have
    `refused`, and `Shortcuts` has `given`.
  - New variants: `ServerFrame::Acknowledged`, `Caret`, `Focus`, `Outdated` and `Denied`, and
    `WireEvent::Composition`.
  - `WireNode` has `secret` and `read_only`. `live::Seen` has `carets`: a view of your own
    hands them on with `InputRequests::set_arrived_caret_area`. And it has `focus`, where the session
    wants the keyboard: pass it on with `InputRequests::focus_arrived` when its number
    changes.
- The names of live parts are ASCII letters, digits, `-` and `_`. Any other panics as
  the application is built.
- `LiveServer::sessions` counts a session whose client has left until what a person
  had begun there is done, for the grace period at most. Do you wait for 0, in a test
  or before a process ends? It may take that long now.
- A client of another make that closes with code 1000 ends its session. A native
  client takes `401` and `403` alone as a final no, and asks again after any other
  answer.
- `LiveServer::drain(to, …)` gives a `Result`, and goes only to an address that the
  server was given: `live.instances(["wss://live-2.example.com"])?` at the start, then
  `live.drain("wss://live-2.example.com", pause)?`. An empty `to` always works. Write
  an address with `ws://` or `wss://`. An application that
  shuts down after it waits until each client has heard where to go, for
  `Security::shutdown_grace` at most. With a listener of your own, keep the process
  until `sessions()` is 0, which counts these too, for a minute at most: stopped
  sooner, it can lose a session's state ([sync.md](sync.md), "Deployment draining").
- **Does a page of yours go to another address when its server drains?** It does not
  any more: a page stays at its own scheme, host and port, and takes only the path from
  `to`. No server of ours let a page of another address in. At another path its session
  begins anew: only pages that come back to the same address keep theirs through a
  deploy. Move them with the load balancer in front of them, and drain with an empty `to`.
- `LiveClient::connect` and `connect_as` give a `Result`. To a server on another
  machine write `wss://` and give the stream, or say that plain text is meant:

  ```rust
  // before
  let client = LiveClient::connect_as("ws://live.example.com", who);
  // after
  let client = LiveConnect::to("wss://live.example.com")
      .over(encrypted) // connects to a host and a port, with your TLS
      .signed_in(who)
      .connect()?;
  ```

  `ws://` sent the session's secret and the person's cookie unencrypted, and
  `wss://` never connected. `LiveClient::failed()` says when a client gave up later.
- **Do you drain to another address?** Name it when you make the client:
  `.instances(["wss://live-2.example.com"])`. Otherwise a native client goes there as
  somebody new, without its session and without saying who the person is.
- A component in a Live subtree renders in its page's language and direction, and
  hears the browser's traits.

### Sync, MQTT and devices

- `Push` and `Pull` have `epoch`: a transport of your own sends the one it is given, and
  code that builds them writes 0 for "none yet". `SyncReport` has `skewed`.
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
- `MqttClient::connect` with a login gives `MqttError::PlainText` for a broker on
  another machine. Use `MqttClient::over` with a TLS stream, or set
  `MqttClientOptions::allow_plain_http`, which is a new field.
- `server_fn::call`, `fetch_component`, `HttpSync::new`, and `follow` and `cancel`
  of `rustnative-durable` give an error when they have headers for another machine
  by plain `http`, and send nothing. Use `https`, or say that it is meant:

  ```rust
  let who = CallerHeaders::from(&[("Authorization", token)]).allow_plain_http();
  call::<ListNotes>(&*http, "http://10.0.0.7:8080", &(), who).await?;
  ```

  What you pass today still compiles, but for an empty `vec![]` with no type: that
  is `Vec::<(String, String)>::new()` or `&[]`. `ClientConfig` has a new field for
  the same, `allow_plain_http`: end a literal with `..ClientConfig::default()`.
- `MqttLimits` has `max_connecting_per_address` and `min_send_rate`, and
  `BrokerLimits` `max_anonymous_sessions`. `Packet` has `Unsubscribe` and `UnsubAck`.
- **A client that takes less than `MqttLimits::min_send_rate`**, 4096 bytes a second
  by default, over 30 s in which a write waits for it, is cut off, whatever its
  keep-alive is. A quiet one is not. Do you send large messages to devices on slow
  lines? Set it well below the speed of the slowest line. Otherwise such a device is
  cut off in each connection and never gets the message ([sync.md](sync.md)). `0`
  still cuts off a client that takes nothing at all.
- When a client takes over an id and asks for a clean session, the older
  connection ends at once.
- `LocalHub` drops a silent member at its timeout by itself, and publishes the new
  list. Such a member has to `join` again.

### Server and deployment

- A migration that leaves rows without the row they refer to is refused, and a
  `DELETE` in one no longer takes rows of other tables with it. Change those rows in
  the same migration. `diff` refuses a new `NOT NULL` column without a default, and
  `db::Unalterable` has `possible_renames` ([server.md](server.md)).
- **`Db::run` and `Db::get` only read.** A write through them compiles, and SQLite
  refuses it when it runs. Write through `Db::write` or `Db::transaction`
  ([server.md](server.md), "Migration notes").
- Code that names `rusqlite` types beside the framework's needs `rusqlite` 0.41: they
  are in the work given to `Db` and to a workflow's `transactional_step`, in what a
  `query!` runs on, and in `Migrations::apply`. Cargo takes one version of SQLite in
  a build, so an older `rusqlite` beside it does not resolve. `db::rusqlite` is the
  framework's own, with no version for you to keep.
- `push::encrypt_with` takes the `SecretKey` of `p256` 0.14.
- `Jobs::run` leaves jobs that are still due in the queue at shutdown.
- `LocalAdapter::promote` to less than 100 percent is refused where no other
  revision can serve the rest (`DeployError::NoOther`).
- **Do your revisions run on other machines than the proxy, as in a network of
  containers?** `LocalAdapter::deploy` and `rustnative deploy local add` refuse them
  (`DeployError::PlainText`), as visitors' cookies go there unencrypted. For a
  network that you trust start with `rustnative deploy local start
  --allow-plain-http`, or call `allow_plain_http()` on the `TrafficSplitter` or the
  `LocalAdapter`.
- A `401` or `403`, and the answer to a sign-in or a sign-out, has
  `Cache-Control: no-store` unless its handler sets one.
- **Does a handler of yours set a status, a cookie or a header on a page, or on an
  error?** It was dropped, and nothing said so: `(StatusCode::FORBIDDEN, page)` was
  sent as `200`, and a content policy of yours gave way to the framework's. It is
  sent now. Look at each such handler: a policy that never took effect does now, and
  a page without the nonce in it loses its styles and scripts ([server.md](server.md),
  "What a handler sets on a page"). A page still says its own `Cache-Control`,
  `Content-Type` and `Content-Length`, and an error with a `Cache-Control: public` is
  sent with `no-store`.
  - Did you set it in `ServerApp::after` because it was lost? That works as before.
    Take it out of one of the two places: a cookie or a header that both `append` is
    sent twice, and a page is held to both of two policies.
  - Did you render such an answer without a page, to have its status? A page will do.
- `rustnative deploy export` names no `RUSTNATIVE_RESOURCE_*`, which a release build
  never read. Your copy of the exported files can drop them.
- `rustnative compliance` lists the crates of one platform's build. In
  `privacy-manifest.json`, `resources` is `development_resources`, and `telemetry` is
  an object. In `dependency-inventory.json`, `source` is `crates.io`.

### Stored data

- `Planned::from`, in what `Migrations::dry_run` answers, is an `Option<u32>`. `None`
  says that the store could not read the key, and `outcome` says why.

The rest: [data.md](data.md), and `rustnative_data`'s crate documentation.

- **A `SyncedCollection`'s snapshot says whose it is.** `restore` answers
  `SyncError::NoOwner` for one that does not, as each from before, and your
  application starts empty until you act. If people sign in: call
  `set_owner(…)` before `restore`, keep a file for each of them, and give an old
  file to `restore_unowned` once you know whose it is. If nobody does: call
  `restore_unowned` where you called `restore`, for good. Do not write a new snapshot over
  an old one that was refused: what was not sent yet is only there.
  `SyncError::AnotherOwner` is new too ([sync.md](sync.md), "Whose copy it is").

### Durable work

- `LocalEngine::signal` and `WorkflowEngine::signal_raw` answer `Signalled`. A signal
  that no execution can take is `Refused` and not kept, so start the execution first.
- `edge::EdgeRequest` has a `key`, and `edge::answer` returns an `EdgeAnswer` whose
  `headers` must be sent. An `AlarmClock` of your own implements `noted` and `note`.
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
- **On Windows, a cookie that an answer sets** is no longer sent with the request
  its redirect leads to. So a sign-in that answered 303 with a cookie ended on the
  signed-in page there, and on no other host. Send such a
  request with `Redirects::Stop`, keep the cookie of its answer, and put it on the
  request that `HttpRequest::redirected` makes of the two. A `Cookie` you set goes
  along on the same origin and stays behind on another, as before.

### An application that updates itself

A version is a `Version`, and only a manifest that an installation has checked can be
staged ([deploy/update-rules.md](deploy/update-rules.md)).

```rust
// before
let updater = Updater::new(root, APP_ID, PUBLIC_KEY, "1.2.0")?;
if let Decision::Update(manifest) = updater.check(&published)? {
    updater.stage(&manifest, &package)?; // `package`: all of its bytes
    updater.activate(&manifest.version)?;
}
update::mark_interactive(&root, "1.2.0")?;

// after
let updater = Updater::new(root, APP_ID, &[TrustedKey::new(PUBLIC_KEY)?], "1.2.0")?;
if let Decision::Update(manifest) = updater.check(&published)? {
    updater.stage(&manifest, download)?; // `download`: anything to read them from
    updater.activate(&manifest.version)?;
}
update::mark_interactive(&root, &"1.2.0".parse()?)?;
```

- `Installation::current` gives a `&Version`, and `Installation::model_directory` a
  `Result`. `UpdateManifest::open` is gone: `check` opens one. So is `newer`: compare
  with `Version::precedence`.
- `update::activate`, the function, takes a `&Version` as `mark_interactive` does.
- `UpdateManifest` has `size`, and its `version` is a `Version`. Publish each manifest
  again: one of an older format is refused.
- `Decision::Update` holds a `Box<VerifiedManifest>`, and `Decision` has `RolledBack`.
- `UpdateError` has `BadVersion`, `WrongSize` and `Downgrade`, and `Io` holds an
  `AppError`. A `match` without a `_` needs them.
- On Android `AndroidUpdater::stage_model` and `install` take the same two arguments,
  and `from_play` answers a `Result`: not to know is not "no".
- `rustnative_core::package::version_matches` answers a `Result`, and `PackageError`
  has `Unreadable`: a range that cannot be read matches nothing.

### Backends and interop

- `rustnative-conformance` has new driver methods, each `Unsupported` unless written,
  and new suites: write the methods or name a gap for each suite. `Mutation` has
  `ClickTwice` and `EnterClicksTwice`.
- `InputRequest` has `Focus`: a component asks for the keyboard at a node of its own.
  A backend without it leaves the keyboard of a `ListView` and a `TreeView` where it
  was, so write it (`InputRequests::focus`, and the notes in `rustnative_core`'s crate
  documentation).
- `RenderCause` has `Child`.
- `ServiceError` has a `kind`. A service of your own whose part of the platform is
  missing answers `ServiceError::unavailable`.
- `rustnative-interop`'s runtime, for who calls it by hand: a `Registration` comes from
  `Deliveries::register`, `Table::insert` takes the instance's `Deliveries`, and
  `deliver` takes nothing more. A host's `off_…` and `free` wait for a callback that
  runs on another thread, so do not hold a lock there that the callback needs.
- `rustnative-file-access` is a new crate, a part of the core. An application changes
  nothing; a list of allowed crates gets one name more.
- **An application on Android 8.0 or 8.1 gets an error for an `http://` address**,
  as it does on Android 9 and newer: `Cleartext HTTP traffic to example.com not
  permitted`. It was sent in the clear there. Serve over HTTPS
  ([android.md](android.md#services)).
- **A debuggable Android build whose profile turns `debug-assertions` off answers
  `rustnative inspect --android` no more**, and says so in its log: a build
  without them leaves the inspector out. Turn them on, or enable the feature
  `inspect-in-release` of `rustnative-core`. `rustnative run android --inspect`
  works as before, with `opt-level` raised too. An application that calls
  `Application::enable_inspection` itself keeps its inspector, and hands on the
  endpoint itself ([inspection.md](inspection.md)).
- **`inspect::request` refuses an endpoint that is not on a loopback address**
  (`InvalidInput`), where it sent the token unencrypted. Forward the port over
  SSH ([inspection.md](inspection.md)).

## Where the rest stands

Where a crate has notes of its own, they are in its documentation under "Migration",
at the head of the crate or of the module they are about. These pages have their own:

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

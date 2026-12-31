# The developer loop

`PLAN.md` Milestone 43. The time budgets live in `budgets/windows.toml`:
`dev_loop_restart_ms` and `first_run_s`.

## First run

Three commands take you from nothing to a running application:

```sh
rustnative new my-app --syntax markup   # or --syntax builder
cd my-app
rustnative run windows
```

The budget harness times this sequence: `rustnative bench --build-times`,
key `first_run_s`. It measures from `new` until the application is
interactive. The framework's dependencies are already compiled, so their
first download and build are not counted.

A new project is a library holding the application and its previews
(`src/lib.rs`, with its component in `src/app.rsx` for markup), plus a thin
executable (`src/main.rs`). A change to the application recompiles one
crate.

## `rustnative dev windows`

This command builds the application, runs it, and watches the project. For
each save it does one of two things, and prints which:

- **Only `@theme` token values changed in the style file** (`app.css`, or
  the one `[style] file` names): the new values go to
  the running application, which re-resolves its style. Nothing is rebuilt.
  Tokens are references, so a colour or spacing change reaches the controls
  that exist, in place.
- **Anything else changed** (Rust, `.rsx`, a utility added or removed,
  `Cargo.toml`, `build.rs`, `rustnative.toml`): the application is rebuilt.
  - If the build fails, the running application stays and the errors are
    shown at their `.rs` or `.rsx` position.
  - If the build succeeds, the running application's inspectable state is
    read, and the application is closed the way a person closes it: its
    persisted state is flushed and its window's placement saved.
  - The new build starts, and the state is written back through each
    component's `Component::edit`. You stay where you were.

  - If the new build does not start, nothing is running, and the loop says
    so. The state is kept for the next save that starts.

  The loop prints how long the restart took and how many state fields were
  restored.

`examples/hello-label`'s counter shows the round trip: its count and name
survive a restart. The loop reads and restores state over the inspection
protocol (`docs/inspection.md`), so any component that implements
`Component::inspect` and `Component::edit` keeps its state.

### On another machine

On the machine that runs the application:

```sh
rustnative dev-agent   # listens on 127.0.0.1:7878, and prints its token
```

On the development machine, forward that port over SSH, and use it:

```sh
ssh -N -L 7878:127.0.0.1:7878 user@192.168.1.20
RUSTNATIVE_DEV_TOKEN=<token> rustnative dev windows --remote 127.0.0.1:7878
```

Each build is sent to the agent, which starts it. State is read and restored
in the same way as on one machine: the agent passes the inspection protocol
on, over the same port.

Both machines need the same version of `rustnative`: each end refuses a
message in another format, and says so.

The agent's protocol is not encrypted. Whoever reads the token can run a
program of their own on the agent's machine, so both commands refuse an
address other machines can reach, and SSH protects the way between the two.
The token is read from the environment (`--token-env` names another
variable), because every program on a machine can read its command lines.

The agent runs whatever a holder of its token sends it, so:

- it listens on loopback only;
- it passes connections on to the application it started, and to no other
  port;
- it gives up on a connection that does not say what it wants in ten
  seconds, and serves the others meanwhile;
- it answers a deployment's header before accepting any bytes, so a refused
  deployment sends nothing;
- it writes only into its own folder.

### Development resources

A resource declared in `rustnative.toml` is created under
`target/rustnative-dev/resources` when it does not exist:

```toml
[resources.uploads]
kind = "directory"

[resources.catalogue]
kind = "file"
seed = "fixtures/catalogue.json"
```

The application receives it as `RUSTNATIVE_RESOURCE_<NAME>`, which
`rustnative_core::dev::resource("uploads")` reads. A release build ignores it
(`docs/deploy.md`, "Resources").

### Errors

A development run is started with `RUSTNATIVE_DEV=1`; a release build is never
one, and says nothing meant for its developer, whatever the variable is set to.
In that run, a component panic shows the panic message and where it happened. When the code
was lowered from markup, the position is in the `.rsx` file, found through
the source map the build writes (`rustnative_core::dev`).

### Cookies

Under `rustnative dev` a server's session and forgery cookies are named
`dev-session` and `dev-csrf`, with `dev-` in place of the `__Host-` they have
everywhere else:
Safari keeps no `__Host-` cookie over `http://localhost` or
`http://127.0.0.1`. Outside a development run (`rustnative run web`, or a
release build tried on this machine) Safari over plain `http` therefore signs
nobody in, and every server call is refused with `403`, for want of the forgery
token: use `https` there, or `rustnative dev`. Applications in development on `localhost` share
their cookies, whatever their ports: signing in to one signs you out of
another.

### Tests on save

`rustnative test --watch` runs the tests again on every save in what is
watched, in `tests/`, and in the packages only the tests depend on.

### What is watched

A save under `src/` or `locales/`, or of `Cargo.toml`, `build.rs`,
`rustnative.toml`, or the style file, is seen, in linked folders too. A
second link to the same folder, and a link to a folder it is itself in, are
not followed.

A save of a `Cargo.toml` in any folder above the project is seen too. The
workspace's own is one of them, and it can hold the paths, versions, patches,
and profiles its members use.

The same files are watched in every package the application is built with that
is in a folder of this machine: a dependency with a `path`, a dependency of
such a one, and the `[web] subtrees`. Which they are is asked of Cargo again
after a save of a `Cargo.toml`. A save in one of them is always a rebuild, a
style or a translation too.

A save while a build runs is seen when that build is done.

When the application ends by itself, the loop says so and the next save
starts it again. An application on a phone or behind an agent is looked at
when a save arrives; one here, all the time.

## Previews and the catalogue

An application declares its previews in `previews()`:

```rust
pub fn previews() -> Vec<Preview> {
    vec![Preview::component::<App>("app", ()).with_matrix(PreviewMatrix::full())]
}
```

`PreviewMatrix::full()` covers 48 configurations: both schemes, the default
locale and the pseudo-locale, text scale 1, 1.5, and 2, both directions, and
both contrasts. Widths can be added.

- `rustnative preview` opens the catalogue: the application's own
  executable, run with `RUSTNATIVE_PREVIEW`, showing
  `rustnative_core::preview::Catalogue` on the native backend. A toolbar
  cycles the configuration.
- `rustnative preview --headless` runs `tests/previews.rs`. That test calls
  `rustnative_headless::preview_goldens`, which makes every preview in every
  configuration a golden test.
  - A new preview has no golden until it is blessed with
    `RUSTNATIVE_BLESS=1`; a missing golden fails.
  - A changed preview fails until it is re-blessed with
    `RUSTNATIVE_BLESS=1`.

## `rustnative generate`

```sh
rustnative generate component Profile
rustnative generate screen Settings --route /settings
rustnative generate service Storage
```

Each command writes the item in the project's syntax: markup if the project
has `.rsx` files, builder otherwise. It also writes a headless test, and
registers the item in `src/lib.rs`:

- the module declaration;
- the preview;
- for a screen, the route in `router()`, which the first screen creates.

Nothing that exists is overwritten.

`rustnative generate server-resource` belongs to the server application
model (Milestone 49).

## Editor assistance (`rustnative lsp`)

The language server gives markup the same help whether it is written in a
`.rsx` file or inside `rsx!` in a `.rs` file:

- **Elements and attributes:** completion, hover that names the builder
  method an attribute calls, and go-to-definition to that method in the
  framework's source.
- **Class strings** (`class="…"`, `style="…"`, `classes!`, `styles!`):
  completion of the vocabulary's classes, with variants such as `hover:bg-…`
  kept. Hover lists every property a class sets and the token each value
  references, with that token's value in the project's `app.css`.
- **Diagnostics:** a diagnostic that names a class or an attribute is
  narrowed to the word it names, rather than covering the whole string or
  macro call.
- **Structural editing** (`C56`), for a visual designer built on the markup
  tooling: `rustnative/setAttribute`, `rustnative/insertElement`,
  `rustnative/removeElement`, and `rustnative/moveElement`. Each answers with
  a workspace edit that changes only the element it names. Formatting and
  comments elsewhere are kept.

**What reaches the Rust language server.** In a `.rsx` file the server is
given the lowered Rust, and the proxy moves positions both ways:

- Moved: every position and range in a request, a notification, or an
  answer, including folding ranges, semantic tokens, the arguments of a
  command, and items sent back to be resolved or to ask for their callers.
- Asked differently: a request for the change in semantic tokens is sent as
  one for all of them, and partial results are not asked for.
- Refused with `ContentModified`: a request about a `.rsx` text that does not
  lower at the moment, and, while a `.rsx` file is open, a command whose
  arguments hold a position but name no file.
- Not touched: an item's `data`, and text meant for people, such as a path
  written in a message.

**What the proxy costs.** The first text of a `.rsx` file is lowered whole.
After that, an edit lowers only the top-level items it is in. An item that is
still being typed is read together with the item or items after it, up to one
that ends with its line. While a quote or a comment is open, and after an
element at the top level, the whole file is read again. That, and finding
where the cursor is for a completion, cost time in proportion to the file.

Opening a file does not wait for Cargo. The lowered file is first looked for
in the nearest `target` folder while Cargo is asked where it builds. If that
is somewhere else, the file is closed and opened again there for the Rust
language server. The generated file's first name never reaches the editor:

- Diagnostics reported under it are cleared, and later ones are dropped. The
  server reports again for the file's new name.
- A request about the file that was still waiting is answered
  `ContentModified`, like one overtaken by an edit: editors drop it or ask
  again.

## Toolchains

`rustnative doctor --install` adds the toolchain pieces `rustup` can add that
a command needs, such as `llvm-tools` for `build --pgo`. `--dry-run` prints
the commands without running them. You install the Windows SDK and the MSVC
build tools yourself; `rustnative doctor` says where to get them.

## Owed

- **Device targets:** the loop on a phone or board, board quickstarts, and
  development builds that load the application crate onto a device without
  reinstalling. These are owed with Milestones 35 to 37 and 70 (the iPad,
  through the same pairing as the iPhone). The Windows remote
  loop above is the same protocol those targets will use.
- **Dynamic-library reload** (`--hot`) is not built.
  - Reloading the application crate as a separately loaded library would
    duplicate the framework's process-wide state across the library
    boundary: its node-key interner, its thread-locals, and its type
    identities.
  - It is sound only if the framework itself is built as a shared library
    that the host and the application both link. That is a build
    arrangement the project does not have yet.
  - Restart with preserved state is what `rustnative dev` does instead.
- **Live locale catalogue pushes** arrive with Milestone 46's catalogues.
  Until then, a change to a locale file is a rebuild.

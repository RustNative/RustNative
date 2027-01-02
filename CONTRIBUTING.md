# Contributing

Every contribution is held to the engineering standards in
[`STANDARDS.md`](STANDARDS.md): what each standard requires, why, and what
enforces it, with the checklist reviewers verify against (its section 33).
This page lists the commands to run and the framework's design rules.

## Development checks

The gate is a script in the repository, the same one CI's `lint` job runs
(`tools/gate/`):

```bash
tools/gate/gate.sh lint     # fmt, clippy, ratchets, quarantine, pinned actions, targets
tools/gate/gate.sh notest   # lint, then rustdoc, the MSRV build, cargo-deny
tools/gate/gate.sh          # everything, with the workspace tests
tools/gate/gate.sh deny doc # single steps, by the names the script prints
```

CI's own jobs call it for the steps it has, so a check is written once: `lint`
as a whole, `doc`, `msrv` and `deny` one by one, and `gate-android.sh` the
same way. The `repeated` step fails when a workflow writes one of those
commands out again.

CI runs for each push to master and for each pull request that has no conflict
with master. It does not run for a branch without a pull request: start it
there by hand (Actions, CI, Run workflow).

It runs from Git Bash on Windows and from any Linux shell, prints one line
per step, and keeps each step's full output in `target/gate/`. On Linux the
GTK backend's tests run under `tools/linux-session.sh`, once per display
server in `GATE_LINUX_SESSIONS` (default `xvfb`; `wayland x11 xvfb` is all
of them). `xvfb` and `wayland` start a server of their own, Xvfb and a
headless Weston; `x11` uses your session's X server when there is one, so its
windows and its clipboard are yours. `tools/gate/gate.ps1 <log-name> <cargo
args…>` runs a single cargo command the same way from PowerShell.

The gate's tests need a browser and Node.js, and fail without them. On a
machine that has none, say so: `GATE_WITHOUT=browser` (or `node`, or
`"browser node"`), and the gate names at its end what it did not prove. The
pre-push hook reads it too.

The pre-push hook runs `gate.sh lint` and the tests of every crate the push
changes. Opt in once per clone:

```bash
git config core.hooksPath tools/gate/hooks
```

The toolchain is pinned in `rust-toolchain.toml` and CI uses the same one;
the weekly `latest-stable` job (`nightly.yml`) runs clippy with the newest
stable as the early warning and files a `newest-stable` issue when it
fails. Move the pin by hand, together with the fixes the new release's
lints need. The MSRV is checked by `gate.sh notest` (`cargo +1.91 check
--workspace --all-targets`). The pinned toolchain needs the targets the
tests build, once:

```bash
rustup target add --toolchain 1.99.1 wasm32-unknown-unknown wasm32-wasip1
# and for gate-android.sh:
rustup target add --toolchain 1.99.1 aarch64-linux-android armv7-linux-androideabi x86_64-linux-android i686-linux-android
```

After the lock file has changed, run `cargo fetch --locked` once before you
build with `--offline`: Cargo asks for every package in it, those of other
platforms too (loom is for Linux alone).

In WSL with the repository on a Windows drive (`/mnt/e/...`), set
`CARGO_TARGET_DIR` to a Linux path (for example `~/target/rustnative`)
before `gate.sh`: building on the 9P mount is many times slower, and it
must not share the Windows build's target directory.

### Ratchets and quarantine

- `tools/ratchets/count.py` caps counted patterns (`unsafe`, `allow`,
  `unwrap`, `let _ =` and others) per crate in library code. A count can
  go down (`--update` lowers the limits), never up.
- `tools/ratchets/core-layering.txt` lists the core's references that point
  down its module map; `rustnative-conformance`'s architecture test fails on
  a new one, so the list only shrinks.
- `docs/api/sealing-audit.md` holds a decision for every exhaustive public
  enum and unsealed public trait (`sealing.py`, in CI's `public-api` job).
- `tools/ratchets/string_errors.py` fails when a public signature has text
  or a boxed `dyn Error` as its error. Give it an error type, or a
  `rustnative_core::AppError` where the application's own code fails.
- `tools/ratchets/modes.py` fails when a script loses its executable bit.
- `tools/ratchets/property.py` fails on a property test that the night, which
  runs each by its name with 100 000 cases, cannot name, or that does not
  follow `PROPTEST_CASES`. A `proptest!` block of `#[test]` functions does
  both, with any `proptest_config`. One that takes more than about 20 minutes
  with so many goes into its list `FEWER`, whose tests have 40 000.
- `tools/ratchets/writers.py` fails when a function outside its list calls
  `Db::blocking_writer`, which holds the thread until its turn to write, or
  an `async fn` does.
- `tools/ratchets/quarantine.toml` lists the tests CI skips and the CI jobs
  that do not block, each with an owner, an expiry and a reason.
  `quarantine.py` fails once an entry expires, and when a job is
  `continue-on-error` without an entry. A failing or noisy gate is never
  deleted to unblock master: quarantine it there.
- `quarantine.py --wallclock` caps, per file, the tests that read the wall
  clock (`thread::sleep`, `Instant::now()`, `SystemTime::now()`), counted
  in `tools/ratchets/quarantine.wallclock.txt`. Move a test to an injected
  clock and lower its count.
- `docs/status.toml` lists every claimed target triple; CI's `targets` job
  checks each, and a triple not listed is unsupported. It also records each
  backend's state; `tools/ratchets/claims.py` fails when a test that
  `docs/guarantees.md` or the new-backend checklist names does not exist,
  or when a backend's state, its checklist share, README's "Current status",
  or `BUILD_STATUS.md` disagree with the checklist. Name a test in those
  tables only once it exists, and update the status in the same commit.

What CI's long-running jobs cost, and what to cut first when they cost too
much: `docs/quality/ci-budget.md`. Which limits were chosen by judgment, and when
each is looked at again: `docs/quality/bounds-review.md`.

At the end of every group of changes, before it lands, run the size budgets
of the targets it reaches: the `*_kb` keys of `rustnative bench --target
<target> --check`. They need no quiet machine.

Each backend is verified on its own host:

- `rustnative-windows`: a real Windows session (its `native` module is
  `#[cfg(windows)]`). Native callback, HWND, COM, menu, dialog, and GDI
  changes add or update an executable integration test where practical.
  Visual goldens are kept per machine class (`native::capture`); a missing
  one fails with its capture written beside it, for review.
  CI's job `windows-cross-wine` stands for no part of this: it says that the
  whole workspace compiles, links and passes clippy for windows-gnu, and that
  `rustnative-core`'s own tests pass under Wine but for three of what Wine
  does otherwise and three long ones of its component tree. It runs no test of
  this crate; `test-windows` does.
- `rustnative-linux`: `tools/gate/gate.sh` on Linux (WSL works) runs its
  tests on an Xvfb of their own with a private session bus
  (`tools/linux-session.sh xvfb cargo test -p rustnative-linux -p
  adoption-gtk`); CI runs them on Ubuntu, Fedora, and Arch.
- `rustnative-android`: `tools/gate/gate-android.sh` — clippy for the device
  target, every ABI, the host tests, the MSRV build and rustdoc, then the
  device suite on a phone or emulator (`quick` skips it). It needs the SDK
  and NDK that `tools/android-env.sh` finds.
- `rustnative-web` and `rustnative-server`: the browser tests need Microsoft
  Edge (or Chromium) installed; they run in headless mode. Each starts a
  browser of its own, so on a PC with many cores run them with
  `RUST_TEST_THREADS=4`, as CI does on Windows: with 24 at once, pages do not
  load in time. The client translator's differential tests
  need Node.js. Both skip when the tool is
  missing, unless `RUSTNATIVE_BROWSER_REQUIRED` / `RUSTNATIVE_NODE_REQUIRED`
  is set, as CI and the gate set them: then a missing tool fails the test.
  The tests of WebAssembly subtrees also need the target
  `wasm32-unknown-unknown`, on the same terms; an example that does not
  build always fails them.
- The same holds for the Linux packaging read-back tests
  (`RUSTNATIVE_PACKAGING_REQUIRED`, the space-separated tools that must be
  there, such as `rpm gzip`) and for the GTK backend's session tests
  (`RUSTNATIVE_SESSION_REQUIRED`: the session bus, keyring, test locales and
  private X server). CI's Linux jobs set both for what they install. On
  Windows `RUSTNATIVE_COMPILERS_REQUIRED` does it for MSVC and the .NET
  Framework's C# compiler, which compile the interop bindings.
- What runs in Node.js (above all `rustnative-web`, and the table of formats
  in `rustnative-i18n`) runs with the version CI's runners have as well as
  with a newer one, before a push: `RUSTNATIVE_NODE` names a Node other than the
  one on `PATH`. CI has 24.24.0, and 26 is not the same: two tests that were
  green with 26 failed there.
- The signing tests (`rustnative-cli`, on Windows) make signing keys and
  certificate stores in the profile of whoever runs them, and remove them
  again. So they are ignored, and refuse to run unless
  `RUSTNATIVE_SIGNING_TESTS` is `1`. CI sets it; set it yourself only on a
  machine that is thrown away.
- The tests that write the system's clipboard, in a browser and on GTK, would
  overwrite what you have copied. So they are skipped, and say so, unless
  `RUSTNATIVE_CLIPBOARD_TESTS` is `1`. CI sets it, and `tools/linux-session.sh`
  does where it starts a display server of its own. Those on Windows are
  ignored; run them in a window station of their own.

`cargo test --workspace` on a Linux machine without a display excludes the
GTK backend's own tests (`--exclude rustnative-linux`); run them through
`tools/linux-session.sh` instead.

The Android tests write the clipboard of the device they run on.

## Releasing

Every crate under `crates/` goes to crates.io, all under one version; every
example is `publish = false`. `tools/release/publish.py --check`, part of
`gate.sh lint`, derives the order and reads each crate's package list. The
rules that follow from it:

- A crate on crates.io holds only its own directory. Keep a file the code
  includes inside the crate, and give a new crate copies of `LICENSE-APACHE`
  and `LICENSE-MIT` (and name them in its `include`, if it has one).
- A dev-dependency on a workspace crate that itself needs this one takes a
  `path` and no `version`. Cargo then leaves it out of the published
  manifest; with a version, neither crate could be published first.
- A package leaves out `tests/`, `benches/` and `proptest-regressions/`: a
  new crate takes `exclude.workspace = true`, or lists what it ships in
  `include`.
- Name an included file with one plain literal. The check refuses a form it
  cannot read; code that generates an `include!` is counted in the script's
  `UNREAD`.

CI's `publish-dry-run` job builds the packages on each push to master, on
Linux and Windows, and a release needs both. Neither compiles the Android
backend's device code, or the code for `wasm32` and Apple's systems; for
those only the file lists are checked.

To release:

1. Set the version in every `crates/*/Cargo.toml` and in the root
   `[workspace.dependencies]`, where an `=` stays one (`publish.py --check`
   fails on what was left behind). In `CHANGELOG.md`, move the notes under a
   heading named after the tag (`## v0.1.0`); `STANDARDS.md`, RLS-2, lists
   what they cover. Push. The first release also turns on `semver-checks`
   (`docs/policy/stability.md`).
2. Tag that commit, once it is on master and CI is green on it, `v<version>`
   and push the tag.
   `release.yml` builds the CLI, repeats the publish dry run, and makes the
   GitHub release with those notes.
3. Once that run is green, start `release.yml` by hand on master (Actions,
   Release, Run workflow) with the tag as input, and approve its `crates-io`
   environment. Its `publish-crates` job uploads the crates. Nobody uploads
   from their own machine (RLS-1), and `publish.py --execute` refuses to.

The approval of `crates-io` is the only thing between push rights to this
repository and the crates.io token; the workflow's other checks prevent
mistakes. The environment must exist, with a required reviewer and for the
branch `master` only, before the token is added to it. The workflow stops if
it finds no reviewer or no branch rule.

An upload cannot be undone, only yanked, so the job looks at crates.io
before it sends anything. It stops when a name belongs to somebody else, or
when a crate is already there from another commit. When it stops half-way:

- If nothing in the repository has to change (a network failure, the job's
  time limit), use "Re-run failed jobs" on the same run, and approve it
  again. It keeps the finished dry run, skips the crates that are there and
  goes on. A new run would repeat the dry run while some crates are already
  on crates.io, which nobody has tried. crates.io limits how fast new crates
  may be created, and the job waits, so a first release can take hours.
- If something has to change (the eleventh crate cannot be published as it
  is), release a new version from step 1. Never move the tag: ten crates
  would then come from one commit and the rest from another, and the job
  refuses to continue. Yank the crates of the abandoned version.

## Design rules

- Preserve the core/platform dependency boundary. A platform is named in one
  place, `rustnative-host`; applications, examples, and templates ask for
  capabilities (`ComponentContext::capabilities`) and services, never for a
  platform. A capability realized only through a backend's own type is a
  missing portable contract: add it to `rustnative_core::services` first.
- Share code between backends only through a platform-group crate
  (`docs/conformance/platform-groups.md`); a backend never depends on another
  backend. Never tell two targets apart by `cfg` when they share a compiler
  target — iOS and iPadOS share `target_os = "ios"` and one universal binary,
  so the choice between them is made once at launch and everything downstream
  asks the backend it was handed (`PLAN.md` Milestone 70). The same holds for
  the Windows control sets — WinUI 3, then WinUI 2, then the common controls —
  chosen once at launch and asked of the backend, never of a `cfg`
  (`PLAN.md` Milestone 71). Style a XAML control through its own properties and
  theme resources; never replace its template.
- Keep the two authoring syntaxes equal (`PLAN.md` 2.9). A new node kind or
  `with_*` modifier lands with its builder form, its markup element or
  attribute, and an equivalence case asserting that both produce equal `Node`
  values, with the markup compiled from a `.rsx` file and through `rsx!`.
  Markup may only emit builder calls — no node kind, runtime type, or
  behaviour may exist on one side and not the other.
- Keep the two style spellings equal (`PLAN.md` 2.14). A new style property
  lands with its typed form, its declaration name, its utility spelling or a
  documented note that it has none, an equivalence case asserting both spellings
  resolve to the same value, and each backend's answer for it — realized,
  approximated, or unavailable, given separately for a native control and for
  a box the framework owns. A style a backend cannot realize is a
  diagnostic, never a silent no-op.
- Do not narrow the style vocabulary to what every host shares, and do not
  widen it past what the headless backend can record. A property lands only
  with its headless realization, and properties land by family
  (`docs/styling.md`). A backend may decorate a box the framework owns through
  its host's drawing and composition services; it never captures, redraws, or
  owner-draws a native control to satisfy a style (`PLAN.md` 2.2).
- A style that depends on another node is a typed relationship the core
  resolves by a bounded lookup (`PLAN.md` 2.14, fifth rule), never a selector or
  a matching step. A new variant that would need one is refused, and host
  passthrough stays confined to one host and outside the equivalence suite.
- Keep the markup grammar identical in `.rsx` files and in `rsx!`. The
  `.rsx` compiler only wraps markup in `rsx!`; it never parses or lowers
  markup on its own, and never accepts anything the macro would reject.
- Write documentation in both syntaxes, labelled and side by side, with the
  markup as it appears in a `.rsx` file. Runnable doc examples use `rsx!` for
  the markup side, because `rustdoc` compiles plain Rust. Neither syntax is the
  default, so neither appears alone. The same holds for the style spellings
  wherever an example styles anything.
- Keep unsafe code contained and document the invariant that makes it safe.
- Use component-local keys; platform node IDs are runtime-scoped and opaque.
- Keep async work owned by a task scope and never mutate component state from
  an executor thread.
- Add tests for behavior changes, especially lifecycle and reentrancy cases.
- Changing a format = new version + new fixture; old fixtures are never
  edited. Every format something reads back is in `docs/formats.md`, with
  its version field and fixtures; vendored data is in
  `docs/vendored-data.md`.

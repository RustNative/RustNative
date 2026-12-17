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
```

It runs from Git Bash on Windows and from any Linux shell, prints one line
per step, and keeps each step's full output in `target/gate/`. On Linux the
GTK backend's tests run under `tools/linux-session.sh`, once per display
server in `GATE_LINUX_SESSIONS` (default `xvfb`; WSL can do `wayland x11
xvfb`). `tools/gate/gate.ps1 <log-name> <cargo args…>` runs a single cargo
command the same way from PowerShell.

The pre-push hook runs `gate.sh lint` and the tests of every crate the push
changes. Opt in once per clone:

```bash
git config core.hooksPath tools/gate/hooks
```

The toolchain is pinned in `rust-toolchain.toml` and CI uses the same one;
the weekly `latest-stable` job (`nightly.yml`) runs clippy with the newest
stable as the early warning and files a `newest-stable` issue when it
fails. Move the pin by hand, together with the fixes the new release's
lints need. The MSRV is checked by `gate.sh notest` (`cargo +1.85 check
--workspace --all-targets`). The pinned toolchain needs the targets the
tests build, once:

```bash
rustup target add --toolchain 1.99.1 wasm32-unknown-unknown wasm32-wasip1
# and for gate-android.sh:
rustup target add --toolchain 1.99.1 aarch64-linux-android armv7-linux-androideabi x86_64-linux-android i686-linux-android
```

In WSL with the repository on a Windows drive (`/mnt/e/...`), set
`CARGO_TARGET_DIR` to a Linux path (for example `~/target/rustnative`)
before `gate.sh`: building on the 9P mount is many times slower, and it
must not share the Windows build's target directory.

### Ratchets and quarantine

- `tools/ratchets/count.py` caps counted patterns (`unsafe`, `allow`,
  `unwrap`, `let _ =` and others) per crate in library code. A count can
  go down (`--update` lowers the limits), never up.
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
much: `docs/quality/ci-budget.md`.

Each backend is verified on its own host:

- `rustnative-windows`: a real Windows session (its `native` module is
  `#[cfg(windows)]`). Native callback, HWND, COM, menu, dialog, and GDI
  changes add or update an executable integration test where practical.
  Visual goldens are kept per machine class (`native::capture`); a missing
  one fails with its capture written beside it, for review.
- `rustnative-linux`: `tools/gate/gate.sh` on Linux (WSL works) runs its
  tests in a Linux session, or Xvfb with a private session bus
  (`tools/linux-session.sh xvfb cargo test -p rustnative-linux -p
  adoption-gtk`); CI runs them on Ubuntu, Fedora, and Arch.
- `rustnative-android`: `tools/gate/gate-android.sh` — clippy for the device
  target, every ABI, the host tests, the MSRV build and rustdoc, then the
  device suite on a phone or emulator (`quick` skips it). It needs the SDK
  and NDK that `tools/android-env.sh` finds.
- `rustnative-web` and `rustnative-server`: the browser tests need Microsoft
  Edge (or Chromium) installed; they run in headless mode. The client
  translator's differential tests need Node.js. Both skip when the tool is
  missing, unless `RUSTNATIVE_BROWSER_REQUIRED` / `RUSTNATIVE_NODE_REQUIRED`
  is set, as CI sets them: then a missing tool fails the test.
- The same holds for the Linux packaging read-back tests
  (`RUSTNATIVE_PACKAGING_REQUIRED`, the space-separated tools that must be
  there, such as `rpm gzip`) and for the GTK backend's session tests
  (`RUSTNATIVE_SESSION_REQUIRED`: the session bus, keyring, test locales and
  private X server). CI's Linux jobs set both for what they install.

`cargo test --workspace` on a Linux machine without a display excludes the
GTK backend's own tests (`--exclude rustnative-linux`); run them through
`tools/linux-session.sh` instead.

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
  asks the backend it was handed (`PLAN.md` Milestone 70).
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

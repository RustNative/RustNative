# The `rustnative` command line: what changed

What to change in scripts and projects after an upgrade. `rustnative help`
describes every command; the other pages here describe what each is for.

## Migration notes

**Options that a target does not read**

- An option that the named target does not read is refused, with the targets it
  is for; it used to be taken and to do nothing. Leave it out of a script that
  gives it:

  | Option | Is for |
  |---|---|
  | `build --pgo`, `--cache` | `windows`, `macos`, `linux`, `tui` |
  | `build --mode` | `web`; `--host` only with `--mode serverless` |
  | `build --abi` | `android` |
  | `run --inspect` | `android`, and not with `--release`. Elsewhere start the application with `RUSTNATIVE_INSPECT=1`; a page is inspected through `rn-inspect.js` ([web.md](web.md)) |
  | `dev --remote`, `--token-env` | `windows`, `macos`, `linux`, `tui` |
  | `package --format` | every platform but `web` |
  | `package --notarize` | `macos`, with `--sign` |
  | `package --homebrew` | `tui`, on macOS |
  | `bench --build-times`, `--unpaced-display` | `windows`, `linux` |
  | `bench --low-end` | `windows`, `linux`, `headless`, `tui` |
  | `deploy export --port` | `container`, `compose`, `kubernetes`, `all` |

- `bench --low-end` fails where nothing pins the process to one core: only
  `examples/bench-app` on Windows does it by itself. Run it under `taskset -c
  0`. The report said `low_end` all the same.
- Two options of which one was ignored are refused together: `build --pgo
  --cache`, `preview NAME --headless`, `doctor --install --json`, and
  `--token-env` without `dev --remote` or `inspect --addr`.

**Building for the web**

- `build web --mode client` no longer copies the `[web] subtrees` to
  `_rn/w/{name}.wasm`: a module's address has its hash. The site's program gives
  each one to `Site::wasm_module`, reading it from the folder
  `RUSTNATIVE_WASM_DIR` names, and the export writes it.

**Packaging**

- `RUSTNATIVE_ANDROID_APPLICATION_ID` is refused by a release build
  (`package android`). Set `[android] application-id` in `rustnative.toml`.
- A line break, a tab, or another control character in any text of
  `rustnative.toml` (outside `[web] pwa`) is refused.
- A terminal application's package installs its executable at
  `lib/<name>/<name>`; `bin/<name>` is a script that starts it with `--tui`.
- A Linux package's dependencies are read from its executable. One that is
  not a Linux executable is refused.
- An `app.icon` that is neither a PNG nor an SVG is refused by
  `package linux`. An MSIX version part above 65 535 is refused, as are zip
  archives over 4 GiB or 65 535 files.
- `SOURCE_DATE_EPOCH` has to be a number when it is set.
- `package android` fails when Gradle leaves more than one package.
- `package windows --sign` says when the signature has no time stamp: Windows
  does not install the package once the certificate has expired. `--timestamp
  URL` names the RFC 3161 server that stamps it. No server is asked without it.
- `package windows --sign cert.pfx --password-env NAME` puts the certificate and
  its key among your own for the time of the signing. A command that is killed
  there leaves both, in the certificate store `rustnative-signing-<pid>`; the
  next signing with a password removes the stores of that name whose process is
  gone, with their keys. If the certificate's key was among your own before, and
  Windows uses that one instead of making another, the signing is refused: it
  would have removed your key. A key that cannot be removed was one line of a warning:
  the command now fails at its end, the package being finished, and prints the
  store's name and the PowerShell commands that remove it.
- `package` refuses `--password-env`, `--timestamp`, and `--appinstaller` where no
  MSIX is made: for every platform but `windows`, and with `--format zip`. It
  ignored them. `--sign` is for `windows`, where it names a certificate, and for
  `macos`, where it names an identity in the keychain ([macos.md](macos.md)).

**Checks**

- `rustnative compliance` runs the test files named `accessibility*` and
  fails when one of their tests fails or none ran.
- `rustnative compliance [platform]` lists the crates that build links, no
  longer every crate of the workspace: run it for each platform you ship. In
  `privacy-manifest.json`, `resources` is now `development_resources`, and
  `telemetry` is an object. In `dependency-inventory.json`, `source` is
  `crates.io` for the crates from there, and `registry` for another registry's.
- `rustnative doctor` asks for Windows' own tools on Windows only. Its JSON
  has `required` on every check.
- A budget file starts with `schema = 2`, and `optional` is the reason a key
  may go unmeasured (`optional = "only with --build-times"`), not `true`.
  `rustnative bench --check` fails when nothing was measured.
- `rustnative soak` fails when a scenario finishes no round for more than a
  minute anywhere in the run (a fifth of a run under five minutes, but never
  less than 10 seconds). It failed only one that finished none at all after
  its warm-up.
- `artifact_size_kb` is the size of an application as it ships
  (`examples/reference-app`, or `examples/tui-demo` in the terminal), not of
  the bench harness. Do not compare it with earlier reports.

**Development on another machine**

- `rustnative dev-agent --listen` and `rustnative dev --remote` take loopback
  addresses only. Forward the port over SSH (`docs/developer-loop.md`).
  Update the command on both machines together: the agent now also passes on
  the inspection protocol.
- `--token` is gone from `dev` and `inspect`. Put the token in
  `RUSTNATIVE_DEV_TOKEN` or `RUSTNATIVE_INSPECT_TOKEN`, or in the variable
  `--token-env` names. `rustnative inspect --addr` takes a loopback address.
- `rustnative dev web` answers requests for `localhost`, `127.0.0.1`, and
  `[::1]` only. With a `[web] address` that other machines can reach, it
  prints an address with a token, and answers only visitors who came through
  it.
- `rustnative dev web --once` fails when the build or the server fails.

**The emulators**

- `rustnative serve wagi --env` takes a variable's name and reads its value
  from the environment. Replace `--env KEY=value` with `KEY=value rustnative
  serve wagi --env KEY …`.
- A malformed `--route-fuel` is an error. It was ignored.
- `serve lambda` answers `502` for a reply its host would refuse, and `413`
  for an event over 6 MiB. JSON without a `statusCode` is a `200` with that
  JSON as its body, as API Gateway has it.
- `serve wagi` leaves out request headers with an underscore in their name,
  and `Proxy`. A response cut short is a failed `rn_http` request (status
  0).
- `serve wagi` gives the module `PATH_INFO` and `PATH_TRANSLATED` decoded,
  and `SERVER_NAME` as the host the client named, as WAGI does. A module
  that decoded `PATH_INFO` itself reads `X_RAW_PATH_INFO` now;
  `rustnative-server` and `rustnative-durable` do.
- An edge actor's id is its path segment decoded once, on every host:
  `/actors/a%40b` and `/actors/a@b` are one actor. An id that is empty, is
  not UTF-8, or holds a `/` or a control character is answered `400`.
  `edge::answer` takes the path as it was sent, percent-encoded.
- `serve wagi` refuses a request body over 6 MiB. The limit was
  `--response-kb`.

**Projects and generators**

- Every command that replaces or reverses something takes `--dry-run`, which
  names what it would do and does none of it. It refuses what the command
  itself would refuse before it writes, a folder that is not there included.
  It does not try what only doing it shows: permissions, a full disk, that
  `deploy export --build` or `soak` can build, that the application
  `inspect stop` reaches is recording. (`deploy export`, `deploy local promote` and
  `rollback`, `generate`, `add`, `fmt`, `tokens import`, `i18n`, `bindgen`,
  `inspect stop` and `to-test`, `soak`, `upgrade`, `doctor --install`,
  `db migrate` and `rollback`.)
- `rustnative i18n extract` and `merge` print what a catalogue needs, then
  `wrote <file>`. `extract` printed `added` for each message.
- `rustnative generate` refuses a name that is a Rust keyword (`Type`) or a
  type the generated code uses (`Node`), and a route that does not parse. A
  command that fails writes nothing.
- `rustnative add` checks a package against `[style] targets` in
  `rustnative.toml`, or this machine's platform when there are none. It
  checked for Windows only.
- `rustnative i18n lint` finds more: labels of controls, `format!`,
  constants, accessible names. Translate what it reports, or list it in
  `[i18n] allow`.

**Deployment and updates**

- `rustnative deploy local start` listens on `127.0.0.1`. Pass `--address
  0.0.0.0` to reach it from other machines.
- Its tokens are in `rustnative-deploy` in the user's own directory
  (`$XDG_RUNTIME_DIR`, `%LOCALAPPDATA%`). Restart a running deployment after
  the upgrade.
- `rustnative db rollback` takes `--to` or `--all`. Without either it undid every
  migration ([server.md](server.md)).
- `rustnative deploy export` stops at a description that was edited. Pass
  `--force` to replace it.
- `rustnative update keygen` refuses an `--out` that is there. `update
  manifest` refuses a key file with anything but 64 hexadecimal digits, and
  a `--rollout` over 100.

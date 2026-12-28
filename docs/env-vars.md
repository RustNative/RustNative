# Environment variables the framework reads

Every environment variable a framework library reads at run time, and
whether a release build honours it (`L3-F44`). A release build of an
application must not change behaviour because of a variable a user, a
parent process, or an attacker set, so a variable that only exists for
development is **ignored** in a release build (`cfg(debug_assertions)`
off); the ones a release build **honours** say why.

`crates/rustnative-conformance/tests/env_inventory.rs` checks this page
against the source: every `std::env::var`, `var_os`, and `vars` call in a
library crate's non-test code is in the table, under the file that makes
it, and every row names a variable its file still reads. A name that is not
written at the call (a helper's argument, a lookup in variables read
elsewhere) counts too: every string in that code with the shape of a
variable's name (`TWO_WORDS`), or that is in the table, must be in it for its
file. The core reads its
variables in one place, `crates/rustnative-core/src/env.rs`, which applies
the release rule. Tooling that never ships inside an application (the
`rustnative` CLI, `rustnative-build`, the macro crates, `rustnative-webgen`,
`rustnative-web-testing`, `rustnative-conformance`) and tests are not listed.

Release builds: **honoured** (with why), **ignored** (read in debug builds
only), or **test only** (a test helper compiled into the library).

| Variable | Read by | Release builds | What it does |
|---|---|---|---|
| `RUSTNATIVE_INSPECT` | `rustnative-core/src/env.rs` | ignored, unless the application enables core's `inspect-in-release` feature | Starts the inspection server, on loopback only (`1`, or a loopback address and port). |
| `RUSTNATIVE_FLAGS` | `rustnative-core/src/env.rs` | ignored | Overrides feature flags locally (`key=value,…`). |
| `RUSTNATIVE_PREVIEW` | `rustnative-core/src/env.rs` | ignored | Boots into the preview catalogue (`rustnative preview`). |
| `RUSTNATIVE_DEV` | `rustnative-core/src/env.rs` | ignored | Marks a `rustnative dev` run: panic sites with their `.rsx` position, and a server's session and forgery cookies with `dev-` in place of `__Host-`. |
| `RUSTNATIVE_DEV_BUILD` | `rustnative-core/src/env.rs` | ignored | Which build of a `rustnative dev web` run a server is: its pages say it, and reload when another runs. |
| `RUSTNATIVE_RESOURCE_<NAME>` | `rustnative-core/src/env.rs` | ignored | Substitutes a development resource `rustnative dev` provisioned. |
| `RUSTNATIVE_I18N_SHOW_KEYS` | `rustnative-core/src/env.rs` | ignored | Shows each message's key instead of its text. |
| `RUSTNATIVE_STARTUP_TRACE` | `rustnative-core/src/env.rs` | ignored | Prints the startup phases to standard error. |
| `XDG_RUNTIME_DIR` | `rustnative-core/src/env.rs` | honoured: the platform's per-user runtime directory | Where private files (the inspector's endpoint) live on Linux. |
| `XDG_CACHE_HOME` | `rustnative-core/src/env.rs` | honoured: the platform's per-user cache directory | The fallback for private files on Linux. |
| `XDG_STATE_HOME` | `rustnative-core/src/env.rs`, `rustnative-linux/src/services/state_store.rs`, `rustnative-tui/src/services.rs` | honoured: the platform's per-user state directory | Where crash reports and persisted state live on Linux. |
| `HOME` | `rustnative-core/src/env.rs`, `rustnative-linux/src/services/state_store.rs`, `rustnative-tui/src/services.rs` | honoured: the platform's home directory | The fallback base for the directories above; written as `~` in the error log. |
| `USERPROFILE` | `rustnative-core/src/env.rs` | honoured: Windows' home directory | Written as `~` in the error log. |
| `TMPDIR` | `rustnative-core/src/env.rs` | honoured: macOS's per-user temporary directory | Where private files live on macOS. |
| `LOCALAPPDATA` | `rustnative-core/src/env.rs`, `rustnative-windows/src/services/state_store.rs`, `rustnative-windows/src/isolated.rs`, `rustnative-tui/src/services.rs` | honoured: Windows' per-user local data directory | Where private files, crash reports, and persisted state live on Windows, and where an isolated worker's leftover container folders are looked for. |
| `SystemRoot` | `rustnative-windows/src/isolated.rs` | honoured: Windows' own folder | The folder an isolated worker starts in. |
| `RUSTNATIVE_EXIT_AT` | `rustnative-core/src/env.rs` | ignored, unless the build was compiled with `--cfg rustnative_scripted_startup`, as `rustnative build --pgo` compiles the instrumented build it runs and not the one it leaves to ship | `interactive` ends the run once the application is interactive (Windows and GTK). |
| `RUSTNATIVE_LINUX_EXIT_SECONDS` | `rustnative-linux/src/gtk/session_end.rs` | honoured: how long this application may take to end | Seconds (from 1, 30 by default) from a signal that ends the run until the process is ended whatever it is doing. |
| `RUSTNATIVE_UPDATE_ROOT` | `rustnative-windows/src/update.rs` | honoured: set by the launcher for the version it starts | Read by the application, not the framework (the example of `mark_interactive`): where its versions are installed. |
| `RUSTNATIVE_VERSION` | `rustnative-windows/src/update.rs` | honoured: set by the launcher for the version it starts | Read by the application, as above: the version that runs. |
| `RUSTNATIVE_TARGET` | `rustnative-host/src/lib.rs` | ignored (`wants_terminal` reads it in debug builds only) | `tui` runs the terminal backend. |
| `RUSTNATIVE_BLESS` | `rustnative-headless/src/golden.rs` | test only | `1` rewrites golden files instead of comparing. |
| `SNAP` | `rustnative-linux/src/desktop/portal.rs` | honoured: the platform says the application is confined | Uses the desktop portal inside a snap. |
| `XDG_CURRENT_DESKTOP` | `rustnative-linux/src/services/permissions.rs`, `rustnative-linux/src/desktop/session.rs` | honoured: the platform's desktop name | Chooses how to ask for permissions and which desktop integration applies. |
| `XDG_SESSION_DESKTOP` | `rustnative-linux/src/desktop/session.rs` | honoured: the platform's session name | Desktop detection. |
| `DESKTOP_SESSION` | `rustnative-linux/src/desktop/session.rs` | honoured: the platform's session name | Desktop detection. |
| `WAYLAND_DISPLAY` | `rustnative-linux/src/desktop/session.rs`, `rustnative-tui/src/services.rs` | honoured: the platform's display server | Wayland or X11. |
| `DISPLAY` | `rustnative-linux/src/desktop/session.rs`, `rustnative-tui/src/services.rs` | honoured: the platform's display server | Whether an X11 display exists. |
| `GDK_BACKEND` | `rustnative-linux/src/desktop/session.rs` | honoured: GTK's own backend choice | Which display server GTK will use. |
| `WSL_DISTRO_NAME` | `rustnative-linux/src/desktop/session.rs` | honoured: the platform says it is WSL | WSLg detection. |
| `WSL_INTEROP` | `rustnative-linux/src/desktop/session.rs` | honoured: the platform says it is WSL | WSLg detection. |
| `LANG` | `rustnative-linux/src/desktop/locale.rs`, `rustnative-tui/src/session.rs` | honoured: the platform's locale | The user's locale. |
| `LC_ALL` | `rustnative-linux/src/desktop/locale.rs`, `rustnative-tui/src/session.rs` | honoured: the platform's locale | The user's locale. |
| `LC_MESSAGES` | `rustnative-linux/src/desktop/locale.rs`, `rustnative-tui/src/session.rs` | honoured: the platform's locale | The user's message locale. |
| `XDG_ACTIVATION_TOKEN` | `rustnative-linux/src/desktop/single_instance.rs` | honoured: the launcher's focus-stealing token | Hands focus to the running instance. |
| `DESKTOP_STARTUP_ID` | `rustnative-linux/src/desktop/single_instance.rs` | honoured: the launcher's startup notification id | Hands focus to the running instance (X11). |
| `TERM` | `rustnative-tui/src/term/mod.rs`, `rustnative-tui/src/term/unix.rs`, `rustnative-tui/src/term/windows.rs`, `rustnative-tui/src/color.rs`, `rustnative-tui/src/probe.rs` | honoured: the terminal's own description | What the terminal supports. |
| `WT_SESSION` | `rustnative-tui/src/term/windows.rs`, `rustnative-tui/src/color.rs`, `rustnative-tui/src/probe.rs` | honoured: Windows Terminal says it is there | What the terminal supports. |
| `COLORTERM` | `rustnative-tui/src/color.rs` | honoured: the terminal's colour depth | Colour depth. |
| `TERM_PROGRAM` | `rustnative-tui/src/color.rs`, `rustnative-tui/src/probe.rs` | honoured: the terminal's name | Colour depth, and whether the terminal takes notifications and the clipboard. |
| `SSH_CONNECTION` | `rustnative-tui/src/probe.rs` | honoured: the SSH server says the session is remote | Whether the terminal is on another machine. |
| `SSH_TTY` | `rustnative-tui/src/probe.rs` | honoured: the SSH server says the session is remote | Whether the terminal is on another machine. |
| `NO_COLOR` | `rustnative-tui/src/color.rs` | honoured: the user's choice (no-color.org) | Turns colour off. |
| `NO_MOTION` | `rustnative-tui/src/session.rs` | honoured: the user's choice, for every terminal program | Reduces motion, unless it is empty or `0`. |
| `RUSTNATIVE_REDUCED_MOTION` | `rustnative-tui/src/session.rs` | honoured: the user's choice, for these programs alone | Reduces motion, unless it is empty or `0`. |
| `RUSTNATIVE_TUI_COLORS` | `rustnative-tui/src/color.rs` | honoured: a terminal user's override of a wrong guess | Forces a colour depth. |
| `RUSTNATIVE_TUI_FPS` | `rustnative-tui/src/session.rs` | honoured: a terminal user's frame-rate choice (slow links) | Frame rate. |
| `RUSTNATIVE_TUI_MOUSE` | `rustnative-tui/src/session.rs` | honoured: a terminal user's choice to keep the terminal's own selection | Mouse reporting on or off. |
| `RUSTNATIVE_TUI_PROBE_MS` | `rustnative-tui/src/probe.rs` | honoured: how long a slow link waits for the terminal's answers | Probe timeout. |
| `RUSTNATIVE_TUI_CLIPBOARD_MS` | `rustnative-tui/src/services.rs` | honoured: how long a slow link, or a terminal that asks the person first, waits for the clipboard | Clipboard read timeout, 500 by default. |
| `RUSTNATIVE_TUI_HANGUP_SECONDS` | `rustnative-tui/src/term/unix.rs` | honoured: how long a save on a slow disk may take after the terminal closed | How long a session may stay open after `SIGHUP`, 30 by default. |
| `RUSTNATIVE_TUI_AMBIGUOUS` | `rustnative-tui/src/width/mod.rs` | honoured: the terminal's width for East Asian ambiguous characters | Character widths. |
| `RUSTNATIVE_DATA_DIR` | `rustnative-server/src/lib.rs` | honoured: the deployment's writable volume | Where a server keeps its state. |
| `RUSTNATIVE_WEB_ADDR` | `rustnative-server/src/web.rs` | honoured: the deployment's listen address | Where the server listens. |
| `<prefix>*` | `rustnative-server/src/config.rs` | honoured: configuration the deployment sets under the prefix the application names | `Config::env(prefix)`. |
| `AWS_LAMBDA_RUNTIME_API` | `rustnative-server/src/serverless.rs` | honoured: the Lambda runtime's address | Serverless entry. |
| `AWS_LAMBDA_FUNCTION_MEMORY_SIZE` | `rustnative-server/src/serverless.rs` | honoured: the Lambda's memory limit | Serverless limits. |
| `REQUEST_METHOD` | `rustnative-server/src/serverless.rs`, `rustnative-durable/src/edge.rs` | honoured: CGI/WAGI's request | The request's method. |
| `PATH_INFO` | `rustnative-server/src/serverless/path.rs` | honoured: CGI/WAGI's request | The request's path, which the host has decoded. |
| `X_RAW_PATH_INFO` | `rustnative-server/src/serverless/path.rs` | honoured: WAGI's request | The request's path as it was sent; read before `PATH_INFO`, which a host decodes. |
| `X_RELATIVE_PATH` | `rustnative-server/src/serverless/path.rs` | honoured: WAGI's request | The request's path. |
| `QUERY_STRING` | `rustnative-server/src/serverless.rs` | honoured: CGI/WAGI's request | The request's query. |
| `CONTENT_TYPE` | `rustnative-server/src/serverless.rs` | honoured: CGI/WAGI's request | The request's content type. |
| `REMOTE_ADDR` | `rustnative-server/src/serverless.rs` | honoured: CGI/WAGI's request | The client's address. |
| `HTTP_*` | `rustnative-server/src/serverless.rs` | honoured: CGI/WAGI's request headers | The request's headers. |
| `HTTP_AUTHORIZATION` | `rustnative-durable/src/edge.rs` | honoured: CGI's request header | The request's credentials. |
| `HTTP_IDEMPOTENCY_KEY` | `rustnative-durable/src/edge.rs` | honoured: CGI's request header | The key under which the request's message runs once. |
| `RUSTNATIVE_LIMIT_DEADLINE_MS` | `rustnative-server/src/serverless.rs` | honoured: the host's limit, as it states it | How long a request may take, in milliseconds. |
| `RUSTNATIVE_LIMIT_MEMORY_BYTES` | `rustnative-server/src/serverless.rs` | honoured: the host's limit, as it states it | How much memory a request may use. |
| `RUSTNATIVE_LIMIT_RESPONSE_BYTES` | `rustnative-server/src/serverless.rs` | honoured: the host's limit, as it states it | How large an answer may be. |
| `RUSTNATIVE_LIMIT_PAYLOAD_BYTES` | `rustnative-server/src/serverless.rs` | honoured: the host's limit, as it states it | How large a request's body may be. |
| `CARGO_MANIFEST_DIR` | `rustnative-interop/src/lib.rs` | build only: read by `generate_rust` in a build script | The crate being built. |
| `OUT_DIR` | `rustnative-interop/src/lib.rs` | build only: read by `generate_rust` in a build script | Where generated code goes. |

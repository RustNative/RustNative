# Budget files

`PLAN.md` Milestone 42. There is one file per shipped target, and `core.toml`
for the shared core. `rustnative bench --target <target>` measures the target
and compares the results with its file. With `--check`, the command fails when a
measurement is over budget, just as a failing test fails the build.

## Who measures a limit

Each row is a job of `.github/workflows/ci.yml`, which runs on every push to
master and every pull request.

| File | Measured by | CI's job |
|---|---|---|
| `windows.toml` | `examples/bench-app`; the four keys of build time by `--build-times` | `budgets (windows)` |
| `linux.toml` | the same, in a session under Xvfb without a GPU | `budgets (linux)` |
| `headless.toml` | `examples/bench-app`, on one core | `budgets (headless)` |
| `tui.toml` | `examples/tui-bench` on its synthetic terminal | `budgets (tui)` on Linux, on one core, and `budgets (tui-windows)` |
| `web.toml` | `examples/web-bench` in a headless Chromium on a throttled profile | `budgets (web)`, on Linux |
| `serverless.toml` | `rustnative bench` itself, with `examples/web-notes` under its emulators | `budgets (serverless)`, on Windows; `budgets (serverless-linux)` holds no limit, only that the memory is found |
| `android.toml` | `examples/hello-label` on a device | `android`, on an x86-64 emulator |
| `core.toml` | what each key names: `tools/gate/instructions.py`, or a test | `instructions`, and the tests |

These limits hold nothing in CI, and their files say so:

- `frame_time_p50_ms`, `frame_time_p99_ms` and `frame_time_max_ms` of
  `windows.toml` and `linux.toml`: a runner's display paces nothing. They are
  held only where somebody runs the command on a machine with a display.
- `inp_ms` of `web.toml`: it is 0 on the system that CI measures it on.

A limit is of one of two kinds. A size, a memory, or a count is today's figure
and about 5 %, so that it finds growth. A time carries the noise of a shared
runner in its `tolerance`, up to twice its `max`; those of 16 ms (a click, a
keystroke) and 250 ms (a filter's result) are what a person notices and not
today's figure, which is far below. They do not find growth.

```toml
schema = 2
target = "windows"

[budget]
cold_start_ms = { max = 450, tolerance = 0.75 }
build_time_clean_s = { max = 300, tolerance = 0.5, optional = "only with --build-times" }
```

`schema` is the version of this format. Version 2 (2026-12) added `schema`
itself and made `optional` the reason, where it was `true`. A file of another
version is refused, and so is a field that is not one of these. The files and
the command that reads them are in one repository, so there is nothing to
migrate.

Each key has these fields:

- `max`: the budget.
- `tolerance`: the declared noise of that measurement, as a fraction of `max`.
- `optional`: why a run may leave the key unmeasured, such as `"only with
  --build-times"`. The run prints the reason.
- `display_paced`: `true` marks a key that times frames a display paces (the
  `frame_time_*` keys). Only a machine with a real display can measure it: a
  hosted CI runner's virtual display paces nothing (its Windows runners report
  frame intervals of 65 ms to 1 s). On such a machine, `--unpaced-display`
  reports these keys as `INFO` instead of enforcing them, while every other key
  is still enforced. The reference machine enforces them.

A measurement fails when it is above `max × (1 + tolerance)`.

The run also fails in three other cases:

- **Unbudgeted.** A measurement has no key in the file, so the file cannot
  fall behind what is measured.
- **Unmeasured.** A key is not measured and not `optional`.
- **Nothing measured.** Every key was `optional` and missing.

Each run writes `target/budget-report.json`.

## Keys

All scenarios run from `examples/bench-app`, built in release. A key's value
is the median over the scenario's repeated runs. `--low-end` pins the
scenarios to one core (on Windows through `SetProcessAffinityMask`; CI runs
the headless and the terminal's under `taskset -c 0`).

### Startup (Windows, Linux)

The startup phases come from the `rustnative_core::perf` phase model
(`C62`). Each is measured from the process's creation. The screen is a form: a heading, a counter, and forty
labelled text fields, 125 native controls in all. `android.toml` has the same
keys, of `examples/hello-label`; its `cold_start_ms` is what `am start -W`
reports.

| Key | Meaning |
|---|---|
| `runtime_ready_ms` | the backend is initialized and can create windows |
| `first_frame_ms` | the first window exists with its tree realized |
| `first_content_ms` | the first window's first paint |
| `interactive_ms`, `cold_start_ms` | the first idle after the first paint: the application answers input at once |
| `resident_memory_mb` | the working set once interactive |
| `artifact_size_kb` | `examples/reference-app`, release and stripped: an application as it ships |

### Frames and input (Windows, Linux)

| Key | Meaning |
|---|---|
| `frame_time_p50_ms`, `frame_time_p99_ms`, `frame_time_max_ms` | intervals between animation frames while a 900 ms size transition runs repeatedly, over 3.2 s |
| `input_latency_ms`, `input_latency_max_ms` | a click on the real button (on Windows a `BM_CLICK` posted to its window), timed until the change it causes is realized on the native controls (median and worst of 31) |
| `filter_input_latency_ms`, `filter_input_latency_max_ms`, `filter_results_ms` | keystrokes typed into the native text field of `examples/filter-demo` (200 000 rows), each timed until its echo is realized while the filter runs behind it (median and worst of 12), and the time from the last keystroke until its result is shown |

### Headless

| Key | Meaning |
|---|---|
| `launch_ms` | launching the bench screen on the headless backend and settling it |
| `input_latency_ms` | a click through hit-testing and the input path, to the settled change |
| `filter_input_latency_ms` | a keystroke into `examples/filter-demo`'s filter over 200 000 rows: the event and the render it causes (median of 12) |
| `resident_memory_mb` | the process's resident set with the bench screen and the 200 000-row filter both alive (working set on Windows, `VmRSS` on Linux) |

### Terminal (`tui.toml`)

Measured by `examples/tui-bench` (`rustnative bench --target tui`) on the
synthetic terminal: the real session loop writing real escape sequences into
the terminal backend's VT emulator, on a 120 × 40 terminal, so the numbers
are the backend's and no terminal emulator's rendering is in them.

| Key | Meaning |
|---|---|
| `launch_ms` | launching the bench screen (forty rows, a button, a field) to its first frame (median of 11) |
| `input_latency_ms` | Enter on the focused button, to the frame showing its effect (median of 31) |
| `bytes_per_keystroke` | the bytes written per character typed into the field: the damage, not a screen |
| `frame_time_full_ms`, `frame_time_full_max_ms` | a frame in which every row of the screen changes (median and worst of 30) |
| `resident_memory_mb` | the process's resident set with the screen alive (working set on Windows, `VmRSS` on Linux) |
| `artifact_size_kb` | `examples/tui-demo`, release and stripped |

### Shared core and compile steps (Windows, Linux, headless)

| Key | Meaning |
|---|---|
| `tree_diff_us_1k_nodes` | diffing two thousand-label trees that differ in ten |
| `layout_us_1k_nodes` | laying out a thousand labels |
| `render_us_1k_nodes` | an event re-rendering a component of a thousand rows |
| `rsx_compile_ms_per_kloc` | lowering about a thousand lines of `.rsx` with `rustnative_markup::compile`: the markup's build-time cost |
| `class_resolve_us` | resolving a nine-class string against the default vocabulary: the style spelling's build-time cost |

### Build time (`--build-times`: Windows, Linux)

| Key | Meaning |
|---|---|
| `build_time_clean_s` | `cargo build -p hello-label` in an empty target folder |
| `build_time_incremental_s` | the same after the application's main file is saved again |
| `dev_loop_restart_ms` | `rustnative dev --once` on `examples/hello-label`: a save, the rebuild, the restart, and the state restored |
| `first_run_s` | `rustnative new`, `cd`, `rustnative run`, to the application interactive, its dependencies built already |

## Owed with their backends

These keys are declared by the plan but have no file yet:

- **Server**: container image size.
- **Embedded**: RAM, flash, and boot-to-first-frame (`C83-2`).
- **Devices**: the low-end device matrix.

## Changing a budget

A budget is changed in the same commit as the change that moves it. The
commit says why. The measured values are recorded next to each key, as
comments.

Run the budgets at the end of every group of changes, before it lands, and
not only in CI. The sizes (`*_kb`) need no quiet machine. A growth that is
found many groups later has no single change to point at.

## Web keys (`web.toml`)

| Key | Meaning |
|---|---|
| `route_script_kb` | The JavaScript the home route (one island) loads: the runtime and its island's module. |
| `runtime_js_kb` | The browser runtime alone (`rn.js` as shipped, without comments, indentation and types), which every page with an island shares. |
| `runtime_live_js_kb` | The runtime's part for live subtrees (`rn-live.js` as shipped), which a page with one loads beside it; `route_script_kb` counts both on such a route. |
| `runtime_wasm_js_kb` | The runtime's part for WebAssembly subtrees (`rn-wasm.js` as shipped), which a page with one loads beside it; `route_script_kb` counts both on such a route. |
| `runtime_all_js_kb` | All parts of the runtime together, which a page with a live and a WebAssembly subtree loads: what goes from one part to another is counted here all the same. Not counted: `rn-inspect.js`, which answers a tool's questions and is loaded by the first one; that no page loads it by itself is tested. |
| `unrelated_routes_script_growth_kb` | What ten unrelated routes, each with a heavy module, add to it (0: each route loads only its own modules). |
| `startup_ms` | Navigation to the islands being ready, on CPU x4, 150 ms latency, 1.6 Mb/s. |
| `lcp_ms` | Largest contentful paint on that profile. |
| `cls` | Cumulative layout shift (framework-controlled content reserves its size). |
| `inp_ms` | A click's interaction to next paint on that profile. |
| `js_heap_mb` | The page's live JavaScript heap after the island has run and a collection (`Runtime.getHeapUsage`). |


## Serverless keys (`serverless.toml`)

Measured by a release build of `rustnative` (the emulators run in its
process): `examples/web-notes`' sign-in page, as a function behind `serve
lambda` and as a `wasm32-wasip1` module behind `serve wagi`.

| Key | Meaning |
|---|---|
| `lambda_artifact_kb` | The release function binary. |
| `lambda_cold_start_ms` | Process start, the runtime-API handshake, and the first response, of a file that was started once before: on Windows the first start of a new one takes seconds. |
| `lambda_warm_ms` | A warm invocation, median of five. |
| `lambda_memory_mb` | The function's peak memory: its peak working set on Windows, its peak resident set (`VmHWM`) on Linux. |
| `edge_artifact_kb` | The release edge module. |
| `edge_cold_start_ms` | Compiling the module in the emulator's interpreter, and the first request. |
| `edge_warm_ms` | A request on a fresh instance of the compiled module, median of five. |
| `edge_memory_mb` | The module's linear memory after a request. |
| `edge_fuel_sign_in_mfuel` | The sign-in route's CPU in millions of fuel units, warm: a per-route budget, which `serve wagi --route-fuel` enforces at run time. |

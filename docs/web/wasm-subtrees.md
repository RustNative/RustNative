# WebAssembly subtrees (Web milestones A and F)

Client logic that the client subset cannot express — a parser, a CRDT, a
simulation, a crate from the ecosystem — runs in the browser as full Rust,
compiled to WebAssembly, for the subtrees that opt in. The rest of the page
stays HTML with generated JavaScript, and a page with no WebAssembly subtree
never fetches a module.

## Building one

A crate names its components for the browser once:

```rust
rustnative_web::wasm_subtree! {
    "counter" => rustnative_web::Client<counter::Counter>,
    "notes" => notes::Notes,
}
```

and is built with `crate-type = ["cdylib", "rlib"]` for
`wasm32-unknown-unknown`:

```bash
cargo build -p web-subtree --target wasm32-unknown-unknown --release
```

On every other target the macro is nothing, so the same crate is an
ordinary library to the server and to native builds. Any component works,
including a `#[client]` one (`Client<S>`), whose generated JavaScript and
WebAssembly build are then two realizations of one definition.

## Serving and placing one

```rust
let app = ServerApp::new()
    .wasm_module("web-subtree", include_bytes!("web_subtree.wasm").to_vec())
    .route("/notes", get(notes).public());

// In a page's component:
let props = WasmProps::new("web-subtree", "notes", NotesProps { text: "hi".into() });
context.child_with_props::<WasmSubtree<Notes>, _>("notes", props, WasmSubtree::new)
```

A static site is given its modules the same way, with `Site::wasm_module`, and
the export writes them. `rustnative` builds the `[web] subtrees` first and names
their folder in `RUSTNATIVE_WASM_DIR`, each as `{name}.wasm`:

```rust
let folder = std::env::var_os("RUSTNATIVE_WASM_DIR").ok_or("run by `rustnative`")?;
let notes = std::fs::read(std::path::Path::new(&folder).join("web-subtree.wasm"))?;
let site = Site::new().page("/notes", notes_page).wasm_module("web-subtree", notes);
```

A page with a subtree whose module nobody gave says so in the error log.

`WasmSubtree<C>` renders `C` natively for the page's first bytes, so the
subtree is there before the module loads, and registers it as an island. The
browser fetches `/_rn/w/{module}.{hash}.wasm` only on that page, starts the
component from the same props, and checks its first view against the
server's markup. That may be from after the tasks that were ready at once, for a
server runs them before it writes the markup: if the view from before them is
not as the markup, the one after them is compared (a difference that remains is
reported as `rn:mismatch` and repaired). The
page's content security policy gains exactly `'wasm-unsafe-eval'`, and only
on pages that have a subtree.

### What the browser is like

A page is rendered before any browser is known, so its components read the
defaults: a light scheme, full motion, ordinary contrast, a fine pointer, a
window 1024 wide. A subtree's first view reads the same, or it would not be the
server's markup. Once it has taken the markup over, before the next frame is
painted, it hears the real ones, and each change from then on:

| Key | The browser's |
|---|---|
| `COLOR_SCHEME`, `REDUCED_MOTION` | `prefers-color-scheme`, `prefers-reduced-motion` |
| `CONTRAST` | `prefers-contrast: more`, or `forced-colors` |
| `POINTER` | `pointer: coarse` |
| `WINDOW_WIDTH`, `SIZE_CLASS` | the window's width and height, in CSS pixels |
| `CAPABILITIES` | HTTP, input and drawing always; storage and the clipboard where the page may use them, in a worker neither |

A live subtree's session hears the same, but for `CAPABILITIES`: its services are
the server's, and it has its input method, its drawing, cursors and the
direction. In a worker it is one message later. `LOCALE` and `LAYOUT_DIRECTION` are the
page's from the first view on, but not its catalogues and formats: a message
shows its key, and a date the ISO form, or English in full
([`i18n.md`](../i18n.md#in-a-webassembly-subtree-and-a-live-page), with the way
around it). What a component of the page provides around the
subtree (`provide_env`) of these keys stays as it is; an application's own keys
do not cross, so pass those as props. Not fed are the text scale (the browser
scales the page itself), the posture, the window mode and the safe area. Styles
need none of this: `dark:`, `sm:` and the rest are CSS on every page.

`.in_worker()` runs the module in a Web Worker instead: the page keeps the
DOM and its events, the worker the logic, and views cross as data.

## Inside

The glue is the framework's own; there is no `wasm-bindgen`. The module
exports `rn_alloc`, `rn_init`, `rn_dispatch`, `rn_pump`, `rn_view`, `rn_out`,
`rn_deadline`, and `rn_complete`, and imports three functions from `rn`
(`rn_view(1)` gives a view the page may take over the markup with, where the
names of its nodes begin):

| Import | What it is |
|---|---|
| `rn_now()` | The page's clock (`performance.now()`), the module's only clock. |
| `rn_wake(delay)` | Asks the runtime to pump the module: after `delay` milliseconds, or once the current job ends for `0`. A negative `delay` is the module's resume after a pump that left tasks ready: the runtime pumps it as a task of its own (a `MessageChannel` message), behind the input and rendering already queued, and passes `rn_pump(1)` so the module knows the resume ran; it asks for at most one at a time. |
| `rn_request(id, pointer, length)` | A request of the component's services, answered later through `rn_complete(id, …)`. |

Inside, a `ComponentTree` runs on a `HostExecutor` over that clock: timers
and tasks are pumped by the runtime when the module asks, and nothing else
drives it. The component's services are carried out by the runtime:

| Service | In the browser |
|---|---|
| `HttpService` | `fetch` (same-origin requests carry the request-forgery token; a worker has the token, and the address a relative one is resolved against, from the page's last message to it: a request that a timer of it makes after the token changed, before the page's next message, is refused) |
| `StorageService` | `localStorage` (not in a worker). It stays when somebody else signs in at the browser ([capabilities.md](capabilities.md#capabilities-e)) |
| `ClipboardService` | the Clipboard API (not in a worker) |

Events arrive in the runtime's JSON (the same the generated JavaScript
receives) and become `Event`s; views leave as the same elements every other
part of the page is made of. An event reaches the component whose node it was
at, however deep in the subtree, if that node was in the last view the page
was given; one at any other key is dropped.

A component whose behaviour depends on time (a timer) should start it
where it runs, not while a server renders its first markup: it can tell
from `context.services().extension::<ServerRender>()`, as `Client<S>` does
for its `init`.

## Verified

In headless Edge (`crates/rustnative-server/tests/wasm_browser.rs`): the
example builds for `wasm32-unknown-unknown` and imports only `rn`; a page
without a subtree fetches no module; the subtree attaches without a
difference, handles clicks, typing, and toggles, in a component inside it
too, runs a timer on the host
clock, merges replicated text, and runs in a worker; and the same client
component as generated JavaScript, as WebAssembly, and as WebAssembly in a
worker leaves identical DOM after each step of the same events. A task that
wakes itself leaves the page its clicks and frames, and the hidden text field
stands at the caret a subtree names, in the page and in a worker. An arrow key
takes the keyboard along its rows, and Enter clicks the row that has it.

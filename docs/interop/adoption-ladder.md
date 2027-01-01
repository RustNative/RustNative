# The adoption ladder

`PLAN.md` Milestone 40: a team can adopt Rust Native one rung at a time — a
library first, then an embedded subtree, then a whole application — and each
rung has a worked example under test.

| Rung | What changes in the existing application | Example | Test |
|---|---|---|---|
| 1. **Library** | Nothing but a DLL and a generated binding: the application model — state, rules, services — runs with no UI, and the host calls it from C, C#, or any language with a C FFI. | `examples/adoption-library` (a component driven through `counter.ril`) | `tests/hosts.rs`: a C program built with MSVC against the generated header, and a C# program built with the .NET Framework compiler against the generated bindings, both driving the DLL |
| 2. **Embedded subtree** | The host keeps its own window, class, and message loop, and gives part of its window to a Rust Native tree: `WindowsPlatform::embed`, one call in its loop (`handle_message`), and `set_bounds` when it lays itself out. | `examples/adoption-subtree` (a `windows-sys`-only Win32 program) | `tests/subtree.rs`: embeds, clicks the embedded button through plain Win32, resizes the host, drops the subtree, and checks each from the host's side |
| 3. **Full application** | The application is Rust Native, and hosts the controls it cannot rewrite yet as foreign objects (`Node::foreign`, `register_foreign`). | `examples/adoption-foreign` (the system month calendar, owned, and date picker, borrowed) | `tests/foreign.rs`: both adopted at their factories' sizes, then removed — the owned one destroyed, the borrowed one handed back |

## Rung 1: the interface description

One `.ril` file describes the library's surface — services, their
constructors, methods, and events, with ownership and threading annotated —
and every binding is generated from it, never written by hand per language.
It may begin with the version of the grammar, `format 1;`, which it also has
without the line:

```sh
rustnative bindgen counter.ril --lang c        # the C header
rustnative bindgen counter.ril --lang csharp   # P/Invoke bindings, C# 5
rustnative bindgen counter.ril --lang rust     # the implementation shims
```

The implementing crate's `build.rs` calls `rustnative_interop::generate_rust`,
implements each service's trait, and calls `export_<library>!`. The shims
contain every failure at the boundary — a panic, a call from the wrong thread,
a stale or freed handle, invalid UTF-8 — as a status code with a message, never
a crash. An event's handlers run once the call that raised it returns, so a
handler may call back into the instance; `off_<event>` (in C#, disposing what
`On<Event>` returned) removes one. Removing it, or freeing the instance, waits
until it runs on no other thread, without a limit, so that what it uses may go
afterwards: hold no lock then that the handler takes. From inside the handler
itself either returns at once. A handler is found by its address and context,
so a host written in Rust keeps the pointer it registered with: a function
named a second time need not have the same address there, and `off_<event>`
then answers `INVALID_ARGUMENT` and the handler stays. `[thread = any]` calls
from several threads wait their turn, first come first served, for at most
`runtime::WAIT_LIMIT` (then `TIMED_OUT`). A handler removed, or whose instance
is freed, by an earlier handler of the same call does not run. A call that
panics leaves its instance `POISONED`: every later call is refused until it is
freed. A name in the description stays a plain name in every binding (a
parameter is `rn_arg_<name>` in C and Rust and `@<name>` in C#, every C name
starts `rn_<library>_` or `RN_<LIBRARY>_` (a library name is lower-case letters
and digits, so two libraries in one process never share a name), and the
generated code names every type by its full path); what no spelling can save —
a keyword, the `rn_` prefix, two names a binding would spell alike — is refused
by the parser, as is documentation holding a character that could end a
comment. A service whose every method is owner-affine may hold a `!Send` model
(a component tree), and freeing it from another thread (a .NET finalizer)
leaves the drop to its owner thread; one with an `[thread = any]` method must
be `Send`.

## Rung 2: the host's loop

```rust
WindowsPlatform::new().embed(host, &mut application, |root| {
    let mut message = MSG::default();
    // SAFETY: the host's ordinary loop.
    while unsafe { GetMessageW(&raw mut message, std::ptr::null_mut(), 0, 0) } > 0 {
        if !root.handle_message(&message).unwrap_or(false) {
            // SAFETY: an ordinary retrieved message.
            unsafe {
                TranslateMessage(&raw const message);
                DispatchMessageW(&raw const message);
            }
        }
    }
})?;
```

(The same loop, compiled, is the doctest in
`crates/rustnative-windows/src/native/embed.rs`.)

A host that has one guest after another on a thread enters COM there itself for
all its life, here or in guest-runtime mode below: call `OleInitialize` before
the first, and `OleUninitialize` once the last has gone, and go on handling the
thread's messages in between, as a screen reader that asks then waits until you
do. Without it COM goes with
a guest, or with the host's last window. If a screen reader has a question
waiting just then, every control of the guests that follow on that thread can say
only what Windows itself knows of it, without our names, values and actions; the
error log says so. Guests that each have a thread of their own, which ends with
them, do not meet it, nor does a `run` that has one (`WindowsPlatform`'s
documentation shows it).

The host's loop runs inside the closure, which is lent the `EmbeddedRoot`;
when it returns, the framework's windows are destroyed, and nothing of the
host's. `close()`, on the root and on the `ExternalLoop` of guest-runtime mode
below, ends the guest before that and returns what saving its last state
said; `ExternalLoop::finished` tells the host's loop. The root cannot outlive
the closure, so it cannot be leaked past the borrow of the application.
(Migration: `embed(parent, &mut app)` used to
return the root, and `start_external(&mut app)` the `ExternalLoop`; a root
leaked with `mem::forget` left windows pointing at a freed application.
Move the code that held the root into the closure. `ExternalLoop::error`
and `EmbeddedRoot::error` now return `Option<Error>`, a copy, instead of
`Option<&Error>`: a later failure, recorded by a message the host sent while
the borrow was held, could free what it pointed at. Drop the `&`, or the
`.cloned()`.) Where the framework would end the loop (its primary window
closing, a native error) under a host's loop it records the request instead
(`ExternalLoop::finished`, `ExternalLoop::error`) — posting `WM_QUIT` into a
loop it does not own would end the host. The same machinery without a parent
window is **guest-runtime mode** (`WindowsPlatform::with_external`): the
framework's windows, the host's `main` and loop.

A changed setting (dark mode, text size, motion, the accent) and the session's
end are sent to top-level windows only. The host need not pass them on: a
hidden window beside the root hears them. Moved to a monitor of another scale
with the host's window, the root lays itself out for that scale in the pixels it
has; give it its new bounds as you answer `WM_DPICHANGED`. A controller is the
root's while the host's window is the active one.

`WINDOW_MODE` in the tree is that of the host's window. It is asked when the root
gets another size and when a setting changes, so a root whose size stays as the
window is snapped has the earlier mode until then. While the host's window is
minimized, bounds without room (`set_bounds(0, 0, 0, 0)`) are not told to the
tree: it keeps its layout until you place it again.

## Rung 3: foreign objects

`register_foreign(kind, preferred_size, factory)` on the UI thread;
`Node::foreign(key, kind, layout)` (`<Foreign key="…" kind="…" />`) in the tree.
The framework creates the object when the node is inserted, sizes it from the
factory's preferred size, lays it out and clips it, and on removal destroys it
(`Ownership::Owned`) or hides it and hands it back under a message-only parent
(`Ownership::Borrowed`) — including when the whole window closes, before
Windows would destroy its children with it. Its accessibility is its own: the
framework neither subclasses it nor changes its tab stop.

## Owed

- **The web rung** — a component exported as a web custom element (`C43`) —
  is delivered: `rustnative_web::element::CustomElement`
  (`rustnative-web/tests/element.rs::a_custom_element_on_a_plain_page`).
- The other backends' embedding (a view, a widget, a document node) is owed by
  Milestones 33–38 and 70.

//! Platform-independent primitives for the framework.
//!
//! The core owns application components, the declarative UI tree, events,
//! layout, styling, structured concurrency, and tree diffing. Platform
//! crates (e.g. `rustnative-windows`) translate the resulting model into
//! native objects; **this crate never talks to a windowing system** — it
//! depends on no native windowing/graphics API and no backend. Its
//! dependencies are portable (`tokio`, an OS-abstracted async runtime, not a
//! UI binding; `parking_lot`; `async-trait`; `serde`), except `rustix` on
//! Unix for owner-only files and the state store's lock. The only
//! host-conditional code is the filesystem's permission and replace
//! semantics, in [`fs`]; `crates/rustnative-conformance/tests/architecture.rs`
//! holds the core to that.
//!
//! # Getting started
//!
//! A component owns state and describes UI as a function of it; an
//! `Application` owns one or more windows' component trees; a platform
//! backend drives the whole thing. Only the last step is platform-specific.
//!
//! ```
//! use rustnative_core::{Application, Component, Event, Node, NodeId, Size, Window};
//!
//! struct Greeter {
//!     greeted: bool,
//! }
//!
//! impl Component for Greeter {
//!     type Props = ();
//!     type Message = ();
//!
//!     fn new((): Self::Props) -> Self {
//!         Self { greeted: false }
//!     }
//!     fn props(&self) -> &Self::Props {
//!         &()
//!     }
//!     fn set_props(&mut self, (): Self::Props) {}
//!
//!     fn view(&self) -> Node {
//!         Node::column(
//!             "root",
//!             [
//!                 Node::label("greeting", if self.greeted { "Hello!" } else { "..." }),
//!                 Node::button("greet", "Greet"),
//!             ],
//!         )
//!     }
//!
//!     fn update(&mut self, event: Event) {
//!         if matches!(event, Event::Click { target } if target == NodeId::from_key("greet")) {
//!             self.greeted = true;
//!         }
//!     }
//! }
//!
//! let mut application =
//!     Application::new(Greeter::new(()), Window::new("Greeter", Size::new(320, 200)));
//!
//! // A backend would deliver this from a real click; here it stands in for
//! // one, which is also how a headless test drives a component.
//! application.dispatch(Event::Click { target: NodeId::from_key("greet") });
//!
//! let Node::Column(root) = application.view() else { panic!("the root is a column") };
//! let Node::Label(label) = &root.children()[0] else { panic!("first child is the label") };
//! assert_eq!(label.text(), "Hello!");
//!
//! // The greeted view, in markup:
//! let markup = rustnative_core::rsx! {
//!     <Column key="root">
//!         <Label key="greeting" text="Hello!" />
//!         <Button key="greet" text="Greet" />
//!     </Column>
//! };
//! assert_eq!(markup, application.view());
//! ```
//!
//! On Windows, the last line of `main` hands it to the backend:
//!
//! ```no_run
//! # use rustnative_core::{Application, Component, Event, Node, Platform, Size, Window};
//! # struct Greeter;
//! # impl Component for Greeter {
//! #     type Props = ();
//! #     type Message = ();
//! #     fn new((): Self::Props) -> Self { Self }
//! #     fn props(&self) -> &Self::Props { &() }
//! #     fn set_props(&mut self, (): Self::Props) {}
//! #     fn view(&self) -> Node { Node::label("greeting", "Hello") }
//! #     fn update(&mut self, _event: Event) {}
//! # }
//! # fn run<P: Platform>(platform: &mut P) -> Result<(), rustnative_core::RunError<P::Error>> {
//! let application =
//!     Application::new(Greeter::new(()), Window::new("Greeter", Size::new(320, 200)));
//! // e.g. `rustnative_windows::WindowsPlatform::new().run(application)?;`
//! platform.run(application)?;
//! # Ok(())
//! # }
//! ```
//!
//! # Module map
//!
//! | Module | Owns |
//! |---|---|
//! | `env` | The environment variables the core reads, and the one release rule for them |
//! | [`mod@log`] | Where the framework writes what went wrong, and what a line leaves out |
//! | `error` | [`AppError`]: an error that is not this framework's, kept whole |
//! | `lock` | The core's one lock, counted so that no callback runs under it |
//! | [`fs`] | The files the framework keeps: written whole, and private where they must be |
//! | [`mod@format`] | Which format a file says it is in, and the refusal of another |
//! | [`identity`] | [`NodeId`]/[`ComponentId`]/[`WindowId`] allocation and the collision-free key interner |
//! | [`perf`] | The startup phases and costs the budgets measure |
//! | [`capability`] | What a host advertises it supports |
//! | `idioms` | How a host lays out and dismisses things; public in [`environment`] |
//! | [`lifecycle`] | Suspend, resume, and terminate, and how a window is presented, as the platform reports them |
//! | `geometry` | Points, sizes, scroll offsets, and the constraints a node declares; public in [`layout`] |
//! | [`input`] | Keys and pointer/wheel/gesture/IME/clipboard/drag/gamepad payloads, [`GestureRecognizer`], [`GamepadPoller`] |
//! | `kind` | [`NodeKind`]; public in [`node`] |
//! | [`style`] | [`Theme`] and per-node [`VisualStyle`] resolution |
//! | [`graphics`] | Canvas draw lists and native surfaces: the custom-rendering escape hatch |
//! | [`command`] | Actions with identity, bound by menus, buttons, and shortcuts |
//! | [`menu`] | Native menu definitions |
//! | `semantics` | What a node says it is to assistive technology; public in [`accessibility`] |
//! | `motion` | What an animation moves and how: values, easing, transitions; public in [`animation`] |
//! | [`control`] | The native controls beyond text, buttons, and tabs |
//! | `extents` | Where a virtual list's items are and which a viewport needs; public in [`virtualization`] |
//! | [`event`] | [`Event`] and what it carries |
//! | [`window`] | Window-domain state |
//! | [`node`] | The declarative [`Node`] tree a component's `view`/`render` returns |
//! | [`reconcile`] | Snapshotting a [`Node`] tree and diffing two snapshots |
//! | [`layout`] | Intrinsic measurement and the layout engine |
//! | [`accessibility`] | The portable accessibility model and its [`AccessibilityTree`] projection |
//! | [`animation`] | The [`Timeline`] a backend drives frames from, and matched geometry |
//! | [`virtualization`] | Realizing only the visible window of a very long list |
//! | [`affinity`] | Thread affinity |
//! | [`api_schema`] | JSON Schemas derived from types, for the server's contracts |
//! | [`clock`] | The host clock every timestamp is read from |
//! | [`mod@panic`] | What an application does when a component panics |
//! | [`scheduler`] | Structured concurrency: [`Scheduler`], [`TaskScope`], the pluggable [`Executor`] backend |
//! | [`wire`] | The tree on the wire, for server-rendered and server-interactive screens |
//! | [`crash`] | Crash reports: the panic, the backtrace, and the tree at failure |
//! | [`app_id`] | The application id's grammar, shared by the CLI and the host |
//! | [`dev`] | What a development run adds |
//! | [`environment`] | Typed values flowing down the tree, and preferences flowing up |
//! | [`localization`] | Pseudo-localization |
//! | [`secret`] | Secrets on the local machine: a value that is not printed, how a token is compared, and the private files it is kept in |
//! | [`surfaces`] | Surfaces beyond the main window: tray, jump list, taskbar progress |
//! | [`state`] | Shared stores read by slice |
//! | [`i18n`] | Typed message catalogues and locale selection |
//! | `contracts` | What every service speaks: its error, and HTTP; public in [`services`] |
//! | [`industrial`] | Industrial service contracts: printing and serial ports |
//! | [`permission`] | Permission states as hosts report them, and the request flow |
//! | [`persistence`] | Component state kept across runs, buffered and flushed at lifecycle points |
//! | [`product`] | Product service contracts: secure storage, feature flags, remote push, commerce |
//! | [`services`] | Platform-independent service contracts (HTTP, storage, clipboard, ...) |
//! | [`grant`] | Scoped grants: which services a part of the application may reach |
//! | [`package`] | Third-party capability packages |
//! | [`pace`] | How long a server waits for a client that does not read what it is sent |
//! | `listen` | Accepting connections on a listener that must keep serving |
//! | [`inspect`] | The inspection protocol, overlays, traces, and recordings |
//! | [`component`] | [`Component`], [`ComponentContext`], and the framework-managed [`ComponentTree`] |
//! | [`application`] | Multi-window orchestration |
//! | [`preview`] | Previews and the catalogue |
//! | [`handle`] | The escape-hatch contract |
//! | `host_content` | Host content controls: embedded web content, media playback, camera preview |
//! | [`navigation`] | Routes, navigation stacks, and tabs over the managed component tree |
//! | [`platform`] | The seam a platform backend implements and drives an `Application` through |
//! | [`server_fn`] | Typed server functions: one definition for client and server |
//! | [`teardown`] | What a backend restores on exit and on panic |
//! | `text_profile` | What text a target can render |
//!
//! The table is in dependency order: a module refers only to modules above
//! it (`crates/rustnative-conformance/tests/architecture.rs` checks this,
//! and that every module is listed). What a node carries is defined above
//! [`node`], and what reads a whole tree is below [`reconcile`]: a module
//! that has both halves keeps its name for the lower one and re-exports the
//! upper, a private module. `tools/ratchets/core-layering.txt` lists the
//! references that point down the table: there are none, and the test fails
//! on a new one. (The structure answers the standards audit's P1.21/P2.22
//! findings on module boundaries.)
//!
//! The public API re-exported below is intentionally flat
//! (`rustnative_core::NodeId`, `rustnative_core::Component`, ...) even though
//! the implementation is now modular: this keeps every existing call site
//! in `rustnative-windows`, the example, and application code unchanged
//! across the internal reorganization.
//!
//! # Migration notes (2026-12, `U37`)
//!
//! Besides the notes in [`wire`], [`inspect`]'s recording module and the
//! services module:
//!
//! - **New public fields** break a struct literal; build with the fields
//!   named and `..` from an existing value, or match with `..`:
//!   `dev::PanicSite::markup_column`, `inspect::RecordedHttp::body_withheld`,
//!   and `inspect::Recording::revealed` and `dropped_inputs`.
//! - **`Flags::apply_remote` replaces** the previous remote configuration
//!   instead of merging into it: a key removed upstream falls back to its
//!   compiled default. Send the whole configuration each time.
//! - **Deep links** (U37 fix round 1): `Router::resolve` refuses a URL with
//!   a scheme, and `url_path` is gone; route an `Event::DeepLink`
//!   with `Router::resolve_link`, adding the routes it may open with
//!   `Router::link`.
//! - **Route parameters** (U37 fix round 1) are one segment on every
//!   platform: a value with a `:`, ending in a dot or a space, or naming a
//!   Windows device (`CON`, `nul.txt`) no longer matches or builds.
//! - **Recordings** (U37 fix round 1) withhold every string of the final
//!   state unless the policy reveals its key: compare a replayed state with
//!   `Recording::kept_state(state)` rather than with `final_state` itself.
//! - **Path grants** (U37 fix round 1) refuse a path through a link that
//!   does not resolve (a dangling link), and through an entry the process
//!   cannot read.
//! - **Trees read off a wire** (U37 fix round 1) keep each node's wire key:
//!   `wire::arrived_key` names a node the way its sender did, wherever it
//!   is mounted; their keys are never pinned, so keep a key rather than an
//!   id across renders.
//! - **A mounted wire node's `wire::key_of`** (U37 fix round 2) is
//!   `owner~#~key`, its mount's component (the root's included) before
//!   the key it arrived under, so two mounts of one server node, or a
//!   server component's key and one of the receiver's own, never share a
//!   key. A server *root* key (a plain key the server's root component
//!   rendered) is read as the receiver's own key, by design, so a tree that
//!   makes a round trip comes back equal: mounted next to the receiver's
//!   own node of that key in one component, the two are one node, and the
//!   render reports `RenderError::DuplicateNodeKey` (U37 fix round 3). A
//!   tree off a wire that is not mounted keeps the arrived key. Code that
//!   sent a mounted node's `key_of` back to the server it came from sends
//!   `arrived_key` instead.
//! - **Recordings withhold every number** (U37 fix round 2) in their final
//!   state unless the policy reveals its key, as they do strings: reveal a
//!   counter to compare it after a replay.
//! - **Recordings withhold every map key** (U37 fix round 3) of their final
//!   state outside a key the policy reveals, as `[redacted]<n>`, and keep
//!   what a revealed key holds whole. **A reveal pattern names whole
//!   words**: `reveal("count")` keeps `count` and `item-count`, no longer
//!   `account`; name each field to reveal. A redact pattern still matches
//!   anywhere in a key.
//! - **A recording's final state withholds component key path segments**
//!   (U37 fix round 4) the policy does not reveal, as `[redacted]<n>`:
//!   reveal the components a replay test compares (`final_state["/counter"]`
//!   needs `reveal("counter")`). **A failed request is taped as
//!   `[redacted]`** unless the tape is made `HttpTape::with_error_text()`,
//!   and **the trace keeps no panic message** (`TraceKind::Failure`).
//! - **The HTTP tape keeps a response header's value** (U37 fix round 3)
//!   only for a header that names no URL (`Content-Type`, `ETag` and a few
//!   more, see `docs/inspection.md`) and only in a plain form; every other
//!   value, `Location` and `Link` included, is `[redacted]`.
//!
//! # Migration notes (2026-12, `U31`)
//!
//! - **A typography's family is a CSS `font-family` list**, read by
//!   `rustnative_style::family` (U31 fix round 4). A family that style
//!   resolution sets is its first family as a one-family list, so a named
//!   font is quoted (`"Inter"`, `"A, B"`) and a generic one is its keyword
//!   (`system-ui`, `serif`, `monospace`). Code that read
//!   `Typography::family` as a bare name reads its first family with
//!   `rustnative_style::family::first_family`.
//! - **Setting** `Typography::family` to a plain name still works for a
//!   name of letters, digits, spaces, `-` and `_` (`"Segoe UI"`,
//!   `"Font Awesome 5 Free"`), and for any text that is not a family list
//!   at all (`"It's Font"` is one name); a name spelling a generic family,
//!   in any case (`"Serif"`), is that family. A name with a comma would now be
//!   two families, and one starting with a quote or holding a `\` is read
//!   as CSS; write such a name as a quoted family, for example
//!   `family: "\"A, B\"".into()` instead of `family: "A, B".into()`, or
//!   build it with `rustnative_style::family::FontFamily::Named("A, B".into()).css()`.
//!
//! # Migration notes (2026-12, `web-hosts`)
//!
//! - **A camera's preview is a capability of its own**,
//!   `Capability::CameraPreview`: `Capability::Camera` said both that a
//!   camera can be captured from and that `HostContent::Camera` is drawn, and
//!   a web page, which has the first and not the second, showed an empty box.
//!   `host_content` asks the right one by itself. Code that asked for
//!   `Camera` before it built a preview asks for `CameraPreview`. Windows and
//!   Android show a preview and capture nothing, so they answer
//!   `CameraPreview` and no longer `Camera`; the Web answers `Camera`.
//!
//! # Migration notes (2026-12, `U48`)
//!
//! - **`TokioExecutor` runs Tokio's I/O driver** as well as its timer when
//!   anything in the program turns on Tokio's `net` feature. A task on it
//!   can then use Tokio's sockets, which panicked there before. Without
//!   `net` nothing changes.
//! - **Dropping the last clone of a `TokioExecutor`** no longer waits, and no
//!   longer panics in async code. When the drop returns, synchronous work
//!   that has started and async tasks may still be running, and hold what
//!   they hold (a file, a database). Work that must be over first signals
//!   its own end, through a channel for example:
//!   `ExecutorHandle::is_finished` after the drop does not prove it.
//!
//! # Migration notes (2026-12, `U36`)
//!
//! - **`RenderError`** names components by key path (`main/list/row-3`) in
//!   place of opaque ids, is `#[non_exhaustive]`, and has new variants
//!   (`DuplicateChildKey`, `DuplicateDeferredKey`, `DeferredType`,
//!   `MessageType`, `Unsettled`, `TooManyWindows`): match its fields by
//!   name, with a wildcard arm. Each error is in the inspector's trace too
//!   (`TraceKind::RenderError`, a new variant), and
//!   `ComponentTree::take_render_errors` hands them over. Each distinct one
//!   is also written once to the error log: standard error, or what the
//!   host gave `log::set_error_log` (`log` has the table), without the
//!   credentials and queries of the URLs in it.
//! - **A key reused with another type** no longer panics: a child gets a
//!   fresh identity, and a `ComponentContext::deferred` value starts afresh;
//!   both are reported. A `deferred` key used twice in one render keeps the
//!   first use; the second has no value and is reported.
//! - **A tree that does not settle** is given `Node::MAX_DEPTH` passes in one
//!   render, was three. What is still stale then is reported and rendered by
//!   one more pump; a tree that has not settled by then waits for its next
//!   change. `ComponentTree::unsettled` says whether the last render ended
//!   so, and `HeadlessApp::settle` panics on it, naming the components.
//! - **`ComponentContext::callback`** takes its message type from the
//!   component: drop the turbofish.
//! - **One transaction opens at most 64 windows**, those that opened
//!   windows open included; the rest are refused with
//!   `RenderError::TooManyWindows`.
//! - **The motion preference** is the environment's `REDUCED_MOTION` and
//!   nothing else: `ComponentTree::motion_preference` and
//!   `set_motion_preference` are gone (use `Application`'s),
//!   `ComponentContext::motion_preference` takes `&mut self` and re-renders
//!   its reader when the preference changes, and
//!   `Application::motion_preference` is no longer `const`.
//! - **`CalendarDate`** is always a day that exists: its fields are private
//!   (`year()`, `month()`, `day()`, and the checked constructor), its year
//!   is 1 to `CalendarDate::MAX_YEAR` (9999), and a stored or received date
//!   that is not one fails to deserialize.
//!   Controls are normalized as a node takes them, however it was built, so
//!   a progress of 150 reads back as 100.
//! - **Relationships**: `labelled_by`, `described_by` and `controls` also
//!   take a `ComponentContext::relation_target`, which names a node of the
//!   component that made it from inside a child; `described_by_nodes` and
//!   `controls_nodes` return iterators in place of slices.
//! - **`TreeNode::disabled` and `AccessibleNode::disabled`** say whether the
//!   node is disabled by itself or by an ancestor.
//! - **Shortcut labels** name the host's own keys: a label compared in a
//!   test depends on the host. A component that a server may render asks
//!   `Shortcut::label_for(context.env(&keys::KEY_NAMES))`, the reader's.
//! - **Springs** end within `Easing::SPRING_LIMIT`, whatever their
//!   parameters, easing to the target over the last second before it, and
//!   timelines and `ManualFrameClock` keep nanoseconds.
//! - **Turning on reduced motion** ends what is already running too, on the
//!   next frame, where it would have ended, with one
//!   `Event::AnimationFinished`. An animation that asks to run regardless
//!   still does.
//! - **Tab** goes on from where a removed node stood on the hosts that move
//!   focus themselves. `TreeSnapshot::next_focus` takes a `FocusPlace`, which
//!   the host keeps (`FocusPlace::follow` after each render and focus move).
//! - **Composition** is one session a window, kept by `ComponentTree` for
//!   every host (`Composition` states the rule): it ends in the node it
//!   started in. When focus moves, the text being composed is committed to
//!   that node before its `Event::FocusLost`; a node that no longer takes
//!   text hears `Composition::Cancelled`. Of a node that a render removed,
//!   the component that rendered it hears `Cancelled`, if a word was open, and
//!   `Event::FocusLost`, for any node that had the focus, a button too: no
//!   host but a browser's client modules told it before. A non-empty
//!   `Composition::Committed` is followed by one `Event::TextInput` of the
//!   same text: handle one of them, not both. On GTK, as on Android and in a
//!   browser, only a node whose accessibility role is `TextInput` composes:
//!   an editor drawn under another role still gets its letters there, and no
//!   longer dead keys or CJK text, so give it that role. A backend sends what
//!   its input method says and no `TextInput` of its own for committed text,
//!   and resets its input method on `InputRequest::EndComposition` (a new
//!   variant). Recordings made before this replay as they did: the text
//!   arrives once.
//! - **Native text controls** (a text input, several lines of text, a
//!   spinner, a date picker) hear no `Event::Composition` and no
//!   `Event::TextInput`, on any host: read `Event::TextChanged`. In a browser
//!   an island heard both, the text twice; and since a browser composes only
//!   in its own controls, an island now hears no composition at all.
//! - **Composition needs the focus**: a step for a node that does not have
//!   it is dropped. A host that puts a tree behind UI that is there already
//!   calls `ComponentTree::adopt_focus` or `Application::adopt_focus`; a test
//!   that composes sends `Event::FocusGained` first.
//! - **The inspector** closes a connection that has not presented the token
//!   within the handshake's one deadline, sends an empty line first, or
//!   whose first line is over `inspect::MAX_FIRST_LINE`: send a short
//!   request, such as `hello`, first (`inspect::send_request` does). When all
//!   `inspect::MAX_CONNECTIONS` slots are taken, a new connection takes the
//!   place of the oldest that has not sent the token.
//!
//! # Migration notes (2026-12, `U20c`)
//!
//! A virtual list may be as long as 2^53 pixels, and every item of it is
//! reached by scrolling. A component changes nothing. A host, and what
//! calls the layout engine or the virtual-list types itself, does:
//!
//! - **`LayoutResult::content_sizes` and `scroll_ranges`** hold a
//!   [`ContentSize`] (`u64`), not a `Size`. An offset is a [`ScrollOffset`]
//!   (`u64`), not a [`Point`]: `ScrollOffset::within` keeps it in the range.
//! - **An offset counts from the content's start**, which is the right edge
//!   from right to left. `LayoutResult::physical_rects` reflects a child
//!   within its container's own width, and no longer within its content's: a
//!   host that places them moves them by `ScrollOffset::physical_shift`,
//!   turns a wheel or a drag into an offset by `ScrollOffset::dragged_by`,
//!   and adds `LayoutResult::host_inset` where a view of its own scrolls.
//!   `ScrollOffset::scrolled_by` takes each distance as `impl Into<i64>`: a
//!   coordinate's `i32` as before, or the `i64` that
//!   `VirtualLists::beyond` gives.
//! - **A long virtual list's children count from an origin** near where the
//!   list is scrolled: [`LayoutResult::origin`]. [`VirtualLists`] tells the
//!   engine where that is, so a host reports each scroll to
//!   `VirtualLists::update_ranges` before it lays out again. Draw a
//!   container's children moved by `offset.shift(origin)`, which is minus the
//!   offset wherever the origin is zero: everywhere but in a virtual list past
//!   two million pixels. A host whose own view scrolls sizes its content by
//!   `LayoutResult::host_size`.
//! - **When an origin moves**, a child's rectangle changes and the child
//!   does not: tell [`Timeline::move_position`] and
//!   `AnimatedOverrides::move_position`, and compare its old position
//!   `moved_by` as much, before looking for transitions. `MatchedGeometry`
//!   has a new field, `parent`: move its `from` by what that parent's origin
//!   moved.
//!   To scroll to an item kept realized far from the others, count from the
//!   origin moved by `VirtualLists::beyond` too: its rectangle is held where
//!   a coordinate can say it.
//! - **[`Timeline::transition`]**, asked for a target that a transition is on
//!   its way to, leaves that one going and returns its id. It began a new one
//!   from there, with the whole duration before it.
//! - **[`ExtentCache`], [`VirtualRange::compute`], [`ScrollAnchor`] and
//!   [`VirtualLists`]** take and return offsets and totals as `u64` or
//!   `ScrollOffset`. One item's extent is a `u32` as before.
//! - **A host that places only what changed** asks [`layout::Directions`]
//!   which nodes read, or lie, the other way since it last did: a container
//!   or a window that turns round leaves its descendants' rectangles as they
//!   were, and layout names none of them. Tell it with
//!   `Directions::replaced` of each object the host made anew for an update.
//! - **In a browser**, a page reloaded or returned to has each virtual list
//!   where it was as its island begins, one in a custom element too, but its
//!   items come with the next frame: a script that reads them at `rn:ready`
//!   waits for a `requestAnimationFrame` first. A list that a person
//!   scrolled before its island began stays there.
//!
//! A container that is not a virtual list still ends at `i32::MAX` pixels:
//! each of its children is realized, and that is some 89 million rows.
//!
//! # Migration note (2026-12, `U36b`)
//!
//! - The polite live regions of a window are announced together, at most
//!   once per [`LiveAnnouncements::INTERVAL`] and
//!   [`LiveAnnouncements::TOGETHER`] at a time, the one that has waited
//!   longest first, each with what it says by then; an assertive one waits
//!   for itself only.
//! - A region that appears, is shown again, or becomes live after the
//!   window's first render says its text. It said nothing before, so an
//!   application that added a region empty and filled it a render later
//!   need not. A polite one that comes with the container it is in (a tab's
//!   page, a dialog) or as a row of a virtual list is taken as known: put the
//!   live mode of an error that arrives in a container on that container, or
//!   give it the role [`AccessibilityRole::Alert`].
//! - A region without a name or value says the text of what is in it
//!   ([`AccessibilityTree::live_name_of`]), and nothing of what a person
//!   types there. To leave out part of it (a button), name the region, or
//!   make the text alone the region, in a container that is there before it
//!   or whose role is [`AccessibilityRole::None`]: the `Toast` of
//!   `rustnative-components` does.
//! - What a region last said is not said again until it has said something
//!   else or was empty.
//! - A backend that announces regions itself calls
//!   [`LiveAnnouncements::commit`] after each render, has a timer for
//!   [`LiveAnnouncements::next_deadline`], and starts with a new
//!   `LiveAnnouncements` when it makes a window's native views again.
//!
//! # Migration note (2026-12, `U41b`)
//!
//! A backend whose peer draws the tree elsewhere (a browser) no longer drops
//! what `ComponentTree::take_input_requests` answers:
//! [`InputRequest::caret_areas`] keeps what the peer is to be told of it.
//!
//! # Migration note (2026-12, a component moves the focus)
//!
//! [`InputRequests::focus`] gives a node of the component's own the keyboard. A
//! backend carries [`InputRequest::Focus`] out as a person's Tab, after the
//! render that the same event led to, and leaves it if the focus is not at
//! `from` any more. It gives a key that [`TreeSnapshot::goes_along_rows`]
//! names to the component before it moves the focus or scrolls by it itself.
//!
//! # Migration note (2026-12, a key that is held down)
//!
//! [`Event::KeyDown`] says whether it is `repeated`. A pattern that names each of
//! its fields takes `..`, and what builds one is shorter with
//! [`Event::key_down`]. A backend says what the system tells it, beside
//! [`ComponentTree::repeat_shortcut`], which runs no command for an Enter or a
//! Space that is held down.
//!
//! # Migration notes (2026-12, `U51c`)
//!
//! - **`IntrinsicMeasurer::measure_control`** takes the width the control may
//!   have and the font its style names, as `measure_styled` does: the text of
//!   a check box, a radio button, a switch and a link
//!   ([`Control::wrapping_text`]) wraps in that width, and every control is
//!   measured in the font it is drawn in. A measurer of your own takes both
//!   arguments and passes them on. The default one makes a select, a list
//!   box, a date picker, a spinner and a field of several lines as high as
//!   their lines in that font, and a date picker and a spinner as wide as
//!   the longest they can show; they had one size for every font.
//! - **`IntrinsicMeasurer::measure`** starts a new line at a line break and
//!   answers with the width of the widest line, as
//!   [`DefaultIntrinsicMeasurer`] does now too. A measurer of your own that
//!   takes a text for one line keeps a row's text wider than it need be.
//!   One for a host that cuts off a word wider than its line, where others
//!   break it, says so with `breaks_inside_words`.
//! - **A row too narrow for its children** takes the shortage from those with
//!   text that wraps, the longest first and none below its widest word, and
//!   a column too low for its children takes it from those that scroll. Both
//!   used to overflow. A row or a column with [`Overflow::Scroll`] still
//!   gives its children their natural size and scrolls. A virtual list gives
//!   up its least height too, in a parent lower than that. Only what scrolls
//!   along an axis gives way along it: a row that scrolls sideways keeps its
//!   height.
//! - **A move of the focus scrolls the control into view**, in every
//!   container around it in its own window, whatever moved it: Tab, the
//!   application, an accessibility client. A press scrolls nothing, and so
//!   does a Tab that leaves the focus where it is. (GTK and Android scroll to
//!   the focus themselves, after a press too.) A backend that draws or scrolls
//!   by hand asks [`scroll_into_view`], which takes from each container the
//!   way it reads and [`VirtualLists::beyond`], and [`content_clip`] for what a
//!   container's content is seen through: [`Overflow::Visible`] lets content
//!   past the container's own edge, never past what clips the container.
//! - **`LayoutResult::scroll_ranges`** is zero for a container that does not
//!   scroll: every one but those with [`Overflow::Scroll`]. A host that keeps
//!   an offset within it, and keeps what is left, has none where nothing
//!   scrolls. A container that stops scrolling is at its start, and is there
//!   when it scrolls again; it kept its offset, and drew its content over
//!   what is above it. For how much longer than itself a container's content
//!   is, whatever it does with it, ask [`ContentSize::beyond`] of
//!   `LayoutResult::content_sizes`.
//! - **A panic of [`scheduler::Background`] work on the UI thread** is a
//!   failure of the component its handle came from, contained by that
//!   component's boundary. It used to unwind the pump. After that component
//!   is gone it goes to the application's panic policy, unless the component
//!   went in a pass in which a boundary above it contained a failure: then
//!   it is a part of that failure, and contained.
//! - **A contained panic that fails nothing more** is a line in the error log
//!   ([`log`]): that of a cleanup or an `unmounted` while its component is
//!   taken down for another failure, and that of a task already cancelled.
//! - **A panic in the drop of a component** is a failure of that component, as
//!   one in its `unmounted` is: contained by the boundary above it, once its
//!   parents and siblings that go with it are unmounted too. One in the drop of
//!   a future that has ended is a failure of its task. One in the drop of
//!   anything else the runtime holds for the application and has no more use
//!   for (a message to a component that is gone, the result of a cancelled
//!   task, an effect's dependencies, a provided value) is a line in the error
//!   log ([`log`]). It used to go out of whatever dropped the value, and left a
//!   teardown half done; where another panic was unwinding, it ended the
//!   process.
//! - **Crash reports need a private directory**: where the one given to
//!   [`crash::install_in`] exists and another user owns it or can reach it
//!   (mode `0755`, say), capture is not installed. Let the framework create
//!   it, or give it mode `0700`. [`crash::install`] and `install_in` return a
//!   `Result` that says why capture is off; `install` returned a `bool`.
//!
//! # Migration notes (2026-12, `L3-RP7`)
//!
//! - **A grid with [`Track::Fraction`] tracks that nothing gives a size** is
//!   as large as makes every child in such a track fit, as `fr` is in CSS:
//!   two of one share with a child 100 wide in the first are 100 each. It was
//!   as large as its children together, 100, and then gave each track its
//!   share of that, 50, and cut the child.
//! - **What `Fraction` tracks share is shared to the last pixel**, the first
//!   tracks taking those left over: 100 in three is 34, 33, 33. Each was
//!   rounded down, so up to a pixel a track stayed empty at the grid's end.
//!   A picture of such a grid may move by a pixel or two.
//! - **[`Track::Auto`] tracks grow for a child across several of them**, the
//!   rows a grid adds by itself too, as CSS's do: two such columns whose only
//!   child is 200 wide and lies across both are 100 each. They were empty,
//!   and the child was cut. A grid with such a child may be larger now; a
//!   [`Track::Fixed`] track is not.
//!
//! # Migration note (2026-12, `payload-drop`)
//!
//! [`panic::catch`] and [`panic::catch_async`] return a [`panic::Caught`] for
//! a panic, not the bare payload (`Box<dyn Any + Send>`, the error of
//! `std::thread::Result`): it can be dropped even where the payload's own
//! drop panics. It derefs to the payload, so [`panic::panic_message`] and
//! `downcast_ref` take `&*caught` as before. For
//! `std::panic::resume_unwind(payload)` write `caught.resume()`. Where the box
//! itself is needed there is `caught.into_payload()`, and then a panic of its
//! drop is yours to catch.
//!
//! # Migration note (2026-12, `U46`)
//!
//! [`StateStore::update`] is a new required method: see [`persistence`].
//!
//! # Migration notes (2026-12, `U42`)
//!
//! - **Masked text input**: [`Node::masked`] makes a text input a password
//!   field. `TreeNode::masked` is a new field, and `wire::WireKind::TextInput`
//!   holds a [`node::Field`] (the same JSON as before); a backend draws `TreeNode::shown_text` and tells anyone
//!   else only `TreeNode::told_text`, never the node's `text`. A recording
//!   withholds what is typed into one whatever its policy reveals.
//! - **`Event::WindowCloseRequested`** can be answered:
//!   `WindowRequests::keep_open` leaves the window open, and without it the
//!   window closes, as it did. `WindowRequests::quit` ends the application.
//!   A backend decides by `Application::close_answered` right after the
//!   dispatch, in place of closing the window itself.
//! - **`ClipboardAction::PasteFailed`** says the clipboard could not be
//!   read, which used to arrive as a paste of nothing: a `match` over the
//!   actions needs the arm.
//! - **`InputRequest::SetCaretArea`** (from `InputRequests::set_caret_area`)
//!   says where a node that draws its own text has its caret, for the input
//!   method's windows: a backend's `match` over the requests needs the arm.
//! - **`SecureStorageTraits`** gained `isolated_per_app` and
//!   `max_secret_bytes`; build one with `..Default::default()`.
//! - **`CertificatePins::pin`** takes a `&str` and returns a `Result`: a host
//!   that is not plain (see [`CertificatePins`]) is refused there, where its
//!   pin used never to apply. It takes two digests, of public keys and no
//!   longer of a certificate: the key in use and a backup (CRY-5). See
//!   [`CertificatePins`] for how to make them; the digest of a certificate
//!   matches nothing. [`CertificatePins::lookup`] replaces
//!   `is_pinned` and `allows`, and answers a [`HostPins`]. A client that has
//!   pins refuses to connect to a host that is not plain: write an
//!   internationalized name in its ASCII form. One without pins is as before.
//! - **Virtual elements** nest at most `Node::MAX_DEPTH` levels, as nodes
//!   do; deeper ones are left out.
//!
//! # Migration note (2026-12, hosts)
//!
//! [`ServiceError::kind`] tells a service that is not there
//! ([`ServiceErrorKind::Unavailable`]) from every other failure. A service
//! of your own that finds its platform's part missing answers with
//! [`ServiceError::unavailable`]; [`ServiceError::new`] is as before.
//!
//! # Migration note (2026-12, `U15b`)
//!
//! `RUSTNATIVE_EXIT_AT` does nothing in a release build. A script that ran
//! one with it compiles that build with `--cfg rustnative_scripted_startup`
//! in its rustflags, which a build that ships must not have. A backend asks
//! [`perf::ends_when_interactive`] and does not read the variable.
//!
//! # Migration note (2026-12, `U51`)
//!
//! [`services::origin`] is the one reading of a URL's origin, and
//! [`services::same_origin`] the one comparison, for redirects,
//! [`Grant::Origins`], and `rustnative_data`'s credentials. `https://host` and
//! `https://host:443` are now one origin. A URL with no scheme, or whose host
//! could be read two ways (`user@`, a backslash, a space), has none: a grant
//! neither allows nor names one, and a redirect to or from one carries no
//! credentials.
//!
//! # Migration notes (2026-12, `U51`)
//!
//! - **`AccessibilityTree::name_of`** answers `None` for a text field, slider,
//!   spinner, progress bar, combo box or list that was given no name and no
//!   label. It answered what the control holds, so a slider was called "3",
//!   and something else each time it moved. Name or label the control.
//! - **`Application::take_state_writes` and `StateWrites` are gone.** A
//!   backend that saved persisted state while the application goes on drops
//!   its own thread, counters and pauses. It calls
//!   [`Application::save_when_due`] with [`Clock::now`] after every piece of
//!   work, and once more at the time that answers; its timer is all it owns.
//!   A host that makes its saves itself asks [`Application::next_save`].
//! - **A changed value is saved [`persistence::SAVE_DELAY`] after its first
//!   change**, also while events go on. One the store refuses, or panics
//!   for, is tried again 3 to 4.5 s later, then after pauses that double, up
//!   to 48 s and the same 1.5 s, and holds up no other.
//! - **The radio buttons one container holds itself are one group for the
//!   keyboard**, on every host that moves focus itself:
//!   [`TreeSnapshot::next_focus`] stops at the chosen one, or the first, and
//!   leaves them all. Such a host asks [`TreeSnapshot::next_in_group`] what an
//!   arrow key goes to and chooses, after it dispatched the `KeyDown` and
//!   brought its tree up to what the component made of it.
//!   [`TreeSnapshot::tab_order`] is every stop. Give radio buttons that are
//!   not one choice a container each.
//! - **So are the tabs** (buttons with the role `Tab`) **of a `TabList` and the
//!   buttons of a `Toolbar`.** An arrow key along the bar chooses a tab, with a
//!   `Click`, and only focuses a toolbar's button. `TreeSnapshot::next_radio`
//!   is [`TreeSnapshot::next_in_group`], which takes the window's direction
//!   and gives the event to dispatch, if there is one.
//! - **Of radio buttons that are the items of a virtual list the keyboard
//!   reaches those in view**, which [`VirtualLists::shows`] tells a host: an
//!   arrow key stops at the last of them, as it would otherwise choose one
//!   that nobody sees, and Tab enters at the first when the chosen one is not
//!   built. A person scrolls for the others. A long choice is better a
//!   [`Control::ListBox`] or [`Control::Select`].
//!
//! A negative length in a class or a declaration is ignored for every
//! property but a margin, as a browser ignores it. A negative maximum or
//! minimum size, corner radius or font size was read as 0 before, over any
//! earlier value; write `0` where that is meant. A `calc()` that comes to a
//! negative length is 0, as in a browser.
//!
//! # Migration notes (2026-12, review of core and data)
//!
//! - **A redirect to another host** takes no idempotency key and no owner
//!   (`x-rn-owner`, `x-rn-signed-out`) along, as it takes no credentials
//!   ([`services::is_origin_header`]). A write that is redirected to another
//!   host is one the client cannot repeat safely: give the client that host.
//! - **The inspector listens on loopback only**, in a debug build too:
//!   `Application::enable_inspection` and `RUSTNATIVE_INSPECT` refuse an
//!   address that another machine could reach. Forward the port instead
//!   (`ssh -L`, `adb forward`).
//! - **A tree on the wire** nests at most [`wire::WireNode::MAX_DEPTH`] (60)
//!   levels, the most its reader takes. `WireNode::from_node` leaves out what
//!   is deeper, a server component answers `500` for it, and a Live session
//!   says so in its log. A client used to refuse the whole answer.
//!
//! # Migration notes (2026-12, typed errors)
//!
//! No public function answers with a text for an error any more. Each says
//! what it said, so a caller that only shows the error calls `to_string`.
//!
//! - **[`AppError`]** is an error of the application's own code, with its
//!   type and its cause: `?` makes one of every error, `.into()` of a text.
//!   It is no `Error` itself, so `?` does not turn one into a
//!   `Box<dyn Error>`: let such a function (a `main`) return an `AppError`.
//! - **[`ServiceError::with_source`]** and **[`ServiceError::from_error`]**
//!   keep the error that a service's failure came from. Two are equal
//!   when their messages are, as before.
//! - **[`app_id::check`]** answers an `AppIdError`,
//!   **[`panic::guarded`]** a `Panicked` with the panic's `message`,
//!   **[`Application::apply_style_file`]** the style crate's `StyleErrors`,
//!   and **[`ComponentTree::edit_component`]** an [`EditError`].
//! - **[`i18n::Catalogues`]** answers an `i18n::CatalogueErrors`: `errors()`
//!   has each one's locale, line and message. A line that does not parse is
//!   shown as `pl.ftl:3: …`, as the other problems were, not `pl.ftl line 3: …`,
//!   and two catalogues for one locale as `pl.ftl: two catalogues …`.
//!
//! # Migration notes (2026-12, `U51`): lengths that cannot be negative
//!
//! - **[`EdgeInsets`] holds `u32`s**: a negative padding does not compile.
//!   One that is computed says what it is below zero:
//!   `EdgeInsets::all(wide.saturating_sub(8))`.
//! - **A gap is a `u32`** too, in `ColumnStyle`, `RowStyle` and `GridStyle`,
//!   and so are the bounds `Constraints`' setters take, the bar's width a
//!   backend answers from `IntrinsicMeasurer::scroll_gutter`, and
//!   `GestureConfig::slop`.
//! - **A stroke's width** is read with `Paint::line_width` and set with
//!   `Paint::stroke_width`: the field could be given a negative one.
//!   `VisualStyle::shadow` cuts a layer's negative blur to 0.
//! - **A margin is a [`Margin`]** of `i32`s, `LayoutStyle::margin`'s field
//!   included. The builder takes `EdgeInsets` as before, for a margin that is
//!   not negative; `EdgeInsets::all(-4)` becomes `Margin::all(-4)`. It takes
//!   `impl Into<Margin>`, so it is no `const fn` any more: a `const` layout
//!   sets the field.
//! - **What was stored or is sent** is read as before, a negative padding, gap
//!   or bound as 0, and written in the same form.
//!
//! # Migration notes (2026-12, `U51`): a run owns its application
//!
//! [`Platform::run`] takes the application itself and not a borrow of it:
//!
//! - **An application** writes `platform.run(application)?`, and most often
//!   `let application` without the `mut`. `?` goes on as it did into
//!   `Box<dyn Error>` and into the backend's own error. `Box<dyn Error +
//!   Send + Sync>` takes the latter alone, as an application stays on its
//!   thread: `.map_err(RunError::into_error)?`.
//! - **After a run** the application is gone, on every backend. On Android
//!   an empty one was left in its place, on others one whose windows were
//!   closed. Who needs it afterwards runs the loop: `with_external` on
//!   Windows and Linux, `Session` in a terminal, `HeadlessApp` in a test.
//! - **A `match` on the error** goes by [`RunError::error`] or `into_error`.
//!   [`RunError::Refused`] has the application, for another platform.
//! - **A backend of your own** changes two things: `run`'s signature, and
//!   each `return Err(..)` for a start it refuses, which becomes
//!   `Err(RunError::refused(application, error))`. A `?` on its own error
//!   stays, and says that the application had begun. Implement
//!   `From<RunError<Self>>` for the error where callers use `?` into it.
//! - **`Application::take`** is gone. A backend that keeps the application
//!   has it already; one that shows it where another host may have had it
//!   calls [`Application::adopt_focus`] with `None` for each window.
//!
//! # Migration note (2026-12, what a parent sets on a child)
//!
//! - **What a component sets on the output of a child it composes lasts**
//!   (`context.child::<PayForm>("pay").disabled(self.sending)`) until it
//!   renders again, however often the child renders alone. Before, the
//!   child's next render took it away. A component that set something only
//!   until then has to render again and set something else.
//! - **[`RenderCause::Child`]** is a new variant: the component renders because
//!   such a child gave another root. Also where nothing was set: for a child
//!   whose output it had handed to another child, or which had given what it
//!   was handed as its own output, and whose root has another key now. A
//!   `match` on every cause needs an arm for it.
//!
//! # Documentation coverage
//!
//! Every public item — including individual struct fields and enum
//! variants, not just the types that contain them — carries a doc comment,
//! enforced permanently by `#![deny(missing_docs)]` below (standards audit
//! P2.23, completed in full: an earlier pass documented every type but left
//! the lint itself un-enabled, deferring roughly 380 field/variant-level
//! warnings as a "legitimate, bounded follow-up"; that follow-up is done,
//! and the lint is now `deny` rather than `warn` so it cannot silently
//! regress).
#![deny(missing_docs)]
#![forbid(unsafe_code)]
// `allow`, not `expect`, so the line stays quiet once clippy stops misfiring.
#![cfg_attr(
    target_os = "android",
    allow(
        clippy::missing_const_for_thread_local,
        reason = "every thread_local! here already has a const initializer; on Android the macro                   expands to the OS-key fallback and clippy misreports it"
    )
)]

/// The markup syntax: elements with typed attributes, nested children, and
/// Rust in braces, evaluating to a [`Node`] (`PLAN.md` 2.9).
///
/// | Markup | Builder |
/// |---|---|
/// | `<Column key="k" padding={p}>…</Column>` | `Node::column_with_layout("k", children, LayoutStyle::default(), ColumnStyle::default().padding(p))` |
/// | `<Label key="k" text="Hi" width={w} />` | `Node::label_with_layout("k", "Hi", LayoutStyle::default().width(w))` |
/// | `disabled`, `hidden` | `.disabled(true)`, `.hidden(true)` |
/// | `accessibility={a}` (any `with_*` modifier) | `.with_accessibility(a)` |
/// | `..{f}` | `f(node)` — any `FnOnce(Node) -> Node` |
/// | `{expr}` in child position | a `Node`, or anything iterable over `Node`s |
/// | `if`/`else`, `match`, `for`, `<>…</>` | the same Rust control flow over children |
/// | `<Screen key="s" prop={v} />` | `context.child_with_props::<Screen, _>("s", Props { prop: v }, Screen::new)` |
///
/// Builder:
///
/// ```
/// use rustnative_core::{ColumnStyle, EdgeInsets, LayoutStyle, Node};
///
/// let items = ["one", "two"];
/// let builder = Node::column_with_layout(
///     "list",
///     items.iter().map(|item| Node::label(*item, *item)),
///     LayoutStyle::default(),
///     ColumnStyle::default().padding(EdgeInsets::all(8)),
/// );
/// # let _ = builder;
/// ```
///
/// Markup (in a `.rsx` file, the same element with no `rsx!` around it):
///
/// ```
/// use rustnative_core::{EdgeInsets, Node, rsx};
///
/// let items = ["one", "two"];
/// let markup: Node = rsx! {
///     <Column key="list" padding={EdgeInsets::all(8)}>
///         for item in items {
///             <Label key={item} text={item} />
///         }
///     </Column>
/// };
/// # let builder = rustnative_core::Node::column_with_layout(
/// #     "list",
/// #     items.iter().map(|item| Node::label(*item, *item)),
/// #     rustnative_core::LayoutStyle::default(),
/// #     rustnative_core::ColumnStyle::default().padding(EdgeInsets::all(8)),
/// # );
/// assert_eq!(markup, builder);
/// ```
#[cfg(feature = "markup")]
pub use rustnative_macros::rsx;

// Lets `rsx!` expansions (which name `::rustnative_core`) work inside this
// crate's own tests as they do in every other crate.
extern crate self as rustnative_core;

/// Declares a module written in a `.rsx` file, which
/// `rustnative_build::compile_rsx()` lowered into `OUT_DIR`: the markup
/// counterpart of `mod name;`.
///
/// ```ignore
/// rustnative_core::rsx_mod!(inbox); // src/inbox.rsx
/// ```
///
/// A file in a directory under `src` names the directory, relative to
/// `src`, whichever module declares it:
///
/// ```ignore
/// rustnative_core::rsx_mod!(pub inbox in "screens/mail"); // src/screens/mail/inbox.rsx
/// ```
#[macro_export]
macro_rules! rsx_mod {
    ($(#[$attribute:meta])* $visibility:vis $name:ident) => {
        $(#[$attribute])*
        $visibility mod $name {
            include!(concat!(env!("OUT_DIR"), "/rsx/", stringify!($name), ".rs"));
        }
    };
    ($(#[$attribute:meta])* $visibility:vis $name:ident in $directory:literal) => {
        $(#[$attribute])*
        $visibility mod $name {
            include!(concat!(env!("OUT_DIR"), "/rsx/", $directory, "/", stringify!($name), ".rs"));
        }
    };
}

/// Declares the module `rustnative_build::compile_messages()` generated from
/// `locales/*.ftl` (`PLAN.md` Milestone 46): `messages::catalogues()` and
/// one typed function per message.
///
/// ```ignore
/// rustnative_core::messages_mod!();
/// // Node::label("count", messages::inbox_count(n))
/// ```
#[macro_export]
macro_rules! messages_mod {
    () => {
        /// The application's messages, generated from `locales/*.ftl`.
        pub mod messages {
            include!(concat!(env!("OUT_DIR"), "/messages.rs"));
        }
    };
}

/// Utility classes — the vocabulary of Tailwind CSS v4.1.13 — compiled
/// into a [`style::DeclarationSet`] (`PLAN.md` 2.14, Milestone 58).
///
/// An unknown class is a compile error naming the nearest one; a class
/// setting a property the target's backend cannot realize (a shadow, on
/// Windows) is a compile error for that target, at the class. Tokens and
/// project utilities come from the crate's `app.css` (or the file
/// `rustnative.toml`'s `[style] file` names) over the default theme.
///
/// The two spellings of one style, which resolve to the same node:
///
/// ```
/// use rustnative_core::{Application, Color, Node, Size, Theme, VisualStyle, Window, classes};
/// use rustnative_core::{Component, Event};
///
/// struct Card;
/// impl Component for Card {
///     type Props = ();
///     type Message = ();
///     fn new((): ()) -> Self { Self }
///     fn props(&self) -> &() { &() }
///     fn set_props(&mut self, (): ()) {}
///     fn view(&self) -> Node {
///         Node::column("card", [
///             Node::label("utility", "Utility").with_class(classes!("text-white bg-[#1e90ff] rounded-[6px]")),
///             Node::label("typed", "Typed").with_style(
///                 VisualStyle::new()
///                     .foreground(Color::rgb(255, 255, 255))
///                     .background(Color::rgb(0x1e, 0x90, 0xff))
///                     .border_radius(6),
///             ),
///         ])
///     }
///     fn update(&mut self, _: Event) {}
/// }
///
/// let application = Application::new(Card, Window::new("Card", Size::new(200, 100)));
/// let Node::Column(card) = application.view() else { unreachable!() };
/// assert_eq!(card.children()[0].visual_style(), card.children()[1].visual_style());
///
/// // The same classes in markup:
/// let markup = rustnative_core::rsx! { <Label key="utility" text="Utility" class="text-white bg-[#1e90ff] rounded-[6px]" /> };
/// assert_eq!(markup.declarations(), Node::label("utility", "Utility")
///     .with_class(classes!("text-white bg-[#1e90ff] rounded-[6px]")).declarations());
/// ```
#[cfg(feature = "markup")]
pub use rustnative_macros::classes;

/// A declaration block — `padding: 1rem; color: var(--color-red-500)` —
/// compiled into a [`style::DeclarationSet`], with the same checks as
/// [`classes!`]. The markup spelling is `style="…"` with a string.
#[cfg(feature = "markup")]
pub use rustnative_macros::styles;

/// The theme `rustnative_build::compile_styles()` compiled from the
/// project's `app.css`: the default theme with the file's tokens over it.
///
/// ```ignore
/// let application = Application::new(App::new(()), window);
/// application.set_theme(rustnative_core::app_theme!());
/// ```
#[macro_export]
macro_rules! app_theme {
    () => {
        include!(concat!(env!("OUT_DIR"), "/app_theme.rs"))
    };
}
pub mod accessibility;
pub mod affinity;
pub mod animation;
pub mod api_schema;
pub mod app_id;
pub mod application;
pub mod capability;
pub mod clock;
pub mod command;
pub mod component;
mod contracts;
pub mod control;
pub mod crash;
pub mod dev;
mod env;
pub mod environment;
mod error;
pub mod event;
mod extents;
#[doc(hidden)]
pub mod format;
pub mod fs;
mod geometry;
pub mod grant;
pub mod graphics;
pub mod handle;
mod host_content;
pub mod i18n;
pub mod identity;
mod idioms;
pub mod industrial;
pub mod input;
pub mod inspect;
mod kind;
pub mod layout;
pub mod lifecycle;
pub mod listen;
pub mod localization;
mod lock;
pub mod log;
pub mod menu;
mod motion;
pub mod navigation;
pub mod node;
pub mod pace;
pub mod package;
pub mod panic;
pub mod perf;
pub mod permission;
pub mod persistence;
pub mod platform;
pub mod preview;
pub mod product;
pub mod reconcile;
pub mod scheduler;
pub mod secret;
mod semantics;
pub mod server_fn;
pub mod services;
pub mod state;
pub mod style;
pub mod surfaces;
pub mod teardown;
mod text_profile;
pub mod virtualization;
pub mod window;
pub mod wire;

pub use accessibility::{
    AccessibilityTree, AccessibleNode, Announcement, LiveAnnouncements, Relation,
};
pub use affinity::{ThreadAffinity, UiThread};
pub use animation::{
    AnimatedOverrides, Finished, Frame, FrameClock, ManualFrameClock, MatchedGeometry,
    NodeOverrides, TickOutput, Timeline, TransitionRequest, matched_geometry, matched_geometry_of,
};
pub use application::Application;
pub use capability::{Capability, PlatformCapabilities, SurfaceKind};
pub use clock::{Clock, ManualClock, SystemClock};
pub use command::{Command, CommandId, CommandRegistry, KeyNames, Shortcut};
pub use component::{
    AnimationRequest, AnimationRequests, Callback, Component, ComponentContext, ComponentHost,
    ComponentTree, Deferred, EditError, EffectCleanup, EffectContext, Failure, InputRequest,
    InputRequests, Pure, PureComponent, RenderCause, RenderError, RenderRecord, WindowRequests,
};
pub use contracts::{
    CertificatePins, HostPins, HttpRequest, HttpResponse, HttpService, Method, Redirects,
    ServiceError, ServiceErrorKind, subject_public_key_info,
};
pub use control::{CalendarDate, Control};
pub use environment::{
    Breakpoint, ColorScheme, Contrast, EnvKey, EnvValue, Environment, Locale, PointerPrecision,
    Posture, Preference, PreferenceKey, SizeClass, SizeClasses, WindowMode, keys,
};
pub use error::AppError;
pub use event::{BackEdge, BackPhase, Event, SharedContent, SharedItem};
pub use extents::{Axis, ExtentCache, ItemExtent, ScrollAnchor, VirtualListStyle, VirtualRange};
pub use geometry::{
    Alignment, ColumnStyle, Constraints, ContentSize, EdgeInsets, GridPlacement, GridStyle,
    LayoutDirection, LayoutStyle, Margin, Overflow, Point, Rect, RowStyle, ScrollOffset,
    ScrollPort, Size, SizeMode, Track, content_clip, scroll_into_view,
};
pub use grant::{Grant, GrantSet, Granted, ScopedServices};
pub use graphics::{
    DrawCommand, DrawList, ImageData, ImageError, Paint, Path, PathSegment, RectF, SurfaceId,
    Transform2D, Vec2,
};
pub use handle::{Live, NativeHandle, StaleHandle, Unchecked};
pub use host_content::{HostContent, host_content};
pub use identity::{ComponentId, NodeId, WindowId};
pub use idioms::Idioms;
pub use input::{
    ClipboardAction, Composition, Cursor, DragData, DropEffect, GamepadAxis, GamepadButton,
    GamepadInput, GamepadPoller, GamepadSource, GamepadState, Gesture, GestureConfig,
    GestureConflict, GesturePhase, GesturePolicy, GestureRecognizer, InputInterest, KeyCode,
    KeyModifiers, PointerButton, PointerButtons, PointerEvent, PointerKind, PointerPhase, Scalar,
    WheelDelta, WheelRemainder, Winner, arbitrate,
};
pub use kind::NodeKind;
pub use layout::{
    DefaultIntrinsicMeasurer, IntrinsicMeasurer, LayoutCache, LayoutEngine, LayoutInvalidation,
    LayoutResult, MeasuredItem,
};
pub use lifecycle::{Lifecycle, WindowLifecycle, WindowPresentation};
pub use menu::{MenuBar, MenuItem};
pub use motion::{
    AnimatedProperty, AnimatedValue, Animation, AnimationId, AnimationOwner, Easing, Fill,
    MotionPreference, ReducedMotion, Repeat, Transition,
};
pub use navigation::{
    EntryId, NavigationCommand, NavigationEntry, NavigationStack, Navigator, Route, RouteError,
    RouteParams, Router,
};
pub use node::{
    Button, Canvas, Children, ChildrenIter, Column, ControlNode, IntoChildren, Label, Node,
    NodeTransition, Row, Surface, SurfaceContent, TabBar, Tabs, TextInput, TreeError,
};
pub use panic::{PanicAction, PanicPolicy, PanicReport};
pub use permission::{FixedPermissions, Permission, PermissionService, PermissionState};
pub use persistence::{MemoryStateStore, Persisted, StateChange, StateStore};
pub use platform::{Platform, RunError, UnsupportedPlatform};
pub use reconcile::{FocusPlace, TreeDiff, TreeNode, TreeOp, TreeSnapshot};
#[cfg(feature = "threads")]
pub use scheduler::TokioExecutor;
pub use scheduler::{
    Background, Executor, ExecutorHandle, HostExecutor, HostWake, LocalBoxedTask, LocalExecutor,
    LocalPool, ManualExecutor, Offloaded, Priority, Resumed, Scheduler, SleepFuture, Supervised,
    SupervisionPolicy, SuspendRule, TaskFailure, TaskHandle, TaskId, TaskScope,
};
pub use semantics::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, AccessibleValue,
    CheckedState, LiveRegion, RelationTarget, VirtualElement,
};
pub use services::{
    ClipboardService, FileDialogKind, FileDialogRequest, FileDialogService, MemoryClipboard,
    MemoryStorage, Services, StorageService, SystemService, UrlPolicy,
};
pub use state::{Derived, Store, StoreSnapshot};
pub use style::{
    Color, ComponentStyle, ControlState, DeclarationSet, HostPalette, HostRole, ResolvedStyle,
    ShadowLayer, StateStyles, StyleCapabilities, StyleOverride, StyleProperty, StyleSupport,
    StyleValue, Theme, TokenTable, Typography, UnitMapping, VisualStyle,
};
pub use teardown::{Restoration, TeardownPolicy};
pub use text_profile::{Script, TextProfile, UnsupportedText};
pub use virtualization::VirtualLists;
pub use window::{Window, WindowState};

//! The Web backend of Rust Native (`PLAN.md`, Web milestones A–K).
//!
//! All application code that runs on a server is Rust; the browser receives
//! HTML, CSS, and JavaScript the framework emits at compile time, plus a
//! WebAssembly module for each subtree that opts into one. This crate is the
//! browser's side of that division:
//!
//! - [`dom`] realizes the tree as semantic elements (milestone B);
//! - [`css`] states the layout and style model in CSS (milestone C);
//! - [`html`] writes the elements as HTML, and [`page`] renders a page for a
//!   request — whole, streamed ([`pending`](mod@pending)), or partially prerendered —
//!   with its islands, forms ([`form`]), and live subtrees ([`live`])
//!   (milestone H);
//! - [`svg`] and [`png`] carry drawn and pixel content into the document.
//!
//! ```
//! use rustnative_core::{Node, Theme};
//!
//! let view = Node::column("notes", [Node::label("title", "Notes"), Node::button("add", "Add")]);
//! let rendered = rustnative_web::render(&view, &Theme::default());
//! assert!(rendered.html.starts_with("<div id=\"notes\" class=\"rn rn-col"));
//! assert!(rendered.html.contains("<button type=\"button\" id=\"add\""));
//! assert!(rendered.css(&Theme::default()).contains(".rn-col{display:flex;flex-direction:column"));
//!
//! // The same view in markup renders the same document:
//! let markup = rustnative_core::rsx! {
//!     <Column key="notes">
//!         <Label key="title" text="Notes" />
//!         <Button key="add" text="Add" />
//!     </Column>
//! };
//! assert_eq!(rustnative_web::render(&markup, &Theme::default()), rendered);
//! ```
//!
//! Server-only code stays on the server at compile time (`C05-2`): a
//! `#[server]` function's definition is there for every caller, but its body
//! exists only with the crate's `server` feature, so a build of the client
//! side cannot reach it.
//!
//! ```
//! #[rustnative_web::server]
//! pub async fn add_one(value: i32) -> Result<i32, String> {
//!     Ok(value + 1)
//! }
//!
//! use rustnative_core::server_fn::ServerFn;
//! assert_eq!(AddOne::PATH, "add_one");
//! ```
//!
//! ```compile_fail
//! #[rustnative_web::server]
//! pub async fn add_one(value: i32) -> Result<i32, String> {
//!     Ok(value + 1)
//! }
//!
//! // error[E0425]: cannot find function `add_one` in this scope
//! let _ = add_one(1);
//! ```
//!
//! # Migration notes
//!
//! From the versions before `web-cross-size`: a page lays out what its
//! container has too little room for as the engine does.
//!
//! - **A child is capped at what its parent offers it**, margins taken off,
//!   where it has a natural size too and beside a maximum of its own. A row or
//!   column in a narrower column no longer grows with content that cannot get
//!   narrower: that content runs past its edge, where a container
//!   that clips (the default) cuts it. Give it `Overflow::Scroll` where all of
//!   it is to be reached.
//! - **A child that fills its parent up to a maximum of its own** sits where
//!   the parent aligns it, in the middle under `Alignment::Center`; it was at
//!   the start.
//! - **In a row too narrow for its children, text wraps**: a label, a link, and
//!   the text beside a check box, a radio button or a switch give way down to
//!   their widest word. Where a short text beside a long one is to stay whole,
//!   give it a minimum or a fixed width that it fits in.
//! - **A column that scrolls gives way in one too low for it** and scrolls; it
//!   was as high as its content.
//! - `max-w-*` and `max-h-*` are in the node's own class (`n…`), no longer in
//!   its set's (`d…`): [`css::is_contextual`] says so.
//!
//! From the versions before layer-solidity `web-hosts`:
//!
//! - **A WebAssembly module's address carries the hash of its contents**
//!   ([`wasm::module_file`]), as a client module's does, and is served
//!   `immutable`; `/_rn/w/{name}.wasm` answers no more. A static site
//!   gives each module to [`export::Site::wasm_module`]: `rustnative build web`
//!   no longer copies them into the export itself. An application that
//!   builds a [`PageContext`] itself and serves modules gives it their files
//!   ([`PageContext::wasm`], a new field).
//! - **An installed application's drawn icons are at
//!   `/_rn/icon-{size}.{hash}.png`** ([`pwa::Pwa::drawn_icons`]), where the
//!   manifest names them; `/_rn/icon-192.png` and `/_rn/icon-512.png` answer
//!   no more.
//! - **A WebAssembly subtree's component reads what the browser is like**
//!   (`keys::COLOR_SCHEME`, `REDUCED_MOTION`, `CONTRAST`, `POINTER`,
//!   `WINDOW_WIDTH`, `SIZE_CLASS`), where it read the defaults, and
//!   `keys::CAPABILITIES` is what a module can do: HTTP, storage, the
//!   clipboard, its input and its drawing, also in the page's markup.
//! - **A module starts in the page's language and direction.** A module and the
//!   page it runs on are of one build, so both sides change together.
//!
//! From the versions before the typed errors (2026-12):
//!
//! - [`fonts::Font::subset`] and `face` return a [`fonts::FontError`], and
//!   [`request::form_pairs`], `from_pairs` and `query_as` a
//!   [`request::FormError`].
//! - **A capability's reply has a [`capability::CapabilityError`]** where it
//!   had a `String`: `Unavailable`, `Status(404)` for an answer that is no
//!   success, or `Failed` with what the platform said. `to_string` gives a
//!   text as before. Client logic can no longer `unwrap` such a reply;
//!   `match` on it. A capability the browser has not got now says what it
//!   says natively, "this capability is not available on this platform".
//!
//! From the versions before layer-solidity U41b:
//!
//! - **A focusable node with the accessibility role `TextInput` that is no
//!   text control hears `Event::Composition` and `Event::TextInput`** in a
//!   browser, where it heard keys only. An editor that inserts the character
//!   of each `KeyDown` inserts it twice if it takes `TextInput` as well: take
//!   text from `TextInput`, and only commands from `KeyDown`.
//! - **Its `Backspace` must remove one character as a person counts them** (an
//!   extended grapheme cluster): a keyboard that replaces what it typed is
//!   heard as a `Backspace` for each, and then the new text. One that removes
//!   a `char` leaves part of an accented letter or an emoji behind.
//! - Arrows, Home, End, Page Up and Page Down, Enter, Backspace, Delete and
//!   Ctrl+A in such a node no longer do what the browser does with them.
//! - `Effects::set_caret_area` is new, and a WebAssembly or Live component's
//!   `InputRequests::set_caret_area`, which was dropped, moves the input
//!   method's candidates.
//!
//! From the versions before layer-solidity U41:
//!
//! - **Effects answer with a `Result`.** `store`, `db_put` and `cache_put`
//!   take a reply, `FnOnce(Result<(), CapabilityError>) -> M`; `load`,
//!   `db_get`, `cache_get` and `open_file` answer
//!   `Result<Option<_>, CapabilityError>`, where
//!   `Ok(None)` is "nothing there" and `Err` says why it could not be told
//!   (a full or refused storage, a value of another type, a capability this
//!   platform has not).
//! - **A form's fields post under their component's path in the form**
//!   ([`form`]): `fields.save` for the `save` of the child keyed `fields`,
//!   which posted under a name such as `3~save`. Handlers that read such
//!   names read the path now; a field of the form's own component is `save`
//!   as before, and a submit button's value is its key, `save`, in both.
//! - **[`page::Shell::html`] takes the response's nonce**, so a shell kept
//!   between requests never repeats one.
//! - **[`image::ImageStore`] is bounded** ([`image::STORE_BYTES`], or
//!   [`image::ImageStore::with_limit`]): `add` takes the page's assets
//!   prefix and answers `None` for an image that cannot be a file, which the
//!   page then carries inline, or [`image::ImageFiles`], which keep the files
//!   while anything (a prerendered shell) holds them.
//! - **A live subtree's images have addresses too**, on its page and in its
//!   session's frames: [`live::encode`] takes a third argument,
//!   [`live::LiveImages`] or `None`, and [`dom::Marks`] a new field, `live`.
//! - **An image's address is the SHA-256 of its pixels and size**, the same
//!   whatever was stored before it. Addresses an earlier build gave are
//!   answered 404: a page kept from one shows its images again once it is
//!   loaded again. Exports write the new files and remove the old ones.
//! - **Every page says which build it is of**, `data-rn-build` on `<html>`:
//!   [`PageContext::build`], a new field, which an application that builds a
//!   `PageContext` itself without `..Default::default()` has to give.
//! - **[`element::CustomElement::new`] panics** when the default state does
//!   not serialize as named fields, instead of making an element that loses
//!   its attributes.
//! - **[`export`] refuses, before it writes anything,** a path outside its
//!   folder, two files a disk that ignores case would make one, a device's
//!   name (`con`), and a folder reached through a link; and it removes the
//!   files the last export wrote that this one does not (never one it did not
//!   write, and none through a link). `_rn/report.json` and `_rn/export.lock`
//!   are its own names, and a second export into a folder while one is
//!   writing there is refused (`ErrorKind::WouldBlock`; [`export::Site::export`]
//!   says where nothing can tell). The empty `_rn/export.lock` that stays
//!   on Windows, macOS and the BSDs need not be deployed.
//! - **A topic's `reply` runs in the component's own task**
//!   ([`client::Effects::subscribe`]), not inside `publish`, so it may use
//!   the topics itself; what it answers arrives a moment later than before.
//! - **The runtime no longer exports `charCount` and `sortBy`**, which nothing
//!   translated used: `[...text].length` and `array.sort(compare)`.
//! - **State kept in a browser is read only by a component whose fields
//!   have the same names and types.** State an older build kept is dropped
//!   once, and the component starts from its default.
//! - **A page writes a `Persisted` component's state only after a change in
//!   that page.** It wrote it after every render, also as it was hidden or
//!   left: a start value is not in `localStorage` any more until something
//!   changes, and a page that is only looked at replaces nothing.
//! - **A page of another build is loaded whole** instead of being swapped
//!   into the running runtime. A server without `ServerApp::version` is told
//!   apart only by its runtime and the client modules two pages share. A version the server keeps refusing reloads a
//!   page once, then the call fails.
//! - **A live subtree hands over to its client module only when its
//!   `LiveApp::handoff` gives a state** (`docs/sync.md`); before, `Auto`
//!   mode handed over whatever the session held.
//! - **In client logic, `str::parse` of a whole number a browser cannot
//!   hold exactly** (past 2^53 - 1) is an `Err` rather than a panic.
//! - **Reports quote no value.** [`client::StateError`]'s text no longer
//!   names the number, a mismatch (`rn:mismatch`) says only where the page
//!   differs, and the error of an answer or a kept value that is no JSON is
//!   "it is not JSON".
#![deny(missing_docs)]
// Only the browser exports (`wasm`, unmangled names on `wasm32`) need
// `unsafe_code`, with their own `#[allow]`.
#![deny(unsafe_code)]

pub mod answers;
pub mod capability;
pub mod client;
// The page's style sheet is the framework's own: this crate's tests reach it.
#[doc(hidden)]
pub mod css;
pub mod dom;
pub mod element;
pub mod export;
pub mod fonts;
pub mod form;
pub mod hash;
pub mod head;
pub mod html;
pub mod image;
pub mod jsnode;
pub mod live;
pub mod mappers;
pub mod page;
pub mod pending;
pub mod png;
pub mod pwa;
pub mod request;
pub mod runtime;
pub mod svg;
#[doc(hidden)]
pub mod traits;
#[allow(
    unsafe_code,
    reason = "the module exports unmangled functions the browser runtime calls by name"
)]
pub mod wasm;

pub use answers::capabilities;
pub use client::{Client, ClientLogic, ClientModule, Effects};
pub use head::Head;
pub use html::SafeUrl;
pub use page::{Page, PageContext, Strategy};
pub use pending::pending;
pub use request::{HostLimits, RequestInfo, request};
/// Client logic compiled to JavaScript: see [client](mod@client).
pub use rustnative_web_macros::client;
/// A typed server function from one `async fn`; see `rustnative_webgen::server`.
pub use rustnative_web_macros::server;

use rustnative_core::{Node, Theme};

/// A tree rendered for the browser: its markup and the rules it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The root element as HTML.
    pub html: String,
    /// The rules the markup's classes name.
    pub sheet: css::StyleSheet,
}

impl Rendered {
    /// The complete stylesheet for this markup under `theme`: the base
    /// rules, the theme's, the tokens referred to, and the collected rules.
    #[must_use]
    pub fn css(&self, theme: &Theme) -> String {
        self.sheet.css(theme)
    }
}

/// Renders `view` as the page's root, with element ids unprefixed.
///
/// `view` should be a tree's unresolved output
/// ([`rustnative_core::ComponentTree::unresolved_view`]): the browser
/// evaluates declarations' conditions itself.
#[must_use]
pub fn render(view: &Node, theme: &Theme) -> Rendered {
    let _ = theme;
    let mut sheet = css::StyleSheet::new();
    let element = dom::Realizer::new(&mut sheet, "", view).root(view);
    Rendered { html: html::render(&element), sheet }
}

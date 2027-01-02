//! The style spellings of Rust Native (`PLAN.md` 2.14 and Milestone 58).
//!
//! The resolved style is the model, and it has two spellings: the typed
//! properties a builder chain sets (`VisualStyle`, `LayoutStyle`, …), and
//! the declaration vocabulary with the utility classes above it. This crate
//! owns the second: its vocabulary, its parse, its lowering, and its
//! diagnostics. The `classes!`/`styles!` macros, `rustnative_build`'s
//! `compile_styles()`, and the CLI link it, so all three accept exactly the
//! same language; `rustnative-core` re-exports the model and resolves it.
//!
//! ```text
//! utility classes      p-4  bg-blue-500  hover:bg-blue-500/90  md:w-64  dark:…
//!         │            compiled at build time; unknown class = error
//!         ▼
//! declarations         padding: 1rem;  background-color: var(--color-blue-500);
//!         │            values, units, calc(), colour functions, token references
//!         ▼
//! typed properties     the same values a builder chain sets directly
//! ```
//!
//! The utility vocabulary is **Tailwind CSS v4.1.13**'s ([`TAILWIND_VERSION`]),
//! over its vendored default theme (`VENDORED.md`). What it covers, and the
//! typed property each utility sets:
//!
//! | Utilities | Property |
//! |---|---|
//! | `p-*` `px-*` `py-*` `pt-*` `pb-*` `ps-*` `pe-*` (`pl-*`/`pr-*` as start/end) | padding |
//! | `m-*` `mx-*` `my-*` `mt-*` `mb-*` `ms-*` `me-*`, negatives | `LayoutStyle::margin` |
//! | `w-*` `h-*` `size-*` (spacing scale, `auto`, `full`, `[…]`) | `LayoutStyle::width`/`height` |
//! | `min-w-*` `min-h-*` `max-w-*` `max-h-*` | `Constraints` |
//! | `gap-*` | a container's gap |
//! | `items-*` / `self-*` | alignment |
//! | `overflow-*` | a container's overflow |
//! | `bg-*` `text-*` `border-*` (colour, `/NN` opacity, `[…]`) | background, foreground, border colour |
//! | `text-xs` … `text-9xl` | font size |
//! | `font-thin` … `font-black`, `font-sans`/`serif`/`mono` | font weight, family |
//! | `rounded`, `rounded-*` | corner radius |
//! | `shadow`, `shadow-*` | shadow |
//! | `opacity-*` | opacity |
//! | `hidden`, `block`, `flex` | visibility |
//!
//! Variants: `hover:` `focus:` `focus-visible:` `active:` `disabled:` (state
//! styles, visual properties only), `dark:`, `sm:` `md:` `lg:` `xl:` `2xl:`
//! and `min-[…]:`, `rtl:` `ltr:`, `motion-reduce:` `motion-safe:`,
//! `pointer-coarse:` `pointer-fine:`, and a project's `@custom-variant`s.
//! Refused, each with a diagnostic naming the reason: relational variants
//! (`group-*`, `peer-*` — selector matching), container queries (deferred),
//! a container's axis (`flex-row` — it is the element), border widths and
//! per-side or per-corner values (no typed property), and the cascade's
//! keywords.
//!
//! Which of two declarations wins where both hold is the same on every
//! backend: [`Condition::precedence`], Tailwind CSS v4's variant order
//! (`docs/styling.md`, "Which declaration wins").
//!
//! ## Migration (layer-solidity unit U31)
//!
//! - [`value::parse_value`], [`color::parse_color`], and
//!   [`value::parse_shadow`] return a [`StyleError`] (its message and the
//!   range of the text it concerns) instead of a `String`; `.message` is the
//!   old text, and it implements `std::error::Error`.
//! - [`Vocabulary::project_theme`] returns a [`ProjectTheme`] (cleared
//!   namespaces, removed tokens, set tokens) instead of a
//!   `(cleared, set)` pair, and `tokens::token_table` takes it.
//! - `web::condition_json` no longer carries `media` and `sel`: the browser
//!   runtime writes them itself. A direction's selector is
//!   `:where(:dir(…))`, and a node's sets share one class
//!   (`web::node_declaration_rules`).
//! - [`DeclarationSet::from_sources`] panics when `sources` is neither empty
//!   nor one per declaration.
//! - Newly refused: an unclosed `/*`, a `@utility` or `@custom-variant`
//!   defined twice or over a built-in name, a `@custom-variant` name that is
//!   not a name, a negative minimum width, a fraction or `color-mix()`
//!   percentage out of range, `color-mix()` weights that sum to 0%, a
//!   non-finite number, a number spelled other than plainly in a class
//!   (`p-04`, `p-1e2`), `font-[<digits>…]` that is not a weight, and a theme
//!   token whose reference dangles, cycles, or has the wrong kind.
//! - Newly refused anywhere style text comes in (a declaration block,
//!   `styles!`, a class, the style file): anything left unbalanced — a
//!   string never closed (a quote without its partner, or a line break
//!   inside it that no `\` continues), a comment never closed, a `(`, `[`
//!   or `{` never closed, and a `)`, `]` or `}` that closes nothing — each
//!   spanned to the construct, instead of swallowing the text after it.
//! - Font families are read by one parser, [`family::parse_families`], as
//!   CSS reads them: quoted names keep their commas, escapes are decoded
//!   (`It\'s`, `Foo\ Bar` and `\46 oo` are accepted and name `It's`,
//!   `Foo Bar` and `Foo`), and a quoted `"serif"` is a font, not the
//!   generic family. [`web::font_families`] writes what it reads, so
//!   `"Inter", serif` is no longer quoted twice. Newly refused in a family
//!   list: an empty family (`A,,B`, a trailing `,`, `""`), text after a
//!   quoted name (`"A" B`), an unquoted character that is not part of a CSS
//!   name (`;`, `:`, `#`, `(`, … — quote the name or escape the character),
//!   a `\` at the end of an unquoted name or before a line break, and a
//!   CSS-wide keyword (`inherit`, `initial`, …) as a family.
//! - A design token's `fontFamily` string is read as a CSS family list by the
//!   same parser (an array still holds one name per entry); one that is not
//!   a family list is skipped with a warning instead of written as given.
//!
//! ## Migration (layer-solidity unit U51)
//!
//! - Newly refused: a shadow with a negative blur (`0 0 -1px #000`), which
//!   CSS does not allow and a browser drops. Write `0`.
//! - Newly refused: a minus before a minimum or maximum size (`-min-w-4`).
//!   Only a margin can be negative ([`StyleProperty::is_signed`]).
//! - A `calc()` that comes to a negative length is lowered to `0px` for
//!   every property but a margin, as a browser computes it.
//!
//! ## Migration (2026-12, typed errors)
//!
//! - [`family::parse_families`] returns a [`StyleError`] like the other
//!   parsers, and [`design_tokens::import`] a [`design_tokens::ImportError`].
//! - A style file's errors are one value, [`StyleErrors`]: `errors()` has
//!   each, and it prints them with `; ` between them.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod capability;
pub mod color;
mod defaults;
pub mod design_tokens;
pub mod family;
pub mod model;
mod scan;
pub mod schema;
pub mod sheet;
mod token_table;
#[cfg(feature = "tokens")]
pub mod tokens;
pub mod value;
pub mod vocabulary;
pub mod web;

pub use capability::{
    ANDROID, ANDROID_UNITS, HEADLESS, HEADLESS_UNITS, LINUX, LINUX_UNITS, MACOS, MACOS_UNITS,
    StyleCapabilities, StyleSupport, TUI, TUI_UNITS, UnitMapping, WEB, WEB_UNITS, WINDOWS,
    WINDOWS_UNITS,
};
pub use model::{
    Color, Condition, ConditionEnv, ConditionalDeclaration, Declaration, DeclarationSet, Direction,
    Fixed, Keyword, Length, Pointer, Scheme, SetKind, ShadowLayer, State, StyleProperty,
    StyleValue, ValueKind,
};
pub use sheet::{StyleError, StyleErrors};
pub use token_table::TokenTable;
pub use vocabulary::{DEFAULT_THEME, ProjectTheme, TAILWIND_VERSION, Vocabulary};

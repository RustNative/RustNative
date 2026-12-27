# The layout and style mapping (Web milestone C)

This is the one backend whose host owns layout. The core's layout engine does
not run in the browser; what the core owns instead is the *meaning* of each
layout property, and `rustnative_web::css` states that meaning in CSS so the
browser's flexbox and grid compute what the engine would. There are never two
layout engines deciding the same subtree. This document is the negotiation,
with every approximation named.

## Who computes what

| Concern | Computed by | How |
|---|---|---|
| Positions and sizes | the browser | flexbox for columns and rows, grid for grids |
| Intrinsic measurement, text wrapping | the browser | its own fonts and line breaking |
| What `Fill`, `Auto`, `Fixed`, alignment, and constraints mean | the framework | the CSS below |
| Overflow, clipping, scrolling | the browser | `overflow` from the container's `Overflow` |
| Right-to-left mirroring | the browser | the `dir` attribute and logical properties; the application states only start and end |
| Viewport size, device-pixel ratio, zoom | the browser | CSS pixels; see the unit mapping |
| Responsive conditions (`md:`, `dark:`, `motion-reduce:`, `pointer-coarse:`) | the browser | media queries in the generated stylesheet |
| Interaction states (`hover:`, `focus:`, `active:`, `disabled:`) | the browser | pseudo-classes, so a hover never re-runs anything (2.10) |

## A child in a column (and, with the axes swapped, a row)

The main axis is height in a column and width in a row.

| Layout | CSS | Why |
|---|---|---|
| main axis `Fixed(n)` | `flex:0 0 auto; height:n px` | exactly `n`, never shrunk |
| main axis `Auto` | `flex:0 0 auto` | its natural size |
| main axis `Fill` | `flex:1 0 auto` | the engine gives a filling child its natural size plus an equal share of what is left, and never shrinks it |
| cross axis `Auto` or `Fill` under `Stretch` | `align-self:stretch` | the full cross size |
| cross axis `Fill` under any alignment | `align-self:stretch` | the engine gives it the full cross size too |
| cross axis `Auto` under `Start`/`Center`/`End` | `align-self:flex-start`/`center`/`flex-end` | its natural size, capped by what the parent offers |
| cross axis `Fixed(n)` | `width:n px; max-width:100%` and its alignment (`flex-start` under `Stretch`) | the engine caps a fixed cross size at the space available |
| margin | `margin-block` / `margin-inline` | logical, so start and end mirror |
| constraints | `min-width`, `max-width`, `min-height`, `max-height` | a minimum wins over a maximum, as in the engine's clamp |

Every element also gets `min-width:0; min-height:0`, because the engine never
imposes a content-based minimum the way flexbox does by default.

## Containers

| Container field | CSS |
|---|---|
| `padding` | `padding-block` / `padding-inline` |
| `gap` | `gap` |
| `align_items` | `align-items` (`flex-start`, `center`, `flex-end`, `stretch`) |
| `overflow: Visible` / `Clip` / `Scroll` | `overflow: visible` / `hidden` / `auto` |
| grid tracks `Fixed(n)` / `Auto` / `Fraction(n)` | `n px` / `auto` / `n fr` in `grid-template-columns` and `-rows`; further rows `auto` |
| grid placement | `grid-area: row+1 / column+1 / span rows / span columns`, brought into the grid as a native layout does it (`GridPlacement::within`): on its last column and its 10,000th row at most |
| a grid child's size | it fills its cell; a fixed size is capped at the cell and sits at its start |

## The root

A native window's root fills the window. The page's root fills the viewport
(`body` is a column flex container at least the viewport's height, and the
root grows in it) and grows with its content, which the document scrolls.

## Style

The typed style and the declaration vocabulary reach the browser as classes in
one stylesheet, in cascade order: the fixed base rules; the theme's defaults
per node kind (`.rn-label`, `.rn-button`, …); the node's typed layout (`l…`);
its typed visual override, opacity, and cursor (`v…`); its typed state styles
and then its declaration sets, in one class (`d…`); and the parts of its sets
that depend on its parent (`n…`). A class is named by the hash of its rule, so the runtime names a
class exactly as the server did.

Declarations reach the browser *unresolved*: a token stays `var(--name)` with
the page's theme defining it on `:root`, so a theme change is one
re-resolution here as on every backend; `rem` stays `rem`, so it follows the
person's text-size setting live; and every condition becomes the media query
or pseudo-class it names, decided where the person's window and settings
actually are. A declaration of width, height, self-alignment, or display is
written per node, because in flexbox a size means something different on the
main and the cross axis and a display must restore the node's own (flex for a
container, the element's default otherwise).

## The extended range (planned, Milestone 67)

The browser is the host where the extended range shows most, because nearly
every property in it is a CSS property of the same name. How each part will
reach the page:

| Part | How |
|---|---|
| Extended properties (border widths and styles, gradients, transforms, filters, text detail, control parts) | the CSS property, in the node's declaration class, from the resolved value |
| Guards (`supports-[…]:`, `not-supports-[…]:`, `web:`, …) | decided by the framework against `rustnative_style::WEB` at resolution and emitted only when they hold — never compiled into an `@supports` query, so a guard means here what it means on every host |
| Motion (`transition-*`, `animate-*`) | `transition` and `@keyframes` generated from the same `Transition` and `Animation` values the native backends run on Milestone 27's timeline; a spring becomes a `linear()` easing, an approximation named here |
| Structural variants (`first:`, `odd:`, `nth-[n]:`, `*:`) | the structural pseudo-class counted over the framework's own elements only (`:nth-child(… of S)`, with `S` matching the elements the framework realizes for nodes), so virtual-list spacers and host-only elements never shift a position; held against the core's resolution by the equivalence suite |
| Relationships on another node and container queries (optional, Milestone 68) | the rule generated from the typed relationship (`.group:hover` and its descendant; `@container` over `container-type: inline-size`), held against the core's resolution |
| Host passthrough (optional, Milestone 68) | only behind a `web:[…]` marker, carried uninterpreted into the generated stylesheet — never inline, so the content security policy is unchanged — and reported as unverified |

## Approximations

Named here rather than discovered:

- **Pixel distribution.** When space left over is shared by several filling
  children, the engine gives whole pixels and the remainder to the first;
  the browser shares fractional pixels and snaps to device pixels.
- **Fractions of a grid.** `Fraction` tracks share what is left in whole
  pixels too, the first ones taking the pixels left over (100 in three is
  34, 33, 33), where a browser keeps a third of a pixel. In a grid nothing
  gives a size they are as long as `fr` makes them. In one with less room
  than its content asks for, a browser keeps an `fr` track as long as a child
  of a fixed size in it, and the engine cuts the child at the track's share.
- **Margins in a cell that cuts.** Where fixed tracks are smaller than a child
  of a fixed size, a browser cuts the child at its cell and its margin lies
  past that; the engine cuts it at what the margin leaves of the cell.
- **Auto tracks of a grid** grow for a child across several of them by CSS's
  own rule, in whole pixels. In a grid with less room than their content asks
  for, a browser narrows `auto` columns of text, and the engine keeps each as
  wide as its text is on one line.
- **Flexbox: a margin beside a capped size.** The engine caps a fixed cross
  size at the space its margins leave; `max-width:100%` caps it at the whole
  space, so where it is capped a child with margins is wider by them, and
  reaches past its container's content box.
- **Flexbox: a natural size wider than the space.** The engine caps a cross
  `Auto` under `Start`, `Center` or `End` at the space available and lets its
  content reach past it; in the browser the child itself grows past the space,
  as far as its content cannot be made narrower.
- **Flexbox: a row too narrow for its texts.** The engine lets text in it give
  way, the longest first, down to its widest word, so that it wraps; the
  page's `flex:0 0 auto` leaves each text on one line, and the row overflows.
  Owed: the page is to follow.
- **Flexbox: less space than the padding.** A CSS box is never smaller than
  its own padding; the engine gives a container the size it was told, or the
  space there is, and its padding reaches past it. By the table above the
  engine is right (`Fixed(n)` is exactly `n`); it is owed.
- **Text metrics.** Wrapping and natural sizes come from the browser's fonts,
  so a label's measured size differs from a native backend's by what the
  fonts differ by.
- **Grid auto-placement.** Unplaced children use the browser's dense row
  flow; the engine takes the next free cell. They agree whenever placed
  children come before unplaced ones or leave no holes.
- **The root.** Fills the viewport and grows with its content (the document
  scrolls), where a native root is exactly the window.
- **Borders.** A border colour is a one-pixel solid border; native backends
  keep a native control's system border.
- **Font families.** The whole family list reaches the browser, which uses
  the first installed family; native backends use the first family named.
- **`focus-visible:`** is keyboard focus only in the browser; the Windows
  backend treats it as focus.
- **Canvas text** is drawn in the browser's font.
- **Virtual lists** are sized from their extents: the realized items sit
  between spacers the length of the unrealized items. A browser makes no
  element longer than 2^25 pixels of the screen, so a list longer than 2^22
  (4 194 304) CSS pixels is given that much of itself at a time, around the
  realized items, and goes on as it is scrolled. Its scroll bar and the End
  key span the part it is given, not the whole list. All of it is within
  reach where a CSS pixel is up to eight of the screen's (the display's scale
  times the page zoom); past that a list's last items are not.

## Units

`rustnative_style::WEB_UNITS`: one logical pixel is one CSS pixel; the browser
maps CSS pixels to device pixels by its device-pixel ratio, which follows the
display and the page zoom, so a device-pixel-ratio change needs nothing from
the framework. `rem` is the CSS `rem`. The framework rounds nothing: the
browser lays out in fractional CSS pixels.

## Verified

`a_page_places_columns_and_rows_where_the_engine_does`
(`crates/rustnative-core/tests/property_tests.rs`) lays out 2 000 generated
trees of columns, rows and text, with every size mode, alignment, margin,
padding and gap, by the engine and by a flexbox implementation (`taffy`) under
the CSS of the table above: each box is at the same place to the pixel, the
differences named under "Flexbox" and "Pixel distribution" left out.

`crates/rustnative-web/tests/browser_dom.rs`, in headless Microsoft Edge: a
right-to-left row puts its first child at the right edge inside its start
padding, a fixed width is honored exactly, a declared colour applies, and a
`md:` padding changes when the viewport crosses 768 pixels.

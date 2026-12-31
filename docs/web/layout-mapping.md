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
| main axis `Auto` | `flex:0 var(--rn-give) auto` | its natural size, unless the container has too little room and the child [can give way](#what-gives-way) |
| main axis `Fill` | `flex:1 var(--rn-give) auto` | the engine gives a filling child its natural size plus an equal share of what is left; where nothing is left it gives way as `Auto` does |
| cross axis `Auto` or `Fill` under `Stretch` | `align-self:stretch` | the full cross size |
| cross axis `Fill` under any alignment | `align-self:stretch`; with a maximum of its own under `Center` or `End`, `width:var(--rn-all-width)` and that alignment | the engine gives it the full cross size too, and places what its maximum leaves of it |
| cross axis `Auto` under `Start`/`Center`/`End` | `align-self:flex-start`/`center`/`flex-end; max-width:var(--rn-all-width)` | its natural size, capped by [what the parent offers](#what-a-parent-offers); content that cannot get narrower runs past it |
| cross axis `Fixed(n)` | `width:n px; max-width:var(--rn-all-width)` and its alignment (`flex-start` under `Stretch`) | the engine caps a fixed cross size at the space available |
| margin | `margin-block` / `margin-inline` | logical, so start and end mirror |
| constraints | `min-width`, `max-width`, `min-height`, `max-height`; beside a fixed cross size the maximum is in the size (`width:min(n px,m px)`), as `max-width` holds the parent's | a minimum wins over a maximum, as in the engine's clamp |

Every element also gets `min-width:0; min-height:0`, because the engine never
imposes a content-based minimum the way flexbox does by default. Only a child
of a row has one, for what gives way there.

One function writes a node's sizes (`size_css` in `rustnative_web::css`,
`sizeCss` in the runtime), for its typed layout and for its declarations under
each condition (`md:`, `dark:`), a maximum among them. It writes the same text
for both; what the names in it stand for is said once, in the base rules
(`BASE_CSS`).

### What a parent offers

`--rn-all-width` and `--rn-all-height` are what the parent's own size and the
child's margins leave: the keyword `stretch`, or for widths its older names
`-webkit-fill-available` and `-moz-available`, whichever the browser knows.
In one that knows none it is `100%`, which leaves the margins out.

### What gives way

In a row too narrow for its children, a child gives way (`--rn-give` is 1)
when its width is not fixed, the row does not scroll, and it is a label, a
link, a check box, a radio button, a switch, a row, or a column that is no
virtual list. It goes down to its content's least width: the widest word of a
text, nothing for a row that scrolls. Everything else keeps its natural size,
and a fixed width or a maximum holds whatever is inside.
In a column too low, a column that scrolls gives way.

## Containers

| Container field | CSS |
|---|---|
| `padding` | `padding-block` / `padding-inline` |
| `gap` | `gap` |
| `align_items` | `align-items` (`flex-start`, `center`, `flex-end`, `stretch`) |
| `overflow: Visible` / `Clip` / `Scroll` | `overflow: visible` / `hidden` / `auto` |
| grid tracks `Fixed(n)` / `Auto` / `Fraction(n)` | `n px` / `auto` / `n fr` in `grid-template-columns` and `-rows`; further rows `auto` |
| grid placement | `grid-area: row+1 / column+1 / span rows / span columns`, brought into the grid as a native layout does it (`GridPlacement::within`): on its last column and its 10,000th row at most |
| a grid child's size | it fills its cell; a fixed size is capped at what its margins leave of the cell and sits at its start |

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
| Relationships on another node and container queries (Milestone 68) | the rule generated from the typed relationship (`.group:hover` and its descendant; `@container` over `container-type: inline-size`), held against the core's resolution |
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
- **Auto tracks of a grid** grow for a child across several of them by CSS's
  own rule, in whole pixels. In a grid with less room than their content asks
  for, a browser narrows `auto` columns of text, and the engine keeps each as
  wide as its text is on one line.
- **Flexbox: several texts in a row too narrow.** The engine takes what is
  missing from the longest first; CSS takes it from all, in proportion to
  their widths, but from none below its widest word. In a row of 250 px, labels of 405 and 282 px are 147 and 103 px wide on the page and 125 each by the engine, and
  labels of 405 and 79 px are 206 and 44 (the short one wraps too) where the
  engine keeps the short one whole (171 and 79). A short text that is to stay
  whole gets a minimum or a fixed width that it fits in, in the widest font it
  may be shown in: then every backend keeps it. With a smaller minimum the page
  breaks it there (a text of 87 px at 80).
- **Flexbox: least sizes that CSS cannot say.** In a row too narrow, a text
  whose own minimum is smaller than its widest word goes down to that minimum
  (100 px where the engine stops at the word's 185), and one with a maximum of
  its own that hides its overflow goes down to nothing. A row or column with a
  maximum of its own does not give way at all, and neither does a row for the
  sake of one inside it that scrolls. A button in a column that gives way
  wraps (53 px where the engine keeps its 176), and so does a grid's text; in
  a row they stay whole, unless the button hides its overflow (then the row is
  106 px wide, not 229). In a column too low, only the column that scrolls
  gives way, not a column or a row around it.
- **Flexbox: an own maximum without a size.** A child with a natural size, a
  maximum of its own and margins is capped across its container at the whole
  space instead of what its margins leave; its height is capped at its own
  maximum only.
- **What a parent offers, by browser.** Chromium has it right for both axes.
  Firefox (162) knows no such height: there a height with margins is up to
  the margins too long, and the height of a child of a container as high as
  its content is not capped. Safari (27.3, and WebKit 2413) has only the
  second of these.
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
  keep a native control's system border, and Windows shows none around a
  container yet.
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
differences named under "Flexbox" and "Pixel distribution" left out. `taffy`
has no `stretch` maximum and its text there does not give way: both are held
against a browser instead.

`crates/rustnative-web/tests/browser_dom.rs`, in headless Microsoft Edge: a
right-to-left row puts its first child at the right edge inside its start
padding, a fixed width is honored exactly, a declared colour applies, and a
`md:` padding changes when the viewport crosses 768 pixels. There too, box for
box against the engine: 300 random grids; children cut at what their parent
offers, on both axes, with and without margins (negative ones too) and maxima,
in columns, rows and cells, from left to right and from right to left; rows too
narrow and columns too low; and the same sizes typed and declared.

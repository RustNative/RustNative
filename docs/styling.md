# Styling across hosts

How one style vocabulary reaches hosts that can do very different amounts with
it. The principle is `PLAN.md` 2.14 and the rule for native controls is 2.2;
this document is the working reference for both. Each section says whether
what it describes is **built** or **planned**, and which milestone owns it:

| Part | Status | Milestone |
|---|---|---|
| The portable range, both spellings, capability tables, unit mappings | built (Windows, Linux, Android, Web, headless) | 58 |
| Declared targets (`[style] targets`) | built | 58, 2026-10-12 review |
| Guards, the extended range, structural variants, `approximations` | planned | 67 |
| Windows per-monitor scaling | built | 69 (first part) |
| Windows composition for framework-owned boxes | planned | 69 |
| Relationships on another node's state or size, generated content, host passthrough | optional | 68 |

## The model

Style is resolved in the core before a backend sees it. Typed properties
(`VisualStyle`, `LayoutStyle`) and utility classes (`classes!`, `class="…"`)
are two spellings of the same declarations; declarations resolve against the
theme; and a backend receives concrete values with no record of which spelling
produced them. There is no selector, no specificity, and no cascade at any
point. Where a style depends on the tree, it does so through a typed
relationship the core resolves, never through a matcher.

### Which declaration wins

When two declarations set the same property and both hold, every backend
picks the same one (built; `L1-F1`–`L1-F3`). A node's sets apply in the order
they were added (`.with_class(a).with_class(b)`: `b` after `a`). Within a set,
declarations apply in a stable sort by `Condition::precedence`, and the later
one wins:

1. unconditional declarations;
2. then by the most significant variant on the class, each later group
   weighing more than every earlier one: motion (`motion-safe` <
   `motion-reduce`), breakpoints by width (`sm` < `md` < … and `min-[…]` by
   its width), `ltr` < `rtl`, the colour scheme (`light` < `dark`), pointer
   (`pointer-coarse` < `pointer-fine`), states (`hover` < `focus` <
   `focus-visible` < `active` < `disabled`);
3. under the same condition, source order.

So `md:p-8 p-4` pads 8 at `md` and wider, `rtl:ps-2 ps-4` pads 2 in
right-to-left, and `dark:bg-black bg-white` is black in dark mode — as in
Tailwind CSS v4, whose variant order this is. The Web writes its rules in
this order, gives a direction no specificity (`:where(:dir(rtl))`), and puts
all of a node's sets in one class. A state weighs most, as upstream's state
selectors outweigh its media queries (`hover:bg-blue md:bg-red` is blue when
hovered at `md`) and a native state style is painted over the node's own, so
a state declaration also wins over a later set's stateless one. A typed state
style (`with_state_style`) is a state like that: it wins over every stateless
class, and a class for the same state (`hover:`) wins over it.
`crates/rustnative-web/tests/precedence.rs` checks every pair of variants
that can hold together — every variant `Vocabulary::variant_names` lists
(states, breakpoints, scheme, direction, motion, pointer, custom variants),
an arbitrary `min-[…]:`, and stacked variants across slots — written both
ways round, in a browser against the native resolver.

Where this differs from Tailwind CSS v4: two classes under the same condition
are ordered by where they are written (upstream sorts them by property and
name); a `@custom-variant` orders as the built-in condition it names
(upstream orders custom variants after every built-in one); and which of two
different states a native backend paints when both hold (hovered and
focused) is the backend's choice: a pressed control is painted pressed
everywhere, and one that is hovered and focused is painted hovered on Windows
and focused in the terminal, by GTK and on Android. On the Web the order above
decides it
(`precedence.rs`,
`of_two_states_that_hold_together_the_later_in_the_documented_order_wins`).
A typed state style against a class for another state is the backend's choice
too: the Web lets the class win, also where a button that is pressed or
disabled is hovered. Write both states the same way where that matters.

## Three ranges

| Range | What is in it | Guard needed |
|---|---|---|
| **Portable** | properties every backend realizes or approximates: colours, fonts, layout, padding and margins, a radius and a border colour, opacity, and display | no — except the shadow, which predates the extended range and which Windows cannot realize |
| **Extended** | typed properties some hosts realize and others do not: border widths and styles, gradients, transforms, filters, motion, text detail, control parts | where the declared targets answer differently |
| **Host passthrough** | host styling with no typed equivalent, on one host | always: it names its host |

The vocabulary is not cut down to what every host shares. That would style
every richer host below what it offers, and fail on the classes a developer
writes first. Instead, every backend answers every property, and the
application says where a difference between its targets is acceptable.

Relationships are not a range. The core resolves them into ordinary properties,
so a relationship is as portable as the properties it sets.

## How a host's answer is used

Every backend answers every property — realized, approximated (and how), or
unavailable (and why) — once for a native control and once for a box the
framework owns, because a host may decorate the second and must never redraw
the first (2.2). The tables are `rustnative_style::WINDOWS`, `LINUX`,
`ANDROID`, `WEB`, and `HEADLESS`.

What a declaration does on a target, by that target's answer:

| Answer on the target | Unguarded | `supports-[…]:` | `supports-exact-[…]:` | `not-supports-[…]:` |
|---|---|---|---|---|
| Realized | applies | applies | applies | does not apply |
| Approximated | applies, and the build lists it | applies, and the build lists it | does not apply | does not apply |
| Unavailable | **build error** for that target | does not apply | does not apply | applies |

With `approximations = "refuse"` in `rustnative.toml`, an unguarded or
`supports-[…]:` declaration that a declared target only approximates is a build
error too.

*Built today*: an unguarded declaration of a property a declared target's
table marks unavailable fails the build at the class, for every declared
target, whatever machine compiles the project. *Planned (Milestone 67)*: the
guards that resolve such a failure, and `approximations`.

## Declared targets

*Built.* The `[style]` table of `rustnative.toml` names the backends the
application is realized on:

```toml
[style]
file = "app.css"
targets = ["windows", "linux", "android"]
```

`classes!` and `styles!` check each unguarded declaration against every
declared target's table, and a failure names the class, the property, the
target, and the target's reason. Adding a target surfaces every unguarded use
at once. A web project lists `["web"]` (`rustnative new --web` writes it), so
its server binary — compiled for Windows or Linux — is checked against the
Web's table, which realizes shadows, rather than against the compiling
machine's. Planned targets (`macos`, `ios`, `ipados`, `embedded`) are
accepted beside a shipped one, and checked once their tables exist. An unknown
name is an error, and so is a list with no shipped target in it (`[]`,
`["macos"]`): its styles would be checked against nothing.

Without `targets`, the native backend of the operating system the project is
compiled for is checked — right for a native application built where it
runs, and the reason a project spanning hosts should declare them.

*Planned (Milestone 67)*: `approximations = "refuse"`, and `rustnative expand
--targets`, which prints what each declared target will show for a class
string.

## Guards

*Planned (Milestone 67).* A guard is a condition like `hover:` or `dark:`, and
it exists in both spellings.

```rust
// builder — classes
Node::column("card", children)
    .with_class(classes!("rounded-lg supports-[box-shadow]:shadow-lg not-supports-[box-shadow]:border"))
```

```rust
// builder — typed (the method name is settled by Milestone 67; values illustrative)
Node::column("card", children)
    .with_style(VisualStyle::new().border_radius(8))
    .with_style_when(Condition::supports(StyleProperty::Shadow), VisualStyle::new().shadow(Shadow::lg()))
    .with_style_when(Condition::not_supports(StyleProperty::Shadow), VisualStyle::new().border(Color::GRAY_300))
```

```rust
// card.rsx
<Column key="card" class="rounded-lg supports-[box-shadow]:shadow-lg not-supports-[box-shadow]:border">
    {children}
</Column>
```

- **Capability variants** ask the capability table, never the browser's
  `@supports`, so a guard means the same thing on every host. They are the
  default choice: they keep working when a backend gains a property.
- **Target variants** — `windows:`, `linux:`, `macos:`, `android:`, `ios:`,
  `ipados:`, `web:`, `tui:`, `embedded:` — are for a deliberate difference that
  is not a capability question: a host convention, or a brand decision made per
  platform.
- **Decided per backend, once.** A guard is evaluated against the table of the
  backend the tree is realized on, not against the operating system the code
  was compiled for — one binary can serve a page to a browser and open a native
  window, and one universal bundle runs the iOS backend on an iPhone and the
  iPadOS backend on an iPad from the same compiler target. The answer is a
  constant of the backend; nothing is evaluated per frame. For the same reason
  the build checks unguarded declarations against each declared target's table,
  never by `cfg(target_os)`, which cannot tell `ios` from `ipados`.

## The headless reference

The headless backend realizes every property, by recording its value in the
inspectable model. It is what the equivalence suite, golden tests, and replayed
sessions resolve against (Milestone 45). A property it could not record could
not be tested anywhere, so a property enters the vocabulary only together with
its headless realization.

## The extended range

*Planned (Milestone 67).* Properties arrive by family, each with both
spellings, an equivalence case, and every backend's answer. The answers below
are expectations, and the backend's table is the authority once the family
lands. "Box" means a container the framework owns; "control" a native control.

| Family | Utilities | Windows | Linux | Web | Headless | Terminal |
|---|---|---|---|---|---|---|
| Borders | `border-2`, `border-t-4`, `border-dashed`, `rounded-tl-lg` | box: approximated (GDI pens; per-corner radius as a region, not anti-aliased); control: system border | GTK CSS | CSS | yes | style approximated with box-drawing characters; radius unavailable |
| Backgrounds | `bg-linear-to-r`, `from-*`, `via-*`, `to-*`, radial and conic, images | box: linear realized (`GradientFill`), radial and conic unavailable; control: unavailable | GTK CSS | CSS | yes | unavailable |
| Transforms | `translate-*`, `scale-*`, `rotate-*`, `origin-*` | translate realized by moving the window without relayout; scale and rotate unavailable | by its table | CSS | yes | unavailable |
| Effects | `blur-*`, `brightness-*`, `backdrop-*`, `mix-blend-*` | unavailable | by its table | CSS | yes | unavailable |
| Motion | `transition-*`, `duration-*`, `ease-*`, `delay-*`, `animate-*` | Milestone 27 timeline | GTK frame clock, same timeline | CSS generated from the timeline model | yes | timeline at the terminal's frame rate |
| Text | `tracking-*`, `leading-*`, `underline`, `uppercase`, `text-center`, `truncate`, `line-clamp-*` | decoration, alignment, truncation, case realized; line clamp approximated; letter spacing and line height unavailable on controls | GTK CSS | CSS | yes | case, truncation; others unavailable |
| Layout extras | `aspect-*`, `z-*` | shared layout engine | shared layout engine | CSS from the same meaning | yes | shared layout engine |
| Interaction | `cursor-*`, `pointer-events-none`, `select-none`, `outline-*`, `ring-*` | cursor and pointer events realized; ring approximated on boxes, controls keep the system focus visual | by its table | CSS | yes | no pointer cursor; ring as attributes |
| Control parts | `placeholder:`, `caret-*`, `selection:`, `accent-*` | mostly unavailable (the common controls do not expose them) | by its table | CSS | yes | mostly unavailable |

## Motion

*Planned (Milestone 67).* The motion utilities lower onto Milestone 27's
animation model: a class-spelled transition becomes a `Transition` on the node,
and a keyframe animation in `app.css` an `Animation`. So it is evaluated by the
same `Timeline`, interrupted from its current value and velocity, cancelled
with its component, and skipped or kept under reduced motion — the same way on
every backend that runs frames. In the browser the generated stylesheet carries
the same transition, with a spring approximated by a `linear()` easing. A
property the timeline cannot animate is unavailable under `transition-[…]`.

## Structural variants

*Planned (Milestone 67).* `first:`, `last:`, `only:`, `odd:`, `even:`,
`nth-[n]:`, `nth-last-[n]:`, `empty:`, and `*:`.

- Resolved after reconciliation from the parent's child list, into ordinary
  properties every backend applies.
- A keyed insert, removal, or move re-resolves that parent's children and
  nothing else.
- A hidden node keeps its position. A virtual list counts logical items, so
  `odd:` stays on the same rows while the list scrolls and recycles.
- `*:` applies the parent's declarations to its direct children, below each
  child's own declarations: a child's own style always wins.
- In the browser, the generated rule counts the framework's own nodes only, so
  spacers and host-only elements never shift a position.

## Relationships on another node (optional)

*Optional (Milestone 68).* `group-*`, `peer-*`, and `has-*` make a node's style
depend on another node's interaction or form state; they resolve by bounded
lookups — up to the nearest named group, back to an earlier sibling, down to
direct children — through a dependency index that re-resolves only the nodes
whose conditions name the node that changed, without a render.

Until they are built, the component model already covers each case: a card
that knows it is hovered passes that to its children as a prop or through the
environment, and they style themselves with an ordinary state or a conditional
style. That is why this part is optional.

## Container queries (optional)

*Optional (Milestone 68).* `@container`, `@sm:`, `@md:`, and `@min-[…]:` decide
by a container's resolved inline size. As in the browser, a query container's
inline size may not depend on its children, so a layout settles in at most one
extra pass; a container that breaks the rule is reported by the layout
diagnostics. Until then, a container decides by its own size class in code
(Milestone 39).

## Generated content (optional)

*Optional (Milestone 68).* `before:` and `after:` as decorative child nodes the
reconciler inserts, hidden from the accessibility tree, keyed from their
parent. A component can add the node itself today.

## Host passthrough (optional)

*Optional (Milestone 68).* Host styling with no typed equivalent, allowed only
under a target variant naming a host that speaks a styling language of its own
(`web:[mask-type:alpha]`). The core carries it uninterpreted to that backend
alone; it is outside the equivalence suite, printed by `rustnative expand` as
passthrough and unverified, emitted into the generated stylesheet rather than
inline, and counted per project. It is the escape hatch for style (2.6), not a
styling channel: adding the property to the extended range is always the
preferred route.

## Windows: decorate the box, never the control

The Windows backend realizes nodes as Win32 windows and common controls. A
native control keeps what the host gives it — its shape, focus visual, text
editing, and accessibility — and the backend never captures a control's output
into a bitmap to rotate, scale, blur, or shadow it. A container has no native
equivalent: it is a box the framework owns, and the backend may decorate it.

Milestone 69, in this order:

1. **Scale** *(done, 2026-10-14)*. Layout runs in logical pixels, scaled by
   each window's DPI where geometry reaches Win32; fonts, padding, rounded
   regions, canvases, and surfaces follow the same factor; `WM_DPICHANGED` is
   handled live on the same windows (`rustnative_style::WINDOWS_UNITS`).
2. **Composition for boxes** *(planned)*. DirectComposition — the host's own compositor —
   behind framework-owned containers, for anti-aliased corners, shadows,
   gradients, and fades. Its limit is stated rather than discovered: every
   native child window is its own surface, so a decoration cannot draw over a
   neighbouring control, a translucent or blurred box cannot blend over the
   controls beneath it, and animating a box that holds controls moves real
   windows each frame. It starts as a time-boxed prototype measured against
   `budgets/windows.toml`, and is adopted or not on the record.
3. **The control-set decision, named and not taken** *(planned)*. WinUI 3's controls are
   native too, and composition runs through its whole tree, so it has no
   airspace limit — but it is a different control set and effectively a second
   Windows backend. It is decided as a control-set question, on written
   criteria, not as a styling one.

## What bounds the payoff

The extended range shows unevenly, and that is stated rather than discovered.
In practice it shows in the browser, on Linux, in the headless backend, and on
the layer-backed hosts still to come; on Windows, most transform and effect rows
are unavailable, and an application shows each guard's fallback there. Guards
make the difference honest; they do not make it equal. Milestone 69 is what can
change Windows' answers, and Milestone 67 does not wait for it.

The cost is ongoing: every property is an answer owed by every backend,
including backends not yet written. That is why properties arrive by family
with their tests, and why a family no host realizes beyond the browser is not
added for the browser alone.

## Migration notes

- A broken `rustnative.toml` is a compile error in the style macros
  (`classes!`, `styles!`) and in `rustnative_build::compile_styles` (U32,
  U34; L2-F8): a file that does not parse, a `style` that is not a table,
  bad `targets`, or a missing or non-string `file`. Before, each was read
  as "no manifest" and the defaults applied silently. Fix the manifest the
  error names; there is nothing to rewrite.
- Style text that was read leniently is refused with an error spanned to
  the text (U31, every round; `rustnative_style`'s crate docs keep the same
  list), in a declaration block, `styles!`, a class and the style file
  alike:
  - anything left unbalanced: a string never closed (a quote without its
    partner, or a line break inside it that no `\` continues; a `\` before
    LF, CR LF, CR or FF is a continuation), a `/*` never closed, a `(`, `[`
    or `{` never closed, and a `)`, `]` or `}` that closes nothing. Before,
    each swallowed the declarations, or the style file's rules, after it;
  - in the style file, a `@utility` or `@custom-variant` defined twice or
    over a built-in name, a `@custom-variant` name that is not a name, and a
    theme token whose reference dangles, cycles or has the wrong kind;
  - in values: a negative minimum width, a fraction or `color-mix()`
    percentage out of range, `color-mix()` weights that sum to 0%, a
    non-finite number, a number spelled other than plainly in a class
    (`p-04`, `p-1e2`), and `font-[<digits>…]` that is not a weight;
  - in a font-family list: an empty family (`A,,B`, a trailing `,`, `""`),
    text after a quoted name (`"A" B`), an unquoted character that is not
    part of a CSS name (`;`, `:`, `#`, `(`, …), a `\` at the end of an
    unquoted name or before a line break there, and a CSS-wide keyword
    (`inherit`, `initial`, …) as a family.

  Font families are read once, as CSS reads them, by every backend: quoted
  names keep their commas, escapes are decoded (hex escapes too, so
  `It\'s`, `Foo\ Bar` and `\46 oo` name `It's`, `Foo Bar` and `Foo`), and a
  quoted `"serif"` is a font, not the generic family. Each native backend
  maps only a generic family to its generic font and looks a named font up
  by its name: Windows passes it to GDI as the face name
  (`CreateFontIndirectW`, which has no generic aliases). Two platform APIs
  cannot tell the two apart: Android's `Typeface.create(String, int)` and
  fontconfig (behind GTK CSS and Pango on Linux) read the names `serif`,
  `sans-serif` and `monospace` as their generic aliases however they are
  written, so there a font of that name cannot be reached. The browser is
  given the same list, quoted once. Fix the text the error names; a family name
  with punctuation goes in quotes.

- A `calc()` that comes to a negative length is 0 for every property but a
  margin (U51), also one that is a theme token's own value (U51k), and `-min-w-4`, `-max-h-4` and the like are refused, as
  `-w-4` is.
- A negative length is ignored for every property but a margin (U51), as a
  browser ignores it: a negative maximum size, minimum size, corner radius
  or font size was read as 0 on the native backends, over any earlier value.
  A shadow with a negative blur is refused with an error. Write the length
  you mean, or `0`.
- `StyleValue::Computed` is new (U51k): the negative length a `calc()` of
  literals came to, as a theme token holds it. A `match` on `StyleValue`
  needs an arm for it; `TokenTable::resolve` and `resolve_for` never return
  it.
- `-m-[var(--x)]` is the opposite of `m-[var(--x)]` (U51k); the minus was
  dropped without a word. Where the sign was not wanted, drop it. A minus
  before a value that has no negative (`-m-[auto]`) is refused.
- An opacity in brackets is rounded to a whole percentage, as in
  `color-mix()`: `bg-red-500/[12.5%]` is 13 %, and was 12 %.
- A `@custom-variant` with the name of a breakpoint is refused also where it
  stands before the `@theme` that has the breakpoint.

## Where each piece is specified

- `PLAN.md` 2.2 (decorate the box), 2.14 (the five rules and the three ranges),
  Milestone 27 (timelines), Milestone 58 (the portable range), Milestone 67
  (the extended range), Milestone 68 (optional relationships and passthrough),
  Milestone 69 (Windows scale and composition), Web milestone C (the browser's
  mapping).
- `docs/web/layout-mapping.md`: how the browser receives styles.
- `docs/linux.md`: how GTK receives them.
- `docs/conformance/new-backend-checklist.md`: what a backend owes.
- `docs/tokens.md`: the token file and design-token import.

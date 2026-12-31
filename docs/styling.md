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
| Windows control sets: WinUI 3 by default, WinUI 2 and the common controls as fallbacks, one table each | planned | 71 |
| Windows composition through each control set's visual layer | planned | 69 |
| Relationships on another node's state or size, generated content | planned | 68 |
| The whole Tailwind CSS v4 vocabulary, current with upstream, proven against upstream's compiler | planned | 73 |
| Host passthrough | optional | 68 |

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
On the Web a container is hovered and pressed while the pointer is on anything
in it, as CSS has it; Windows and the terminal paint only the node the pointer
is on itself.

## Three ranges

| Range | What is in it | Guard needed |
|---|---|---|
| **Portable** | properties every backend realizes or approximates: colours, fonts, layout, padding and margins, a radius and a border colour, opacity, and display | no — except the shadow, which predates the extended range and which Windows cannot realize. A border on Windows builds, but around a container it is not seen yet |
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

For `windows`, the table checked is that of the project's primary control set
(*planned, Milestone 71*): `[windows] control_sets = ["winui3", "winui2",
"win32"]` by default, in order of preference. A declared fallback set is
checked too, and what it leaves out is written down once rather than
discovered: with `[windows] fallback_styles = "list"`, the default, the build
lists each declaration a fallback set will not show; with `"refuse"`, every
declared set is held to the primary's rule.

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
  platform. There is no variant per Windows control set or per architecture: a
  difference between control sets is a capability question, answered by the
  table of the set the window was realized in.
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

| Family | Utilities | Windows — WinUI 3 | Windows — common controls | Linux | Web | Headless | Terminal |
|---|---|---|---|---|---|---|---|
| Borders | `border-2`, `border-t-4`, `border-dashed`, `rounded-tl-lg` | per-side width and anti-aliased per-corner radius on boxes and controls; dashed and dotted on boxes | box: approximated (GDI pens; per-corner radius as a region, not anti-aliased); control: system border | GTK CSS | CSS | yes | style approximated with box-drawing characters; radius unavailable |
| Backgrounds | `bg-linear-to-r`, `bg-radial`, `bg-conic`, `from-*`, `via-*`, `to-*`, images, `bg-clip-text` | all realized: linear and radial as XAML brushes, conic drawn by Direct2D into a composition surface, gradient text as a foreground brush; on boxes and as a control's background resource | box: linear realized (`GradientFill`), radial and conic unavailable; control: unavailable | GTK CSS | CSS | yes | unavailable |
| Shadows and masks | `inset-shadow-*`, `text-shadow-*`, `drop-shadow-*`, `mask-*` | shadows on boxes and controls; text shadows from the text's alpha mask; masks on boxes, images, canvases (unavailable on a control's own pixels) | unavailable outside composed containers (Milestone 69) | by its table | CSS | yes | unavailable |
| Transforms | `translate-*`, `scale-*`, `rotate-*`, `skew-*`, `origin-*`, `perspective-*`, `rotate-x-*`, `rotate-y-*`, `transform-3d`, `backface-hidden` | every 2D and 3D transform on boxes and controls, through the element's transform matrix; the control stays live | translate realized by moving the window without relayout; the rest unavailable | by its table | CSS | yes | unavailable |
| Effects | `blur-*`, `brightness-*`, `contrast-*`, `grayscale`, `hue-rotate-*`, `invert`, `saturate-*`, `sepia`, `backdrop-*`, `mix-blend-*`, `bg-blend-*` | every filter and blend on boxes, images, canvases, and drawn text through composition effects; every backdrop filter over anything beneath, controls included; unavailable on a control's own pixels | unavailable | by its table | CSS | yes | unavailable |
| Motion | `transition-*`, `duration-*`, `ease-*`, `delay-*`, `animate-*`, `starting:` | Milestone 27 timeline, run on the compositor thread wherever the curve maps exactly | Milestone 27 timeline | GTK frame clock, same timeline | CSS generated from the timeline model | yes | timeline at the terminal's frame rate |
| Text | `tracking-*`, `leading-*`, `underline`, `decoration-*`, `uppercase`, `text-center`, `truncate`, `line-clamp-*`, `font-stretch-*`, `font-features-[…]`, `tabular-nums` | all realized through the text elements' properties and DirectWrite; on an editable control, what the control exposes | decoration, alignment, truncation, case realized; line clamp approximated; letter spacing, line height, and font features unavailable on controls | GTK CSS | CSS | yes | case, truncation; others unavailable |
| Layout extras | `aspect-*`, `z-*` | shared layout engine | shared layout engine | shared layout engine | CSS from the same meaning | yes | shared layout engine |
| Interaction | `cursor-*`, `pointer-events-none`, `select-none`, `outline-*`, `ring-*`, `scrollbar-*` | realized; a control's focus visual takes the ring's colour and thickness; scrollbars on the host's own scroller | cursor and pointer events realized; ring approximated on boxes, controls keep the system focus visual | by its table | CSS | yes | no pointer cursor; ring as attributes |
| Control parts | `placeholder:`, `caret-*`, `selection:`, `accent-*` | placeholder, selection, and accent through the controls' own properties and resources; caret where exposed | mostly unavailable (the common controls do not expose them) | by its table | CSS | yes | mostly unavailable |

WinUI 2 answers each row in its own table, realizing most of what WinUI 3 does
through the operating system's composition layer.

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

## Relationships on another node

*Planned (Milestone 68).* `group-*`, `peer-*`, `in-*`, and `has-*` make a node's
style depend on another node's interaction or form state; they resolve by
bounded lookups — up to the nearest named group or ancestor in that state, back
to an earlier sibling, down to direct children — through a dependency index
that re-resolves only the nodes whose conditions name the node that changed,
without a render. They are part of the vocabulary a developer arrives with, so
they are built rather than left to the props route; that route stays the one
the component library prefers wherever typed state reads more clearly.

## Container queries

*Planned (Milestone 68).* `@container`, `@sm:`, `@md:`, `@max-*:`, and
`@min-[…]:` decide by a container's resolved inline size. As in the browser, a
query container's inline size may not depend on its children, so a layout
settles in at most one extra pass; a container that breaks the rule is reported
by the layout diagnostics.

## Generated content

*Planned (Milestone 68).* `before:` and `after:` as decorative child nodes the
reconciler inserts, hidden from the accessibility tree, keyed from their parent.

## The whole Tailwind CSS vocabulary

*Planned (Milestone 73).* The vocabulary is Tailwind CSS v4 at a pinned upstream
release, taken whole, and the pin follows the current release. Every upstream
utility, variant, modifier, and directive sits in one row of a generated
coverage table: compiled in a range, compiled as a relationship, passthrough
only, or refused with the reason and the replacement. A corpus generated from
upstream's own compiler, only when the pin moves and never in a build, holds the
declarations upstream emits for each class, and the framework's must equal them.

What upstream spells as a selector is, here, almost always a fact the framework
already holds, and compiles from that fact:

- `aria-*:` from the node's accessibility state; `data-*:` from the node's own
  typed values (`with_data`, or a `data-*` attribute in markup);
- `checked:`, `invalid:`, `user-invalid:`, `required:`, `placeholder-shown:`,
  `read-only:`, and the other form states from the forms model; `open:`,
  `inert:`, and `focus-within:` from the node and the focus path;
- `contrast-more:`, `forced-colors:`, `portrait:`, `print:`, `pointer-fine:`,
  and the other media features from the environment; `max-*:` and stacked
  breakpoints from the size classes;
- `starting:` as an animation from the node's initial values; `not-*:` as a
  negated condition.

Also: `!` as a documented precedence step, negative and fractional values,
arbitrary properties (an ordinary declaration over a typed property, host
passthrough otherwise), a compile error for two classes setting the same
property under the same condition (until then the later one wins, as said
above: [Which declaration wins](#which-declaration-wins)), and conditional composition
(`classes!("px-4", active => "bg-primary")`) with every fragment still a checked
literal. An upstream style file compiles as written — `@import "tailwindcss"`,
single-class `@layer components` rules, `@source`, functional `@utility`,
`@variant`, `@property` — or names each line it refuses; `@plugin` and
`@config` stay refused, since no build runs JavaScript. `rustnative fmt` sorts
class strings into upstream's canonical order, and `rustnative import tailwind`
converts an existing project's style entry point.

Host capabilities upstream has no word for — the host materials
(`material-mica`, `material-acrylic`, …) and elevation tokens — are framework
utilities in a namespace upstream does not use, listed in the coverage table as
framework additions.

## Host passthrough (optional)

*Optional (Milestone 68), taken up on demand.* Host styling with no typed equivalent, allowed only
under a target variant naming a host that speaks a styling language of its own
(`web:[mask-type:alpha]`). The core carries it uninterpreted to that backend
alone; it is outside the equivalence suite, printed by `rustnative expand` as
passthrough and unverified, emitted into the generated stylesheet rather than
inline, and counted per project. It is the escape hatch for style (2.6), not a
styling channel: adding the property to the extended range is always the
preferred route.

## Windows: three control sets, one shell

*Planned (Milestone 71).* The Windows backend realizes the tree in WinUI 3 by
default — the host's current control set, composed through one visual layer —
inside its Win32 windows. Where the Windows App SDK runtime cannot load, it
falls back to WinUI 2 over the operating system's own XAML; where no XAML can
run, to the Win32 common controls the backend was first built on. The choice is
made once at launch and reported, never by `cfg`, and each set has its own
table: `rustnative_style::WINDOWS_WINUI3`, `WINDOWS_WINUI2`, and `WINDOWS` for the
common controls.

Under every set a native control keeps what the host gives it — its shape,
focus visual, text editing, and accessibility — and the backend never captures a
control's output into a bitmap or replaces a XAML control's template. Under the
XAML sets, the host itself transforms, clips, fades, and shadows a live control
without capturing it, so those rows are realized on controls too; filtering,
masking, or blending a control's own pixels stays unavailable, because that
would be capture.

WinUI 3 is the richest native host the vocabulary reaches, and its table is
written to use all of it: every row it leaves unavailable names the host limit
behind it (Milestone 73 tracks that count).

Milestone 69, in this order:

1. **Scale** *(done, 2026-10-14)*. Layout runs in logical pixels, scaled by
   each window's DPI where geometry reaches Win32; fonts, padding, rounded
   regions, canvases, and surfaces follow the same factor; `WM_DPICHANGED` is
   handled live on the same windows (`rustnative_style::WINDOWS_UNITS`). Under
   the XAML sets, XAML scales its own tree by the island's rasterization scale,
   held to the same rounding rule.
2. **Composition** *(planned)*. Under the XAML sets, the control sets' own
   visual layer realizes corners, shadows, gradients, masks, filters, backdrop
   filters, blends, fades, 2D and 3D transforms, and compositor-thread motion.
   Airspace remains only where a child window remains — an adopted foreign
   window, or a surface for a graphics API that needs a window handle. Under the
   common controls, DirectComposition behind framework-owned containers is a
   time-boxed prototype with every child window's airspace limit stated, adopted
   or not on the record.

## What bounds the payoff

The extended range, once Milestones 67, 69, and 71 build it, shows unevenly, and
that is stated rather than discovered. It shows in full in the browser and under WinUI 3, widely on Linux, in the
headless backend, and on the layer-backed hosts still to come; WinUI 2 shows
most of it; the common controls, as a fallback, show the narrower answers and
list what they leave out (`fallback_styles`); the terminal shows each guard's
fallback. Guards and declared fallbacks make the difference honest; they do not
make it equal.

The cost is ongoing: every property is an answer owed by every backend and
control set, including those not yet written. That is why properties arrive by
family with their tests, and why a family no host realizes beyond the browser is
not added for the browser alone.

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

- `PLAN.md` 2.2 (decorate the box), 2.14 (the six rules and the three ranges),
  Milestone 27 (timelines), Milestone 58 (the portable range), Milestone 67
  (the extended range), Milestone 68 (relationships, container queries, and the
  optional passthrough), Milestone 69 (Windows scale and composition),
  Milestone 71 (the Windows control sets), Milestone 73 (the whole Tailwind
  vocabulary), Web milestone C (the browser's mapping).
- `docs/web/layout-mapping.md`: how the browser receives styles.
- `docs/linux.md`: how GTK receives them.
- `docs/conformance/new-backend-checklist.md`: what a backend owes.
- `docs/tokens.md`: the token file and design-token import.

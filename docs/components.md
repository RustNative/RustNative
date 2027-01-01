# Components

`PLAN.md` Milestone 48. The `rustnative-components` crate is what
applications are built from, above the native primitives. Its styles are
written against semantic role tokens, so one token set restyles all of it
(`docs/tokens.md`). `examples/gallery` is an application built only from the
library and one token set.

## Using a component

Every component is a `Component` with a `…Props` type. That makes it usable
in both syntaxes:

```rust
// Builder
let save = context.child_with_props::<ActionButton, _>(
    "save",
    ActionButtonProps { text: "Save".into(), variant: ButtonVariant::Primary, command: Some(SAVE) },
    ActionButton::new,
);

// Markup; props left out take their defaults
let field = rsx! { in context, <TextField key="name" label="Name" value={name} /> };
```

Values a component changes are **bound**. The parent passes a `Store`, the
component writes to it, and the parent reads it with `context.select`.
Actions are **commands**. A button bound to a command invokes it, and the
component that declared the command handles it. The menu, the shortcut,
and the button all reach the same place.

Declare a command only in the component that performs it: whoever declares it
receives it, and nobody above does. A component that only shows a button for
another's command, as `Dialog` does for its two, may give that command a key
with `ComponentContext::bind_shortcut`. The key does what the button does.

**Enter or Space that is held down acts once, on every host**: at a button, a
link, a check box, a switch or a choice, and in a shortcut, such as Ctrl+Enter
to send. A host repeats the press of a key that is held down, and what the key
asks for may be to send or to delete. (In a text both go on typing.) Most
terminals do not say that a key is held, and cannot keep to it
([tui.md](tui.md#input)). A component that answers `Event::KeyDown` itself hears
every repeat, and `repeated` says that it is one: let what sends or deletes
answer the first press alone.

Any other shortcut of a command, held down, runs it again and again on Windows,
GTK and in the terminal, as an undo wants it; on Android it runs once for each
press. Disable a command that sends or deletes while it runs.

The dialog on top answers Enter and Escape alone, wherever the focus is; the last
one in the tree is on top, and a `CommandPalette` is one too. No command of what
is under it answers either key, also where the dialog has no use for it, and no
control there does. A page that shows a dialog of its own making gives the key to
a command that has its button in it, or has none. Every other shortcut goes by
the focus, also under a dialog.

Enter confirms a `Dialog`, on every host, unless what it confirms is
`destructive`: that takes its button. Enter then confirms only with the focus on
that button, on Cancel it cancels, and anywhere else it does nothing, whatever key
the page declares for the command. A dialog of your own does the same if it gives
Enter to a disabled command of its own (`bind_shortcut`). A button, a link, a list of choices or
text of several lines that has the focus in the dialog keeps Enter for itself; a
field of one line, a check box, a radio button, a slider and a read-only text do
not, also on a host whose own answers it (GTK's check box). Each press answers once: the Enter
that opened a dialog does not confirm it while it is held down. While what it
confirms is disabled, Enter does nothing, in the dialog or under it. In a
WebAssembly subtree no command's key works yet, nor do Enter and Escape in a
`Dialog`: there its buttons answer it.

A dialog that pays, sends or deletes turns its command off once it has done so:

```rust
context.command(Command::new(PAY, "Pay").shortcut(PAY_KEY).enabled(!self.paid));
```

To leave the dialog out of the page is not enough. Its button takes no press then.
But as long as the page asks for the dialog (`context.child`), its commands are
there: the shortcut, a menu and the command palette still pay. A dialog that the
page does not ask for any more is gone with its commands.

A key pressed while a drop-down's list, a calendar or a field's own menu is open
is that one's alone, on Windows, GTK, Android and in a terminal: Escape closes the list and not the dialog
under it, Enter chooses from it and confirms nothing. The component hears what was
chosen, and no key.

The buttons of a `Toolbar`, the tabs of a `TabView` and the destinations of an
`AdaptiveNavigation` are one stop of Tab each, and the arrow keys go along them:
a tab or a destination is chosen as the focus comes to it, a tool is not. So is
what an application builds itself of buttons in a container with the role
`Toolbar`, or of buttons with the role `Tab` in a `TabList`. On Android each of
these buttons is a stop, as any view is there; a `Node::tab_bar` is one stop.

## The components and their accessibility

The roles below are asserted in every state of each component
(`crates/rustnative-conformance/tests/a11y_lint.rs`).

| Component | Realized as | Semantics |
|---|---|---|
| `ActionButton` | the host button | button; primary, secondary, and destructive variants |
| `TextField` | the host edit | text input named by its label; an error message is a polite alert |
| `SearchField` | the host edit | text input named "Search …" |
| `RadioGroup` | host radio buttons | a named group of radios |
| `Card` | a container | a group named by its title, which is a level-3 heading |
| `Badge` | a label | static text in a tone: neutral, accent, or danger |
| `Avatar` | a picture or initials | an image named by the person |
| `EmptyState` | labels and an optional action | a heading and its message |
| `ProgressIndicator` | the host progress bar | a progress bar, determinate or not |
| `Toolbar` | host buttons | a toolbar of command buttons |
| `Dialog` | a container | a dialog; button order follows the host's idiom (`docs/idioms/windows.md`) |
| `Toast` | a label | its message is a polite status (its button is not read out); it dismisses itself |
| `TabView` | a tab strip and a panel | a tab list and a tab panel |
| `ListView` | a virtual list | a list, named by its `label`, with position-in-set and selection |
| `SectionedView` | a virtual list of sections | a list, named by its `label`, of headings and a list per section, named by its title |
| `DataTable` | a table of cells | a table, named by its `label`; the header of the sorted column says how it is sorted |
| `TreeView` | a list of tree items | a tree, named by its `label`, with level, expanded state, and position |
| `CommandPalette` | an edit and a list | a dialog that filters the command registry |
| `AdaptiveNavigation` | a bottom bar, rail, or sidebar | a tab list of destinations |
| `Chart` | a canvas | a table of every data point, read by arrow keys |

The native controls of Milestone 48 part 1 (`Node::checkbox`, `slider`,
`select`, `date_picker`, and so on) are primitives the components build on.
Each is the host's own control.

## The behaviour layer

`rustnative_components::behaviour` holds focus, keyboard, and selection for
composite controls. None of it depends on appearance (`C19`):

- `ListSelection`: single, multiple, and range selection; a typed letter goes to
  the next item that begins with it.
- `TabsBehaviour`: tabs with automatic or manual activation.
- `MenuNav`: menus, including type-ahead.
- `TreeNav`: trees, with expand and collapse on the arrow keys.
- `GridNav`: two-dimensional grid navigation.
- `Combobox`: an input with a filtered popup.
- `DateEntry`: segmented date entry.

The library's components are built on these. A custom-drawn or terminal
control uses the same types, so its keyboard behaviour matches the
library's.

Left and Right are the directions the user sees: where the layout goes from
right to left, `key(…, rtl)` lets them change places, so that Left opens a
tree's item and moves on in a grid, the tabs, and a date. The library's
components pass the environment's `LAYOUT_DIRECTION`. A `Chart` draws its
categories from left to right in every layout, and its arrows follow the plot.

## The keyboard in a list and a tree

A `ListView` and a `TreeView` have one current row. The arrow keys, Home, End
and a letter go from it, a click makes the clicked row the current one, and the
keyboard is always at it: Tab stops there and at no other row, it is scrolled
into view, and it is what a screen reader reads. Enter and Space do what a click
on it does, once. A component hears `Event::KeyDown` for them before the row's
`Event::Click`, and must not answer both.

A list or a tree of your own does the same: only the current row is
`focusable(true)`, and an arrow key moves the keyboard with it.

```rust
let info = AccessibilityInfo::new(AccessibilityRole::ListItem);
Node::button(format!("row-{index}"), name).with_accessibility(info.focusable(index == self.current));
// in `render`, after an arrow key moved `self.current`:
context.input().focus(format!("row-{}", self.current));
```

`InputRequests::focus` moves the keyboard to a node of the same component, for a
code that goes on to its next box and a form that goes to its first mistake too.
Its documentation says when nothing happens: it never takes the keyboard from
where the person has gone in the meantime.

## Choosing in a tree

`TreeView` writes two stores. `selected` is the id of the item the arrows or a
click last reached; set it, and the tree goes there and opens what the item is
in. `activated` is the id of the item without children chosen by a click, Enter
or Space, and an application opens that one. On an item with children these open
or close it, and `activated` stays:

```rust
let opened = self.opened.clone();
let (file, _) = context.select(&self.opened, move |file| (file.clone(), opened.version()));
```

The version is there because the same item can be chosen twice.

## Adaptive navigation and the command palette

`AdaptiveNavigation` picks its form from the size class of the space its
parent gives it (`C22-3`), which in a split window is not the window's:

- **Compact:** a bottom bar, whose destinations share the width.
- **Medium:** a rail, as wide as its longest name.
- **Expanded:** a sidebar, at least 240 wide.

Each form shows the whole names. A bar with more names than fit is a sign to
have fewer destinations.

`CommandPalette` filters the commands the application declared
(`palette_matches`) and invokes the one chosen (`C20-3`). Once something is
typed, Enter invokes the first that is found and can be used. Escape invokes the
command that you give as `dismiss`: declare it where you show the palette, and
take the palette out of the view there. Without one Escape does nothing.

## Grids: typed layout data a container owns

`Node::grid` places its children in tracks (`C18-1`):

- `Track::Fixed` is a size in pixels.
- `Track::Auto` is the content's natural size.
- `Track::Fraction` is a share of what is left, like CSS `fr`.

A child says where it goes with `LayoutStyle::grid`. A child without a
placement takes the next free cell. Both syntaxes carry it:

```rust
Node::grid("form", GridStyle::new([Track::Fixed(120), Track::Fraction(1)]).gap(8), LayoutStyle::new(), [
    Node::label("name-label", "Name"),
    Node::text_input("name", ""),
    Node::label_with_layout("note", "Required", LayoutStyle::new().grid(GridPlacement::at(1, 0).span(1, 2))),
])
```

```rust
rsx! {
    <Grid key="form" tracks={tracks}>
        <Label key="name-label" text="Name" />
        <TextInput key="name" value="" />
        <Label key="note" text="Required" grid={GridPlacement::at(1, 0).span(1, 2)} />
    </Grid>
}
```

## Password fields

A text input is masked with `Node::masked` (`masked` in markup). The component
still gets the real text in `Event::TextChanged`. The inspector and
recordings withhold it, and `Debug` of a node prints `<masked>`.

A node that draws the text typed in it itself (a canvas, a surface, a column
or a row that takes `Event::TextInput`) says with the same `masked` that it is
a secret's. What it draws is yours: draw a mark for each character, not the
text. The rest of this section holds for it as for a text input, but the
keyboard is not told yet, and may suggest or learn what is typed.

A host that masks shows a mark for each character, and tells assistive
technology that the field is a password field and never what it holds.

Every host masks: Windows, GTK, Android, the web, the terminal, headless.

On the web the value is only the input's property, never its `value`
attribute or part of the server's markup. The page's own scripts can still
read the property. The component's state holds the value too, so do not
write it to storage yourself or give it as the state a page starts from.

The runtime writes no such state to the browser's storage. Once an island has
drawn a masked input or editor, empty or not, nothing of that island is kept until the
page is left, also while a "show password" button has the input in clear:
neither for a return to the page (back, forward), a reload for
a new version or in development, nor of a `persist` island, whose earlier
kept state is removed. It starts again from the page's state, its other
fields included. Put a password field in an island of its own to keep the
rest. An input that starts in clear and was never drawn masked counts as an
ordinary one, and its text is kept: start with it masked. A form's `reset` empties a masked input, and a page without scripts
shows it empty.

```rust
Node::text_input("password", self.password.clone()).masked(true)
```

```rust
rsx! { <TextInput key="password" value={self.password.clone()} masked /> }
```

`TextField` has it as a property:

```rust
rsx! { in context, <TextField key="password" label="Password" value={password} masked /> }
```

A type of your own that holds a password prints it if it derives `Debug`.
Write its `Debug` by hand without the password, or hold it on the server as a
`rustnative_server::config::Secret`.

## Lists

`rustnative_data::list` has two parts (`C26`).

- **`Projection`** is a view over a source slice. It holds the indices,
  never copies of the rows. `filter`, `sort_by`, `sort_by_key`, and
  `reversed` rearrange the indices. `group_by` splits them into sections.
- **`diff_keys`** compares the keys a list showed with the keys it shows
  now. It reports removals, insertions, and the fewest moves: every row
  outside a longest increasing subsequence.

Keyed rows are already reconciled by identity. The diff is what a list uses
to animate a change:

- A moved row slides natively if it declares a `Position` transition.
- An inserted row can fade in.
- A removed row can fade out.

`SectionedView` is a compositional list. Each section has a header and its
own layout: a list, a grid of N columns, or a carousel. The sections are
the items of a Milestone 28 virtual list, so only the sections on screen
exist. `activated` is a `Store` with the item last chosen, by a click, Enter or
Space: its section, and its place there.

## Matched geometry

`Node::with_shared_id("photo-7")` gives a node a shared identity (`C25`).
When a render removes one node with that identity and adds another, the new
node moves and resizes from where the old one was. A thumbnail grows into
its detail view.

- The motion is the arriving node's `Position` transition, or a 250 ms ease
  if it declares none.
- Under reduced motion, the change is instant.
- `rustnative_core::matched_geometry` does the pairing. It is portable.
  Windows has no shared-element transition of its own, so its renderer
  animates the pair with its ordinary geometry transitions.

## Documents

`rustnative_data::document::DocumentController` owns one document (`C27`).
It provides:

- open, save, save as, and revert;
- autosave after a pause in editing;
- dirty state, measured against the saved content, so undoing back to it
  is clean again;
- per-document undo, bound to the standard `UNDO`, `REDO`, and `SAVE`
  commands through `handle`;
- external-change detection (`external_change`).

`RecentDocuments` keeps the ten newest paths. It is serializable, so it is
persisted with the rest of the application's state.

Windows conventions:

- **One window per document.**
- **Title.** `*name - App` while unsaved.
- **Save on an untitled document** asks for a path through the host's save
  dialog (`save_dialog`).
- **Saving writes beside the target and renames over it.** A failed save
  never leaves half a file.

## Charts

`Chart` draws line, area, bar, scatter, and pie charts on the draw-list
path. Its accessible form is a table with a cell for every data point,
named "series, category: value". The arrow keys move through the points,
and each one is announced. It is not an image with a label.

A value that is not a finite number (NaN, ±∞) is a missing point, and so
is a category past the end of a shorter series. A missing point is not
drawn and does not stretch the scale. It still has a cell, the arrow keys
reach it, it is announced as having no value, and the summary counts it
as missing. Values past the last category belong to no category, so the
chart ignores them: they are not drawn, scaled, read out, or summarized.

With several series, or a pie, a legend under the plot says which color is
whose. The colors differ in lightness as well as in hue, up to six; a seventh
series has the first one's again. The ground, the lines, and the text are the
theme's `surface`, `border`, and `muted` roles, so a chart is dark in a dark
scheme. The host's `LocaleService` writes the numbers.

## Component text

The text a component shows of its own accord, such as "Dismiss", "Clear",
"Working…", a percentage, and the chart's announcements and summary, comes from
the `STRINGS` environment key (`Strings`). So does a text its props leave empty:
a dialog's "OK" and "Cancel" and a search field's "Search". The defaults are
English. An application that translates provides its own table with
`context.provide_env(&STRINGS, strings)`.

## Host content

See `docs/guides/host-content-controls.md`. Web content, media, and camera
preview are capability-guarded nodes. When a capability is absent, the
application's fallback is shown instead.

## Text profiles

`TextProfile` declares which scripts a target renders. An embedded target
with a bitmap font states `TextProfile::new([Script::Latin])`. An
application checks its catalog strings against it (`check`), so an
unsupported string is found in a test, before a person sees boxes. Windows
renders every script (`TextProfile::full()`).

## Migration notes

- `ListView`, `SectionedView`, and `DataTable` fill the height their parent
  has to give. In a parent that sizes to its content, where they used to be
  0 high, they are as high as their items, up to ten rows or three sections.
  In a parent lower than that, they are as high as it leaves them, and
  scroll.
  Their props have a new field, `height`: `Some(height)` replaces both.
  A `DataTable`'s rows have no padding above and below their cells, which it
  used to squeeze to 0 high.
- `Toast`'s `Component::Message` is now `u64` (it was the message text). A
  timer belongs to the store write that started it, so an older timer no
  longer closes a newer toast that has the same text (L8-F18).
  Applications never send this message, so only code that names the type
  changes.
- `DataTable` sorts every number before any text. Before, it compared
  mixed cells as text, which is not a total order and could panic (L8-F11).
  "NaN", "inf" and "infinity" are text, since a person can be called Nan.
  Text sorts as the host sorts it (`LocaleService::compare`), which has to be
  one order of all texts.
- `Idioms` and `IDIOMS` are `rustnative_core`'s (`rustnative_components` still
  names them), and each backend provides its own: a dialog on Linux and Android
  has Cancel first. `Idioms::mark_destructive`, which nothing read, is gone.
- Enter confirms a `Dialog` that is not `destructive`. A component that shows
  one and answered Enter for it itself no longer should.
- `AdaptiveNavigation::style_for` and `NavigationStyle` are gone.
- `DataTable` and `SectionedView` have a `label`, their accessible name, and
  `SectionedView` a store for the item that was chosen (`activated`).
- `rsx!` and `.rsx` markup evaluate every attribute value and braced
  child once, in the order written, before the node is built (U32, L2-F38).
  Before, layout attributes ran first, then constructor arguments, then
  modifiers. A closure nested inside a value (`Some(|x| …)`,
  `Box::new(|x| …)`) no longer takes its parameter types from the
  attribute and fails with E0282: annotate the parameters. No codemod: the
  order a program relied on cannot be read from its source.
- Markup nests within a budget (`rustnative_markup::MAX_DEPTH`): each
  element, fragment, or `if`/`match`/`for` level costs 1, each bracket of
  the Rust inside markup costs `RUST_GROUP_COST`. Deeper markup is the
  error "markup is nested too deeply" (U32, L2-F6), where it used to
  overflow the compiler's or a build script's stack. The budget is 160
  (U32 fix round 1; it was 256 levels of any kind, which did not fit the
  stack for nested `if`s): split deeper markup into components.
- `rsx!` keeps the Rust inside markup as written and leaves parsing it to
  rustc, as `.rsx` files always did (U32 fix round 2): a syntax error in an
  attribute value or a braced child is now rustc's error at the same span,
  not the macro's "expected one expression inside the braces". A
  condition, scrutinee, iterated expression, guard, or pattern still has
  its end found by the macro, and past its first 8 tokens each token costs
  a level of the budget: bind a long one to a name before the markup.
  `rsx!(in context, …)`'s context runs to the first `,` outside brackets.
  A spread outside braces is a plain path (`..defaults::label`); one with
  generic arguments goes in braces (`..{props::<T>()}`).
- `rustnative_markup::Markup` no longer implements `syn::parse::Parse`:
  call `rustnative_markup::parse_markup`, which bounds the nesting first
  (U32 fix round 1).
- The `.rsx` build removes lowered output whose `.rsx` source was deleted
  or renamed, so a `rsx_mod!` or `mod` that still names it fails to build
  instead of compiling the stale copy (U32, L2-F35).
- Node identity: `NodeId::from_key` gives the same id for a key for as long
  as anyone outside a render may hold it. A key asked for outside a
  component's render (a `MenuBar`, a prebuilt `Node`, an `update` that
  compares a target with `NodeId::from_key("save")`) keeps its id for the
  life of the thread. A key that only renders made keeps its id while a
  node with it is mounted, or one that has a virtual element or a shared id
  of that key; once it has been gone for more than two commits
  it may be forgotten, and asking again gives a new id (U32). So keep keys,
  not ids, for nodes a render made: remember an event's target by
  `target.local_key()`, and compare with `target.is_key("row-7")`, which
  does not intern. `NodeId::interned_keys()` reports the table's size.
- `ListViewProps` and `TreeViewProps` have a `label`, the accessible name
  of the list or tree itself, which takes keyboard focus and had none (U36,
  L8.1). A struct literal without `..Default::default()` needs it.
- `rsx_mod!(pub inbox in "screens/mail")` declares a `.rsx` file in a
  directory under `src` (U36). The core's own changes of the same unit are in
  the migration notes of `rustnative_core`'s crate documentation.

- The row of a `Toast` has no role any more, and its message label is the
  polite status (U36b): a screen reader read the Dismiss button out with every
  message. A test that looks for `AccessibilityRole::Status` finds the label.

- The store bound to a `ListView` becomes `None` when the item it names is gone.
  While the list has no items it stays, as they may still be loading.
- `TreeViewProps` has the stores `selected` and `activated`: a struct literal
  without `..Default::default()` needs them, and one with it makes new ones each
  time, so an application that reads them keeps its own. A row is shown selected
  only once it is; the first one used to be from the start. `TreeNav::toggle` on
  an item without children does nothing; a click is `TreeNav::click`.
- A `Chart` with several series, and a pie, is higher by its legend. The first
  arrow key arrives at the first point, where it went past it.
- `ListSelection::key`, `TreeNav::key`, `GridNav::key`, and `DateEntry::key`
  take `rtl: bool` last, as `TabsBehaviour::key` does.
- Enter and Space on a row of a `ListView` or a `TreeView` are its click, and
  nothing more: on an item of a tree with children, Enter opens or closes it and
  no longer writes `activated`. Only the current row is a stop of Tab, and the
  list or the tree itself is none: a test that gives the focus to `list` or
  `tree` gives it to the row (`item-0`, `node-<id>`).

## Further reading

- `docs/idioms/windows.md`: the per-host idioms.
- `docs/guides/hybrid-rendering.md`: custom-drawn regions inside a native
  tree.
- `docs/tokens.md`: the token pipeline.

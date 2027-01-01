# Windows idioms

`PLAN.md` Milestone 48 (`C23`). A control can be the same on every host and
still behave differently on each: button order, how things are dismissed,
how a list is walked. `rustnative_core::Idioms` carries what differs between
hosts. Each backend gives its own to the environment (`keys::IDIOMS`), and
components read them there. An application, or a test, provides others with
`context.provide_env(&IDIOMS, Idioms::macos())`.

This page is the whole table for Windows.

## Dialogs

| Behaviour | Windows | Where it is implemented |
|---|---|---|
| Button order | confirm, then cancel ("OK", "Cancel") | `Dialog`, from `Idioms::confirm_first` |
| Default button | the confirming button, unless it destroys something; a button that has the focus is pressed instead | `Dialog`, with `Shortcut::ENTER` |
| Escape | cancels, wherever focus is in the dialog | `Dialog`, from `Idioms::escape_dismisses` |
| Destructive confirm | labelled with the verb ("Delete"), not "OK", and styled `danger` | `Dialog` with `destructive: true` |
| Title | a sentence-case heading, no trailing punctuation | the application's text |

The order of the two buttons on each host:

| Host | Order | Given by |
|---|---|---|
| Windows | confirm, cancel | the Windows backend, `Idioms::windows()` |
| Linux | cancel, confirm | the GTK backend, `Idioms::gnome()` |
| Android | cancel, confirm | the Android backend, `Idioms::android()` |
| Web, a WebAssembly subtree | that of the visitor's system | the browser, once the subtree has begun |
| Web, a page and a Live subtree | confirm, cancel | one order for every visitor, since a page is kept and given to others |
| Terminal, headless | confirm, cancel | the default |

A page that is rendered for one request can look at the request's
`Sec-CH-UA-Platform` or `User-Agent` itself and provide `IDIOMS`; its answer is
then not kept in a cache.

## Buttons and commands

| Behaviour | Windows |
|---|---|
| The primary action of a page | one `ButtonVariant::Primary` button, in the accent role |
| Keyboard access | every command also has its shortcut (`Shortcut`), shown in the menu |
| Standard commands | Ctrl+Z / Ctrl+Y undo and redo, Ctrl+S save, Ctrl+O open, Ctrl+N new, Ctrl+W close, Ctrl+F find (`command::standard`) |

## Lists, tables, and trees

| Behaviour | Windows |
|---|---|
| Selection | click selects; Ctrl+click toggles; Shift+click extends (`ListSelection`) |
| Keyboard | arrows move, Home and End jump, and a typed character jumps to the next match (`MenuNav`, `ListSelection`) |
| Trees | Right expands, then moves to the first child; Left collapses, then moves to the parent (`TreeNav`) |
| Sorting a table | clicking a header sorts ascending, and clicking again sorts descending (`DataTable`) |

Use a virtual list (`ListView`, `Node::virtual_list`) for a list that can grow
long: a plain column keeps native windows for every row, and Windows alone
takes seconds to place two thousand of them.

A click that arrives while a list is changing goes to the row that is under the
pointer when Windows hands the click out, not to the one that was there when
the person pressed. Let a row's Delete be undone, or ask first.

## Transient messages

| Behaviour | Windows |
|---|---|
| Toasts | appear in the window, are announced politely, and dismiss themselves after their duration (`Toast`) |
| Errors in a field | shown under the field, announced politely, with the field keeping focus (`TextField`) |

## Navigation

| Width it is given (size class) | Navigation (`AdaptiveNavigation`) |
|---|---|
| Compact | bottom bar |
| Medium | rail (the Windows 11 navigation-view "compact" pane) |
| Expanded | sidebar (the navigation-view "left" pane) |

## Documents

| Behaviour | Windows |
|---|---|
| Windows | one window per document |
| Title | `*name - Application` while unsaved; `Untitled` before the first save |
| Closing with unsaved changes | a dialog: Save, Don't Save, Cancel, in that order |
| Recent documents | the File menu's list, newest first, ten entries |

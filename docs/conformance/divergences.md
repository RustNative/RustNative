# Backend divergences and driver gaps

The shared conformance suites (`rustnative-conformance`, `suites::all`) run
unchanged on every backend. This page records the two ways a backend may
differ from the headless reference and still pass: a **driver gap**, where
the backend's conformance driver cannot reach an input category yet, so the
suite for that category does not run there; and a **behavioural
difference**, where the backend does what the suite asks in its own units
or its own way, and the suite accepts both.

Anything not listed here is not a permitted difference: the suites fail on
it.

## Driver gaps

Each row is a suite that stops on that backend because its driver answers
`Unsupported`. The table is `rustnative_conformance::gaps::GAPS`, and
`crates/rustnative-conformance/tests/divergences.rs` keeps the two equal. A
suite whose gap is not declared fails on that backend; a suite that runs to
the end while its gap is still declared fails too, so a closed gap cannot
stay listed. The headless reference has no gaps.

A gap is one of two kinds. **platform**: the platform gives a test no way
to drive the category, so no harness can close it. **unwritten**: the
harness could drive it and does not yet; that is owed work, with a line in
OWED.md. `tests/divergences.rs` pins the whole table, kinds included, so a
new gap of either kind is a visible change. A driver enters through the
platform's own event path (a key through the window's key controller, a
pointer through the toolkit's pointer events); where it cannot, the gap
stays declared rather than the driver calling the backend below that path.

The two suites for nodes that take raw text (`composed_text_arrives_once`,
`a_focus_move_commits_what_was_composed`) start where a backend hands core
what the input method said: the GTK, Windows and Android drivers give those
steps themselves, so what an installed input method sends, and in which
order, is not covered by them (`OWED.md`, "Composition on real input
methods").

| Backend | Suite | Kind | Why, and what closes it |
| --- | --- | --- | --- |
| android | `a_composition_commits_into_the_field` | platform | an Android keyboard composes every word it types, and the field reports each step as its text (`TextWatcher`): holding the change back until the commit would keep live text from the component |
| android | `an_arrow_key_follows_what_its_component_did` | platform | Android moves the focus itself, by place and without choosing, among radio buttons as among any views (`arrows_choose_among_radio_buttons`) |
| android | `an_open_list_takes_the_keys_before_its_dialog` | unwritten | Android's driver runs on the main thread, and an open list is a window of its own that comes up only when that thread is free: it needs a driver that sends its keys from the instrumentation's thread |
| android | `arrows_choose_among_radio_buttons` | platform | Android moves the focus itself, by place and without choosing, among radio buttons as among any views (its own `RadioGroup` does too), and chooses with Enter or a tap |
| android | `arrows_go_along_tabs_and_tools` | platform | Android moves the focus itself, by place and without choosing, among the buttons of a bar as among any views, each a stop of Tab (`arrows_choose_among_radio_buttons`) |
| android | `arrows_stay_among_the_rows_in_view` | platform | Android moves the focus itself, by place and without choosing, among radio buttons as among any views (`arrows_choose_among_radio_buttons`) |
| linux | `a_held_enter_or_space_acts_once` | unwritten | the driver has no `hold`: keep the key down with `xdotool keydown` until the X server has repeated it three times |
| linux | `a_key_that_is_held_down_says_so` | unwritten | the driver has no `hold` (`a_held_enter_or_space_acts_once`) |
| terminal | `a_composition_commits_into_the_field` | platform | a terminal's input method composes outside the application and sends only committed text |
| terminal | `a_disabled_or_hidden_node_takes_no_accessibility_action` | platform | a terminal exposes no accessibility tree to assistive technology |
| terminal | `a_focus_move_commits_what_was_composed` | platform | a terminal's input method composes outside the application and sends only committed text |
| terminal | `an_accessibility_invoke_reaches_the_node` | platform | a terminal exposes no accessibility tree to assistive technology |
| terminal | `animation_frames_render_nothing` | platform | the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there |
| terminal | `assistive_technology_is_told_what_is_read_only` | platform | a terminal exposes no accessibility tree to assistive technology |
| terminal | `composed_text_arrives_once` | platform | a terminal's input method composes outside the application and sends only committed text |
| terminal | `reduced_motion_arrives_at_once` | platform | the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there |
| terminal | `reduced_motion_ends_what_is_moving` | platform | the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there |
| windows | `a_held_enter_or_space_acts_once` | unwritten | the driver has no `hold`: send `WM_KEYDOWN` again with bit 30 of `lParam` set, as Windows does for a key that is held down |
| windows | `a_key_that_is_held_down_says_so` | unwritten | the driver has no `hold` (`a_held_enter_or_space_acts_once`) |

## Differences in the reference session

`the_reference_session_leaves_the_same_trace` does the same thing on every
backend: tabs through the reference screen, types into its fields, clicks,
resizes, scrolls, sleeps, wakes and closes. After each step the component must have
heard what it hears on headless, in the same order, and have rendered as
often. A step where a backend differs, by design or, where the row says
"owed", until it is mended, has a row here, which says
what is heard there and how often it renders; the table is `rustnative_conformance::gaps::DIFFERENCES`,
kept equal by the same test. A row whose step no longer differs fails too.

Two things are the host's own and need no row, each once and with one render:
as the window opens, the size and the place it was given; as the last one
closes, `Terminating`, which some hosts tell at once and the others where
their loop ends, after the session.

| Backend | Step | Heard there | Why |
| --- | --- | --- | --- |
| android | cancel | `Click cancel`; renders: 1 | a tap or a mouse click gives a button no focus on Android, so what had it keeps it and the component hears the click alone |
| android | save | `Click save`; renders: 1 | a tap or a mouse click gives a button no focus on Android, so what had it keeps it and the component hears the click alone |
| linux | tab to the name | nothing; renders: 0 | every tab of the strip is a button of its own and a stop of Tab; on the other hosts the strip is one stop (owed: OWED.md) |
| linux | type the name | `FocusLost sections`, `FocusGained name-input`, `TextChanged name-input A`, `TextChanged name-input Al`; renders: 4 | the field gets the keyboard only now, as Tab was still among the tabs before (owed: OWED.md) |
| terminal | type the name | `KeyDown name-input Character('A')`, `TextChanged name-input A`, `KeyUp name-input Character('A')`, `KeyDown name-input Character('l')`, `TextChanged name-input Al`, `KeyUp name-input Character('l')`; renders: 6 | the terminal's driver types with keys, which are told beside the text; the other drivers put the text into the field without its keys |
| terminal | type the address | `KeyDown email-input Character('a')`, `TextChanged email-input a`, `KeyUp email-input Character('a')`, `KeyDown email-input Character('@')`, `TextChanged email-input a@`, `KeyUp email-input Character('@')`, `KeyDown email-input Character('b')`, `TextChanged email-input a@b`, `KeyUp email-input Character('b')`; renders: 9 | the terminal's driver types with keys, which are told beside the text; the other drivers put the text into the field without its keys |
| terminal | close | `KeyDown save Character('c')`, `WindowCloseRequested`; renders: 2 | a terminal's window is closed with a key, Ctrl+C, which is told first; the other hosts close it without one |

## Means a read-only suite lacks

The read-only suites change every kind of control with each means a person has
for it: the keyboard and assistive technology for all, the pointer for those
that hold no text, a paste and an input method for text. Each row is one a
backend's driver does not have. The table is
`rustnative_conformance::gaps::MEANS`, kept equal by the same test: a means
that is missing and not here fails the suite, and so does one that works and
is here.

| Backend | Means | Controls | Kind | Why, and what closes it |
| --- | --- | --- | --- | --- |
| linux | Assistive | Checkbox, Radio | platform | GTK offers a client no action of a `GtkCheckButton`, which both are (asked of GTK 4.22 alone; a `GtkSwitch` and a button have one) |
| linux | Assistive | Select, Date | platform | GTK gives a client no way to choose in a `GtkDropDown` or a `GtkCalendar`: in the open list it can move only the mark, not the choice, and in the calendar it can turn the pages, but choose no day |
| terminal | InputMethod | Text, Masked, Multiline | platform | a terminal's input method composes outside the application and sends only committed text |
| terminal | Pointer | Date | platform | the date is drawn as text: a press chooses its year, month or day, and only a key changes that |
| windows | InputMethod | Masked | platform | Windows gives a password field no input method (`ImmGetContext` has none for it), so that nothing composed is shown or kept; its keyboard on the screen sends keys |

## Behavioural differences

What the suites accept from more than one backend, and why:

- **Scroll offsets are in the host's units.** `Driver::scroll_offset` is read
  back from the host's own objects — logical pixels on headless, rows of the
  realized tree on the terminal, physical pixels between child windows on
  Windows, the adjustment's value on GTK, device pixels on Android. The
  scrolling suite compares an offset only with the same host's earlier
  offset.
- **An animated place is in the host's units**, read as scroll offsets are:
  where the control's window, widget, or view is drawn. On GTK and Android
  the suites run on the thread that draws, so the driver runs each frame the
  display would have asked for itself, on the same path and the real clock.
- **A browser shares a shortage by its own rule.** No suite runs there; its
  own tests hold it to the engine, but for this: in a row too narrow for
  several texts a page narrows them all in proportion, where every other
  backend begins with the longest, so a short one beside a long one can wrap
  on the page alone (labels of 405 and 79 px in 250: 206 and 44 there, 171 and
  79 elsewhere). A minimum or fixed width that it fits in keeps it whole
  everywhere. The rest, with the browsers that cap a height otherwise (Firefox
  162: with margins, and in a container as high as its content; Safari 27.3:
  the latter), is in `docs/web/layout-mapping.md`.
- **The terminal works in cells.** Its layout is quantized to cells of 8 × 16
  logical pixels (`rustnative_style::TUI_UNITS`), a wheel notch scrolls three
  rows, and a resize or a drag lands on the nearest cell; the resize and drag
  suites accept a difference of up to one cell.
- **An accessibility Invoke may arrive as a click.** A host whose button
  implements Invoke itself raises its click, and so does the headless model;
  otherwise the component receives `Event::AccessibilityAction`. The suite
  accepts either, exactly once.
- **On GTK and Android a press scrolls to the focus too.** Everywhere a move
  of the focus by the keyboard, the application or an accessibility client
  scrolls the control into view (`tab_scrolls_the_focused_control_into_view`).
  A press on a control that is partly out of view scrolls nothing on headless,
  the terminal and Windows, where the framework does the scrolling; the
  toolkit does it on GTK and Android, and does not ask what moved the focus.
  No suite presses such a control: `Driver::click` activates a control
  without a pointer on GTK, Windows and Android, so only headless
  (`a_click_scrolls_nothing`) and the terminal (`a_press_scrolls_nothing`)
  have a test of it, their own. That is owed work, with a line in OWED.md.
- **A drop-down's list on GTK opens with the focus on its first entry**,
  whichever is chosen, so Down goes on from the first; on Windows and in the
  terminal it goes on from the chosen one. It is `GtkDropDown`'s own way (seen in
  4.22.4, in a program without this framework too), with a line in OWED.md.
- **One control on Windows is seen as far as 32 767 device pixels down it.**
  Windows keeps the place of a window in 16 bits. A container of any length is
  shown wherever it is scrolled to, but a single label, field, drawing or image
  that is longer stands still when it is scrolled past that, and its end is not
  seen; no other host does that. No suite has one that long. That is owed work,
  with a line in OWED.md.
- **The border of a container is not seen on Windows.** It is drawn into the
  container's window, and the window its content is in lies over all of that.
  Every other host shows it, Android where no child lies on it. The backend's
  test reads the colour that was recorded, not the pixels. That is owed work,
  with a line in OWED.md.
- **A paste or a composition is one change on a native field.** The
  component receives the field's whole new value in `Event::TextChanged`,
  not one change per character.
- **The text in a field begins by its first letter on Android.** All other
  text begins where its view does on every host, at the right in one that
  reads from right to left, and in a browser a field's does too. On Android a
  field goes by what is typed into it, as every field of the system does: its
  caret has to be where the next letter goes. No suite asks for either.
- **On Windows, two quick choices of one item may be told as one.** One
  `SelectionItem.Select` of a UI Automation client reaches a list box or a
  combo box as two equal messages from the system's proxy, and the component
  is told once. The older interface (`LegacyIAccessible.Select`) sends one
  such message a call, so two of its calls for the same item within 250 ms
  look the same and are told as one too. Both ask for the same choice. A
  second `SelectionItem.Select` is always told, and so is a tab bar's, whose
  two messages differ. Exact would need UI Automation elements of our own for
  the items (`uia::subclass::once_a_call`).

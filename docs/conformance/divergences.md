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
harness could drive it and does not yet; that is owed work, and
`gaps::UNWRITTEN` records how many there are, so the count can only be
lowered.

| Backend | Suite | Kind | Why, and what closes it |
| --- | --- | --- | --- |
| android | `a_close_request_reaches_the_root` | platform | Android does not ask an activity before it finishes; the system's back is the navigation command (`BACK`), not a close request |
| android | `a_resize_reaches_the_window_width` | platform | an activity's window takes the size the system gives it; only the system's multi-window mode resizes it |
| linux | `a_composition_commits_into_the_field` | unwritten | the field is a GtkEntry, whose input-method context is private to its GtkText; driving it needs a test input-method module loaded through GTK_IM_MODULE |
| linux | `a_paste_inserts_into_the_field` | unwritten | a paste reads the display's clipboard, which under WSLg is the Windows session's; it needs the private X server (RUSTNATIVE_PRIVATE_X) as a condition the gap table can express |
| linux | `a_resize_reaches_the_window_width` | unwritten | GTK 4 has no call to resize a mapped window; it needs the X server driven directly (xdotool under the private X server), as a condition the gap table can express |
| terminal | `a_close_request_reaches_the_root` | platform | a terminal window's close button hangs up the session (SIGHUP), which ends the process rather than asking |
| terminal | `a_composition_commits_into_the_field` | platform | a terminal's input method composes outside the application and sends only committed text |
| terminal | `an_accessibility_invoke_reaches_the_node` | platform | a terminal exposes no accessibility tree to assistive technology |
| windows | `a_composition_commits_into_the_field` | platform | an IME composition needs an installed input method, which the test machine need not have; WM_IME_COMPOSITION carries no text of its own |
| windows | `a_paste_inserts_into_the_field` | unwritten | WM_PASTE reads the system clipboard, which is the session's; the harness must save every format on it and put them back, or own a clipboard of its own |
| windows | `hovering_enters_the_node` | platform | Windows decides hover from where the real cursor is (WM_MOUSELEAVE tracking), which an unattended test does not own; native_pointer_hover_follows_the_real_cursor covers it on an interactive desktop |

## Behavioural differences

What the suites accept from more than one backend, and why:

- **Scroll offsets are in the host's units.** `Driver::scroll_offset` is read
  back from the host's own objects — logical pixels on headless, rows of the
  realized tree on the terminal, physical pixels between child windows on
  Windows, the adjustment's value on GTK, device pixels on Android. The
  scrolling suite compares an offset only with the same host's earlier
  offset.
- **The terminal works in cells.** Its layout is quantized to cells of 8 × 16
  logical pixels (`rustnative_style::TUI_UNITS`), a wheel notch scrolls three
  rows, and a resize or a drag lands on the nearest cell; the resize and drag
  suites accept a difference of up to one cell.
- **An accessibility Invoke may arrive as a click.** On the headless model
  the component receives `Event::AccessibilityAction`; a native host whose
  control implements Invoke itself raises the control's click instead. The
  suite accepts either, exactly once.
- **A paste or a composition is one change on a native field.** The
  component receives the field's whole new value in `Event::TextChanged`,
  not one change per character.

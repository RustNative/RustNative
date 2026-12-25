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
| android | `a_close_request_reaches_the_root` | platform | Android does not ask an activity before it finishes; the system's back is the navigation command (`BACK`), not a close request |
| android | `a_drag_reports_its_movement` | unwritten | the driver must enter through RnPointer: a mouse MotionEvent (SOURCE_MOUSE) dispatched to the activity's window, not the pointer route below it; unverified until a device run |
| android | `a_lifecycle_change_reaches_the_root` | unwritten | the driver must enter through RnActivity's onPause and onResume, which only the system calls; it needs the activity paused and resumed from outside (`am` from the device-test host) |
| android | `a_resize_reaches_the_window_width` | unwritten | RnLayout.onSizeChanged reports every size change, so laying the root out at another size, or rotating the activity, drives it; the driver is not written |
| android | `hovering_enters_the_node` | unwritten | the driver must enter through RnPointer: an ACTION_HOVER_MOVE MotionEvent (SOURCE_MOUSE) through dispatchGenericMotionEvent, not the pointer route below it; unverified until a device run |
| linux | `a_composition_commits_into_the_field` | unwritten | the field is a GtkEntry, whose input-method context is private to its GtkText; driving it needs a test input-method module loaded through GTK_IM_MODULE |
| linux | `a_lifecycle_change_reaches_the_root` | unwritten | logind's PrepareForSleep arrives on the system bus; the driver must emit it there (a private system bus with a logind stand-in), not call the handler below it |
| linux | `a_paste_inserts_into_the_field` | unwritten | the suites run on the private X server, whose clipboard the test can own; the driver must own the CLIPBOARD selection and send Ctrl+V through XTest, and is not written |
| linux | `a_resize_reaches_the_window_width` | unwritten | GTK 4 has no call to resize a mapped window; the driver must resize the X window itself (xdotool windowsize on the private X server), and is not written |
| terminal | `a_composition_commits_into_the_field` | platform | a terminal's input method composes outside the application and sends only committed text |
| terminal | `a_focus_move_commits_what_was_composed` | platform | a terminal's input method composes outside the application and sends only committed text |
| terminal | `an_accessibility_invoke_reaches_the_node` | platform | a terminal exposes no accessibility tree to assistive technology |
| terminal | `animation_frames_render_nothing` | platform | the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there |
| terminal | `composed_text_arrives_once` | platform | a terminal's input method composes outside the application and sends only committed text |
| terminal | `reduced_motion_arrives_at_once` | platform | the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there |
| terminal | `reduced_motion_ends_what_is_moving` | platform | the terminal draws in cells and applies a position change in one step, with or without motion (`transitions_declared_on_position_change_in_one_step`); only opacity and colours animate there |
| windows | `a_composition_commits_into_the_field` | unwritten | an IME composition needs an input method installed for the test (a text-services test IME); WM_IME_COMPOSITION carries no text of its own |
| windows | `a_paste_inserts_into_the_field` | unwritten | WM_PASTE reads the system clipboard, which is the session's; the harness must save every format on it and put them back, or own a clipboard of its own |
| windows | `hovering_enters_the_node` | unwritten | Windows decides hover from where the real cursor is (WM_MOUSELEAVE tracking); a driver must move it with SendInput, which needs an interactive desktop the test owns; native_pointer_hover_follows_the_real_cursor covers it there |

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

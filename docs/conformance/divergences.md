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

| Backend | Suite | Why, and what closes it |
| --- | --- | --- |
| android | `a_close_request_reaches_the_root` | the device harness has no way to finish the activity as the system's back or recents gesture does |
| android | `a_composition_commits_into_the_field` | the device harness cannot drive the system input method; it needs an InputConnection driver |
| android | `a_drag_reports_its_movement` | the device harness injects no MotionEvent sequences yet |
| android | `a_lifecycle_change_reaches_the_root` | the device harness cannot move the activity through onPause and onResume |
| android | `a_paste_inserts_into_the_field` | the device harness does not drive the system clipboard |
| android | `a_resize_reaches_the_window_width` | the device harness cannot resize the activity's window (multi-window needs the system) |
| android | `a_shortcut_reaches_its_command_before_the_focused_field` | the device harness injects no KeyEvents yet |
| android | `an_accessibility_invoke_reaches_the_node` | the device harness does not call performAccessibilityAction yet |
| android | `hovering_enters_the_node` | the device harness injects no hover MotionEvents yet |
| android | `tab_moves_focus_in_order` | the device harness injects no KeyEvents yet |
| linux | `a_close_request_reaches_the_root` | the GTK harness does not emit close-request on the window yet |
| linux | `a_composition_commits_into_the_field` | the GTK harness cannot drive a GtkIMContext |
| linux | `a_drag_reports_its_movement` | the GTK harness synthesizes no GdkEvents (GTK 4 offers no public way to inject them) |
| linux | `a_lifecycle_change_reaches_the_root` | a desktop session raises no suspend or resume a harness can trigger |
| linux | `a_paste_inserts_into_the_field` | the GTK harness does not drive the display server's clipboard |
| linux | `a_resize_reaches_the_window_width` | the GTK harness does not resize its window under a display server yet |
| linux | `a_shortcut_reaches_its_command_before_the_focused_field` | the GTK harness synthesizes no key events (GTK 4 offers no public way to inject them) |
| linux | `an_accessibility_invoke_reaches_the_node` | the GTK harness does not drive AT-SPI actions yet |
| linux | `hovering_enters_the_node` | the GTK harness synthesizes no motion events (GTK 4 offers no public way to inject them) |
| linux | `tab_moves_focus_in_order` | the GTK harness synthesizes no key events (GTK 4 offers no public way to inject them) |
| terminal | `a_close_request_reaches_the_root` | a terminal window's close button hangs up the session (SIGHUP), which ends the process rather than asking |
| terminal | `a_composition_commits_into_the_field` | a terminal's input method composes outside the application and sends only committed text |
| terminal | `a_lifecycle_change_reaches_the_root` | the synthetic terminal raises no lifecycle transition for job control yet |
| terminal | `an_accessibility_invoke_reaches_the_node` | a terminal exposes no accessibility tree to assistive technology |
| windows | `a_composition_commits_into_the_field` | the native harness cannot drive an IME composition (WM_IME_* needs a real input context) |
| windows | `a_drag_reports_its_movement` | the native harness posts no mouse button and move sequences yet |
| windows | `a_lifecycle_change_reaches_the_root` | the native harness cannot raise a suspend or resume (WM_POWERBROADCAST) yet |
| windows | `a_paste_inserts_into_the_field` | the native harness does not drive the system clipboard (WM_PASTE needs clipboard ownership) |
| windows | `a_resize_reaches_the_window_width` | the native harness does not resize its window yet |
| windows | `an_accessibility_invoke_reaches_the_node` | the native harness does not call UI Automation's Invoke pattern yet |
| windows | `hovering_enters_the_node` | the native harness posts no WM_MOUSEMOVE yet |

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

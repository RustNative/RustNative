# The terminal backend

`rustnative-tui` realizes the application model in a terminal (`PLAN.md`
Milestone 38): the same components, state, layout, identity, and events as
every other backend, with the terminal's own primitives as the host — the
cell grid, its colour depth and text attributes, its key and mouse
protocols, its resize notifications, its alternate screen and cursor, and,
where it has one, its clipboard sequence. A terminal is a real host with its
own conventions, so nothing here imitates a window: there are no title bars,
shadows, or bevels.

In scope: Windows, Linux, and macOS terminals, and embedded Linux consoles —
locally, over SSH, or on a serial line. Out of scope: Android, iOS, iPadOS,
and the browser (a terminal emulator there is that emulator's application).

## Start

A terminal application depends on `rustnative-core` and `rustnative-tui`
only — not on `rustnative-host`, which links the operating system's GUI
toolkit, so the binary runs on a server or a console with no desktop:

```rust
use rustnative_core::{Application, Component, Platform, Size, Window};
use rustnative_tui::{Channel, TuiPlatform};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let channel = Channel::new();
    let services = rustnative_tui::services("com.example.todo", "To do", &channel)?;
    let application =
        Application::with_services(Todo::new(()), Window::new("To do", Size::new(0, 0)), services);
    TuiPlatform::new().with_channel(channel).run(application)?;
    Ok(())
}
```

The window's size is the terminal's. `examples/tui-demo` is a complete
application; `rustnative run tui` runs a project in the terminal it is
started from.

A binary that is both a desktop and a terminal application uses
`rustnative_host::terminal`, `terminal_services`, and `wants_terminal`
(`--tui` before any `--`, which `rustnative run tui` passes, or
`RUSTNATIVE_TARGET=tui` in a debug build only); the project template does.
On Windows such a binary is GUI-subsystem, and in terminal mode it attaches
to the console of the process that started it.

In markup the same view is written the same way — the terminal never sees
either syntax:

```rust
rsx! {
    <Column key="root">
        <Label key="title" text="To do" />
        <Button key="add" text="Add" />
    </Column>
}
```

## Geometry: cells

The core lays out in logical pixels; the backend converts at its boundary
(`PLAN.md` 2.11), by `rustnative_style::TUI_UNITS`:

- one cell is **8 logical pixels wide and 16 high** (`TuiPlatform::with_cell_size`
  changes it). Terminals do not reliably report their font's pixel size, so
  the ratio is the backend's, documented, rather than measured;
- every declared length — fixed sizes, margins, constraints, padding, gaps,
  grid tracks — is rounded to whole cells **before** layout
  (`TreeSnapshot::map_lengths` through `GridMapping::quantize`), half away
  from zero, a nonzero length at least one cell. So the default 12-pixel gap
  is one row everywhere, and the default 24-pixel padding is two rows and
  three columns;
- measured sizes are whole cells (below), so every rectangle lands on cell
  boundaries; a rectangle's two edges are snapped separately, so boxes that
  touch still touch;
- `rem` is one line: the terminal's text size is the person's, never
  reported, so the text scale is 1.

Dense terminal layouts set `padding` and `gap` to 0 on their containers
(`examples/tui-demo` does where it wants to).

### Text: Unicode display width

Text is measured in cells by display width, never by bytes or characters,
per grapheme cluster (UAX #29, through `unicode-segmentation`), from
Unicode 17.0.0's data (`width::generate::regenerate` builds the table from
`EastAsianWidth.txt`, `emoji-data.txt`, and `DerivedGeneralCategory.txt`):

| A cluster whose first visible scalar is | Takes |
|---|---|
| East Asian Wide or Fullwidth, or has emoji presentation | 2 cells |
| an emoji with text presentation (`☎`, `©`, a digit) followed by VS16 or a skin tone | 2 cells |
| an emoji with emoji presentation followed by VS15 | 1 cell |
| East Asian Ambiguous | 1 cell; 2 under a Chinese, Japanese, or Korean locale (`LC_ALL`, `LC_MESSAGES`, `LANG`) |
| a nonspacing or enclosing mark, a format or control character, a Hangul medial vowel or final consonant | 0 cells |
| anything else | 1 cell |

A pair of regional indicators (a flag) takes 2. `RUSTNATIVE_TUI_AMBIGUOUS=wide`
or `narrow` overrides the locale, for a terminal configured against it.
A tab in text is one blank cell. Labels wrap at spaces, then between wide
characters (as CJK text breaks), then inside a word at a cluster boundary; a
wide cluster is never split at an edge.

Bidirectional reordering inside a line is the terminal's: most terminals
draw logical order. Layout mirroring is the backend's (`Capability::RightToLeft`):
rows are mirrored and start-aligned text sits at the right edge.

## Drawn widgets

Every node kind is a drawn widget with the portable semantics — the same
events a native control reports, the same focus rules:

| Node | Drawn as | Keys | Mouse |
|---|---|---|---|
| label | its text, wrapped, start-aligned | — | — |
| button | `[ text ]` | Enter, Space → `Click` | click → `Click` |
| text field | its text, underlined across the field, scrolled to the caret | editing (below) → `TextChanged` | click places the caret, drag selects |
| check box | `[x] label` | Space, Enter → `Toggled` | click |
| radio | `(*) label` | Space, Enter → `Toggled { on: true }`; arrows go to the next one in its container and choose it, Tab leaves them all | click |
| switch | `[on] label` | Space, Enter → `Toggled` | click |
| slider | `───●───` and the value | arrows ±1, Page ±10 %, Home/End → `ValueChanged` | click and drag on the track |
| progress | `[████░░░]  40%`, or a moving block while unknown | — | — |
| select | the choice and `▾`; open, a bordered list below it (above if no room) | arrows change it closed; Enter/Space/Alt+Down open; in the list arrows, Enter, Escape → `SelectionChanged` | click opens, click chooses |
| list box | an item per row, `>` marking the chosen one; it scrolls to its selection when that changes, and otherwise stays where it was scrolled | arrows, Page, Home/End → `SelectionChanged` | click chooses, wheel scrolls |
| date picker | `YYYY-MM-DD`, the focused part reversed | Left/Right choose the part, Up/Down step it (staying a date) → `DateChanged` | click chooses the part |
| spinner | `< 7 >` | Up/Down, Page, Home/End → `ValueChanged` | click: `<` side down, `>` side up |
| separator | `────` | — | — |
| link | underlined text | Enter → `Click` | click |
| multi-line text | soft-wrapped, scrolled to the caret | editing, Enter breaks lines, Up/Down by visual line | as a text field |
| image | half blocks `▀` (two pixels a cell); `[name]` with no colour | — | — |
| tab bar | ` One  Two ` with the chosen tab reversed | Left/Right, Home/End → `TabSelected` | click a tab |
| canvas | its draw list rasterized to cells (`rustnative_drawlist::raster`): fills as backgrounds, strokes as box drawing, text, images as half blocks; rotations by their bounding box | `TextInput`, `KeyDown` | `PointerDown/Move/Up` with the hit region |
| row / column | its background, a box-drawn border when it declares one, a scroll bar when it scrolls down | Page Up/Down scroll | wheel scrolls three rows |

A read-only control (`AccessibilityInfo::read_only`) takes the focus, but no
key, press or paste changes it: the caret moves in a field, whose text can be
selected and copied, not cut; a list box's cursor moves, its choice stays; a
select opens no list. (An open one closes when the application makes the
select read-only, disables it or hides it.) It
looks as an editable one does: what tells the two apart is the application's.

A column that scrolls down (`Overflow::Scroll`, or a vertical virtual list)
keeps its last column of cells — the first, right to left — for the bar,
whether its content overflows or not: content is laid out beside the bar,
never under it, and does not reflow as it grows past the container
(`IntrinsicMeasurer::scroll_gutter`). A row with `Overflow::Scroll` scrolls
sideways, with no bar; it gives up the column and draws the bar only while
its content is also higher than it. The outermost container scrolls
whatever its overflow when its content is longer than the window, which a
person cannot always make larger; any other scrolls only when it is asked
to, as on every host. What does not fit a container of a fixed size that
clips is hidden from the keyboard too, here as on every host: the focus goes
to it and nothing scrolls, so such a container wants `Overflow::Scroll`. A
widget draws only on the cells that show of it, and only a shown cell takes
a click.

**Editing** moves by grapheme cluster, by word with Ctrl, to line or text
ends with Home/End (Ctrl for the text); Shift extends the selection; typing,
paste, Backspace, and Delete replace it; Ctrl+A selects all; Ctrl+C copies,
Ctrl+X cuts, Ctrl+V pastes (from the terminal's clipboard where it answers
OSC 52 reads, within 30 seconds for one that asks the person first,
otherwise from what was copied in the application — the
terminal's own paste, Ctrl+Shift+V or right-click, arrives as a bracketed
paste either way). A field keeps what was typed until a render supplies a
different value, the controlled-input contract every backend implements.
A masked field (`Node::masked`) shows `•` for each character. Copying and
cutting do nothing in it, and Ctrl with an arrow, Backspace, or Delete goes
to the text's end on that side: where its words end is not told.

**Focus** is the portable model unchanged: Tab and Shift+Tab visit every
focusable, enabled, shown node in tree order and wrap; a click focuses the
nearest focusable node; focus moving to a node out of view scrolls it in,
each container around it by no more than it takes. A node inside a hidden
or fully transparent container is not shown.
Scrolling is a viewport change and renders nothing (`PLAN.md` 2.10).

**Windows** stack: a second window an application opens covers the first
and titles the terminal; closing it shows the one beneath.
`MultipleWindows` is not advertised.

**Keys the host keeps:** Ctrl+C requests the shown window's close (the
primary window's close ends the application) unless a command bound to it
or a field with a selection takes it, and the component can keep the window
open (`WindowRequests::keep_open`); Ctrl+Z suspends on Unix unless a
command takes it.

## Style

Styles are realized where they differ from the default theme's resolution
for the same kind and state: the default theme stands for the terminal's own
look (its default colours, SGR 39/49), so an unstyled application looks like
the terminal it runs in, light or dark. `rustnative_style::TUI`:

| Property | Answer |
|---|---|
| `color`, `background-color` | approximated: the terminal's colour depth (below); a cell has no alpha, so a translucent colour is mixed with the cell's background, or the terminal's own where it said which (OSC 11). Where nobody knows it, text and drawings are full, and a box's background is full from one half and left out below. Alpha 0 draws nothing and leaves what is there |
| `border-color` | approximated: box drawing on the box's edge cells |
| `font-weight` | approximated: 600 and above bold, 300 and below faint |
| `opacity` | approximated: a node's and its parents' are taken into each colour's alpha (above); 0 draws nothing. Text in the terminal's own colour, or over a background nobody knows, is faint below one half and otherwise opaque. A node does not fade as one: a box and the text on it are mixed each by itself, so the text nears the box's colour and not what lies beneath (at one half, white on blue over black is `(128,128,178)`, not `(128,128,128)`) |
| `overflow`, `display`, and every layout property | realized |
| `border-radius`, `font-size`, `font-family`, `box-shadow` | unavailable — a cell has none of them; declaring one for a `tui` target (`[style] targets = ["tui"]`) is a build error naming `rustnative_style::TUI` |

`tests/style_table.rs` holds the table against the screen: every property
it answers as realized or approximated changes the grid when declared, and
every property it answers as unavailable changes nothing.

### Colour depth: detected, never assumed

The first rule that answers decides:

1. `RUSTNATIVE_TUI_COLORS` = `truecolor`, `256`, `16`, or `none`;
2. `NO_COLOR` set and not empty: no colour (attributes still apply);
3. `TERM=dumb`: no colour;
4. `COLORTERM` = `truecolor` or `24bit`: true colour;
5. Windows Terminal (`WT_SESSION`), iTerm2, WezTerm, VS Code, Ghostty,
   Hyper (`TERM_PROGRAM`), kitty, Alacritty, foot, a `-direct` `TERM`: true
   colour;
6. the Windows console in virtual-terminal mode with no `TERM`: true colour
   (since Windows 10 1703);
7. Apple's Terminal, or a `TERM` ending in `256color`: 256;
8. any other `TERM`, or none: 16.

Downsampling picks the nearest colour by weighted ("redmean") distance: from
the 256 palette's cube and grey ramp, or from xterm's 16. Nothing is ever
conveyed by colour alone: focus is reverse video, a check box's state is its
mark, a list's choice its `>`.

## Input

All input is one byte stream — termios on Unix, the console in
virtual-terminal input mode on Windows (conhost, or ConPTY under Windows
Terminal, translates keys, mouse, and paste into the same sequences) —
decoded by `rustnative_tui::decode`: UTF-8 text; C0 controls; Alt as an
`ESC` prefix; xterm's `CSI`/`SS3` keys with modifiers; the kitty keyboard
protocol (`CSI u`) where the terminal answers its query; xterm's
`modifyOtherKeys`; bracketed paste as one `TextInput` or `TextChanged`; SGR
mouse (press, release, drag, motion, wheel as `WheelDelta::Lines`); focus
in and out. A lone `ESC` is the Escape key after 40 ms with nothing after it.
A control key that comes in the middle of a longer answer of the terminal (its
clipboard, its background) counts at once, and what is left of the answer is
dropped. Enter, Ctrl+J, Tab, and Backspace are taken for a part of the answer
there, and Ctrl+G for its end.

What a terminal cannot tell apart it cannot report, and that is a capability
answer, not a bug. Without the kitty protocol: Ctrl+I is Tab, Ctrl+M is
Enter, Ctrl+[ is Escape, Ctrl+H is Ctrl+Backspace, Ctrl+Shift+letter is
Ctrl+letter, a Ctrl+C that arrives with an Escape before it (within 40 ms, in
one read after a slow link stalled, or within 500 ms where that Escape came in
an answer of the terminal, as half of its end) is Ctrl+Alt+C and does not ask
the window to close, and key releases are not reported (`KeyUp` follows each
`KeyDown`). With it, the terminal also names the key a letter is on
(alternate keys), so Ctrl+С on a Cyrillic layout is Ctrl+C; without it, a
Ctrl+letter of a non-Latin layout is whatever the terminal makes of it.
With or without it, an Enter or a Space that is held down arrives as one press
after another, and nothing says that it is held: at a button each is a press
([components.md](components.md)), and the Enter that opened a dialog confirms
it. Only a terminal that reports event types says so, which the session does not
ask for: Enter would then be a key code of its own, also in the shell that a
killed application leaves behind. Disable what sends or deletes while it runs.
So let the application guard what is dangerous to confirm: with a `Dialog` that
is `destructive`, which no Enter confirms unless its button has the focus, or
with a word to type.

| Terminal | Keys with modifiers | Kitty protocol | Mouse | Bracketed paste | Focus |
|---|---|---|---|---|---|
| conhost (Windows 10 19045) | arrows, Home/End, F-keys, Ctrl/Alt/Shift combinations as xterm sequences; verified in a real conhost window (`examples/tui-demo/tests/conhost.rs`) | no | not reported to virtual-terminal input on this build | conhost's own paste arrives as typed keys | console focus records |
| ConPTY (as under Windows Terminal) | as conhost, through the console's input records and back (`tests/real_terminal.rs`) | no | handled by ConPTY on Windows 10; Windows Terminal's own ConPTY forwards it | yes | yes |
| Linux terminals through the kernel's pty (`tests/real_terminal.rs`), tmux | xterm sequences | where the terminal answers | SGR | yes | yes |

Pen, touch, and gamepads are not terminal input and are not advertised.

## Capabilities: what the terminal answered

At startup the backend asks — DECRQM for modes 1003, 1004, 1006, 2004, and
2026, the kitty keyboard flags, the default background (OSC 11), and DA1
last as a sentinel — and keeps starting. Answers arrive as input; the probe
ends at DA1's answer or after 250 ms (`RUSTNATIVE_TUI_PROBE_MS`). An
unanswered question means unknown, and unknown is never advertised.

| Capability | Advertised |
|---|---|
| `CommandShortcuts`, `StatePersistence`, `Storage`, `Lifecycle`, `RightToLeft`, `Animations`, `ReducedMotionPreference`, `CustomDrawing` | always |
| `Clipboard` | where OSC 52 reaches a clipboard: DA1 lists 52, or the terminal is one known to (kitty, foot, Alacritty, Ghostty, iTerm2, WezTerm, Windows Terminal) |
| `Notifications` | where the terminal implements a sequence: OSC 99 (kitty), OSC 777 (foot, urxvt), OSC 9 (iTerm2, WezTerm, Ghostty) |
| `UrlLaunch` | in a local session with an opener (ShellExecute, `open`, `xdg-open` with a display); never over SSH, where it would open on the far machine |
| `Hover` | where DECRQM answers that modes 1003 and 1006 are recognized (set, reset, or permanently set; a mode the terminal answers is permanently reset it does not have) |
| `MultipleWindows`, `WindowManagement`, `Menus`, `FileDialogs`, `SystemAppearance`, `DragAndDrop`, `Touch`, `Pen`, `Gamepad`, `Ime`, `Cursors`, `NativeSurfaces`, `Printing`, `Http` | never |

The running session puts its answer in `keys::CAPABILITIES`. A dark default
background sets `keys::COLOR_SCHEME` to dark. `NO_MOTION` or
`RUSTNATIVE_REDUCED_MOTION` reduces motion. The locale is the one `LC_ALL`,
`LC_MESSAGES` or `LANG` names, and on Windows the system's where none of them
is set. A terminal says nothing of the text's size, contrast, posture, safe
area, window mode or pointer, so those keys keep their defaults
(`tests/host_traits.rs` reads every key in a real session).

**IME:** the terminal's input method composes and commits text into the
byte stream; composition never reaches the application, so `Ime` is not
advertised and committed text arrives as `TextInput`. A terminal places its
candidate list at the cursor: in a text field that is the caret, and a
component that draws its own caret says where it is
(`InputRequests::set_caret_area`), and the cursor goes there, hidden.

## Accessibility

A terminal's accessibility belongs to the terminal and its screen reader
(NVDA and Narrator with the Windows console, Orca with a Linux terminal,
BRLTTY and speakup on a console). The backend's obligation is a readable,
correctly ordered screen, and it keeps it:

- the screen reads in tree order, labels before their fields
  (`tests/portable.rs::the_screen_reads_in_order_with_labels_before_their_fields`);
- the terminal's cursor follows focus — shown as the caret in a field,
  placed (hidden) on the focused control otherwise — so a reader that tracks
  the cursor reads what has focus;
- nothing is conveyed by colour alone (`tests/portable.rs::nothing_is_conveyed_by_colour_alone`);
- live regions have no announcement mechanism to map onto: no terminal
  offers one, so none is assumed. A live region's text is on the screen
  where it is, for a reader that reviews it.

## Scheduling and redraw

One thread: input and redraw decoupled, frames paced to 30 a second
(`RUSTNATIVE_TUI_FPS`) and coalesced — fifty keystrokes inside one interval
are one frame (`tests/redraw.rs::frames_coalesce_under_load`). A frame is the
difference between the grid on screen and the next one, written as runs with
the cheapest cursor motion and the fewest SGR changes (a one-digit change is
one cell; typing writes about 24 bytes a key); a full redraw happens only on
resize, a colour-depth change, a probe's answers, or a return from
suspension. Where the terminal answers mode 2026, frames are synchronized.
Autowrap is off while the session runs, so writing the last column never
scrolls.

Animations run on the core's `Timeline`: opacity and colours animate (an
opacity transition mixes the colours that can be, turns the others faint below
one half, and disappears at zero);
position and size move in one step, since a cell cannot move by less than
itself. Under reduced motion, transitions jump and an unknown progress bar
stands still.

## Restoration

A crashed application must not leave a terminal unusable. Restoration is
armed before the terminal is changed and runs once, on whichever comes
first:

| Path | How |
|---|---|
| normal exit | the terminal's `Drop` |
| a panic outside the application's code, or one its policy does not contain | a panic hook chained to the one before it, so the report prints on the restored screen |
| a panic in a component, layout, a painter, or a service, under a policy that contains it | the run ends with `TuiError::ComponentPanicked`, `Terminating` told and state saved — or, under `PanicPolicy::ReportAndContinue`, goes on, and the next frame draws the whole screen |
| a panic that `rustnative_interop::runtime::guard` contains, or one on another thread than the session's | the terminal stays taken, and the next frame draws the whole screen, over the report |
| a panic the application catches itself (`catch_unwind`), or its own call of `guard::restore` | given back, for nothing tells the hook that the run goes on; the session takes the terminal again before it draws or waits, and draws the whole screen. The report is on the main screen, read once the application ends |
| a tree that cannot be realized (two nodes with one key) | the run ends with `TuiError::Tree`, `Terminating` told and state saved |
| the terminal is gone (its window closed, the connection lost), which a write, a wait or taking it again finds out before `SIGHUP` arrives | the run ends in order, as at a `SIGHUP`: `Terminating` told, state saved, and no error |
| `SIGTERM`, `SIGINT`, `SIGQUIT`, `SIGHUP` | the loop ends cleanly, flushing state; a second one of the first three, a second or more after the first, while it is stuck, also in giving the terminal back, restores from the signal handler and exits with 128 + the signal. Sooner, it is the first one arriving twice (a wrapper such as `timeout` forwards what the process group got too), and is ignored. However many `SIGHUP`s come, they wait for the state to be saved: a closed terminal sends two. A session still open 30 s after the first (`RUSTNATIVE_TUI_HANGUP_SECONDS`) is ended the same way, so a stuck application does not outlive its terminal. When the run ends, a signal of the same request that is still on its way is dropped; any other one, and all that come after `run` returned, are the application's, by default the process's end |
| `SIGTSTP` | the terminal is given back and the process stops; `SIGCONT` retakes it and redraws (a process alone in its session — an orphaned process group — is not stopped, as POSIX says, and retakes at once) |
| Ctrl+Break, the console closing, logoff, shutdown (Windows) | the control handler tells the loop, waits up to three seconds, then restores itself |

What is restored: the termios mode and file flags (or the console's input
and output modes and code pages), the main screen, the cursor's visibility
and shape, autowrap, mouse reporting, focus reporting, bracketed paste, the
kitty protocol, a synchronized frame left open, the SGR state, and the
title (`rustnative_tui::guard`; `guard::teardown_policy` for Milestone 39).
The title and the kitty keyboard are stacks the terminal keeps: each is
popped as often as this process pushed it and no more, through any number
of stops, so the program that started this one finds its own. State that
could not be saved is said on the restored screen, not over the
application's.
`tests/real_terminal.rs` proves each path on a real pty and through ConPTY.

What cannot be caught (`SIGKILL`, a power cut) costs little of the state:
while the session goes on, what the application persisted is saved 1.5 s
after it changed, on a thread, so no key waits for the disk. The save at a
stop or at the end waits for that thread, and nothing is saved after the end.
A value the store refuses is tried again 3 to 4.5 s later, then after pauses
that double, up to 48 s and the same 1.5 s, until it is taken; the others do
not wait for it.

## Services

`rustnative_tui::services(app_id, name, &channel)`: the OSC 52 clipboard
(reads where the terminal answers, a copy kept in the process always),
notifications through the terminal's sequence (as posted in kitty's; on one
line in OSC 9 and 777, which carry no more), URL launch (only a URL
the core's `UrlPolicy` allows — `http`, `https`, and `mailto` by default,
widened with `with_url_policy` — through ShellExecute on Windows, never a
command interpreter), crash-safe state files in the same folders the desktop
backends use (`$XDG_STATE_HOME/<id>/state`, `%LOCALAPPDATA%\<id>\state`), and
documents. `rustnative_host::terminal_services` adds the operating system's
windowless services (HTTP, secure storage, locale formatting) for a binary
that has them. Nothing that opens a window is offered.

Everything a service writes to the terminal goes through the loop, between
frames.

## Embedding (Milestone 40)

A terminal has no host objects to embed in either direction: there is no
foreign widget a terminal application could host, and no other program's
widget tree it could live inside — a terminal multiplexer (tmux, screen) is
another terminal, and the application runs in it unchanged (verified in
tmux). Both directions are answered as the host permitting neither.
Incremental adoption works at the process level instead: a terminal program
can hand the terminal to a Rust Native screen and take it back
(`rustnative_tui::guard::restore`, then `TuiPlatform::run` with a new
application: one that ran is gone).

## Inspection and the development loop

The inspection protocol is already a side channel — line-delimited JSON over
loopback TCP (`RUSTNATIVE_INSPECT=1`) — so a terminal application is
inspected from another terminal with `rustnative inspect`; the backend
answers with each node's cells (`TuiInspect`). The overlay, when an
inspector turns it on, is drawn into the grid.

`rustnative dev tui` builds, starts the application in this terminal, and
restarts it with its state when a source changes. While the application owns
the terminal, the loop writes nothing to it: its messages and the build's
output go to `target/rustnative-dev/dev.log`, and the loop ends when the
application does.

## Testing

`TuiHarness` drives an application on a synthetic terminal of a given size:
input goes in as the bytes a terminal sends, and the screen asserted is what
a VT emulator (`rustnative_tui::emulator`) makes of the bytes the session
actually wrote — so the encoder is tested with everything else. Time is
virtual. It is one of the headless test backends (Milestone 45), and it runs
the shared guarantee suites and layout conformance (`tests/conformance.rs`).

```rust
let mut terminal = TuiHarness::launch(Window::new("To do", Size::new(0, 0)), 80, 24, || Todo::new(()));
terminal.click_key("draft");
terminal.type_text("Buy milk");
terminal.press_enter();
assert!(terminal.text().contains("Buy milk"));
```

A key is pressed as the bytes a terminal sends for it, and one that no
terminal sends fails the test, as does clicking a node that has no cell on
the screen: scroll to it first, as a person would.

`terminal.golden()` is the screen's text with a line of attribute marks per
row; `RUSTNATIVE_BLESS=1` rewrites goldens. `tests/real_terminal.rs` runs the
backend as a child on a real pty (Linux, macOS) or ConPTY (Windows);
`examples/tui-demo/tests/conhost.rs` (ignored by default: it opens a window)
drives a real conhost window.

`take_written()` returns the bytes the session wrote since the last take,
at most the last `WRITTEN_LIMIT` (1 MiB), so a harness driven for hours
keeps a window of its output, not all of it. `take_written_counted()` also
says how many bytes before that window were left out; a measure of the
output (`examples/tui-bench`'s bytes a keystroke) uses it and refuses a
truncated take.

### Migration notes

- `take_written` keeps at most the last `WRITTEN_LIMIT` bytes between two
  takes (U32). A test that took once after more than 1 MiB of output now
  gets the tail: take more often, or check `take_written_counted().1`.

## Performance

`budgets/tui.toml`, measured by `rustnative bench --target tui`
(`examples/tui-bench`): launch to first frame, Enter to its frame, bytes per
keystroke, full-screen frame time, resident memory, and binary size. On the
reference machine: 12 / 6 ms to the first frame, 24 bytes a keystroke, 6 /
4 ms for a full-screen frame, and 8 / 7 MB resident (Windows / Linux).

## Packaging

`rustnative package tui` uses the host operating system's formats: on
Windows a zip with `SHA256SUMS`; on Linux a `.deb`, an `.rpm`, a pacman
package, a tarball, and an AppImage, each with a desktop entry that opens the
application in the desktop's terminal (`Terminal=true`), an AppStream
`console-application` entry, and the dependencies its executable links.
Installed, `bin/<name>` is a one-line script that starts the executable (in
`lib/<name>/`) with `--tui`, so a binary that holds a desktop backend too
opens in the terminal however it is started. Link `rustnative-tui` alone for
a package that needs only the C library. Updates
follow the host operating system's rules (`docs/deploy/update-rules.md`).
On macOS the format is a Homebrew formula, which arrives with Milestone 33's
toolchain.

## Verified on

| Host | How |
|---|---|
| Windows 10 Pro 19045, conhost | a real console window driven through its input records and read from its screen buffer (`examples/tui-demo/tests/conhost.rs`) |
| Windows 10, ConPTY (the console host under Windows Terminal) | `tests/real_terminal.rs`: restoration on Ctrl+C, on a component panic, and on a panic outside every boundary; resizes; every key; closing the console |
| Ubuntu 24.04 (WSL), the kernel's pty | `tests/real_terminal.rs`: the above, and SIGTERM, a second SIGTERM on a stuck component, SIGTSTP/SIGCONT, SIGWINCH |
| Ubuntu 24.04 (WSL), tmux; over SSH | `tools/tui-session.sh` (see `BUILD_STATUS.md` for the run) |
| the synthetic terminal | every other test, the same on every machine |

**macOS: verified by its tests, not yet in its terminals.** The Unix half
(`term/unix.rs`: termios, `TIOCGWINSZ`, the self-pipe, job control) runs on
macOS too: CI runs the backend's tests there, those on a real pty under
`script` among them, all but the one over SSH. A look at it in Terminal.app
(256 colours) and iTerm2 is owed (`PLAN.md` 2.13). Until then macOS is not
called supported.

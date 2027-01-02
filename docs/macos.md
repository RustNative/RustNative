# The macOS backend

`PLAN.md` Milestone 33. A Rust Native application runs on a Mac with the
same components, events, and state as on Windows and Linux. Its nodes become
AppKit's own controls, its text is the system's, its accessibility tree is
the one that VoiceOver reads, and its services are the system's frameworks.

| | |
|---|---|
| Crates | `rustnative-macos` (`MacosPlatform`); `rustnative-apple`, which holds what every Apple backend shares |
| Toolkit | AppKit |
| Oldest system | macOS 14 |
| Tested on | macOS 27.3, on an Apple M6. No older system and no Intel Mac has been tried |
| Status | being built: [what is not there yet](#not-there-yet) |

## Start

Xcode or its command-line tools are needed (`xcode-select --install`). An
application starts as on every system:

```rust
use rustnative_macos::MacosPlatform;

MacosPlatform::new().with_app_id("com.example.Notes")?.run(application)?;
```

`rustnative-host` picks the backend of the system that it is built for, so the
same `main.rs` runs on all of them. The id names the folder that state is saved
in and the service that secrets are kept under. `run` has to be called on the
main thread, and returns when the application ends.

A program that is started from a terminal has no bundle, and some of the
system's frameworks ask for one: notifications answer `Unavailable` there, and
so does a permission whose reason is not in an `Info.plist`.

## How the tree is realized

| Node | AppKit |
|---|---|
| Column, Row | `RnView` (the portable layout engine places what is in it); in an `NSScrollView` when it scrolls |
| Label | `NSTextField`, as a label that wraps |
| Button | `NSButton` |
| Text input | `NSTextField`; `NSSecureTextField` when masked |
| Multi-line text | `NSTextView` in an `NSScrollView` |
| Tab bar | `NSSegmentedControl` |
| Check box, radio | `NSButton` of that type |
| Toggle | `NSSwitch` beside its label |
| Slider | `NSSlider` |
| Progress | `NSProgressIndicator` |
| Select | `NSPopUpButton` |
| List box | `NSTableView` in an `NSScrollView` |
| Date picker | `NSDatePicker`, a field with a calendar |
| Spinner | `NSTextField` beside an `NSStepper` |
| Separator | `NSBox` |
| Link | `NSButton` without a border, in the link colour |
| Image | `NSImageView` |
| Canvas | `RnView`, drawn with Core Graphics |
| A native surface | a view with a `CAMetalLayer` |
| Web, media, camera (host content) | `WKWebView`, `AVPlayerView`, a camera's own layer |
| Foreign | the application's own view (`register_foreign`) |

Layout is the portable engine's: AppKit measures text and controls, the engine
places them, and there is no Auto Layout in between. One logical pixel is one
point.

A control keeps the system's look as long as its style says nothing that the
look cannot show. Otherwise it goes, without its bezel, into an `RnView` that
draws the background, border, corners and shadow. What is realized of each
property is in `rustnative_style`'s table for macOS, and each row was read back
from AppKit or from pixels ([`styling.md`](styling.md)).

## Input

A window hears every event before its views do. Shortcuts come first, by the
portable rules, so one works from anywhere in the window; `Shortcut::primary`
is the Command key. A menu only shows a shortcut, so nothing is done twice.

Where the application draws a text itself, the view with the keyboard is the
input method's client: what is composed, the accent chosen for a held letter,
and dictated words arrive as the portable composition.

Tab goes from one text, list, or date to the next, and to every control if the
person turned "Keyboard navigation" on in the settings, as everywhere on
macOS. It goes through the views inside a foreign node that says it is
focusable, and a web page goes among its links by itself.

## Windows and dialogs

The primary window opens where it was last, and its frame before it took the
whole screen is what is kept. A window that is modal to another stays over it,
moves with it, and is the only one that answers:

- keys, clicks and drops do nothing in the window under it, and a click there
  shows the person the dialog;
- a screen reader stays in the dialog, and a press that still reaches what is
  under it does nothing;
- the menus of the window under it cannot be chosen;
- Quit does nothing but show the dialog, and a log-out waits for it, as in the
  system's own applications.

Without a dialog, Quit asks the primary window to close, so an application that
keeps its window open (`WindowRequests::keep_open`) stays, and holds up a
log-out as well.

## The menu bar

The menus that the window in front declares stand between the application's own
menu and the system's Edit and Window menus; a window without menus leaves the
primary window's. An item with a `MenuRole` (About, Settings, Quit) is in the
application's menu rather than where it was declared, and a menu with nothing
but such items is left out. The system's words for its own items are in the
person's language.

A tray icon is an item in the menu bar, the jump list is the top of the Dock's
menu while the application runs, and progress is a bar on its icon in the Dock.

## Accessibility

A control of the system tells its own role, value and actions, and is told only
what the node says beside them. What the framework draws, and the virtual
elements of a canvas, are accessible elements of their own. The tests read the
tree back through the system's accessibility interface, as a screen reader
does. VoiceOver itself has not been tried.

## Services

| Service | macOS |
|---|---|
| `AppleHttp` | `NSURLSession`: the system's trust store, proxies, HTTP/2 and HTTP/3; certificate pins are checked at the TLS handshake, before a byte is sent |
| `MacosClipboard` | the general pasteboard |
| `MacosFileDialogs` | `NSOpenPanel` and `NSSavePanel`, as sheets of the window that asks |
| `MacosSystem` | `NSWorkspace` for links that the core's `UrlPolicy` allows; the notification center |
| `MacosShare` | the system's share menu |
| `AppleLocale` | Foundation's formats, collation and casing |
| `Keychain` | the login keychain. Any application can use that one, and the person is asked when another program wants a secret, so `isolated_per_app` is `false` |
| `ApplePermissions` | each framework's own authorization. What the system ends an application for, asking without a reason in its `Info.plist`, is refused before it is asked |
| `MacosPrinting` | the printers of the system's settings, or a PDF file |
| `MacosSerial` | termios on `/dev/cu.*` |
| `MacosConditions`, `ImageIoDecoder` | the Network framework and the power sources; Image I/O |
| `ApplePush`, `AppleStore` | unavailable, and say why |
| `FileStateStore` | crash-safe files under `~/Library/Application Support/<app-id>/state` |

What the HTTP client cannot do because the system does not:

- **A `GET` or `HEAD` with a body is an error.** The session sends none, and
  its newer loader ends the process over one.
- **Plain `http` from a bundle** is refused by the system unless the
  `Info.plist` allows the host (`NSAppTransportSecurity`).
- **Before macOS 15.4**, an answer in chunks that breaks off exactly between two
  of them looks whole, and nothing tells. The answer of a server that hangs up
  with it, before it has read the whole request, may be lost. And a body without
  a `Content-Type` is sent as `application/octet-stream`.

## Your own views and the system's

`register_foreign` has a function of the application's make the `NSView` of a
foreign node. A view that the application keeps can be given to another node;
if two nodes have it at once, it is where it was given last.

A foreign node that is disabled takes nothing from the mouse, the keyboard, or a
screen reader: a control is disabled itself, and any other view is covered.

A web page goes nowhere but to `http` and `https` addresses, whether by a link,
a redirect or a script. A link that wants a new window opens in place; one in a
frame of the page does nothing, so that an advertisement cannot replace the
page. Media waits for the person to start it and stops with its node. A camera
is on only while its view can be seen and the person lets the application use
it; this has not been tried with a real camera.

A native surface is a `CAMetalLayer` in device pixels. `native_surface` gives a
handle that implements `raw-window-handle`, which `wgpu` and others take. Its
view lives as long as the handle, so a render thread never draws into one that
is gone.

`register_mapper`, given the application's `ui_thread()`, extends or replaces
how a node's text, style, accessibility, or visibility is applied, with the
AppKit view in hand.

## Inspection

What `rustnative_core::inspect` shows of a window here are the class and the
address of each node's view, its frame, its style as AppKit realizes it, and the
mappers that took part. The overlay draws the nodes' frames over the window and
lets every click through.

## Embedding

An AppKit application adopts Rust Native without being rewritten:

- `MacosPlatform::with_external(&mut app, |guest| …)` runs the application
  under the host's run loop, which the host runs inside the closure;
- `MacosPlatform::embed(&mut app, |root| …)` gives the closure the primary
  window as an `NSView` that the host places among its own;
- `close()` on either ends the application and returns what saving its last
  state said; returning from the closure ends it too, and can only log that;
- `register_foreign` adopts the host's views as leaves of the tree.

The `adoption-appkit` example embeds and adopts.

The view is as large as the host makes it. Tab goes from the host's controls
into the tree and on again, if the window has an order of views. The application
hears keys only while the keyboard is in its tree, and the mouse only over it.
A window that is modal to the tree covers the tree, and the host's own views
beside it still answer.

What belongs to the process stays the host's: its delegate, and so Quit and
links; the answers to notifications; and the menu bar, which shows the menu of a
window of the application's only while that window is in front.

## The command line

On a Mac with Apple's command line tools (`xcode-select --install`):

```sh
rustnative doctor              # what this Mac can build, sign, and notarize
rustnative run macos           # builds, puts a bundle together, and runs it
rustnative dev macos           # rebuilds and restarts on save, with the state restored
rustnative package macos       # the bundle, a .zip, a .dmg, and a .pkg
```

`run` and `dev` start the application from a bundle too, in the build folder:
the system gives notifications, the questions of a permission, the icon, and the
name only to a program in one. `cargo run` has none of these.

## Packaging

| `--format` | What it is |
|---|---|
| `app` | The bundle, which every other format holds |
| `zip` | The bundle in an archive |
| `dmg` | A disk image with the bundle and a link to Applications |
| `pkg` | An installer, which is also what the Mac App Store takes |

Each holds one executable for Apple's and for Intel's processors. That needs both
Rust targets (`rustup target add x86_64-apple-darwin`); `[macos] architectures`
names one alone. They are written to `target/package`.

`Info.plist` is made from `rustnative.toml`. What only macOS asks for is in a
table of its own, all of it optional:

```toml
[macos]
bundle-id = "com.example.notes"       # app.id, with `-` for `_`
minimum-system = "14.0"               # the oldest there is
category = "public.app-category.productivity"
architectures = ["aarch64", "x86_64"]
sandbox = true                        # the Mac App Store asks for it
usage = { camera = "To scan a receipt" }

[macos.entitlements]
"com.apple.security.network.client" = true

[macos.info-plist]                    # anything else, by Apple's names
LSUIElement = true
```

`usage` gives the reason that the system shows as it asks for `camera`,
`microphone`, `location`, `contacts`, `photos`, or `bluetooth`, and adds the
entitlement that goes with it. macOS ends a program that asks without a reason.
`app.icon` is an `.icns` file or a square picture, whose smaller sizes are made
from it.

Without `--sign` the signature names nobody: the bundle runs on the Mac that made
it, and on another one only past a warning. To give it to other people:

```sh
xcrun notarytool store-credentials notes      # once: your account, into the keychain
rustnative package macos --sign "Developer ID Application: You (TEAM)" --notarize notes
```

This signs for the hardened runtime, waits for Apple's answer, and staples the
ticket to the bundle, the image, and the installer. An installer is signed by the
`Developer ID Installer` identity of the same holder.

A terminal application is packaged by `rustnative package tui` as a `.tar.gz`, and
with `--homebrew URL` also as the formula that installs it from that folder.

## Testing

```sh
cargo test -p rustnative-apple -p rustnative-macos -p adoption-appkit
```

AppKit works on the main thread alone, and Rust's test harness keeps that for
itself. So `build.rs` has the test binary start at a function that runs the
harness on a second thread and serves the tests on the main one.

The tests are made to leave the person at the Mac alone. The application never
comes to the front, its windows are off every screen, events are made and given
to a window rather than typed, and no panel, menu, notification, or question of
a permission is opened. The person's clipboard and keychain are not touched.

Four tests read the windows through the system's accessibility interface, which
shows none of them while the screen is locked. They fail then, and say so.

## Not there yet

- updates, budgets, and the documented run of `rustnative bench`;
- a trial of `--sign` and `--notarize`: they need a paid developer account, and
  only the calls and the answers of Apple's tools are tested.

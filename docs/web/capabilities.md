# Input, navigation, and browser capabilities (Web milestones D, F, G, E)

## Input (D)

The runtime turns the browser's events into the framework's, at each
island's root:

| DOM | `Event` |
|---|---|
| `click` | `Click` (a tab: `TabSelected`) |
| `input` on a text control | `TextChanged` (every change, including during a composition) |
| `input` on a slider or spinner | `ValueChanged` |
| `change` on a check box, radio, select, date | `Toggled`, `SelectionChanged`, `DateChanged` |
| `keydown`, `keyup` | `KeyDown`, `KeyUp`, with `KeyCode` and modifiers, and of a `KeyDown` whether the key is held down (`repeated`) |
| `focusin`, `focusout` | `FocusGained`, `FocusLost` |
| `pointerdown/move/up/cancel` | `PointerDown/Move/Up/Cancel`, with a `PointerEvent` in the target's own coordinates |
| `pointerover`, `pointerout` (crossing the node's boundary) | `PointerEnter`, `PointerLeave` |
| `wheel` | `Wheel`: `Pixels`, or `Lines` in 1/120ths of a notch; positive `y` scrolls down |
| an action on an element inside a canvas (assistive technology) | `AccessibilityAction` |
| `copy`, `cut`, `paste` | `Clipboard`: `Copy`, `Cut`, `Paste { text }` |
| `visibilitychange` | `Lifecycle(Suspending)`, `Lifecycle(Resuming)` |

An input method composes in the browser's own text controls, which own
their input: a component hears `TextChanged`, and no `Composition` or
`TextInput`. Safari on an iPhone zooms the page to such a control whose text is
under 16 px, so there every smaller size is 16 px for them, be it the theme's
or one a class or a style gives the control itself.

A node that takes raw text itself (a canvas editor) is composed in too, if
its accessibility role is `TextInput` and it is focusable. While it has the
focus the runtime gives it the browser's input method, and a touch screen's
keyboard: through the browser's `EditContext`, or where there is none
(Firefox, Safari) through a field nobody sees in the node's shadow root. That
field is placed in the node, at the caret it names (`set_caret_area`), so that
the browser scrolls the page to what is typed; the node is `position: relative`
for it, unless a class of its own says otherwise. A press makes that caret one
of before: until the component names another, the field stays where the node
can be seen, and the page does not move. The
component hears `Composition` and then `TextInput`, by the core's rule
(`rustnative_core::Composition`): once for each text, and a composition that
the focus leaves is committed as it was. Such a node hears both `KeyDown` and
`TextInput` for a letter: take characters from `TextInput`, and only commands
(arrows, Backspace) from `KeyDown`.

A keyboard also changes text it typed before: Hangul on an iPhone replaces a
letter by the syllable it became, macOS a letter by the accented one chosen
from its menu, and most touch keyboards a word by its correction. The
component hears a `KeyDown` of `Backspace`, with no modifier, for each
character that goes, and then the new text. One Backspace that is held down
may arrive as several at once, since a browser then deletes by words. So **its
Backspace must remove one character as a person counts them**, an extended
grapheme cluster (é, 한, a whole emoji): the runtime counts them so (with
`Intl.Segmenter`; a browser without it counts code points), and a component
that removes one `char` leaves the rest of such a character behind. The
keyboard is shown the text typed since the caret may last have moved: since a
key that moves it or edits, a press of the pointer, the focus's coming, or a
change of what the node shows that no typing made. Past 99 UTF-16 units it is
shown the word being typed alone, with the spaces after it, or the last 30
characters of that: it corrects no word before that one. When the focus leaves,
nothing of it stays in the page. A Backspace past that text is a `Backspace`
too. So a mark typed right after such a start (a vowel sign after a press of
the pointer) and then replaced by another takes with it the character it
joined, which the keyboard does not type again.

A press of the pointer commits what is being composed, before the
`PointerDown`. Where the hidden field stands in, an iPhone's keyboard may bring
the last letter only after the press. So the component hears of the word once
the browser has ended it, with that letter, and then of the press and what
followed it, in their order. That is usually at once, and after about three
seconds in any case. A press on a button of a WebAssembly island does not wait
past its click, because a browser allows copying and opening a window during
the press alone: a letter that comes after that is lost. In a Live session the
button waits too.

A word is also committed by a render that takes the node's element from the page
while the node is still there under its key (in another parent, or under another
root): the person has seen that text, and the editor is still in front of them.
If the node is gone, or takes no text any more, the component hears `Cancelled`.
The runtime decides that before it changes the page, so it is the same in every
browser, whatever the browser says of an element that is removed. `FocusLost`
follows in both cases.

The keys that edit or move the caret, and Ctrl+A or Cmd+A, are kept from the
browser in such a node: arrows and Page Down do not scroll the page. Off a Mac
Alt with an arrow or Home, and Ctrl with Page Up or Page Down, stay the
browser's (back, forward, home, another tab); the component hears those keys
too, and tells them by their modifiers. On a Mac Ctrl with B, F, A, E, P, N,
D, H, K, T or O moves the caret or deletes in any text field: in such a node
the component hears the key, and the browser does nothing with it.

In a Live subtree a key reaches the server only if it is a declared shortcut,
so an editor there declares the keys it edits with. Backspace is the
exception: it always arrives, without its modifiers if it is not declared.
Pasted text arrives there as `TextInput`, in parts of at most 40,000
characters; past 128 parts not yet acknowledged the rest is refused
(`rn:live-refused`). Text dropped on such a node arrives nowhere, in any subtree.

`fx.set_caret_area(key, x, y, width, height)`, or
`InputRequests::set_caret_area` in a WebAssembly or Live subtree, says where
the node draws the text being typed, in its own coordinates. The input method
shows its candidates there; without it, at the node.

An island that takes over markup in which a node has the focus already hears
`FocusGained` for it first, and a Live session is told the same on every
connection.

A handler that drags asks for the pointer: `fx.capture_pointer(key, id)`
routes the pointer's events to `key` until `fx.release_pointer` or the
pointer is lifted, wherever it goes. Tab order is document order: the
framework adds `tabindex` only where the accessibility model makes a node
focusable that HTML does not.

An event reaches the server only when the handler it triggers calls a
server function (or the subtree is held on the server).

## Scheduling (F)

Events update state at once; the view is realized and patched once per
microtask, however many events arrived in it; effects run after the patch.

## Navigation (G)

- Every route is a real URL, rendered on the server (a deep link works, and
  so does a page with scripts off).
- A link made with `rustnative_web::form::link` is a real `<a href>`. On a
  page with the runtime, a same-origin link (and `fx.navigate`) fetches the
  next page and swaps it in: its body, its title and head metadata, its
  styles (through the CSS object model, so the policy's nonce is not
  needed), and its islands, while the runtime and its modules stay loaded.
  Anything else — another origin, a download, a response that is not a
  page — is an ordinary navigation.
- Back and forward restore each page and its islands' state (kept per
  history entry in `sessionStorage`), and its scroll position; a page left
  for good (`pagehide`) keeps its entry's state for a return through the
  browser's own history. The state is its person's: when another signs in or
  out at the same tab, the next page drops it, as it does what persistent
  islands kept. A page that was asked for before the other person's came
  drops nothing; the next one asked for does. For that the browser
  notes when the last page came and the mark of its person
  (`rn:here` in `localStorage`), which stays until a page names somebody else
  or nobody signed in. Who is there is the owner of
  `rustnative_server::deferred`: with neither the framework's sessions nor
  its bearer tokens it is a digest of the cookies, so a page gone back to
  begins anew whenever a cookie has changed.
- A browser may also keep a page whole when it is left, and show it again
  with no script run. Such a page is its person's alone. It is kept covered:
  not seen, not read out, with no key, press or focus in it. When it is shown
  the runtime asks the server whose the address is now (a `HEAD` past every
  cache), and only the same owner uncovers it, as it was. Anything else loads
  it anew: another person or nobody, a redirect or a refusal, an answer
  without `x-rn-owner`, a route that knows no `HEAD`, no network, or no answer
  within two seconds. So does leaving it once more before the answer. A slow
  line's answer takes less than that, and nobody looks at an empty page for
  longer than loading it takes. Until the answer is there the page's effects,
  its live sessions and what goes through its `fetch` wait, and they are
  dropped if it is not its person's.
  - It costs one round trip, in which the page is blank. The server runs the
    route's loader for a `HEAD` as for a `GET`: a loader that counts or
    writes does so once more.
  - The tab goes on showing the page's title while it is covered. A page that
    is the answer to a form, at an address with no `GET`, is not shown again:
    loaded anew, it is the error page of that address. The form is not sent
    twice.
  - A page that an application marks `private` is asked about in the same way.
    One that names no owner (a static export's) is nobody's, and is shown at
    once.
  - Not covered: a page without the runtime (no island, no installed
    application). A rendered page is `no-store`, but some browsers keep one
    all the same. Not held back: the requests of a WebAssembly
    subtree in a worker, and those a script of your own makes by other means
    than the page's `fetch`, or by a `fetch` it had put aside.
    Where a browser shows a picture of the page while a finger swipes back, as
    Safari does, that picture is the browser's; whether it shows the page
    before the cover was not measured.
- A page of another build is loaded whole, so a new page never runs in an
  old runtime. Every page says its build, islands or not (`data-rn-build` on
  `<html>`): the server's `ServerApp::version`, or a hash of an export's
  assets. A server without a version says its runtime's hash, and the
  browser also compares the client modules both pages use; a build that
  differs in anything else is not told apart.
- Kept state is read back only by a component whose fields have the same
  names and types; anything else is dropped and the component starts from
  its default.
- A `Persisted<S>` client component keeps its state in `localStorage`, so
  it comes back as the person left it. A page writes it only when it changed
  there, so one that is only looked at leaves what another page kept. A start
  value from the server is not kept until something changes; a change made by
  `init` or a lifecycle event counts as one. The whole state is written, and
  the last change wins, also one made in an older page that was returned to.
- Typed query parameters (`C13-2`): `request.query_as::<T>()` reads the
  query as a `T` (each value parsed as its field's type, with the type's
  defaults for what is missing), and `query_string(&value)` writes one; the
  server's `Query<T>` uses the same reading.

## Capabilities (E)

Each capability is an effect. In the browser the runtime carries it out
with the platform API; natively, where the core has a service contract,
the component's services do, and otherwise the reply says the capability
is unavailable. A reply that can fail is a `Result`, and `Ok(None)` means
only that nothing was stored or chosen. Its error is a `CapabilityError`:

| `CapabilityError` | When |
|---|---|
| `Unavailable` | The capability is not there: the browser has not got it, or the native component has no service for it |
| `Status(u16)` | `http_get`, `http_post` or `fetch` was answered with a status that is no success |
| `Failed(String)` | It was tried and did not succeed, and what the platform said, up to an address that it quotes, as that may hold a secret: the storage is full or refused, a value is of another type, the person said no |

It is a value that client logic can keep, compare and `match`, also when it
runs as JavaScript, so it holds the platform's words and not its error.

| Effect | Browser API | Natively |
|---|---|---|
| `http_get`, `http_post`, `fetch` | `fetch` (same-origin requests carry the token) | `HttpService` |
| `store`, `load` | Web Storage | `StorageService` |
| `db_put`, `db_get` | IndexedDB | `StorageService` |
| `cache_put`, `cache_get` | Cache Storage | unavailable |
| `copy`, `read_clipboard` | Clipboard | `ClipboardService` |
| `notify` | Notifications (in Chrome on Android the service worker's, so only with `ServerApp::pwa`) | `SystemService::notify` |
| `permission`, `request_permission` | Permissions | unsupported |
| `share` | Web Share | unavailable |
| `locate` | Geolocation | unavailable |
| `open_file`, `save_file` | a file input; File System Access where present, a download where not | unavailable |
| `download` | a download | unavailable |
| `socket_open`, `socket_send`, `socket_close` | WebSocket | unavailable |
| `worker` | a module Web Worker | unavailable |
| `media` | media devices | unavailable |
| `bluetooth` | Web Bluetooth | unavailable |
| `sensor` | the Generic Sensor API | unavailable |
| `vibrate` | Vibration | nothing |
| `online` | `online`/`offline` | always online |
| `capture_pointer`, `release_pointer` | pointer capture | the tree's input requests |
| `focus` | moves the keyboard, unless the person has moved it since | the tree's input requests |
| `set_caret_area` | where the input method shows its candidates | the tree's input requests |

**What `store`, `db_put` and `cache_put` keep is the browser's, not the
person's.** It stays when somebody signs out, and the next person who signs in
at that browser has it: an island that loads it shows them what the one before
wrote. The framework clears only what it keeps by itself, which is the state of
`Persisted` components, of pages in the history, and the pages kept for offline
use. For the rest it cannot know what is whose. So for anything that is not
for everybody:

- **Put the person in the key**, as `format!("draft:{owner}")`. `owner` comes
  with the props from the page, which has it in `RequestInfo::owner`. The next
  person then finds nothing. It is still there, and can be read by whoever can
  open the browser's own tools.
- **At sign-out, write an empty value over it**, before the request that signs
  out. Do that for what must not stay on the machine. There is no such way for
  `cache_put`: give it only addresses whose answer is the same for everybody.
- **Or do not store it.** A `Persisted` component's state is kept for each
  person and dropped when another one comes.

Natively `store` and `db_put` go to the application's `StorageService`, and the
same holds there.

`fx.capabilities(reply)` (and `rn.caps()` in the runtime) answers which of
them this browser has, in this security context, under this page's
permissions policy. Bluetooth and sensors are probed, not assumed: a
desktop browser can have the API and no radio or sensor behind it.

### The permissions policy (`C69-1`)

Every page carries a `Permissions-Policy` that closes the powerful
features — camera, microphone, geolocation, Bluetooth, the motion and
light sensors, clipboard reading, serial, USB, HID, MIDI, payment, and
screen capture. `ServerApp::capabilities(&[..])` opens the ones the
application declares, to its own origin only:

| Capability | Features |
|---|---|
| `Camera` | `camera` |
| `Microphone` | `microphone` |
| `Location` | `geolocation` |
| `Bluetooth` | `bluetooth` |
| `Sensors` | `accelerometer`, `gyroscope`, `magnetometer`, `ambient-light-sensor` |
| `Clipboard` | `clipboard-read` |
| `SystemShare` | `web-share` |
| `SerialPorts` | `serial` |

What is closed cannot be reached by the application's own pages, an
embedded third party, or injected script.

## Verified, and where

In headless Microsoft Edge: text composed with an input method arriving as
`TextChanged` alone; Tab order across islands; pointer capture delivering
moves and the release outside the node; client-side navigation keeping the
runtime, with back and forward restoring each page's island state; a deep
link with a typed query, with scripts off; lifecycle events (the test
changes `document.visibilityState` itself, because a headless browser
never hides its page); storage, the clipboard with its permission granted,
and HTTP; the capability answer (no Bluetooth or sensors) and the policy
closing an undeclared feature. The same client logic runs natively and in
Node with the same pointer, wheel, composition, and clipboard events and
the same capability replies. Of all this Firefox and Safari run only what is in
the runtime's own tests (`tests/browser_runtime.rs`). Hardware-bound
capabilities (Bluetooth, sensors, camera) are implemented and
capability-answered, not exercised.

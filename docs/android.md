# The Android backend

`PLAN.md` Milestone 35. A Rust Native application runs on Android phones,
tablets, and foldables with the same components, events, and state as on
the desktops. Its nodes become platform `View`s (`TextView`, `Button`,
`EditText`, `SeekBar`, …), its text is measured and shaped by
`StaticLayout`, its accessibility tree is the `AccessibilityNodeInfo` tree
TalkBack reads, and its services are Android's own: the Storage Access
Framework, the Keystore, `JobScheduler`, ICU.

| | |
|---|---|
| Crate | `rustnative-android` (`AndroidPlatform`), with its Java host library (`java/dev/rustnative/android`, platform APIs only: no AndroidX, no Kotlin) |
| Android | 8.0 (API 26) and newer; built against API 35 |
| ABIs | `arm64-v8a`, `armeabi-v7a`, `x86_64`, `x86` |
| Tested | Redmi Note 14 (Android 16, HyperOS 3) and the API 35 emulator |

## Start

Install the Android SDK (command-line tools, a platform, build-tools), the
NDK, and a JDK 17 or newer — Android Studio's bundled JDK will do — and the
Rust targets:

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android i686-linux-android
```

`rustnative doctor` finds them through `ANDROID_HOME`/`ANDROID_SDK_ROOT`,
`ANDROID_NDK_HOME` (or the newest NDK under the SDK), and `JAVA_HOME`, and
says what is missing. Then, with a phone connected (USB debugging on) or an
emulator running:

```sh
rustnative run android
```

An application is a library on Android: Android loads it into its own
process and calls in. Put the application in `src/lib.rs` and export its
entry; the desktop `main.rs` calls the same function:

```rust
// src/lib.rs
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let application = Application::new(Root::new(()), Window::new("Notes", Size::new(640, 400)));
    HostPlatform::new().with_app_id(APP_ID)?.run(application)?;
    Ok(())
}

#[cfg(target_os = "android")]
rustnative_host::export_main!(run);
```

```toml
# Cargo.toml
[dependencies]
rustnative-host = "0.1"
```

`rustnative build android` asks Cargo for a `cdylib` (`cargo rustc --lib
--crate-type cdylib`), so a desktop build never links a shared library it
does not need.

### What `run` does here

On the desktops `run` owns the thread until the application ends. On
Android the main thread belongs to Android's `Looper`: the launcher
activity's `onCreate` calls the exported `main`, and `AndroidPlatform::run`
**keeps** the application — it attaches it to the activity, realizes the
first frame, and returns `Ok(())`. From then on the looper drives it. `main`
should return once `run` has; an error it returns is written to the log
(`adb logcat -s RustNative`).

The application outlives its activities. Rotation, a font-scale change, a
dark-mode switch, a fold, and multi-window resizing are handled in place
(the manifest declares every configuration change), so the same `View`s
stay. An activity the system recreates anyway reattaches to the same
application. A process the system killed starts `main` again, and the state
store brings back what was flushed (see Lifecycle).

## How the tree is realized

| Node | Android |
|---|---|
| Column, Row | `RnLayout` (a `ViewGroup` the portable layout engine places children in); inside a `ScrollView`/`HorizontalScrollView` when it scrolls |
| Label | `TextView` |
| Button | `Button` |
| Text input, password, multi-line | `EditText` with the matching input type |
| Tab bar | `RnTabs`: a row of selectable tabs with the tab-list role; one stop of Tab, and the arrow keys go along it without choosing |
| Check box, toggle, radio | `CheckBox`, `Switch`, `RadioButton` |
| Slider | `SeekBar` |
| Progress | `ProgressBar` (horizontal; indeterminate while unknown) |
| Select | `Spinner` over an `ArrayAdapter` |
| List box | `ListView` |
| Date picker | a `Button` showing the date, opening a `DatePickerDialog` |
| Spinner (number) | `RnStepper` |
| Separator | a `View` in the theme's divider colour |
| Link | a `TextView` in the theme's link colour, with the link role |
| Image | `ImageView` over a `Bitmap` |
| Canvas | `RnCanvasView`, replaying the draw list on `android.graphics.Canvas`; text through `StaticLayout` |
| Web content (host content) | `WebView`; `http` and `https` only, for the page and whatever it links to, and Android refuses plain `http` ([below](#services)). A page's scripts do not run (Android's default, which is kept here; an application that needs them makes its own `WebView` with `register_foreign`). The page ends with its view, and is loaded again after Android has taken its process |
| A native surface | `RnSurfaceView` (a `SurfaceView`); its `Surface` is an `ANativeWindow` in `raw-window-handle` form |
| Foreign | the application's own `View` (`register_foreign`, `register_foreign_class`) |
| Virtual list | the visible range only; rows leaving it give their views to rows entering it |

A control whose value is only read (`AccessibilityInfo::read_only`) takes the
focus and changes only when it is rendered anew. A field's text can be
selected and copied, and no keyboard comes up for it; a select and a date
picker open nothing. Android has nothing by which a screen reader could be told
"read-only", so no word is spoken for it: such a control is in use and offers
no action that would change its value, and that is all TalkBack has to go by.
Say it in the control's name or description where it matters.

Layout is the portable engine's, in density-independent pixels; `RnLayout`
places each child at its rectangle in device pixels, rounding edges (not
sizes) so neighbours never overlap or gap. Text and controls are measured
by prototype views and `StaticLayout`, remembered until the font scale,
fonts, or theme change. Right-to-left mirroring is the engine's; Android
mirrors what each view draws (`supportsRtl`).

Styles apply only where a node differs from the theme (`Theme.DeviceDefault`,
light and night): an unstyled application looks like the device's other
applications, Material You colours included. A styled background, border,
or radius becomes a `GradientDrawable` (inside a `RippleDrawable`, so
touches still show), state styles a `StateListDrawable` and
`ColorStateList`. The style capability table is `rustnative_style::ANDROID`:
every property realized except a named font family (approximated: Android
resolves generic families, and a bundled font must be an asset) and box
shadows (approximated by elevation).

Animation runs on `Choreographer` frames; transitions apply to the views'
own properties (alpha, translation, scale, rotation) and stop asking for
frames when nothing moves. Nothing moves as a window opens: Android attaches
an activity before it gives it a size, and what is laid out until then is
seen by nobody.

## Input

What the device says of itself reaches the components that read it while the
window is open, and not only at its next change of configuration: Android tells
of the animation scale, high contrast text, and the input devices by listeners
of their own, each of which the backend follows. `POINTER` turns `Fine` with
the first event of a mouse or a stylus, and `Coarse` with the next touch.
The contrast of the colours is known from Android 14 on. The backend follows no
listener for it: on the emulator (API 37) Android makes the activity anew at that
change, and elsewhere it is read when the application comes back to the front.
No listener tells of a permission either: what the device can do is read again
when the person has answered the question for one, and when the application comes
back to the front, as after a visit to the system's settings.

Touch, mouse, and stylus arrive as `MotionEvent`s with their pointer kind,
pressure, and tilt; hover and the mouse wheel included. Keys arrive through
the activity, so a command's shortcut works from anywhere in the window
(`Ctrl` and `Meta` shortcuts on hardware keyboards; the system's keyboard
shortcuts list shows them). Game controllers are `KeyEvent` buttons and
`MotionEvent` axes delivered as `Event::Gamepad` to nodes that ask for
them. The soft keyboard is the system's: platform text fields keep their
own, and a focused canvas or column with the text-input role is a custom
text target whose `InputConnection` reports composition as on the desktops. A
tap on it shows the keyboard, or the centre key of a remote while it has the
focus.
A press of the pointer, or any key that reaches the activity except a modifier
by itself, a key that sets the keyboard (Caps Lock, the language key, Kana) and
the system's keys, commits what is being composed there before
the component hears of it. The keyboard is told what was typed since then: at
most 99 UTF-16 units, past them the last word, or as many of its last
characters as fit. A deletion is a `Backspace` for each character of that text.
Past it nobody knows the characters, and an emoji has two units: there it is a
`Backspace` for every two units the keyboard asks for, rounded up. So of plain
letters it deletes fewer than were asked for, on purpose, rather than text
nobody asked to delete. It is the same for a `Delete` after the caret. The
keyboard may replace or compose again only what it is told of, and only up to
the caret: "one" in `one two` it may not change. Asked for that, the target
gives the keyboard a new connection, on which it knows of no text before the
caret, and drops what it still says through the old one: the correction is not
made, and the person sees their text as it was. Letters typed before the new
connection is there are lost too. This happens once until the
text or the caret changes. A keyboard that asks for the same again and goes on
all the same has its text entered at the caret (`one twowon`).

A platform text field reports each step of a composition as its text
(`Event::TextChanged`), not only the committed text: an Android keyboard
composes every word it types. This is a declared gap
([`conformance/divergences.md`](conformance/divergences.md)).
Drag and drop is `View.OnDragListener` on nodes that accept drops; dropped
files arrive as `content://` URIs. Tab goes through the controls in the
tree's order, down one column and then the next, not in the order of their
places on screen, and passes by one whose node is not `focusable`, such as a
row of a list that is not the current one: a finger and TalkBack still press it.

**Back.** System back — the button, the gesture, a keyboard's `Escape` —
invokes the standard `BACK` command while a component declares it enabled,
and is the system's own back (leaving the activity) otherwise. On
Android 14 and newer the predictive back gesture's progress reaches the
declaring component as `Event::BackProgress` before the command, so a
screen can preview what going back reveals.

## Accessibility

Each view carries the portable model through an `AccessibilityDelegate`:
the class name TalkBack announces (`android.widget.Button`, `CheckBox`,
`SeekBar`, …, or a role description where no class fits), name, description,
state, value (`RangeInfo`), heading, relations (`setLabeledBy`, traversal
order), collection position, pane titles, and actions. A canvas's virtual
elements come from an `AccessibilityNodeProvider`. Live regions announce
politely or assertively. The device suite reads the tree back through
`UiAutomation`, as TalkBack does, and again with TalkBack running. See
[`android/accessibility.md`](android/accessibility.md).

On Android 8.0 and 8.1 a screen reader is told of a heading in a list only:
Android has a word for one anywhere else from 9 on.

## Lifecycle

| Android | Portable |
|---|---|
| primary `onResume` | `Lifecycle::Resuming` |
| primary `onPause` | state flushed, then `Lifecycle::Suspending` |
| `onSaveInstanceState` | state flushed (the process may be killed next) |
| primary `onDestroy`, finishing | `Lifecycle::Terminating`; the application ends |
| back in a window it would leave | `Event::WindowCloseRequested`, which `WindowRequests::keep_open` answers no to |
| another window's `onDestroy`, finishing | that window closes |
| `onConfigurationChanged` | host traits re-read, the window relaid out, the same views kept |
| `onTrimMemory` under pressure, `onLowMemory` | `Lifecycle::LowMemory` |
| multi-window, a fold | `keys::WINDOW_MODE`, `keys::POSTURE` |
| a deep link (`ACTION_VIEW` with one of `url-schemes`) | `Event::DeepLink` |
| a share (`ACTION_SEND` of one of `share-types`) | `Event::ShareReceived`, with the text and the `content://` items other applications serve; an item of another type, or naming this application's own files, is left out ([which type counts](android/lifecycle.md#intents)) |

Persisted state lives in `FileStateStore::for_application()`
(`getFilesDir()/rustnative/state`), written crash-safely. A process the
system killed in the background restores from it when the person returns.
See [`android/lifecycle.md`](android/lifecycle.md).

## Services

| Service | Android |
|---|---|
| `AndroidClipboard` | `ClipboardManager` (Android lets only the focused application read it) |
| `AndroidFileDialogs` | the Storage Access Framework (`ACTION_OPEN_DOCUMENT`, `ACTION_CREATE_DOCUMENT`, `ACTION_OPEN_DOCUMENT_TREE`); the answer is a `content://` URI, read and written with `read_document`/`write_document`, its grant persisted. A provider has no rename, so a write first keeps the old and the new contents in `getNoBackupFilesDir()/rustnative/documents` and removes them once it is done; a failed write is taken back, and one a crash cut off is finished at the next start. What can be neither (the grant or the document is gone, or it was changed since) is kept, at most 16 of them, and listed by `unsettled_documents` |
| `AndroidSystem` | `ACTION_VIEW` for a URL the core's `UrlPolicy` allows (`http`, `https`, and `mailto` by default; `with_url_policy` widens it); notifications on channels, with actions returning as `Event::SurfaceAction`; the share sheet (`share`) |
| `AndroidHttp` | `HttpsURLConnection`: the system's trust store, the application's network security config (cleartext refused by default), the system proxy; certificate pins checked in the handshake, by the host that was connected to, before a byte of the request is written; a client with pins refuses a URL whose host is not plain (`%`, `\`, a user name, a name not written `xn--…`), the redirects' included; it reuses only connections its own pins approved, and no `HttpResponseCache`, where one without pins does both as the platform does; a request with a body is sent once, and one whose connection ended before the answer is an error |
| `AndroidLocale` | ICU (`android.icu`) |
| `AndroidSecureStorage` | an AES-GCM key in the Android Keystore — `StrongBox` where the device has one, else the TEE — sealing values in the application's private files; made anew only when the Keystore says that there is none, or that it was invalidated or is damaged, and what the old one sealed is then an error (`the secret cannot be opened`), never an empty value; a Keystore that is not there or does not answer is `Unavailable`, and loses nothing (before Android 13 a damaged key cannot be told from a failure: it stays, and `put` fails until the application's data is deleted) |
| `AndroidPermissions` | runtime permissions in the five portable states ([`conformance/permissions.md`](conformance/permissions.md)) |
| `AndroidPrinting` | a PDF (`PdfDocument`, A4) written to a file, or handed to the print UI (`PrintManager`), each job in a file of its own until that is done with it; a line wider than the paper is broken, and lines past its end go to another sheet |
| `AndroidSerial` | unavailable, saying why |
| `AndroidConditions`, `BitmapDecoder` | `ConnectivityManager` and `BatteryManager`; `BitmapFactory`, subsampled then scaled |
| `AndroidWork` | `JobScheduler`: constrained jobs that run even when the application does not (below) |
| `AndroidPush` | Firebase Cloud Messaging when the application ships it (reached by reflection, so others carry no Firebase dependency); unavailable otherwise, saying why |
| `AndroidStore` | unavailable, saying why: the Play Billing bridge is owed |
| `FileStateStore` | crash-safe files under `getFilesDir()/rustnative/state` |

A service may be called from any thread; what Android requires on the main
thread is posted there, and blocking work (HTTP, the Keystore, Play
services) runs on a thread of its own.

**A plain HTTP request is refused**, on every Android version from 8.0 on: the
manifest `rustnative` writes says `android:usesCleartextTraffic="false"`. A
request to an `http://` address is an error that names the host (`Cleartext
HTTP traffic to example.com not permitted`); a web page or a video at one does
not load. There is no setting in `rustnative.toml` that allows it for a host,
so serve over HTTPS. An application with a Gradle project of its own says it in
its own manifest or network security configuration. This is about HTTP only:
Android does not hold a connection to it that a library opens itself.

**Permissions** must be declared in `rustnative.toml`:

```toml
[android]
permissions = ["android.permission.CAMERA", "android.permission.POST_NOTIFICATIONS"]
```

**Background work.** A job registered with `AndroidWork::register` runs in
whatever process `JobScheduler` starts — possibly one with no activity, in
which `main` never runs — so register handlers in a function the library
runs on load:

```rust
fn register_work() {
    AndroidWork::register("sync", || {
        // ... upload what changed ...
        false // done; `true` asks to run again later
    });
}

#[cfg(target_os = "android")]
rustnative_host::export_main!(run, work = register_work);
```

`AndroidWork::schedule("sync", Constraints { network: true, ..Default::default() })`
then queues it. With no constraint it may run at once.

Android stops a job whose constraints hold no longer, or whose time is over
(ten minutes, as a rule), and runs it again later. A handler that takes long
asks `AndroidWork::is_stopped()` between its steps and returns when it is;
the next run begins only once it has. A handler that panics has failed: it is
logged, and the job is tried again as after `true`.

## Surfaces

| Portable | Android |
|---|---|
| notifications (`Notify`, `NotifyWithActions`) | a notification on the category's channel, created on first use |
| widgets (`UpdateWidget`) | a home-screen widget (`RemoteViews`) declared in `rustnative.toml` |
| tiles (`UpdateTile`) | a quick-settings tile declared in `rustnative.toml` |
| ongoing activities (`Ongoing`) | an ongoing notification with progress |
| the jump list | the launcher's shortcuts (a long press on the icon) |
| share target | an `ACTION_SEND` filter for `share-types` |
| tray, taskbar progress | unavailable: Android has neither |

```toml
[android]
share-types = ["text/plain", "image/*"]

[[android.widgets]]
id = "today"
label = "Today"

[[android.tiles]]
id = "focus"
label = "Focus mode"
```

Up to four widgets and four tiles. Each keeps what the application last
sent, so the launcher and the shade can show it while the application is
not running; a tap opens the application and arrives as
`Event::SurfaceAction`.

## Menus

A window's menu bar is the activity's options menu in the action bar (the
overflow menu on phones), its items following their commands; context
menus are `PopupMenu`s.

## Customizing a widget

Per-property mappers (`register_mapper`, given the application's
`ui_thread()`) extend or replace how a node's
text, style, accessibility, or visibility reaches its `View`, with the
`View` in hand through JNI (`NativeView`, `java_vm()`).

## Inspection and the development loop

```sh
rustnative run android --inspect   # start it with the inspector attached
rustnative inspect --android tree  # then ask it anything `rustnative inspect` asks
rustnative dev android             # rebuild, reinstall, and restart on save, keeping state
```

Only a debuggable build listens: any application on the device can start the
launcher activity, so a release build ignores the request. A debuggable build
whose profile turns `debug-assertions` off ignores it too, and says so in the
log, unless it enables core's `inspect-in-release` feature. `--inspect` starts
the inspection server inside the application, on the device's loopback (port
7920); `inspect --android` forwards that port with `adb forward` and reads the endpoint and its token with `run-as`, so it
works with debug builds (which `rustnative` gives `INTERNET`, for the
socket). The inspector sees each node's `View` — its class, identity hash
code, and rectangle — the lifetime census, the capability answers, the
style table, and the mappers, and draws the layout overlay over the
window. `dev android` builds for the device's ABI only, snapshots the
running application's state through the inspector, reinstalls, restarts,
and restores it; theme and catalogue changes apply live, without a
rebuild, as on the desktops.

## Embedding and library-only mode

An existing Android application adopts Rust Native one screen at a time
(Milestone 40):

- **`RustNativeView`** (`dev.rustnative.android.RustNativeView`) is a `View`
  the host puts in any of its own layouts — in XML or in code. When it is
  attached, the library loads and its exported `main` runs, and
  `AndroidPlatform::run` realizes the application into that view instead of
  an activity of its own. The host activity's lifecycle drives the
  application's (pause, stop, save, destroy); the host keeps its own title,
  back handling, and menus.
- **Foreign views** go the other way: `register_foreign` and
  `register_foreign_class` adopt a host `View` as a leaf of the tree, laid
  out and clipped by the portable layout.
- **Library-only mode**: `export_main!()` with no `main`, and
  `RnLibrary.start(context)` from the host's `Application.onCreate` — the
  data layer, sync, secure storage, and the other services with no
  framework UI.

The host's own Java and its launcher activity are declared in
`rustnative.toml`; `rustnative` compiles them into the APK beside the host
library:

```toml
[android]
java-sources = "java"                                  # relative to the project
launcher = "dev.rustnative.adoption.HostActivity"      # in place of RnActivity
```

`examples/adoption-android` is such an application: its own screen, with a
`RustNativeView` whose count is persisted state.

## Packaging

```sh
rustnative package android                 # a release APK and an App Bundle, every ABI
rustnative package android --format apk    # only the APK (or --format aab)
rustnative build android --abi arm64-v8a   # a debug APK for one ABI
```

`rustnative` writes a Gradle project (Android Gradle Plugin 8.7, Gradle
8.10) under `target/rustnative/android/<name>/`, with the manifest, resources, and the host
library generated from `rustnative.toml`, and runs it. Release signing
names a keystore and the environment variables holding its passwords —
never the passwords:

```toml
[android.keystore]
store = "release.jks"
alias = "release"
store-password-env = "NOTES_STORE_PASSWORD"
key-password-env = "NOTES_KEY_PASSWORD"
```

Without `[android.keystore]` a release is left unsigned (`…-unsigned.apk`),
and `rustnative` says so: sign it before installing or publishing.

The version code Android and Google Play compare is computed from
`app.version`: `major·1 000 000 + minor·1 000 + patch + 1`, so every later
release has a larger code. A pre-release (`1.3.0-beta.2`), or a part beyond
`2099.999.999`, has no code a formula can keep in order; packaging stops
and asks for one:

```toml
[android]
version-code = 1002999
```

An explicit code must be between 1 and 2 100 000 000, the range Google
Play accepts.

Backup is off: the generated manifest sets `android:allowBackup="false"`
and data-extraction rules that keep every file, database, and preference
out of cloud backup and device-to-device transfer, so the persisted state
and the stores stay on the device. An application whose data should follow
the person to a new phone opts in with `allow-backup = true` under
`[android]`; then Android backs up everything the application writes.

## Testing

The device suite runs inside a real activity on a connected phone or
emulator, injecting input through the instrumentation as a person's
arrives:

```sh
tools/android-device-test.sh            # every test, on every connected device
tools/android-device-test.sh services   # the tests whose names contain "services"
tools/android-device-test.sh services,-clipboard   # those, but for the clipboard's
```

On a person's own phone leave out what touches theirs: the clipboard
(`-the_clipboard_round_trips`), the camera and permissions
(`-an_allowed_camera`,`-a_camera_goes`,`-permission_states`,`-only_a_refusal`),
another application
(`-a_dismissed_document_picker`,`-a_native_surface_is_a_live_window`), and
settings (`-night_mode_reaches`,`-font_scale_reaches`,`-running_talkback`).

It keeps the screen on and CheckJNI on for the run, restores the device's
settings afterwards however the run ends (screen timeout, accessibility
services, font scale, night mode), names each test this device cannot run
and why, and exits non-zero on any failure and on a run that did not
complete (`--self-test` checks that verdict without a device). Host tests (`cargo test -p rustnative-android`) cover what
needs no device; one of them runs Java, with the JDK of `JAVA_HOME` or the
path, and is skipped without one unless `RUSTNATIVE_JAVA_REQUIRED` is set.

What needs a real process — and a person's gestures — runs on
`examples/adoption-android`:

```sh
tools/android-lifecycle-test.sh
```

It checks the embedding, process death (pressed, backgrounded, killed with
`am kill`, relaunched cold: the count is back), a rotation handled in the
same process, and a memory trim, and restores the rotation settings it
changed. The packaging tests build a real application and read the APK,
the App Bundle, and the signature back
(`cargo test -p rustnative-cli --test android_packaging -- --ignored`).

`budgets/android.toml` holds the budgets — startup phases from the process's
creation, `am start -W`'s cold start, memory (`dumpsys meminfo`), and the
APK's packed size — measured on the attached device by
`rustnative bench --target android`.

**Devices that confirm every install.** HyperOS (and some other vendors'
builds) ask the person to confirm each new package installed over USB.
For an unattended run, `RUSTNATIVE_ANDROID_APPLICATION_ID` gives one
development build the id of a package the device already trusts (the same
debug key makes it an update, which installs silently). A release build
refuses it: its id is what `rustnative.toml` says.

```sh
RUSTNATIVE_ANDROID_APPLICATION_ID=dev.rustnative.devicetests rustnative run android
```

## What is owed

See `BUILD_STATUS.md`: Play Billing (needs a Play Console track), Firebase
push end to end (needs a Firebase project), and the items listed there.

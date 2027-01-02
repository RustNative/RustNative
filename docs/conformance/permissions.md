# Permission mapping per host (Milestone 39)

The portable states are `NotAsked`, `Granted`, `Limited`, `Denied`, and
`PermanentlyDenied` (`rustnative_core::permission`).

## Windows (`rustnative_windows::WindowsPermissions`)

Windows gates camera, microphone, and location for desktop applications
through the privacy consent store, and never prompts an unpackaged
application — the person decides in Settings, which `open_settings` opens.

| Permission | Read from | Portable state |
|---|---|---|
| Camera | `HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam` `Value`, the same under `HKLM`, and `HKCU\…\webcam\NonPackaged` `Value` | `Deny` in any → `PermanentlyDenied`; otherwise `Granted` |
| Microphone | `…\ConsentStore\microphone` (same shape) | same |
| Location | `…\ConsentStore\location` (same shape) | same |
| Notifications | `HKCU\…\PushNotifications` `ToastEnabled` | 0 → `PermanentlyDenied`; otherwise `Granted` (one application silenced in Settings is not visible to it) |
| Contacts, Photos, Bluetooth | not gated for desktop applications | `Granted` |

A value that is absent was never set, which Windows treats as allowed. One
that cannot be read is a `ServiceError`, never an answer.

`NotAsked`, `Limited`, and `Denied` do not occur on Windows for a desktop
application: there is no prompt to not have been shown, no partial grant,
and no denial an application can ask past. `request` therefore returns the
current state.

## Android (`rustnative_android::AndroidPermissions`)

Android is the first host where all five states are real. Runtime
permissions are asked with the system's prompt (`requestPermissions`,
answered in `onRequestPermissionsResult`), and must be declared in the
manifest (`[android] permissions` in `rustnative.toml`); an undeclared one
is refused without a prompt.

| Permission | Android permission | Notes |
|---|---|---|
| Camera | `CAMERA` | |
| Microphone | `RECORD_AUDIO` | |
| Location | `ACCESS_FINE_LOCATION` | `ACCESS_COARSE_LOCATION` alone → `Limited` (the person chose "approximate") |
| Notifications | `POST_NOTIFICATIONS` (API 33+) | below API 33: install-time; `Granted` while notifications are enabled, `PermanentlyDenied` when the person turned them off |
| Contacts | `READ_CONTACTS` | |
| Photos | `READ_MEDIA_IMAGES` (API 33+), `READ_EXTERNAL_STORAGE` below | `READ_MEDIA_VISUAL_USER_SELECTED` alone (API 34+) → `Limited` ("select photos") |
| Bluetooth | `BLUETOOTH_CONNECT` (API 31+) | below API 31: install-time, `Granted` |

| State | When |
|---|---|
| `Granted` | `checkSelfPermission` grants it |
| `Limited` | only the partial permission above is granted |
| `NotAsked` | not granted, and the person never answered: no prompt was shown yet, or it was interrupted, or closed without a choice |
| `Denied` | asked and refused, and `shouldShowRequestPermissionRationale` is true: asking again shows the prompt |
| `PermanentlyDenied` | asked and refused, and no rationale: "don't ask again", refused twice, or blocked by policy — only the settings page (`open_settings`) can change it |

Android cannot tell "never asked" from "don't ask again" by itself:
`shouldShowRequestPermissionRationale` is false for both. The backend keeps
its own record of what the person decided (in private preferences), which
settles it. Android calls a prompt that was closed without a choice refused,
like one it does not show any more; what tells them apart is that the second
is answered at once (within 0.4 s, or the next time, when Android's own
application for this had yet to start). Requests made while a prompt is up
wait for it: an activity has one at a time. `request` on a `Granted` or `PermanentlyDenied`
permission answers at once without a prompt.
One made while the person does not use the application waits until they are
back: Android shows a prompt only to an application in front.

Revoking a granted runtime permission (in Settings, or `pm revoke`) makes
Android kill the application's process; it restarts with the permission
`Denied` or `PermanentlyDenied` as the record and the rationale say.

## Linux (`rustnative_linux::LinuxPermissions`)

An unsandboxed desktop application (a distribution package, a tarball, an
AppImage) is not gated: it has every resource the person's account has, and
every permission is `Granted`. Inside a Flatpak or Snap sandbox, two
resources are asked for at use through the desktop portals; the rest are
static permissions of the sandbox's manifest:

| Permission | Unsandboxed | Sandboxed |
|---|---|---|
| Camera | `Granted` | the Camera portal's `AccessCamera`, asked on request: `NotAsked` until this run's request is answered, then `Granted` or `Denied` |
| Location | `Granted` | the Location portal's session, asked on request, likewise |
| Microphone, Notifications, Contacts, Photos, Bluetooth | `Granted` | `Granted` (the manifest's) |

The portal's permission store is not readable from inside the sandbox, which
is why a new run starts at `NotAsked`. Tests:
`rustnative_linux::services::permissions::tests`.

## The Web

The Permissions API's states through `fx.permission` and
`fx.request_permission` (`rustnative_web::capability`): `granted` →
`Granted`, `denied` → `Denied`, `prompt` (or the browser's `default`) →
`Prompt`, a permission the browser does not know → `Unsupported`; see
`docs/web/capabilities.md`.

## Headless

`FixedPermissions`: configured per test.

## macOS

Each framework's own authorization (`rustnative_apple::services::ApplePermissions`),
loaded when it is first asked.

| The system says | `PermissionState` |
|---|---|
| not determined | `NotAsked` |
| denied, or restricted by a parent or a company | `PermanentlyDenied`: it asks once, and only the system's settings change the answer |
| authorized | `Granted` |
| limited (photos, contacts); provisional (notifications) | `Limited` |

`Denied` does not occur. A request goes to the system only if the
application's `Info.plist` says why (`NSCameraUsageDescription` and its like):
the system ends an application that asks without, so the request fails and
names the line that is missing. Notifications need no such line, and an
application in a bundle: a program started from a terminal is told that it has
none. `open_settings` opens the permission's own page. Tests:
`rustnative_apple::services::permissions::tests`; that a person is asked, and
what they answer, is not tried by any.

## Owed

iOS (36) and iPadOS (70) — hosts where `NotAsked` and `Limited`
are real — document their mappings here when they land: iOS's authorization status per framework, with `Limited` for a partial
photo library and approximate location. iPadOS reads the same host permission APIs as iOS
through the shared UIKit group crate, so its section states only where an
iPad answers differently — and a permission for hardware a given iPad lacks
is answered as an absent capability, not as `Denied`.

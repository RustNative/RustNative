# Programme plan: the Apple backends, the car, the television, the watch, and the tablet

> **Status: in progress.** Started 2027-01-02. `BUILD_STATUS.md` records what was built and what it was checked on; this document records the order, the decisions, and what each step owes.

**Goal:** every device family Apple's and Google's tools can build for, and that this framework planned or was asked for, realized to `PLAN.md` §8's definition of a backend, with each claim worded by what it ran on.

The per-target plans stay the detailed ones. This document orders them and adds the targets they do not cover:

| Target | Milestone | Detailed plan |
|---|---|---|
| macOS | 33 | `2026-10-13-macos-milestone-33.md` |
| iOS, with iPhone Duo | 36 | `2026-10-13-ios-milestone-36.md`, and "iPhone Duo" below |
| iPadOS | 70 | `2026-10-04-ipados-milestone-70.md` |
| tvOS | 74 | below |
| CarPlay and Android Auto | 76 | below |
| watchOS | 75 | below |
| Android tablets | 35 | below |
| visionOS | 77 | below |
| Android TV and Google TV | 78 | below |
| Wear OS | 79 | below |
| Android Automotive | 76 | below |

## Decisions (2027-01-02)

1. **Order.** One target at a time, macOS first: macOS; iOS, iPhone Duo and iPadOS together; tvOS; CarPlay; watchOS; Android tablets; Android Auto. Then the extras: visionOS, Android TV, Wear OS, Android Automotive. A target is finished before the next one starts.
2. **Hardware.** There is a Mac (Apple silicon, macOS 27.3, Xcode 27.3) and no other Apple device, no paid developer account, and no signing identity. macOS can therefore be verified on its own hardware, except its Intel slice. Every other target here is recorded as **simulator only** (or emulator only) and never as "supported" (`PLAN.md` 2.13). Notarization, store submission, entitlements Apple grants by request, and on-device results are recorded as owed.
3. **Car applications** cover every template kind, navigation with a drawn map included. One typed Rust car model in the portable layer is realized by both CarPlay and Android Auto.
4. **Native glue.** Swift and AndroidX are allowed where a host offers nothing else, and only in an application that declares the target needing them (a watch, a widget, a car). Application authors write Rust only. The Android backend itself keeps its rule: platform APIs, no AndroidX, no Kotlin.
5. **Minimum versions.** macOS 14, iOS, iPadOS and tvOS 17, watchOS 10, visionOS 2. Each is the version Xcode 27.3 recommends or the first with an API the backend is built on (`NSView.displayLink` is macOS 14).
6. **Review.** One builder; a separate reviewer reads each finished phase.
7. **Continuous integration runs sparsely.** A phase is committed and pushed to `master` with `[skip ci]` in its message. When a backend is finished, one full run is started by hand (`gh workflow run ci.yml`). Scheduled runs are left as they are.

## What the tools offer that was not asked for

Found in Xcode 27.3 and Android Studio's SDK manager on 2027-01-02. Chosen as extras: visionOS, Android TV and Google TV, Wear OS, Android Automotive. Not chosen: Mac Catalyst (UIKit on the Mac; `PLAN.md` 2.2 refuses it as the macOS backend), desktop Android, Android XR, and AI glasses.

## Facts the plan rests on

Checked on the Mac unless a source is named.

- The core, with `std::thread`, builds for `aarch64-apple-{darwin,ios,tvos,watchos}` and the tvOS and watchOS simulators at the pinned toolchain; it was linked into a SwiftUI shell and ran in the tvOS and watchOS 27.3 simulators.
- The `objc2` family (0.6.5, framework crates 0.3.2) declares Rust 1.71 and covers AppKit, UIKit, CarPlay, WatchKit, TVUIKit, Core Text, Core Graphics and Quartz Core. It has no binding for iOS 27.1's hinge and arrangement classes, so those are declared in the backend.
- tvOS's UIKit has no switch, slider, stepper, picker view, refresh control, document picker, drag, or pointer interaction. Input is focus and a remote.
- watchOS has no public retained view toolkit for new applications: storyboard-based WatchKit interfaces are deprecated, and SwiftUI is what remains. Widgets there are WidgetKit, which is Swift only.
- CarPlay draws Apple's own `CP*Template` objects; an application supplies their content, and each category needs an entitlement Apple grants by request. Only a navigation application draws, and only its map.
- Android Auto and Android Automotive use the `androidx.car.app` templates (stable 1.8.0, Car API level 8). The desktop head unit emulator is installed.

## iPhone Duo (Milestone 36)

A phone with two displays and a hinge: outer 466 × 678 points, inner 669 × 951, both at 3x, in the phone idiom. It is the iOS backend's, not a target of its own.

- The window moves between displays while it runs; every layout, measurement and surface follows the change, and state is kept.
- `UIHingeInteraction` and the reserved regions feed the core's `Posture` (`Flat`, `HalfOpened`, `Separated`) through `keys::POSTURE`. Layout follows the reserved regions rather than the hinge's angle, which Apple says not to lay out by.
- Verified on the iPhone Duo simulator, folded and open.

## tvOS (Milestone 74)

Built on `rustnative-uikit`, in a crate of its own (`rustnative-tvos`).

- **Focus is the input.** The host's focus engine moves it; the backend reports it through the portable focus model and never moves it on its own. The remote's select, menu, play/pause and swipes arrive as portable keys, commands and gestures.
- **Controls tvOS has not got** (toggle, slider, date picker, select, stepper) are realized with the host's own conventions: a toggle is a button that states its value, a select presents a list, a slider adjusts while it is focused. Each is named as an approximation in `docs/tvos.md`, and nothing is drawn to look like an iOS control.
- Text input through the host's full-screen keyboard; Top Shelf content as a surface; storage limited to what the host keeps.
- Capabilities answered no: windows, file dialogs, drag and drop, pointer, clipboard.

## CarPlay, Android Auto, Android Automotive (Milestone 76)

A car screen is not the node tree on another display: the host draws it, from a template, for a driver. So the portable layer gains a typed model of it, `rustnative_core::car`:

- **Templates as types**: list, grid, tab bar, pane (information), message, search, sign-in, now playing, place list with a map, and navigation, each holding only what both hosts accept. A host's limits (the number of rows, of actions, the depth of the stack) are read from the host and applied before the host refuses; what was left out is reported to the application.
- **A category is declared** in `rustnative.toml` (audio, communication, navigation, parking, charging, and the rest), and decides at build time which templates an application may use, its entitlement and its manifest entries.
- **Navigation draws its map** through the portable draw list, into CarPlay's map window and Android's car surface. Trip, maneuver and travel estimates are typed.
- Actions come back as the component's own typed messages, as they do from a button.
- CarPlay lives in an iOS application as a scene (`rustnative-carplay`, over `rustnative-uikit`); Android's in a library holding the `androidx.car.app` glue, linked only into an application with a car target. Android Automotive is the same Android library in an application installed in the car.
- Verified in Xcode's CarPlay simulator, the desktop head unit, and the Automotive emulator.

## watchOS (Milestone 75)

- A Swift shell, generated by the CLI and never seen by the author, hosts the interface; the tree crosses to it as a typed, versioned snapshot and its differences, and events come back through the same boundary. SwiftUI is the host toolkit here because the host offers no other, which `PLAN.md` 2.2 allows: the controls are the host's own.
- Each node keeps its identity across updates, so that the host's own state (focus, scroll position, the crown) survives a render.
- The Digital Crown as a value and as scrolling, haptics, complications and widgets through a generated WidgetKit extension, and a connection to the paired phone.
- Style and capability tables of its own; text measured by the host.

## Android tablets (Milestone 35)

Not a new backend. The Android backend already handles window modes, resizing and posture, and was tested on phones only. Owed: a tablet emulator run of the whole device suite; freeform and split-screen resizing with state kept; keyboard, trackpad, mouse and stylus input; drag and drop between windows; several activities for several window roots; the taskbar's insets. Every gap found is fixed or answered as an honest capability.

## The extras

- **visionOS (77)**: `rustnative-uikit` in a window with the host's glass background, gaze and pinch arriving as portable pointer input without a hover position (the host keeps the gaze private), ornaments for a toolbar. Immersive spaces are a surface the application fills, as `Node::surface` is elsewhere.
- **Android TV and Google TV (78)**: the Android backend with a D-pad: focus order, focus appearance, a banner and launcher entry, no touch requirement.
- **Wear OS (79)**: the Android backend on a round screen: insets from the shape, rotary input, tiles and complications as surfaces, ongoing activities.
- **Android Automotive**: part of Milestone 76.

## What every target owes

As `PLAN.md` §8 and §11 say, and restated so that no step ends early:

- its own crate, capability table, style table, unit mapping, conformance column, and budgets;
- `rustnative new`, `build`, `run`, `dev`, `package` and `doctor` for it;
- tests that drive the real host toolkit, not a stand-in;
- its page under `docs/`, its row in `docs/status.toml`, its lines in `README.md`, `PLAN.md` and `BUILD_STATUS.md`;
- a review by someone other than its builder, with every finding fixed or recorded;
- one full continuous-integration run.

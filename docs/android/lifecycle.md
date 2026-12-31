# The lifecycle on Android

Android owns an application's process and decides when its activities
come and go. The backend maps that onto the portable lifecycle
(`Lifecycle`) and state-restoration contracts, so an application written
for the desktops survives what Android does to it.

## The application outlives its activities

`AndroidPlatform::run` adopts the application into the process; activities
attach to it and detach from it:

- **Configuration changes are handled in place.** The manifest declares
  every configuration change (orientation, screen size, density, font
  scale, night mode, locale, keyboard, …), so a rotation, a fold, a dark-mode
  switch, or a multi-window resize re-reads the host traits and lays the
  window out again with the same views.
- **A recreated activity reattaches.** Should Android recreate an activity
  anyway, its views go and the next activity gets new ones from the same
  application, with its components and their state.
- **Another window is another activity** (`RnWindowActivity`). Closing it closes that window; finishing the
  primary activity ends the application.

## Steps

| Android | Portable |
|---|---|
| primary `onResume` | `Lifecycle::Resuming` |
| primary `onPause` | state flushed, then `Lifecycle::Suspending` |
| any activity's `onStop` | that window's state flushed, then `WindowLifecycle::Backgrounded` to that window only |
| its `onStart` after a stop | `WindowLifecycle::Foregrounded` to that window |
| `onSaveInstanceState` | state flushed: the process may be killed next |
| primary `onDestroy`, finishing | `Lifecycle::Terminating`; the application ends |
| the run fails: a panic that the policy does not contain, a view that cannot be made | as when it is closed, before its activities finish: `Lifecycle::Terminating`, with the state saved before and after it |
| back in a window it would leave | the window is asked first (`Event::WindowCloseRequested`; `WindowRequests::keep_open` keeps it) |
| another window's `onDestroy`, finishing | the window closes (`Application::close_window`) |
| `onDestroy`, not finishing | the window's views go; the window stays for the next activity |
| `onConfigurationChanged` | host traits re-read; the window relaid out |
| `onTrimMemory(RUNNING_LOW, RUNNING_CRITICAL, MODERATE, COMPLETE)`, `onLowMemory` | `Lifecycle::LowMemory` (caches dropped); `UI_HIDDEN` and `BACKGROUND` are not pressure — suspension already covered them |
| `onMultiWindowModeChanged` | `keys::WINDOW_MODE` |
| a folding feature (window extensions) | `keys::POSTURE` |
| something was persisted 1.5 s ago | nothing; it is saved on a thread, with all that was changed since, and again after ever longer pauses while the store refuses it |

## Process death

Android kills a backgrounded process when it needs the memory, without
calling anything. Everything the application persists (`Persisted` state,
navigation stacks) is flushed to `FileStateStore` at every `onPause` and
`onSaveInstanceState`, so it is on disk before the process can die. While
the application is in front it is saved 1.5 s after it changed, on a
thread, so a crash loses no more than that and no touch waits for the
disk; a flush waits for that thread, and the newest value is written last. When
the person returns, Android starts a new process, the launcher activity
runs `main` again, and the state store restores what was flushed before
the first frame. Nothing needs to be done for it beyond giving the
application a `FileStateStore`.

## Tasks

The main activity, and an own `launcher`, have no task affinity
(`android:taskAffinity=""`): before Android 11 another application could have
the next launch open in a task of its own, under what it shows there. A launch,
a link, a share and a tap on a surface find the running application all the
same. An activity of the application's own that is started with
`FLAG_ACTIVITY_NEW_TASK` gets a task of its own; without that flag it opens in
the task it is started from.

## Intents

A deep link (`ACTION_VIEW` with one of `rustnative.toml`'s `url-schemes`) —
at launch, or to the running application through `onNewIntent` — arrives as
`Event::DeepLink`, after the restored first frame when it starts the
process. Content shared to the application (`ACTION_SEND` of one of
`share-types`) arrives as `Event::ShareReceived`. A tap on a notification,
widget, tile, or launcher shortcut arrives as `Event::SurfaceAction`.

Before Android 13 any application can start the activity with an address that
no filter of it takes, by naming it. So the host asks the application's own
manifest, and an address or a share of which it says nothing brings no event.
In a Gradle project of your own the manifest's `ACTION_VIEW` filters are what
`url-schemes` is here, and its `ACTION_SEND` and `ACTION_SEND_MULTIPLE` filters
are what `share-types` is.

A share has a type for all of it, which the sender names, and each document has
its own, which the application that serves it names. Both have to be declared.
A document of another type is left out, and a share that brought documents, of
which none is left, brings no event. For a document whose own application does
not say, the sender's type counts, unless that is a pattern (`image/*`): then it
is `application/octet-stream`. Text without a document is `text/plain`, unless
the sender names another kind of text.

What an intent brings is told once. An activity keeps its last intent: one
that the system makes anew from its saved state, or that the person opens from
Recents, brings nothing. What another application put into an intent that is of
the wrong type, or cannot be read, is left out.

Android may end the process while the person is in the file picker. The answer
then comes to the next run, in which nobody waits for it. A document chosen to
be opened arrives there as `Event::ShareReceived`, as one shared to the
application does; a folder, or a place to save to, is lost, and logged. Where a permission
stands is asked of Android each time, so nothing of its answer is missed.

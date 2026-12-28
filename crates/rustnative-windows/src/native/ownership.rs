//! Who owns what: this backend's host-object conventions in one place
//! (Milestone 39: one ownership module per backend, each rule asserted).
//!
//! | Object | Owner | Created | Destroyed | Asserted by |
//! |---|---|---|---|---|
//! | Top-level `HWND` | `WindowRegistry` (one `Runtime` each) | `create_window_once` | `WM_CLOSE` → `DestroyWindow`, or the registry's drop | `integration::native_window_lifecycle`, `integration::native_dynamic_window_close` |
//! | Control and container `HWND`s | the window's `NativeObjectRegistry` | a `TreeOp::Insert` | a `TreeOp::Remove`, the registry's drop, or a parked row drained from the pool (also by the pool's drop) | `registry::tests`, `integration::native_child_reconciliation`, `integration::native_gdi_resource_lifecycle` |
//! | `HFONT` | the renderer's `StyleCache` | first realization of a style | after every control that shows it was given another, or the cache's drop | `integration::native_gdi_resource_lifecycle` (GDI object count returns to baseline) |
//! | A colour's brush | the device context being painted (`SetDCBrushColor`) | never: there is none to own | — | `painting_ever_new_colours_creates_no_gdi_objects` |
//! | Direct2D targets, brushes, bitmaps | the canvas window's `Painter` | its first paint | a lost device, or the window's `WM_NCDESTROY` | `graphics_integration::a_lost_device_is_rebuilt_on_the_next_paint` |
//! | A native surface's `HWND` | its node, and every `SurfaceHandle` | a `TreeOp::Insert` | when the node or its window is gone and the last handle is dropped; taken out of any window before that is destroyed, and never parked | `a_surfaces_window_lasts_as_long_as_a_handle_to_it`, `a_window_destroyed_inside_a_dispatch_leaves_a_surface_to_whoever_holds_it`, `a_surface_scrolled_out_of_a_list_is_its_handles_and_no_other_rows` |
//! | `HMENU` | `BuiltMenu` until attached, then the window | `build_native_menu` | by the window (attached) or `BuiltMenu`'s drop (not) | `menu::tests::*` |
//! | COM objects (UIA providers, drop targets, Direct2D, WIC) | `windows` crate smart pointers held by their `Runtime` | on demand | when the last reference drops, before `CoUninitialize` (`OleApartment` outlives the registry) | `uia_integration`, `graphics_integration`, `input_integration` |
//! | The tray icon | its window | the first `SurfaceCommand` for a tray | with its window; added again on `TaskbarCreated` | `surfaces_integration::native_tray_icon_answers_with_surface_actions` |
//! | The window that hears for a root in a host's window (`native::ear`) | that root's `Runtime` | with the root | as the root is destroyed, or the runtime's drop | `a_root_in_a_hosts_window_hears_what_only_top_level_windows_are_told` |
//! | The notification window | a thread of its own, for the process | the first notification | with the process | `the_notification_window_outlives_the_thread_that_asked_for_it` |
//! | The single-instance mutex and link listener | the running application | `run_application` | its return | `single_instance::tests` |
//! | A worker's `AppContainer` profile, job, pipes | its `IsolatedWorker` | `spawn` | its drop, which ends the worker first | `a_dropped_worker_leaves_no_container_behind` |
//! | A COM apartment | the value entering it returns | `ffi`'s one entry | its drop, on the same thread | `every_com_apartment_entered_is_left` |
//! | The low-memory watcher thread and its kernel objects | `MemoryWatcher` | `run_application` | its drop: stop event set, thread joined, handles closed | `memory_watch::tests::the_watcher_starts_and_stops_cleanly` |
//! | A paste's two reading threads | themselves | Ctrl+V in a window | with the clipboard's answer, which only a hung owner of the clipboard withholds | — |
//! | Escape-hatch handle table entries | `crate::handle`, written only by the registry | object insertion | object removal or registry drop | `integration::native_handle_validates_and_goes_stale` |
//!
//! Conventions, which every new module follows:
//!
//! 1. **A registry owns every `HWND` it created and nothing else.** A
//!    window the framework did not create (a host window in embedding, a
//!    foreign control) is borrowed and never destroyed by it.
//! 2. **Destruction is explicit and single.** `NativeObject` has no `Drop`;
//!    exactly one path (`NativeObject::destroy`) calls `DestroyWindow`, so
//!    a double destroy is structurally impossible.
//! 3. **GDI objects outlive every control that references them.** A font
//!    is released only after no control can still be showing it.
//! 4. **COM is balanced per thread.** The apartment is entered before any
//!    COM object exists and left after the last one is released.
//! 5. **Handles cross threads only as integers**, and only to be handed
//!    back to a Win32 call (`PostMessageW`, `SetEvent`), never dereferenced.

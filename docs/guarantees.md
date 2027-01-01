# Guarantees

`PLAN.md` Milestone 41: every claim the framework makes is a guarantee with a
named test, or it is not made. A backend is not called complete until it passes
every row it can answer. The columns are for **Windows** and the **headless**
reference backend, and the **Web** backend has its own table below. The shared
suites run on Linux (GTK), on Android and in the terminal as well; those three
owe a column of their own here.

Suites written once and run on every backend live in
`crates/rustnative-conformance`: `src/suites.rs` over the
`host::ConformanceHost` seam (`HeadlessHost` there; the Windows host in
`rustnative-windows`'s `native::guarantees_integration`).

| Guarantee | Headless | Windows |
|---|---|---|
| **Syntax equivalence** (2.9): every node kind and modifier, builder = `rsx!` = `.rsx` | `rustnative-conformance/tests/syntax_equivalence.rs` (backend-independent) | same |
| **Style equivalence** (2.14): every style property, typed = utility = declaration; and what a class means natively is what the Web backend's CSS computes to in a browser | `rustnative-conformance/tests/style_equivalence.rs`; `rustnative-web/tests/style_realization.rs` | same, plus the capability table read back: `native::style_integration::the_windows_capability_table_is_what_the_backend_applies` |
| **Unrealizable styles fail the build** | — | `rustnative-conformance/tests/compile_fail.rs::style_diagnostics` (the compile-fail cases in `rustnative-conformance/tests/style_ui_windows`) |
| **The invalidation contract** (`docs/invalidation.md`): exactly the components the change concerns re-render | `rustnative-core/tests/invalidation.rs` (`an_event_renders_only_the_component_that_handled_it`, `new_props_render_the_parent_and_the_child_whose_props_changed`, `an_environment_change_renders_only_its_readers`, …) | the same core, driven by the backend |
| **Render-cause tracing**: every render records its cause and component | `ComponentTree::last_render_log` / `RenderCause`, asserted throughout `rustnative-core/tests/invalidation.rs` | same |
| **Transient fast path** (2.10): typing re-renders only the owning component | `suites::typing_renders_only_the_owning_component` | same suite |
| … scrolling renders nothing (and the viewport moved) | `suites::scrolling_renders_nothing` | same suite; `native_wheel_goes_to_interested_nodes_and_scrolls_containers_without_rendering` |
| … animation frames render nothing (the suite: U36) | `suites::animation_frames_render_nothing` | same suite; `native_transition_moves_the_control_without_rerendering`, `native_frames_stop_when_the_animation_settles` |
| **Reduced motion** (U36): with the person's setting on, what would animate arrives at once, and turning it on ends what is moving | `suites::reduced_motion_arrives_at_once`, `suites::reduced_motion_ends_what_is_moving`; `rustnative-headless/tests/animation.rs` | same suites; `native_reduced_motion_arrives_immediately` |
| … a virtual list's window moves without rendering until it must | `rustnative-headless/tests/interaction.rs::scrolling_a_virtual_list_renders_only_when_its_range_moves` | `scrolling_inside_a_range_never_renders_and_crossing_one_renders_once` |
| **Batching** (`C09`): one message, one render; no render sees a partial set | `suites::one_message_is_one_render`; `rustnative-core/tests/invalidation.rs::the_batching_guarantee_holds_across_a_message_cascade` | same suite |
| **Scope-bound cancellation**: no task delivers after its owner unmounts | `suites::no_message_after_unmount`; the property over random mount/unmount/time sequences, `rustnative-conformance/tests/cancellation_property.rs` | `suites::no_message_after_unmount` |
| **Native-object lifetime**: realized objects return to baseline | `suites::mount_unmount_returns_to_baseline` | same suite, and the GDI/USER leak gate: `gdi_and_user_objects_return_to_baseline` (GDI objects, USER objects, and kernel handles, over 100 cycles of a styled subtree); `native_gdi_resource_lifecycle` |
| **Modal-operation conformance**: rendering, animation, and scheduled work continue inside the host's modal loops | — (no host loops) | `the_application_keeps_running_inside_a_menu_loop`, `the_application_keeps_running_inside_the_size_loop`; file dialogs run on their own thread, so the UI thread's loop never stops (`services::dialogs`). **Not verified:** the OLE drag-and-drop loop (it needs a physical button held down). **Not covered:** a modal loop a component runs inside its own `update` (`MessageBoxW`, a call that pumps): the framework's state is in use for its whole extent, so rendering and events wait until it returns, and what arrived is delivered then (`a_click_in_another_window_during_a_modal_loop_in_update_is_delivered_after_it`) |
| **Fidelity** (`docs/conformance/windows-fidelity.md`) | — | `controls_are_the_systems_own_classes`, `keyboard_traversal_shows_focus_cues`, `high_contrast_uses_the_system_colours`, `the_text_scale_scales_every_font_and_the_layout_follows`, `native_reduced_motion_arrives_immediately`, `native_right_to_left_locale_mirrors_the_window` |
| **Text through the host's stack**: complex scripts, bidi, clusters, emoji sequences, spaceless scripts, CJK | — | `text_goes_through_the_systems_own_stack` (round trip, caret positions, measurement agreeing with the system's) |
| **Input reaches the application** (L4-F8): Tab order, arrow keys among radio buttons (as the component's answer to the key left them, none behind a dialog that it opens on the key or on the focus, and of a virtual list those in view), along tabs and tools, the rows its component moves the focus along (Enter and Space click the one it reached, once), shortcuts before the focused field, Escape for the dialog on top, Enter for its default button (but where that destroys something, only at the button itself), neither while a list in it is open, Enter or Space held down acting once, a key that is held down saying so, resize, lifecycle, close, hover, drag, composition, paste, accessibility invoke — one suite each | `suites::input::tab_moves_focus_in_order`, `suites::input::arrows_choose_among_radio_buttons`, `suites::input::arrows_go_along_tabs_and_tools`, `suites::input::an_arrow_key_follows_what_its_component_did`, `suites::input::arrows_stay_among_the_rows_in_view`, `suites::input::a_component_moves_the_focus_along_its_rows`, `suites::input::a_shortcut_reaches_its_command_before_the_focused_field`, `suites::input::escape_closes_the_dialog_on_top`, `suites::input::enter_confirms_the_dialog`, `suites::input::an_open_list_takes_the_keys_before_its_dialog`, `suites::input::enter_confirms_what_destroys_at_its_button_alone`, `suites::input::a_held_enter_or_space_acts_once`, `suites::input::a_key_that_is_held_down_says_so`, `suites::input::a_resize_reaches_the_window_width`, `suites::input::a_lifecycle_change_reaches_the_root`, `suites::input::a_close_request_reaches_the_root`, `suites::input::a_refused_close_keeps_the_window`, `suites::input::hovering_enters_the_node`, `suites::input::a_drag_reports_its_movement`, `suites::input::a_composition_commits_into_the_field`, `suites::input::a_paste_inserts_into_the_field`, `suites::input::an_accessibility_invoke_reaches_the_node` | Tab order, radio buttons, shortcuts, resize, lifecycle, close, drag, hover, composition, paste, accessibility invoke: `the_shared_guarantee_suites_hold_on_windows` |
| **A read-only control is read, not changed**, for each kind of control with a value: the keyboard reaches it, its text can be copied, nothing a person does changes it or reaches the application, assistive technology is told, and the application still changes it | `suites::read_only::a_read_only_control_takes_no_change`, `suites::read_only::a_read_only_field_can_be_copied_from`, `suites::read_only::assistive_technology_is_told_what_is_read_only` | same suites; `native_nothing_changes_a_control_that_is_read_only`, `native_a_list_that_is_read_only_is_looked_through` |
| **A task that wakes itself leaves input and paint** (L3-F22): a pump that leaves work ready goes on through the host's event queue, behind input and paint (`rustnative_core::HostWake`) | `suites::a_task_that_wakes_itself_leaves_input_and_paint` | `the_shared_guarantee_suites_hold_on_windows`, `a_task_that_wakes_itself_forever_leaves_the_window_painting` |
| **Every suite can fail** (Task 3.11): a mutant host or more per suite that its suite fails; a driver action that does nothing fails some suite | `every_suite_fails_against_the_host_that_breaks_it`, `every_driver_action_is_witnessed_by_a_suite`, `the_mutants_without_a_fault_pass_every_suite` | — (the mutants wrap the headless host; the suites are the same code) |
| **A disabled or hidden node takes no input**: clicks, keys, text and an accessibility action at one, itself or through its container, reach nobody; in development the log names the node and the input, once per node | `suites::input::a_disabled_or_hidden_node_takes_no_input`, `suites::input::a_disabled_or_hidden_node_takes_no_accessibility_action`; the log, `rustnative-core/tests/refused_input.rs` | `the_shared_guarantee_suites_hold_on_windows` |
| **Spacing** (L4-F10): padding, margins, gap and heights are where the tree says on the host's own objects. Not checked: shadows, which no backend can read back | `suites::geometry::padding_margin_gap_and_height_place_the_nodes` | `the_shared_guarantee_suites_hold_on_windows` |
| **A session leaves the same trace** (L4.1): over keys, typing, clicks, a resize, a scroll, sleep and close, the component hears the same events in the same order and renders as often, but for the rows in `docs/conformance/divergences.md` | `suites::session::the_reference_session_leaves_the_same_trace` | `the_shared_guarantee_suites_hold_on_windows` |
| **Host traits arrive**: each environment key a backend says it feeds reaches a component in a real window, and no other does | `rustnative-conformance/tests/host_keys.rs` | `every_trait_the_host_feeds_arrives_in_a_real_window`; GTK: `rustnative-linux/src/gtk/style_integration.rs::every_trait_the_desktop_feeds_arrives_in_a_real_window`; the terminal, on Unix: `rustnative-tui/tests/host_traits.rs::every_key_the_terminal_feeds_reaches_a_component` |
| **Hit testing agrees with direct dispatch**: a click found by its coordinates — in a child component, in a scrolled container — renders what dispatching to that node renders | `hit_testing_and_direct_dispatch_produce_the_same_render_log` | — (owed: the Windows host clicks by coordinates through the suites, not this log) |
| **Layout conformance**: text scales 1.0/1.5/2.0 × pseudo-localized × mirrored; no clipping (each control on the screen: label, text input, checkbox, select, date picker, link, button; not yet radio, toggle, list box, spinner or multiline text), no overlap, nothing over its parent's padding, targets ≥ 24×24, all reachable by Tab in reading order; a scrolled list too. Each is seen whole when Tab reaches it | `rustnative-conformance/tests/layout_conformance.rs` | `the_reference_screen_fits_its_text_at_every_scale` (the system's own font metrics) |
| **Accessibility in CI**: roles, names, states, relationships, focus order, live regions | the portable tree: `rustnative-headless` queries (`Query::role`, …) in `tests/portable_surface.rs` | through UI Automation: `native_uia_reads_names_types_relationships_and_positions`, `native_uia_patterns_round_trip_through_the_component`, `native_uia_virtual_elements_are_navigable_invokable_and_disconnected`, `native_uia_live_region_change_is_announced`, `native_uia_a_busy_live_region_is_announced_once_an_interval`; every pattern each native control kind promises, operated through UI Automation: `native_uia_every_native_kind_offers_what_it_promises`; actions refused behind a modal dialog, on a disabled or hidden control, and on a button its own click removed: `native_uia_actions_are_refused_out_of_reach`; focus order: `native_focus_traversal` |
| **Everything interactive has a name** (L3-F46; U36): every library component in each state, and the example screens, at three widths | `rustnative-conformance/tests/a11y_lint.rs` | — (the lint reads the portable tree) |
| **Composed text arrives once** (U36), in the node it was composed in, whatever focus does | `rustnative-core/tests/ime.rs` (random programs of steps and focus moves); `suites::input::composed_text_arrives_once`, `suites::input::a_focus_move_commits_what_was_composed` | same suites, from the backend's hand-over to core on; an installed input method is owed (`OWED.md`) |
| **Tab goes on from where a removed node stood** (L5-F16; U36) | `rustnative-core/tests/focus_order.rs`; headless and the terminal have a test each | `tab_after_the_focused_row_was_deleted_goes_to_its_neighbour`; GTK has a test too; Android uses the platform's own chain (owed) |
| **A recorded pass with the host's own assistive technology** | n/a | — (**owed to a person**: `docs/conformance/windows-screen-reader-pass.md` is the checklist; no pass is claimed until one is recorded there) |
| **The published comparison** | n/a | — (`docs/comparison/methodology.md`; the Windows column is measured by the tests above against `examples/reference-app`; the self-drawing and embedded-engine columns are **not yet measured**) |

## The Web backend

Browser suites run in headless Edge (or Chrome) through
`rustnative-web-testing`; a machine without one skips them and says so.
The runtime's own tests (`rustnative-web` `tests/browser_runtime.rs`) also run in
Firefox and in Safari, in jobs of their own in CI.

| Guarantee | Test |
|---|---|
| **Realizer agreement**: the JavaScript realizer writes what the Rust one writes, for every node kind | `rustnative-web/tests/runtime.rs::the_javascript_realizer_writes_what_the_rust_one_writes`; every node kind as its semantic element under a strict policy: `rustnative-web/tests/browser_dom.rs` |
| **Client subset**: client logic compiled to JavaScript agrees with the Rust, failures included | `rustnative-web/tests/client_subset.rs` (`a_todo_list_agrees_in_both_languages`, `numbers_text_and_control_flow_agree_including_their_failures`, `effects_are_requested_and_answered_alike`, `pointers_wheels_compositions_and_capabilities_agree`) |
| **Hydration without a difference**: an island attaches to the server's markup, and after each event its DOM is the server's rendering of the state the runtime reports | `rustnative-server/tests/pages_browser.rs::pages_in_a_browser` |
| **Selective attachment**: a page with no island ships no JavaScript; a route loads only its own modules | `rustnative-web/tests/pages.rs::a_page_with_no_island_ships_no_javascript`; `budgets/web.toml` (`unrelated_routes_script_growth_kb = 0`) |
| **Deterministic render**: a render waits for its data the same way every time; the request's tasks end with the response | `rustnative-web/tests/pages.rs::a_render_waits_for_its_data_the_same_way_every_time`, `the_requests_tasks_end_with_the_response` |
| **Its reader's keys**: a shortcut in a page's text (`Shortcut::label_for(context.env(&keys::KEY_NAMES))`) is named as on the platform the request states, never as on the server's. Limit: a partially prerendered page whose shell is kept for others has the neutral names, `Ctrl` and `Meta`, and so has a WebAssembly subtree or a Live session | `rustnative-web/tests/pages.rs::a_page_shows_its_readers_keys_and_never_the_servers`; `rustnative-server/tests/app.rs::a_page_names_its_readers_keys_unless_its_shell_is_kept_for_others` |
| **Streaming**: the fallback reaches the socket before the data exists, and is filled in place | `rustnative-server/tests/pages.rs::a_streamed_pages_fallback_reaches_the_socket_before_its_data_exists` |
| **Progressive enhancement**: a form posts without JavaScript | `rustnative-web/tests/pages.rs::a_form_posts_without_javascript`; in a browser with scripts off, `pages_in_a_browser` |
| **JavaScript = WebAssembly**: one client component as generated JavaScript, as WebAssembly, and as WebAssembly in a worker leaves an identical DOM after the same events | `rustnative-server/tests/wasm_browser.rs::webassembly_subtrees_in_a_browser` |
| **Mode equivalence** (`W-MF-5`): one application, the same state — client-side, server-rendered, as a function, on the edge — has an identical DOM before and after the same interactions | `rustnative/tests/serverless.rs::the_ui_is_the_same_in_every_mode` |
| **Stateless serverless**: a function's invocation keeps nothing, and its spawned work does not outlive it; an edge request is a fresh instance; one session is good in every shape | `rustnative-server/tests/serverless.rs::work_an_invocation_spawned_does_not_outlive_it`; `rustnative/tests/serverless.rs::one_application_answers_in_every_shape` |
| **Host limits**: a late invocation is refused; a route over its fuel budget and a module over its memory ceiling are stopped | `rustnative-server/tests/serverless.rs::an_invocation_past_its_deadline_is_refused`; `one_application_answers_in_every_shape` |
| **Edge actors** (`C46`): one actor, serialized and persisted, locally and on the edge | `examples/edge-actors/tests/local.rs`; `rustnative/tests/serverless.rs::an_actor_session_serializes_and_persists_on_the_edge` |
| **Offline**: an installed application works offline and replays its queued calls on reconnect | `rustnative-server/tests/offline_browser.rs::an_offline_application_in_a_browser` |
| **Loading path**: responsive images, subset fonts, no layout shift, budgets for startup, LCP, CLS, INP | `rustnative-server/tests/loading_browser.rs::the_loading_path_in_a_browser`; `budgets/web.toml` |
| **Static export**: an exported site works from a static host; source maps lead back to the Rust | `rustnative-web/tests/export.rs` |
| **Custom elements** (`C43-1`): a client component as a custom element on a page the framework did not render | `rustnative-web/tests/element.rs::a_custom_element_on_a_plain_page` |
| **Input and capabilities**: pointer, wheel, composed text (as `TextChanged` alone; U36), clipboard, navigation, and permission-gated capabilities | `rustnative-server/tests/input_browser.rs::input_navigation_and_services_in_a_browser`, `rustnative-server/tests/input_browser.rs::what_is_copied_in_a_browser_can_be_pasted`; the permissions policy opens only declared capabilities: `rustnative-server/tests/pages.rs::the_permissions_policy_opens_only_declared_capabilities` |
| **The development loop**: a new web application reloads on save with its islands' state, and shows a broken build over the page | `rustnative/tests/web_dev.rs::a_new_web_application_develops_in_the_browser` |

## Panics

A panic is a bug, and what the application does about one is its
`PanicPolicy` (`rustnative_core::panic`). What holds today for a panic that
is contained, so the application keeps running
(`docs/superpowers/plans/2026-10-15-layer-solidity.md`, U23):

- **Contained by an error boundary** (any backend): nothing changes outside
  the failed subtree but one crash report marked `contained`, at most one a
  minute, without a dump.
- **Contained by the terminal backend's policy** (`ReportAndContinue`, or
  `CloseWindow` with another window open): the same, and the terminal stays
  as the session set it.
- **Contained by the Windows, GTK or Android backend's policy:** the
  backend's own state is put back only on `Terminate`, as before, but the
  crash report is written as a crash — `contained: false`, with the
  Windows minidump, not rate-limited (the directory still keeps only the
  newest 32). Their boundaries do not yet tell crash capture they contain
  the panic; that is owed (L3-F6, U07).

| Guarantee | Test |
|---|---|
| The tree works after a panic nothing contained (the policy continued) | `rustnative-core/tests/panic_containment.rs::the_tree_renders_again_after_a_render_panic_it_did_not_contain` |
| Every component callback is inside its boundary: render, `update`, messages, effects and their cleanups, tasks (shared-thread and local) | `…::a_panic_in_an_effect_is_contained_at_its_boundary`, `…::a_panic_in_a_spawned_task_reaches_its_components_boundary`, `…::a_panic_in_a_local_task_reaches_its_components_boundary` |
| A teardown that panics still unmounts the whole subtree | `…::a_cleanup_that_panics_still_unmounts_the_whole_subtree` |
| A store takes updates after one panicked | `…::a_store_keeps_changing_after_a_panic_inside_an_update` |
| Panic hooks know whether a panic is contained | `…::the_panic_hook_sees_whether_a_panic_is_contained` |
| The terminal stays as the session set it after a contained panic | `rustnative-tui/tests/real_terminal.rs::a_contained_panic_leaves_the_terminal_raw` |
| Crash reports hold no text and no key of the tree, only its structure | `rustnative-core/tests/crash_capture.rs`; `crash::tests::a_recorded_view_keeps_its_structure_and_none_of_its_text` |
| A view is turned into data only when a report is written, never per render, and a report whose view cannot be read says it is missing | `rustnative-core/tests/crash_view.rs`; `crash::tests::a_view_that_cannot_be_read_now_is_missing`, `crash::tests::a_report_is_on_disk_before_its_tree_is_read` |
| Contained panics are marked and rate-limited; a task's panic that ends the run is reported as a crash; the directory keeps the newest 32, whatever the names of older reports | `rustnative-core/tests/crash_capture.rs`; `crash::tests::contained_panics_are_rate_limited_and_the_directory_is_bounded`, `crash::tests::pruning_keeps_new_reports_beside_older_named_ones` |
| A report is on disk before its dump is begun, and names only a whole one; on Windows a thread that holds the heap's lock or the loader's for a while costs a crash neither (one that never gives the heap's back costs it both), and a dump that is stuck holds a panic or a crash up for ten seconds at most | `crash::tests::a_report_is_on_disk_before_its_dump_and_names_only_a_whole_one`; `rustnative-windows` `crash::tests::a_thread_that_holds_a_lock_costs_a_crash_neither_report_nor_dump`, `crash::tests::a_dump_that_is_stuck_holds_up_no_panic_and_no_crash_for_good` |
| No crash directory outside the user's own, and none from an id that is not a plain name or is a Windows device name | `crash::tests::with_no_home_there_is_no_crash_directory`, `crash::tests::an_id_that_could_leave_its_base_is_refused` |

**Under `panic = "abort"`** nothing can be caught, so every panic ends the
process and every policy behaves as `Terminate`: boundaries do not show
their fallbacks, and `rustnative_core::panic::is_contained` is always false.
What still happens runs in the panic hook, before the abort: crash capture
writes its report (and, on Windows, the minidump), and the terminal
backend restores the terminal. Restoring other hosts' state (`TeardownPolicy`) needs the
backend's own code to run, which an abort does not allow.
`rustnative-host/tests/crash_abort.rs` builds a program that way and reads
the report of a panic on the main thread, on another, in a callback, and in
a task. CI builds `examples/reference-app` with `panic = "abort"` on Linux;
that it compiles and links is all this shows.

## Findings this milestone's suites made

- **Wrapping labels were measured at one line.** A column measured each
  child's height with no width, so a label that wraps got one line and was
  clipped. The column now measures each child at the width it will get
  (`layout::engine`); the layout conformance suite holds it.
- **Text measured in one font and drew in another** on Windows: the measurer
  used the window's default font. It now measures in the font the node is
  drawn in, at the person's text scale.
- **The text scale did not reach fonts** on Windows, and **high contrast did
  not reach colours**: both are now applied to every realized style, on the
  existing objects.
- **Keyboard traversal left focus cues hidden** on a mouse-activated window;
  Tab now shows them as the dialog manager does.
- **Scheduled work stalled in the host's modal loops** (its wake was handled
  only by the framework's own loop); the window procedure now handles it too.
- **A test harness's windows outlived their runtimes** within one thread; the
  harness now tears its windows down.

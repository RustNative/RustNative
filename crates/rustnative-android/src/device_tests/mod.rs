//! The device suite: tests that need a real activity, run on the device
//! through the host library's instrumentation
//! (`am instrument -w <package>/dev.rustnative.android.RnInstrumentation`;
//! `tools/android-device-test.sh`).
//!
//! Each test is an ordinary function run on the instrumentation thread;
//! its body runs on the main thread through [`harness::on_main`], and input
//! it injects through the instrumentation arrives the way a person's
//! does. Each reports its start and outcome as `am instrument -r` prints
//! them.

// A test states its expectations by panicking, as `#[test]`s do.
#![allow(clippy::expect_used, clippy::unwrap_used, reason = "tests assert by panicking")]

mod accessibility;
mod budget;
mod conformance;
mod documents;
mod graphics;
pub(crate) mod harness;
mod heap;
mod host_keys;
mod input;
mod made_anew;
mod pressed_rows;
mod read_only;
mod realization;
mod services;
mod styling;
mod surfaces;

pub(crate) use harness::activity_ready;

use crate::jni_host::{Arg, JavaRef, call};
pub(crate) use documents::write_document_in_this_process;
use harness::Instrumentation;

type Test = fn(&Instrumentation);

/// Every device test, by name.
const TESTS: &[(&str, Test)] = &[
    // First, while nothing has allowed notifications yet.
    (
        "surfaces::an_ongoing_activity_nobody_sees_is_not_called_shown",
        surfaces::an_ongoing_activity_nobody_sees_is_not_called_shown,
    ),
    ("input::back_hides_the_keyboard_and_only_a_tap_brings_it_again", input::back_hides_the_keyboard_and_only_a_tap_brings_it_again),
    ("input::a_tap_before_the_window_has_the_focus_shows_the_keyboard_then", input::a_tap_before_the_window_has_the_focus_shows_the_keyboard_then),
    ("input::a_keyboard_goes_when_nothing_is_left_to_type_in", input::a_keyboard_goes_when_nothing_is_left_to_type_in),
    ("input::a_keyboard_of_a_field_that_is_not_ours_stays", input::a_keyboard_of_a_field_that_is_not_ours_stays),
    ("input::a_keyboard_stays_for_what_is_typed_in_next", input::a_keyboard_stays_for_what_is_typed_in_next),
    ("input::a_keyboard_goes_with_the_target_it_came_for", input::a_keyboard_goes_with_the_target_it_came_for),
    (
        "input::the_safe_area_is_whole_again_once_the_keyboard_has_gone",
        input::the_safe_area_is_whole_again_once_the_keyboard_has_gone,
    ),
    ("input::a_keyboard_that_came_too_late_does_not_come", input::a_keyboard_that_came_too_late_does_not_come),
    ("input::a_focus_no_person_gave_shows_no_keyboard", input::a_focus_no_person_gave_shows_no_keyboard),
    ("input::a_focus_that_never_rests_leaves_the_looper_its_turns", input::a_focus_that_never_rests_leaves_the_looper_its_turns),
    ("input::a_target_a_render_gives_the_focus_is_typed_into", input::a_target_a_render_gives_the_focus_is_typed_into),
    ("input::an_editor_taken_away_in_a_word_says_so_once", input::an_editor_taken_away_in_a_word_says_so_once),
    ("input::a_tap_gives_a_custom_text_target_the_focus", input::a_tap_gives_a_custom_text_target_the_focus),
    ("input::the_centre_key_shows_the_keyboard_for_a_custom_text_target", input::the_centre_key_shows_the_keyboard_for_a_custom_text_target),
    ("input::a_new_activity_has_no_keyboard_of_the_last", input::a_new_activity_has_no_keyboard_of_the_last),
    (
        "realization::a_field_a_render_hides_hears_that_it_lost_the_focus",
        realization::a_field_a_render_hides_hears_that_it_lost_the_focus,
    ),
    (
        "read_only::a_read_only_field_takes_nothing_a_person_enters",
        read_only::a_read_only_field_takes_nothing_a_person_enters,
    ),
    (
        "read_only::a_composition_ends_when_its_field_turns_read_only",
        read_only::a_composition_ends_when_its_field_turns_read_only,
    ),
    (
        "read_only::a_field_that_may_be_edited_again_takes_text",
        read_only::a_field_that_may_be_edited_again_takes_text,
    ),
    (
        "read_only::a_read_only_password_is_shown_and_masked",
        read_only::a_read_only_password_is_shown_and_masked,
    ),
    (
        "read_only::a_read_only_field_brings_up_no_keyboard",
        read_only::a_read_only_field_brings_up_no_keyboard,
    ),
    (
        "read_only::a_number_left_half_typed_is_the_value_again",
        read_only::a_number_left_half_typed_is_the_value_again,
    ),
    (
        "read_only::a_read_only_control_is_not_offered_to_be_selected",
        read_only::a_read_only_control_is_not_offered_to_be_selected,
    ),
    (
        "read_only::a_read_only_control_opens_nothing_and_is_not_dragged",
        read_only::a_read_only_control_opens_nothing_and_is_not_dragged,
    ),
    (
        "read_only::a_select_with_nothing_selected_waits_for_the_person",
        read_only::a_select_with_nothing_selected_waits_for_the_person,
    ),
    (
        "read_only::a_read_only_row_leaves_nothing_on_the_rows_after_it",
        read_only::a_read_only_row_leaves_nothing_on_the_rows_after_it,
    ),
    (
        "input::text_for_a_view_that_is_gone_is_typed_nowhere",
        input::text_for_a_view_that_is_gone_is_typed_nowhere,
    ),
    (
        "input::composed_text_is_entered_once_when_focus_leaves_and_returns",
        input::composed_text_is_entered_once_when_focus_leaves_and_returns,
    ),
    ("realization::a_field_moved_during_a_composition_goes_on_with_it", realization::a_field_moved_during_a_composition_goes_on_with_it),
    ("realization::a_field_moved_out_of_sight_gives_the_focus_up", realization::a_field_moved_out_of_sight_gives_the_focus_up),
    ("realization::a_view_that_cannot_be_replaced_is_not_left_behind", realization::a_view_that_cannot_be_replaced_is_not_left_behind),
    ("pressed_rows::a_tap_not_answered_yet_is_none_on_the_next_row", pressed_rows::a_tap_not_answered_yet_is_none_on_the_next_row),
    ("pressed_rows::a_finger_down_as_its_row_goes_presses_no_row", pressed_rows::a_finger_down_as_its_row_goes_presses_no_row),
    ("pressed_rows::a_slider_dragged_as_its_row_goes_moves_no_other", pressed_rows::a_slider_dragged_as_its_row_goes_moves_no_other),
    ("pressed_rows::a_scroll_goes_on_when_what_it_began_on_goes", pressed_rows::a_scroll_goes_on_when_what_it_began_on_goes),
    ("pressed_rows::a_finger_down_as_its_row_goes_gives_no_row_the_focus", pressed_rows::a_finger_down_as_its_row_goes_gives_no_row_the_focus),
    ("pressed_rows::only_what_shows_something_is_handed_on", pressed_rows::only_what_shows_something_is_handed_on),
    ("graphics::a_row_whose_text_a_mapper_writes_is_handed_on_empty", graphics::a_row_whose_text_a_mapper_writes_is_handed_on_empty),
    ("services::a_connection_is_reused_only_under_the_pins_that_approved_it", services::a_connection_is_reused_only_under_the_pins_that_approved_it),
    ("services::an_updates_question_is_asked_again_when_it_was_lost", services::an_updates_question_is_asked_again_when_it_was_lost),
    ("services::an_update_that_ends_says_how", services::an_update_that_ends_says_how),
    ("services::the_window_still_in_front_counts", services::the_window_still_in_front_counts),
    (
        "realization::every_kind_is_its_platform_view_at_its_rectangle",
        realization::every_kind_is_its_platform_view_at_its_rectangle,
    ),
    (
        "services::a_server_without_the_pinned_certificate_is_sent_nothing",
        services::a_server_without_the_pinned_certificate_is_sent_nothing,
    ),
    (
        "services::a_renewed_certificate_and_the_backup_keys_are_answered_and_another_keys_is_sent_nothing",
        services::a_renewed_certificate_and_the_backup_keys_are_answered_and_another_keys_is_sent_nothing,
    ),
    (
        "services::an_updates_question_waits_for_an_activity_and_not_for_ever",
        services::an_updates_question_waits_for_an_activity_and_not_for_ever,
    ),
    ("realization::a_tap_reaches_update", realization::a_tap_reaches_update),
    (
        "realization::typing_reports_each_change_and_the_framework_never_echoes",
        realization::typing_reports_each_change_and_the_framework_never_echoes,
    ),
    (
        "realization::controls_report_and_stay_controlled",
        realization::controls_report_and_stay_controlled,
    ),
    ("realization::scrolling_renders_nothing", realization::scrolling_renders_nothing),
    (
        "realization::a_result_that_comes_during_a_pump_is_handed_over",
        realization::a_result_that_comes_during_a_pump_is_handed_over,
    ),
    (
        "realization::a_task_on_another_thread_wakes_the_main_looper",
        realization::a_task_on_another_thread_wakes_the_main_looper,
    ),
    (
        "realization::state_is_saved_while_a_person_works_and_no_touch_waits_for_the_disk",
        realization::state_is_saved_while_a_person_works_and_no_touch_waits_for_the_disk,
    ),
    (
        "realization::a_refused_save_is_made_again_after_a_longer_pause_and_no_touch",
        realization::a_refused_save_is_made_again_after_a_longer_pause_and_no_touch,
    ),
    (
        "realization::a_yielding_task_finishes_on_a_still_screen",
        realization::a_yielding_task_finishes_on_a_still_screen,
    ),
    (
        "realization::labels_measure_with_their_text_and_wrap",
        realization::labels_measure_with_their_text_and_wrap,
    ),
    (
        "realization::churn_returns_the_census_to_its_baseline",
        realization::churn_returns_the_census_to_its_baseline,
    ),
    (
        "realization::a_run_outside_an_activitys_start_gives_the_application_back",
        realization::a_run_outside_an_activitys_start_gives_the_application_back,
    ),
    (
        "realization::the_shared_guarantee_suites_hold_on_android",
        realization::the_shared_guarantee_suites_hold_on_android,
    ),
    (
        "budget::one_tap_visits_about_as_many_nodes_in_a_window_ten_times_larger",
        budget::one_tap_visits_about_as_many_nodes_in_a_window_ten_times_larger,
    ),
    (
        "budget::one_tap_on_a_styled_cell_visits_about_as_many_nodes_in_a_window_ten_times_larger",
        budget::one_tap_on_a_styled_cell_visits_about_as_many_nodes_in_a_window_ten_times_larger,
    ),
    (
        "budget::one_tap_that_inserts_or_removes_a_node_visits_about_as_many_in_a_window_ten_times_larger",
        budget::one_tap_that_inserts_or_removes_a_node_visits_about_as_many_in_a_window_ten_times_larger,
    ),
    (
        "budget::one_tap_in_a_list_ten_times_longer_visits_about_as_many_nodes",
        budget::one_tap_in_a_list_ten_times_longer_visits_about_as_many_nodes,
    ),
    (
        "budget::one_tap_in_a_list_whose_rows_declare_a_command_visits_about_as_many_nodes",
        budget::one_tap_in_a_list_whose_rows_declare_a_command_visits_about_as_many_nodes,
    ),
    (
        "styling::the_android_table_is_what_the_backend_applies",
        styling::the_android_table_is_what_the_backend_applies,
    ),
    (
        "styling::a_leafs_padding_insets_its_text_and_widens_it",
        styling::a_leafs_padding_insets_its_text_and_widens_it,
    ),
    (
        "styling::night_mode_reaches_the_environment_and_keeps_the_views",
        styling::night_mode_reaches_the_environment_and_keeps_the_views,
    ),
    ("styling::the_accent_is_of_the_scheme_that_is_shown", styling::the_accent_is_of_the_scheme_that_is_shown),
    (
        "styling::font_scale_reaches_the_environment_and_remeasures",
        styling::font_scale_reaches_the_environment_and_remeasures,
    ),
    (
        "styling::right_to_left_mirrors_with_the_same_views",
        styling::right_to_left_mirrors_with_the_same_views,
    ),
    (
        "styling::what_inherits_a_direction_turns_with_the_container_or_the_window_that_does",
        styling::what_inherits_a_direction_turns_with_the_container_or_the_window_that_does,
    ),
    (
        "styling::the_text_of_labels_and_links_begins_where_their_view_does",
        styling::the_text_of_labels_and_links_begins_where_their_view_does,
    ),
    (
        "styling::the_text_of_boxes_and_of_rows_begins_where_their_view_does",
        styling::the_text_of_boxes_and_of_rows_begins_where_their_view_does,
    ),
    (
        "styling::a_scrolled_row_that_turns_round_stays_as_far_from_its_start",
        styling::a_scrolled_row_that_turns_round_stays_as_far_from_its_start,
    ),
    (
        "styling::a_view_made_anew_lies_and_reads_as_in_a_fresh_window",
        styling::a_view_made_anew_lies_and_reads_as_in_a_fresh_window,
    ),
    (
        "made_anew::a_tree_lies_and_reads_the_same_whatever_was_shown_before",
        made_anew::a_tree_lies_and_reads_the_same_whatever_was_shown_before,
    ),
    (
        "made_anew::a_view_of_any_kind_made_anew_is_as_in_a_fresh_window",
        made_anew::a_view_of_any_kind_made_anew_is_as_in_a_fresh_window,
    ),
    (
        "styling::a_container_that_no_longer_scrolls_is_at_its_start",
        styling::a_container_that_no_longer_scrolls_is_at_its_start,
    ),
    ("styling::the_safe_area_is_the_windows_insets", styling::the_safe_area_is_the_windows_insets),
    ("accessibility::a_title_is_told_as_a_heading", accessibility::a_title_is_told_as_a_heading),
    (
        "accessibility::the_tree_carries_the_portable_model",
        accessibility::the_tree_carries_the_portable_model,
    ),
    ("accessibility::a_screen_reader_can_choose_what_is_selectable", accessibility::a_screen_reader_can_choose_what_is_selectable),
    ("accessibility::an_older_android_is_told_the_state_too", accessibility::an_older_android_is_told_the_state_too),
    ("accessibility::an_older_android_is_told_the_same_of_a_field", accessibility::an_older_android_is_told_the_same_of_a_field),
    (
        "accessibility::an_older_android_is_told_no_masked_text_with_a_state",
        accessibility::an_older_android_is_told_no_masked_text_with_a_state,
    ),
    (
        "accessibility::an_older_android_is_told_a_state_beside_the_text",
        accessibility::an_older_android_is_told_a_state_beside_the_text,
    ),
    ("accessibility::an_older_androids_nodes_hold_no_field", accessibility::an_older_androids_nodes_hold_no_field),
    (
        "accessibility::a_link_in_a_field_is_pressed_on_an_older_android",
        accessibility::a_link_in_a_field_is_pressed_on_an_older_android,
    ),
    (
        "accessibility::a_screen_readers_actions_reach_the_component",
        accessibility::a_screen_readers_actions_reach_the_component,
    ),
    (
        "accessibility::the_tree_is_served_to_a_running_talkback",
        accessibility::the_tree_is_served_to_a_running_talkback,
    ),
    (
        "graphics::a_transition_runs_across_frames_and_settles",
        graphics::a_transition_runs_across_frames_and_settles,
    ),
    (
        "graphics::a_transition_turned_back_at_once_does_not_run",
        graphics::a_transition_turned_back_at_once_does_not_run,
    ),
    (
        "graphics::a_hundred_thousand_rows_realize_a_screenful_and_recycle",
        graphics::a_hundred_thousand_rows_realize_a_screenful_and_recycle,
    ),
    (
        "graphics::rows_past_two_to_the_31_dp_are_where_they_are_scrolled_to",
        graphics::rows_past_two_to_the_31_dp_are_where_they_are_scrolled_to,
    ),
    (
        "graphics::a_scroll_made_after_a_step_of_the_origin_stays",
        graphics::a_scroll_made_after_a_step_of_the_origin_stays,
    ),
    (
        "graphics::a_finger_drags_a_list_on_past_a_step_of_its_origin",
        graphics::a_finger_drags_a_list_on_past_a_step_of_its_origin,
    ),
    (
        "graphics::the_focus_scrolls_to_a_row_no_coordinate_reaches",
        graphics::the_focus_scrolls_to_a_row_no_coordinate_reaches,
    ),
    (
        "graphics::the_focus_scrolls_to_a_far_row_of_a_list_that_runs_sideways",
        graphics::the_focus_scrolls_to_a_far_row_of_a_list_that_runs_sideways,
    ),
    (
        "graphics::the_focus_scrolls_to_a_far_row_in_a_list_that_is_itself_scrolled",
        graphics::the_focus_scrolls_to_a_far_row_in_a_list_that_is_itself_scrolled,
    ),
    (
        "graphics::the_focus_scrolls_to_a_far_row_among_rows_never_measured",
        graphics::the_focus_scrolls_to_a_far_row_among_rows_never_measured,
    ),
    (
        "graphics::a_far_field_that_is_typed_in_comes_back_in_a_list_that_is_itself_scrolled",
        graphics::a_far_field_that_is_typed_in_comes_back_in_a_list_that_is_itself_scrolled,
    ),
    (
        "graphics::a_screen_reader_comes_to_the_end_of_a_far_row_longer_than_its_list",
        graphics::a_screen_reader_comes_to_the_end_of_a_far_row_longer_than_its_list,
    ),
    (
        "graphics::a_far_field_comes_back_when_it_is_typed_in_or_asked_for",
        graphics::a_far_field_comes_back_when_it_is_typed_in_or_asked_for,
    ),
    (
        "graphics::rows_move_on_from_where_they_are_when_their_list_counts_from_elsewhere",
        graphics::rows_move_on_from_where_they_are_when_their_list_counts_from_elsewhere,
    ),
    (
        "graphics::a_sideways_list_from_right_to_left_starts_at_the_right",
        graphics::a_sideways_list_from_right_to_left_starts_at_the_right,
    ),
    ("graphics::a_canvas_draws_its_list", graphics::a_canvas_draws_its_list),
    (
        "graphics::a_native_surface_is_a_live_window_the_size_of_its_node",
        graphics::a_native_surface_is_a_live_window_the_size_of_its_node,
    ),
    ("graphics::nothing_is_told_after_the_end", graphics::nothing_is_told_after_the_end),
    ("graphics::a_page_ends_with_its_view", graphics::a_page_ends_with_its_view),
    ("graphics::a_page_whose_process_is_gone_comes_back", graphics::a_page_whose_process_is_gone_comes_back),
    ("graphics::web_content_loads_in_a_web_view", graphics::web_content_loads_in_a_web_view),
    ("input::a_key_reaches_the_application", input::a_key_reaches_the_application),
    ("input::a_shortcut_that_is_held_down_runs_once", input::a_shortcut_that_is_held_down_runs_once),
    ("input::enter_in_a_dialog_is_one_press_and_leaves_the_focus", input::enter_in_a_dialog_is_one_press_and_leaves_the_focus),
    ("input::the_first_enter_after_a_tap_destroys_nothing", input::the_first_enter_after_a_tap_destroys_nothing),
    ("input::a_held_enter_or_space_acts_once", input::a_held_enter_or_space_acts_once),
    ("input::a_list_open_over_a_dialog_has_the_keys", input::a_list_open_over_a_dialog_has_the_keys),
    (
        "input::system_back_is_the_back_command_while_it_is_enabled",
        input::system_back_is_the_back_command_while_it_is_enabled,
    ),
    (
        "input::a_controller_button_reaches_the_node_that_wants_it",
        input::a_controller_button_reaches_the_node_that_wants_it,
    ),
    (
        "input::an_input_method_composes_into_a_custom_text_target",
        input::an_input_method_composes_into_a_custom_text_target,
    ),
    (
        "services::every_system_service_is_there_on_any_thread",
        services::every_system_service_is_there_on_any_thread,
    ),
    ("services::the_clipboard_round_trips", services::the_clipboard_round_trips),
    ("services::a_url_nothing_opens_says_so", services::a_url_nothing_opens_says_so),
    ("services::a_url_the_policy_allows_reaches_what_opens_it", services::a_url_the_policy_allows_reaches_what_opens_it),
    (
        "services::a_notification_posts_on_its_channel_with_its_actions",
        services::a_notification_posts_on_its_channel_with_its_actions,
    ),
    (
        "services::permission_states_follow_the_system",
        services::permission_states_follow_the_system,
    ),
    ("services::only_a_refusal_refuses_a_permission", services::only_a_refusal_refuses_a_permission),
    ("services::a_request_made_out_of_sight_waits_for_the_person", services::a_request_made_out_of_sight_waits_for_the_person),
    ("services::a_request_outlives_an_activity_and_no_more", services::a_request_outlives_an_activity_and_no_more),
    (
        "services::a_keystore_that_fails_says_so_and_keeps_every_secret",
        services::a_keystore_that_fails_says_so_and_keeps_every_secret,
    ),
    (
        "services::an_older_keystore_that_finds_no_key_is_asked_whether_it_finds_any",
        services::an_older_keystore_that_finds_no_key_is_asked_whether_it_finds_any,
    ),
    (
        "services::secure_storage_round_trips_in_the_keystore",
        services::secure_storage_round_trips_in_the_keystore,
    ),
    (
        "services::an_update_is_refused_while_nobody_knows_who_installed_the_application",
        services::an_update_is_refused_while_nobody_knows_who_installed_the_application,
    ),
    (
        "services::http_honours_the_platform_policy_and_pins",
        services::http_honours_the_platform_policy_and_pins,
    ),
    (
        "services::the_client_keeps_the_conformance_suites_http_promises",
        services::the_client_keeps_the_conformance_suites_http_promises,
    ),
    ("services::stored_values_and_secrets_keep_the_conformance_suites_promises", services::stored_values_and_secrets_keep_the_conformance_suites_promises),
    ("services::a_document_keeps_the_conformance_suites_promises", services::a_document_keeps_the_conformance_suites_promises),
    ("services::scheduled_work_keeps_the_conformance_suites_promises", services::scheduled_work_keeps_the_conformance_suites_promises),
    ("services::notifications_keep_the_conformance_suites_promises", services::notifications_keep_the_conformance_suites_promises),
    ("services::a_share_keeps_the_conformance_suites_promises", services::a_share_keeps_the_conformance_suites_promises),
    ("services::the_clipboard_keeps_the_conformance_suites_promises", services::the_clipboard_keeps_the_conformance_suites_promises),
    ("services::an_order_is_sent_once", services::an_order_is_sent_once),
    ("services::icu_formats_collates_and_cases", services::icu_formats_collates_and_cases),
    ("services::images_decode_and_downscale", services::images_decode_and_downscale),
    ("services::a_photo_is_shown_as_it_was_held", services::a_photo_is_shown_as_it_was_held),
    ("services::a_small_photo_is_read_by_android_8_too", services::a_small_photo_is_read_by_android_8_too),
    (
        "services::a_large_picture_is_refused_before_its_codec_keeps_it",
        services::a_large_picture_is_refused_before_its_codec_keeps_it,
    ),
    ("services::a_print_job_becomes_a_pdf", services::a_print_job_becomes_a_pdf),
    ("services::a_print_job_leaves_nothing_out", services::a_print_job_leaves_nothing_out),
    (
        "services::a_print_job_waits_in_a_file_of_its_own",
        services::a_print_job_waits_in_a_file_of_its_own,
    ),
    (
        "services::state_persists_in_the_application_files",
        services::state_persists_in_the_application_files,
    ),
    (
        "services::push_and_billing_say_why_they_are_unavailable",
        services::push_and_billing_say_why_they_are_unavailable,
    ),
    (
        "services::a_dismissed_document_picker_answers_none",
        services::a_dismissed_document_picker_answers_none,
    ),
    (
        "surfaces::a_widget_keeps_what_the_application_sent",
        surfaces::a_widget_keeps_what_the_application_sent,
    ),
    (
        "surfaces::only_the_application_itself_can_tap_its_surfaces",
        surfaces::only_the_application_itself_can_tap_its_surfaces,
    ),
    ("surfaces::each_tap_has_a_pending_intent_of_its_own", surfaces::each_tap_has_a_pending_intent_of_its_own),
    ("surfaces::a_new_run_takes_a_notification_id_of_its_own", surfaces::a_new_run_takes_a_notification_id_of_its_own),
    ("surfaces::a_tile_keeps_its_state", surfaces::a_tile_keeps_its_state),
    (
        "surfaces::an_ongoing_activity_shows_until_it_ends",
        surfaces::an_ongoing_activity_shows_until_it_ends,
    ),
    (
        "surfaces::the_jump_list_becomes_launcher_shortcuts",
        surfaces::the_jump_list_becomes_launcher_shortcuts,
    ),
    (
        "surfaces::a_constrained_job_runs_through_job_scheduler",
        surfaces::a_constrained_job_runs_through_job_scheduler,
    ),
    ("surfaces::a_stopped_job_ends_before_it_runs_again", surfaces::a_stopped_job_ends_before_it_runs_again),
    ("surfaces::a_job_that_panics_is_tried_again", surfaces::a_job_that_panics_is_tried_again),
    ("surfaces::a_job_waits_no_longer_than_it_was_told", surfaces::a_job_waits_no_longer_than_it_was_told),
    (
        "surfaces::a_job_that_waits_for_nothing_waits_for_no_time_before_android_10",
        surfaces::a_job_that_waits_for_nothing_waits_for_no_time_before_android_10,
    ),
    (
        "conformance::a_node_s_cursor_is_its_view_s_pointer_icon",
        conformance::a_node_s_cursor_is_its_view_s_pointer_icon,
    ),
    (
        "conformance::mappers_extend_and_replace_what_the_backend_applies",
        conformance::mappers_extend_and_replace_what_the_backend_applies,
    ),
    (
        "conformance::a_panicking_handler_ends_the_application_not_the_process",
        conformance::a_panicking_handler_ends_the_application_not_the_process,
    ),
    ("conformance::a_run_that_fails_is_told_so_and_saves", conformance::a_run_that_fails_is_told_so_and_saves),
    (
        "conformance::the_inspector_reads_the_realized_views_over_its_socket",
        conformance::the_inspector_reads_the_realized_views_over_its_socket,
    ),
    ("realization::a_masked_field_shows_and_tells_no_text", realization::a_masked_field_shows_and_tells_no_text),
    ("realization::laying_out_the_same_tree_again_calls_no_view", realization::laying_out_the_same_tree_again_calls_no_view),
    ("realization::a_list_of_ten_thousand_items_is_handed_over", realization::a_list_of_ten_thousand_items_is_handed_over),
    ("input::tab_follows_the_tree_and_not_the_screen", input::tab_follows_the_tree_and_not_the_screen),
    (
        "input::tab_stops_at_the_current_row_and_all_can_be_pressed",
        input::tab_stops_at_the_current_row_and_all_can_be_pressed,
    ),
    (
        "input::a_button_that_goes_hands_the_focus_to_the_one_asked_for",
        input::a_button_that_goes_hands_the_focus_to_the_one_asked_for,
    ),
    (
        "input::a_tab_bar_is_one_stop_and_the_arrows_go_along_it",
        input::a_tab_bar_is_one_stop_and_the_arrows_go_along_it,
    ),
    (
        "input::a_tab_bar_keeps_its_focus_as_its_labels_change",
        input::a_tab_bar_keeps_its_focus_as_its_labels_change,
    ),
    (
        "input::a_disabled_tab_bar_takes_nothing_with_new_labels_too",
        input::a_disabled_tab_bar_takes_nothing_with_new_labels_too,
    ),
    ("input::a_disabled_control_takes_no_focus", input::a_disabled_control_takes_no_focus),
    ("input::a_sliders_thumb_is_where_its_value_is", input::a_sliders_thumb_is_where_its_value_is),
    ("graphics::a_media_file_is_ready_to_play_in_a_video_view", graphics::a_media_file_is_ready_to_play_in_a_video_view),
    ("graphics::a_camera_goes_with_its_preview", graphics::a_camera_goes_with_its_preview),
    ("graphics::nothing_moves_as_a_window_opens", graphics::nothing_moves_as_a_window_opens),
    (
        "graphics::nothing_moves_in_an_activity_android_opens",
        graphics::nothing_moves_in_an_activity_android_opens,
    ),
    ("graphics::an_allowed_camera_is_previewed", graphics::an_allowed_camera_is_previewed),
    ("services::a_share_opens_the_share_sheet", services::a_share_opens_the_share_sheet),
    ("heap::the_holder_of_a_view_is_named", heap::the_holder_of_a_view_is_named),
    ("heap::a_view_is_excused_for_one_holder_alone", heap::a_view_is_excused_for_one_holder_alone),
    ("conformance::a_hundred_mounts_leave_no_reference_and_no_view", conformance::a_hundred_mounts_leave_no_reference_and_no_view),
    ("conformance::a_second_window_is_an_activity_until_it_closes", conformance::a_second_window_is_an_activity_until_it_closes),
    ("conformance::a_window_has_the_density_of_its_own_display", conformance::a_window_has_the_density_of_its_own_display),
    ("conformance::a_window_asked_for_out_of_sight_opens_on_return", conformance::a_window_asked_for_out_of_sight_opens_on_return),
    ("conformance::a_window_opens_from_whichever_window_is_there", conformance::a_window_opens_from_whichever_window_is_there),
    ("surfaces::a_share_cannot_name_the_receivers_own_files", surfaces::a_share_cannot_name_the_receivers_own_files),
    ("surfaces::a_document_chosen_for_an_ended_run_arrives", surfaces::a_document_chosen_for_an_ended_run_arrives),
    ("surfaces::a_share_is_received_once", surfaces::a_share_is_received_once),
    ("surfaces::no_intent_ends_the_application", surfaces::no_intent_ends_the_application),
    (
        "surfaces::only_a_link_of_a_declared_scheme_arrives",
        surfaces::only_a_link_of_a_declared_scheme_arrives,
    ),
    ("surfaces::only_a_share_of_a_declared_type_arrives", surfaces::only_a_share_of_a_declared_type_arrives),
    ("surfaces::only_a_debuggable_build_is_inspected", surfaces::only_a_debuggable_build_is_inspected),
    ("realization::a_focused_field_outlives_the_container_it_leaves", realization::a_focused_field_outlives_the_container_it_leaves),
    ("realization::a_field_is_emptied_before_it_is_unmasked", realization::a_field_is_emptied_before_it_is_unmasked),
    ("graphics::a_surface_is_given_back_before_a_render_hides_it", graphics::a_surface_is_given_back_before_a_render_hides_it),
    ("graphics::a_surface_android_takes_is_released_while_rust_is_busy", graphics::a_surface_android_takes_is_released_while_rust_is_busy),
    ("graphics::a_row_is_handed_on_with_nothing_of_the_last_one", graphics::a_row_is_handed_on_with_nothing_of_the_last_one),
    ("accessibility::an_action_on_an_element_that_is_gone_reaches_nothing", accessibility::an_action_on_an_element_that_is_gone_reaches_nothing),
    ("accessibility::elements_keep_their_place_when_the_density_changes", accessibility::elements_keep_their_place_when_the_density_changes),
    ("accessibility::a_busy_live_region_waits_its_turn_and_then_leaves_no_timer", accessibility::a_busy_live_region_waits_its_turn_and_then_leaves_no_timer),
    ("accessibility::regions_that_appear_are_announced_with_what_is_in_them", accessibility::regions_that_appear_are_announced_with_what_is_in_them),
    ("input::a_keyboard_deletes_one_character_with_each_backspace", input::a_keyboard_deletes_one_character_with_each_backspace),
    ("input::a_press_commits_what_is_composed_before_it", input::a_press_commits_what_is_composed_before_it),
    ("input::a_keyboard_that_is_refused_a_place_starts_over_once", input::a_keyboard_that_is_refused_a_place_starts_over_once),
    ("input::an_input_method_follows_the_caret_as_its_view_moves", input::an_input_method_follows_the_caret_as_its_view_moves),
    ("input::back_is_taken_only_while_an_application_is_there", input::back_is_taken_only_while_an_application_is_there),
    ("conformance::a_refused_close_keeps_the_window_and_the_looper_running", conformance::a_refused_close_keeps_the_window_and_the_looper_running),
    ("conformance::an_activity_let_go_reaches_no_other_application", conformance::an_activity_let_go_reaches_no_other_application),
    ("services::redirects_are_followed_as_far_as_the_request_allows", services::redirects_are_followed_as_far_as_the_request_allows),
    ("host_keys::before_android_13_animations_follow_their_setting", host_keys::before_android_13_animations_follow_their_setting),
    ("host_keys::every_key_android_feeds_arrives_in_the_window", host_keys::every_key_android_feeds_arrives_in_the_window),
    ("documents::a_write_that_fails_half_way_leaves_the_old_document", documents::a_write_that_fails_half_way_leaves_the_old_document),
    ("documents::a_write_cut_off_with_its_process_is_finished_at_the_next_start", documents::a_write_cut_off_with_its_process_is_finished_at_the_next_start),
    ("documents::a_write_cut_off_without_a_grant_is_kept_until_there_is_one", documents::a_write_cut_off_without_a_grant_is_kept_until_there_is_one),
    ("documents::a_document_somebody_changed_after_a_cut_off_write_is_read_and_written", documents::a_document_somebody_changed_after_a_cut_off_write_is_read_and_written),
    ("documents::a_cut_off_write_nobody_may_read_does_not_stop_the_next", documents::a_cut_off_write_nobody_may_read_does_not_stop_the_next),
    ("services::a_slow_server_does_not_outlast_the_time_limit", services::a_slow_server_does_not_outlast_the_time_limit),
    // Last: crash capture, once on, stays on and slows every render.
    ("conformance::a_panic_in_a_callback_leaves_one_bounded_report", conformance::a_panic_in_a_callback_leaves_one_bounded_report),
];

fn report(instrumentation: &JavaRef, name: &str, status: i32, message: Option<&str>) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "reporting a test result is best effort: the instrumentation may already be finishing"
    )]
    let _ = call(
        instrumentation,
        "report",
        "(Ljava/lang/String;ILjava/lang/String;)V",
        &[Arg::Str(name), Arg::Int(status), Arg::OptStr(message)],
    );
}

/// Whether `filter` asks for the test `name`. It is words between commas: a
/// test runs when its name contains one of them, or there is none, and
/// contains none of those with a `-` before them. So a person's own phone is
/// spared the tests that touch what is theirs (docs/android.md, "Testing").
fn wanted(name: &str, filter: &str) -> bool {
    let words = || filter.split(',').map(str::trim).filter(|word| !word.is_empty());
    if words().filter_map(|word| word.strip_prefix('-')).any(|word| name.contains(word)) {
        return false;
    }
    let mut asked = words().filter(|word| !word.starts_with('-')).peekable();
    asked.peek().is_none() || asked.any(|word| name.contains(word))
}

/// Runs every test `filter` asks for ([`wanted`]; instrumentation thread).
pub(crate) fn run(instrumentation: &JavaRef, filter: &str) {
    let driver = Instrumentation(instrumentation.clone());
    for (name, test) in TESTS {
        if !wanted(name, filter) {
            continue;
        }
        report(instrumentation, name, 1, None);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&driver)));
        match outcome {
            Ok(()) => report(instrumentation, name, 0, None),
            Err(payload) if payload.is::<harness::Skipped>() => {
                let why = payload.downcast_ref::<harness::Skipped>().map(|skipped| &*skipped.0);
                report(instrumentation, name, -3, why);
            }
            Err(payload) => {
                let message = rustnative_core::scheduler::panic_message(payload.as_ref());
                rustnative_core::log::error(&format!("device test {name} failed: {message}"));
                report(instrumentation, name, -2, Some(&message));
            }
        }
        // Whatever a test left running goes before the next starts.
        harness::on_main(harness::stop_running);
        driver.wait_idle();
    }
}

//! The behavioural guarantees on the headless reference backend
//! (`docs/guarantees.md`); Windows runs the same suites in
//! `rustnative-windows`'s `native::guarantees_integration`.

use rustnative_conformance::host::HeadlessHost;
use rustnative_conformance::suites;

#[test]
fn typing_renders_only_the_owning_component() {
    suites::typing_renders_only_the_owning_component(&mut HeadlessHost);
}

#[test]
fn scrolling_renders_nothing() {
    suites::scrolling_renders_nothing(&mut HeadlessHost);
}

#[test]
fn one_message_is_one_render() {
    suites::one_message_is_one_render(&mut HeadlessHost);
}

#[test]
fn no_message_after_unmount() {
    suites::no_message_after_unmount(&mut HeadlessHost);
}

#[test]
fn mount_unmount_returns_to_baseline() {
    suites::mount_unmount_returns_to_baseline(&mut HeadlessHost);
}

// L4-F8: one suite per input category of the driver.

#[test]
fn tab_moves_focus_in_order() {
    suites::tab_moves_focus_in_order(&mut HeadlessHost);
}

#[test]
fn a_shortcut_reaches_its_command_before_the_focused_field() {
    suites::a_shortcut_reaches_its_command_before_the_focused_field(&mut HeadlessHost);
}

#[test]
fn a_resize_reaches_the_window_width() {
    suites::a_resize_reaches_the_window_width(&mut HeadlessHost);
}

#[test]
fn a_lifecycle_change_reaches_the_root() {
    suites::a_lifecycle_change_reaches_the_root(&mut HeadlessHost);
}

#[test]
fn a_close_request_reaches_the_root() {
    suites::a_close_request_reaches_the_root(&mut HeadlessHost);
}

#[test]
fn hovering_enters_the_node() {
    suites::hovering_enters_the_node(&mut HeadlessHost);
}

#[test]
fn a_drag_reports_its_movement() {
    suites::a_drag_reports_its_movement(&mut HeadlessHost);
}

#[test]
fn a_composition_commits_into_the_field() {
    suites::a_composition_commits_into_the_field(&mut HeadlessHost);
}

#[test]
fn composed_text_arrives_once() {
    suites::composed_text_arrives_once(&mut HeadlessHost);
}

#[test]
fn a_focus_move_commits_what_was_composed() {
    suites::a_focus_move_commits_what_was_composed(&mut HeadlessHost);
}

#[test]
fn a_paste_inserts_into_the_field() {
    suites::a_paste_inserts_into_the_field(&mut HeadlessHost);
}

#[test]
fn an_accessibility_invoke_reaches_the_node() {
    suites::an_accessibility_invoke_reaches_the_node(&mut HeadlessHost);
}

#[test]
fn a_task_that_wakes_itself_leaves_input_and_paint() {
    suites::a_task_that_wakes_itself_leaves_input_and_paint(&mut HeadlessHost);
}

#[test]
fn animation_frames_render_nothing() {
    suites::animation_frames_render_nothing(&mut HeadlessHost);
}

#[test]
fn reduced_motion_arrives_at_once() {
    suites::reduced_motion_arrives_at_once(&mut HeadlessHost);
}

#[test]
fn reduced_motion_ends_what_is_moving() {
    suites::reduced_motion_ends_what_is_moving(&mut HeadlessHost);
}

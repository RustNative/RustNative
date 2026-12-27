//! The behavioural guarantees on the headless reference backend
//! (`docs/guarantees.md`); Windows runs the same suites in
//! `rustnative-windows`'s `native::guarantees_integration`.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_conformance::host::HeadlessHost;
use rustnative_conformance::suites;
use rustnative_conformance::walk::{Step, Walk, steps};
use rustnative_core::{Component, LayoutDirection, Locale, Rect, Size, Window};
use rustnative_headless::{HeadlessApp, Query, QueryError};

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
fn tab_scrolls_the_focused_control_into_view() {
    suites::tab_scrolls_the_focused_control_into_view(&mut HeadlessHost);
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

type Lies = (&'static str, [Rect; 3], LayoutDirection);

/// Where each node of `walk` lies, what is seen of it and of its content, and
/// how it reads, in one window that shows its trees in turn.
fn walked(walk: &[Step]) -> Result<Vec<Vec<Lies>>, QueryError> {
    let shown = Rc::new(RefCell::new(walk[0].view.clone()));
    let own = Rc::clone(&shown);
    let window = Window::new("walk", Size::new(400, 700));
    let mut app = HeadlessApp::launch(window, move || Walk::new(Rc::clone(&own)));
    let mut seen = Vec::new();
    for step in walk {
        *shown.borrow_mut() = step.view.clone();
        app.application_mut().set_locale(Locale::new(step.locale));
        app.click(&Query::key("next"))?;
        let lies = |(key, _): &(&'static str, &'static str)| {
            let node = app.find(&Query::key(*key))?;
            Ok((*key, [node.window_rect, node.visible_rect, node.clip], node.direction))
        };
        seen.push(step.nodes.iter().map(lies).collect::<Result<_, _>>()?);
    }
    Ok(seen)
}

/// What a render changes is all it may leave another way than a window that
/// shows the last tree alone, as on Windows and GTK.
#[test]
fn a_tree_lies_and_reads_the_same_whatever_was_shown_before() -> Result<(), QueryError> {
    for seed in 0..40 {
        let walk = steps(seed, 8);
        for (at, (step, seen)) in walk.iter().zip(walked(&walk)?).enumerate() {
            let fresh = walked(std::slice::from_ref(step))?.remove(0);
            assert_eq!(seen, fresh, "seed {seed}, step {at}, in {}", step.locale);
        }
    }
    Ok(())
}

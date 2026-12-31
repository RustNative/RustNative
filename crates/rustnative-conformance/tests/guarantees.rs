//! The behavioural guarantees on the headless reference backend
//! (`docs/guarantees.md`); Windows runs the same suites in
//! `rustnative-windows`'s `native::guarantees_integration`.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use rustnative_conformance::host::{ConformanceHost, Driver, HeadlessHost};
use rustnative_conformance::suites;
use rustnative_conformance::walk::{Step, Walk, steps, turns};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, Axis, Component,
    Composition, Event, InputInterest, LayoutDirection, LayoutStyle, Locale, Node, Rect, Size,
    SizeMode, Window,
};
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
fn an_arrow_key_follows_what_its_component_did() {
    suites::an_arrow_key_follows_what_its_component_did(&mut HeadlessHost);
}

#[test]
fn arrows_stay_among_the_rows_in_view() {
    suites::arrows_stay_among_the_rows_in_view(&mut HeadlessHost);
}

#[test]
fn arrows_choose_among_radio_buttons() {
    suites::arrows_choose_among_radio_buttons(&mut HeadlessHost);
}

#[test]
fn arrows_go_along_tabs_and_tools() {
    suites::arrows_go_along_tabs_and_tools(&mut HeadlessHost);
}

#[test]
fn a_component_moves_the_focus_along_its_rows() {
    suites::a_component_moves_the_focus_along_its_rows(&mut HeadlessHost);
}

#[test]
fn enter_confirms_the_dialog() {
    suites::enter_confirms_the_dialog(&mut HeadlessHost);
}

#[test]
fn enter_confirms_what_destroys_at_its_button_alone() {
    suites::enter_confirms_what_destroys_at_its_button_alone(&mut HeadlessHost);
}

#[test]
fn an_open_list_takes_the_keys_before_its_dialog() {
    suites::an_open_list_takes_the_keys_before_its_dialog(&mut HeadlessHost);
}

#[test]
fn a_held_enter_or_space_acts_once() {
    suites::a_held_enter_or_space_acts_once(&mut HeadlessHost);
}

#[test]
fn a_key_that_is_held_down_says_so() {
    suites::a_key_that_is_held_down_says_so(&mut HeadlessHost);
}

#[test]
fn escape_closes_the_dialog_on_top() {
    suites::escape_closes_the_dialog_on_top(&mut HeadlessHost);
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
fn a_refused_close_keeps_the_window() {
    suites::a_refused_close_keeps_the_window(&mut HeadlessHost);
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
/// how it reads, in one window that shows its trees in turn and is scrolled in
/// between; or, of the one `alone`, in a window scrolled to where the other
/// must still be.
fn walked(walk: &[Step], alone: bool) -> Result<Vec<Vec<Lies>>, QueryError> {
    let shown = Rc::new(RefCell::new(walk[0].view.clone()));
    let own = Rc::clone(&shown);
    let window = Window::new("walk", Size::new(400, 700));
    let mut app = HeadlessApp::launch(window, move || Walk::new(Rc::clone(&own)));
    let mut seen = Vec::new();
    for step in walk {
        *shown.borrow_mut() = step.view.clone();
        app.application_mut().set_locale(Locale::new(step.locale));
        app.click(&Query::key("next"))?;
        if alone {
            scroll_to(&mut app, &step.kept)?;
        }
        let lies = |(key, _): &(&'static str, &'static str)| {
            let node = app.find(&Query::key(*key))?;
            Ok((*key, [node.window_rect, node.visible_rect, node.clip], node.direction))
        };
        seen.push(step.nodes.iter().map(lies).collect::<Result<_, _>>()?);
        scroll_to(&mut app, &step.scrolled)?;
    }
    Ok(seen)
}

/// Scrolls each container to as far from its start.
fn scroll_to(
    app: &mut HeadlessApp,
    places: &[(&'static str, Axis, u32)],
) -> Result<(), QueryError> {
    for (key, axis, to) in places {
        let query = Query::key(*key);
        let at = app.find(&query)?.scroll;
        let by = |at: u64| i32::try_from(i128::from(*to) - i128::from(at)).unwrap_or_default();
        let (dx, dy) = match axis {
            Axis::Horizontal => (by(at.x), 0),
            Axis::Vertical => (0, by(at.y)),
        };
        if (dx, dy) != (0, 0) {
            app.scroll_by(&query, dx, dy)?;
        }
    }
    Ok(())
}

/// What a render changes is all it may leave another way than a window that
/// shows the last tree alone, as on Windows and GTK.
#[test]
fn a_tree_lies_and_reads_the_same_whatever_was_shown_before() -> Result<(), QueryError> {
    for seed in 0..40 {
        leaves_nothing(&format!("seed {seed}"), &steps(seed, 8))?;
    }
    Ok(())
}

// Review of U20c, found on GTK.
#[test]
fn a_scrolled_row_that_turns_round_stays_as_far_from_its_start() -> Result<(), QueryError> {
    for (by, walk) in ["itself", "its container", "the window"].iter().zip(turns()) {
        leaves_nothing(by, &walk)?;
    }
    Ok(())
}

/// Each step of `walk` lies and reads in a window that showed the others
/// before as in one that did not.
fn leaves_nothing(name: &str, walk: &[Step]) -> Result<(), QueryError> {
    for (at, (step, seen)) in walk.iter().zip(walked(walk, false)?).enumerate() {
        let fresh = walked(std::slice::from_ref(step), true)?.remove(0);
        assert_eq!(seen, fresh, "{name}, step {at}, in {}", step.locale);
    }
    Ok(())
}

// Plan E1: core refuses input at a disabled or hidden node.

#[test]
fn a_disabled_or_hidden_node_takes_no_input() {
    suites::a_disabled_or_hidden_node_takes_no_input(&mut HeadlessHost);
}

#[test]
fn a_disabled_or_hidden_node_takes_no_accessibility_action() {
    suites::a_disabled_or_hidden_node_takes_no_accessibility_action(&mut HeadlessHost);
}

// What a read-only control is, for each kind of control with a value.

#[test]
fn a_read_only_control_takes_no_change() {
    suites::a_read_only_control_takes_no_change(&mut HeadlessHost);
}

#[test]
fn a_read_only_field_can_be_copied_from() {
    suites::a_read_only_field_can_be_copied_from(&mut HeadlessHost);
}

#[test]
fn assistive_technology_is_told_what_is_read_only() {
    suites::assistive_technology_is_told_what_is_read_only(&mut HeadlessHost);
}

/// An editor that takes every input a driver gives, usable and `off`.
struct Editors;

impl Component for Editors {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let editor = |key: &str| {
            let size = LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(40));
            let info = AccessibilityInfo::new(AccessibilityRole::TextInput)
                .focusable(true)
                .action(AccessibleActionKind::Expand);
            Node::label_with_layout(key, key, size)
                .with_input(InputInterest::new().pointer())
                .with_accessibility(info)
        };
        Node::column("root", [editor("on"), editor("off").disabled(true)])
    }
    fn update(&mut self, _: Event) {}
}

/// The reference driver gave a disabled node what no person can give it, and
/// said nothing: a suite that expects nothing there passed for no reason.
#[test]
fn the_reference_driver_refuses_what_no_person_could_do() {
    type Act = fn(&mut dyn Driver, &str);
    let acts: [(&str, Act); 4] = [
        ("hover", |driver, key| driver.hover(key).unwrap()),
        ("drag", |driver, key| driver.drag(key, 8, 8).unwrap()),
        ("input_method", |driver, key| driver.input_method(key, Composition::Started).unwrap()),
        ("accessibility_action", |driver, key| {
            driver.accessibility_action(key, AccessibleAction::Expand).unwrap();
        }),
    ];
    for (name, act) in acts {
        for key in ["on", "off"] {
            let window = Window::new("Editors", Size::new(200, 200));
            HeadlessHost.run(window, || Editors, &mut |driver| {
                let done = catch_unwind(AssertUnwindSafe(|| act(driver, key)));
                let refused = done.err().map(|why| *why.downcast::<String>().unwrap());
                match (key, refused) {
                    ("on", refused) => assert_eq!(refused, None, "{name}"),
                    (_, refused) => {
                        let why = refused.unwrap_or_default();
                        assert!(why.contains("it is disabled"), "{name} on a disabled one: {why}");
                    }
                }
            });
        }
    }
}

// L4.1: the trace of a whole session, here against itself.
#[test]
fn the_reference_session_leaves_the_same_trace() {
    suites::the_reference_session_leaves_the_same_trace(&mut HeadlessHost);
}

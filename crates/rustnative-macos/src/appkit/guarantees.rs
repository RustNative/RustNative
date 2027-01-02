//! The guarantees of every backend (`docs/guarantees.md`) on this one: the
//! shared suites from `rustnative-conformance`, run through the harness.
//!
//! Input enters as [`super::person`] says: events of the mouse and the
//! keyboard given to the window, where the system's own arrive. An input
//! method and the clipboard speak to the text as the system's do, through
//! `NSTextInputClient` and a pasteboard of the test's own; assistive
//! technology through the actions and attributes that the control offers. The menu
//! of a drop-down, which would open on the person's screen and run a loop of
//! its own there, is stopped as it is about to (`testing::menu_opens`), and
//! its item chosen as the menu itself chooses it.

use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSControl, NSEventType, NSPopUpButton, NSScrollView, NSStepper, NSTableView, NSTextField,
    NSTextView, NSView, NSWorkspace, NSWorkspaceDidWakeNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSArray, NSPoint, NSSize, NSString};
use rustnative_conformance::host::{ConformanceHost, Driver, Means, Offer, Unsupported};
use rustnative_core::{
    AccessibleAction, Application, Component, Composition, Control, KeyCode, KeyModifiers,
    Lifecycle, MotionPreference, NodeId, Rect, Size, TreeNode, Window, WindowId,
};

use super::controls::{HostObject, Part};
use super::testing::{Harness, on_main, pump_for};
use super::view::RnView;
use super::window::RnWindow;
use super::{focus, node_of, person};

pub(crate) struct Host(MainThreadMarker);

pub(crate) struct Mac<'a> {
    pub(crate) harness: &'a Harness,
}

/// Which other item than `selected` a person chooses.
fn another(selected: Option<usize>) -> usize {
    usize::from(selected == Some(0))
}

/// What assistive technology meets in `view`. The system's controls speak to
/// it by the names of their actions and attributes.
struct Element(Retained<super::accessibility::Any>);

impl Element {
    fn of(view: &NSView) -> Self {
        Self(super::accessibility::element_of(view))
    }

    /// Does `action`, if it is offered.
    fn act(&self, action: &str) -> bool {
        // SAFETY: each is a method of every accessible object.
        unsafe {
            let names: Retained<NSArray<NSString>> = msg_send![&self.0, accessibilityActionNames];
            let action = NSString::from_str(action);
            let offered = names.containsObject(&action);
            if offered {
                let () = msg_send![&self.0, accessibilityPerformAction: &*action];
            }
            offered
        }
    }

    fn may_set(&self, attribute: &str) -> bool {
        let attribute = NSString::from_str(attribute);
        // SAFETY: a method of every accessible object.
        unsafe { msg_send![&self.0, accessibilityIsAttributeSettable: &*attribute] }
    }

    /// Gives `attribute` another value, if it may be set.
    fn set(&self, attribute: &str, value: &AnyObject) {
        if self.may_set(attribute) {
            let attribute = NSString::from_str(attribute);
            // SAFETY: as above, and the value is of the attribute's own class.
            unsafe { msg_send![&self.0, accessibilitySetValue: value, forAttribute: &*attribute] }
        }
    }

    /// Whether anything that it offers changes it.
    fn changes(&self) -> bool {
        // SAFETY: a method of every accessible object.
        let names: Retained<NSArray<NSString>> =
            unsafe { msg_send![&self.0, accessibilityActionNames] };
        let acts = ["AXPress", "AXPick", "AXIncrement", "AXDecrement"];
        names.iter().any(|name| acts.contains(&name.to_string().as_str()))
            || self.may_set("AXValue")
            || self.may_set("AXSelectedRows")
    }
}

#[allow(clippy::cast_possible_truncation, reason = "a whole number of points, in a small window")]
fn whole(length: f64) -> i32 {
    length.round() as i32
}

impl Mac<'_> {
    fn window(&self) -> Retained<RnWindow> {
        self.harness.window(WindowId::PRIMARY).expect("the primary window")
    }

    fn id(&self, key: &str) -> NodeId {
        self.harness.node(WindowId::PRIMARY, key).unwrap_or_else(|| panic!("no `{key}`"))
    }

    /// The node `key` as the component rendered it last.
    fn node(&self, key: &str) -> TreeNode {
        let id = self.id(key);
        self.harness.with_registry(|registry| {
            registry.windows[&WindowId::PRIMARY].renderer.snapshot.get(id).expect("it").clone()
        })
    }

    fn object<R>(&self, key: &str, f: impl FnOnce(&HostObject) -> R) -> R {
        let found = self.harness.object(WindowId::PRIMARY, key, f);
        found.unwrap_or_else(|| panic!("nothing realizes `{key}`"))
    }

    /// The view of `key` that hears the mouse and the keyboard.
    fn speaker(&self, key: &str) -> Retained<NSView> {
        self.object(key, |object| object.part.speaker())
    }

    /// The arrows beside the number `key`.
    fn arrows(&self, key: &str) -> Retained<NSView> {
        self.object(key, |object| match &object.part {
            Part::Number { stepper, .. } => super::testing::kept::<NSView>(stepper),
            other => panic!("`{key}` is no number: {other:?}"),
        })
    }

    fn settle(&self) {
        self.harness.pump();
    }

    fn click_at(&self, view: &NSView, parts: [f64; 2]) {
        person::click(view, parts);
        self.settle();
    }

    /// Gives `key` the keyboard, a text with its caret at the end.
    fn caret_in(&self, key: &str) {
        let has = focus::Focus::of(&self.window()).and_then(|focus| node_of(&focus.view));
        if has != Some(self.id(key)) {
            self.window().makeFirstResponder(Some(&self.speaker(key)));
        }
        if let Some(text) = person::editor(&self.window()) {
            person::to_the_end(&text);
        }
        self.settle();
    }

    /// The text that is edited in `key`, whose keyboard it has.
    fn text_of(&self, key: &str) -> Option<Retained<NSTextView>> {
        self.caret_in(key);
        person::editor(&self.window())
    }

    fn strike(&self, keys: &[KeyCode]) {
        for key in keys {
            assert!(person::press(&self.window(), *key, KeyModifiers::default(), 0), "{key:?}");
            self.settle();
        }
    }

    fn by_keys(&self, key: &str) -> Result<(), Unsupported> {
        let control = self.node(key).control;
        self.caret_in(key);
        match control {
            None | Some(Control::MultilineText { .. }) => self.strike(&[KeyCode::Character('c')]),
            Some(Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. }) => {
                self.strike(&[KeyCode::Space]);
            }
            Some(Control::Slider { value, min, .. }) => {
                self.strike(&[if value > min { KeyCode::ArrowLeft } else { KeyCode::ArrowRight }]);
            }
            Some(Control::Spinner { value, min, .. }) => {
                self.strike(&[if value > min { KeyCode::ArrowDown } else { KeyCode::ArrowUp }]);
            }
            Some(Control::ListBox { selected, .. }) => {
                let up = another(selected) == 0 && selected.is_some();
                self.strike(&[if up { KeyCode::ArrowUp } else { KeyCode::ArrowDown }]);
            }
            Some(Control::Select { selected, .. }) => {
                self.chooses(key, another(selected), || self.strike(&[KeyCode::Space]));
            }
            Some(Control::DatePicker { .. }) => self.strike(&[KeyCode::ArrowUp]),
            _ => return Err(Unsupported),
        }
        Ok(())
    }

    /// Does `open`, which opens the menu of the drop-down `key`, and chooses
    /// the item at `index` if it opened.
    fn chooses(&self, key: &str, index: usize, open: impl FnOnce()) {
        let select = self.harness.native::<NSPopUpButton>(key);
        let menu = select.menu().expect("a menu");
        if super::testing::opens_a_menu(open) {
            menu.performActionForItemAtIndex(isize::try_from(index).expect("a small index"));
        }
        self.settle();
    }

    fn by_pointer(&self, key: &str) -> Result<(), Unsupported> {
        let view = self.speaker(key);
        match self.node(key).control {
            Some(Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. }) => {
                let left = if self.object(key, HostObject::is_rtl) { 0.95 } else { 0.05 };
                self.click_at(&view, [left, 0.5]);
            }
            Some(Control::Slider { value, min, .. }) => {
                self.click_at(&view, [if value > min { 0.1 } else { 0.9 }, 0.5]);
            }
            Some(Control::Spinner { value, min, .. }) => {
                self.click_at(&self.arrows(key), [0.5, if value > min { 0.75 } else { 0.25 }]);
            }
            Some(Control::ListBox { selected, .. }) => {
                let table = self.harness.native::<NSTableView>(key);
                let row = table.rectOfRow(isize::try_from(another(selected)).unwrap_or(0));
                let middle = NSPoint::new(
                    row.origin.x + row.size.width / 2.0,
                    row.origin.y + row.size.height / 2.0,
                );
                person::drag(&self.window(), &[table.convertPoint_toView(middle, None)]);
                self.settle();
            }
            Some(Control::Select { selected, .. }) => {
                self.chooses(key, another(selected), || person::click(&view, [0.5, 0.5]));
            }
            // The arrows at its end, which count what has the keyboard in it.
            // The system's own there take no click that was made by a
            // program, so they are pressed once the window let one through.
            Some(Control::DatePicker { .. }) => {
                self.caret_in(key);
                view.layoutSubtreeIfNeeded();
                let arrows = view.subviews().iter().find_map(|it| it.downcast::<NSStepper>().ok());
                let arrows = arrows.expect("the date's arrows");
                let window = self.window();
                let at = person::point_in(&arrows, [0.5, 0.75]);
                let press = person::mouse(&window, NSEventType::LeftMouseDown, at);
                if !window.seated(|seat| super::events::heard(seat, &press)) {
                    // SAFETY: nobody reads the sender.
                    unsafe { arrows.performClick(None) };
                }
                window.sendEvent(&person::mouse(&window, NSEventType::LeftMouseUp, at));
                self.settle();
            }
            _ => return Err(Unsupported),
        }
        Ok(())
    }

    /// Does what assistive technology has for `key`.
    fn by_assistance(&self, key: &str) -> Result<(), Unsupported> {
        let element = Element::of(&self.speaker(key));
        let count = |element: &Element, up: bool| {
            element.act(if up { "AXIncrement" } else { "AXDecrement" });
        };
        match self.node(key).control {
            None | Some(Control::MultilineText { .. }) => {
                element.set("AXValue", &NSString::from_str("another"));
            }
            Some(Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. }) => {
                element.act("AXPress");
            }
            Some(Control::Slider { value, min, .. }) => count(&element, value == min),
            Some(Control::Spinner { value, min, .. }) => {
                count(&Element::of(&self.arrows(key)), value == min);
            }
            Some(Control::ListBox { selected, .. }) => {
                // SAFETY: a list's rows, in an array.
                let rows: Retained<NSArray> = unsafe {
                    msg_send![
                        &element.0,
                        accessibilityAttributeValue: &*NSString::from_str("AXRows")
                    ]
                };
                let row = rows.objectAtIndex(another(selected));
                element.set("AXSelectedRows", &NSArray::from_retained_slice(&[row]));
            }
            Some(Control::Select { selected, .. }) => {
                self.chooses(key, another(selected), || {
                    element.act("AXPress");
                    // The system answers first, and presses it then.
                    pump_for(Duration::from_millis(100));
                });
            }
            Some(Control::DatePicker { .. }) => count(&element, true),
            _ => return Err(Unsupported),
        }
        self.settle();
        Ok(())
    }
}

impl Driver for Mac<'_> {
    fn click(&mut self, key: &str) {
        let view = self.object(key, HostObject::view);
        self.click_at(&view, [0.5, 0.5]);
    }

    fn type_text(&mut self, key: &str, text: &str) {
        // As the system hands a field what the keys typed.
        let field = self.text_of(key).expect("a text to type in");
        for character in text.chars() {
            person::types(&field, character);
            self.settle();
        }
    }

    fn scroll(&mut self, key: &str, dy: i32) {
        let scroll = self.harness.outer(key).downcast::<NSScrollView>().expect("it scrolls");
        let clip = scroll.contentView();
        let at = clip.bounds().origin;
        let to = NSPoint::new(at.x, at.y + f64::from(dy));
        let mut wanted = clip.bounds();
        wanted.origin = to;
        // As the scroller and the wheel have it: no further than the content.
        clip.scrollToPoint(clip.constrainBoundsRect(wanted).origin);
        scroll.reflectScrolledClipView(&clip);
        self.settle();
    }

    fn scroll_offset(&self, key: &str) -> i32 {
        let scroll = self.harness.outer(key).downcast::<NSScrollView>().expect("it scrolls");
        whole(scroll.contentView().bounds().origin.y)
    }

    fn advance(&mut self, duration: Duration) {
        pump_for(duration);
        self.settle();
    }

    fn set_motion(&mut self, motion: MotionPreference) -> Result<(), Unsupported> {
        self.harness.with_registry(|registry| {
            registry.set_motion_preference(motion);
            registry.with_application(|application| application.set_motion_preference(motion));
        });
        self.settle();
        Ok(())
    }

    fn top(&self, key: &str) -> Result<i32, Unsupported> {
        Ok(whole(self.harness.outer(key).frame().origin.y))
    }

    fn frame(&self, key: &str) -> Result<Rect, Unsupported> {
        let view = self.harness.outer(key);
        let around = super::parent_of(&view).ok_or(Unsupported)?;
        let root = self.window().contentView().ok_or(Unsupported)?;
        let frame = view.alignmentRectForFrame(view.frame());
        let frame = around.convertRect_toView(frame, Some(&root));
        Ok(Rect::new(
            whole(frame.origin.x),
            whole(frame.origin.y),
            whole(frame.size.width),
            whole(frame.size.height),
        ))
    }

    fn realized_objects(&self) -> usize {
        self.harness.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .map_or(0, |runtime| runtime.renderer.objects.iter().count())
        })
    }

    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let pressed = person::press(&self.window(), key, modifiers, 0);
        self.settle();
        if pressed { Ok(()) } else { Err(Unsupported) }
    }

    fn hold(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let pressed = person::press(&self.window(), key, modifiers, 3);
        self.settle();
        if pressed { Ok(()) } else { Err(Unsupported) }
    }

    fn focused(&self) -> Result<Option<String>, Unsupported> {
        let focus = focus::Focus::of(&self.window());
        Ok(focus.and_then(|focus| node_of(&focus.view)).and_then(NodeId::local_key))
    }

    fn resize(&mut self, size: Size) -> Result<(), Unsupported> {
        self.window().setContentSize(NSSize::new(f64::from(size.width), f64::from(size.height)));
        self.settle();
        Ok(())
    }

    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        // SAFETY: the framework's constants.
        let name = unsafe {
            match lifecycle {
                Lifecycle::Suspending => NSWorkspaceWillSleepNotification,
                Lifecycle::Resuming => NSWorkspaceDidWakeNotification,
                _ => return Err(Unsupported),
            }
        };
        // The centre is this process's own: nobody else hears of it.
        let workspace = NSWorkspace::sharedWorkspace();
        // SAFETY: the system sends it with the workspace, too.
        unsafe {
            workspace.notificationCenter().postNotificationName_object(name, Some(&workspace));
        }
        self.settle();
        Ok(())
    }

    fn request_close(&mut self) -> Result<bool, Unsupported> {
        self.window().performClose(None);
        self.settle();
        Ok(self.harness.window(WindowId::PRIMARY).is_none())
    }

    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        let window = self.window();
        let at = person::point_in(&self.harness.outer(key), [0.5, 0.5]);
        for at in [NSPoint::new(1.0, 1.0), at] {
            window.sendEvent(&person::mouse(&window, NSEventType::MouseMoved, at));
            self.settle();
        }
        Ok(())
    }

    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        let from = person::point_in(&self.harness.outer(key), [0.5, 0.5]);
        let by =
            |part: f64| NSPoint::new(from.x + f64::from(dx) * part, from.y - f64::from(dy) * part);
        person::drag(&self.window(), &[from, by(0.5), by(1.0)]);
        self.settle();
        Ok(())
    }

    fn compose(&mut self, key: &str, preedit: &str, commit: &str) -> Result<(), Unsupported> {
        let text = self.text_of(key).ok_or(Unsupported)?;
        let shown = person::compose(&text, preedit, commit);
        assert!(shown.contains(preedit), "the field composed: {shown:?}");
        self.settle();
        Ok(())
    }

    fn input_method(&mut self, key: &str, step: Composition) -> Result<(), Unsupported> {
        let view = self.harness.outer(key).downcast::<RnView>().map_err(|_| Unsupported)?;
        person::says(&view, &step);
        self.settle();
        Ok(())
    }

    fn paste(&mut self, key: &str, text: &str) -> Result<(), Unsupported> {
        person::paste(&*self.text_of(key).ok_or(Unsupported)?, text);
        self.settle();
        Ok(())
    }

    fn accessibility_action(
        &mut self,
        key: &str,
        action: AccessibleAction,
    ) -> Result<(), Unsupported> {
        if !matches!(action, AccessibleAction::Invoke) {
            return Err(Unsupported);
        }
        assert!(Element::of(&self.speaker(key)).act("AXPress"), "`{key}` can be pressed");
        self.settle();
        Ok(())
    }

    fn offer(&mut self, key: &str, input: Offer) -> Result<(), Unsupported> {
        let found = self.harness.object(WindowId::PRIMARY, key, |object| object.part.speaker());
        let Some(view) = found else { return Ok(()) };
        match input {
            Offer::Click => {
                // The action itself, past the control, which would refuse.
                if let Ok(control) = view.downcast::<NSControl>() {
                    let (action, target) = (control.action(), control.target());
                    // SAFETY: the control's own action, for its own target.
                    unsafe { control.sendAction_to(action, target.as_deref()) };
                }
            }
            Offer::Key(character) => {
                let window = self.window();
                if !(view.acceptsFirstResponder() && window.makeFirstResponder(Some(&view))) {
                    window.makeFirstResponder(None);
                }
                self.strike(&[KeyCode::Character(character)]);
            }
            Offer::Text(character) => {
                let field = view.downcast::<NSTextField>().expect("a field");
                let words = format!("{}{character}", field.stringValue());
                field.setStringValue(&NSString::from_str(&words));
                self.harness.says_it_was_typed_in(&field);
            }
            Offer::Invoke => {
                Element::of(&view).act("AXPress");
            }
        }
        self.settle();
        Ok(())
    }

    fn change(&mut self, key: &str, means: Means) -> Result<(), Unsupported> {
        let node = self.node(key);
        let editable = matches!(node.control, None | Some(Control::MultilineText { .. }));
        match means {
            Means::Keyboard => self.by_keys(key),
            Means::Pointer => self.by_pointer(key),
            Means::Assistive => self.by_assistance(key),
            Means::Paste if editable => self.paste(key, "c"),
            Means::InputMethod if editable => {
                // The system gives an input method no text that cannot be
                // edited.
                match self.text_of(key) {
                    Some(text) if text.isEditable() => self.compose(key, "k", "c"),
                    _ => Ok(()),
                }
            }
            Means::Paste | Means::InputMethod => Err(Unsupported),
        }
    }

    fn shown(&self, key: &str) -> Result<String, Unsupported> {
        Ok(self.object(key, |object| match &object.part {
            Part::Label(text) | Part::Field(text) | Part::Number { field: text, .. } => {
                text.stringValue().to_string()
            }
            Part::Text(_, text) => text.string().to_string(),
            Part::Check(check) => format!("{:?}", check.state()),
            Part::Toggle { switch, .. } => format!("{:?}", switch.state()),
            Part::Slider(slider) => slider.doubleValue().to_string(),
            Part::Select(select) => select.indexOfSelectedItem().to_string(),
            Part::List(_, table) => table.selectedRow().to_string(),
            Part::Date(date) => format!("{:?}", super::date::of(&date.dateValue())),
            other => panic!("`{key}` shows no value: {other:?}"),
        }))
    }

    fn copied(&mut self, key: &str) -> Result<String, Unsupported> {
        Ok(person::copied(&*self.text_of(key).ok_or(Unsupported)?))
    }

    fn told_read_only(&self, key: &str) -> Result<bool, Unsupported> {
        let mut views = vec![self.speaker(key)];
        if let Some(Control::Spinner { .. }) = self.node(key).control {
            views.push(self.arrows(key));
        }
        Ok(!views.iter().any(|view| Element::of(view).changes()))
    }
}

impl ConformanceHost for Host {
    fn name(&self) -> &'static str {
        "macos"
    }

    fn run<C, F>(&mut self, window: Window, root: F, script: &mut dyn FnMut(&mut dyn Driver))
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        let mut application = Application::new(root(), window);
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, self.0) };
        script(&mut Mac { harness: &harness });
    }
}

macro_rules! each {
    ($($suite:ident),* $(,)?) => {
        $(
            #[test]
            fn $suite() {
                on_main(|main| rustnative_conformance::suites::$suite(&mut Host(main)));
            }
        )*

        #[test]
        fn every_shared_suite_runs_here() {
            let mut here = vec![$(stringify!($suite)),*];
            let mut all = rustnative_conformance::suites::NAMES.to_vec();
            here.sort_unstable();
            all.sort_unstable();
            assert_eq!(here, all);
        }
    };
}

each! {
    typing_renders_only_the_owning_component,
    scrolling_renders_nothing,
    one_message_is_one_render,
    no_message_after_unmount,
    mount_unmount_returns_to_baseline,
    a_task_that_wakes_itself_leaves_input_and_paint,
    animation_frames_render_nothing,
    reduced_motion_arrives_at_once,
    reduced_motion_ends_what_is_moving,
    padding_margin_gap_and_height_place_the_nodes,
    tab_moves_focus_in_order,
    tab_scrolls_the_focused_control_into_view,
    arrows_choose_among_radio_buttons,
    an_arrow_key_follows_what_its_component_did,
    arrows_stay_among_the_rows_in_view,
    arrows_go_along_tabs_and_tools,
    a_component_moves_the_focus_along_its_rows,
    a_shortcut_reaches_its_command_before_the_focused_field,
    escape_closes_the_dialog_on_top,
    enter_confirms_the_dialog,
    enter_confirms_what_destroys_at_its_button_alone,
    an_open_list_takes_the_keys_before_its_dialog,
    a_held_enter_or_space_acts_once,
    a_key_that_is_held_down_says_so,
    a_resize_reaches_the_window_width,
    a_lifecycle_change_reaches_the_root,
    a_close_request_reaches_the_root,
    a_refused_close_keeps_the_window,
    hovering_enters_the_node,
    a_drag_reports_its_movement,
    a_composition_commits_into_the_field,
    composed_text_arrives_once,
    a_focus_move_commits_what_was_composed,
    a_paste_inserts_into_the_field,
    an_accessibility_invoke_reaches_the_node,
    a_disabled_or_hidden_node_takes_no_input,
    a_disabled_or_hidden_node_takes_no_accessibility_action,
    a_read_only_control_takes_no_change,
    a_read_only_field_can_be_copied_from,
    assistive_technology_is_told_what_is_read_only,
    the_reference_session_leaves_the_same_trace,
}

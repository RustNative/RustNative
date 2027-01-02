//! What a screen reader is told of a real window, and what it does there, by
//! the interface that it uses itself.

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{msg_send, sel};
use objc2_app_kit::{NSAccessibility as _, NSAccessibilityElement};
use objc2_core_foundation::CGPoint;
use objc2_foundation::NSArray;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, Application,
    ColumnStyle, Component, Event, LayoutStyle, Node, NodeId, Rect, Size, SizeMode, VirtualElement,
    Window, WindowId,
};

use super::reader::{self, Act};
use super::testing::{Harness, on_main};

type Log = Rc<RefCell<Vec<Event>>>;

/// A chart of two bars, buttons that the application draws, and controls.
struct Chart {
    log: Log,
    march: f32,
}

impl Component for Chart {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, march: 30.0 }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        let bar = |key: &str, name: &str, value: f32, x: i32| {
            let info = AccessibilityInfo::new(AccessibilityRole::Slider);
            let info = info.name(name).range(0.0, 100.0, value, 5.0);
            VirtualElement::new(key, info, Rect::new(x, 10, 40, 50))
        };
        let chart = AccessibilityInfo::new(AccessibilityRole::Canvas)
            .name("Sales")
            .element(bar("feb", "February", 20.0, 0))
            .element(bar("mar", "March", self.march, 50));
        let size = LayoutStyle::new().width(SizeMode::Fixed(120)).height(SizeMode::Fixed(60));
        let drawn = |key: &str, info: AccessibilityInfo| {
            Node::column_with_layout(key, [], size, ColumnStyle::new()).with_accessibility(info)
        };
        let go = AccessibilityInfo::new(AccessibilityRole::Button)
            .name("Go")
            .description("Starts it")
            .action(AccessibleActionKind::Invoke)
            .focusable(true);
        Node::column(
            "root",
            [
                drawn("chart", chart),
                drawn("go", go.clone()),
                drawn("stop", go.name("Stop")).disabled(true),
                drawn(
                    "title",
                    AccessibilityInfo::new(AccessibilityRole::Heading { level: 2 }).name("Year"),
                ),
                Node::button("more", "More"),
                Node::toggle("dark", "Dark", true),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::AccessibilityAction {
            element: Some(element),
            action: AccessibleAction::SetRangeValue(value),
            ..
        } = &event
            && *element == NodeId::from_key("mar")
        {
            self.march = value.get();
        }
        self.log.borrow_mut().push(event);
    }
}

fn chart(test: impl FnOnce(&Harness, &Log) + Send + 'static) {
    on_main(move |main| {
        let log = Log::default();
        let window = Window::new("Chart", Size::new(320, 480));
        let mut application = Application::new(Chart::new(Rc::clone(&log)), window);
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        test(&harness, &log);
    });
}

#[test]
fn nothing_is_done_to_what_is_drawn_under_a_dialog() {
    on_main(|main| {
        let log = Log::default();
        let window = Window::new("Chart", Size::new(320, 480));
        let mut application = Application::new(Chart::new(Rc::clone(&log)), window);
        let dialog = Window::new("Dialog", Size::new(150, 90));
        let over = Chart::new(Log::default());
        let dialog = application.open_window(over, dialog, Some(WindowId::PRIMARY));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let (go, chart) = (harness.outer("go"), harness.outer("chart"));
        // SAFETY: an element among the children of the one the framework made.
        let march: Retained<NSAccessibilityElement> = unsafe {
            let elements: Retained<NSArray> = msg_send![&chart, accessibilityChildren];
            Retained::cast_unchecked(elements.objectAtIndex(1))
        };
        let (press, more) = (sel!(accessibilityPerformPress), sel!(accessibilityPerformIncrement));
        let act = || {
            // SAFETY: methods that both have.
            let can = unsafe {
                (
                    go.isAccessibilitySelectorAllowed(press),
                    march.isAccessibilitySelectorAllowed(more),
                )
            };
            assert_eq!(
                (go.accessibilityPerformPress(), march.accessibilityPerformIncrement()),
                can
            );
            harness.pump();
            (
                can,
                log.take()
                    .iter()
                    .filter(|it| matches!(it, Event::AccessibilityAction { .. }))
                    .count(),
            )
        };
        assert_eq!(act(), ((false, false), 0));
        harness.window(dialog).expect("it is open").performClose(None);
        harness.pump();
        assert_eq!(act(), ((true, true), 2));
    });
}

fn acted(
    harness: &Harness,
    log: &Log,
    at: (&str, Option<&str>),
    wanted: &AccessibleAction,
) -> bool {
    let key = harness.node(WindowId::PRIMARY, at.0).expect("a node");
    let part = at.1.map(NodeId::from_key);
    log.take().iter().any(|event| {
        matches!(event, Event::AccessibilityAction { target, element, action }
            if *target == key && *element == part && action == wanted)
    })
}

#[test]
fn what_the_framework_draws_is_read_as_its_node_says() {
    chart(|_, _| {
        let seen = reader::windows();
        let sales = seen.named("Sales").expect("the chart");
        assert_eq!(sales.role, "AXGroup");
        let bars: Vec<_> =
            sales.inside.iter().map(|bar| (bar.name.as_str(), bar.role.as_str())).collect();
        assert_eq!(bars, [("February", "AXSlider"), ("March", "AXSlider")]);
        let march = seen.named("March").expect("a bar");
        assert_eq!((march.value.as_str(), march.settable), ("30", true));
        assert_eq!(march.actions, ["AXIncrement", "AXDecrement"]);

        let go = seen.named("Go").expect("the drawn button");
        assert_eq!((go.role.as_str(), go.help.as_str()), ("AXButton", "Starts it"));
        assert!(go.enabled && !go.settable);
        assert_eq!(go.actions, ["AXPress"]);
        let stop = seen.named("Stop").expect("the one that cannot be used");
        assert!(!stop.enabled && stop.actions.is_empty(), "{stop:?}");
        let year = seen.named("Year").expect("the heading");
        assert_eq!((year.role.as_str(), year.value.as_str()), ("AXHeading", "2"));

        let more = seen.named("More").expect("the system's button");
        assert_eq!(more.role, "AXButton");
        assert!(more.actions.iter().any(|action| action == "AXPress"), "{more:?}");
        let dark = seen.named("Dark").expect("the system's switch");
        let what = (dark.role.as_str(), dark.subrole.as_str(), dark.value.as_str());
        assert_eq!(what, ("AXCheckBox", "AXSwitch", "1"));
    });
}

#[test]
fn what_a_screen_reader_does_reaches_the_component() {
    chart(|harness, log| {
        assert!(reader::act("Go", &Act::Perform("AXPress")));
        harness.pump();
        assert!(acted(harness, log, ("go", None), &AccessibleAction::Invoke));
        assert!(reader::act("March", &Act::Perform("AXIncrement")));
        harness.pump();
        let to = |value| AccessibleAction::SetRangeValue(rustnative_core::Scalar::new(value));
        assert!(acted(harness, log, ("chart", Some("mar")), &to(35.0)));
        assert!(reader::act("March", &Act::SetNumber(60.0)));
        harness.pump();
        assert!(acted(harness, log, ("chart", Some("mar")), &to(60.0)));
        assert_eq!(reader::windows().named("March").expect("the bar").value, "60");
        reader::act("Stop", &Act::Perform("AXPress"));
        harness.pump();
        assert!(log.borrow().is_empty(), "it cannot be used: {:?}", log.borrow());
        assert!(reader::act("More", &Act::Perform("AXPress")));
        harness.pump();
        let clicked = |event: &Event| matches!(event, Event::Click { .. });
        assert!(log.take().iter().any(clicked));
    });
}

#[test]
fn virtual_elements_have_screen_frames_on_every_display() {
    chart(|harness, _| {
        let window = harness.window(WindowId::PRIMARY).expect("a window");
        for (x, y) in [(-30_000.0, -30_000.0), (-20_000.0, -31_000.0)] {
            window.setFrameOrigin(objc2_foundation::NSPoint::new(x, y));
            harness.pump();
            let seen = reader::windows();
            let (chart, march) = (seen.named("Sales").unwrap(), seen.named("March").unwrap());
            assert!((chart.frame.origin.x - x).abs() < 400.0, "{:?}", chart.frame);
            let (at, size) = (march.frame.origin, march.frame.size);
            let from = chart.frame.origin;
            assert_eq!((at.x - from.x, at.y - from.y), (50.0, 10.0));
            assert_eq!((size.width, size.height), (40.0, 50.0));
            let middle = CGPoint::new(at.x + 20.0, at.y + 25.0);
            assert_eq!(reader::name_at(&window, middle), "March");
        }
    });
}

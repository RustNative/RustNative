//! The portable accessibility model as a screen reader reads it: over
//! AT-SPI2, from another connection (Phase 4).

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, CheckedState, Component, Control, Event,
    Node, Size, Window,
};

use super::atspi_reader::{
    self, Accessible, Answer, RELATION_LABELLED_BY, Request, STATE_CHECKED, STATE_INDETERMINATE,
    STATE_REQUIRED,
};
use super::testing::{Harness, on_gtk};

type Log = Rc<RefCell<Vec<Event>>>;

struct Form {
    log: Log,
    volume: i64,
}

impl Component for Form {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, volume: 30 }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::column(
            "form",
            [
                Node::label("title", "Account").with_accessibility(AccessibilityInfo::new(
                    AccessibilityRole::Heading { level: 2 },
                )),
                Node::label("caption", "Email address"),
                Node::text_input("email", "").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput)
                        .labelled_by("caption")
                        .description("Where receipts go")
                        .required(true)
                        .automation_id("email-field")
                        .focusable(true),
                ),
                Node::control(
                    "remember",
                    Control::Checkbox { label: "Remember me".into(), checked: true },
                ),
                Node::control("volume", Control::Slider { value: self.volume, min: 0, max: 100 }),
                Node::column("stars", []).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Slider)
                        .name("Rating")
                        .range(0.0, 5.0, 3.0, 1.0)
                        .checked(CheckedState::Mixed)
                        .focusable(true),
                ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::ValueChanged { value, .. } = event {
            self.volume = value;
        }
        self.log.borrow_mut().push(event);
    }
}

fn dump(accessible: &Accessible, depth: usize, out: &mut String) {
    use std::fmt::Write as _;
    #[expect(clippy::let_underscore_must_use, reason = "formatting into a `String` cannot fail")]
    let _ = writeln!(
        out,
        "{}{} {:?} id={:?} desc={:?} states={:?} relations={:?}",
        "  ".repeat(depth),
        accessible.role,
        accessible.name,
        accessible.id,
        accessible.description,
        accessible.states,
        accessible.relations
    );
    for child in &accessible.children {
        dump(child, depth + 1, out);
    }
}

#[test]
fn a_form_reads_over_atspi_as_the_portable_model_describes_it() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let mut application =
            Application::new(Form::new(log.clone()), Window::new("A11y form", Size::new(360, 360)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = atspi_reader::window("A11y form");
        let mut text = String::new();
        dump(&window, 0, &mut text);
        eprintln!("{text}");

        let heading = window.named("Account").expect("the heading");
        assert_eq!(heading.role, "heading");
        let email = window
            .find(&|accessible| accessible.role == "text box" && accessible.name == "Email address")
            .expect("the field, named by its label");
        // The automation id is the widget's buildable id, which GTK reports
        // as `AccessibleId` from the versions that implement it (4.14's
        // answer is an empty stub: see `docs/linux/accessibility.md`).
        {
            use gtk::prelude::*;
            assert_eq!(harness.expect("email").buildable_id().as_deref(), Some("email-field"));
        }
        if !email.id.is_empty() {
            assert_eq!(email.id, "email-field");
        }
        assert_eq!(email.description, "Where receipts go");
        assert!(email.has_state(STATE_REQUIRED), "required");
        let caption = window
            .named("Email address")
            .filter(|accessible| accessible.role == "label")
            .map(|a| a.path.clone());
        assert!(
            email.relations.iter().any(|(kind, targets)| *kind == RELATION_LABELLED_BY
                && caption.as_ref().is_some_and(|c| targets.contains(c))),
            "labelled by the caption: {:?}",
            email.relations
        );
        let remember = window.named("Remember me").expect("the check box");
        assert_eq!(remember.role, "checkbox");
        assert!(remember.has_state(STATE_CHECKED));
        let stars = window.named("Rating").expect("the custom slider");
        assert_eq!(stars.role, "slider");
        assert!(stars.has_state(STATE_INDETERMINATE), "a mixed check state");
        let Answer::Value(value) =
            atspi_reader::ask(Request::Value { bus: stars.bus.clone(), path: stars.path.clone() })
        else {
            unreachable!()
        };
        assert_eq!(value, Some(3.0), "the custom range's value");

        // A screen reader setting the native slider's value reaches the
        // component as the person's change.
        let volume = window
            .find(&|accessible| accessible.role == "slider" && accessible.name != "Rating")
            .expect("the volume slider");
        let Answer::Done(set) = atspi_reader::ask(Request::SetValue {
            bus: volume.bus.clone(),
            path: volume.path.clone(),
            value: 70.0,
        }) else {
            unreachable!()
        };
        assert!(set, "the Value interface accepted the change");
        harness.pump();
        assert!(
            log.borrow().iter().any(|event| matches!(event, Event::ValueChanged { value: 70, .. })),
            "{:?}",
            log.borrow()
        );
    });
}

/// A chart with virtual bars, a custom button, and a live status line.
struct Chart {
    log: Log,
    clicks: u32,
}

impl Component for Chart {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, clicks: 0 }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        use rustnative_core::{
            AccessibleActionKind, LayoutStyle, LiveRegion, Rect, SizeMode, VirtualElement,
        };
        let bars =
            [("jan", "January", 10.0), ("feb", "February", 20.0)].into_iter().enumerate().fold(
                AccessibilityInfo::new(AccessibilityRole::Canvas).name("Sales"),
                |info, (index, (key, name, value))| {
                    let x = i32::try_from(index).unwrap_or(0) * 50;
                    info.element(VirtualElement::new(
                        key,
                        AccessibilityInfo::new(AccessibilityRole::Slider)
                            .name(name)
                            .range(0.0, 100.0, value, 1.0),
                        Rect::new(x, 0, 40, 60),
                    ))
                },
            );
        let fixed = LayoutStyle::new().width(SizeMode::Fixed(120)).height(SizeMode::Fixed(60));
        Node::column(
            "root",
            [
                Node::column_with_layout("chart", [], fixed, rustnative_core::ColumnStyle::new())
                    .with_accessibility(bars),
                Node::column("go", []).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Button)
                        .name("Go")
                        .action(AccessibleActionKind::Invoke)
                        .focusable(true),
                ),
                Node::label("status", format!("{} clicks", self.clicks)).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite),
                ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::AccessibilityAction { .. }) {
            self.clicks += 1;
        }
        self.log.borrow_mut().push(event);
    }
}

#[test]
fn virtual_elements_custom_actions_and_live_regions_reach_atspi() {
    on_gtk(|| {
        use rustnative_core::{AccessibleAction, NodeId};
        let log: Log = Rc::default();
        let mut application = Application::new(
            Chart::new(log.clone()),
            Window::new("A11y chart", Size::new(320, 240)),
        );
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = atspi_reader::window("A11y chart");
        let chart = window.named("Sales").expect("the chart");
        let names: Vec<&str> = chart.children.iter().map(|child| child.name.as_str()).collect();
        assert_eq!(names, ["January", "February"], "the bars are the chart's accessible children");
        assert!(chart.children.iter().all(|child| child.role == "slider"));

        // A screen reader moving a bar reaches the component, naming the bar.
        let february = &chart.children[1];
        let Answer::Done(set) = atspi_reader::ask(Request::SetValue {
            bus: february.bus.clone(),
            path: february.path.clone(),
            value: 25.0,
        }) else {
            unreachable!()
        };
        assert!(set);
        harness.pump();
        assert!(log.borrow().iter().any(|event| matches!(
            event,
            Event::AccessibilityAction { element: Some(element), action: AccessibleAction::SetRangeValue(value), .. }
                if *element == NodeId::from_key("feb") && (value.get() - 25.0).abs() < f32::EPSILON
        )), "{:?}", log.borrow());

        // Invoke on a custom control is AT-SPI's "activate" action; the
        // status line is a polite live region. The bar changed it just now,
        // which was announced at once, so what a press makes of it waits for
        // the interval to be over, and is announced then, once.
        let go = window.named("Go").expect("the custom button");
        let Answer::Actions(actions) =
            atspi_reader::ask(Request::Actions { bus: go.bus.clone(), path: go.path.clone() })
        else {
            unreachable!()
        };
        let index = actions
            .iter()
            .position(|name| name == "activate")
            .unwrap_or_else(|| panic!("an activate action among {actions:?}"));
        let waits = || {
            harness.with_registry(|registry| {
                registry.windows[&rustnative_core::WindowId::PRIMARY]
                    .renderer
                    .accessibility
                    .announcement_waits()
            })
        };
        assert!(!waits(), "a change at rest is announced at once");
        let mut presses = 0;
        let announcements = atspi_reader::listen("Announcement", || {
            // The first press, unless this machine took an interval over it:
            // then the interval begins again with what that press made.
            while !waits() {
                assert!(presses < 10, "no press had to wait for the interval");
                let Answer::Done(done) = atspi_reader::ask(Request::DoAction {
                    bus: go.bus.clone(),
                    path: go.path.clone(),
                    index: i32::try_from(index).unwrap_or(0),
                }) else {
                    unreachable!()
                };
                assert!(done, "the action ran");
                harness.pump();
                presses += 1;
            }
            super::testing::pump_until(
                "the last announcement",
                std::time::Duration::from_secs(10),
                || !waits(),
            );
        });
        assert!(log.borrow().iter().any(|event| matches!(
            event,
            Event::AccessibilityAction { target, element: None, action: AccessibleAction::Invoke } if *target == NodeId::from_key("go")
        )), "{:?}", log.borrow());
        assert_eq!(announcements.len(), presses, "each value once: {announcements:?}");
        let last = format!("{} clicks", presses + 1);
        assert!(
            announcements.last().is_some_and(|announcement| announcement.contains(&last)),
            "the value that waited is the last: {announcements:?}"
        );
    });
}

/// A status line that says how often its button was pressed.
struct Counter {
    pressed: u32,
}

impl Component for Counter {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { pressed: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::label("status", format!("{} presses", self.pressed)).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Status)
                        .live(rustnative_core::LiveRegion::Polite),
                ),
                Node::button("more", "More"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.pressed += 1;
        }
    }
}

// L3.7.4
#[test]
fn a_busy_live_region_is_announced_once_an_interval() {
    on_gtk(|| {
        const PRESSES: usize = 30;
        let mut application =
            Application::new(Counter::new(()), Window::new("Busy", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let waits = || {
            harness.with_registry(|registry| {
                registry.windows[&rustnative_core::WindowId::PRIMARY]
                    .renderer
                    .accessibility
                    .announcement_waits()
            })
        };
        // The reader connects to the bus before the first press.
        assert_eq!(atspi_reader::window("Busy").name, "Busy");
        let heard = atspi_reader::listen("Announcement", || {
            for _ in 0..PRESSES {
                harness.click("more");
                harness.pump();
            }
            super::testing::pump_until(
                "the last announcement",
                std::time::Duration::from_secs(10),
                || !waits(),
            );
        });
        assert!(
            heard.last().is_some_and(|text| text.contains("30 presses")),
            "the value it rests at is the last: {heard:?}"
        );
        // Presses as slow as two a second would still pass.
        assert!(heard.len() < PRESSES / 2, "{} announcements: {heard:?}", heard.len());
    });
}

/// Shows an alarm, an error and a toast at the first press, and another
/// toast at the second.
struct Notices {
    pressed: u32,
}

impl Component for Notices {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { pressed: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let live = |role, live| AccessibilityInfo::new(role).live(live);
        let mut shown = vec![Node::button("next", "Next")];
        if self.pressed > 0 {
            let text = if self.pressed == 1 { "Saved" } else { "Sent" };
            shown.extend([
                Node::row("toast", [Node::label("message", text)]).with_accessibility(live(
                    AccessibilityRole::Status,
                    rustnative_core::LiveRegion::Polite,
                )),
                Node::label("alarm", "Fire").with_accessibility(live(
                    AccessibilityRole::Alert,
                    rustnative_core::LiveRegion::Assertive,
                )),
                Node::label("error", "Too short").with_accessibility(live(
                    AccessibilityRole::Alert,
                    rustnative_core::LiveRegion::Assertive,
                )),
            ]);
        }
        Node::column("root", shown)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.pressed += 1;
        }
    }
}

// U36b review, L1, L2, L7
#[test]
fn regions_that_appear_are_announced_with_what_is_in_them() {
    on_gtk(|| {
        let mut application =
            Application::new(Notices::new(()), Window::new("Notices", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        assert_eq!(atspi_reader::window("Notices").name, "Notices");
        let heard = atspi_reader::listen("Announcement", || {
            for _ in 0..2 {
                harness.click("next");
                harness.pump();
            }
            super::testing::pump_until(
                "the last announcement",
                std::time::Duration::from_secs(10),
                || {
                    !harness.with_registry(|registry| {
                        registry.windows[&rustnative_core::WindowId::PRIMARY]
                            .renderer
                            .accessibility
                            .announcement_waits()
                    })
                },
            );
        });
        let texts = ["Fire", "Too short", "Saved", "Sent"];
        assert_eq!(heard.len(), texts.len(), "each once: {heard:?}");
        for (heard, text) in heard.iter().zip(texts) {
            assert!(heard.contains(text), "`{text}` in its place: {heard}");
        }
    });
}

#[test]
fn a_removed_node_leaves_the_accessible_tree() {
    struct Toggle {
        shown: bool,
    }
    impl Component for Toggle {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { shown: true }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            let mut children = vec![Node::button("hide", "Hide")];
            if self.shown {
                children.push(Node::label("note", "Transient note"));
            }
            Node::column("root", children)
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Click { .. }) {
                self.shown = false;
            }
        }
    }
    on_gtk(|| {
        let mut application =
            Application::new(Toggle::new(()), Window::new("A11y removal", Size::new(240, 120)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        assert!(atspi_reader::window("A11y removal").named("Transient note").is_some());
        harness.click("hide");
        assert!(atspi_reader::window("A11y removal").named("Transient note").is_none());
    });
}

/// Everything the model can say about a node and one virtual element, said
/// until it is clicked away.
struct Retracted {
    said: bool,
}

impl Component for Retracted {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { said: true }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        use rustnative_core::{Rect, VirtualElement};
        let role = AccessibilityRole::Slider;
        let said = |info: AccessibilityInfo| {
            // Its range stays: without one the box is another widget, which
            // was never told anything.
            let info = info.range(0.0, 5.0, 3.0, 1.0);
            if self.said {
                info.name("Said name")
                    .description("Said description")
                    .checked(CheckedState::Mixed)
                    .automation_id("said-id")
            } else {
                info
            }
        };
        let element =
            VirtualElement::new("part", said(AccessibilityInfo::new(role)), Rect::new(0, 0, 9, 9));
        Node::column(
            "root",
            [
                Node::button("hush", "Hush"),
                Node::column("box", [])
                    .with_accessibility(said(AccessibilityInfo::new(role)).element(element)),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.said = false;
        }
    }
}

// L6-F43
#[test]
fn what_a_node_no_longer_says_is_taken_back() {
    on_gtk(|| {
        use gtk::prelude::*;
        let mut application = Application::new(
            Retracted::new(()),
            Window::new("A11y retraction", Size::new(240, 120)),
        );
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let sliders = |window: &Accessible| {
            let outer = window.find(&|a| a.role == "slider").expect("the custom slider").clone();
            let inner = outer.children.first().expect("its virtual element").clone();
            [outer, inner]
        };
        for slider in sliders(&atspi_reader::window("A11y retraction")) {
            assert_eq!(slider.name, "Said name");
            assert_eq!(slider.description, "Said description");
            assert!(slider.has_state(STATE_INDETERMINATE));
        }
        harness.click("hush");
        for slider in sliders(&atspi_reader::window("A11y retraction")) {
            assert_eq!(slider.name, "", "the name is taken back");
            assert_eq!(slider.description, "", "the description is taken back");
            assert!(!slider.has_state(STATE_INDETERMINATE), "the check state is taken back");
        }
        assert_eq!(harness.expect("box").buildable_id(), None, "the automation id is taken back");
    });
}

/// A chart of so many virtual bars, whose values follow its clicks.
struct Bars {
    count: usize,
    clicks: u16,
}

impl Component for Bars {
    type Props = usize;
    type Message = ();
    fn new(count: usize) -> Self {
        Self { count, clicks: 0 }
    }
    fn props(&self) -> &usize {
        &self.count
    }
    fn set_props(&mut self, count: usize) {
        self.count = count;
    }
    fn view(&self) -> Node {
        use rustnative_core::{Rect, VirtualElement};
        let value = f32::from(self.clicks % 100);
        let chart = (0..self.count).fold(
            AccessibilityInfo::new(AccessibilityRole::Canvas).name("Bars"),
            |info, at| {
                let bar = AccessibilityInfo::new(AccessibilityRole::Slider)
                    .name("Bar")
                    .range(0.0, 100.0, value, 1.0);
                info.element(VirtualElement::new(format!("bar{at}"), bar, Rect::new(0, 0, 4, 4)))
            },
        );
        Node::column(
            "root",
            [Node::column("chart", []).with_accessibility(chart), Node::button("next", "Next")],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

// L3-F30: each virtual element was searched for among all of its node's.
#[test]
fn a_chart_of_ten_times_the_bars_visits_ten_times_the_elements() {
    use rustnative_core::perf;
    on_gtk(|| {
        let visits = [200, 2_000].map(|count| {
            let mut application =
                Application::new(Bars::new(count), Window::new("Bars", Size::new(320, 240)));
            // SAFETY: `application` outlives `harness`.
            let harness = unsafe { Harness::attach(&mut application) };
            let next = harness.expect_as::<gtk::Button>("next");
            let _earlier = perf::take_visits();
            gtk::prelude::ButtonExt::emit_clicked(&next);
            harness.pump();
            perf::take_visits()
        });
        assert!(visits[0] >= 200, "each bar is counted: {visits:?}");
        assert!(visits[1] <= 12 * visits[0], "{visits:?}");
    });
}

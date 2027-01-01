//! Fingers on the rows of a virtual list while a render gives their places to
//! other rows: what was pressed in one row never counts in another.

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleActionKind, Application, CalendarDate,
    ColumnStyle, Component, Control, DrawList, Event, ImageData, InputInterest, ItemExtent,
    LayoutStyle, Node, Overflow, Rect, Size, SizeMode, VirtualElement, VirtualListStyle,
    VirtualRange, Window,
};

use super::harness::{Harness, Instrumentation, java, keep, on_main, with_kept};
use crate::jni_host::{Arg, Class};

// `MotionEvent` actions.
const DOWN: i32 = 0;
const UP: i32 = 1;
const MOVE: i32 = 2;
const CANCEL: i32 = 3;

/// What each row has in it for a finger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Button,
    Link,
    Checkbox,
    Toggle,
    Radio,
    Slider,
    Stepper,
    Tabs,
    Items,
    /// A container that hears of taps and long presses.
    Gestures,
    /// A container that is typed in.
    TextTarget,
    Field,
    Notes,
    Select,
    Date,
    Pointer,
    Wheel,
    DropTarget,
    /// A container that a service can press.
    Invoked,
    /// A container with a part only a service knows.
    Element,
    Focusable,
    Scrolls,
    Label,
    Container,
    Canvas,
    Progress,
    Separator,
    Image,
}

const PARTS: [Part; 10] = [
    Part::Button,
    Part::Link,
    Part::Checkbox,
    Part::Toggle,
    Part::Radio,
    Part::Slider,
    Part::Stepper,
    Part::Tabs,
    Part::Items,
    Part::Gestures,
];

/// What else a person, or a service for one, can do something with.
const ANSWERS: [Part; 12] = [
    Part::TextTarget,
    Part::Field,
    Part::Notes,
    Part::Select,
    Part::Date,
    Part::Pointer,
    Part::Wheel,
    Part::DropTarget,
    Part::Invoked,
    Part::Element,
    Part::Focusable,
    Part::Scrolls,
];

/// What only shows something.
const SHOWS: [Part; 6] =
    [Part::Label, Part::Container, Part::Canvas, Part::Progress, Part::Separator, Part::Image];

/// Every part as a row of its own, and two in a row with a container around
/// them.
fn cases() -> impl Iterator<Item = (Part, bool)> {
    let within = [(Part::Button, true), (Part::Slider, true)];
    PARTS.into_iter().map(|part| (part, false)).chain(within)
}

impl Part {
    fn node(self, key: &str) -> Node {
        let fill = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(ROW));
        let control = |control| Node::control_with_layout(key, control, fill);
        let container = || Node::column_with_layout(key, [], fill, ColumnStyle::new());
        let group = || AccessibilityInfo::new(AccessibilityRole::Group).name("Row");
        let input = InputInterest::new();
        match self {
            Self::Button => Node::button_with_layout(key, "Delete", fill),
            Self::Link => control(Control::Link { text: "Delete".into() }),
            Self::Checkbox => control(Control::Checkbox { label: "Done".into(), checked: false }),
            Self::Toggle => control(Control::Toggle { label: "On".into(), on: false }),
            Self::Radio => control(Control::Radio { label: "One".into(), selected: false }),
            Self::Slider => control(Control::Slider { value: 10, min: 0, max: 100 }),
            Self::Stepper => control(Control::Spinner { value: 10, min: 0, max: 100 }),
            Self::Tabs => Node::tab_bar(key, ["One", "Two"], 0, fill),
            Self::Items => control(Control::ListBox {
                items: vec!["One".into(), "Two".into()],
                selected: None,
            }),
            Self::Gestures => container().with_input(input.gestures()),
            Self::TextTarget => container().with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).name("Row").focusable(true),
            ),
            Self::Field => Node::text_input_with_layout(key, "text", fill),
            Self::Notes => control(Control::MultilineText { value: "text".into() }),
            Self::Select => {
                control(Control::Select { options: vec!["One".into()], selected: None })
            }
            Self::Date => control(Control::DatePicker {
                date: CalendarDate::new(2026, 10, 6).expect("a date"),
            }),
            Self::Pointer => container().with_input(input.pointer()),
            Self::Wheel => container().with_input(input.wheel()),
            Self::DropTarget => container().with_input(input.drop_target()),
            Self::Invoked => {
                container().with_accessibility(group().action(AccessibleActionKind::Invoke))
            }
            Self::Element => container().with_accessibility(group().element(VirtualElement::new(
                "part",
                AccessibilityInfo::new(AccessibilityRole::Image).name("Part"),
                Rect::new(0, 0, 10, 10),
            ))),
            Self::Focusable => container().with_accessibility(group().focusable(true)),
            Self::Scrolls => {
                let style = ColumnStyle::new().overflow(Overflow::Scroll);
                Node::column_with_layout(key, [], fill, style)
            }
            Self::Label => Node::label_with_layout(key, "text", fill),
            Self::Container => container(),
            Self::Canvas => Node::canvas(key, DrawList::new(), fill),
            Self::Progress => control(Control::Progress { percent: Some(50) }),
            Self::Separator => control(Control::Separator),
            Self::Image => control(Control::Image {
                image: ImageData::rgba(1, 1, vec![1, 2, 3, 255], false).expect("an image"),
            }),
        }
    }

    /// Where to press it, as a share of its width.
    const fn share(self) -> f32 {
        match self {
            Self::Stepper | Self::Tabs => 0.95,
            _ => 0.5,
        }
    }
}

/// How high a row is, in dp.
const ROW: u32 = 80;

/// A list whose rows all give way to others at a click on `next`, only row 1 at
/// one on `one`, and all to bare labels at one on `bare`. Each row is named by the round it came in.
struct Pressed {
    part: Part,
    /// Whether the part is in a container, which is the row then.
    within: bool,
    range: VirtualRange,
    round: u32,
    /// Whether row 1 is a round ahead.
    one: bool,
    bare: bool,
    heard: Vec<String>,
}

impl Component for Pressed {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::of(Part::Button, false)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let rows = self.range.indices().map(|index| {
            let round = self.round + u32::from(self.one && index == 1);
            let fill = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(ROW));
            let key = format!("row-{round}-{index}");
            if self.bare {
                Node::label_with_layout(key, "Row", fill)
            } else {
                let part = self.part.node(&format!("part-{round}-{index}"));
                if self.within {
                    Node::column_with_layout(key, [part], fill, ColumnStyle::new())
                } else {
                    part
                }
            }
            .with_item_index(index)
        });
        let list = Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(1_000, ItemExtent::Fixed(ROW)).overscan(1),
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(400)),
            rows,
        );
        let buttons = ["next", "one", "bare", "clear"].map(|key| Node::button(key, key));
        let heard = Node::label("heard", self.heard.join("; "));
        Node::column("root", buttons.into_iter().chain([list, heard]))
    }
    fn update(&mut self, event: Event) {
        let (target, what) = match event {
            Event::VisibleRangeChanged { range, .. } => {
                self.range = range;
                return;
            }
            Event::Click { target } => (target, "click".to_owned()),
            Event::Toggled { target, on } => (target, format!("toggled {on}")),
            Event::ValueChanged { target, value } => (target, format!("value {value}")),
            Event::SelectionChanged { target, index } => (target, format!("selected {index:?}")),
            Event::TabSelected { target, index } => (target, format!("tab {index}")),
            // Nothing else here takes the focus from a finger.
            Event::FocusGained { target } if self.part == Part::TextTarget => {
                (target, "focus".to_owned())
            }
            Event::Gesture { target, gesture } => (target, format!("{gesture:?}")),
            _ => return,
        };
        match target.local_key().as_deref() {
            Some("next") => self.round += 1,
            Some("one") => self.one = true,
            Some("bare") => self.bare = true,
            Some("clear") => self.heard.clear(),
            key => self.heard.push(format!("{}: {what}", key.unwrap_or("?"))),
        }
    }
}

impl Pressed {
    const fn of(part: Part, within: bool) -> Self {
        let range = VirtualRange::EMPTY;
        Self { part, within, range, round: 0, one: false, bare: false, heard: Vec::new() }
    }

    /// Shows it, and keeps it.
    fn show((part, within): (Part, bool), instrumentation: &Instrumentation) {
        on_main(move || {
            let application = Application::new(
                Self::of(part, within),
                Window::new("Pressed", Size::new(360, 640)),
            );
            keep(Harness::launch(application));
        });
        rest(instrumentation);
    }
}

/// Lets run what Android and the backend have waiting. A list tells of a tap
/// only once it was seen pressed.
fn rest(instrumentation: &Instrumentation) {
    instrumentation.wait_idle();
    std::thread::sleep(std::time::Duration::from_millis(200));
    instrumentation.wait_idle();
    on_main(|| with_kept(Harness::settle));
}

/// Hands the window a finger, as Android does.
fn finger(harness: &Harness, action: i32, (x, y): (f32, f32)) {
    let root = harness.root().expect("the window has a root");
    java(
        Class::Probe,
        "finger",
        "(Landroid/view/View;IFF)V",
        &[Arg::Obj(&root), Arg::Int(action), Arg::Float(x), Arg::Float(y)],
    );
}

/// The place in the window to press row `index` of round `round` at.
fn place(harness: &Harness, part: Part, round: u32, index: usize) -> (f32, f32) {
    let view = harness.expect(&format!("part-{round}-{index}"));
    let args = [Arg::Obj(&view), Arg::Float(part.share())];
    let place = java(Class::Probe, "place", "(Landroid/view/View;F)[F", &args).floats();
    (place[0], place[1])
}

/// What the component heard since the last time, and whether anything in the
/// window still looks pressed.
fn heard() -> (String, bool) {
    on_main(|| {
        with_kept(|harness| {
            harness.settle();
            let heard = harness.text("heard").unwrap_or_default();
            harness.click("clear");
            let root = harness.root().expect("the window has a root");
            let args = [Arg::Obj(&root)];
            let pressed = java(Class::Probe, "looksPressed", "(Landroid/view/View;)Z", &args);
            (heard, pressed.bool())
        })
    })
}

/// Taps row 1, which is of round `round`, and tells what is wrong with what
/// was heard of it.
fn tap_counts(instrumentation: &Instrumentation, part: Part, round: u32) -> Option<String> {
    on_main(move || {
        with_kept(|harness| {
            let at = place(harness, part, round, 1);
            finger(harness, DOWN, at);
            finger(harness, UP, at);
        });
    });
    rest(instrumentation);
    let (heard, _) = heard();
    let right = heard.matches("part-").count() == 1 && heard.contains(&format!("part-{round}-1:"));
    (!right).then(|| format!("{part:?}: a tap on row 1 of round {round} was heard as [{heard}]"))
}

// Found by reading: Android answers a tap in a message of its own, after the
// finger has left. A render in between had given the view to another row, and
// that one was pressed.
pub(super) fn a_tap_not_answered_yet_is_none_on_the_next_row(instrumentation: &Instrumentation) {
    let mut wrong = Vec::new();
    for (part, within) in cases() {
        Pressed::show((part, within), instrumentation);
        wrong.extend(tap_counts(instrumentation, part, 0));
        on_main(move || {
            with_kept(|harness| {
                let at = place(harness, part, 0, 1);
                finger(harness, DOWN, at);
                finger(harness, UP, at);
                harness.click("next");
                harness.settle();
            });
        });
        rest(instrumentation);
        let (heard, pressed) = heard();
        if heard.contains("part-1-") {
            wrong.push(format!(
                "{part:?}, {within}: a tap on a row that is gone was heard as [{heard}]"
            ));
        }
        if pressed {
            wrong.push(format!(
                "{part:?}, {within}: looks pressed after a tap on a row that is gone"
            ));
        }
        wrong.extend(tap_counts(instrumentation, part, 1));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// Found by reading, like the one above: for as long as the finger rests.
pub(super) fn a_finger_down_as_its_row_goes_presses_no_row(instrumentation: &Instrumentation) {
    let mut wrong = Vec::new();
    for (part, within) in cases() {
        // Let go at once, and after longer than a long press takes: that for
        // one that is pressed, one that is dragged, and one that hears of it.
        let held = [Part::Button, Part::Slider, Part::Gestures].contains(&part) && !within;
        for long in [false, true].into_iter().take(1 + usize::from(held)) {
            Pressed::show((part, within), instrumentation);
            on_main(move || {
                with_kept(|harness| finger(harness, DOWN, place(harness, part, 0, 1)));
            });
            // Past the time Android waits before it shows a press in a list.
            rest(instrumentation);
            on_main(|| with_kept(|harness| harness.click("next")));
            rest(instrumentation);
            if long {
                std::thread::sleep(std::time::Duration::from_millis(900));
                rest(instrumentation);
            }
            on_main(move || {
                with_kept(|harness| finger(harness, UP, place(harness, part, 1, 1)));
            });
            rest(instrumentation);
            let (heard, pressed) = heard();
            if !heard.is_empty() {
                wrong.push(format!(
                    "{part:?}, {within}, long {long}: nobody was tapped, heard [{heard}]"
                ));
            }
            if pressed {
                wrong.push(format!("{part:?}, {within}, long {long}: looks pressed"));
            }
            wrong.extend(tap_counts(instrumentation, part, 1));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// The finger that drags a slider drags no other row's.
pub(super) fn a_slider_dragged_as_its_row_goes_moves_no_other(instrumentation: &Instrumentation) {
    let part = Part::Slider;
    Pressed::show((part, false), instrumentation);
    on_main(move || {
        with_kept(|harness| {
            let (x, y) = place(harness, part, 0, 1);
            finger(harness, DOWN, (x, y));
            for step in [0.1, 0.2] {
                finger(harness, MOVE, (x * (1.0 + step), y));
            }
            harness.settle();
            let heard = harness.text("heard").unwrap_or_default();
            assert!(heard.contains("part-0-1: value"), "the slider is dragged: [{heard}]");
            harness.click("clear");
            harness.click("next");
            harness.settle();
            for step in [0.3, 0.4] {
                finger(harness, MOVE, (x * (1.0 + step), y));
            }
            finger(harness, UP, (x * 1.4, y));
        });
    });
    rest(instrumentation);
    let (heard, pressed) = heard();
    assert_eq!(heard, "", "the finger of a slider that is gone moved another");
    assert!(!pressed, "a slider looks pressed");
    assert_eq!(tap_counts(instrumentation, part, 1), None);
}

// The finger that scrolls a list often went down on something in a row, which
// goes as the list scrolls, or sooner.
pub(super) fn a_scroll_goes_on_when_what_it_began_on_goes(instrumentation: &Instrumentation) {
    /// How far the finger goes with each step, in dp.
    const STEP: i32 = 30;
    let mut wrong = Vec::new();
    for (part, within) in cases() {
        // Before the list takes the finger over, as it does, and later; and
        // with the row itself handed on to another, or gone with it.
        // All of it for one that is pressed, one that is dragged and one that
        // hears of it; once the list has the finger, every view was told the
        // same, and the first case is the one where the kinds differ.
        let changes = [(0, "next"), (1, "next"), (3, "next"), (0, "bare"), (3, "bare")];
        let all = [Part::Button, Part::Slider, Part::Gestures].contains(&part) && !within;
        for (at_step, change) in changes.into_iter().take(if all { 5 } else { 1 }) {
            Pressed::show((part, within), instrumentation);
            let told = on_main(move || {
                with_kept(|harness| {
                    let list = harness.expect("list");
                    let stands = || {
                        let args = [Arg::Obj(&list)];
                        java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &args).ints()
                            [1]
                    };
                    let (x, y) = place(harness, part, 0, 3);
                    let step = crate::units::to_px(STEP, harness.density());
                    finger(harness, DOWN, (x, y));
                    let mut stood = Vec::new();
                    for moved in 1..=8 {
                        if moved - 1 == at_step {
                            harness.click(change);
                            harness.settle();
                        }
                        #[allow(clippy::cast_precision_loss, reason = "a few hundred pixels")]
                        finger(harness, MOVE, (x, y - (moved * step) as f32));
                        harness.settle();
                        stood.push(stands());
                    }
                    finger(harness, CANCEL, (x, y));
                    let late = stood.windows(2).skip(1).all(|two| two[1] - two[0] == step);
                    (!late).then(|| format!("of {step} a step, it stood at {stood:?}"))
                })
            });
            rest(instrumentation);
            let (heard, pressed) = heard();
            let here = format!("{part:?}, {within}, `{change}` before move {}", at_step + 1);
            wrong.extend(told.map(|told| format!("{here}: {told}")));
            // A container that hears of gestures hears of the pan while it is
            // there; no other row does.
            if !heard.is_empty() && (part != Part::Gestures || heard.contains("part-1-")) {
                wrong.push(format!("{here}: heard [{heard}]"));
            }
            if pressed {
                wrong.push(format!("{here}: looks pressed"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// Found in review: a row that is itself a container can be pressed too. The
// tap of a finger on one that is typed in gave another row the focus.
pub(super) fn a_finger_down_as_its_row_goes_gives_no_row_the_focus(
    instrumentation: &Instrumentation,
) {
    let _touch = instrumentation.touch_mode(true);
    let part = Part::TextTarget;
    Pressed::show((part, false), instrumentation);
    on_main(move || {
        with_kept(|harness| {
            let at = place(harness, part, 0, 1);
            finger(harness, DOWN, at);
            // In its place: one that is elsewhere takes no tap from a finger
            // that seems to have moved.
            harness.click("one");
            harness.settle();
            finger(harness, UP, at);
        });
    });
    rest(instrumentation);
    assert_eq!(heard(), (String::new(), false), "nobody was tapped");
    // It does by a tap of its own.
    assert_eq!(tap_counts(instrumentation, part, 1), None);
    super::input::no_keyboard(instrumentation, "at the end");
}

// A service names a view by its number, and a drag or a menu that is open
// holds on to one: no number of what can be pressed may find another row.
pub(super) fn only_what_shows_something_is_handed_on(instrumentation: &Instrumentation) {
    let handed_on = |part: Part| {
        Pressed::show((part, false), instrumentation);
        on_main(move || {
            with_kept(|harness| {
                let views = |round: u32| -> Vec<i32> {
                    (0..5)
                        .map(|index| harness.expect(&format!("part-{round}-{index}")))
                        .map(|view| {
                            let args = [Arg::Obj(&view)];
                            java(Class::Probe, "identity", "(Landroid/view/View;)I", &args).int()
                        })
                        .collect()
                };
                let before = views(0);
                harness.click("next");
                views(1).iter().any(|view| before.contains(view))
            })
        })
    };
    let wrongly: Vec<Part> =
        PARTS.into_iter().chain(ANSWERS).filter(|part| handed_on(*part)).collect();
    let anew: Vec<Part> = SHOWS.into_iter().filter(|part| !handed_on(*part)).collect();
    assert!(wrongly.is_empty(), "can be pressed, and is handed on: {wrongly:?}");
    assert!(anew.is_empty(), "only shows something, and is made anew: {anew:?}");
}

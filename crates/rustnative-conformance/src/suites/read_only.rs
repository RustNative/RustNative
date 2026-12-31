//! What every host does with a read-only control
//! ([`AccessibilityInfo::read_only`]), for each kind of control that has a
//! value ([`Kind`]):
//!
//! - it is reached with the keyboard, and its text can be selected and
//!   copied;
//! - nothing a person does changes it, with the keyboard, the pointer, the
//!   clipboard, an input method or assistive technology: what it shows stays,
//!   and the application hears of no change;
//! - assistive technology is told that it is read-only;
//! - the application itself still changes it.
//!
//! Each kind is shown twice ([`Twins`]): `open`, which a person may change,
//! and `held`, which is read-only. Whatever a suite tries on `held` it tried
//! on `open` first, where it has to work: a driver that does nothing, or not
//! what a person does, fails there. Then the two change places while they are
//! shown, as with an "Edit" and a "Save" button, and it is tried again.
//!
//! A driver tries every means a kind has ([`Kind::means`], and assistive
//! technology for all). One it cannot do is declared in [`gaps::MEANS`].

use std::fmt::Debug;

use rustnative_core::{
    AccessibilityInfo, CalendarDate, Component, ComponentContext, Composition, Control, Event,
    KeyCode, KeyModifiers, Node, Size, Window,
};

use super::{Probe, is, run};
use crate::gaps;
use crate::host::{ConformanceHost, Driver, Means, Unsupported};

/// A kind of control with a value a person changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// [`Node::text_input`].
    Text,
    /// [`Node::masked`].
    Masked,
    /// [`Control::MultilineText`].
    Multiline,
    /// [`Control::Spinner`].
    Number,
    /// [`Control::Checkbox`].
    Checkbox,
    /// [`Control::Radio`].
    Radio,
    /// [`Control::Toggle`].
    Toggle,
    /// [`Control::Slider`].
    Slider,
    /// [`Control::Select`].
    Select,
    /// [`Control::ListBox`].
    ListBox,
    /// [`Control::DatePicker`].
    Date,
}

/// What a control of a [`Kind`] holds.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Value {
    /// A text.
    Text(String),
    /// Whether it is on.
    On(bool),
    /// A number, from 0 to 10.
    Number(i64),
    /// Which of the three items is chosen.
    Choice(Option<usize>),
    /// A date.
    Date(CalendarDate),
}

const ITEMS: [&str; 3] = ["Red", "Green", "Blue"];

impl Kind {
    /// Every kind.
    pub const ALL: [Self; 11] = [
        Self::Text,
        Self::Masked,
        Self::Multiline,
        Self::Number,
        Self::Checkbox,
        Self::Radio,
        Self::Toggle,
        Self::Slider,
        Self::Select,
        Self::ListBox,
        Self::Date,
    ];

    /// The kind of `node`, if a person changes its value.
    #[must_use]
    pub fn of(node: &Node) -> Option<Self> {
        if matches!(node, Node::TextInput(_)) {
            return Some(if node.is_masked() { Self::Masked } else { Self::Text });
        }
        Some(match node.control_state()? {
            Control::MultilineText { .. } => Self::Multiline,
            Control::Spinner { .. } => Self::Number,
            Control::Checkbox { .. } => Self::Checkbox,
            Control::Radio { .. } => Self::Radio,
            Control::Toggle { .. } => Self::Toggle,
            Control::Slider { .. } => Self::Slider,
            Control::Select { .. } => Self::Select,
            Control::ListBox { .. } => Self::ListBox,
            Control::DatePicker { .. } => Self::Date,
            _ => return None,
        })
    }

    /// Whether its text can be selected and copied, by anybody who sees it.
    #[must_use]
    pub const fn is_copied(self) -> bool {
        matches!(self, Self::Text | Self::Multiline)
    }

    /// What a person changes it with on every host, besides assistive
    /// technology.
    #[must_use]
    pub const fn means(self) -> &'static [Means] {
        match self {
            Self::Text | Self::Masked | Self::Multiline => {
                &[Means::Keyboard, Means::Paste, Means::InputMethod]
            }
            _ => &[Means::Keyboard, Means::Pointer],
        }
    }

    /// What it holds first: something every gesture can change, a number and
    /// a choice in either direction.
    #[must_use]
    pub fn first(self) -> Value {
        self.value("ab", false, 5, Some(1), 15)
    }

    /// What the application gives it by itself.
    #[must_use]
    pub fn given(self) -> Value {
        self.value("abcdef", true, 9, Some(2), 28)
    }

    fn value(self, text: &str, on: bool, number: i64, choice: Option<usize>, day: u8) -> Value {
        match self {
            Self::Text | Self::Masked | Self::Multiline => Value::Text(text.to_owned()),
            Self::Checkbox | Self::Radio | Self::Toggle => Value::On(on),
            Self::Number | Self::Slider => Value::Number(number),
            Self::Select | Self::ListBox => Value::Choice(choice),
            Self::Date => Value::Date(CalendarDate::new(2026, 3, day).unwrap_or_default()),
        }
    }

    /// A control of this kind that holds `value`; assistive technology finds
    /// it by `key`, which is its name as well. With a value of another kind,
    /// which a host may send, it holds its [`Self::first`]: the suite says then
    /// what it heard.
    #[must_use]
    pub fn node(self, key: &str, value: &Value, read_only: bool) -> Node {
        let node = match (self, value) {
            (Self::Text, Value::Text(text)) => Node::text_input(key, text),
            (Self::Masked, Value::Text(text)) => Node::text_input(key, text).masked(true),
            (Self::Multiline, Value::Text(text)) => Node::multiline_text(key, text),
            (Self::Checkbox, Value::On(on)) => Node::checkbox(key, key, *on),
            (Self::Radio, Value::On(on)) => Node::radio(key, key, *on),
            (Self::Toggle, Value::On(on)) => Node::toggle(key, key, *on),
            (Self::Number, Value::Number(number)) => Node::spinner(key, *number, 0, 10),
            (Self::Slider, Value::Number(number)) => Node::slider(key, *number, 0, 10),
            (Self::Select, Value::Choice(choice)) => Node::select(key, ITEMS, *choice),
            (Self::ListBox, Value::Choice(choice)) => Node::list_box(key, ITEMS, *choice),
            (Self::Date, Value::Date(date)) => Node::date_picker(key, *date),
            _ => return self.node(key, &self.first(), read_only),
        };
        let info: AccessibilityInfo = node.accessibility().clone();
        node.with_accessibility(info.name(key).focusable(true).read_only(read_only))
    }
}

/// The two controls of one kind, `open` and `held`, one after the other, and
/// buttons: `given` gives `held` its [`Kind::given`], `again` both their
/// [`Kind::first`], and `swap` makes the one read-only that was not. It takes
/// every change it hears of, of `held` too, so a host that lets one through
/// shows it.
pub struct Twins {
    props: (Probe, Kind),
    open: Value,
    held: Value,
    swapped: bool,
}

impl Component for Twins {
    type Props = (Probe, Kind);
    type Message = ();
    fn new(props: (Probe, Kind)) -> Self {
        let first = props.1.first();
        Self { props, open: first.clone(), held: first, swapped: false }
    }
    fn props(&self) -> &(Probe, Kind) {
        &self.props
    }
    fn set_props(&mut self, props: (Probe, Kind)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        let kind = self.props.1;
        Node::column(
            "root",
            [
                kind.node("open", &self.open, self.swapped),
                kind.node("held", &self.held, !self.swapped),
                Node::button("given", "Given"),
                Node::button("again", "Again"),
                Node::button("swap", "Swap"),
            ],
        )
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.view()
    }
    fn update(&mut self, event: Event) {
        let (probe, kind) = &self.props;
        let (target, value) = match &event {
            Event::Click { target } if is(*target, "given") => {
                self.held = kind.given();
                return;
            }
            Event::Click { target } if is(*target, "again") => {
                (self.open, self.held) = (kind.first(), kind.first());
                return;
            }
            Event::Click { target } if is(*target, "swap") => {
                self.swapped = !self.swapped;
                return;
            }
            Event::TextChanged { target, value } => (*target, Some(Value::Text(value.clone()))),
            Event::Toggled { target, on } => (*target, Some(Value::On(*on))),
            Event::ValueChanged { target, value } => (*target, Some(Value::Number(*value))),
            Event::SelectionChanged { target, index } => (*target, Some(Value::Choice(*index))),
            Event::DateChanged { target, date } => (*target, Some(Value::Date(*date))),
            // What holds no `Value::Text` may be told what its keys type as
            // well, like a `KeyDown`: the space that ticks a box or opens a
            // list, and the digit typed in a number or a date. That is no
            // change yet: its own event says if it changed.
            Event::TextInput { .. } if !matches!(self.open, Value::Text(_)) => return,
            // No change yet, but what a component would make one of.
            Event::TextInput { target: Some(target), .. }
            | Event::AccessibilityAction { target, .. } => (*target, None),
            Event::Composition { target: Some(target), composition }
                if *composition != Composition::Cancelled =>
            {
                (*target, None)
            }
            _ => return,
        };
        let held = is(target, "held");
        probe.record(format!("{}:{event:?}", if held { "held" } else { "open" }));
        if let Some(value) = value {
            *(if held { &mut self.held } else { &mut self.open }) = value;
        }
    }
}

/// One window with the [`Twins`] of a kind, and what is wrong there.
struct Scene<'a> {
    host: &'static str,
    driver: &'a mut dyn Driver,
    probe: &'a Probe,
    kind: Kind,
    problems: &'a mut Vec<String>,
}

impl Scene<'_> {
    fn check(&mut self, holds: bool, problem: impl FnOnce() -> String) {
        if !holds {
            self.problems.push(format!("{:?}: {}", self.kind, problem()));
        }
    }

    /// What the application heard of `key` after the first `since` events.
    fn heard(&self, key: &str, since: usize) -> Vec<String> {
        let of = format!("{key}:");
        self.probe.events().into_iter().skip(since).filter(|event| event.starts_with(&of)).collect()
    }

    /// `act`, done with `how`, changes nothing of the read-only `held`.
    fn holds(
        &mut self,
        held: &str,
        how: impl Debug,
        act: impl FnOnce(&mut dyn Driver) -> Result<(), Unsupported>,
    ) -> Result<(), Unsupported> {
        let (since, before) = (self.probe.events().len(), self.driver.shown(held)?);
        let done = act(self.driver).is_ok();
        self.check(done, || format!("the driver does not use {how:?} on a read-only one"));
        let (heard, shown) = (self.heard(held, since), self.driver.shown(held)?);
        self.check(heard.is_empty(), || {
            format!("the application heard of a change by {how:?}: {heard:?}")
        });
        self.check(shown == before, || {
            format!("the read-only one was changed by {how:?}: {before} to {shown}")
        });
        Ok(())
    }

    /// What changes `open` by `means` leaves the read-only `held` as it is.
    /// Whether the driver has them, which is declared where it has not.
    fn try_by(&mut self, means: Means, open: &str, held: &str) -> Result<bool, Unsupported> {
        let (since, before) = (self.probe.events().len(), self.driver.shown(open)?);
        let done = self.driver.change(open, means).is_ok();
        let declared = gaps::lacks(self.host, self.kind, means);
        self.check(!(done && declared), || {
            format!("the driver changes it by {means:?}, and gaps::MEANS still says it cannot")
        });
        if !done {
            let needed = means == Means::Assistive || self.kind.means().contains(&means);
            self.check(!needed || declared, || {
                format!("the driver does not change it by {means:?}, and gaps::MEANS has no reason")
            });
            return Ok(false);
        }
        let (heard, shown) = (self.heard(open, since), self.driver.shown(open)?);
        self.check(!heard.is_empty() && shown != before, || {
            format!(
                "the editable one did not change by {means:?}: {before} to {shown}, heard {heard:?}"
            )
        });
        self.holds(held, means, |driver| driver.change(held, means))?;
        self.driver.click("again");
        Ok(true)
    }
}

/// Runs `script` for each of `kinds` in a window of its own. An
/// [`Unsupported`] answer ends the suite as a declared gap.
///
/// # Panics
///
/// With all that is wrong, of every kind; or with a gap that is not declared,
/// or is and has closed.
fn run_kinds(
    host: &mut impl ConformanceHost,
    suite: &'static str,
    kinds: impl Fn(Kind) -> bool,
    script: impl Fn(&mut Scene<'_>) -> Result<(), Unsupported>,
) {
    let name = host.name();
    let mut problems = Vec::new();
    for kind in Kind::ALL.into_iter().filter(|kind| kinds(*kind)) {
        let probe = Probe::default();
        let root = probe.clone();
        let window = Window::new("read-only", Size::new(360, 640));
        let mut outcome = Ok(());
        run(host, window, move || Twins::new((root.clone(), kind)), &mut |driver| {
            let mut scene =
                Scene { host: name, driver, probe: &probe, kind, problems: &mut problems };
            outcome = script(&mut scene);
        });
        if outcome.is_err() {
            assert!(problems.is_empty(), "{name}: {}", problems.join("\n"));
            eprintln!("{name}: `{suite}` ends at {kind:?}: what comes after it is not tried");
            return gaps::unreachable(name, suite);
        }
    }
    assert!(problems.is_empty(), "{name}: {}", problems.join("\n"));
    gaps::reached(name, suite);
}

/// A read-only control is reached with the keyboard, and what a person does
/// there changes neither what it shows nor anything the application hears
/// of, by each means that changes its editable twin. The application still
/// changes it, and what is read-only, while it is shown.
///
/// # Panics
///
/// When the guarantee does not hold on the host for a kind of control, or the
/// driver cannot do it there and the gap is not declared.
pub fn a_read_only_control_takes_no_change(host: &mut impl ConformanceHost) {
    run_kinds(
        host,
        "a_read_only_control_takes_no_change",
        |_| true,
        |scene| {
            let mut has = Vec::new();
            for means in [Means::Keyboard, Means::Pointer, Means::Paste, Means::InputMethod] {
                if scene.try_by(means, "open", "held")? {
                    has.push(means);
                }
            }
            if scene.kind == Kind::Radio && has.contains(&Means::Keyboard) {
                // The focus is on `open` then, and an arrow goes to its
                // neighbour.
                for arrow in [KeyCode::ArrowDown, KeyCode::ArrowRight] {
                    scene.driver.change("open", Means::Keyboard)?;
                    scene.holds("held", arrow, |driver| {
                        driver.press(arrow, KeyModifiers::default())
                    })?;
                }
                scene.driver.click("again");
            }

            let (since, before) = (scene.probe.events().len(), scene.driver.shown("held")?);
            scene.driver.click("given");
            let (heard, shown) = (scene.heard("held", since), scene.driver.shown("held")?);
            scene.check(shown != before, || {
                format!("the application did not change the read-only one: {shown}")
            });
            scene.check(heard.is_empty(), || {
                format!("the application heard of its own change: {heard:?}")
            });
            // Asked now, as Tab stops only at the chosen one of the radio
            // buttons a container holds, and that is the read-only one now.
            let mut reached = false;
            // More stops than the window has.
            for _ in 0..8 {
                scene.driver.press(KeyCode::Tab, KeyModifiers::default())?;
                reached |= scene.driver.focused()?.as_deref() == Some("held");
            }
            scene.check(reached, || "Tab does not reach the read-only one".to_owned());
            // It is as read-only with that.
            for means in &has {
                scene.holds("held", means, |driver| driver.change("held", *means))?;
            }

            scene.driver.click("again");
            scene.driver.click("swap");
            for means in has {
                scene.try_by(means, "held", "open")?;
            }
            Ok(())
        },
    );
}

/// The text of a read-only field can be selected and copied, as that of an
/// editable one. (Not a masked one's.)
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot copy
/// there and the gap is not declared.
pub fn a_read_only_field_can_be_copied_from(host: &mut impl ConformanceHost) {
    run_kinds(host, "a_read_only_field_can_be_copied_from", Kind::is_copied, |scene| {
        for key in ["open", "held"] {
            let copied = scene.driver.copied(key)?;
            scene.check(copied == "ab", || format!("copied {copied:?} from `{key}`, not \"ab\""));
        }
        Ok(())
    });
}

/// Assistive technology is told which control is read-only, and what it does
/// there changes nothing, where it changes the editable twin.
///
/// # Panics
///
/// When the guarantee does not hold on the host for a kind of control, or the
/// driver cannot ask as assistive technology there and the gap is not
/// declared.
pub fn assistive_technology_is_told_what_is_read_only(host: &mut impl ConformanceHost) {
    run_kinds(
        host,
        "assistive_technology_is_told_what_is_read_only",
        |_| true,
        |scene| {
            for [open, held] in [["open", "held"], ["held", "open"]] {
                for (key, read_only) in [(open, false), (held, true)] {
                    let told = scene.driver.told_read_only(key)?;
                    scene.check(told == read_only, || {
                        format!("`{key}` is told as read-only: {told}")
                    });
                }
                scene.try_by(Means::Assistive, open, held)?;
                scene.driver.click("swap");
            }
            Ok(())
        },
    );
}

#[cfg(test)]
mod tests {
    use super::{Control, Kind};

    #[test]
    fn a_node_of_each_kind_is_of_that_kind() {
        for kind in Kind::ALL {
            for value in [kind.first(), kind.given()] {
                assert_eq!(Kind::of(&kind.node("key", &value, true)), Some(kind));
            }
        }
    }

    // A new control with a value has a case in every spelling, and so is
    // found here before a host can forget it.
    #[test]
    fn every_control_with_a_value_is_a_kind() {
        for (name, node) in crate::builder_cases::cases() {
            let Some(control) = node.control_state() else { continue };
            let without = matches!(
                control,
                Control::Progress { .. }
                    | Control::Separator
                    | Control::Link { .. }
                    | Control::Image { .. }
            );
            assert_eq!(Kind::of(&node).is_none(), without, "{name}: {control:?}");
        }
    }
}

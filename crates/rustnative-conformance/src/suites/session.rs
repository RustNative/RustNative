//! One session with the reference screen, whose trace is the same on every
//! backend (L4.1).
//!
//! The other suites each check one input in a window of its own, against an
//! expectation written into the suite. This one does several in a row, and its
//! expectation is what the headless backend does with the same script: what
//! the component heard at each step, in which order, and how often it
//! rendered. What opening and closing a window lets it hear beyond that is
//! the host's own (`Step::without_own`); any other step where a backend differs has a row
//! in [`crate::gaps::DIFFERENCES`].

use rustnative_core::{
    Component, ComponentContext, Event, KeyCode, KeyModifiers, Lifecycle, Node, Size, Window,
};

use super::{Probe, run};
use crate::gaps::{self, Difference};
use crate::host::{ConformanceHost, Driver, HeadlessHost, Unsupported};
use crate::reference::{ReferenceScreen, Variant};

/// The reference screen, keeping what is typed into its fields; Cancel
/// empties them.
struct Session {
    probe: Probe,
    screen: ReferenceScreen,
    name: String,
    email: String,
}

impl Component for Session {
    type Props = Probe;
    type Message = ();
    fn new(probe: Probe) -> Self {
        let screen = ReferenceScreen::new(Variant::default());
        Self { probe, screen, name: String::new(), email: String::new() }
    }
    fn props(&self) -> &Probe {
        &self.probe
    }
    fn set_props(&mut self, probe: Probe) {
        self.probe = probe;
    }
    fn view(&self) -> Node {
        self.screen.with_fields(self.name.clone(), self.email.clone())
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.probe.rendered("session");
        self.view()
    }
    fn update(&mut self, event: Event) {
        self.probe.record(line(&event));
        match event {
            Event::TextChanged { target, value } => match target.local_key().as_deref() {
                Some("name-input") => self.name = value,
                Some("email-input") => self.email = value,
                _ => {}
            },
            Event::Click { target } if super::is(target, "cancel") => {
                self.name.clear();
                self.email.clear();
            }
            _ => {}
        }
    }
}

/// What the trace says of an event: its kind, the key of its node, and its
/// value.
fn line(event: &Event) -> String {
    let debug = format!("{event:?}");
    let kind: String = debug.chars().take_while(char::is_ascii_alphanumeric).collect();
    let value = match event {
        Event::TextChanged { value, .. } => value.clone(),
        Event::KeyDown { key, .. } | Event::KeyUp { key, .. } => format!("{key:?}"),
        Event::WindowResized { size, .. } => format!("{}x{}", size.width, size.height),
        Event::WindowStateChanged { state, .. } => format!("{state:?}"),
        Event::Lifecycle(lifecycle) => format!("{lifecycle:?}"),
        _ => String::new(),
    };
    let key = event.target().and_then(rustnative_core::NodeId::local_key).unwrap_or_default();
    [kind, key, value].join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What a person does at one step.
type Act = fn(&mut dyn Driver) -> Result<(), Unsupported>;

/// The session, by step. Sizes are whole cells of the terminal's
/// (`rustnative_style::TUI_UNITS`). The tab strip is not used: a driver has
/// no way to choose a tab (`OWED.md`). Sleeping and waking are one step, as a
/// stopped process of a terminal runs nothing in between: their order is
/// compared, but not that a host says nothing of waking while it sleeps.
const SCRIPT: &[(&str, Act)] = &[
    ("open", |_| Ok(())),
    ("tab to the sections", tab),
    ("tab to the name", tab),
    ("type the name", |driver| {
        driver.type_text("name-input", "Al");
        Ok(())
    }),
    ("tab to the address", tab),
    ("type the address", |driver| {
        driver.type_text("email-input", "a@b");
        Ok(())
    }),
    ("cancel", |driver| {
        driver.click("cancel");
        Ok(())
    }),
    ("save", |driver| {
        driver.click("save");
        Ok(())
    }),
    ("make the window small", |driver| driver.resize(Size::new(360, 240))),
    ("scroll", |driver| {
        driver.scroll("screen", 48);
        Ok(())
    }),
    ("make the window large", |driver| driver.resize(Size::new(480, 608))),
    ("sleep and wake", |driver| {
        driver.lifecycle(Lifecycle::Suspending)?;
        driver.lifecycle(Lifecycle::Resuming)
    }),
    ("close", |driver| driver.request_close().map(drop)),
];

fn tab(driver: &mut dyn Driver) -> Result<(), Unsupported> {
    driver.press(KeyCode::Tab, KeyModifiers::default())
}

/// What one step let the component hear, and how often it rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    name: &'static str,
    heard: Vec<String>,
    renders: u32,
}

impl Step {
    /// The step without what is the host's own as a window opens and closes,
    /// each once and with one render.
    ///
    /// - A host that decides the size and the place of a new window says so.
    /// - Every host tells `Terminating` once its last window closed: some in
    ///   answer to the close, the others where their loop ends, after the
    ///   trace. Nothing comes after it.
    ///
    /// So neither the size a window opens with is compared, nor whether these
    /// are told; what comes twice, or beside them, still is.
    fn without_own(mut self) -> Self {
        let own = match self.name {
            "open" => ["WindowResized ", "WindowMoved"]
                .iter()
                .filter_map(|own| self.heard.iter().position(|line| line.starts_with(own)))
                .collect(),
            "close" if self.heard.last().is_some_and(|line| line == "Lifecycle Terminating") => {
                vec![self.heard.len() - 1]
            }
            _ => Vec::new(),
        };
        let renders = u32::try_from(own.len()).ok().and_then(|own| self.renders.checked_sub(own));
        // Told without a render, it is no host's own but a fault.
        let Some(renders) = renders else { return self };
        self.renders = renders;
        let mut at = 0..;
        self.heard.retain(|_| !at.next().is_some_and(|at| own.contains(&at)));
        self
    }
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { name, heard, renders } = self;
        write!(f, "{name}: {renders} renders, {heard:?}")
    }
}

/// Runs the session on `host`.
fn trace(host: &mut impl ConformanceHost) -> Result<Vec<Step>, Unsupported> {
    let probe = Probe::default();
    let root = probe.clone();
    let window = Window::new("Reference session", Size::new(480, 608));
    let mut steps = Vec::new();
    let mut outcome = Ok(());
    run(host, window, move || Session::new(root.clone()), &mut |driver| {
        let (mut heard, mut renders) = (0, 0);
        for (name, act) in SCRIPT {
            outcome = act(driver);
            if outcome.is_err() {
                return;
            }
            let events = probe.events();
            let rendered = probe.renders("session");
            let step = Step { name, heard: events[heard..].to_vec(), renders: rendered - renders };
            steps.push(step.without_own());
            (heard, renders) = (events.len(), rendered);
        }
    });
    outcome.map(|()| steps)
}

/// Every step of `seen` that is not what `expected` and `rows` say, and every
/// row that says nothing.
fn faults(expected: &[Step], seen: &[Step], rows: &[&Difference]) -> Vec<String> {
    let mut faults = Vec::new();
    if expected.len() != seen.len() {
        faults.push(format!("{} steps, not {}", seen.len(), expected.len()));
    }
    for row in rows {
        if !expected.iter().any(|step| step.name == row.step) {
            faults.push(format!("the session has no step `{}`", row.step));
        }
    }
    for (headless, here) in expected.iter().zip(seen) {
        let mut expected = headless.clone();
        if let Some(row) = rows.iter().find(|row| row.step == headless.name) {
            expected.heard = row.heard.iter().map(|line| (*line).to_owned()).collect();
            expected.renders = row.renders;
            if expected == *headless {
                faults.push(format!("the row for `{}` declares no difference", headless.name));
            }
        }
        if *here != expected {
            faults.push(format!("expected {expected}\n     heard {here}"));
        }
    }
    faults
}

/// The same session with the reference screen (keys, typing, clicks, a
/// resize, a scroll, sleep, close) lets the component hear the same events in
/// the same order, and renders it as often, as on the headless backend, but
/// for the differences [`crate::gaps::DIFFERENCES`] declares.
///
/// # Panics
///
/// When a step differs and no row says so, or a row says so and the step does
/// not; or the driver cannot run the session and the gap is not declared.
pub fn the_reference_session_leaves_the_same_trace(host: &mut impl ConformanceHost) {
    let suite = "the_reference_session_leaves_the_same_trace";
    let name = host.name();
    let Ok(expected) = trace(&mut HeadlessHost) else {
        return gaps::unreachable("headless", suite);
    };
    let Ok(seen) = trace(host) else { return gaps::unreachable(name, suite) };
    gaps::reached(name, suite);
    let rows: Vec<&Difference> =
        gaps::DIFFERENCES.iter().filter(|row| row.backend == name).collect();
    let faults = faults(&expected, &seen, &rows);
    assert!(faults.is_empty(), "{name}: the session's trace differs:\n{}", faults.join("\n"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_order_another_count_and_a_row_too_many_are_faults() {
        let press = |heard: &[&str], renders| {
            let heard = heard.iter().map(|line| (*line).to_owned()).collect();
            Step { name: "press", heard, renders }
        };
        let expected = [press(&["KeyDown a", "Click a"], 1)];
        let faulty = |seen: Step| !faults(&expected, &[seen], &[]).is_empty();
        assert!(!faulty(press(&["KeyDown a", "Click a"], 1)));
        assert!(faulty(press(&["Click a", "KeyDown a"], 1)), "in another order");
        assert!(faulty(press(&["KeyDown a"], 1)), "one less");
        assert!(faulty(press(&["KeyDown a", "Click a"], 2)), "one render more");
        assert!(!faults(&expected, &[], &[]).is_empty(), "a step that was not run");

        let row =
            |step, heard| Difference { backend: "a host", step, heard, renders: 1, reason: "" };
        let with = |seen: Step, row| !faults(&expected, &[seen], &[row]).is_empty();
        let without = row("press", &["Click a"]);
        assert!(!with(press(&["Click a"], 1), &without), "as the row says");
        assert!(with(press(&["Click a"], 2), &without), "but for the renders");
        assert!(with(expected[0].clone(), &without), "it differs no more");
        let same = row("press", &["KeyDown a", "Click a"]);
        assert!(with(expected[0].clone(), &same), "a row that says nothing");
        let elsewhere = row("a step that is gone", &["Click a"]);
        assert!(with(expected[0].clone(), &elsewhere), "a row for no step");
    }

    #[test]
    fn what_is_a_hosts_own_is_left_out_once_and_only_at_its_step() {
        let step = |name, heard: &[&str], renders| {
            let heard = heard.iter().map(|line| (*line).to_owned()).collect();
            Step { name, heard, renders }
        };
        let left = |name, heard: &[&str], renders| step(name, heard, renders).without_own();
        let opened = step("open", &[], 1);
        assert_eq!(left("open", &[], 1), opened);
        assert_eq!(left("open", &["WindowResized 411x914"], 2), opened);
        assert_eq!(left("open", &["WindowResized 464x569", "WindowMoved"], 3), opened);
        let twice = left("open", &["WindowResized 800x960", "WindowResized 800x960"], 3);
        assert_eq!(twice, step("open", &["WindowResized 800x960"], 2), "a size told twice");
        assert_ne!(left("open", &["WindowMoved"], 3), opened, "a render of nothing");
        assert_ne!(left("open", &["FocusGained name"], 2), opened, "what is no host's own");

        let closed = step("close", &["WindowCloseRequested"], 1);
        let ended = ["WindowCloseRequested", "Lifecycle Terminating"];
        assert_eq!(left("close", &ended, 2), closed);
        assert_ne!(left("close", &["WindowCloseRequested", "Lifecycle Suspending"], 2), closed);
        let twice = left("close", &[ended[0], ended[1], ended[1]], 3);
        assert_eq!(twice, step("close", &ended, 2), "the end told twice");
        let late = ["WindowCloseRequested", "Lifecycle Terminating", "KeyUp save Enter"];
        assert_eq!(left("close", &late, 3), step("close", &late, 3), "a key after the end");
        let resized = step("scroll", &["WindowResized 480x608"], 1);
        assert_eq!(resized.clone().without_own(), resized, "compared at another step");
    }
}

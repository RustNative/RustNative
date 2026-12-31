//! Radio buttons on real GTK: the ones a container holds are one group, and
//! stay it when it changes. And what an arrow chooses among them, or among tabs.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Component, ComponentContext, Event, KeyCode,
    KeyModifiers, Node, NodeId, Size, Window, WindowId, WindowRequests,
};

use super::backend::{Work, post};
use super::testing::{Harness, on_gtk};

/// Two containers of radio buttons, `one` and `two`, each with one chosen. A
/// link names the radio buttons they hold, as `ab|c`.
struct Groups {
    held: [String; 2],
    chosen: [Option<String>; 2],
}

impl Component for Groups {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { held: ["abc".to_owned(), "x".to_owned()], chosen: [None, None] }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let column = |key: &str, group: usize| {
            let radios = self.held[group].chars().map(|radio| {
                let radio = radio.to_string();
                let chosen = self.chosen[group].as_ref() == Some(&radio);
                Node::radio(radio.clone(), radio, chosen)
            });
            Node::column(key, radios.collect::<Vec<_>>())
        };
        Node::column("root", [column("one", 0), column("two", 1)])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::DeepLink { url } => {
                let (one, two) = url.split_once('|').expect("two groups");
                self.held = [one.to_owned(), two.to_owned()];
            }
            Event::Toggled { target, on: true } => {
                let key = target.local_key().expect("a key of ours");
                let group = usize::from(self.held[1].contains(&key));
                self.chosen[group] = Some(key);
            }
            _ => {}
        }
    }
}

/// In a process of its own: what it looks for never ends.
#[test]
#[ignore = "the child of the test below, run by it"]
fn child_chooses_among_radio_buttons() {
    on_gtk(|| {
        let mut application =
            Application::new(Groups::new(()), Window::new("Radios", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        // What each step has GTK show, before the component answers: only its
        // own group knows which one to turn off.
        let choose = |held: &str, radio: &str| {
            harness.expect_as::<gtk::CheckButton>(radio).set_active(true);
            let shown = held
                .chars()
                .filter(|key| *key != '|')
                .filter(|key| harness.expect_as::<gtk::CheckButton>(&key.to_string()).is_active())
                .collect::<String>();
            harness.pump();
            shown
        };
        let hold = |held: &str| {
            post(Work::Event(WindowId::PRIMARY, Event::DeepLink { url: held.to_owned() }));
            harness.pump();
        };
        for (held, radio, shown) in [
            ("abc|x", "c", "c"),
            ("abc|x", "b", "b"),
            ("abc|x", "a", "a"),
            ("abc|x", "x", "ax"),
            // One changes its container, and is chosen in the new one alone.
            ("ac|xb", "b", "ab"),
            ("ac|xb", "c", "cb"),
            ("ac|xb", "x", "cx"),
            // One is added, and one is gone.
            ("ancm|x", "n", "nx"),
            ("ncm|x", "m", "mx"),
            // In another order, and back where it was.
            ("mcn|x", "c", "cx"),
            ("mcnb|x", "b", "bx"),
            ("mcnb|x", "m", "mx"),
        ] {
            hold(held);
            assert_eq!(choose(held, radio), shown, "{held}, {radio} chosen");
        }
    });
}

// U51k fifth review: GTK's list of a group became a ring when a member joined
// it again, and the next choice among three went round it for ever.
#[test]
fn radio_buttons_are_the_group_of_their_container_whatever_changes() {
    let mut child = std::process::Command::new(std::env::current_exe().expect("this binary"));
    child.args([
        "gtk::radio_integration::child_chooses_among_radio_buttons",
        "--exact",
        "--ignored",
        "--nocapture",
    ]);
    let output = super::testing::alone_on_the_display(child);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success() && said.contains("1 passed"), "{said}");
}

/// Three radio buttons, the middle one chosen; the one after it is taken out of
/// use as it gets the focus.
struct Leaving {
    how: &'static str,
    left: bool,
    chosen: String,
}

impl Component for Leaving {
    type Props = &'static str;
    type Message = ();
    fn new(how: &'static str) -> Self {
        Self { how, left: false, chosen: "middle".to_owned() }
    }
    fn props(&self) -> &&'static str {
        &self.how
    }
    fn set_props(&mut self, how: &'static str) {
        self.how = how;
    }
    fn view(&self) -> Node {
        let is = |how| self.left && self.how == how;
        let radio = |key: &str| Node::radio(key, key, self.chosen == key);
        let bottom = radio("bottom").disabled(is("disabled")).hidden(is("hidden"));
        let bottom = (!is("removed")).then_some(bottom);
        Node::column("root", [radio("top"), radio("middle")].into_iter().chain(bottom))
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::FocusGained { target } if target == NodeId::from_key("bottom") => {
                self.left = true;
            }
            Event::Toggled { target, on: true } => {
                self.chosen = target.local_key().expect("a key of ours");
            }
            _ => {}
        }
    }
}

// Review of `arrow-dialog`: GTK keeps a radio button in its group after it has
// left the window, and choosing it there turned off the one that was chosen.
#[test]
fn an_arrow_leaves_the_chosen_radio_button_as_the_next_is_taken_out_of_use() {
    on_gtk(|| {
        for (how, stays) in [("", false), ("removed", true), ("disabled", true), ("hidden", true)] {
            let window = Window::new("Leaving", Size::new(320, 240));
            let mut application = Application::new(Leaving::new(how), window);
            // SAFETY: `application` outlives `harness`.
            let harness = unsafe { Harness::attach(&mut application) };
            let middle = harness.expect_as::<gtk::CheckButton>("middle");
            assert!(middle.grab_focus(), "{how:?}: the focus is on it");
            harness.pump();
            let went = super::backend::answer(WindowId::PRIMARY, |registry| {
                registry.group_key(
                    WindowId::PRIMARY,
                    KeyCode::ArrowDown,
                    KeyModifiers::default(),
                    false,
                )
            });
            assert_eq!(went, Some(true), "{how:?}: the arrow goes on");
            harness.pump();
            assert_eq!(middle.is_active(), stays, "{how:?}: the chosen one");
            if let Some(bottom) = harness.widget(WindowId::PRIMARY, "bottom") {
                let bottom = bottom.downcast::<gtk::CheckButton>().expect("a radio button");
                assert_eq!(bottom.is_active(), !stays, "{how:?}: the next one");
            }
        }
    });
}

/// Two tabs, of which the second opens a dialog as it gets the focus, if
/// `opens`.
struct Tabs {
    opens: bool,
    clicks: Rc<Cell<u32>>,
    windows: Option<WindowRequests>,
}

impl Component for Tabs {
    type Props = bool;
    type Message = ();
    fn new(opens: bool) -> Self {
        Self { opens, clicks: Rc::default(), windows: None }
    }
    fn props(&self) -> &bool {
        &self.opens
    }
    fn set_props(&mut self, opens: bool) {
        self.opens = opens;
    }
    fn view(&self) -> Node {
        let tab = |key: &str, on| {
            let info = AccessibilityInfo::new(AccessibilityRole::Tab).name(key).selected(on);
            Node::button(key, key).with_accessibility(info.focusable(true))
        };
        let list = AccessibilityInfo::new(AccessibilityRole::TabList).name("Tabs");
        Node::column("tabs", [tab("first", true), tab("second", false)]).with_accessibility(list)
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::FocusGained { target } if self.opens && target == NodeId::from_key("second") => {
                let windows = self.windows.as_ref().expect("it was rendered");
                let dialog = Window::new("Sure?", Size::new(200, 100));
                windows.open(Groups::new(()), dialog, Some(WindowId::PRIMARY));
            }
            Event::Click { .. } => self.clicks.set(self.clicks.get() + 1),
            _ => {}
        }
    }
}

// Found on Ubuntu, by an undo that stayed green: a dialog takes the radio
// buttons of its parent out of use, so only a tab needs GTK to ask for one.
#[test]
fn an_arrow_chooses_no_tab_behind_a_dialog_that_its_focus_opens() {
    on_gtk(|| {
        for (opens, clicks) in [(false, 1), (true, 0)] {
            let tabs = Tabs::new(opens);
            let clicked = Rc::clone(&tabs.clicks);
            let window = Window::new("Tabs", Size::new(320, 240));
            let mut application = Application::new(tabs, window);
            // SAFETY: `application` outlives `harness`.
            let harness = unsafe { Harness::attach(&mut application) };
            assert!(harness.expect("first").grab_focus(), "opens {opens}: the focus is on it");
            harness.pump();
            let went = super::backend::answer(WindowId::PRIMARY, |registry| {
                registry.group_key(
                    WindowId::PRIMARY,
                    KeyCode::ArrowDown,
                    KeyModifiers::default(),
                    false,
                )
            });
            assert_eq!(went, Some(true), "opens {opens}: the arrow goes on");
            harness.pump();
            let dialogs = harness.live_windows().split_off(1);
            assert_eq!(dialogs.len(), usize::from(opens), "opens {opens}: the dialog");
            assert_eq!(clicked.get(), clicks, "opens {opens}: the tab is chosen");
            for dialog in dialogs {
                post(Work::CloseRequested(dialog));
                harness.pump();
            }
        }
    });
}

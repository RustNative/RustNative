//! Radio buttons on real GTK: the ones a container holds are one group, and
//! stay it when it changes.

use std::time::Duration;

use gtk::prelude::*;
use rustnative_core::{Application, Component, Event, Node, Size, Window};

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
            post(Work::Event(
                rustnative_core::WindowId::PRIMARY,
                Event::DeepLink { url: held.to_owned() },
            ));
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
    let mut child = std::process::Command::new(std::env::current_exe().expect("this binary"))
        .args([
            "gtk::radio_integration::child_chooses_among_radio_buttons",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .spawn()
        .expect("the child starts");
    let until = std::time::Instant::now() + Duration::from_secs(60);
    let ended = loop {
        if let Some(status) = child.try_wait().expect("a child") {
            break Some(status);
        }
        if std::time::Instant::now() > until {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if ended.is_none() {
        drop(child.kill());
        drop(child.wait());
    }
    let ended = ended.expect("a choice among radio buttons ends");
    assert!(ended.success(), "the child says what is wrong above");
}

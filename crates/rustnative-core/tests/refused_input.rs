//! Input at a disabled or hidden node reaches nobody, and a development run
//! says so once for each node (plan E1).

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::process::Command;

use rustnative_core::{Application, Component, Event, Node, NodeId, Size, Window};

/// A button of each kind that takes no input, and one that does.
struct Buttons;

impl Component for Buttons {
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
        Node::column(
            "root",
            [
                Node::button("open", "Open"),
                Node::button("off", "Off").disabled(true),
                Node::text_input("away", "").hidden(true),
            ],
        )
    }
    fn update(&mut self, _: Event) {}
}

/// Set in the process whose standard error is read.
const SPEAKS: &str = "RUSTNATIVE_TEST_REFUSED_INPUT";

/// What a run says of clicks and typing at each of [`Buttons`], twice.
fn said(dev: Option<&str>) -> Vec<String> {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "the_run_that_speaks", "--nocapture"]).env(SPEAKS, "1");
    match dev {
        Some(value) => child.env(rustnative_core::dev::DEV_VARIABLE, value),
        None => child.env_remove(rustnative_core::dev::DEV_VARIABLE),
    };
    let output = child.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let lines = String::from_utf8(output.stderr).unwrap();
    lines.lines().filter(|line| line.contains("reached nobody")).map(str::to_owned).collect()
}

/// Nothing by itself: [`said`] runs it in a process of its own.
#[test]
fn the_run_that_speaks() {
    if std::env::var_os(SPEAKS).is_none() {
        return;
    }
    let mut application = Application::new(Buttons, Window::new("t", Size::new(200, 100)));
    let id = NodeId::from_key;
    for _ in 0..2 {
        application.dispatch(Event::Click { target: id("open") });
        application.dispatch(Event::FocusLost { target: id("off") });
        assert!(!application.dispatch(Event::Click { target: id("off") }));
        let typed = Event::TextChanged { target: id("away"), value: "a secret".to_owned() };
        assert!(!application.dispatch(typed));
    }
}

#[test]
#[cfg_attr(miri, ignore = "it starts a process")]
fn a_development_run_says_once_which_node_refused_which_input() {
    let said = said(Some("1"));
    if !cfg!(debug_assertions) {
        assert_eq!(said, [""; 0], "an optimized build tells nobody");
        return;
    }
    let about = |node: &str, input: &str| {
        said.iter().filter(|line| line.contains(&format!("{input} at `{node}`"))).count()
    };
    assert_eq!(
        (said.len(), about("off", "Click"), about("away", "TextChanged")),
        (2, 1, 1),
        "{said:?}"
    );
    assert!(!said.concat().contains("secret"), "what was typed is nobody's to read: {said:?}");
}

#[test]
#[cfg_attr(miri, ignore = "it starts a process")]
fn any_other_run_says_nothing() {
    assert_eq!(said(None), Vec::<String>::new());
}

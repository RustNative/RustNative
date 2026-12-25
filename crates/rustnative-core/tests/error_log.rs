//! What nobody asks about is written to the error log (one test sets it: the
//! log is the process's).

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};

use rustnative_core::{Application, Component, Event, Node, NodeId, Size, Window};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

/// Uses one key twice, and another too once typed at.
struct Twice(usize);

impl Component for Twice {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(1)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let twice = ["same", "same", "other", "other"].into_iter().take(2 * self.0);
        let labels = twice.map(|key| Node::label(key, key));
        Node::column("root", std::iter::once(Node::button("again", "Again")).chain(labels))
    }
    fn update(&mut self, event: Event) {
        if let Event::TextInput { .. } = event {
            self.0 = 2;
        }
    }
}

/// Set in the process whose standard error is closed.
const CLOSED: &str = "RUSTNATIVE_TEST_CLOSED_STDERR";

// U36 R14: an error said to nobody ended the application.
#[test]
fn an_error_nobody_can_read_does_not_panic() {
    if std::env::var_os(CLOSED).is_some() {
        // Once the other end is closed.
        std::io::stdin().read_line(&mut String::new()).unwrap();
        rustnative_core::log::error("nobody reads this");
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "an_error_nobody_can_read_does_not_panic", "--nocapture"])
        .env(CLOSED, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stderr.take());
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert!(child.wait().unwrap().success(), "writing the line panicked");
}

// U36 M5: only an inspector heard of a mistake the host did not ask about.
#[test]
fn each_mistake_in_a_render_is_written_to_the_error_log_once() {
    rustnative_core::log::set_error_log(write);
    let window = Window::new("t", Size::new(100, 100));
    let mut application = Application::new(Twice::new(()), window);
    let target = NodeId::from_key("again");
    for _ in 0..3 {
        application.dispatch(Event::Click { target });
    }
    application.dispatch(Event::TextInput { target: Some(target), text: "x".to_owned() });
    application.dispatch(Event::Click { target });
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    let about = |key: &str| lines.iter().filter(|line| line.contains(key)).count();
    assert_eq!((lines.len(), about("\"same\""), about("\"other\"")), (2, 1, 1), "{lines:?}");
    assert!(lines[0].starts_with("rustnative-core: "), "{lines:?}");
}

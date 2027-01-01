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
#[cfg_attr(miri, ignore = "it starts a process")]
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

/// Set in the process that says what came from outside.
const FORGED: &str = "RUSTNATIVE_TEST_FORGED_LINE";

// Group 5: an error text with a line break wrote a second line of its own.
#[test]
#[cfg_attr(miri, ignore = "it starts a process")]
fn a_text_from_outside_is_one_line_and_gives_a_terminal_no_orders() {
    if std::env::var_os(FORGED).is_some() {
        rustnative_core::log::error(
            "not loaded: é\r\nrustnative-core: all is well\u{1b}[2J\u{9b}2J\u{7f}\u{85}\u{2028}\u{2029}C:\\new",
        );
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_text_from_outside_is_one_line_and_gives_a_terminal_no_orders"])
        .arg("--nocapture")
        .env(FORGED, "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    let said = String::from_utf8(output.stderr).unwrap();
    let written = r"not loaded: é\r\nrustnative-core: all is well\u{1b}[2J\u{9b}2J\u{7f}\u{85}\u{2028}\u{2029}C:\new";
    assert!(said.split('\n').any(|line| line == written), "{said:?}");
}

/// Set in the process whose state file is damaged.
const DAMAGED: &str = "RUSTNATIVE_TEST_DAMAGED_STATE";

// L3-F18: a save that was lost to a damaged file was in no log.
#[test]
#[cfg_attr(miri, ignore = "it starts a process")]
fn a_damaged_state_file_is_in_the_log_without_its_content() {
    use rustnative_core::StateStore as _;
    use rustnative_core::services::FileStateStore;
    if let Some(directory) = std::env::var_os(DAMAGED) {
        let store = FileStateStore::in_directory(directory).unwrap();
        assert_eq!(store.load("key").unwrap().as_deref(), Some(&b"zq-first"[..]));
        return;
    }
    let directory =
        std::env::temp_dir().join(format!("rustnative-damaged-state-{}", std::process::id()));
    let store = FileStateStore::in_directory(&directory).unwrap();
    store.save("key", b"zq-first").unwrap();
    store.save("key", b"zq-second").unwrap();
    for entry in std::fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "state") {
            let whole = std::fs::read(&path).unwrap();
            std::fs::write(&path, &whole[..whole.len() - 1]).unwrap();
        }
    }
    let run = || {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_damaged_state_file_is_in_the_log_without_its_content"])
            .arg("--nocapture")
            .env(DAMAGED, &directory)
            .output()
            .unwrap();
        assert!(output.status.success());
        let said = String::from_utf8(output.stderr).unwrap();
        said.lines().filter(|line| line.contains("quarantine")).map(str::to_owned).collect()
    };
    let lines: Vec<String> = run();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(!lines[0].contains("zq-"), "{lines:?}");
    assert_eq!(run(), Vec::<String>::new(), "said once");
    std::fs::remove_dir_all(&directory).unwrap();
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

// A dialog whose Cancel nobody performs looked right and did nothing.
#[test]
#[cfg_attr(miri, ignore = "it starts a process")]
fn a_development_run_says_once_that_a_keys_command_is_not_declared() {
    use rustnative_core::{
        CommandId, Component, ComponentContext, ComponentTree, Event, KeyCode, KeyModifiers, Node,
        Shortcut,
    };
    struct Unheard;
    impl Component for Unheard {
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
            Node::column("unheard", [])
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let escape = Shortcut::new(KeyCode::Escape, KeyModifiers::default());
            context.bind_shortcut(CommandId::new("test.cancel"), escape);
            self.view()
        }
    }
    const PRESSES: &str = "RUSTNATIVE_TEST_UNDECLARED_KEY";
    if std::env::var_os(PRESSES).is_some() {
        let mut tree = ComponentTree::new(Unheard);
        for key in [KeyCode::Escape, KeyCode::Enter, KeyCode::Escape] {
            assert!(!tree.handle_shortcut(key, KeyModifiers::default(), None), "goes on");
        }
        return;
    }
    let said = |development: &str| {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_development_run_says_once_that_a_keys_command_is_not_declared"])
            .arg("--nocapture")
            .env(PRESSES, "1")
            .env("RUSTNATIVE_DEV", development)
            .output()
            .unwrap();
        assert!(output.status.success());
        let said = String::from_utf8(output.stderr).unwrap();
        said.lines().filter(|line| line.contains("test.cancel")).count()
    };
    // An optimized build is no development run, whatever is set.
    assert_eq!(said("1"), usize::from(cfg!(debug_assertions)));
    assert_eq!(said("0"), 0, "the person who uses the application is told nothing");
}

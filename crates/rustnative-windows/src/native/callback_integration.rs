//! A panic inside a host callback follows the application's panic policy
//! and leaves one crash record, whichever callback it escaped from
//! (L6-F12, L6-F13, L3-F6; Task 6.1 step 3).
//!
//! Crash capture is process-wide, so the tests that read reports run a
//! child copy of this test binary that panics on purpose, then read what
//! it left behind.

use std::path::{Path, PathBuf};
use std::process::Command;

use rustnative_core::{Application, Component, Event, Node, PanicPolicy, Size, Window, WindowId};

use super::harness::NativeHarness;

const APP_ID: &str = "dev.rustnative.callbacks";

/// Panics on a click, to drive a window procedure's guard, and on whatever it
/// is told once it is given a link.
#[derive(Default)]
struct Exploder {
    failing: bool,
}

impl Component for Exploder {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("boom", "Boom")
    }
    fn update(&mut self, event: Event) {
        self.failing |= matches!(event, Event::DeepLink { .. });
        let fails = self.failing || matches!(event, Event::Click { .. });
        assert!(!fails, "a callback panicked on purpose");
    }
}

fn is_child() -> bool {
    std::env::var_os("RUSTNATIVE_CALLBACK_CHILD").is_some()
}

/// Clicks the panicking button twice under `policy`, with crash capture on.
fn click_twice_under(policy: PanicPolicy) {
    crate::crash::install(APP_ID, "1.0.0");
    let mut application =
        Application::new(Exploder::default(), Window::new("callbacks", Size::new(320, 200)));
    application.set_panic_policy(policy);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.click(WindowId::PRIMARY, "boom");
    if !harness.quit_requested() {
        harness.click(WindowId::PRIMARY, "boom");
    }
}

#[test]
fn child_panics_in_a_callback_it_contains() {
    if is_child() {
        click_twice_under(PanicPolicy::ReportAndContinue);
    }
}

#[test]
fn child_panics_in_a_callback_it_does_not_contain() {
    if is_child() {
        click_twice_under(PanicPolicy::Terminate);
    }
}

#[test]
fn child_panics_and_panics_again_as_its_run_ends() {
    if !is_child() {
        return;
    }
    crate::crash::install(APP_ID, "1.0.0");
    let mut application =
        Application::new(Exploder::default(), Window::new("callbacks", Size::new(320, 200)));
    let ready = super::prepare(&application, None, None).unwrap().unwrap();
    let ended = super::run_application(&mut application, ready, Some("boom://now".to_owned()));
    assert!(matches!(ended, Err(crate::Error::ComponentPanicked { .. })), "{ended:?}");
}

fn scratch(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("rustnative-callbacks-{name}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

/// Runs the child test `name` with `LOCALAPPDATA` at a fresh directory and
/// returns the reports it left.
fn reports_of(name: &str) -> Vec<crate::crash::CrashReport> {
    // The child shows a window, which takes the activation, and with it the
    // keyboard, from the window another test has on this desktop.
    let _exclusive = super::harness::exclusive();
    let appdata = scratch(name);
    let output = Command::new(std::env::current_exe().unwrap())
        .args([&format!("native::callback_integration::{name}"), "--exact", "--test-threads=1"])
        .env("RUSTNATIVE_CALLBACK_CHILD", "1")
        .env("LOCALAPPDATA", &appdata)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the child survived its panics: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reports =
        crate::crash::reports(&crate::crash::directory_in(Path::new(&appdata), APP_ID).unwrap());
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&appdata);
    reports
}

// L3-F6
#[test]
fn contained_callback_panics_leave_one_bounded_report() {
    let reports = reports_of("child_panics_in_a_callback_it_contains");
    assert_eq!(reports.len(), 1, "two panics within the interval, one report: {reports:#?}");
    let report = &reports[0];
    assert!(report.contained, "the policy contained it: {report:#?}");
    assert!(report.dump.is_none(), "a contained panic has no dump: {report:#?}");
    assert!(
        report.message.contains("panicked in window_proc: a callback panicked on purpose"),
        "the report names the callback: {}",
        report.message
    );
}

// L3-F6
#[test]
fn a_callback_panic_that_ends_the_run_leaves_one_crash_report() {
    let reports = reports_of("child_panics_in_a_callback_it_does_not_contain");
    assert_eq!(reports.len(), 1, "{reports:#?}");
    assert!(!reports[0].contained, "{:#?}", reports[0]);
    assert!(reports[0].dump.is_some(), "a crash has its dump: {:#?}", reports[0]);
}

// Found by reading, in a second pass over the hosts.
#[test]
fn a_panic_that_ends_the_run_and_one_at_its_end_leave_one_crash_report() {
    let reports = reports_of("child_panics_and_panics_again_as_its_run_ends");
    let (contained, crashes): (Vec<_>, Vec<_>) =
        reports.iter().partition(|report| report.contained);
    assert_eq!(crashes.len(), 1, "{reports:#?}");
    assert!(crashes[0].message.contains("window_proc"), "the first: {reports:#?}");
    assert_eq!(contained.len(), 1, "{reports:#?}");
    assert!(contained[0].message.contains("the end of the run"), "{reports:#?}");
}

//! A worker thread's panic leaves exactly one crash report, and the panic
//! hook installed before crash capture still runs (plan task 3.12 step 3).
//!
//! Crash capture installs a process-wide hook once, so the scenario runs in
//! a child process: this test binary run again with only the child test
//! selected and the scratch directory in its environment.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::path::PathBuf;
use std::process::Command;

use rustnative_core::crash;

/// Set, to the scratch directory, in the child's environment only.
const CHILD: &str = "RUSTNATIVE_TEST_WORKER_CRASH_DIR";

#[test]
#[cfg_attr(miri, ignore = "it starts a process")]
fn a_worker_panic_leaves_one_report_and_the_previous_hook_still_runs() {
    let scratch =
        std::env::temp_dir().join(format!("rustnative-worker-crash-{}", std::process::id()));
    #[expect(clippy::let_underscore_must_use, reason = "left by an earlier run, or not")]
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_scenario", "--nocapture", "--test-threads=1"])
        .env(CHILD, &scratch)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let reports = crash::reports(&scratch.join("crashes"));
    assert_eq!(reports.len(), 1, "exactly one report: {reports:?}");
    assert!(reports[0].message.contains("the worker gave up"), "{:?}", reports[0].message);
    let marker = std::fs::read_to_string(scratch.join("previous-hook")).unwrap_or_default();
    assert_eq!(marker.lines().count(), 1, "the earlier hook ran once: {marker:?}");
    std::fs::remove_dir_all(&scratch).unwrap();
}

/// The child's half; does nothing unless the parent started it.
#[test]
fn child_scenario() {
    let Some(scratch) = std::env::var_os(CHILD).map(PathBuf::from) else { return };
    let marker = scratch.join("previous-hook");
    std::panic::set_hook(Box::new(move |_| {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&marker).unwrap();
        writeln!(file, "ran").unwrap();
    }));
    crash::install_in(scratch.join("crashes"), "1.0.0").unwrap();
    let worker = std::thread::spawn(|| {
        let give_up = true;
        assert!(!give_up, "the worker gave up");
    });
    assert!(worker.join().is_err(), "the worker panicked");
}

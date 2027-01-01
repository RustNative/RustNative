//! A crash is reported under `panic = "abort"` too (plan E2): the hook writes
//! the report before the process ends. Nothing is caught there, so what the
//! framework contains or puts off elsewhere is a crash like any other.

#![cfg(any(target_os = "windows", target_os = "linux"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use rustnative_core::crash;

/// Builds `examples/crash_abort.rs` with panics that abort.
fn build() -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
    let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(workspace)
        .env("CARGO_PROFILE_DEV_PANIC", "abort")
        .args(["build", "-p", "rustnative-host", "--example", "crash_abort"])
        .status()
        .expect("cargo runs");
    assert!(status.success(), "the program builds");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| workspace.join("target"), |target| workspace.join(target));
    target.join("debug/examples").join(format!("crash_abort{}", std::env::consts::EXE_SUFFIX))
}

#[test]
fn a_panic_that_aborts_leaves_its_report_whole() {
    let program = build();
    let state = std::env::temp_dir().join(format!("rustnative-crash-abort-{}", std::process::id()));
    for place in ["main", "thread", "twice", "callback", "task"] {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).unwrap();
        let output = Command::new(&program)
            .arg(place)
            .env("LOCALAPPDATA", &state)
            .env("XDG_STATE_HOME", &state)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{place}: {said}");
        assert_ne!(output.status.code(), Some(2), "{place}: the panic did not abort\n{said}");

        let folder = crash::directory_in(&state, "dev.rustnative.crash-abort").unwrap();
        let files = std::fs::read_dir(&folder).unwrap().count();
        let reports = crash::reports(&folder);
        // The first of two ends the process, perhaps before the second has a
        // report, and not before a dump is whole.
        let count = if place == "twice" { 1..=2 } else { 1..=1 };
        assert!(count.contains(&reports.len()), "{place}: {files} files, {reports:#?}\n{said}");
        let report = reports.iter().find(|report| report.dump.is_some()).unwrap_or(&reports[0]);
        assert!(report.message.contains(&format!("on purpose, in {place}")), "{}", report.message);
        assert!(!report.contained, "{place}: nothing contains it");
        assert_eq!(report.app_version, "1.2.3");
        assert!(report.backtrace.contains("crash_abort"), "{place}: {}", report.backtrace);
        // Windows alone writes a dump beside it, if it takes no ten seconds.
        assert_eq!(report.dump.is_some(), cfg!(windows), "{place}");
        if let Some(dump) = &report.dump {
            assert!(std::fs::read(dump).unwrap().starts_with(b"MDMP"), "{place}");
        }
    }
    std::fs::remove_dir_all(&state).unwrap();
}

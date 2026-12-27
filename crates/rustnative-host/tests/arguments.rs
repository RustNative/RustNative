//! An application starts whatever its arguments are (L5-F23): a file whose
//! name is not Unicode, opened with it, used to end it before its window
//! was there. This opens a window, so it wants a desktop; on Linux it runs
//! in `tools/linux-session.sh xvfb` and skips where there is no display.

#![cfg(any(target_os = "windows", target_os = "linux"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// An argument that is not Unicode, as a person's file may be named.
fn foreign() -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        OsString::from_vec(b"caf\xE9.txt".to_vec())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt as _;
        // Half of a surrogate pair, in `caf?.txt`.
        OsString::from_wide(&[0x63, 0x61, 0x66, 0xD800, 0x2E, 0x74, 0x78, 0x74])
    }
}

fn build() -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
    let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(workspace)
        .args(["build", "-p", "rustnative-host", "--example", "open_link"])
        .status()
        .expect("cargo runs");
    assert!(status.success(), "the program builds");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| workspace.join("target"), |target| workspace.join(target));
    target.join("debug/examples").join(format!("open_link{}", std::env::consts::EXE_SUFFIX))
}

// L5-F23
#[test]
fn an_application_starts_with_an_argument_that_is_not_unicode() {
    if cfg!(target_os = "linux")
        && std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
    {
        assert!(
            std::env::var_os("RUSTNATIVE_SESSION_REQUIRED").is_none(),
            "the session is required (RUSTNATIVE_SESSION_REQUIRED), but there is no display"
        );
        eprintln!("skipped: there is no display");
        return;
    }
    let mut child = Command::new(build())
        .arg(foreign())
        .arg("notes://open/42")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Its output ends when it does; one that runs on is ended after a minute.
    let mut printed = child.stdout.take().unwrap();
    let (send, ended) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut stdout = String::new();
        let read = printed.read_to_string(&mut stdout).map(|_| stdout);
        send.send(()).unwrap();
        read
    });
    if ended.recv_timeout(Duration::from_secs(60)).is_err() {
        child.kill().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "it did not start ({}):\n{said}", output.status);
    // The link behind the argument is still found.
    let stdout = reader.join().unwrap().unwrap();
    assert_eq!(stdout.trim(), "opened notes://open/42", "{said}");
}

//! A release build that nothing can ask for its inspector does not contain
//! it (`docs/inspection.md`, "The transport"): it was a seventh of an
//! application's library on Android.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::path::{Path, PathBuf};

/// What `Application::inspect` answers to `Request::Jobs`, and nothing else
/// says.
const ANSWER: &[u8] = b"this process has no job queue; ask its server";

/// `tui-demo`, built for release at `opt_level` with `features`: the bytes of
/// the program. It calls no `enable_inspection` of its own.
fn released(opt_level: &str, features: &[&str]) -> Vec<u8> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
    // A folder of its own: the two builds, and the one that `bench` measures,
    // would otherwise write the same file. A relative one is the workspace's.
    let target = workspace
        .join(std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| "target".into(), PathBuf::from))
        .join("inspector-left-out");
    // Without a sanitizer's or the coverage's flags: they keep what the
    // linker would leave out.
    let status = rustnative_web_testing::cargo_for_another_target()
        .args(["build", "--release", "-p", "tui-demo", "--target-dir"])
        .arg(&target)
        .args(features)
        .env("CARGO_PROFILE_RELEASE_OPT_LEVEL", opt_level)
        .env_remove("CARGO_BUILD_TARGET")
        .current_dir(workspace)
        .status()
        .unwrap();
    assert!(status.success(), "tui-demo builds with {features:?}");
    let program = format!("tui-demo{}", std::env::consts::EXE_SUFFIX);
    std::fs::read(target.join("release").join(program)).unwrap()
}

fn answers(program: &[u8]) -> bool {
    program.windows(ANSWER.len()).any(|bytes| bytes == ANSWER)
}

#[test]
fn a_release_build_holds_the_inspector_only_when_it_can_start_it() {
    // The feature first: it shows that the text is found where it is.
    assert!(
        answers(&released("3", &["--features", "rustnative-core/inspect-in-release"])),
        "with `inspect-in-release` the inspector is there to be started"
    );
    // For size: that inlines least, so nothing is left out by luck.
    assert!(!answers(&released("s", &[])), "nothing can start the inspector, and it is linked");
}

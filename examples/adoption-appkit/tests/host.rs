//! The `AppKit` adoption ladder, under test (Milestone 40): the host embeds
//! the subtree, the subtree adopts the host's calendar, a click in the subtree
//! changes it, and letting go of the subtree hands the calendar back.

#![cfg(target_os = "macos")]

#[test]
fn an_appkit_application_hosts_a_subtree_that_adopts_its_view() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_adoption-appkit"))
        .arg("--self-test")
        .output()
        .expect("the host runs");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}

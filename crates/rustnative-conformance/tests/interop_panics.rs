//! A library's exported functions and the core's crash capture in one
//! process: capture is process-wide, so this file is one test.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use rustnative_core::{crash, panic};
use rustnative_interop::runtime::{guard, status};

// L3-F6: `guard` answers a panic as `PANICKED` and the process goes on, but
// the report called it a crash, with a dump of the process.
#[test]
fn a_panic_that_an_exported_function_answers_is_reported_as_contained() {
    let folder = std::env::temp_dir()
        .join(format!("rustnative-interop-panics-{}", std::process::id()))
        .join("crashes");
    crash::install_in(folder.clone(), "1.0.0").unwrap();

    assert_eq!(guard(|| panic!("answered on purpose")), status::PANICKED);
    // U51 review 1: it decides for itself alone. A window's callback inside it
    // took it that the policy had been asked, and went on under `Terminate`.
    let nested = guard(|| {
        assert_eq!(panic::entry_contains(), None, "no policy was asked");
        let contains = panic::entry_contains().unwrap_or(false);
        let ended = panic::guarded("a window's callback", contains, || -> () {
            panic!("ended on purpose")
        });
        assert!(ended.is_err());
        Ok(())
    });
    assert_eq!(nested, status::OK);
    // One around it has asked, and is not asked again.
    let around = panic::guarded("a window's callback", false, || {
        guard(|| {
            assert_eq!(panic::entry_contains(), Some(false));
            Ok(())
        })
    });
    assert_eq!(around, Ok(status::OK));
    // What it marked is gone with it.
    let caught = std::panic::catch_unwind(|| -> () { panic!("fatal on purpose") });
    assert!(caught.is_err());

    let reports = crash::reports(&folder);
    let of = |text: &str| reports.iter().find(|report| report.message.contains(text)).unwrap();
    let answered = of("answered on purpose");
    assert!(answered.contained && answered.dump.is_none(), "{answered:?}");
    assert!(answered.message.contains("a call into the library"), "{answered:?}");
    assert!(!of("ended on purpose").contained, "{reports:#?}");
    assert!(!of("fatal on purpose").contained, "{reports:#?}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(folder.parent().unwrap());
}

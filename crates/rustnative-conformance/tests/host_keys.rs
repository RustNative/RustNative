//! The host-key check (`rustnative_conformance::host_keys`) on the headless
//! backend, and that it fails for each fault it exists to find.

#![allow(clippy::expect_used, reason = "a failed expectation in a test is the test failing")]

use std::panic::{AssertUnwindSafe, catch_unwind};

use rustnative_conformance::host_keys::{Feed, HostKeys};
use rustnative_core::{
    Capability, EdgeInsets, PlatformCapabilities, Size, SizeClasses, Window, WindowMode, keys,
};
use rustnative_headless::HeadlessApp;

const NO_HOST: Feed =
    Feed::Nothing("there is no host: a test provides the value in the tree it launches");

/// What `HeadlessApp` itself feeds.
const FEEDS: [(&str, Feed); 15] = [
    (keys::LOCALE.name(), NO_HOST),
    (keys::LAYOUT_DIRECTION.name(), NO_HOST),
    (keys::TEXT_SCALE.name(), NO_HOST),
    (keys::SIZE_CLASS.name(), Feed::Host),
    (keys::COLOR_SCHEME.name(), NO_HOST),
    (keys::REDUCED_MOTION.name(), NO_HOST),
    (keys::CONTRAST.name(), NO_HOST),
    (keys::POSTURE.name(), NO_HOST),
    (keys::SAFE_AREA.name(), Feed::Host),
    (keys::WINDOW_MODE.name(), Feed::Host),
    (keys::WINDOW_WIDTH.name(), Feed::Host),
    (keys::POINTER.name(), NO_HOST),
    (keys::CAPABILITIES.name(), Feed::Host),
    (keys::KEY_NAMES.name(), Feed::Nothing("the machine the code runs on, which is its default")),
    (keys::IDIOMS.name(), NO_HOST),
];

/// Sees one key arrive.
type Check<'a> = &'a dyn Fn(&mut HostKeys);

/// Changes the headless host and sees each key arrive, except those `skip`
/// names.
fn drive(feeds: &'static [(&'static str, Feed)], skip: &[&str]) -> HostKeys {
    let mut seen = HostKeys::new("headless", feeds);
    let reader = seen.clone();
    let app = HeadlessApp::launch(Window::new("Keys", Size::new(500, 300)), move || reader.root());
    let some = PlatformCapabilities::new([Capability::Touch]);
    let mut app = app.with_capabilities(some);
    app.set_window_mode(WindowMode::Overlay);
    app.set_keyboard_inset(40);
    app.resize(Size::new(700, 1_000));
    let checks: [(&str, Check<'_>); 5] = [
        (keys::SIZE_CLASS.name(), &|seen| {
            seen.arrived(&keys::SIZE_CLASS, &SizeClasses::of(700, 1_000));
        }),
        (keys::SAFE_AREA.name(), &|seen| {
            seen.arrived(&keys::SAFE_AREA, &EdgeInsets::logical(0, 0, 40, 0));
        }),
        (keys::WINDOW_MODE.name(), &|seen| {
            seen.arrived(&keys::WINDOW_MODE, &WindowMode::Overlay);
        }),
        (keys::WINDOW_WIDTH.name(), &|seen| seen.arrived(&keys::WINDOW_WIDTH, &700)),
        (keys::CAPABILITIES.name(), &|seen| {
            seen.arrived(&keys::CAPABILITIES, &PlatformCapabilities::new([Capability::Touch]));
        }),
    ];
    for (name, check) in checks {
        if !skip.contains(&name) {
            check(&mut seen);
        }
    }
    seen
}

/// What `body` panicked with.
fn refusal(body: impl FnOnce()) -> String {
    let refused = catch_unwind(AssertUnwindSafe(body)).expect_err("the check must fail");
    refused.downcast_ref::<String>().cloned().unwrap_or_default()
}

// Task 3.6 step 2.
#[test]
fn every_key_the_headless_host_feeds_arrives_in_its_window() {
    drive(&FEEDS, &[]).finish();
}

#[test]
fn a_fed_key_nobody_checked_is_a_fault() {
    let said = refusal(|| drive(&FEEDS, &[keys::WINDOW_MODE.name()]).finish());
    assert!(said.contains("`rustnative.window-mode` is fed by the host"), "{said}");
    assert_eq!(said.lines().count(), 2, "and nothing else is: {said}");
}

#[test]
fn a_key_without_a_row_and_a_row_without_a_key_are_faults() {
    const SHORT: [(&str, Feed); 15] = {
        let mut rows = [("rustnative.of-nobody", NO_HOST); 15];
        let mut at = 1;
        while at < FEEDS.len() {
            rows[at] = FEEDS[at];
            at += 1;
        }
        rows[14] = FEEDS[1];
        rows
    };
    let said = refusal(|| drive(&SHORT, &[]).finish());
    assert!(said.contains("`rustnative.locale` has no row"), "{said}");
    assert!(said.contains("`rustnative.of-nobody` has a row"), "{said}");
    assert!(said.contains("`rustnative.layout-direction` has two rows"), "{said}");
}

#[test]
fn a_key_that_arrives_though_nothing_feeds_it_is_a_fault() {
    const DENIED: [(&str, Feed); 15] = {
        let mut rows = FEEDS;
        rows[8] = (keys::SAFE_AREA.name(), NO_HOST);
        rows
    };
    let said = refusal(|| drive(&DENIED, &[]).finish());
    assert!(said.contains("`rustnative.safe-area` is fed by nothing"), "{said}");
}

#[test]
fn a_value_that_did_not_arrive_or_was_there_before_is_a_fault() {
    let mut seen = drive(&FEEDS, &[]);
    let said = refusal(|| seen.arrived(&keys::WINDOW_WIDTH, &800));
    assert!(said.contains("did not reach the component"), "{said}");
    let said = refusal(|| seen.arrived(&keys::WINDOW_WIDTH, &700));
    assert!(said.contains("proves nothing"), "{said}");
    let said = refusal(|| seen.arrived(&keys::TEXT_SCALE, &keys::TEXT_SCALE.default_value()));
    assert!(said.contains("proves nothing"), "{said}");
}

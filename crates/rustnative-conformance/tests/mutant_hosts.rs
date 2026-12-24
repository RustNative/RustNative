//! Measuring the instruments (`PLAN.md` Task 3.11, L4.8, L4.9): every
//! guarantee suite fails against a host that breaks exactly what it checks,
//! and every driver action is witnessed by at least one suite — so no suite
//! passes because it asserts nothing, and no action is one the suites would
//! not notice going missing.

use std::any::Any;
use std::panic::catch_unwind;

use rustnative_conformance::mutants::{ACTIONS, ALL, MutantHost, Mutation};
use rustnative_conformance::suites;

#[test]
fn the_mutants_without_a_fault_pass_every_suite() {
    // The control: the mutants' driver, with nothing broken, passes, so
    // each mutant below fails for its fault alone — and so does the wrapper
    // the remounting and leaking mutants put around the tree, for the
    // suites those break.
    suites::all(&mut MutantHost::faithful());
    let mut wrapped = MutantHost::new(Mutation::Wrapped);
    suites::typing_renders_only_the_owning_component(&mut wrapped);
    suites::scrolling_renders_nothing(&mut wrapped);
    suites::one_message_is_one_render(&mut wrapped);
    suites::no_message_after_unmount(&mut wrapped);
    suites::mount_unmount_returns_to_baseline(&mut wrapped);
}

#[test]
fn every_suite_has_a_mutant() {
    let names: Vec<&str> = ALL.iter().map(|(name, _, _, _)| *name).collect();
    assert_eq!(names, suites::NAMES, "one mutant per suite of `suites::all`, in order");
}

/// The message a panic carried.
fn message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}

// U38 fix round 1 (review L3): each mutant fails its suite on the assertion
// that names its fault, not on any panic at all.
#[test]
fn every_suite_fails_against_the_host_that_breaks_it() {
    for (suite_name, run_suite, mutant, expected) in ALL {
        let result = catch_unwind(|| run_suite(&mut mutant()));
        let failure = result.err().map(|payload| message(payload.as_ref()));
        assert!(
            failure.is_some(),
            "suite {suite_name} passed against a host that breaks it: it asserts nothing"
        );
        let failure = failure.unwrap_or_default();
        assert!(
            failure.contains(expected),
            "suite {suite_name} failed against its mutant, but not on `{expected}`: {failure}"
        );
    }
}

// U38 fix round 1 (review M3): a host that never runs a suite's script
// reaches none of its assertions; every suite fails on it all the same.
#[test]
fn every_suite_fails_on_a_host_that_never_runs_its_script() {
    for (suite_name, run_suite, _, _) in ALL {
        let result = catch_unwind(|| run_suite(&mut MutantHost::new(Mutation::NeverRuns)));
        let failure = result.err().map(|payload| message(payload.as_ref())).unwrap_or_default();
        assert!(
            failure.contains("not once"),
            "suite {suite_name} passed on a host that never ran its script: {failure}"
        );
    }
}

// U36: a mutation that replaces one driver action with a no-op fails at
// least one suite.
#[test]
fn every_driver_action_is_witnessed_by_a_suite() {
    for action in ACTIONS {
        let result = catch_unwind(|| suites::all(&mut MutantHost::skipping(*action)));
        assert!(result.is_err(), "every suite passed with {action:?} doing nothing");
    }
}

// U38 fix round 1 (review L1): `suites::all` and `suites::NAMES` are kept
// by hand, so the source of one is read and compared with the other — a
// suite named and not run, or run and not named, fails here. (A macro
// would hide `all`'s calls from `tools/ratchets/claims.py`.)
#[test]
fn every_suite_all_runs_is_named_in_order() {
    let source = include_str!("../src/suites.rs");
    let body = source
        .split("pub fn all(host: &mut impl ConformanceHost) {")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("suites.rs defines `all`");
    let called: Vec<&str> =
        body.lines().filter_map(|line| line.trim().strip_suffix("(host);")).collect();
    assert_eq!(called, suites::NAMES, "`suites::all` and `suites::NAMES` differ");
}

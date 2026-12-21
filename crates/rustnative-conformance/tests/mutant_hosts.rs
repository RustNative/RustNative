//! Measuring the instruments (`PLAN.md` Task 3.11, L4.8, L4.9): every
//! guarantee suite fails against a host that breaks exactly what it checks,
//! and every driver action is witnessed by at least one suite — so no suite
//! passes because it asserts nothing, and no action is one the suites would
//! not notice going missing.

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
    let names: Vec<&str> = ALL.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(names, suites::NAMES, "one mutant per suite of `suites::all`, in order");
}

#[test]
fn every_suite_fails_against_the_host_that_breaks_it() {
    for (suite_name, run_suite, mutant) in ALL {
        let result = catch_unwind(|| run_suite(&mut mutant()));
        assert!(
            result.is_err(),
            "suite {suite_name} passed against a host that breaks it: it asserts nothing"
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

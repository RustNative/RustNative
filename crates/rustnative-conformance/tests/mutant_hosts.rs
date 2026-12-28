//! Measuring the instruments (`PLAN.md` Task 3.11, L4.8, L4.9): every
//! guarantee suite fails against a host that breaks exactly what it checks,
//! and every driver action is witnessed by at least one suite — so no suite
//! passes because it asserts nothing, and no action is one the suites would
//! not notice going missing.

use std::any::Any;
use std::panic::catch_unwind;

use rustnative_conformance::host::Means;
use rustnative_conformance::mutants::{ACTIONS, ALL, MutantHost, Mutation, READ_ONLY};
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
    suites::animation_frames_render_nothing(&mut wrapped);
}

#[test]
fn every_suite_has_a_mutant() {
    let mut names: Vec<&str> = ALL.iter().map(|(name, _, _, _)| *name).collect();
    names.dedup();
    assert_eq!(names, suites::NAMES, "a mutant or more per suite of `suites::all`, in order");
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

#[test]
fn the_read_only_suites_see_each_further_fault() {
    let assistive = (
        suites::assistive_technology_is_told_what_is_read_only as fn(&mut MutantHost),
        Mutation::Without(Means::Assistive),
        "Date: the driver does not change it by Assistive",
    );
    let further = READ_ONLY.iter().map(|(mutation, expected)| {
        (suites::a_read_only_control_takes_no_change as fn(&mut MutantHost), *mutation, *expected)
    });
    for (suite, mutation, expected) in further.chain([assistive]) {
        let failure = catch_unwind(|| suite(&mut MutantHost::new(mutation))).err();
        let failure = failure.map(|payload| message(payload.as_ref())).unwrap_or_default();
        assert!(failure.contains(expected), "{mutation:?}: not `{expected}` in: {failure}");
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

/// Every public function that takes a conformance host, in `suites.rs` and
/// the files of `suites/`, is a suite `NAMES` lists, so none can be defined and
/// then run nowhere (U38 re-review 1, R6).
#[test]
fn every_suite_defined_is_named() {
    let mut defined: Vec<String> = [
        include_str!("../src/suites.rs"),
        include_str!("../src/suites/geometry.rs"),
        include_str!("../src/suites/input.rs"),
        include_str!("../src/suites/read_only.rs"),
        include_str!("../src/suites/session.rs"),
    ]
    .iter()
    .flat_map(|source| source.split("pub fn ").skip(1))
    .filter_map(|rest| {
        let (name, after) = rest.split_once('(')?;
        after.trim_start().starts_with("host: &mut impl ConformanceHost").then(|| name.to_owned())
    })
    .filter(|name| name != "all")
    .collect();
    defined.sort();
    let mut named: Vec<String> = suites::NAMES.iter().map(|name| (*name).to_owned()).collect();
    named.sort();
    assert_eq!(
        defined, named,
        "a suite is defined but not in `suites::NAMES` (and `all`), or the reverse"
    );
}

// Branch review C2: this one mounted the whole tree anew, and the message that
// failed the suite was the new component's, not the unmounted one's.
#[test]
fn the_mutant_whose_task_outlives_its_component_mounts_nothing_anew() {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    use rustnative_conformance::host::ConformanceHost as _;
    use rustnative_conformance::suites::Probe;
    use rustnative_core::{Component, Event, Node, Size, Window};

    struct Counted(Probe, Rc<Cell<u32>>);
    impl Component for Counted {
        type Props = Probe;
        type Message = ();
        fn new(_: Probe) -> Self {
            unreachable!("the host is given the root")
        }
        fn props(&self) -> &Probe {
            &self.0
        }
        fn set_props(&mut self, probe: Probe) {
            self.0 = probe;
        }
        fn view(&self) -> Node {
            Node::button("press", "Press")
        }
        fn update(&mut self, _: Event) {}
        fn unmounted(&mut self) {
            self.1.set(self.1.get() + 1);
        }
    }

    let (probe, unmounted) = (Probe::default(), Rc::new(Cell::new(0)));
    let root = (probe.clone(), Rc::clone(&unmounted));
    let window = Window::new("counted", Size::new(100, 100));
    let mut host = MutantHost::new(Mutation::TaskOutlivesUnmount);
    host.run(window, move || Counted(root.0.clone(), Rc::clone(&root.1)), &mut |driver| {
        driver.click("press");
        driver.advance(Duration::from_millis(200));
        assert_eq!(unmounted.get(), 0, "the tree is the one that was mounted");
        assert_eq!(probe.events(), ["loaded"], "and the task it stands for has sent");
    });
}

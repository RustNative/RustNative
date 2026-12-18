// A canary for tools/ratchets/claims.py, never compiled: what Alpha's
// column (the Windows crate) may and may not cite.

mod alpha {
    fn a_helper() {}
}

mod beta {
    // A test in a sibling of the module a reference names.
    #[test]
    fn lives_in_beta_only() {}
}

// A test inside a macro body nothing invokes.
macro_rules! never_invoked {
    () => {
        #[test]
        fn macro_only_never_invoked() {}
    };
}

// A test inside a macro body this crate invokes.
macro_rules! invoked {
    () => {
        #[test]
        fn macro_test_that_is_invoked() {}
    };
}

invoked!();

#[test]
fn runs_the_suite_alpha_runs() {
    rustnative_conformance::planted_suites::a_suite_alpha_runs(&mut AlphaHost);
}

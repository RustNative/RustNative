// A canary for tools/ratchets/claims.py, never compiled: a suite called
// from production code in a file that also holds an unrelated test.

fn not_a_test() {
    rustnative_conformance::planted_suites::suite_called_only_from_production(&mut AlphaHost);
}

#[test]
fn an_unrelated_test() {}

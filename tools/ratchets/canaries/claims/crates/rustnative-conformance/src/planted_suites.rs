// A canary for tools/ratchets/claims.py, never compiled: shared suites.

// A suite no test of any backend runs.
pub fn suite_that_no_test_ever_runs(host: &mut impl ConformanceHost) {}

// A suite Alpha's crate runs from a test.
pub fn a_suite_alpha_runs(host: &mut impl ConformanceHost) {}

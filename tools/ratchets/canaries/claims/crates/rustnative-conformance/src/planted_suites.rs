// A canary for tools/ratchets/claims.py, never compiled: shared suites.

// A suite no test of any backend runs.
pub fn suite_that_no_test_ever_runs(host: &mut impl ConformanceHost) {}

// A suite Alpha's crate runs from a test.
pub fn a_suite_alpha_runs(host: &mut impl ConformanceHost) {}

// Called only from a non-test fn.
pub fn suite_called_only_from_production(host: &mut impl ConformanceHost) {}

// Named only in comments of a tests/ file.
pub fn suite_named_only_in_a_comment(host: &mut impl ConformanceHost) {}

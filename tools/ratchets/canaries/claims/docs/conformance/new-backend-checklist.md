# Canary: a checklist that disagrees with the status

| # | Obligation | Alpha | Beta |
| --- | --- | --- | --- |
| 1 | Something | `rustnative-core/tests/affinity.rs`; Alpha's crate (Windows) holds `platform::tests::capabilities_only_advertise_realized_backend_features` | n/a |
| 2 | Something else | — | — |
| 3 | A test only another backend has | `capability_tests::capabilities_only_advertise_realized_backend_features` | `ghost_test` |
| 4 | A missing name under a module that exists, and an API cited as a test | `platform::tests::a_test_nobody_ever_wrote`; `native_window_handle`, which API `native_window_handle` cites correctly; `platform::tests::capabilities_only_advertise_realized_backend_features` | n/a |
| 5 | A test in a sibling module, in an uninvoked macro, and a suite no test runs | `planted_probe::alpha::lives_in_beta_only`; `planted_probe::macro_only_never_invoked`; `planted_suites::suite_that_no_test_ever_runs`; real ones: `planted_probe::beta::lives_in_beta_only`, `planted_probe::macro_test_that_is_invoked`, `planted_suites::a_suite_alpha_runs` | n/a |
| 6 | An API name standing in for the test | API `native_window_handle` | n/a |
| 7 | A macro named in a comment, a suite run from production code or named in a comment, and a directory of fixtures | `planted_probe::macro_test_only_mentioned_in_a_comment`; `planted_suites::suite_called_only_from_production`; `planted_suites::suite_named_only_in_a_comment` | n/a |
| 8 | Fixtures, not tests | `rustnative-windows/tests/fixtures_only` | n/a |

# Canary: a checklist that disagrees with the status

| # | Obligation | Alpha | Beta |
| --- | --- | --- | --- |
| 1 | Something | `rustnative-core/tests/affinity.rs`; Alpha's crate (Windows) holds `platform::tests::capabilities_only_advertise_realized_backend_features` | n/a |
| 2 | Something else | — | — |
| 3 | A test only another backend has | `capability_tests::capabilities_only_advertise_realized_backend_features` | `ghost_test` |
| 4 | A missing name under a module that exists, and an API cited as a test | `platform::tests::a_test_nobody_ever_wrote`; `native_window_handle`, which API `native_window_handle` cites correctly | n/a |

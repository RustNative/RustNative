# Canary: a checklist that disagrees with the status

| # | Obligation | Alpha | Beta |
| --- | --- | --- | --- |
| 1 | Something | `rustnative-core/tests/affinity.rs`; Alpha's crate (Windows) holds `platform::tests::capabilities_only_advertise_realized_backend_features` | n/a |
| 2 | Something else | — | — |
| 3 | A test only another backend has | `capability_tests::capabilities_only_advertise_realized_backend_features` | `ghost_test` |

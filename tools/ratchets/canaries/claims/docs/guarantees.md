# Canary: guarantees naming tests that do not exist

The claims checker (`tools/ratchets/claims.py --self-test`) must reject
every false reference here and accept the true ones.

| Guarantee | Headless | Windows |
|---|---|---|
| A real test, by file | `rustnative-core/tests/affinity.rs` | `affinity.rs::no_such_test_in_this_file` |
| A test never written | `a_test_that_was_never_written` | `crates/rustnative-core/tests/no_such_suite.rs` |
| Real tests, by name | `suites::typing_renders_only_the_owning_component`; a helper is not a test: `architecture.rs::module_map` | `Prose`, `rn.caps()`, `keys::SAFE_AREA`, `/_rn/inspect.json` |

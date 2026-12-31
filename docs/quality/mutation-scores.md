# Mutation scores

The weekly `mutants.yml` workflow (plan Task 1.8; also started by hand) runs
`cargo mutants` over each crate below, in parts, and writes one row per crate
to the run summary, with each part's `mutants.out` as an artifact
(`tools/gate/mutants.py`: the share of the mutants that built which the tests
noticed, a hang included, and how many were not reached: such a run has no
score). No browser runs there (`tools/gate/mutants.sh`): a mutant that only a
browser test would notice counts as missed. It wants a test below the browser;
where there can be none, `.cargo/mutants.toml` leaves it out, with the reason. The update channel and the server's critical files
fail the job under 90 % (plan Tasks 1.8 and 4.2). This
table is copied from a reviewed run by hand: no bot commits to master. A
missed mutant in the security-critical set (the update channel, the
server's auth, security and cache code) is a missing test; per push,
`mutants-diff` in `ci.yml` checks the lines the push changed.

| Crate | Caught | Missed | Timeout | Unviable | Run | Reviewed |
| --- | --- | --- | --- | --- | --- | --- |
| rustnative-types | — | — | — | — | not run yet | |
| rustnative-update | — | — | — | — | not run yet | |
| rustnative-i18n | — | — | — | — | not run yet | |
| rustnative-markup | — | — | — | — | not run yet | |
| rustnative-style | — | — | — | — | not run yet | |
| rustnative-server (auth, security, cache) | — | — | — | — | not run yet | |

## Mutants that stay without a test

Looked at one by one, each put in by hand (2026-12-31). They stay in the list of
the missed: a pattern in `.cargo/mutants.toml` would hide others of the same
function and operator that the tests do notice.

| In `rustnative-webgen`, `src/changes.rs` | Why |
| --- | --- |
| `holds_mut`: without the arm for a `Result`, or with `&&` in it | a `Result` that holds a `&mut` is refused where it is made. The arm stays, so that this file does not depend on that |
| `read`: the guard of the arm for a reference is `false` | `visit_expr` does the same with a `&` |
| `known`: `number \|\| from`, `.. \|\| READING`, `number && (String, Vec ..)` | the functions that only these let through (`i32::abs`, `String::len`) are not in the subset and are refused as that. With `.. \|\| READING` two that are get through too: `IntoIterator::into_iter`, whose refusal in a sort is needless, and `String::from_str`, which is translated wrongly wherever it stands. Both are in OWED.md |
| `function`: the guard of the arm for a reference is `true` | it takes `&mut f` of a function that is seen to change nothing, and of no other. That refusal is needless too, and stands there |
| `visit_item` does nothing | an item inside a function is refused where it is translated |

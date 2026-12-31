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

| Crate | Caught | Missed | Timeout | Unviable | Score | Run | Reviewed |
| --- | --- | --- | --- | --- | --- | --- | --- |
| rustnative-types | 23 | 19 | 0 | 8 | 54.8 % | 53002746541 | 2026-12-31 |
| rustnative-update | 172 | 14 | 6 | 24 | 92.7 % | 53002746541 | 2026-12-31 |
| rustnative-i18n | 483 | 85 | 15 | 37 | 85.4 % | 53002746541 | 2026-12-31 |
| rustnative-markup | 643 | 287 | 27 | 80 | 70.0 % | by hand | 2026-12-31 |
| rustnative-style | 907 | 389 | 20 | 144 | 70.4 % | 53002746541, two of three parts by hand | 2026-12-31 |
| rustnative-server (auth, security, cache) | 418 | 53 | 1 | 80 | 88.8 % | 53002746541 | 2026-12-31 |

This was the first run, of the commit of push 3. Four of its parts, both of
`markup` and two of the three of `style`, broke off with their runner, whose
memory an endless mutant had filled. They were run on a PC under Linux, on the
commit of push 4 with a limit of memory (`tools/gate/mutants.sh`). One mutant
of `markup`'s formatter fell to a timeout by a hair there, and is one that no
test notices. Tests for a part of what was missed have been written since.

## Mutants that stay without a test

Looked at one by one, each put in by hand (2026-12-31). They stay in the list of
the missed: a pattern in `.cargo/mutants.toml` would hide others of the same
function and operator that the tests do notice.

| In `rustnative-i18n` | Why |
| --- | --- |
| `normalize_locale`: `part.len() != 3` for a region of digits | digits are the same in capitals |
| `normalize_locale`: `index >= 0` | only a tag that is private from its first letter (`x-us`) is written otherwise, and then as the standard has it; its catalogue is found either way |

| In `rustnative-webgen` | Why |
| --- | --- |
| `holds_mut`: without the arm for a `Result`, or with `&&` in it | a `Result` that holds a `&mut` is refused where it is made. The arm stays, so that this file does not depend on that |
| `known`: `number \|\| from` | the functions that only this lets through (`i32::abs`) are not in the subset and are refused as that |
| `function`: the guard of the arm for a reference is `true` | it takes `&mut f` of a function that is seen to change nothing, and of no other. That refusal is needless, and stands in OWED.md |
| `visit_item` does nothing | an item inside a function is refused where it is translated |
| `tokens`: without the arm for a sign, a word or a literal, or with a guard that is `false` | each is tried as a closure then and is none, which only takes longer |
| `tokens`: the guard for a `move` without a closure is `false` | only the body of a `macro_rules!` that is declared and never called has such a one; there it refuses without need |
| `apart`: without the arm for a `Result` or a tuple, or with `&&` in it | Rust compares them only with their own type, so rustc refuses what these would |
| `apart`: without the arm for a `&mut` | no program is known in which the type still has it there: a `&mut` in a list or a tuple is refused where it is made, and so is `.eq()` of an iterator |
| `move_closure`: without the arm for a number or a function, or with a guard that is `false` | `rn.clone` gives both back as they are; the JavaScript is longer |

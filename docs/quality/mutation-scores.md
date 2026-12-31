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

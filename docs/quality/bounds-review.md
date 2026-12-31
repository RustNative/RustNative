# Bounds to review

Some limits in the gates were chosen by judgment, not from measurements. This
page says which, why the number is what it is, and when somebody looks at it
again. A bound is not a finding: until its review it holds as written.

**The rule.** Each bound is reviewed three months after its gate starts to
block. At the review, take the changes that passed in those months: if nine of
ten did better than a stricter number, the bound moves to that number. It never
moves the other way without a reason beside it.

A gate that does not block yet has no date. Whoever takes it out of
`tools/ratchets/quarantine.toml` writes the date here in the same commit.

| Bound | Where it is set | Why this number | Blocks since | Review on |
| --- | --- | --- | --- | --- |
| 80 % of a push's changed lines are run by a test | `ci.yml`, job `coverage` | a common starting point | not yet (quarantined) | three months after it blocks |
| no missed mutant, and none that was not reached, in the changed lines of the update channel and of the server's auth, security and cache code | `ci.yml`, job `mutants-diff` | a missed mutant there is a missing test | not yet (quarantined) | three months after it blocks |
| a mutation score of at least 90 % for the update channel and the server's critical files | `mutants.yml`, job `mutants-score` | a common starting point; both were at 100 % in the run of 31 December 2026 (`mutation-scores.md`) | 31 December 2026 | 31 March 2027 |
| a mutation score of 70 % elsewhere | nowhere: [`mutation-scores.md`](mutation-scores.md) tells the scores | a common starting point | nothing enforces it | after the first weekly run |
| 1 024 cases for each property test on a push, 100 000 a night | `ci.yml` and `nightly.yml`, `PROPTEST_CASES` | what fits the hour that a push has | 1 024: from the start | when the first nightly run's minutes are known |
| soak: memory, heap, handles and threads grow by at most 5 % an hour | `soak.yml` | a first guess; the plan asked for 1 % | not yet run | after the first weekly runs: set it from their samples, towards 1 % |
| markup nests at most 160 levels | `MAX_DEPTH` in `rustnative_markup::parse` | what fits a stack of 2 MiB in a debug build | from the start | when a real file comes within a quarter of it |

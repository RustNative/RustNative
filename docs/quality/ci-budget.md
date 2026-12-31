# CI budget

Gap E13 of the layer-solidity plan. Runner time is finite even on a public
repository: hosted runners are free here, but a run holds the account's
concurrent-job slots (20 on the free plan) and its results arrive only when
its slowest job ends. An over-budget nightly is the one that gets disabled
in frustration, and a disabled job is enforcement silently removed.

## The budget

| Workflow | Bound | Measured as |
| --- | --- | --- |
| `ci.yml`, per push | 60 min wall clock (L11.3) | the slowest blocking job |
| `nightly.yml`, nightly | 6 h wall clock (E13) | from the run's start to its last job's end |
| `nightly.yml`, weekly | 6 h wall clock | the same, for the Sunday run |
| `mutants.yml`, weekly | 6 h wall clock | the same, begun six hours after that one |

Concurrent-job slots are the second limit: a run may hold at most 12 of the
account's 20 at once, so a push during the nightly still gets runners.
`strategy.max-parallel` is the knob that trades slots for wall clock.

**When a run exceeds its bound, reduce the per-target fuzz time first, then
the iterations of repeated runs, before removing any job.** A job is never
deleted to fit the budget or to unblock master (E14): it is quarantined in
`tools/ratchets/quarantine.toml` with an owner and an expiry.

## Where the time goes

Measured: push run 39906090913 (2026-10-23, warm caches), per job. Estimated:
jobs that have not run yet; replace each estimate with the first run's
figure. A job's `timeout-minutes` caps it whatever the estimate says.

### Per push (`ci.yml`)

| Job | Minutes | Source |
| --- | --- | --- |
| build + test (windows) | 14.7 | measured; the slowest job |
| Android backend (emulator) | 8.0 | measured |
| build + test (ubuntu) | 7.9 | measured |
| budgets (8 legs) | 2.4–7.1 each | measured |
| every other existing job | ≤ 2.1 each | measured |
| fuzz smoke (20 legs, U23) | ~4 each (build + 60 s) | estimate |
| feature combinations (2 legs) | ~10 | estimate: 119 `cargo check`s on Ubuntu took 6 minutes on the development machine (6 jobs, the dependencies partly built) |
| claimed targets (3 legs) | ~10 | estimate |
| cargo publish --dry-run (2 legs, master only, U50) | ~25 | estimate: the 30 packages built one after another |
| Windows cross + Wine | ~20 | estimate |
| terminal tests (macOS) | ~5 | estimate |
| browser runtime in Firefox, in Safari (2 jobs, U41) | ~10 each | estimate |
| coverage | ~20 | estimate: an instrumented workspace test run |
| mutants on changed lines (11 parts, 8 at a time) | 0–120 | depends on the diff, which is that of all the commits pushed. Estimate: a minute a mutant without the browser tests, against the three measured with them (575 mutants, 2026-12-30). A part stops at 100 and says how many it did not reach: then divide its set into more |
| deployment exports (U47) | ~20 | estimate: a release build of the notes server, an image build, and a ZAP baseline |
| public API snapshots (U26) | 3.4 | measured: run 52991045952 (2026-12-31) |

Wall clock is the slowest job: about 25 minutes, inside the hour. The jobs run
in parallel, so the 20 fuzz legs and the new matrix jobs cost slots, not
wall time.

### Nightly (`nightly.yml`, every day) — bound 6 h wall clock

| Job | Wall minutes | Slots | Cap | Source |
| --- | --- | --- | --- | --- |
| fuzz, 20 targets × (≈4 build + 60 fuzz), 6 at a time | ~260 (4 waves × ~65) | 6 | 80 per leg | estimate |
| property tests at 100 000 cases (U23), then the width table's staleness (U26, a few minutes) | ~120 | 1 | 300 | measured on an Apple M6 (2026-12-28): 74 tests, 54 processor minutes, about 42 one test program after another; a runner taken as half as fast, and a release build |
| Miri (types, interop, core), one after another | ~90 | 1 | 75 per leg | estimate |
| ASan (terminal, interop), then in its slot the tests as an optimized build | ~25 + ~60 | 1 | 45 + 150 | estimate; the optimized tests took over three hours on a busy Windows machine |
| ASan (GTK backend) | ~30 | 1 | 60 | estimate |
| TSan (core), then in its slot the line and branch coverage | ~20 + ~30 | 1 | 45 + 60 | estimate |
| TSan (server, sync, observe), then in its slot the Kani proofs | ~25 + ~15 | 1 | 60 + 45 | estimate; TSan's from before it built the WebAssembly example and had to drive a browser |
| **Run** | **~260** (the fuzz waves; the rest run beside them) | **12** | | inside 6 h |

Fuzzing is the hour per target that task 1.4 set: 20 runner-hours a night,
but six legs at a time, so about four and a third hours of wall clock.
Even at every cap (four waves of 80 minutes, property tests at 300) the run
ends inside six hours. The corpus cache carries each night's search into the
next. Over budget, cut `-max_total_time` first, as E13 says.

### Weekly (`nightly.yml`, Sunday) — bound 6 h wall clock

| Job | Wall minutes | Slots | Cap | Source |
| --- | --- | --- | --- | --- |
| fuzz canary, then in its slot every feature combination | ~10 + ~20 | 1 | 30 + 90 | estimate: 177 `cargo check`s on Ubuntu, half as many again as per push |
| flakes, 20 runs (Ubuntu) | ~100 | 1 | 330 | estimate: 20 × the ~5 min test step of `build + test (ubuntu)` |
| flakes, 20 runs (Windows) | ~240 | 1 | 330 | estimate: 20 × ~12 min |
| Application Verifier | ~25 | 1 | 60 | estimate |
| newest stable (2 legs) | ~10 | 2 | 30 | estimate |
| **Run** | **~240** (the Windows flake runs) | **6** | | inside 6 h |

Task 1.6 asked for the twenty flake runs nightly. That is a plan deviation:
they run weekly. Forty full-suite runs a night hold two slots for four hours
beside the fuzz waves, and the Windows leg alone would take two thirds of
the nightly bound. Run them nightly only if a measured nightly run leaves
room.

### Mutants (`mutants.yml`, Sunday, or by hand) — bound 6 h wall clock

| Job | Wall minutes | Slots | Cap | Source |
| --- | --- | --- | --- | --- |
| mutants, 16 parts of 6 crates, 8 at a time | 1.4–81: types 1, update 8, style 16, server 20–26, i18n 45 and 81 | 8 | 120 per part, of which 100 for the mutants | measured: run 53002746541 (2026-12-31). The two parts of markup and two of style's broke off there; on a PC with 3 jobs they took 4 to 13 minutes |
| their scores | 0.3 | 1 | 10 | measured, the same run |
| **Run** | **81** (the longer part of i18n) | **8** | | inside 6 h, at every cap too |

Mutation testing covers six crates rather than the whole workspace: the
small crates with pure logic (types, update, i18n, markup, style) and the
server's auth, security and cache files. A whole-workspace run would not
fit any bound. Add a crate only when a measured run shows room for it.

## Keeping it honest

- After the first scheduled run of each workflow, replace every estimate
  above with its measured figure (owed: `docs/superpowers/plans/layer-solidity/OWED.md`).
- Re-check this page whenever a job is added to either workflow (L11 Q10).

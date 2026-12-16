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
| `nightly.yml`, nightly | 6 h of runner time | the sum over every job of the run |
| `nightly.yml`, weekly | 12 h of runner time | the sum over every job of the Sunday run |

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
| budgets (7 legs) | 2.4–7.1 each | measured |
| every other existing job | ≤ 2.1 each | measured |
| fuzz smoke (18 legs, U23) | ~4 each (build + 60 s) | estimate |
| feature combinations (2 legs) | ~25 | estimate: 111 `cargo check`s on Ubuntu |
| claimed targets (3 legs) | ~10 | estimate |
| Windows cross + Wine | ~20 | estimate |
| terminal tests (macOS) | ~5 | estimate |
| newest-stable clippy (2 legs) | ~6 | estimate |
| coverage | ~20 | estimate: an instrumented workspace test run |
| mutants on changed lines | 0–90 | depends on the diff; capped at 90 |

Wall clock is the slowest job: about 25 minutes, inside the hour. The jobs run
in parallel, so the 18 fuzz legs and the new matrix jobs cost slots, not
wall time.

### Nightly (`nightly.yml`, every day) — bound 360 min

| Job | Minutes | Cap | Source |
| --- | --- | --- | --- |
| fuzz, 18 targets × (≈4 build + 4 fuzz) | ~144 | 18 × 20 | estimate |
| property tests at 100 000 cases (U23) | ~60 | 300 | estimate; measure first |
| Miri (types, core, interop) | ~60 | 75 | estimate |
| ASan (terminal, interop) | ~25 | 45 | estimate |
| ASan (GTK backend) | ~30 | 60 | estimate |
| TSan (core) | ~20 | 45 | estimate |
| TSan (server, sync, observe) | ~25 | 60 | estimate |
| **Total** | **~364** | | at the bound |

The fuzz time was the reduction. Task 1.4 set an hour per target: 18 hours a
night on its own. Per E13's rule it is four minutes per target, and the
corpus cache carries each night's search into the next, so coverage still
accumulates. Property tests are the unknown. If the first run takes more
than about 60 minutes, cut fuzz time to three minutes per target before
touching anything else.

### Weekly (`nightly.yml`, Sunday) — bound 720 min

| Job | Minutes | Cap | Source |
| --- | --- | --- | --- |
| fuzz canary | ~10 | 20 | estimate |
| flakes, 20 runs (Ubuntu) | ~100 | 330 | estimate: 20 × the ~5 min test step of `build + test (ubuntu)` |
| flakes, 20 runs (Windows) | ~240 | 330 | estimate: 20 × ~12 min |
| mutants, 6 crates | ~250 | 6 × 75 | estimate |
| Application Verifier | ~25 | 60 | estimate |
| **Total** | **~625** | | |

Task 1.6 asked for the twenty flake runs nightly. Forty full-suite runs a
night (two OSes) would cost about 340 minutes, which leaves nothing of the
nightly bound for the rest. They run weekly instead, and that is the second
lever in the rule. Run them nightly only if the nightly total, measured,
leaves room.

Mutation testing covers six crates rather than the whole workspace: the
small crates with pure logic (types, update, i18n, markup, style) and the
server's auth, security and cache files. A whole-workspace run would not
fit any bound. Add a crate only when a measured run shows room for it.

## Keeping it honest

- After the first scheduled run of each workflow, replace every estimate
  above with its measured figure (owed: `docs/superpowers/plans/layer-solidity/OWED.md`).
- Re-check this page whenever a job is added to either workflow (L11 Q10).

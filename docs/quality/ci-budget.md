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
| `nightly.yml`, flakes | 6 h wall clock | the same, for the Saturday run, begun seven hours after that night's |

Concurrent-job slots are the second limit: a run may hold at most 12 of the
account's 20 at once, so a push during the nightly still gets runners.
`strategy.max-parallel` is the knob that trades slots for wall clock.

**When a run exceeds its bound, reduce the per-target fuzz time first, then
the iterations of repeated runs, before removing any job.** A job is never
deleted to fit the budget or to unblock master (E14): it is quarantined in
`tools/ratchets/quarantine.toml` with an owner and an expiry.

## Where the time goes

Measured: push run 53008590741 (2026-12-31), per job, where no other run is
named. Estimated: jobs that have not run yet; replace each estimate with the
first run's figure. A job's `timeout-minutes` caps it whatever the estimate says.

### Per push (`ci.yml`)

| Job | Minutes | Source |
| --- | --- | --- |
| build + test (windows), in two parts | 41.0, 38.2 | measured: run 53026212630 (2026-12-31), the command, web and server crates first; of the tests' steps 35.4 and 27.5, of the interactive ones 3.9 and 5.0. In one job it took 74.2 and 76.4 (runs 52991045952 and 53008590741). Run 53085036594 (2027-01-01) took longer, 33.4 and 51.1 |
| build + test (ubuntu) | 32.5–47.5 | measured: the longest in run 53085036594 (2027-01-01), which went on past a red test; 40.9 of it the tests |
| Android backend (emulator, API 35) | 23.8 | measured |
| Android backend (emulator, API 26) | 11.8 | measured |
| mutants on changed lines (11 parts, 8 at a time) | 0–120 | depends on the diff, which is that of all the commits pushed; the longest part took 21.7. Estimate: a minute a mutant without the browser tests, against the three measured with them (575 mutants, 2026-12-30). A part stops at 100 and says how many it did not reach: then divide its set into more |
| coverage | 14.6–46.0 | measured: the first stopped at a red test, which it no longer does; the second in run 53222409219 (2027-01-02), 44.5 of it the tests, with each property test's own number of cases; it draws 64 since. Its limit is 60, where it was 45: a run that the clock ends has no figure |
| Windows cross + Wine | 13.1 | measured |
| browser runtime in Safari, in Firefox (2 jobs, U41) | 12.1, 4.3 | measured |
| Linux backend (Fedora, Ubuntu, Arch, Weston) | 10.6, 9.6, 7.7, 6.4 | measured |
| budgets (8 legs) | up to 9.6 | measured |
| cargo publish --dry-run (2 legs, master only, U50) | 9.0, 5.9 | measured |
| feature combinations (2 legs) | up to 5.7 | measured |
| deployment exports (U47) | 5.1 | measured |
| fuzz smoke (20 legs, U23) | up to 4.9 | measured |
| claimed targets (3 legs) | up to 4.8 | measured |
| the core's tests without `threads` and `os-random`, a step of `headless` | 1.7 | measured: run 53085036594 (2027-01-01) |
| every other job | under 6 | measured |
| public API snapshots (U26) | 3.4 | measured: run 52991045952 (2026-12-31) |

Wall clock is the slowest job, once it has a runner. That was the Windows job,
over the hour, so it runs in two parts now, of about 40 minutes, as long as
Ubuntu's. The jobs run in parallel, so the 20 fuzz legs and the matrix jobs
cost slots, and wall time where a job waits for one.

### Nightly (`nightly.yml`, every day) — bound 6 h wall clock

| Job | Wall minutes | Slots | Cap | Source |
| --- | --- | --- | --- | --- |
| fuzz, 20 targets × (≈4 build + 60 fuzz), 6 at a time | ~260 (4 waves × ~65) | 6 | 80 per leg | estimate |
| property tests at 100 000 cases (U23), then the width table's staleness (U26, a few minutes) | ~215 | 1 | 300 | measured: 196.4 in run 53162085316 (2027-01-01), 188.4 of it the property tests, 88 of these `rustnative-cli`'s. Four laws came after that run; they have a step of their own with 40 000 cases, worked out from 1 000 on an Apple M6: 11 to 21 minutes each, side by side |
| Miri (types, interop, and the core in four parts), one after another | ~170 | 1 | 90 for the core's first part, 70 per other leg | 1 and 4 to 6 for the first two, measured in 53059235984 and 53105000904 (2027-01-01), and 1 and 8 in 53162085316 (the same day). The core's four legs took 45, 34, 35 and 46 there, the first time that they came to their end on a runner: 35, 32, 33 and 44 for the tests, 8 for the documentation's in the first part, and one or two a part to set up and build. On a PC (Ubuntu, four tests at once) the tests took 13, 14, 13 and 12, and 5 for the documentation's. Runners differ: on three it took 12 to 14 seconds to start one of the library's tests, where the PC needs 2, and about twice to two and a half times as long for the work itself; the fourth part had one that took 17, and three and a half times as long, for all its tests alike. The longest test took seven and a half minutes there, of the fifteen it may |
| ASan (terminal, interop), then in its slot the tests as an optimized build | ~25 + ~60 | 1 | 45 + 150 | estimate; the optimized tests took over three hours on a busy Windows machine |
| ASan (GTK backend) | ~30 | 1 | 60 | estimate |
| TSan (core), then in its slot the line and branch coverage | ~20 + ~30 | 1 | 45 + 60 | estimate |
| TSan (server, sync, observe), then in its slot the Kani proofs | ~25 + ~15 | 1 | 60 + 45 | estimate; TSan's from before it built the WebAssembly example and had to drive a browser |
| **Run** | **~260** (the fuzz waves; the rest run beside them) | **12** | | inside 6 h |

Fuzzing is the hour per target that task 1.4 set: 20 runner-hours a night,
but six legs at a time, so about four and a third hours of wall clock.
Even at every cap (four waves of 80 minutes, property tests at 300, the core's
four parts under Miri at 90 and three times 70 and its other two legs at what
they take) the run ends inside six hours. The corpus cache carries each
night's search into the next. Over budget, cut `-max_total_time` first, as E13
says.

### Weekly (`nightly.yml`, Sunday) — bound 6 h wall clock

| Job | Wall minutes | Slots | Cap | Source |
| --- | --- | --- | --- | --- |
| fuzz canary, then in its slot every feature combination | ~10 + ~20 | 1 | 30 + 90 | estimate: 177 `cargo check`s on Ubuntu, half as many again as per push |
| Application Verifier | ~25 | 1 | 60 | estimate |
| newest stable (2 legs) | ~10 | 2 | 30 | estimate |
| **Run** | **~30** | **4** | | inside 6 h |

### Flakes (`nightly.yml`, Saturday) — bound 6 h wall clock

| Job | Wall minutes | Slots | Cap | Source |
| --- | --- | --- | --- | --- |
| flakes, 10 legs of 2 passes (Windows) | 108–213 per leg | 10 | 225 per leg | reckoned from push run 53026212630 (2026-12-31): 16 to build the tests, 46 for a pass with `cargo test`, at most 151 with one test at a time |
| flakes, 10 legs of 2 passes (Ubuntu) | 47–102 per leg | 2, then those Windows leaves | 110 per leg | reckoned from the same run: 4.4, 21.5, at most 75.5 |
| their issues | ~1 | 1 | 10 | estimate |
| **Run** | **~155–315** | **12** | | 6 h when every leg needs its cap |

Twenty passes on each system do not fit one job: with the minutes above they
are 15 to 33 hours on Windows and 7 to 16 on Ubuntu. So ten legs make two
each, one with sixty-four tests at once and one with one at a time. The upper
figure of a leg takes each test program's time four times over, for the four
tests `cargo test` runs at once; the lower one takes both passes to last as
long as with `cargo test`. What `cargo nextest` needs, nobody has measured. A
leg begins no pass that cannot end within its cap, and one that is cut off is
red and says how many passes it made. If legs come back with one pass, raise
the cap and lower the number of legs; do not leave out tests.

Task 1.6 asked for the twenty passes nightly. That is a plan deviation: they
run weekly, for they fill the twelve slots a run may hold, which the night's
other jobs need. Begun by hand, `nightly.yml` runs all of its jobs at once:
they ask for 28 slots, wait for each other, and take longer than six hours.

### Mutants (`mutants.yml`, Sunday, or by hand) — bound 6 h wall clock

| Job | Wall minutes | Slots | Cap | Source |
| --- | --- | --- | --- | --- |
| mutants, 16 parts of 6 crates, 8 at a time | 1.1–78: types 1, update 9, style 12–15, server 17–24, markup 36 and 42, i18n 40 and 78 | 8 | 120 per part, of which 100 for the mutants | measured: run 53031709920 (2026-12-31), with i18n in two parts and the server in seven. They are three and six since, for the longer part of i18n came near its 100 minutes |
| their scores | 0.5 | 1 | 10 | measured, the same run |
| **Run** | **78** (the longer part of i18n) | **8** | | inside 6 h, at every cap too |

Mutation testing covers six crates rather than the whole workspace: the
small crates with pure logic (types, update, i18n, markup, style) and the
server's auth, security and cache files. A whole-workspace run would not
fit any bound. Add a crate only when a measured run shows room for it.

## Keeping it honest

- After the first scheduled run of each workflow, replace every estimate
  above with its measured figure (owed: `docs/superpowers/plans/layer-solidity/OWED.md`).
- Re-check this page whenever a job is added to either workflow (L11 Q10).

# Parked on 2 January 2027

The layer-solidity work was stopped here on purpose, so that other parts of the
project can go on. All 54 units of the plan are on `master`. This file says what
was found and is **not** mended on `master`, and where the unfinished mends are.

- Everything else that is owed or is a known limit: [`OWED.md`](OWED.md).
- What was mended: [`FIXED.md`](FIXED.md).
- A row leaves this file when its mend is on `master`, with a row in `FIXED.md`,
  or when it is moved to `OWED.md` as a limit that stays.

State of `master` at the stop: 8304fdcb3, CI run 53245909293. 76 jobs were green,
one is skipped by design, two failed: the Android emulator on API 26 (A1) and on API 35 (A2). Both
Windows jobs and coverage were green.

## Where the unfinished code is

The ids below are commits that are not on GitHub. They are refs under
`refs/parked/` in the maintainer's clone, and in the bundles of
`rustnative-tools/parked-2027-01-02/` beside it (`git bundle list-heads`,
`git fetch BUNDLE REF`). **Never push those refs:** push `master` by name.

| Ref | Commit | What it is | State |
|---|---|---|---|
| `refs/parked/push-18` | 3d5d2caf0 | 4 commits on 8304fdcb3: list tests (Windows), touch probe, OWED rows, Android 8 keyboard (A1) | Written and reviewed by a second reader; last checks cut off |
| `refs/parked/web-lists` | 0f93e5c41 | The three list faults of the web (W1 to W3), one commit to be split in three | Written; two tests red |
| `refs/parked/web-layout-measure` | 94fed23bd | A probe that compares core's layout with Chromium's, box for box (W4 to W12) | Does not compile: in case `more-select-row`, `text:` must be `value:` |
| `refs/parked/given-twice` | f84223c33 | 3 commits for content that is given twice (C1) | Tested by its author, not reviewed; base 117b21d7b |
| `refs/parked/android-15-keyboard-job` | 7a4c0d82a | A CI job, started by hand, that looks for the cause of A2 | Reviewed; never run on API 35 |
| `refs/parked/windows-uia` | 89b7148dd | A screen reader acts on no other row of a list (N1) | Two of its own tests red |
| `refs/parked/windows-contact-taken` | 03d249e9b | A contact that Windows takes away is heard to end (N2) | Held until the touch probe has answered |
| `refs/parked/windows-fonts` | a4c23656a | The fonts of an ended run go with its thread | Provisional, numbers missing |
| `refs/parked/windows-com-held` | d9da25e1f | COM stays on the thread of a run, so that the next run is accessible | Unfinished |
| `refs/parked/windows-menu-leak-test`, `refs/parked/read-only-tests` | abd09408c, 353639cd7 | Tests alone | Not checked whether still wanted |
| `refs/parked/older-core`, `refs/parked/older-core-rest` | c3b73dafa, daa4bd9ed | Older uncommitted work of the core | Untested; most of it is on `master` in another form |

## Web

**Grave: a person cannot read or reach something.**

- **W1. The rows of a virtual list with a height lie on top of each other.**
  The list item shrinks to 0 px, so a `ListView` is unreadable from two rows on,
  and fixed row heights are not kept (`DataTable` 17 px for 26, `ListView` 21 for
  28). Measured in Chromium 161; possible since the web's first commit. Mend in
  `web-lists`: each item gets its slot as in core's layout.
- **W2. A virtual list in a Live session shows one row, or those built unasked,
  until somebody scrolls it.** `rn.js` says `VisibleRangeChanged` on `scroll`
  alone. What has nothing to scroll stays so for good. Mend in `web-lists`:
  `.rn-vlist{contain:size}`, and the range is said as soon as the list has a size.
  **Breaking:** a raw virtual list without a stated size is then 0 high, as in
  core's layout; it needs a row in `docs/migration.md`.
- **W4. A scrolling column inside a column or row that does not scroll does not
  give way in a place too low.** Its last lines and what is below it are cut off
  and cannot be reached. Smallest case: Column, Column, scrolling Column with more
  than fits. `docs/web/layout-mapping.md` names the limit, not the loss. Directly
  in the column it is right.
- **W5. A container with the role Dialog never fills its parent.** It is a
  `<dialog>`, and `BASE_CSS` does not take back the browser's own
  `fit-content`. A `Fill` child is 0 px wide; at 320 px the texts of a long
  `Dialog` are cut at the window's edge.
- **W6. The rows of a grid that is too low shrink, down to nothing.** Measured
  on boxes; with texts not confirmed.

**Not grave.**

- **W3. A key pressed right after an arrow key in a Live list or tree can be
  lost**, as the rows and the keyboard's target come in two frames, about 0.5 ms
  apart. `the_keys_of_a_live_list_and_a_live_tree_mean_the_row_with_the_keyboard_in_a_browser`
  can be red so in CI: "fruit is Some(39), not Some(0)". Mend in `web-lists`.
  By reading, the native client has the same small gap.
- **W7.** A canvas without a size of its own, or that fills a row, is at least
  300 px wide (150 high) and pushes its neighbour out of sight.
- **W8.** An image and a progress bar do not fill their container.
- **W9.** The colour marks of a chart's legend are 48 px for 12 (the padding of
  an empty column; the cause is in `OWED.md`).
- **W10.** Two `Fill` children of which one has a least or greatest size of its
  own are shared out otherwise than in core.
- **W11.** A child larger than its container, aligned to the centre or the end,
  loses its start.
- **W12.** `AdaptiveNavigation` in a window of 320 px is a column at the side and
  no bar. Seen without the page's script; whether the script mends it is not known.

To finish `web-lists`: find out why a list inside a list does not ask for its
rows (`a_list_asks_for_what_it_shows_…`, the last part); save 181 bytes or raise
`runtime_all_js_kb` (719 bytes more than today, of which 512 were allowed); run
`wasm_browser`; see each test red with its mend undone; write the documents, the
budget's reason and the API snapshot; split into three commits. Nobody has begun
to mend W4 to W12. The probe is the test to begin with.

## Android

- **A1. The soft keyboard goes on Android 8 as a field takes over from what was
  typed in** (on later versions for a password field or one of several lines).
  `input::a_keyboard_stays_for_what_is_typed_in_next` is red on API 26 in every
  run. Mend: the last commit of `push-18`; 233 device tests green on API 37, and
  twelve undos each red. On API 26 it has not run: CI has to show it. Still to
  do: read it once more as product code (`RnInput`, `RnLayout`, `RnViews`,
  `rendering/mod.rs`, `rendering/realization.rs`). A limit stays: a screen that
  is rendered a second time before the focus is given may still lose the keyboard.
- **A2. The soft keyboard is sometimes not shown on Android 15, cause not
  known.** `input::a_keyboard_of_a_field_that_is_not_ours_stays` was red on API 35
  in 3 of 4 runs. In all three logs a request to show was cancelled, and Android's
  own hide at the end of a keyboard animation came last. Who cancels is not known,
  so this may be Android or ours. Next step: put `android-15-keyboard-job` on
  `master`, start `keyboard-taps.yml` by hand, and read it by the head of
  `device_tests/taps.rs`.

## Core

- **C1. What is typed is lost in content that is given twice** (rows "A field
  that is given twice" and the one after it in `OWED.md`), and a button stays
  disabled after a hidden card let go of what it was handed. Mended in
  `given-twice`: 53 long runs over 910,000 pages green; at most 0.7 % more
  instructions on the benchmarks, 4.6 % on 1,000 wrappers with a style class. To
  do: a review; clippy without all features, `property.py`, rustdoc; callgrind,
  Windows, Linux and Miri.
- **C2. Content that is handed to another window** has a number that only its own
  window knows (`OWED.md`). Idea: ids that no two trees of a process share.
  Nothing is written.
- **C3. `disabled`, `hidden` and read-only across a component's border.** Decided,
  not written: from outside they only take away; inside one component the last
  call counts. Breaking, needs a migration row.
- **C4. A developer's warning** for a field that is typed into from an old copy
  ("content copied from props into own state"). Not written. In debug builds
  only, once for a field, never with the text.
- **C5. A safe area near the largest length, beside a margin of the root,
  overflows**: a panic in a debug build, on the headless and terminal hosts. Only
  an application that sets such a value meets it. A mend, 52cae66b5
  (`refs/in/u20c/seventeen` in the Mac's bundle), was left out.

## Windows

- **N1. A UI Automation client that holds a row of a list can act on the row that
  has its window now.** Mend in `windows-uia`. Its tests
  `native_uia_a_client_that_found_a_row_before_it_went_presses_no_other` and
  `native_uia_a_row_that_comes_back_in_another_window_is_asked_there` are red each
  time, causes not known: in the first, probably the test takes for granted that
  a row's window is taken over in the same render.
- **Nine keyboard and UI Automation tests are red now and then.** In the rounds
  asked on GitHub (53245950678, with the mend of N1, before the harness was mended) 7 of 95 were
  red. Whether the new harness mends that is not measured: mend the two tests of
  N1, then start `uia-rounds.yml` with its four arms; its head says how they are read.
- **N2. A finger or pen that Windows takes away is not heard to have ended**
  (`OWED.md`). Two more facts from run 53245946823: a control that is *destroyed*
  under a finger hears no end at all (30 of 30), a hidden one does. The run did
  not answer whether `WM_POINTERCAPTURECHANGED` ever comes, as the probe itself
  was wrong; the mended probe is in `push-18`. Start `contacts.yml` once more with
  it. Without an answer then, the row stays a limit.
- **The tests of a list's rows** can be red now and then because of what other
  programs send. Mended in `push-18`, which has never run on Windows.

## Checks and CI

- **From 1 February 2027 the `lint` job is red by design**, if nothing is done
  before: most entries of `tools/ratchets/quarantine.toml` end on 31 January 2027.
  For each: make the job block (remove the entry and its `continue-on-error`), or
  sign a new date.
- **The last open box of the plan, task 1.14 step 4:** Miri and TSan block after
  a week of green nights. The first night that counts is 53162085316.
- The first weekly soak runs by itself on Sunday, 3 January 2027. Its limits in
  `soak.yml` are a first guess, to be set from its samples.
- `gate.sh lint` builds no documents, so a broken link is seen in CI only. Run
  `gate.sh doc` as well before a push.
- 169 of the 207 mutants of 2 January (53222409219, set `rest`) were never run.
- rustdoc of `rustnative-linux` failed with E0463 in some passes of the flake job
  on Ubuntu; cause not known.
- Seen red once or now and then, causes open: the terminal test on Windows that
  did not hear a Ctrl+C, and the rows on flaky tests in `OWED.md`. GitHub issues 4
  and 5 collect the nightly ones.

## Taking it up again

1. `git fetch`, then `git rebase --onto master 8304fdcb3` a copy of `push-18`; run
   its focused tests, both Windows clippies and the device tests `input`,
   `leaving`, `pressed_rows`; push. Then start `contacts.yml`.
2. `web-lists` (W1, W2, W3). These and W4 to W6 are what an application's users
   would meet first.
3. W4, W5, W6 with the probe of `web-layout-measure`.
4. `android-15-keyboard-job`, then A2 by what it says.
5. `given-twice`, then C2 to C4.
6. `windows-uia` and its rounds.
7. Before 0.1.0: the rows of `OWED.md` that begin with "user:".

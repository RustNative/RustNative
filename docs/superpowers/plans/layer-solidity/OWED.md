# Owed items

Work that could not be completed or verified on the implementation machine, with what must be run where.

- L9-F58 (new, from U01 review) — Live sealed snapshots can be replayed once on a server instance that never saw the session, within the seal lifetime (120 s), so a client can roll back or fork its own session after a restart or across instances. Closing it needs a shared consumed-seal store across instances (e.g. the app's database). Single-instance replay is refused (`crates/rustnative-sync/src/live.rs` seal floors).
- Task 3.1 step 4 (U02) — `diff_1e4_instructions`: an `iai-callgrind` instruction count of the 10⁴-children diff, and the 10⁵/10⁴ ratio measured the same way, in a Linux CI job — owed to U24. Here the ratio is checked by `diffing_ten_times_the_children_is_at_most_the_budgeted_ratio_more_work` in counted steps of diff work (`budgets/core.toml`), not instructions: valgrind is not part of this machine's toolchain.
- L3-F9 (U02) — GTK and Android realization with the fewer `Move` operations (index-only moves are gone; both backends reorder touched parents from the snapshot, so behaviour should not change) — run `cargo test -p rustnative-linux` in a Linux desktop session and the Android device suite on the Redmi — not run here: no Linux display session or device run in this unit.

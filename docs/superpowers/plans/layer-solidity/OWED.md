# Owed items

Work that could not be completed or verified on the implementation machine, with what must be run where.

- L9-F58 (new, from U01 review) — Live sealed snapshots can be replayed once on a server instance that never saw the session, within the seal lifetime (120 s), so a client can roll back or fork its own session after a restart or across instances. Closing it needs a shared consumed-seal store across instances (e.g. the app's database). Single-instance replay is refused (`crates/rustnative-sync/src/live.rs` seal floors).

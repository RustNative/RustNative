# Formats

Every format RustNative writes that something else — a later version of the
application, another process, another machine, a person — reads back
(Task 1.9 of the layer-solidity plan). A format either carries a version,
with a frozen fixture for each version that a test still loads, or is
listed as unversioned with the task that versions it.

**The rule** (also in `CONTRIBUTING.md`): changing a format is a new
version and a new fixture; old fixtures are never edited. A fixture is
today's representative value, written once, and its test asserts key
fields, not just that decoding succeeded.

## Versioned

| Format | Owning module | Version field | Fixtures | Test |
|---|---|---|---|---|
| State file (`FileStateStore`, one file per key; `store.lock` beside them is empty and only held locked by whoever writes) | `crates/rustnative-core/src/services/file_state.rs` | magic `RNS1` = version 1; no magic = version 0 (Windows, before the checksum) | `crates/rustnative-core/tests/fixtures/state/v0.state`, `v1.state` | `fixture_v0_still_loads`, `fixture_v1_still_loads` (`tests/state_formats.rs`) |
| Versioned value envelope (`VersionedStore`) | `crates/rustnative-data/src/migrate.rs` | `$version` in the envelope; a bare value is version 1 | `crates/rustnative-data/tests/fixtures/versioned-store/v1.json`, `v2.json`, `v3.json` | `the_frozen_store_formats_still_load`, `a_value_stored_by_any_version_reaches_the_latest_schema` (`tests/persistence.rs`) |
| Offline mutation queue (`OFFLINE_QUEUE_KEY` in the state store) | `crates/rustnative-data/src/mutation.rs` | `version` (2); a bare list is version 1, and any other version is set aside; an entry that does not decode stays, unsent, until it expires; `force`, `updates` (the queries it updated optimistically, since 2026-12), `claim`, and `written` (the names of the last writes, since 2026-12; its own optional `renamed` marks a queue begun over one without names) are optional, and an earlier version ignores the last three: when it writes the queue it leaves `updates` out, and the mutation is then taken to be about what it `invalidates` alone | `crates/rustnative-data/tests/fixtures/offline-queue/v1-without-keys.json` (written by hand), `v1.json`, `v2.json`, `v2-claimed.json` (written by hand), `v2-written.json`, `v2-renamed.json` | `the_frozen_offline_queue_formats_still_load`, `a_queue_of_a_later_version_is_set_aside`, `a_stored_entry_that_does_not_decode_does_not_cost_the_others`, `a_claim_from_before_the_clock_was_set_back_holds_nothing`, `the_offline_queue_of_a_build_without_keys_is_dropped_unsent` (`tests/queries.rs`) |
| Note of what a sign-out dropped from the offline queue, or the person gave up (`…offline-mutations.dropped` in the state store) | `crates/rustnative-data/src/mutation.rs` | `version` (1); another one is set aside | `crates/rustnative-data/tests/fixtures/offline-queue/dropped-v1.json` (written by hand) | `the_frozen_note_of_a_sign_out_still_loads` (`tests/queries.rs`) |
| Inspection protocol (line-delimited JSON over TCP) | `crates/rustnative-core/src/inspect/server.rs`, `inspect/mod.rs` | `version` in every request envelope = `PROTOCOL_VERSION` (1); another version is answered with an error | `crates/rustnative-core/tests/fixtures/inspect/v1.jsonl` (requests, and one reply of each shape the CLI renders) | `fixture_v1_still_loads`, `the_current_protocol_has_a_fixture` (`tests/inspect_format.rs`) |
| Update manifest | `crates/rustnative-update/src/lib.rs` | implicit: version 2 signs a `size`; version 1 (none) is refused by design, so every download is bounded | `crates/rustnative-update/tests/fixtures/manifest/v1.json`, `v2.json` | `the_version_1_fixture_is_refused_and_version_2_loads` (`tests/refusals.rs`) |
| Update records (a model's `current`) | `crates/rustnative-update/src/lib.rs` | implicit: version 1 wrote any string, version 2 a strict version | `crates/rustnative-update/tests/fixtures/records/v1/current` | `a_model_recorded_before_strict_versions_keeps_updating` (`tests/refusals.rs`); version 2 is what every other test there writes |
| Device payloads (`Versioned<T>`, desired/reported) | `crates/rustnative-sync/src/device.rs` | implicit, version 1 (the payload's `version` field is the state's version, not the format's); `Versioned<T>` is the shape | `crates/rustnative-sync/tests/fixtures/device/versioned-v1.json` | `the_version_1_payload_still_reads_and_writes_the_same` (`tests/twin.rs`) |
| Durable workflow journal (SQL tables `_workflow*`) | `crates/rustnative-durable/src/workflow.rs` | implicit, by columns: version 1 lacks the lease, retry, retention, and `ok` columns; `LocalEngine::new` migrates it in place | `crates/rustnative-durable/tests/fixtures/workflow-journal-v1.sql`, `workflow-journal-v2.sql` | `a_version_1_journal_resumes_after_the_migration`, `fixture_v2_still_loads` (`tests/workflows.rs`) |
| Budget files (`budgets/*.toml`) | `crates/rustnative/src/bench.rs` | `schema`, version 2; version 1 had none | none: the files and their only reader are in this repository, and another version is refused | `a_budget_file_of_another_version_is_refused_by_its_version`, `every_budget_file_reads_and_names_its_target` (`src/bench.rs`) |
| Inspection recording (`rustnative inspect stop` writes it, `to-test` reads it) | `crates/rustnative-core/src/inspect/record.rs` | `version` = the protocol version it was recorded under (1) | `crates/rustnative-core/tests/fixtures/inspect/recording-v1.json` | `recording_v1_still_reads_and_becomes_a_test` (`tests/inspect_format.rs`) |
| Inspection endpoint file (`<pid>.json`) | `crates/rustnative-core/src/inspect/server.rs` | implicit, version 1 | `crates/rustnative-core/tests/fixtures/inspect/endpoint-v1.json` | `endpoint_file_v1_still_reads` (`tests/inspect_format.rs`) |
| Sync replica snapshot (`SyncedCollection::snapshot`/`restore`) | `crates/rustnative-sync/src/replica.rs` | implicit, version 1 | `crates/rustnative-sync/tests/fixtures/replica/snapshot-v1.json` | `snapshot_v1_still_restores` (`tests/formats.rs`) |
| Live wire (`ClientFrame`, `ServerFrame`, `WireEvent`, and the wire tree `WireNode` they carry) | `crates/rustnative-sync/src/live.rs`, `crates/rustnative-core/src/wire.rs`, `crates/rustnative-web/src/runtime/rn.js` | `protocol` in `hello` and `welcome` = `LIVE_PROTOCOL` (1); absent is version 0, whose frames are version 1's; a server answers a `hello` of a version it does not speak with `outdated` | `crates/rustnative-sync/tests/fixtures/formats/live-wire-v1.json` | `live_wire_v1_still_reads_and_writes_the_same` (`tests/live_wire.rs`), and for the page `a_page_speaks_the_live_wire_as_it_is_frozen` (rustnative-web `tests/runtime.rs`) |
| Sync HTTP bodies (`/_sync/push`, `/_sync/pull`) | `crates/rustnative-sync/src/http.rs`, `replica.rs` | implicit, version 1 (`Pull::version` is the application's schema, not the protocol's) | `crates/rustnative-sync/tests/fixtures/protocol/v1.json` | `protocol_v1_bodies_still_read_and_write_the_same` (`tests/formats.rs`) |
| Sync wait bodies (`/_sync/wait`) | `crates/rustnative-sync/src/http.rs`, `replica.rs` | the method: version 2 is a `POST`; version 1 was a `GET` answered by a number (`wait` in `protocol/v1.json`), no longer served | `crates/rustnative-sync/tests/fixtures/protocol/wait-v2.json` | `wait_v2_bodies_still_read_and_write_the_same` (`tests/formats.rs`) |
| Sync server records (`_sync_server`, `_sync_collections`, `_sync_records`) | `crates/rustnative-sync/src/store.rs` | `format` in `_sync_server` (1); another one is refused | `crates/rustnative-sync/tests/fixtures/replica/server-v1.sql` | `server_records_v1_are_still_served` (`tests/formats.rs`) |
| Service-worker database `rn-sw` (IndexedDB) | `crates/rustnative-web/src/runtime/sw.js` | IndexedDB version 2; a version 1 `calls` store is dropped on upgrade (`L7-F6`). A call's `stale` is a mark: missing or `false` (to be sent), `true` (made for an earlier build), or `"unknown"` (since 2026-12: it may have taken effect). A marked call is told to a page and never sent; a worker from before `"unknown"` does not send it either, and tells it as `rn:stale-calls` | `crates/rustnative-web/tests/fixtures/sw/rn-sw-v2.json`, `rn-sw-v2-unknown.json` | `rn_sw_v2_is_what_the_worker_opens_writes_and_reads`, `a_call_marked_unknown_is_a_version_2_call_that_is_never_sent` (`tests/sw_format.rs`) |
| Job queue and migrations tables (`_jobs`, `_job_schedules`, `_migrations`) | `crates/rustnative-server/src/jobs.rs`, `db/migrate.rs` | implicit, by columns: version 1 lacks `lease` and `finished_at`, which `Jobs::new` adds in place; `_migrations` version 1 lacks `checksum`, which `Migrations::apply` adds and fills in place (version 2) | `crates/rustnative-server/tests/fixtures/formats/jobs-v2.sql`, `migrations-v2.sql` | `jobs_v2_still_run_and_migrations_still_apply_once`, `migrations_v2_still_verify_what_ran` (`tests/formats.rs`) |
| Admin audit table (`_admin_audit`) | `crates/rustnative-server/src/admin.rs` | implicit, by columns: version 1 | `crates/rustnative-server/tests/fixtures/formats/admin-audit-v1.sql` | `admin_audit_v1_is_still_appended_to` (`tests/platform.rs`) |
| Server-function bodies (`/_fn/*` request, answer, and `{"error": …}` refusal) | `crates/rustnative-core/src/server_fn.rs`, `crates/rustnative-server/src/functions.rs` | implicit, version 1 (`x-rn-fn-version` names the build, not the format) | `crates/rustnative-server/tests/fixtures/formats/server-fn-v1.json` | `server_fn_v1_bodies_are_still_what_a_call_sends_and_reads` (`tests/formats.rs`) |
| Signed bearer token (`payload.signature`) | `crates/rustnative-server/src/auth/token.rs` | implicit, version 1 | `crates/rustnative-server/tests/fixtures/formats/bearer-token-v1.txt` | `bearer_token_v1_still_verifies` (`tests/formats.rs`) |
| Stored passkey `Credential` | `crates/rustnative-server/src/auth/passkey.rs` | implicit, version 1 | `crates/rustnative-server/tests/fixtures/formats/passkey-credential-v1.json` | `passkey_credential_v1_still_reads_and_writes_the_same` (`tests/formats.rs`) |
| `[package.metadata.rustnative]` and the package index | `crates/rustnative/src/packages.rs` | implicit, version 1 | `crates/rustnative/tests/fixtures/packages/v1/` (`index.json`, `frozen-package/Cargo.toml`) | `package_metadata_and_index_v1_still_read` (`tests/packages.rs`) |

**The framework's own tables** (their names begin with `_`) keep their
format in one place: `_formats` (`name`, `format`), a row for each group of
tables. The module that owns a group opens it with `OwnTables::open`
(`crates/rustnative-server/src/db/own_tables.rs`), in the transaction in which
it makes the tables. It makes them and records the number. Tables
without a number are from before `_formats`: exactly today's columns get the
number written beside them, others are refused by name. Another number is
refused with both, and so are rows beside a table that is gone: an empty one
in its place would say that nothing had happened. Nothing is dropped; the
message says what to run, or what to delete and what is lost with it.
`_formats` itself has no format: its two columns are for good
(`tests/own_tables.rs`).

A format marked *implicit* has no version field of its own: its first shape
change adds one, and is owed to the unit listed in `OWED.md` (Task 1.9).

## Unversioned

Each needs a version before its next shape change; adding it is a format
change of its own (a commit with a migration and the first fixture). The
owning unit of the layer-solidity plan does it.

| Format | Owning module | Today | Follow-up (unit) |
|---|---|---|---|
| Persisted component values | `crates/rustnative-core/src/persistence` | the application's JSON, tolerant of added `#[serde(default)]` fields; key paths start with the window's state key | by design: an application versions its own values with `VersionedStore` (above); no framework version |
| Deferred diagnostics frames | `crates/rustnative-core/src/inspect/compact.rs` | LEB128 frames against a `FormatTable` both sides share | a table id or version in the frame stream (U37) |
| Crash report | `crates/rustnative-core/src/crash.rs` | JSON; `contained` added with `#[serde(default)]` | a `format` field and a fixture, read by `rustnative crash` (U37) |
| Sealed live state (`SealedState`) | `crates/rustnative-sync/src/live.rs` | JSON under AES-256-GCM, which the servers of one deployment write and read; a client only carries it, for the seals' lifetime (minutes) | by design: one that does not read opens nothing, and the session starts afresh |
| Used live seals (`_live_seals`) | `crates/rustnative-sync/src/live.rs` | one schema so far; a row matters for the seals' lifetime (minutes), and a table that does not fit opens no seal | another table name on the first change |
| Session cookie | `crates/rustnative-server/src/auth/session.rs` | AES-256-GCM over JSON; `id` and `issued` added with `#[serde(default)]` | a version byte before the nonce (U47) |
| Actor storage and events tables | `crates/rustnative-durable/src/actor.rs`, `events.rs` | one schema so far | the journal's migrate-in-place pattern on the first change (U47) |
| `rustnative.toml` | `crates/rustnative/src/config.rs` | TOML; read by the same CLI version that writes it | a `schema` key when a key changes meaning (U49) |
| Interface descriptions (`.ril`) | `crates/rustnative-interop/src/idl.rs` | source text, hand-written | a `version` statement when the grammar changes (U39) |
| `docs/api/framework.json` | `crates/rustnative/src/describe.rs` | generated, committed, diffed by a test | read only by tools in this repository; regenerated, never migrated |

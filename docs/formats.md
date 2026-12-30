# Formats

Every format RustNative writes that something else — a later version of the
application, another process, another machine, a person — reads back
(Task 1.9 of the layer-solidity plan). A format either carries a version,
with a frozen fixture for each version that a test still loads, or is
listed below as needing none, with the reason.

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
| What an edge actor keeps of the messages that had a key (`replay/{actor}` and `replay/{actor}/{digest of the key}` in the host's key-value store) | `crates/rustnative-durable/src/edge/replay.rs` | `format` (1); any other is refused with `503` and stays as it is | `crates/rustnative-durable/tests/fixtures/edge-replay/v1.json` (written by hand; before the first release the keys in it became digests) | `the_frozen_record_of_a_message_with_a_key_still_loads`, `a_record_of_a_later_format_is_refused_and_kept` (`src/edge/replay.rs`) |
| Note of what a sign-out dropped from the offline queue, or the person gave up (`…offline-mutations.dropped` in the state store) | `crates/rustnative-data/src/mutation.rs` | `version` (1); another one is set aside | `crates/rustnative-data/tests/fixtures/offline-queue/dropped-v1.json` (written by hand) | `the_frozen_note_of_a_sign_out_still_loads` (`tests/queries.rs`) |
| Inspection protocol (line-delimited JSON over TCP) | `crates/rustnative-core/src/inspect/server.rs`, `inspect/mod.rs` | `version` in every request envelope = `PROTOCOL_VERSION` (1); another version is answered with an error | `crates/rustnative-core/tests/fixtures/inspect/v1.jsonl` (requests, and one reply of each shape the CLI renders) | `fixture_v1_still_loads`, `the_current_protocol_has_a_fixture` (`tests/inspect_format.rs`) |
| Update manifest | `crates/rustnative-update/src/lib.rs` | `format` in the signed text, version 3, read before the rest of it; versions 1 (no `size`) and 2 (no `format`) are refused | `crates/rustnative-update/tests/fixtures/manifest/v1.json`, `v2.json`, `v3.json` | `the_version_3_fixture_loads_and_the_ones_before_it_are_refused`, `a_signed_manifest_of_a_later_format_is_refused_for_that` (`tests/refusals.rs`) |
| Update records (a model's `current`) | `crates/rustnative-update/src/lib.rs` | implicit: version 1 wrote any string, version 2 a strict version | `crates/rustnative-update/tests/fixtures/records/v1/current` | `a_model_recorded_before_strict_versions_keeps_updating` (`tests/refusals.rs`); version 2 is what every other test there writes |
| Device payloads (`Versioned<T>`, desired/reported) | `crates/rustnative-sync/src/device.rs` | `format`, version 1; another number or none is refused (the payload's `version` is the state's version, not the format's); the rest is the shape of `Versioned<T>` | `crates/rustnative-sync/tests/fixtures/device/versioned-v1.json` | `the_version_1_payload_still_reads_and_writes_the_same`, `a_payload_of_another_format_is_refused_by_its_number` (`tests/twin.rs`) |
| Durable workflow journal (SQL tables `_workflow*`) | `crates/rustnative-durable/src/workflow.rs` | `workflows` in `_formats` (2); another one is refused, and so is version 1, which lacks the lease, retry, retention, and `ok` columns | `crates/rustnative-durable/tests/fixtures/workflow-journal-v2.sql`; `workflow-journal-v1.sql` for the refusal | `fixture_v2_still_loads` (`tests/workflows.rs`), `tables_in_another_format_are_refused_and_unchanged` (`tests/writes.rs`) |
| Event queue and dead letters (`_events`, `_dead_letters`) | `crates/rustnative-durable/src/events.rs` | `events` in `_formats` (1); another one is refused | `crates/rustnative-durable/tests/fixtures/events-v1.sql` | `events_v1_are_still_handled`, `tables_in_another_format_are_refused_and_unchanged` (`tests/writes.rs`) |
| Actor storage and alarms (`_actor_storage`, `_actor_alarms`) | `crates/rustnative-durable/src/actor.rs` | `actors` in `_formats` (1); another one is refused | `crates/rustnative-durable/tests/fixtures/actors-v1.sql` | `actors_v1_still_start_from_their_storage`, `tables_in_another_format_are_refused_and_unchanged` (`tests/writes.rs`) |
| Budget files (`budgets/*.toml`) | `crates/rustnative/src/bench.rs` | `schema`, version 2; version 1 had none | none: the files and their only reader are in this repository, and another version is refused | `a_budget_file_of_another_version_is_refused_by_its_version`, `every_budget_file_reads_and_names_its_target` (`src/bench.rs`) |
| Inspection recording (`rustnative inspect stop` writes it, `to-test` reads it) | `crates/rustnative-core/src/inspect/record.rs` | `version` = the protocol version it was recorded under (1) | `crates/rustnative-core/tests/fixtures/inspect/recording-v1.json` | `recording_v1_still_reads_and_becomes_a_test` (`tests/inspect_format.rs`) |
| Inspection endpoint file (`<pid>.json`; on Android `inspect.json`) | `crates/rustnative-core/src/inspect/server.rs` (`Endpoint::to_file`, `from_file`) | `format` (1); another one is refused, by its number | `crates/rustnative-core/tests/fixtures/inspect/endpoint-v1.json` | `endpoint_file_v1_still_reads` (`tests/inspect_format.rs`) |
| Diagnostics frames (`inspect::compact`) | `crates/rustnative-core/src/inspect/compact.rs` | the version of the `FormatTable` (`TRACE`: 1), at the head of every frame; a frame of another version is refused | the frames and the table in the test | `version_1_of_the_trace_table_is_frozen`, `a_frame_of_another_table_is_refused_by_its_version` (`src/inspect/compact.rs`) |
| Sync replica snapshot (`SyncedCollection::snapshot`/`restore`) | `crates/rustnative-sync/src/replica.rs` | `format`, version 1; another number or none is refused. `rebuild` and `more` are there only while a reading is unfinished, and `conflicts` while there are any | `crates/rustnative-sync/tests/fixtures/replica/snapshot-v1.json` | `snapshot_v1_still_restores`, `a_snapshot_of_another_format_is_refused_and_changes_nothing` (`tests/formats.rs`) |
| Live wire (`ClientFrame`, `ServerFrame`, `WireEvent`, and the wire tree `WireNode` they carry) | `crates/rustnative-sync/src/live.rs`, `crates/rustnative-core/src/wire.rs`, `crates/rustnative-web/src/runtime/rn.js` | `protocol` in `hello` and `welcome` = `LIVE_PROTOCOL` (1); absent is version 0, whose frames are version 1's; a server answers a `hello` of a version it does not speak with `outdated` | `crates/rustnative-sync/tests/fixtures/formats/live-wire-v1.json` | `live_wire_v1_still_reads_and_writes_the_same` (`tests/live_wire.rs`), and for the page `a_page_speaks_the_live_wire_as_it_is_frozen` (rustnative-web `tests/runtime.rs`) |
| Sync HTTP bodies (`/_sync/push`, `/_sync/pull`, `/_sync/wait`, asked and answered) | `crates/rustnative-sync/src/http.rs` (`FORMAT`), `replica.rs` | `format` (1) around each `body`; both ends refuse another, the server with a `415` (`Pull::version` is the application's schema, not the protocol's) | `crates/rustnative-sync/tests/fixtures/protocol/v1.json` | `protocol_v1_bodies_are_still_what_a_replica_sends_and_reads` (`tests/formats.rs`), `a_body_of_another_format_is_refused_by_both_ends` (`tests/http_access.rs`) |
| Sync server records (`_sync_server`, `_sync_collections`, `_sync_records`) | `crates/rustnative-sync/src/store.rs` | `sync` in `_formats` (2); version 1 kept its number in `_sync_server`, whose row is deleted after a backup is put back, and is refused | `crates/rustnative-sync/tests/fixtures/replica/server-v2.sql` | `server_records_v2_are_still_served` (`tests/formats.rs`) |
| Used live seals (`_live_seals`) | `crates/rustnative-sync/src/live.rs` | `live-seals` in `_formats` (1); another one stops the start (`LiveServer::seal_snapshots_once`) | `crates/rustnative-sync/tests/fixtures/live/used-seals-v1.sql` | `used_seals_v1_are_still_used_up_and_another_format_is_refused` (`src/live.rs`) |
| Ended sessions (`_ended_sessions`) | `crates/rustnative-server/src/auth/session.rs` | `ended-sessions` in `_formats` (1); another one stops the start (`DatabaseEnded::new`) | `crates/rustnative-server/tests/fixtures/formats/ended-sessions-v1.sql` | `ended_sessions_v1_stay_ended_and_another_format_is_refused` (`tests/formats.rs`) |
| Service-worker database `rn-sw` (IndexedDB) | `crates/rustnative-web/src/runtime/sw.js` | IndexedDB version 2; a version 1 `calls` store is dropped on upgrade (`L7-F6`). A call's `stale` is a mark: missing or `false` (to be sent), `true` (made for an earlier build), or `"unknown"` (since 2026-12: it may have taken effect). A marked call is told to a page and never sent; a worker from before `"unknown"` does not send it either, and tells it as `rn:stale-calls` | `crates/rustnative-web/tests/fixtures/sw/rn-sw-v2.json`, `rn-sw-v2-unknown.json` | `rn_sw_v2_is_what_the_worker_opens_writes_and_reads`, `a_call_marked_unknown_is_a_version_2_call_that_is_never_sent` (`tests/sw_format.rs`) |
| Job queue tables (`_jobs`, `_job_schedules`) | `crates/rustnative-server/src/jobs.rs` | `jobs` in `_formats` (2); another one, and one from before the columns `lease` and `finished_at`, is refused | `crates/rustnative-server/tests/fixtures/formats/jobs-v2.sql` | `jobs_v2_still_run`, `a_job_queue_in_another_format_is_refused_and_unchanged` (`tests/formats.rs`) |
| Migrations table (`_migrations`) | `crates/rustnative-server/src/db/migrate.rs` | `migrations` in `_formats` (2); version 1 had no `checksum`, and is refused | `crates/rustnative-server/tests/fixtures/formats/migrations-v2.sql` | `migrations_v2_still_apply_once_and_verify_what_ran` (`tests/formats.rs`), `what_is_pending_is_asked_on_a_connection_that_only_reads` (`tests/data.rs`) |
| Admin audit table (`_admin_audit`) | `crates/rustnative-server/src/admin.rs` | `admin-audit` in `_formats` (1); under another one a change is refused, as it cannot be recorded | `crates/rustnative-server/tests/fixtures/formats/admin-audit-v1.sql` | `admin_audit_v1_is_still_appended_to` (`tests/platform.rs`) |
| Signed bearer token (`payload.signature`) | `crates/rustnative-server/src/auth/token.rs` | implicit, version 1 | `crates/rustnative-server/tests/fixtures/formats/bearer-token-v1.txt` | `bearer_token_v1_still_verifies` (`tests/formats.rs`) |
| Stored passkey `Credential` | `crates/rustnative-server/src/auth/passkey.rs` | `format` (1), in the JSON only; another one is refused | `crates/rustnative-server/tests/fixtures/formats/passkey-credential-v1.json` | `passkey_credential_v1_still_reads_and_writes_the_same` (`tests/formats.rs`) |
| `rustnative.toml` | `crates/rustnative/src/config.rs`; also read by `rustnative-build`, `rustnative-macros`, `rustnative-webgen` and `rustnative_server::web::pwa_config` | `schema` (1), which may be left out: a file without it is version 1, for good. Every reader looks at it first (`rustnative_style::schema`) | the texts in the tests | `a_file_of_another_schema_is_refused_before_its_fields` (`src/config.rs`), `the_translator_and_the_build_read_rustnative_toml_alike` (`rustnative-webgen/src/style_config.rs`) |
| `[package.metadata.rustnative]` and the package index | `crates/rustnative/src/packages.rs` | `schema` (1), as in `rustnative.toml`; the index is `{"schema": 1, "packages": […]}` | `crates/rustnative/tests/fixtures/packages/v1/` (`index.json`, `frozen-package/Cargo.toml`) | `package_metadata_and_index_v1_still_read`, `an_index_and_a_package_of_a_later_schema_are_refused_for_that` (`tests/packages.rs`) |
| Interface descriptions (`.ril`) | `crates/rustnative-interop/src/idl.rs` | `format 1;` before `library`, which may be left out: a description without it is version 1, for good | the texts in the test | `a_description_may_name_its_format_and_another_one_is_refused_first` (`src/idl.rs`) |
| Report of a static export (`<folder>/_rn/report.json`), by which the next export into the folder removes files | `crates/rustnative-web/src/export.rs` | `format` (1); another one stops the export, which writes nothing | `crates/rustnative-web/tests/fixtures/export/report-v1.json` | `report_v1_still_says_what_to_remove_and_another_one_stops_the_export` (`tests/export.rs`) |
| Messages between `rustnative dev --remote` and `rustnative dev-agent` | `crates/rustnative/src/dev.rs` | `format` (1) in each, but for the `{"ready":true}` between them; both ends refuse another | the messages in the test | `the_two_ends_name_their_format_and_refuse_another` (`src/dev.rs`) |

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
| Crash report | `crates/rustnative-core/src/crash.rs` | JSON; `contained` added with `#[serde(default)]` | a `format` field and a fixture, read by `rustnative crash` (U37) |
| Session cookie | `crates/rustnative-server/src/auth/session.rs` | AES-256-GCM over JSON; `id` and `issued` added with `#[serde(default)]` | a version byte before the nonce (U47) |

## Without a version, on purpose

| Format | Owning module | Why it needs none |
|---|---|---|
| Persisted component values | `crates/rustnative-core/src/persistence` | They are the application's, which versions its own with `VersionedStore` (above) |
| Server-function bodies (`/_fn/*`: request, answer, and `{"error": …}`) | `crates/rustnative-core/src/server_fn.rs`, `crates/rustnative-server/src/functions.rs` | The JSON is the application's own types with nothing around it, and other programs call it as documented by its OpenAPI description. The address is the version: another form of the protocol is another prefix than `/_fn/`. `x-rn-fn-version` names the build. Frozen in `crates/rustnative-server/tests/fixtures/formats/server-fn-v1.json` (`server_fn_v1_bodies_are_still_what_a_call_sends_and_reads`, `tests/formats.rs`) |
| `_formats` | `crates/rustnative-server/src/db/own_tables.rs` | Two columns, for good; another shape is another table |
| Update pointers (`current`, `previous`) | `crates/rustnative-update/src/lib.rs` | The file is one version number and nothing else |
| Placement of a Windows window (in the state store; the key ends in `window-placement`, then `primary`) | `crates/rustnative-windows/src/native/lifecycle.rs` | One that does not decode is as good as none: the window opens where Windows puts it |
| `<target>/rustnative-dev/last-restart.json` | `crates/rustnative/src/dev.rs` | Written for a person: how long the last restart took; nothing reads it |
| `<target>/budget-report.json` | `crates/rustnative/src/bench.rs` | Written for a person, and kept by CI as it is; nothing reads it |
| Messages to an isolated worker | `crates/rustnative-windows/src/isolated.rs` | They are the application's own types, and it starts the worker it was shipped with |
| `rn:entry:` keys of a tab's session storage | `crates/rustnative-web/src/runtime/rn.js` | They last as long as the tab; an island whose state does not decode begins with the one the page gives it |
| `docs/api/framework.json` | `crates/rustnative/src/describe.rs` | Generated, committed, and compared by a test; read only by tools in this repository |
| Sealed live state (`SealedState`) | `crates/rustnative-sync/src/live.rs` | Only the servers of one deployment write and read it, for the seals' lifetime (minutes); one that does not read opens nothing, and the session starts afresh |

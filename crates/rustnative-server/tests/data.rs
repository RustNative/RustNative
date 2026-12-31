//! The data layer and jobs (`PLAN.md` Milestone 49): pooled connections,
//! transactions tied to request scopes, migrations up, down, and dry,
//! migrations generated from the model, row policies, and durable jobs.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use rustnative_server::RequestScope;
use rustnative_server::db::migrate::{Migration, Migrations};
use rustnative_server::db::policy::{Condition, RowPolicies};
use rustnative_server::db::schema::{PossibleRename, Schema, diff, squash};
use rustnative_server::db::{Db, DbError, Query, param};
use rustnative_server::jobs::{Job, JobContext, Jobs, Schedule};
use serde::{Deserialize, Serialize};

fn migrations() -> Migrations {
    Migrations(vec![
        Migration {
            name: "0001_users".into(),
            up: "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL);".into(),
            down: "DROP TABLE users;".into(),
        },
        Migration {
            name: "0002_notes".into(),
            up: "CREATE TABLE notes (id INTEGER PRIMARY KEY, owner INTEGER NOT NULL, title TEXT NOT NULL);".into(),
            down: "DROP TABLE notes;".into(),
        },
    ])
}

fn database(name: &str) -> Db {
    let db = Db::memory(name, 2).unwrap();
    migrations().apply(&mut db.blocking_writer().unwrap()).unwrap();
    db
}

#[test]
fn migrations_apply_roll_back_and_dry_run() {
    let db = Db::memory("migrate", 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    let all = migrations();
    let pending: Vec<_> =
        all.pending(&connection).unwrap().into_iter().map(|m| m.name.clone()).collect();
    assert_eq!(pending, ["0001_users", "0002_notes"], "the dry run lists, and applies nothing");
    assert_eq!(Migrations::applied(&connection).unwrap(), [] as [&str; 0]);
    assert_eq!(all.apply(&mut connection).unwrap().len(), 2);
    assert!(all.apply(&mut connection).unwrap().is_empty(), "applying twice is nothing");
    let reversing: Vec<_> =
        all.reversing(&connection, None).unwrap().into_iter().map(|m| m.name.clone()).collect();
    assert_eq!(reversing, ["0002_notes", "0001_users"], "newest first, and reverses nothing");
    assert_eq!(Migrations::applied(&connection).unwrap().len(), 2);
    assert_eq!(all.rollback(&mut connection, Some("0001_users")).unwrap(), ["0002_notes"]);
    assert!(connection.prepare("SELECT * FROM notes").is_err());
    assert_eq!(all.rollback(&mut connection, None).unwrap(), ["0001_users"]);
}

// U51 D4: the dry run made the table that records them.
#[test]
fn what_is_pending_is_asked_on_a_connection_that_only_reads() {
    let db = Db::memory("migrate-reads", 1).unwrap();
    let all = migrations();
    assert_eq!(Migrations::applied(&db.get().unwrap()).unwrap(), [] as [&str; 0]);
    assert_eq!(all.pending(&db.get().unwrap()).unwrap().len(), 2, "a database with none yet");
    // One without a checksum is from before `_formats`: it is refused, and
    // not applied again (OWED Task 1.9).
    let old =
        "CREATE TABLE _migrations (name TEXT PRIMARY KEY NOT NULL, applied_at INTEGER NOT NULL);
               INSERT INTO _migrations VALUES ('0001_users', 1);";
    let mut writer = db.blocking_writer().unwrap();
    writer.execute_batch(old).unwrap();
    let refused = all.apply(&mut writer).unwrap_err().to_string();
    // Without them every migration would be applied again.
    assert!(refused.contains("Do not delete _migrations"), "{refused}");
    assert!(!refused.contains("or delete"), "{refused}");
    assert!(writer.prepare("SELECT * FROM users").is_err(), "nothing was applied");
    drop(writer);
    let connection = db.get().unwrap();
    assert_eq!(Migrations::applied(&connection).unwrap_err().to_string(), refused);
    assert_eq!(all.pending(&connection).unwrap_err().to_string(), refused);
}

// L10-F9: a target that is not applied (a typo) reverses nothing, and a
// history that cannot reverse everything asked is refused before any of it.
#[test]
fn rollback_to_a_name_not_applied_reverses_nothing() {
    let db = database("rollback-typo");
    let mut connection = db.blocking_writer().unwrap();
    let all = migrations();
    assert!(all.rollback(&mut connection, Some("0001_user")).is_err(), "a typo is refused");
    assert_eq!(Migrations::applied(&connection).unwrap(), ["0001_users", "0002_notes"]);
    let only_second = Migrations(vec![all.0[1].clone()]);
    assert!(only_second.rollback(&mut connection, None).is_err(), "0001_users is not in this set");
    assert_eq!(
        Migrations::applied(&connection).unwrap(),
        ["0001_users", "0002_notes"],
        "and nothing was reversed before the refusal"
    );
}

// L10-F9 (review 4): a rollback is one transaction, so a down that fails
// part-way leaves every step before it unreversed too.
#[test]
fn a_rollback_that_fails_part_way_reverses_nothing() {
    let db = database("rollback-atomic");
    let mut connection = db.blocking_writer().unwrap();
    let mut broken = migrations();
    broken.0[0].down = "DROP TABLE no_such_table;".into();
    assert!(broken.rollback(&mut connection, None).is_err());
    assert_eq!(Migrations::applied(&connection).unwrap(), ["0001_users", "0002_notes"]);
    assert!(connection.prepare("SELECT * FROM notes").is_ok(), "0002_notes's down was undone");
}

#[tokio::test]
async fn a_transaction_ends_with_its_request() {
    let db = database("transactions");
    let scope = RequestScope::default();
    db.transaction(&scope, |transaction| {
        transaction.execute("INSERT INTO users (name) VALUES ('Ada')", [])?;
        Ok(())
    })
    .await
    .unwrap();

    // The request finished (the server cancels its scope) before commit.
    let ended = RequestScope::default();
    ended.cancel();
    let result = db
        .transaction(&ended, |transaction| {
            transaction.execute("INSERT INTO users (name) VALUES ('Grace')", [])?;
            Ok(())
        })
        .await;
    assert!(matches!(result, Err(DbError::Cancelled)));
    let count: i64 = db
        .run(|connection| {
            Ok(connection.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?)
        })
        .await
        .unwrap();
    assert_eq!(count, 1, "only the live request's write committed");
}

#[test]
fn the_next_migration_comes_from_the_model() {
    let current = Schema::from_migrations(&migrations()).unwrap();
    let desired = Schema::parse(
        r#"
        [tables.users]
        columns = [
          { name = "id", type = "INTEGER", primary_key = true },
          { name = "display_name", type = "TEXT", not_null = true },
          { name = "email", type = "TEXT" },
        ]
        [tables.tags]
        columns = [{ name = "id", type = "INTEGER", primary_key = true }, { name = "label", type = "TEXT" }]
        "#,
    )
    .unwrap();
    // `display_name` has no default, so only a rename makes a plan of it.
    let refused = diff(&current, &desired, &[]).unwrap_err();
    assert_eq!(
        refused.possible_renames,
        [PossibleRename { table: "users".into(), from: "name".into(), to: "display_name".into() }],
        "a dropped and an added column of one type: perhaps a rename"
    );

    let plan = diff(&current, &desired, &refused.possible_renames).unwrap();
    assert!(plan.up.contains("CREATE TABLE tags") && plan.up.contains("DROP TABLE notes"));
    assert!(plan.up.contains("RENAME COLUMN name TO display_name"), "{}", plan.up);
    assert!(!plan.up.contains("DROP COLUMN name"));

    // The generated migration applies and reverses cleanly.
    let mut with_next = migrations();
    with_next.0.push(Migration {
        name: "0003_next".into(),
        up: plan.up.clone(),
        down: plan.down.clone(),
    });
    let db = Db::memory("generated", 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    with_next.apply(&mut connection).unwrap();
    assert_eq!(
        Schema::of(&connection).unwrap().tables.keys().collect::<Vec<_>>(),
        ["tags", "users"]
    );
    with_next.rollback(&mut connection, Some("0002_notes")).unwrap();
    assert_eq!(Schema::of(&connection).unwrap(), current);

    let squashed = squash(&with_next, "0001_squashed").unwrap();
    assert!(
        squashed.up.contains("CREATE TABLE tags") && squashed.up.contains("CREATE TABLE users")
    );
}

struct Reader {
    id: i64,
    admin: bool,
}

#[test]
fn row_policies_hold_for_queries_and_single_rows() {
    let db = database("policies");
    let connection = db.blocking_writer().unwrap();
    connection
        .execute_batch(
            "INSERT INTO notes (owner, title) VALUES (1, 'mine'), (2, 'theirs'), (1, 'also mine');",
        )
        .unwrap();
    let policies = RowPolicies::<Reader>::new().table("notes", |reader| {
        if reader.admin {
            Condition::everything()
        } else {
            Condition::raw_sql("owner = ?", [reader.id.into()])
        }
    });
    let titles = |reader: &Reader| {
        policies
            .visible(&connection, reader, "notes", "title")
            .unwrap()
            .into_iter()
            .map(|value| match value {
                rusqlite::types::Value::Text(text) => text,
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&Reader { id: 1, admin: false }), ["mine", "also mine"]);
    assert_eq!(titles(&Reader { id: 3, admin: true }).len(), 3);
    assert!(!policies.may_read(&connection, &Reader { id: 1, admin: false }, "notes", 2).unwrap());
    assert!(policies.may_read(&connection, &Reader { id: 2, admin: false }, "notes", 2).unwrap());
    assert_eq!(
        policies.visible(&connection, &Reader { id: 1, admin: true }, "users", "name").unwrap(),
        []
    );
}

static RUNS: AtomicU32 = AtomicU32::new(0);
static FLAKY: AtomicU32 = AtomicU32::new(0);

#[derive(Serialize, Deserialize)]
struct Welcome {
    email: String,
}

#[async_trait::async_trait]
impl Job for Welcome {
    const KIND: &'static str = "welcome";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        RUNS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Flaky;

#[async_trait::async_trait]
impl Job for Flaky {
    const KIND: &'static str = "flaky";
    const MAX_ATTEMPTS: u32 = 2;
    async fn run(&self, context: &JobContext) -> Result<(), rustnative_core::AppError> {
        FLAKY.fetch_add(1, Ordering::SeqCst);
        Err(format!("attempt {} failed", context.attempt).into())
    }
}

#[tokio::test]
async fn jobs_are_durable_idempotent_and_retried() {
    let path = std::env::temp_dir().join(format!("rustnative-jobs-{}.db", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_file(&path);
    // It stands still: on a slow machine the job that failed was due again
    // before the queue was idle.
    let clock = Arc::new(AtomicU64::new(1_000_000));
    {
        let db = Db::open(path.to_str().unwrap(), 1).unwrap();
        let jobs = Jobs::new(db).unwrap().with_clock(clock.clone()).register::<Welcome>();
        assert!(
            jobs.enqueue(&Welcome { email: "ada@example.com".into() }, Some("welcome:ada"))
                .await
                .unwrap()
        );
        assert!(
            !jobs
                .enqueue(&Welcome { email: "ada@example.com".into() }, Some("welcome:ada"))
                .await
                .unwrap()
        );
        // The process stops before working.
    }
    let db = Db::open(path.to_str().unwrap(), 1).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().with_clock(clock);
    let jobs = jobs.register::<Welcome>().register::<Flaky>();
    jobs.work_until_idle().await.unwrap();
    assert_eq!(RUNS.load(Ordering::SeqCst), 1, "survived the restart, ran once");

    jobs.enqueue(&Flaky, None).await.unwrap();
    jobs.work_until_idle().await.unwrap();
    let flaky = jobs.inspect().unwrap().into_iter().find(|job| job.kind == "flaky").unwrap();
    assert_eq!((flaky.status.as_str(), flaky.attempts), ("queued", 1), "backing off");
    db.blocking_writer()
        .unwrap()
        .execute("UPDATE _jobs SET run_at = 0 WHERE kind = 'flaky'", [])
        .unwrap();
    jobs.work_until_idle().await.unwrap();
    let flaky = jobs.inspect().unwrap().into_iter().find(|job| job.kind == "flaky").unwrap();
    assert_eq!(flaky.status, "dead");
    assert_eq!(flaky.last_error.as_deref(), Some("attempt 2 failed"));
    assert_eq!(Jobs::backoff(3).as_secs(), 8);
    drop(jobs);
    drop(db);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_file(&path);
}

#[test]
fn schedules_fire_on_their_minutes() {
    let every_quarter = Schedule::parse("*/15 * * * *").unwrap();
    // 2026-09-25 10:07:00 UTC.
    let at = 1_790_330_820;
    assert_eq!(every_quarter.next_after(at) - at, 8 * 60);
    let nightly = Schedule::parse("30 2 * * *").unwrap();
    assert_eq!(nightly.next_after(at) % 86_400, 2 * 3600 + 30 * 60);
    assert!(Schedule::parse("61 * * * *").is_err());
}

/// A database file of this process's own, removed with its WAL when
/// dropped.
struct File(std::path::PathBuf);

impl File {
    fn new(name: &str) -> Self {
        let file = Self(std::env::temp_dir().join(format!("rn-{name}-{}.db", std::process::id())));
        file.remove();
        file
    }

    fn open(&self, size: usize) -> Db {
        Db::open(self.0.to_str().unwrap(), size).unwrap()
    }

    fn remove(&self) {
        for suffix in ["", "-wal", "-shm"] {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best-effort cleanup: the path may already be gone"
            )]
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

impl Drop for File {
    fn drop(&mut self) {
        self.remove();
    }
}

/// `work`'s answer, or a failure when it has none within ten seconds: a
/// deadlock, which no timer on the blocked thread could report. After a
/// failure its thread stays blocked, until the test process ends.
fn within<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let value = work();
        #[expect(clippy::let_underscore_must_use, reason = "the test may have given up waiting")]
        let _ = done.send(value);
    });
    answer
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("it finished, without a deadlock")
}

// Review M8: a row was answered before the statement ended, and a deferred
// constraint is checked at its end; the failure was never read.
#[test]
fn a_row_that_was_not_stored_is_not_answered() {
    let db = Db::memory("returning", 1).unwrap();
    let connection = db.blocking_writer().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE now (parent INTEGER REFERENCES parent);
             CREATE TABLE later (parent INTEGER REFERENCES parent DEFERRABLE INITIALLY DEFERRED);",
        )
        .unwrap();
    let read = |row: &rusqlite::Row<'_>| row.get::<_, i64>(0);
    for sql in [
        "INSERT INTO now VALUES (?1) RETURNING parent",
        "INSERT INTO later VALUES (?1) RETURNING parent",
    ] {
        let answered = Query::new(sql, [param(&7)], read).fetch_optional(&connection);
        assert!(answered.is_err(), "{sql} answered {answered:?}, and stored nothing");
    }
    connection.execute("INSERT INTO parent VALUES (7)", []).unwrap();
    let stored = Query::new("INSERT INTO later VALUES (?1) RETURNING parent", [param(&7)], read);
    assert_eq!(stored.fetch_optional(&connection).unwrap(), Some(7));
}

// Review M9: the next caller's writes went into the last one's transaction.
#[test]
fn a_connection_left_in_a_transaction_is_rolled_back() {
    let file = File::new("left-open");
    let db = file.open(1);
    migrations().apply(&mut db.blocking_writer().unwrap()).unwrap();
    db.blocking_writer()
        .unwrap()
        .execute_batch("BEGIN IMMEDIATE; INSERT INTO users (name) VALUES ('Ada');")
        .unwrap();
    let connection = db.get().unwrap();
    assert!(connection.is_autocommit(), "the transaction was still open");
    let users: i64 =
        connection.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0)).unwrap();
    assert_eq!(users, 0, "what was not committed is gone");
}

// Review M10: nothing bounded how many were opened.
#[test]
fn a_connection_past_the_most_there_may_be_is_an_error() {
    let db = Db::memory("ceiling", 1).unwrap();
    let held: Vec<_> = (0..200).map_while(|_| db.get().ok()).collect();
    assert_eq!(held.len(), 65);
    let refused = db.get().map(drop).unwrap_err().to_string();
    assert!(refused.contains("65 database connections are in use"), "{refused}");
    drop(held);
    assert!(db.get().is_ok());
}

// Review M11: each connection of `:memory:` had an empty database.
#[test]
fn an_unnamed_memory_database_is_one_for_each_db() {
    let db = Db::open(":memory:", 2).unwrap();
    db.blocking_writer().unwrap().execute_batch("CREATE TABLE t (id INTEGER)").unwrap();
    let (one, two) = (db.get().unwrap(), db.get().unwrap());
    assert!(one.prepare("SELECT id FROM t").is_ok());
    assert!(two.prepare("SELECT id FROM t").is_ok(), "the second connection has the table");
    let other = Db::open(":memory:", 1).unwrap();
    assert!(other.get().unwrap().prepare("SELECT id FROM t").is_err());
    for path in ["", "file::memory:", "file:x?mode=memory"] {
        let refused = Db::open(path, 1).unwrap_err().to_string();
        assert!(refused.contains("Db::memory"), "{path:?}: {refused}");
    }
}

// L9-F40: `get` waited for a connection the caller itself held.
#[test]
fn a_connection_is_had_while_the_only_pooled_one_is_held() {
    let file = File::new("nested-get");
    let db = file.open(1);
    migrations().apply(&mut db.blocking_writer().unwrap()).unwrap();
    let seen = within(move || {
        let mut held = db.blocking_writer().unwrap();
        let transaction = held.transaction().unwrap();
        transaction.execute("INSERT INTO users (name) VALUES ('Ada')", []).unwrap();
        let count = |db: &Db| -> i64 {
            db.get().unwrap().query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0)).unwrap()
        };
        let inside = count(&db);
        transaction.commit().unwrap();
        (inside, count(&db))
    });
    assert_eq!(seen, (0, 1), "the second connection sees what was committed");
}

// L9-F40: `get` on an async worker parked the thread that had to run the
// task holding the connection.
#[test]
fn getting_a_connection_never_blocks_the_async_worker() {
    let file = File::new("async-get");
    let db = file.open(1);
    within(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            let holder = tokio::spawn({
                let db = db.clone();
                async move {
                    let held = db.get().unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    held.query_row("SELECT 1", [], |row| row.get::<_, i64>(0)).unwrap()
                }
            });
            tokio::task::yield_now().await;
            let one = |db: &Db| {
                db.get().unwrap().query_row("SELECT 1", [], |row| row.get::<_, i64>(0)).unwrap()
            };
            assert_eq!(one(&db), 1);
            // Nor do the pool's own threads wait for each other.
            let inner = db.clone();
            assert_eq!(db.run(move |_| Ok(one(&inner))).await.unwrap(), 1);
            assert_eq!(holder.await.unwrap(), 1);
        });
    });
}

// Task 8.3 E6, L9-F13: every connection, those past the pool's size too.
#[test]
fn every_connection_is_in_wal_mode_and_waits_for_a_writer() {
    let file = File::new("pragmas");
    let db = file.open(1);
    let (pooled, extra) = (db.get().unwrap(), db.get().unwrap());
    for connection in [&pooled, &extra] {
        let pragma = |name: &str| {
            connection
                .query_row(&format!("PRAGMA {name}"), [], |row| {
                    row.get::<_, rusqlite::types::Value>(0)
                })
                .unwrap()
        };
        assert_eq!(pragma("journal_mode"), "wal".to_owned().into());
        assert_eq!(pragma("busy_timeout"), 5000.into());
        assert_eq!(pragma("foreign_keys"), 1.into());
    }
}

struct Unwritable;

impl rusqlite::ToSql for Unwritable {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Err(rusqlite::Error::ToSqlConversionFailure("no such value".into()))
    }
}

// L9-F40: a value SQLite cannot hold was written as NULL.
#[test]
fn a_parameter_that_does_not_convert_is_an_error_not_null() {
    let db = Db::memory("params", 1).unwrap();
    let read = |row: &rusqlite::Row<'_>| row.get::<_, Option<String>>(0);
    let connection = db.get().unwrap();
    let good = Query::new("SELECT ?1", [param("text")], read);
    assert_eq!(good.fetch_optional(&connection).unwrap(), Some(Some("text".to_owned())));
    let bad = Query::new("SELECT ?1", [param(&Unwritable)], read);
    for refused in [
        bad.fetch_optional(&connection).map(|_| ()),
        bad.fetch_all(&connection).map(|_| ()),
        bad.execute(&connection).map(|_| ()),
    ] {
        let error = refused.unwrap_err();
        assert!(
            matches!(&error, DbError::Refused(text) if text.contains("no such value")),
            "{error}"
        );
    }
}

// L9-F40: every row was read, and kept, to return one.
#[test]
fn fetching_one_row_reads_one_row() {
    use std::sync::atomic::{AtomicU32, Ordering};
    static READS: AtomicU32 = AtomicU32::new(0);

    let db = Db::memory("one-row", 1).unwrap();
    let query = Query::new("SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3", [], |row| {
        READS.fetch_add(1, Ordering::SeqCst);
        row.get::<_, i64>(0)
    });
    assert_eq!(query.fetch_optional(&db.get().unwrap()).unwrap(), Some(1));
    assert_eq!(READS.load(Ordering::SeqCst), 1);
}

// L9-F24: an applied migration that was edited was skipped in silence.
#[test]
fn an_edited_applied_migration_is_refused() {
    let db = database("edited");
    let mut connection = db.blocking_writer().unwrap();
    let mut edited = migrations();
    edited.0[1].up = "CREATE TABLE notes (id INTEGER PRIMARY KEY);".into();
    edited.0.push(Migration {
        name: "0003_tags".into(),
        up: "CREATE TABLE tags (id INTEGER PRIMARY KEY);".into(),
        down: "DROP TABLE tags;".into(),
    });
    let refused = edited.apply(&mut connection).unwrap_err().to_string();
    assert!(refused.contains("0002_notes"), "{refused}");
    assert!(edited.pending(&connection).is_err(), "the dry run says so too");
    assert_eq!(Migrations::applied(&connection).unwrap().len(), 2, "nothing was applied");
    // The line ends of a checkout are not an edit.
    let mut windows = migrations();
    windows.0[0].up = "CREATE TABLE a (\n  id INTEGER\n);".into();
    let other = Db::memory("line-ends", 1).unwrap();
    windows.apply(&mut other.blocking_writer().unwrap()).unwrap();
    windows.0[0].up = windows.0[0].up.replace('\n', "\r\n");
    assert_eq!(windows.apply(&mut other.blocking_writer().unwrap()).unwrap(), [""; 0]);
}

// L9-F24: a squash keeps a database that applied what it replaces current.
#[test]
fn a_squash_in_place_of_the_first_migration_is_not_an_edit() {
    let db = database("squash-in-place");
    let squashed = Migrations(vec![squash(&migrations(), "0001_users").unwrap()]);
    assert_eq!(squashed.apply(&mut db.blocking_writer().unwrap()).unwrap(), [""; 0]);
    let fresh = Db::memory("squash-fresh", 1).unwrap();
    assert_eq!(squashed.apply(&mut fresh.blocking_writer().unwrap()).unwrap(), ["0001_users"]);
    assert_eq!(Schema::of(&fresh.get().unwrap()).unwrap(), Schema::of(&db.get().unwrap()).unwrap());
    // Squashed again, it still stands for the first text.
    let again = Migrations(vec![squash(&squashed, "0001_users").unwrap()]);
    assert_eq!(again.apply(&mut db.blocking_writer().unwrap()).unwrap(), [""; 0]);
    assert_eq!(again.apply(&mut fresh.blocking_writer().unwrap()).unwrap(), [""; 0]);
}

/// Every object of a database but the record of migrations, as SQLite
/// describes it.
fn described(connection: &rusqlite::Connection) -> Vec<(String, String, Option<String>)> {
    let mut statement = connection
        .prepare(
            "SELECT type, name, sql FROM sqlite_schema \
             WHERE tbl_name NOT IN ('_migrations', '_formats', 'sqlite_sequence') ORDER BY type, name",
        )
        .unwrap();
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap();
    rows.map(Result::unwrap).collect()
}

fn history(steps: &[&str]) -> Migrations {
    let made = steps.iter().enumerate().map(|(index, up)| Migration {
        name: format!("{:04}", index + 1),
        up: (*up).to_owned(),
        down: String::new(),
    });
    Migrations(made.collect())
}

// L9-F24 (review H2): a squash kept columns only, and marked the databases
// that had the rest as having applied it.
#[test]
fn a_squash_keeps_the_whole_schema() {
    let long = history(&[
        "CREATE TABLE teams (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE);",
        "CREATE TABLE members (
             team INTEGER NOT NULL REFERENCES teams ON DELETE CASCADE,
             person TEXT NOT NULL CHECK (person <> ''),
             PRIMARY KEY (person, team));
         CREATE INDEX members_by_team ON members (team) WHERE person <> 'root';",
        "CREATE VIEW crowded AS SELECT team FROM members GROUP BY team HAVING COUNT(*) > 9;
         CREATE TRIGGER named AFTER INSERT ON teams BEGIN
             UPDATE teams SET name = trim(name) WHERE id = NEW.id; END;",
        "ALTER TABLE members ADD COLUMN role TEXT DEFAULT 'reader';
         ALTER TABLE teams RENAME TO groups;",
    ]);
    let old = Db::memory("squash-long", 1).unwrap();
    long.apply(&mut old.blocking_writer().unwrap()).unwrap();
    let short = Migrations(vec![squash(&long, "0004").unwrap()]);
    let new = Db::memory("squash-short", 1).unwrap();
    let mut new = new.blocking_writer().unwrap();
    short.apply(&mut new).unwrap();
    assert_eq!(described(&new), described(&old.get().unwrap()));
    assert_eq!(described(&new).len(), 7, "{:?}", described(&new));

    new.execute_batch("INSERT INTO groups (name) VALUES (' a '); INSERT INTO members VALUES (1, 'ada', 'reader');")
        .unwrap();
    for (refused, why) in [
        ("INSERT INTO groups (name) VALUES ('a')", "UNIQUE"),
        ("INSERT INTO members VALUES (9, 'ada', 'reader')", "FOREIGN KEY"),
        ("INSERT INTO members VALUES (1, '', 'reader')", "CHECK"),
    ] {
        let error = new.execute(refused, []).unwrap_err().to_string();
        assert!(error.contains(why), "{refused}: {error}");
    }
    short.rollback(&mut new, None).unwrap();
    assert_eq!(described(&new), []);
}

#[test]
fn a_squash_that_would_lose_something_is_refused_by_name() {
    let table = "CREATE TABLE roles (name TEXT);";
    for (then, named) in [
        ("INSERT INTO roles VALUES ('admin');", "leave rows in roles"),
        ("PRAGMA user_version = 7;", "user_version"),
        // Re-review R8: ids given once were given again.
        (
            "CREATE TABLE bills (id INTEGER PRIMARY KEY AUTOINCREMENT);
             INSERT INTO bills DEFAULT VALUES; DELETE FROM bills;",
            "the AUTOINCREMENT counter of bills",
        ),
    ] {
        let refused = squash(&history(&[table, then]), "0002").unwrap_err().to_string();
        assert!(
            refused.starts_with("nothing was squashed") && refused.contains(named),
            "{refused}"
        );
    }
    let emptied = history(&[table, "INSERT INTO roles VALUES ('x'); DELETE FROM roles;"]);
    assert!(squash(&emptied, "0002").is_ok());
    let unmoved = history(&["CREATE TABLE bills (id INTEGER PRIMARY KEY AUTOINCREMENT);"]);
    assert!(squash(&unmoved, "0002").is_ok(), "a counter that has not moved is made again");
}

#[test]
fn two_starting_at_once_apply_each_migration_once() {
    let file = File::new("apply-race");
    drop(file.open(1));
    let path = file.0.to_str().unwrap().to_owned();
    let start = std::sync::Arc::new(std::sync::Barrier::new(4));
    let runs: Vec<_> = (0..4)
        .map(|_| {
            let (path, start) = (path.clone(), start.clone());
            std::thread::spawn(move || {
                let db = Db::open(&path, 1);
                // Before one that could not open it fails: the others wait
                // for all four.
                start.wait();
                migrations().apply(&mut db.unwrap().blocking_writer().unwrap()).unwrap().len()
            })
        })
        .collect();
    let applied: usize = runs.into_iter().map(|run| run.join().unwrap()).sum();
    assert_eq!(applied, 2);
}

// L9-F24: two `PRIMARY KEY` columns were written as two keys, which SQLite
// refuses; and a changed column was left out of the plan in silence.
#[test]
fn a_composite_key_is_one_key_and_a_changed_column_is_refused() {
    let model =
        |columns: &str| Schema::parse(&format!("[tables.t]\ncolumns = [{columns}]")).unwrap();
    let two = model(
        r#"{ name = "a", type = "INTEGER", primary_key = true }, { name = "b", type = "TEXT", primary_key = true, not_null = true }"#,
    );
    let plan = diff(&Schema::default(), &two, &[]).unwrap();
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(&plan.up).unwrap();
    assert_eq!(Schema::of(&connection).unwrap(), two);

    // Review H2: the key's own order was read as a yes or no.
    let mut turned = two.clone();
    turned.tables.get_mut("t").unwrap().key_order = vec!["b".into(), "a".into()];
    let plan = diff(&Schema::default(), &turned, &[]).unwrap();
    assert!(plan.up.contains("PRIMARY KEY (b, a)"), "{}", plan.up);
    connection.execute_batch(&format!("DROP TABLE t; {}", plan.up)).unwrap();
    assert_eq!(Schema::of(&connection).unwrap(), turned);
    let refused = diff(&two, &turned, &[]).unwrap_err();
    assert_eq!(refused.changes, ["t: primary_key (a, b) → (b, a)"]);
    let wrong = "[tables.t]\nkey_order = [\"b\"]\ncolumns = [{ name = \"a\", type = \"TEXT\", primary_key = true }]";
    assert!(Schema::parse(wrong).unwrap_err().to_string().contains("tables.t: key_order"));

    let was = model(
        r#"{ name = "id", type = "INTEGER", primary_key = true }, { name = "n", type = "TEXT" }"#,
    );
    for (now, says) in [
        (r#"{ name = "n", type = "INTEGER" }"#, "t.n: type TEXT → INTEGER"),
        (r#"{ name = "n", type = "TEXT", not_null = true }"#, "t.n: not_null false → true"),
        (r#"{ name = "n", type = "TEXT", default = "''" }"#, "t.n: default none → ''"),
        (r#"{ name = "n", type = "TEXT", primary_key = true }"#, "t.n: primary_key false → true"),
    ] {
        // An addition beside the change is not written either.
        let now = model(&format!(
            r#"{{ name = "id", type = "INTEGER", primary_key = true }}, {now}, {{ name = "added", type = "TEXT" }}"#
        ));
        let refused = diff(&was, &now, &[]).unwrap_err();
        assert_eq!(refused.changes, [says]);
        let text = refused.to_string();
        assert!(text.contains("by hand") && text.contains("nothing was written"), "{text}");
    }
}

/// Teams, their members (gone with their team), and one of each. The table is
/// named with a capital and referred to without, which is the same to SQLite.
fn teams(then: &[(&str, &str)]) -> Migrations {
    let made = "CREATE TABLE Teams (id INTEGER PRIMARY KEY, name TEXT);
                CREATE TABLE members (team INTEGER REFERENCES teams ON DELETE CASCADE, person TEXT);
                INSERT INTO teams VALUES (1, 'blue');
                INSERT INTO members VALUES (1, 'ada');";
    let steps = [(made, "DROP TABLE members; DROP TABLE teams;")];
    let made = steps.iter().chain(then).enumerate().map(|(index, (up, down))| Migration {
        name: format!("{:04}", index + 1),
        up: (*up).to_owned(),
        down: (*down).to_owned(),
    });
    Migrations(made.collect())
}

fn count(connection: &rusqlite::Connection, table: &str) -> i64 {
    connection.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap()
}

// Review of server and sync, 4: `diff` and docs/server.md tell a person to
// rebuild a table, and its `DROP TABLE` deleted the rows of others.
#[test]
fn a_rebuilt_table_takes_no_rows_of_another_table_with_it() {
    let rebuild = |name: &str| {
        format!(
            "CREATE TABLE made (id INTEGER PRIMARY KEY, {name} TEXT);
             INSERT INTO made SELECT * FROM teams;
             DROP TABLE teams;
             ALTER TABLE made RENAME TO teams;"
        )
    };
    let all = teams(&[(&rebuild("title"), &rebuild("name"))]);
    let db = Db::memory("rebuilt", 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    all.apply(&mut connection).unwrap();
    assert_eq!(count(&connection, "members"), 1, "kept by `up`");
    all.rollback(&mut connection, Some("0001")).unwrap();
    assert_eq!(count(&connection, "members"), 1, "kept by `down`");
    let error = connection.execute("INSERT INTO members VALUES (9, 'eve')", []).unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "enforced again after it: {error}");
}

#[test]
fn a_migration_that_leaves_a_row_without_the_one_it_refers_to_is_refused() {
    let all = teams(&[("DELETE FROM teams;", "")]);
    let db = Db::memory("dangling", 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    let error = all.apply(&mut connection).unwrap_err().to_string();
    assert!(
        error.contains("0002") && error.contains("members: 1 without the row in teams"),
        "{error}"
    );
    assert_eq!((count(&connection, "teams"), count(&connection, "members")), (1, 1));
    assert_eq!(Migrations::applied(&connection).unwrap(), ["0001"]);

    let all = teams(&[("CREATE TABLE more (id INTEGER);", "DELETE FROM teams;")]);
    all.apply(&mut connection).unwrap();
    let error = all.rollback(&mut connection, Some("0001")).unwrap_err().to_string();
    assert!(
        error.contains("the rollback") && error.contains("members: 1 without the row in teams"),
        "{error}"
    );
    assert_eq!((count(&connection, "teams"), count(&connection, "more")), (1, 0));
    let error = connection.execute("INSERT INTO members VALUES (9, 'eve')", []).unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "enforced again after it: {error}");
}

#[test]
fn what_was_wrong_before_does_not_stop_a_migration() {
    let db = Db::memory("dangling-before", 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    teams(&[]).apply(&mut connection).unwrap();
    // A row whose team never was, and a reference to a column that is no
    // key, which SQLite cannot check until the third migration.
    connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO members VALUES (7, 'old');
             CREATE TABLE codes (code TEXT);
             CREATE TABLE uses (code TEXT REFERENCES codes (code));
             INSERT INTO uses VALUES ('old');
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
    rustnative_core::log::set_error_log(|line| LOGGED.lock().unwrap().push(line.to_owned()));
    let renamed = ("ALTER TABLE members RENAME TO people;", "");
    let mended = ("CREATE UNIQUE INDEX one_code ON codes (code);", "");
    let all = teams(&[renamed, mended]);
    assert_eq!(all.apply(&mut connection).unwrap(), ["0002", "0003"]);
    assert_eq!(count(&connection, "people"), 2);
    let said = |table: &str| {
        let logged = LOGGED.lock().unwrap();
        let old = logged.iter().filter(|line| line.contains("like this before"));
        old.filter(|line| line.contains(&format!("{table}: 1 without"))).count()
    };
    assert_eq!((said("members"), said("people")), (1, 0), "said once, for both migrations");
    assert_eq!(said("uses"), 1, "found by the one that mended the key");

    // What this one makes is refused beside the old ones, and only that is
    // counted; also when it mends an old one elsewhere.
    let all = teams(&[renamed, mended, ("DELETE FROM teams;", "")]);
    let error = all.apply(&mut connection).unwrap_err().to_string();
    assert!(
        error.contains("0004") && error.contains("people: 1 without the row in teams"),
        "{error}"
    );
    connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO uses VALUES ('gone');
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
    let all = teams(&[renamed, mended, ("DELETE FROM uses; DELETE FROM teams;", "")]);
    assert!(all.apply(&mut connection).is_err(), "one mended does not pay for one broken");
    assert_eq!((count(&connection, "uses"), count(&connection, "teams")), (2, 1));
    let all = teams(&[renamed, mended, ("DROP TABLE uses; DELETE FROM teams;", "")]);
    assert!(all.apply(&mut connection).is_err(), "nor does a table that is dropped");
    assert_eq!((count(&connection, "uses"), count(&connection, "teams")), (2, 1));
}

#[test]
fn a_migration_after_which_a_table_takes_no_row_is_refused() {
    let nobody = ("DELETE FROM members;", "");
    let without_its_key = (
        "CREATE TABLE made AS SELECT * FROM teams;
         DROP TABLE teams;
         ALTER TABLE made RENAME TO teams;",
        "",
    );
    let in_the_wrong_order = (
        "ALTER TABLE teams RENAME TO old;
         CREATE TABLE teams (id INTEGER PRIMARY KEY, name TEXT);
         INSERT INTO teams SELECT * FROM old;
         DROP TABLE old;",
        "",
    );
    let with_one_more = format!(
        "ALTER TABLE members ADD COLUMN second INTEGER REFERENCES teams; {}",
        in_the_wrong_order.0
    );
    let dropped = ("DROP TABLE teams;", "");
    // Also with no member, as in the database it is written against.
    for (name, last, why) in [
        ("key", without_its_key, "members refers to columns that are no key now"),
        ("order", in_the_wrong_order, "members refers to old, which is gone"),
        ("added", (with_one_more.as_str(), ""), "members refers to old, which is gone"),
        ("dropped", dropped, "members refers to teams, which is gone"),
    ] {
        let db = Db::memory(&format!("closed-{name}"), 1).unwrap();
        let mut connection = db.blocking_writer().unwrap();
        let error = teams(&[nobody, last]).apply(&mut connection).unwrap_err().to_string();
        assert!(error.contains("0003") && error.contains(why), "{name}: {error}");
        connection.execute("INSERT INTO members VALUES (1, 'eve')", []).unwrap();
    }

    // What a later migration makes is not gone, and a table made without its
    // parent's key took no row before either.
    let db = Db::memory("closed-later", 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    let all = teams(&[
        ("ALTER TABLE members ADD COLUMN club INTEGER REFERENCES clubs;", ""),
        ("CREATE TABLE clubs (id INTEGER PRIMARY KEY, code TEXT);", ""),
        ("CREATE TABLE uses (code TEXT REFERENCES clubs (code));", ""),
        ("CREATE UNIQUE INDEX one_club ON clubs (code);", ""),
        ("DROP TABLE members; DROP TABLE teams;", ""),
    ]);
    assert_eq!(all.apply(&mut connection).unwrap().len(), 6);
}

// SQLite gives a new table the page of the one that was dropped before it, by
// which one that was renamed is known.
#[test]
fn a_new_table_in_place_of_a_dropped_one_may_refer_to_one_made_later() {
    let clubs = ("CREATE TABLE clubs (id INTEGER PRIMARY KEY);", "");
    for (index, (table, column)) in [
        ("crew", "club INTEGER REFERENCES clubs"),
        ("members", "club INTEGER REFERENCES clubs"),
        // The same column, which refers to what it did as well.
        ("members", "team INTEGER REFERENCES teams REFERENCES clubs"),
    ]
    .into_iter()
    .enumerate()
    {
        let up =
            format!("DROP TABLE members; CREATE TABLE {table} (id INTEGER PRIMARY KEY, {column});");
        let db = Db::memory(&format!("in-place-{index}"), 1).unwrap();
        let mut connection = db.blocking_writer().unwrap();
        let page = |connection: &rusqlite::Connection, table: &str| {
            let sql = "SELECT rootpage FROM sqlite_schema WHERE name = ?1";
            connection.query_row(sql, [table], |row| row.get::<_, i64>(0)).unwrap()
        };
        teams(&[]).apply(&mut connection).unwrap();
        let had = page(&connection, "members");
        let ran = teams(&[(&up, ""), clubs]).apply(&mut connection);
        assert_eq!(
            ran.map_err(|error| error.to_string()).map(|ran| ran.len()),
            Ok(2),
            "{table}: {column}"
        );
        assert_eq!(page(&connection, table), had, "{table} has the page of the dropped one");
    }
}

static LOGGED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

const CRASHES: &str = "RUSTNATIVE_TEST_MIGRATION_CRASHES";

/// A rebuild of `teams`, and then a statement that does not end.
fn endless() -> Migrations {
    teams(&[(
        "CREATE TABLE made (id INTEGER PRIMARY KEY, title TEXT);
         INSERT INTO made SELECT * FROM teams;
         DROP TABLE teams;
         ALTER TABLE made RENAME TO teams;
         WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i FROM n) SELECT COUNT(*) FROM n;",
        "",
    )])
}

/// The process that is killed in the middle of a migration by
/// [`a_crash_in_a_migration_leaves_the_old_schema_whole`].
#[test]
#[ignore = "run by the test beside it, in a process of its own"]
fn migrates_without_end() {
    let Ok(path) = std::env::var(CRASHES) else { return };
    let db = Db::open(&path, 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    // So small that what is not committed is written to the disk too.
    connection.execute_batch("PRAGMA cache_size = 10;").unwrap();
    endless().apply(&mut connection).unwrap();
}

#[test]
fn a_crash_in_a_migration_leaves_the_old_schema_whole() {
    let folder = std::env::temp_dir().join(format!("rn-migration-crash-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("app.db");
    let path = path.to_str().unwrap();
    let before = {
        let db = Db::open(path, 1).unwrap();
        let mut connection = db.blocking_writer().unwrap();
        teams(&[]).apply(&mut connection).unwrap();
        connection
            .execute_batch(
                "WITH RECURSIVE n (i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
                 INSERT INTO teams SELECT i, 'a team with a long name' FROM n;",
            )
            .unwrap();
        described(&connection)
    };
    let mut other = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "migrates_without_end", "--ignored"])
        .env(CRASHES, path)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Its output ends when it does.
    let (alive, ended) = std::sync::mpsc::channel::<()>();
    let mut output = other.stdout.take().unwrap();
    std::thread::spawn(move || {
        let _alive = alive;
        std::io::copy(&mut output, &mut std::io::sink())
    });
    // It is in the migration once its write is under way; the rebuild is done
    // long before the last of these looks, and the last statement never.
    let probe = rusqlite::Connection::open(path).unwrap();
    probe.busy_timeout(std::time::Duration::ZERO).unwrap();
    let writing = || probe.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").is_err();
    let mut seen = 0;
    for _ in 0..1200 {
        seen = if writing() { seen + 1 } else { 0 };
        let look = ended.recv_timeout(std::time::Duration::from_millis(50));
        if seen == 20 || look != Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            break;
        }
    }
    other.kill().unwrap();
    other.wait().unwrap();
    assert_eq!(seen, 20, "the other process was in the middle of the migration");
    drop(probe);

    let db = Db::open(path, 1).unwrap();
    let mut connection = db.blocking_writer().unwrap();
    assert_eq!(described(&connection), before);
    assert_eq!((count(&connection, "teams"), count(&connection, "members")), (5000, 1));
    assert_eq!(Migrations::applied(&connection).unwrap(), ["0001"]);
    let error = connection.execute("INSERT INTO members VALUES (0, 'eve')", []).unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
    let all = teams(&[("ALTER TABLE teams ADD COLUMN colour TEXT;", "")]);
    assert_eq!(all.apply(&mut connection).unwrap(), ["0002"], "and it migrates");
    drop(connection);
    drop(db);
    std::fs::remove_dir_all(&folder).unwrap();
}

// Review of server and sync, 10: the plan passed on an empty development
// database and failed on the first one with data.
#[test]
fn a_new_column_that_a_table_with_rows_does_not_take_is_refused() {
    let model = |columns: &str| {
        let id = r#"{ name = "id", type = "INTEGER", primary_key = true }"#;
        Schema::parse(&format!("[tables.t]\ncolumns = [{id}{columns}]")).unwrap()
    };
    let bare = model("");
    for (column, why) in [
        (r#"type = "TEXT", not_null = true"#, "NOT NULL column with default value NULL"),
        (r#"type = "TEXT", default = "CURRENT_TIMESTAMP""#, "non-constant default"),
    ] {
        let refused =
            diff(&bare, &model(&format!(r#", {{ name = "n", {column} }}"#)), &[]).unwrap_err();
        assert_eq!(refused.changes.len(), 1, "{:?}", refused.changes);
        let text = refused.to_string();
        assert!(text.contains("t.n: a new column") && text.contains(why), "{text}");
        assert_eq!(refused.possible_renames, []);
    }

    // With rows, what is not refused is taken.
    let named = model(r#", { name = "n", type = "TEXT", not_null = true, default = "''" }"#);
    let plan = diff(&bare, &named, &[]).unwrap();
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
            "CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1); {}",
            plan.up
        ))
        .unwrap();

    // It may be a renamed one, so whoever asks for the plan can ask that.
    let was = model(r#", { name = "was", type = "TEXT", not_null = true }"#);
    let now = model(r#", { name = "now", type = "TEXT", not_null = true }"#);
    let refused = diff(&was, &now, &[]).unwrap_err();
    let rename = PossibleRename { table: "t".into(), from: "was".into(), to: "now".into() };
    assert_eq!(refused.possible_renames, std::slice::from_ref(&rename));
    assert!(diff(&was, &now, &[rename]).unwrap().up.contains("RENAME COLUMN was TO now"));
    // No question whose answer would not help.
    let mut typed = was.clone();
    typed.tables.get_mut("t").unwrap().columns[0].kind = "TEXT".into();
    assert_eq!(diff(&typed, &now, &[]).unwrap_err().possible_renames, []);

    // Dropping it is allowed; the way back says what it needs.
    let plan = diff(&was, &bare, &[]).unwrap();
    assert!(plan.down.starts_with("-- A table with rows does not take"), "{}", plan.down);
    let empty = rusqlite::Connection::open_in_memory().unwrap();
    empty
        .execute_batch(&format!("CREATE TABLE t (id INTEGER PRIMARY KEY); {}", plan.down))
        .unwrap();
    assert_eq!(Schema::of(&empty).unwrap(), was);
}

// L9-F13: names went into SQL as text.
#[test]
fn a_name_is_never_read_as_sql() {
    let hostile = "x); DROP TABLE kept; --";
    let model = format!(
        "[tables.order]\ncolumns = [{{ name = \"group\", type = \"TEXT\" }}]\n\
         [tables.\"{hostile}\"]\ncolumns = [{{ name = \"it's a \\\"name\\\"\", type = \"TEXT\" }}]\n\
         [tables.kept]\ncolumns = [{{ name = \"id\", type = \"INTEGER\" }}]"
    );
    let model = Schema::parse(&model).unwrap();
    let plan = diff(&Schema::default(), &model, &[]).unwrap();
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(&plan.up).unwrap();
    assert_eq!(Schema::of(&connection).unwrap(), model);
    connection.execute_batch(&plan.down).unwrap();
    assert_eq!(Schema::of(&connection).unwrap(), Schema::default());
}

// L9-F17: the columns were SQL, so they could read past the policy.
#[test]
fn a_policy_s_columns_are_names_not_sql() {
    let db = database("policy-columns");
    let connection = db.blocking_writer().unwrap();
    connection
        .execute_batch("INSERT INTO notes (owner, title) VALUES (1, 'mine'), (2, 'theirs');")
        .unwrap();
    let policies = RowPolicies::<i64>::new()
        .table("notes", |id| Condition::raw_sql("owner = ?", [(*id).into()]));
    for column in [
        "(SELECT group_concat(title) FROM notes)",
        "title FROM notes --",
        "title FROM notes UNION SELECT title",
        "no_such_column",
    ] {
        assert!(policies.visible(&connection, &1, "notes", column).is_err(), "{column}");
    }
    let (sql, params) = policies.select(&1, "notes", &["title", "owner"]).unwrap();
    let mut statement = connection.prepare(&sql).unwrap();
    let rows: Vec<String> = statement
        .query_map(rusqlite::params_from_iter(params), |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows, ["mine"]);
}

//! The data layer: a pooled SQLite database (`rusqlite`, bundled),
//! transactions tied to a request's scope, compile-time-checked queries
//! ([`crate::query!`]), migrations with up and down paths and a dry run,
//! and migrations generated from model changes ([`schema`], `C38`).
//!
//! Blocking database work runs on the runtime's blocking pool
//! ([`Db::run`]), never on the thread answering requests.

pub(crate) mod ident;
pub mod migrate;
pub mod policy;
pub mod schema;

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub use rusqlite;
use rusqlite::types::{ToSqlOutput, Value};
use rusqlite::{Connection, OpenFlags, ToSql};
use rustnative_core::panic::{catch, is_cancellation, panic_message};

use crate::scope::RequestScope;

/// Why a database operation failed.
#[derive(Debug)]
pub enum DbError {
    /// SQLite refused.
    Sqlite(rusqlite::Error),
    /// The request ended first, so the transaction was not begun, or was
    /// rolled back.
    Cancelled,
    /// The blocking task failed.
    Task(String),
    /// Refused before SQLite was asked: a value it cannot hold, a migration
    /// history that does not match, or a name no policy or model declares.
    Refused(String),
}

impl std::fmt::Display for DbError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite(error) => write!(formatter, "{error}"),
            Self::Cancelled => formatter.write_str("the request ended; nothing was written"),
            Self::Task(error) => write!(formatter, "database task: {error}"),
            Self::Refused(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for DbError {}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<DbError> for crate::response::ServerError {
    fn from(error: DbError) -> Self {
        Self::internal(error.to_string())
    }
}

type Open = Box<dyn Fn() -> Result<Connection, DbError> + Send + Sync>;

struct Pool {
    idle: Mutex<Vec<Connection>>,
    /// Opens one more connection, set up as the pooled ones are.
    open: Open,
    /// How many connections are kept, and how much [`Db::run`] does at once.
    size: usize,
    running: Arc<tokio::sync::Semaphore>,
    /// One permit for each connection that may be out at once.
    out: Arc<tokio::sync::Semaphore>,
    /// One permit, for the transaction that writes. SQLite's own wait for
    /// its lock is no queue: a writer passed over for [`BUSY_TIMEOUT`] fails.
    writer: Arc<tokio::sync::Semaphore>,
    /// Beside the pool, for lease bookkeeping only (see [`Db::reserved`]).
    reserved: Mutex<Connection>,
}

/// How long a statement waits for another writer before it fails.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How many connections [`Db::get`] opens past the pool's size. Each is a
/// file handle or two and a page cache, so callers without a limit of their
/// own must meet one here.
const BEYOND: usize = 64;

thread_local! {
    /// The database whose [`Db::transaction`] runs its work on this thread:
    /// the address of its pool, or 0.
    static WRITING: Cell<usize> = const { Cell::new(0) };
}

/// Marks this thread, until dropped, in [`WRITING`].
struct Writing;

impl Writing {
    fn to(database: usize) -> Self {
        WRITING.set(database);
        Self
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.set(0);
    }
}

/// Numbers the databases [`Db::open`] makes for `:memory:`.
static UNNAMED: AtomicU64 = AtomicU64::new(0);

/// A database with a connection pool; cloning shares it.
#[derive(Clone)]
pub struct Db {
    pool: Arc<Pool>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Db")
    }
}

/// A connection borrowed from the pool, returned when dropped. A
/// transaction still open on it then (a `BEGIN` without its `COMMIT`) is
/// rolled back.
pub struct Pooled {
    connection: Option<Connection>,
    pool: Arc<Pool>,
    _out: tokio::sync::OwnedSemaphorePermit,
}

impl std::ops::Deref for Pooled {
    type Target = Connection;
    #[allow(clippy::expect_used, reason = "present until drop, by construction")]
    fn deref(&self) -> &Connection {
        self.connection.as_ref().expect("a pooled connection is present until dropped")
    }
}

impl std::ops::DerefMut for Pooled {
    #[allow(clippy::expect_used, reason = "present until drop, by construction")]
    fn deref_mut(&mut self) -> &mut Connection {
        self.connection.as_mut().expect("a pooled connection is present until dropped")
    }
}

impl Drop for Pooled {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            // Pooled, it would hold its locks, and take the next caller's
            // statements into itself.
            if !connection.is_autocommit() && connection.execute_batch("ROLLBACK").is_err() {
                return;
            }
            let mut idle = self.pool.idle.lock().unwrap_or_else(PoisonError::into_inner);
            // One opened past the pool's size is closed, not kept.
            if idle.len() < self.pool.size {
                idle.push(connection);
            }
        }
    }
}

impl Db {
    /// Opens the database file at `path` with a pool of `size` connections,
    /// in WAL mode with foreign keys on.
    ///
    /// `:memory:` is one database, private to this `Db` and its clones and
    /// shared by its connections, with the locks [`Self::memory`] has
    /// (migration, 2026-12: each connection had an empty one of its own).
    ///
    /// # Errors
    ///
    /// The file cannot be opened, or `path` is empty (a temporary database
    /// for each connection) or a `file:` address of one in memory: without
    /// `cache=shared` that is one for each connection too, and with it,
    /// [`Self::memory`] is the way to name it.
    pub fn open(path: &str, size: usize) -> Result<Self, DbError> {
        if path == ":memory:" {
            let number = UNNAMED.fetch_add(1, Ordering::Relaxed);
            return Self::memory(&format!("rustnative-unnamed-{number}"), size);
        }
        let in_memory = path.contains(":memory:") || path.contains("mode=memory");
        if path.is_empty() || (path.starts_with("file:") && in_memory) {
            return Err(DbError::Refused(format!(
                "{path:?} does not name a file; use Db::memory for a database in memory"
            )));
        }
        let path = path.to_owned();
        Self::with(size, move || Connection::open(&path))
    }

    /// A private in-memory database named `name`, shared by the pool's
    /// connections (for tests and examples). Two with one name in one
    /// process are one database.
    ///
    /// SQLite locks such a database by table, and waits for none of those
    /// locks: a statement that meets another connection's open write fails
    /// at once with `SQLITE_LOCKED` where one on a file reads what was
    /// there before, or waits its turn to write.
    ///
    /// # Errors
    ///
    /// SQLite cannot create it.
    pub fn memory(name: &str, size: usize) -> Result<Self, DbError> {
        let uri = format!("file:{name}?mode=memory&cache=shared");
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        Self::with(size, move || Connection::open_with_flags(&uri, flags))
    }

    fn with(
        size: usize,
        open: impl Fn() -> rusqlite::Result<Connection> + Send + Sync + 'static,
    ) -> Result<Self, DbError> {
        let size = size.max(1);
        let open: Open = Box::new(move || {
            let connection = open()?;
            connection.busy_timeout(BUSY_TIMEOUT)?;
            connection.pragma_update(None, "foreign_keys", true)?;
            // L9-F13: a file that cannot enter WAL mode (a read-only
            // directory, a network file system) is an error, not a slower
            // mode in silence. An in-memory database answers `memory`.
            let mode: String =
                connection
                    .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
            if !mode.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
                return Err(DbError::Task(format!("the database stayed in journal mode {mode}")));
            }
            Ok(connection)
        });
        let idle = (0..size).map(|_| open()).collect::<Result<Vec<_>, _>>()?;
        let reserved = open()?;
        // Short: a renewal that finds the database busy retries soon, and
        // gives up only when its lease is about to run out.
        reserved.busy_timeout(Duration::from_millis(250))?;
        Ok(Self {
            pool: Arc::new(Pool {
                idle: Mutex::new(idle),
                open,
                size,
                running: Arc::new(tokio::sync::Semaphore::new(size)),
                out: Arc::new(tokio::sync::Semaphore::new(size.saturating_add(BEYOND))),
                writer: Arc::new(tokio::sync::Semaphore::new(1)),
                reserved: Mutex::new(reserved),
            }),
        })
    }

    /// Borrows a connection. When every pooled one is in use this opens
    /// another, closed when it is dropped, rather than wait for one: so it
    /// neither blocks the async worker it is called on nor deadlocks a
    /// caller that already holds a connection (`L9-F40`; it used to wait).
    ///
    /// The statements run on the calling thread. From async code prefer
    /// [`Self::run`], which moves them to the blocking pool and runs at most
    /// the pool's size at once.
    ///
    /// There is one writer at a time. A write on a connection had here while
    /// the caller itself holds a write transaction on another waits for it
    /// for 5 seconds, and then fails: write through the transaction.
    ///
    /// # Errors
    ///
    /// Every pooled connection is in use and SQLite could not open another
    /// (the process is out of file descriptors, or the file is gone), or 64
    /// past the pool's size are open already. A handler that returns it
    /// answers `500` (migration, 2026-12: this returned the connection
    /// itself; add `?`).
    pub fn get(&self) -> Result<Pooled, DbError> {
        let out = Arc::clone(&self.pool.out).try_acquire_owned().map_err(|_| {
            DbError::Refused(format!(
                "{} database connections are in use, the most there may be at once",
                self.pool.size.saturating_add(BEYOND)
            ))
        })?;
        let idle = || self.pool.idle.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let connection = match idle() {
            Some(connection) => connection,
            // One may have come back while the open failed.
            None => (self.pool.open)().or_else(|error| idle().ok_or(error))?,
        };
        Ok(Pooled { connection: Some(connection), pool: Arc::clone(&self.pool), _out: out })
    }

    /// Runs `work` on the connection reserved beside the pool: how a queue
    /// renews a lease from inside the task that may hold every pooled
    /// connection, so a healthy worker always renews in time. Keep `work`
    /// to one short statement; it never waits for the pool.
    pub fn reserved<T>(&self, work: impl FnOnce(&Connection) -> T) -> T {
        work(&self.pool.reserved.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Runs `work` with a connection on the blocking pool, at most the
    /// pool's size at once; the rest wait without blocking a thread.
    ///
    /// # Errors
    ///
    /// `work` failed, or the task did.
    pub async fn run<T, F>(&self, work: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, DbError> + Send + 'static,
    {
        let db = self.clone();
        let turn = Arc::clone(&self.pool.running)
            .acquire_owned()
            .await
            .map_err(|error| DbError::Task(error.to_string()))?;
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            match catch(false, || work(&mut *db.get()?)) {
                Ok(result) => result,
                Err(payload) if is_cancellation(&*payload) => {
                    Err(DbError::Task(panic_message(&*payload)))
                }
                // The task's own failure, as it was raised.
                Err(payload) => std::panic::resume_unwind(payload),
            }
        })
        .await
        .map_err(|error| DbError::Task(error.to_string()))?
    }

    /// Runs `work` in a transaction tied to `scope`: committed if `work`
    /// succeeds while the request is still live, rolled back if it fails
    /// or the request has ended — as a component's tasks end with it.
    ///
    /// It takes the write lock at its start, waiting its turn: one that read
    /// first and took it later would fail at once whenever another writer
    /// had committed in between (migration, 2026-12; use [`Self::run`] to
    /// only read).
    ///
    /// The transactions of one `Db` and its clones run one at a time, in the
    /// order they were asked for. One that waits holds no connection and no
    /// thread, so reads go on beside it. It waits as long as the request
    /// lives: the request's deadline is the limit. When the request ends or
    /// the caller is dropped before its turn, `work` does not run; once it
    /// runs, the next one waits until it has ended, whether or not its caller
    /// is still there. Other processes, and writes through [`Self::run`] and
    /// [`Self::get`], are not in this queue: for them a transaction waits up
    /// to 5 seconds, and then fails.
    ///
    /// # Errors
    ///
    /// `work` failed, or [`DbError::Cancelled`]. [`DbError::Refused`] when it
    /// is awaited inside the work of another transaction on this database, on
    /// that work's own thread (`Handle::block_on`): it would wait for itself.
    /// Work that blocks on another thread or task which awaits one is not
    /// found, and never ends.
    pub async fn transaction<T, F>(&self, scope: &RequestScope, work: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, DbError> + Send + 'static,
    {
        let database = Arc::as_ptr(&self.pool).addr();
        if WRITING.get() == database {
            return Err(DbError::Refused(
                "a transaction inside another one's work on the same database would wait for \
                 itself; write through the one that is open"
                    .to_owned(),
            ));
        }
        let queued = Arc::clone(&self.pool.writer).acquire_owned();
        let writer = tokio::select! {
            biased;
            () = scope.cancelled() => return Err(DbError::Cancelled),
            writer = queued => writer.map_err(|error| DbError::Task(error.to_string()))?,
        };
        let scope = scope.clone();
        self.run(move |connection| {
            // The work's, not the caller's, who may be gone before the commit.
            // First in, so last out: after the commit or the rollback.
            let _writer = writer;
            if scope.is_cancelled() {
                return Err(DbError::Cancelled);
            }
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let writing = Writing::to(database);
            let value = work(&transaction)?;
            drop(writing);
            if scope.is_cancelled() {
                transaction.rollback()?;
                return Err(DbError::Cancelled);
            }
            transaction.commit()?;
            Ok(value)
        })
        .await
    }
}

/// Adds each of `columns` (a name and its SQL definition) that `table`
/// lacks: how the framework's own tables gain columns in place, keeping
/// the rows a previous version wrote. A definition is SQL as written, so
/// only text in the program can be one (migration, 2026-12: it was any
/// `&str`).
///
/// # Errors
///
/// SQLite refused.
pub fn add_missing_columns(
    connection: &Connection,
    table: &str,
    columns: &[(&str, &'static str)],
) -> rusqlite::Result<()> {
    let lacks = |name: &str| {
        let present = schema::columns(connection, table)?;
        Ok::<_, rusqlite::Error>(!present.iter().any(|column| column.name == name))
    };
    let table = ident::quoted(table);
    for (name, definition) in columns {
        if lacks(name)? {
            let quoted = ident::quoted(name);
            let added = connection
                .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {quoted} {definition}"));
            // Another process starting now may have added it first.
            if added.is_err() && !lacks(name)? {
                continue;
            }
            added?;
        }
    }
    Ok(())
}

/// A parameter, owned, so a query can cross to the blocking pool.
///
/// # Errors
///
/// SQLite cannot hold the value, or the type's own conversion failed, which
/// must not become `NULL` (`L9-F40`; migration, 2026-12: this returns a
/// `Result`).
pub fn param<T: ToSql + ?Sized>(value: &T) -> Result<Value, DbError> {
    let refused = |reason: String| DbError::Refused(format!("a query parameter: {reason}"));
    match value.to_sql() {
        Ok(ToSqlOutput::Owned(owned)) => Ok(owned),
        Ok(ToSqlOutput::Borrowed(borrowed)) => {
            Value::try_from(borrowed).map_err(|error| refused(error.to_string()))
        }
        Ok(_) => Err(refused("not a plain value".into())),
        Err(error) => Err(refused(error.to_string())),
    }
}

/// A checked query (from [`crate::query!`]): its SQL, parameters, and how
/// to read a row.
pub struct Query<R> {
    sql: &'static str,
    /// Or why one was refused, answered when the query runs.
    params: Result<Vec<Value>, String>,
    read: fn(&rusqlite::Row<'_>) -> rusqlite::Result<R>,
}

impl<R> Query<R> {
    /// Used by [`crate::query!`].
    #[doc(hidden)]
    #[must_use]
    pub fn new(
        sql: &'static str,
        params: impl IntoIterator<Item = Result<Value, DbError>>,
        read: fn(&rusqlite::Row<'_>) -> rusqlite::Result<R>,
    ) -> Self {
        let params = params.into_iter().collect::<Result<_, _>>();
        Self { sql, params: params.map_err(|error| error.to_string()), read }
    }

    fn params(&self) -> Result<&[Value], DbError> {
        self.params.as_deref().map_err(|reason| DbError::Refused(reason.clone()))
    }

    /// Every row.
    ///
    /// # Errors
    ///
    /// SQLite refused, or cannot hold a parameter.
    pub fn fetch_all(&self, connection: &Connection) -> Result<Vec<R>, DbError> {
        let params = self.params()?;
        let mut statement = connection.prepare(self.sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(params), self.read)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(DbError::from)
    }

    /// The first row, if any; the rest are not read. A statement that writes
    /// (`INSERT … RETURNING`) runs to its end first, so a row it answers is
    /// one that was stored: committed, outside a transaction.
    ///
    /// # Errors
    ///
    /// SQLite refused (a constraint checked at the end among them), or
    /// cannot hold a parameter.
    pub fn fetch_optional(&self, connection: &Connection) -> Result<Option<R>, DbError> {
        let params = self.params()?;
        let mut statement = connection.prepare(self.sql)?;
        let read_only = statement.readonly();
        let mut rows = statement.query(rusqlite::params_from_iter(params))?;
        let first = rows.next()?.map(self.read).transpose();
        while !read_only && rows.next()?.is_some() {}
        Ok(first?)
    }

    /// Runs a statement that returns no rows; the number of rows changed.
    ///
    /// # Errors
    ///
    /// SQLite refused, or cannot hold a parameter.
    pub fn execute(&self, connection: &Connection) -> Result<usize, DbError> {
        let params = self.params()?;
        let mut statement = connection.prepare(self.sql)?;
        statement.execute(rusqlite::params_from_iter(params)).map_err(DbError::from)
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::task::{Context, Poll, Waker};

    use tokio::task::{JoinHandle, yield_now};

    use super::*;

    type Written = JoinHandle<Result<(), DbError>>;

    /// A transaction that has begun, and ends when the sender is dropped.
    async fn held(db: &Db) -> (mpsc::Sender<()>, Written) {
        let (gate, opened) = mpsc::channel();
        let (say, begun) = tokio::sync::oneshot::channel();
        let db = db.clone();
        let writer = tokio::spawn(async move {
            db.transaction(&RequestScope::default(), move |_| {
                say.send(()).unwrap();
                assert!(opened.recv().is_err());
                Ok(())
            })
            .await
        });
        begun.await.unwrap();
        (gate, writer)
    }

    /// Asks for a transaction that notes `number` when it runs.
    fn write(db: &Db, scope: &RequestScope, ran: &Arc<Mutex<Vec<u32>>>, number: u32) -> Written {
        let (db, scope, ran) = (db.clone(), scope.clone(), Arc::clone(ran));
        tokio::spawn(async move {
            db.transaction(&scope, move |_| {
                ran.lock().unwrap().push(number);
                Ok(())
            })
            .await
        })
    }

    /// Lets each task here go as far as it can (the runtime has one thread).
    async fn settle() {
        for _ in 0..20 {
            yield_now().await;
        }
    }

    /// A database in a file, whose writers wait for each other in SQLite.
    fn in_a_file(name: &str, size: usize) -> (std::path::PathBuf, Db) {
        let folder = std::env::temp_dir().join(format!("rn-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let db = Db::open(folder.join("app.db").to_str().unwrap(), size).unwrap();
        (folder, db)
    }

    #[tokio::test]
    async fn queued_writers_hold_no_turn_and_run_in_order() {
        let (folder, db) = in_a_file("queue-order", 4);
        let (gate, first) = held(&db).await;
        let (scope, ran) = (RequestScope::default(), Arc::default());
        let queued: Vec<_> = (0..6).map(|number| write(&db, &scope, &ran, number)).collect();
        settle().await;
        assert_eq!(db.pool.running.available_permits(), 3, "a queued writer holds a turn");
        drop(gate);
        first.await.unwrap().unwrap();
        for writer in queued {
            writer.await.unwrap().unwrap();
        }
        assert_eq!(*ran.lock().unwrap(), [0, 1, 2, 3, 4, 5]);
        drop(db);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn reads_go_on_while_writers_wait_and_none_of_them_fails() {
        let (folder, db) = in_a_file("queue-reads", 2);
        let (gate, first) = held(&db).await;
        let (scope, ran) = (RequestScope::default(), Arc::default());
        let queued: Vec<_> = (0..2).map(|number| write(&db, &scope, &ran, number)).collect();
        settle().await;
        // Without the queue this gets its turn once each writer has given up.
        let read = db.run(|db| Ok(db.query_row("SELECT 7", [], |row| row.get::<_, i64>(0))?));
        assert_eq!(read.await.unwrap(), 7);
        drop(gate);
        first.await.unwrap().unwrap();
        for writer in queued {
            let ended = writer.await.unwrap();
            assert!(ended.is_ok(), "a queued writer failed: {ended:?}");
        }
        drop(db);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn a_writer_dropped_in_the_queue_never_runs() {
        let db = Db::memory("queue-dropped", 4).unwrap();
        let (gate, first) = held(&db).await;
        let (scope, ran) = (RequestScope::default(), Arc::default());
        let dropped = write(&db, &scope, &ran, 1);
        settle().await;
        dropped.abort();
        assert!(dropped.await.unwrap_err().is_cancelled());
        drop(gate);
        first.await.unwrap().unwrap();
        // Every turn is back, so nothing runs any more.
        drop(db.pool.running.acquire_many(4).await.unwrap());
        assert!(ran.lock().unwrap().is_empty(), "it ran with its caller gone");
        write(&db, &scope, &ran, 2).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_writer_whose_request_ends_leaves_the_queue() {
        let db = Db::memory("queue-ended", 4).unwrap();
        let (gate, first) = held(&db).await;
        let (scope, ran) = (RequestScope::default(), Arc::default());
        let ended = write(&db, &scope, &ran, 1);
        settle().await;
        scope.cancel();
        settle().await;
        assert!(ended.is_finished(), "it still waits for its turn");
        assert!(matches!(ended.await.unwrap(), Err(DbError::Cancelled)));
        drop(gate);
        first.await.unwrap().unwrap();
        assert!(ran.lock().unwrap().is_empty());
    }

    // It is first in the queue, and a read has the only connection.
    #[tokio::test]
    async fn a_writer_whose_request_ends_before_it_begins_never_runs() {
        let db = Db::memory("queue-begun", 1).unwrap();
        let (gate, opened) = mpsc::channel::<()>();
        let reader = tokio::spawn({
            let db = db.clone();
            async move { db.run(move |_| Ok(opened.recv().is_err())).await }
        });
        settle().await;
        let (scope, ran) = (RequestScope::default(), Arc::default());
        let ended = write(&db, &scope, &ran, 1);
        settle().await;
        scope.cancel();
        drop(gate);
        assert!(reader.await.unwrap().unwrap());
        assert!(matches!(ended.await.unwrap(), Err(DbError::Cancelled)));
        assert!(ran.lock().unwrap().is_empty(), "it ran after its request had ended");
    }

    #[tokio::test]
    async fn the_next_writer_waits_for_work_whose_caller_is_gone() {
        let db = Db::memory("queue-left", 4).unwrap();
        let (gate, first) = held(&db).await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert_eq!(db.pool.writer.available_permits(), 0, "the lock is held, the place given up");
        let ran = Arc::default();
        let next = write(&db, &RequestScope::default(), &ran, 1);
        drop(gate);
        next.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn work_that_panics_gives_its_place_to_the_next_writer() {
        let db = Db::memory("queue-panic", 4).unwrap();
        let (gate, first) = held(&db).await;
        let scope = RequestScope::default();
        let panics = tokio::spawn({
            let (db, scope) = (db.clone(), scope.clone());
            let work = |_: &rusqlite::Transaction<'_>| -> Result<(), DbError> { panic!("work") };
            async move { db.transaction(&scope, work).await }
        });
        settle().await;
        drop(gate);
        first.await.unwrap().unwrap();
        assert!(matches!(panics.await.unwrap(), Err(DbError::Task(_))));
        assert_eq!(db.pool.writer.available_permits(), 1, "its place was not given back");
        let ran = Arc::default();
        write(&db, &scope, &ran, 1).await.unwrap().unwrap();
        assert_eq!(*ran.lock().unwrap(), [1]);
    }

    /// How far a transaction on `db` comes at once, asked for on this thread.
    fn asked_here(db: &Db) -> String {
        let scope = RequestScope::default();
        let asked = pin!(db.transaction(&scope, |_| Ok(())));
        match asked.poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Pending => "waits".to_owned(),
            Poll::Ready(ended) => format!("{ended:?}"),
        }
    }

    // One blocking thread, so each piece of work runs where the last one did.
    #[test]
    fn a_transaction_awaited_inside_another_is_refused_and_does_not_hang() {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        runtime.max_blocking_threads(1).build().unwrap().block_on(async {
            let scope = RequestScope::default();
            let db = Db::memory("queue-nested", 2).unwrap();
            let other = Db::memory("queue-nested-other", 2).unwrap();
            db.get().unwrap().execute_batch("CREATE TABLE t (n INTEGER)").unwrap();
            let (same, another) = (db.clone(), other.clone());
            let (first, again, another) = db
                .transaction(&scope, move |transaction| {
                    transaction.execute("INSERT INTO t VALUES (1)", [])?;
                    Ok((asked_here(&same), asked_here(&same), asked_here(&another)))
                })
                .await
                .unwrap();
            assert!(first.contains("would wait for itself"), "{first}");
            assert_eq!(first, again, "a refusal does not take the outer one's mark");
            let count = |db: &mut Connection| {
                Ok(db.query_row("SELECT count(*) FROM t", [], |row| row.get::<_, i64>(0))?)
            };
            assert_eq!(db.run(count).await.unwrap(), 1, "the outer one committed");
            assert_eq!(another, "waits", "another database has a queue of its own");
            // Nor is the thread marked for good by work that panics.
            let work = |_: &rusqlite::Transaction<'_>| -> Result<(), DbError> { panic!("work") };
            assert!(db.transaction(&scope, work).await.is_err());
            let after = db.clone();
            assert_eq!(db.run(move |_| Ok(asked_here(&after))).await.unwrap(), "waits");
        });
    }

    // L9-F40: this was a panic, and before that a wait without an end.
    #[tokio::test]
    async fn a_database_that_does_not_open_is_an_error_the_request_answers() {
        let gone = Arc::new(AtomicBool::new(false));
        let closed = Arc::clone(&gone);
        let db = Db::with(1, move || {
            if closed.load(Ordering::SeqCst) {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Connection::open_in_memory()
        })
        .unwrap();
        gone.store(true, Ordering::SeqCst);
        let held = db.get().unwrap();
        assert!(matches!(db.get(), Err(DbError::Sqlite(_))));

        let shared = db.clone();
        let app = crate::ServerApp::new().route(
            "/",
            crate::get(move || {
                let db = shared.clone();
                async move {
                    db.get()?;
                    Ok::<_, crate::ServerError>("connected")
                }
            })
            .public(),
        );
        let service = app.into_service();
        let ask = || {
            let request = http::Request::get("/").body(bytes::Bytes::new()).unwrap();
            service.handle(request, None)
        };
        assert_eq!(ask().await.status(), 500);
        drop(held);
        assert_eq!(ask().await.status(), 200, "the pooled one is back");
    }
}

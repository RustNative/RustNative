//! The data layer: a pooled SQLite database (`rusqlite`, bundled),
//! transactions tied to a request's scope, compile-time-checked queries
//! ([`crate::query!`]), migrations with up and down paths and a dry run,
//! and migrations generated from model changes ([`schema`], `C38`).
//!
//! Blocking database work never runs on the thread answering requests:
//! reads run on the runtime's blocking pool ([`Db::run`]), writes on one
//! thread of the database's own ([`Db::write`], [`Db::transaction`]).
//!
//! SQLite has one writer at a time, and its wait for the lock is no queue:
//! a writer passed over for 5 seconds fails. So the writers of one [`Db`]
//! queue here, in the order they asked: [`Db::transaction`], [`Db::write`]
//! and, for synchronous code, [`Db::blocking_writer`]. A connection from
//! [`Db::get`] or [`Db::run`] only reads (`PRAGMA query_only`), so no write
//! goes past the queue. Other processes on the file are not in it: a write
//! waits up to 5 seconds for theirs, and then fails.

mod again;
pub(crate) mod ident;
pub mod migrate;
mod own_tables;
pub mod policy;
pub mod schema;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

pub(crate) use again::{again_while, is_locked};
pub use again::{again_while_locked, transaction_while_locked};
pub use own_tables::OwnTables;
pub use rusqlite;
use rusqlite::types::{ToSqlOutput, Value};
use rusqlite::{Connection, OpenFlags, ToSql};
use rustnative_core::panic::{catch, panic_message};
use tokio::sync::oneshot;

use crate::scope::RequestScope;

/// Why a database operation failed.
#[derive(Debug)]
#[non_exhaustive]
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
            // SQLite says the same of a connection that may not write and of
            // a file that cannot be written.
            Self::Sqlite(error) if is_read_only(error) => write!(
                formatter,
                "{error}: a connection from Db::get or Db::run only reads, so write through \
                 Db::write, Db::transaction or Db::blocking_writer; if this was one of those, the \
                 database file is read-only"
            ),
            Self::Sqlite(error) => write!(formatter, "{error}"),
            Self::Cancelled => formatter.write_str("the request ended; nothing was written"),
            Self::Task(error) => write!(formatter, "database task: {error}"),
            Self::Refused(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Cancelled | Self::Task(_) | Self::Refused(_) => None,
        }
    }
}

/// Whether this is the plain code, which a `query_only` connection answers:
/// the extended ones name another cause (a file moved away, a directory
/// that cannot be written).
fn is_read_only(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _)
        if failure.extended_code == rusqlite::ffi::SQLITE_READONLY)
}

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
    writers: Mutex<Writers>,
    /// To the thread that queued writes run on, once there is one.
    thread: Mutex<Option<mpsc::Sender<Work>>>,
    /// Beside the pool, for lease bookkeeping only (see [`Db::reserved`]).
    reserved: Mutex<Connection>,
}

/// The writers of one database, one at a time and in the order they asked.
#[derive(Default)]
struct Writers {
    /// One of them has the [`Turn`].
    taken: bool,
    /// The turn is being given to the next, on some thread.
    passing: bool,
    /// It came back while it was being given.
    returned: bool,
    waiting: VecDeque<Start>,
}

/// Begins the next writer's work, elsewhere. It is given the turn, not told
/// to come and take it, so no writer waits for a task that nobody polls
/// (one on a thread which itself waits for the turn).
type Start = Box<dyn FnOnce(Turn) + Send>;

/// One queued write.
type Work = Box<dyn FnOnce() + Send>;

/// The right to write; dropped, it goes to the next in the queue.
struct Turn(Arc<Pool>);

impl Pool {
    fn writers(&self) -> std::sync::MutexGuard<'_, Writers> {
        self.writers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Calls `start` with the turn: now, or when those before it are done.
    fn in_turn(self: &Arc<Self>, start: Start) {
        let mut writers = self.writers();
        if writers.taken {
            writers.waiting.push_back(start);
            return;
        }
        writers.taken = true;
        drop(writers);
        start(Turn(Arc::clone(self)));
    }

    /// Runs `work` on the database's own thread, which the first of it
    /// starts. A turn given to work that must first get a thread of the
    /// runtime's blocking pool would be kept from everyone while that pool
    /// is full, of tasks that may themselves wait for the turn.
    ///
    /// The thread ends with the pool, which has the only sender.
    fn on_its_thread(&self, work: Work) -> std::io::Result<()> {
        let mut thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
        let sender = if let Some(sender) = &*thread {
            sender.clone()
        } else {
            let (sender, queued) = mpsc::channel::<Work>();
            std::thread::Builder::new().name("rustnative-db-writer".to_owned()).spawn(
                move || {
                    for work in queued {
                        // The work answers for its own panic; one of what it
                        // leaves behind must not end the thread.
                        drop(catch(false, work));
                    }
                },
            )?;
            thread.insert(sender).clone()
        };
        drop(thread);
        sender.send(work).map_err(|_| std::io::Error::other("the thread that writes is gone"))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut writers = self.0.writers();
        // A loop, not a call inside this one for each writer that is gone.
        writers.returned = true;
        if writers.passing {
            return;
        }
        while writers.returned {
            let Some(next) = writers.waiting.pop_front() else {
                writers.taken = false;
                return;
            };
            (writers.passing, writers.returned) = (true, false);
            drop(writers);
            next(Self(Arc::clone(&self.0)));
            writers = self.0.writers();
            writers.passing = false;
        }
    }
}

/// How long a statement waits for another process's writer before it fails,
/// and [`Db::blocking_writer`] for its turn.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How many connections [`Db::get`] opens past the pool's size. Each is a
/// file handle or two and a page cache, so callers without a limit of their
/// own must meet one here.
const BEYOND: usize = 64;

thread_local! {
    /// The databases this thread is writing to: the addresses of their pools.
    static WRITING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// Marks this thread, until dropped, in [`WRITING`]. It stays on its thread.
struct Writing(usize, PhantomData<*const ()>);

impl Writing {
    /// Refuses a write inside another one's work on the same database, which
    /// would wait for itself.
    fn check(database: usize) -> Result<(), DbError> {
        if WRITING.with_borrow(|writing| writing.contains(&database)) {
            return Err(DbError::Refused(
                "a write inside another one's work on the same database would wait for itself; \
                 write through the connection or transaction that is open"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    fn to(database: usize) -> Self {
        WRITING.with_borrow_mut(|writing| writing.push(database));
        Self(database, PhantomData)
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.with_borrow_mut(|writing| writing.retain(|database| *database != self.0));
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
    /// Whether it may write, which a pooled one may not.
    writes: bool,
    pool: Arc<Pool>,
    /// None for the one that writes, which there is always room for.
    _out: Option<tokio::sync::OwnedSemaphorePermit>,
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
            if self.writes && connection.pragma_update(None, "query_only", true).is_err() {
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

/// The connection that writes, from [`Db::blocking_writer`]. The next writer waits
/// until it is dropped. It cannot be sent to another thread, so a task that
/// can (one given to `tokio::spawn`, a request's handler) cannot hold it
/// over an `.await`.
pub struct Writer {
    // In the order they are dropped: the rollback, then the turn.
    connection: Pooled,
    _turn: Turn,
    _writing: Writing,
}

impl std::ops::Deref for Writer {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl std::ops::DerefMut for Writer {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.connection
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
    /// at once with `SQLITE_LOCKED` ("database table is locked") where one on a
    /// file reads what was there before, or waits its turn to write. A write
    /// fails so too while rows of its table are being read. The framework's
    /// own work in the background tries again; a statement of the
    /// application's can meet the error. A test that is to behave as the
    /// application does on a file opens one, in a temporary directory, with
    /// [`Self::open`].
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
            // Writers have a queue: see `Db::blocking_writer`.
            connection.pragma_update(None, "query_only", true)?;
            Ok(connection)
        });
        let idle = (0..size).map(|_| open()).collect::<Result<Vec<_>, _>>()?;
        let reserved = open()?;
        reserved.pragma_update(None, "query_only", false)?;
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
                writers: Mutex::default(),
                thread: Mutex::default(),
                reserved: Mutex::new(reserved),
            }),
        })
    }

    /// Borrows a connection to read with; [`Self::blocking_writer`] borrows one that
    /// writes (migration, 2026-12: this one could, past the queue of the
    /// others; now SQLite refuses it). When every pooled one is in use this opens
    /// another, closed when it is dropped, rather than wait for one: so it
    /// neither blocks the async worker it is called on nor deadlocks a
    /// caller that already holds a connection (`L9-F40`; it used to wait).
    ///
    /// The statements run on the calling thread. From async code prefer
    /// [`Self::run`], which moves them to the blocking pool and runs at most
    /// the pool's size at once.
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
        self.connection(Some(out))
    }

    fn connection(
        &self,
        out: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<Pooled, DbError> {
        let idle = || self.pool.idle.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let connection = match idle() {
            Some(connection) => connection,
            // One may have come back while the open failed.
            None => (self.pool.open)().or_else(|error| idle().ok_or(error))?,
        };
        let pool = Arc::clone(&self.pool);
        Ok(Pooled { connection: Some(connection), writes: false, pool, _out: out })
    }

    /// This database, as [`WRITING`] names it.
    fn address(&self) -> usize {
        Arc::as_ptr(&self.pool).addr()
    }

    /// How many writes wait for their turn now: a number to watch, since one
    /// that stays high says that some write takes long.
    #[must_use]
    pub fn writers_waiting(&self) -> usize {
        self.pool.writers().waiting.len()
    }

    /// A connection that may write, for who has the turn. There is one at a
    /// time, so the limit on readers does not hold it up.
    fn writable(&self) -> Result<Pooled, DbError> {
        let mut connection = self.connection(None)?;
        connection.writes = true;
        connection.pragma_update(None, "query_only", false)?;
        Ok(connection)
    }

    /// Borrows the connection that writes, for synchronous code: a schema
    /// made at the start, a command, a test. It waits, on the calling
    /// thread, for its turn after the writes asked for before it. In async
    /// code that holds up every other task of the thread, so use
    /// [`Self::write`] or [`Self::transaction`] there, which wait without a
    /// thread (migration, 2026-12: this was `writer`). Nothing can refuse it
    /// there: a thread of `spawn_blocking`, where it is right, looks the same
    /// from inside. Drop it before asking for anything else that writes.
    ///
    /// # Errors
    ///
    /// Its turn did not come in 5 seconds (`SQLITE_BUSY`), this thread is
    /// writing to this database already ([`DbError::Refused`]: that would
    /// wait for itself), or SQLite could not open a connection.
    pub fn blocking_writer(&self) -> Result<Writer, DbError> {
        let database = self.address();
        Writing::check(database)?;
        let (give, given) = mpsc::sync_channel(1);
        // One that gave up waiting drops the turn, which passes it on.
        self.pool.in_turn(Box::new(move |turn| drop(give.send(turn))));
        let turn = given.recv_timeout(BUSY_TIMEOUT).map_err(|_| {
            DbError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("another writer of this database held it for 5 seconds".to_owned()),
            ))
        })?;
        Ok(Writer { connection: self.writable()?, _turn: turn, _writing: Writing::to(database) })
    }

    /// Runs `work` on the connection reserved beside the pool: how a queue
    /// renews a lease from inside the task that may hold every pooled
    /// connection, so a healthy worker always renews in time. Keep `work`
    /// to one short statement; it never waits for the pool. (Migration,
    /// 2026-12: it is given to `work` to change, as by [`Self::run`]:
    /// `rusqlite` 0.41 sets a handler on no other.)
    pub fn reserved<T>(&self, work: impl FnOnce(&mut Connection) -> T) -> T {
        work(&mut self.pool.reserved.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Runs `work` with a connection to read with on the blocking pool, at
    /// most the pool's size at once; the rest wait without blocking a
    /// thread. [`Self::write`] is the one that writes (migration, 2026-12:
    /// this one could; now SQLite refuses it).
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
            // Not left to Tokio, whose error holds the panic and drops it
            // wherever that is dropped.
            catch(false, || work(&mut *db.get()?))
                .unwrap_or_else(|payload| Err(DbError::Task(panic_message(&*payload))))
        })
        .await
        .map_err(|error| DbError::Task(error.to_string()))?
    }

    /// Runs `work` with the connection that writes, on the database's own
    /// thread, in its turn (see [`Self::transaction`], which queues with it): for one
    /// statement, or work that has its own transactions. When the caller is
    /// dropped before its turn, as a request that ended drops its handler,
    /// `work` does not run; once it has begun it runs to its end, whoever is
    /// still there. So a write whose future is dropped is done whole or not
    /// at all, if `work` is one statement or one transaction. Two writes
    /// that a caller awaits one after the other are done in that order.
    ///
    /// It has its place in the queue once its future was polled for the first
    /// time: what asks to write after that is done after it.
    ///
    /// # Errors
    ///
    /// `work` failed, or this is awaited inside another write's work, as for
    /// [`Self::transaction`].
    pub async fn write<T, F>(&self, work: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, DbError> + Send + 'static,
    {
        self.queued(&RequestScope::default(), work).await
    }

    /// Runs `work` once those who asked to write before it are done, unless
    /// `scope` has ended or the caller is gone by then.
    async fn queued<T, F>(&self, scope: &RequestScope, work: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, DbError> + Send + 'static,
    {
        let database = self.address();
        Writing::check(database)?;
        let (say, mut said) = oneshot::channel();
        // Set by the first of the two: the work that begins, or the caller
        // that says its request ended before it did.
        let settled = Arc::new(AtomicBool::new(false));
        let (runtime, db) = (tokio::runtime::Handle::try_current().ok(), self.clone());
        let (ended, begins) = (scope.clone(), Arc::clone(&settled));
        self.pool.in_turn(Box::new(move |turn| {
            let pool = Arc::clone(&turn.0);
            let started = pool.on_its_thread(Box::new(move || {
                // As on the blocking pool, where the work ran before.
                let _runtime = runtime.as_ref().map(tokio::runtime::Handle::enter);
                // The work's, not the caller's, who may be gone before the
                // commit: held until after that, or the rollback.
                let turn = turn;
                if say.is_closed() {
                    return;
                }
                if ended.is_cancelled() || begins.swap(true, Ordering::SeqCst) {
                    drop(say.send(Err(DbError::Cancelled)));
                    return;
                }
                let done = catch(false, || {
                    let mut connection = db.writable()?;
                    let _writing = Writing::to(database);
                    work(&mut connection)
                });
                let done =
                    done.unwrap_or_else(|payload| Err(DbError::Task(panic_message(&*payload))));
                drop(turn);
                drop(say.send(done));
            }));
            if let Err(error) = started {
                rustnative_core::log::error(&format!(
                    "rustnative-server: db: no thread to write on: {error}"
                ));
            }
        }));
        let gone = |_| DbError::Task("the thread that writes gave no answer".to_owned());
        tokio::select! {
            biased;
            () = scope.cancelled() => {
                if settled.swap(true, Ordering::SeqCst) {
                    said.await.map_err(gone)?
                } else {
                    Err(DbError::Cancelled)
                }
            }
            done = &mut said => done.map_err(gone)?,
        }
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
    /// The writes of one `Db` and its clones, these and those of
    /// [`Self::write`] and [`Self::blocking_writer`], run one at a time, in the
    /// order they were asked for. One that waits here holds no connection and no
    /// thread, so reads go on beside it. It waits as long as the request
    /// lives: the request's deadline is the limit. When the request ends or
    /// the caller is dropped before its turn, `work` does not run; once it
    /// runs, the next one waits until it has ended, whether or not its caller
    /// is still there. `work` runs on a thread of the database's own, which
    /// ends with the last clone, and not on the runtime's blocking pool
    /// (migration, 2026-12): a runtime that shuts down does not wait for it,
    /// and a process that ends before the commit has written nothing. Other processes, and lease renewals
    /// ([`Self::reserved`]), are not in this queue: for them a write waits up
    /// to 5 seconds, and then fails.
    ///
    /// # Errors
    ///
    /// `work` failed, or [`DbError::Cancelled`]. [`DbError::Refused`] when it
    /// is awaited inside the work of another write on this database, on
    /// that work's own thread (`Handle::block_on`): it would wait for itself.
    /// Work that blocks on another thread or task which awaits one is not
    /// found, and never ends.
    pub async fn transaction<T, F>(&self, scope: &RequestScope, work: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, DbError> + Send + 'static,
    {
        let ended = scope.clone();
        self.queued(scope, move |connection| {
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let value = work(&transaction)?;
            if ended.is_cancelled() {
                transaction.rollback()?;
                return Err(DbError::Cancelled);
            }
            transaction.commit()?;
            Ok(value)
        })
        .await
    }
}

/// An error if `transaction` is over. SQLite rolls one back by itself on some
/// errors (a full disk), and the statements behind that are each stored alone.
/// Ask it of a transaction that an application's own work was in, before
/// something is stored that is to stand or fall with that work.
///
/// # Errors
///
/// [`DbError::Refused`]: it is over.
// Public for the framework's own crates (durable), not for applications.
#[doc(hidden)]
pub fn still_open(transaction: &rusqlite::Transaction<'_>) -> Result<(), DbError> {
    if transaction.is_autocommit() {
        return Err(DbError::Refused(
            "the transaction was over before its work was: SQLite rolled it back at an error, \
             or the work ended it"
                .to_owned(),
        ));
    }
    Ok(())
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
    async fn queued_writers_hold_no_connection_and_run_in_order() {
        let (folder, db) = in_a_file("queue-order", 4);
        let (gate, first) = held(&db).await;
        let (scope, ran) = (RequestScope::default(), Arc::default());
        let queued: Vec<_> = (0..6).map(|number| write(&db, &scope, &ran, number)).collect();
        settle().await;
        assert_eq!(db.pool.running.available_permits(), 4, "a writer holds up a read");
        assert_eq!(db.pool.idle.lock().unwrap().len(), 3, "a queued writer holds a connection");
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
        // Behind it in the queue, so once this has run it would have too.
        write(&db, &scope, &ran, 2).await.unwrap().unwrap();
        assert_eq!(*ran.lock().unwrap(), [2], "it ran with its caller gone");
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

    // It has its turn before its caller, on this thread, is told of the end.
    #[tokio::test]
    async fn a_writer_whose_request_ends_before_it_begins_never_runs() {
        let db = Db::memory("queue-begun", 1).unwrap();
        let (gate, _first) = held(&db).await;
        let (scope, ran) = (RequestScope::default(), Arc::default());
        let ended = write(&db, &scope, &ran, 1);
        settle().await;
        scope.cancel();
        drop(gate);
        // Behind it, and waited for without running a task here.
        drop(db.blocking_writer().unwrap());
        assert!(ran.lock().unwrap().is_empty(), "it ran after its request had ended");
        assert!(matches!(ended.await.unwrap(), Err(DbError::Cancelled)));
    }

    // Task 8.3 E6: jobs, sessions and the like waited for SQLite's lock,
    // which is no queue.
    #[tokio::test]
    async fn every_way_to_write_waits_in_one_queue() {
        let (folder, db) = in_a_file("queue-one", 4);
        let (gate, first) = held(&db).await;
        let (scope, ran) = (RequestScope::default(), Arc::<Mutex<Vec<u32>>>::default());
        let note = |number| {
            let ran = Arc::clone(&ran);
            move || ran.lock().unwrap().push(number)
        };
        let one = write(&db, &scope, &ran, 1);
        settle().await;
        let two = tokio::spawn({
            let (db, note) = (db.clone(), note(2));
            async move {
                let work = move |db: &mut Connection| {
                    note();
                    Ok(db.execute_batch("CREATE TABLE t (n INTEGER)")?)
                };
                db.write(work).await
            }
        });
        settle().await;
        let three = std::thread::spawn({
            let (db, note) = (db.clone(), note(3));
            move || {
                let writer = db.blocking_writer().unwrap();
                note();
                writer.execute("INSERT INTO t VALUES (3)", []).unwrap()
            }
        });
        while db.pool.writers().waiting.len() < 3 {
            assert!(ran.lock().unwrap().is_empty(), "one went past the queue");
            let ended = one.is_finished() || two.is_finished() || three.is_finished();
            assert!(!ended, "one ended without waiting for its turn");
            yield_now().await;
        }
        let four = write(&db, &scope, &ran, 4);
        settle().await;
        drop(gate);
        for writer in [first, one, two, four] {
            writer.await.unwrap().unwrap();
        }
        assert_eq!(three.join().unwrap(), 1);
        assert_eq!(*ran.lock().unwrap(), [1, 2, 3, 4]);
        drop(db);
        std::fs::remove_dir_all(folder).unwrap();
    }

    // So no write goes past the queue.
    #[tokio::test]
    async fn a_connection_had_to_read_does_not_write() {
        fn insert(db: &mut Connection) -> Result<usize, DbError> {
            Ok(db.execute("INSERT INTO t VALUES (1)", [])?)
        }
        let db = Db::memory("queue-reads-only", 1).unwrap();
        db.blocking_writer().unwrap().execute_batch("CREATE TABLE t (n INTEGER)").unwrap();
        // The pooled one, which has just written, and one past the pool.
        for mut connection in [db.get().unwrap(), db.get().unwrap()] {
            assert!(insert(&mut connection).unwrap_err().to_string().contains("Db::write"));
            assert!(connection.execute_batch("BEGIN IMMEDIATE").is_err());
        }
        assert!(db.run(insert).await.unwrap_err().to_string().contains("Db::write"));
        assert_eq!(db.write(insert).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn a_write_inside_another_ones_work_is_refused_at_once() {
        let db = Db::memory("queue-writer-nested", 2).unwrap();
        let other = Db::memory("queue-writer-nested-other", 2).unwrap();
        let refused = |db: &Db| db.blocking_writer().map(drop).unwrap_err().to_string();
        let held = db.blocking_writer().unwrap();
        assert!(refused(&db).contains("would wait for itself"));
        // Another database's writer does not take this one's mark.
        drop(other.blocking_writer().unwrap());
        assert!(refused(&db).contains("would wait for itself"));
        drop(held);
        let same = db.clone();
        let inside = db.transaction(&RequestScope::default(), move |_| Ok(refused(&same))).await;
        assert!(inside.unwrap().contains("would wait for itself"));
        assert!(db.blocking_writer().is_ok(), "nor is a mark left");
    }

    // U51 D1, D3: the turn was given to work that then waited for a thread
    // of the blocking pool, whose threads waited for the turn.
    #[test]
    fn a_write_needs_no_thread_of_a_blocking_pool_that_is_full() {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.max_blocking_threads(1).build().unwrap();
        runtime.block_on(async {
            let db = Db::memory("queue-one-thread", 1).unwrap();
            let scope = RequestScope::default();
            // Held on another thread: on this one the next write would be
            // refused, as one inside another.
            let ((has, had), (release, released)) = (mpsc::channel(), mpsc::channel::<()>());
            let holder = std::thread::spawn({
                let db = db.clone();
                move || {
                    let held = db.blocking_writer().unwrap();
                    has.send(()).unwrap();
                    released.recv().unwrap_err();
                    drop(held);
                }
            });
            had.recv().unwrap();
            let queued = db.transaction(&scope, |_| Ok(()));
            let mut queued = pin!(queued);
            assert!(queued.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            // The pool's only thread now waits behind it.
            let behind = tokio::task::spawn_blocking({
                let db = db.clone();
                move || db.blocking_writer().map(drop)
            });
            while db.writers_waiting() < 2 {
                assert!(!behind.is_finished(), "it ended without waiting for the writer");
                yield_now().await;
            }
            drop(release);
            let (queued, behind) = tokio::join!(queued, behind);
            holder.join().unwrap();
            assert!(queued.is_ok(), "{queued:?}");
            let behind = behind.unwrap();
            assert!(behind.is_ok(), "it waited for a thread that waited for it: {behind:?}");
        });
    }

    // U51 D1: every connection there may be is out, to readers.
    #[tokio::test]
    async fn a_write_has_a_connection_however_many_read() {
        let db = Db::memory("queue-full", 1).unwrap();
        let readers: Vec<_> = std::iter::from_fn(|| db.get().ok()).collect();
        assert_eq!(readers.len(), 1 + BEYOND);
        let written = db.write(|db| Ok(db.execute_batch("CREATE TABLE t (n INTEGER)")?)).await;
        assert!(written.is_ok(), "{written:?}");
        assert!(db.blocking_writer().is_ok());
    }

    #[tokio::test]
    async fn work_whose_panic_panics_as_it_is_dropped_says_what_it_was() {
        /// What a panic is raised with, whose own drop panics too.
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                panic!("the payload's own drop");
            }
        }
        fn work(_: &mut Connection) -> Result<(), DbError> {
            std::panic::panic_any(Bomb)
        }
        let db = Db::memory("queue-payload", 2).unwrap();
        for done in [db.run(work).await, db.write(work).await] {
            let said = done.unwrap_err().to_string();
            assert!(said.contains("a panic with a non-string payload"), "{said}");
        }
        db.write(|_| Ok(())).await.unwrap();
    }

    // U51 D3: it has no owner but the pool.
    #[tokio::test]
    async fn the_thread_that_writes_starts_with_the_first_write_and_ends_with_the_pool() {
        /// Says so when the thread it is kept on ends.
        struct Ends(mpsc::Sender<()>);
        impl Drop for Ends {
            fn drop(&mut self) {
                self.0.send(()).ok();
            }
        }
        thread_local!(static ENDS: RefCell<Option<Ends>> = const { RefCell::new(None) });
        let db = Db::memory("queue-thread", 1).unwrap();
        drop(db.blocking_writer().unwrap());
        assert!(db.pool.thread.lock().unwrap().is_none(), "started before there was work for it");
        let (say, ended) = mpsc::channel();
        let keep = |_: &mut Connection| {
            ENDS.set(Some(Ends(say)));
            Ok(())
        };
        db.write(keep).await.unwrap();
        assert!(ended.try_recv().is_err(), "one thread for each write");
        drop(db);
        ended.recv().unwrap();
    }

    // U51 D4: the file may be what cannot be written.
    #[test]
    fn a_refused_write_names_the_causes_it_may_have() {
        let shown = |code| {
            let failure = rusqlite::ffi::Error::new(code);
            DbError::Sqlite(rusqlite::Error::SqliteFailure(failure, None)).to_string()
        };
        let plain = shown(rusqlite::ffi::SQLITE_READONLY);
        assert!(plain.contains("Db::write") && plain.contains("file is read-only"), "{plain}");
        let moved = shown(rusqlite::ffi::SQLITE_READONLY_DBMOVED);
        assert!(!moved.contains("Db::write"), "{moved}");
    }

    // The runtime's only thread waits behind a task that only it could poll.
    #[tokio::test]
    async fn a_writer_that_blocks_its_thread_does_not_wait_for_a_task_on_it() {
        let db = Db::memory("queue-blocks", 2).unwrap();
        let (gate, first) = held(&db).await;
        let (scope, ran) = (RequestScope::default(), Arc::default());
        let before = write(&db, &scope, &ran, 1);
        settle().await;
        drop(gate);
        drop(db.blocking_writer().unwrap());
        assert_eq!(*ran.lock().unwrap(), [1]);
        first.await.unwrap().unwrap();
        before.await.unwrap().unwrap();
    }

    // Each gave the turn back while it was being given: a call inside the
    // last one's for each would run out of stack.
    #[test]
    fn a_long_queue_of_writers_that_are_gone_is_passed_over() {
        let db = Db::memory("queue-gone", 1).unwrap();
        let first = db.blocking_writer().unwrap();
        for _ in 0..200_000 {
            db.pool.in_turn(Box::new(drop));
        }
        drop(first);
        assert!(!db.pool.writers().taken);
        assert!(db.blocking_writer().is_ok());
    }

    #[tokio::test]
    async fn the_next_writer_waits_for_work_whose_caller_is_gone() {
        let db = Db::memory("queue-left", 4).unwrap();
        let (gate, first) = held(&db).await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert!(db.pool.writers().taken, "the lock is held, the place given up");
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
        assert!(!db.pool.writers().taken, "its place was not given back");
        let ran = Arc::default();
        write(&db, &scope, &ran, 1).await.unwrap().unwrap();
        assert_eq!(*ran.lock().unwrap(), [1]);
    }

    /// How far a transaction on `db` comes at once, asked for on this thread.
    /// One that is to wait needs something to wait for: with nobody writing,
    /// it may be done before it is looked at.
    fn asked_here(db: &Db) -> String {
        let scope = RequestScope::default();
        let asked = pin!(db.transaction(&scope, |_| Ok(())));
        match asked.poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Pending => "waits".to_owned(),
            Poll::Ready(ended) => format!("{ended:?}"),
        }
    }

    #[test]
    fn a_transaction_awaited_inside_another_is_refused_and_does_not_hang() {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        runtime.max_blocking_threads(1).build().unwrap().block_on(async {
            let scope = RequestScope::default();
            let db = Db::memory("queue-nested", 2).unwrap();
            let other = Db::memory("queue-nested-other", 2).unwrap();
            db.blocking_writer().unwrap().execute_batch("CREATE TABLE t (n INTEGER)").unwrap();
            let (same, another) = (db.clone(), other.clone());
            let writing = other.blocking_writer().unwrap();
            let (first, again, another) = db
                .transaction(&scope, move |transaction| {
                    transaction.execute("INSERT INTO t VALUES (1)", [])?;
                    Ok((asked_here(&same), asked_here(&same), asked_here(&another)))
                })
                .await
                .unwrap();
            drop(writing);
            assert!(first.contains("would wait for itself"), "{first}");
            assert_eq!(first, again, "a refusal does not take the outer one's mark");
            let count = |db: &mut Connection| {
                Ok(db.query_row("SELECT count(*) FROM t", [], |row| row.get::<_, i64>(0))?)
            };
            assert_eq!(db.run(count).await.unwrap(), 1, "the outer one committed");
            assert_eq!(another, "waits", "another database has a queue of its own");
            // Nor is a mark left by work that panics: on the database's own
            // thread, the next work's is the only one.
            let work = |_: &rusqlite::Transaction<'_>| -> Result<(), DbError> { panic!("work") };
            assert!(db.transaction(&scope, work).await.is_err());
            let marks = db.write(|_| Ok(WRITING.with_borrow(Vec::len))).await.unwrap();
            assert_eq!(marks, 1);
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

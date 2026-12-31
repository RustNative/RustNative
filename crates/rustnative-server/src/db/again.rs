//! Another try, for a statement of the framework's own that meets a lock
//! and whose error nobody would hear of.

use std::time::{Duration, Instant};

use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::{BUSY_TIMEOUT, DbError};

/// Runs `attempt` again while a lock of another connection keeps it out, for
/// 5 seconds at most, and then answers its error. In a file SQLite waits as
/// long by itself; in a database in memory it refuses at once
/// ([`Db::memory`](super::Db::memory)).
///
/// It keeps what it was called with meanwhile, the one writer too, so other
/// writes wait behind it. That is a matter of a database in memory: in a file
/// SQLite's own wait has taken the 5 seconds by then, and it does not go on.
///
/// It sleeps in between: call it where a thread may wait, in the work of
/// [`Db::run`](super::Db::run) or [`Db::write`](super::Db::write), and not in
/// async code. `attempt` is one statement or one whole transaction
/// ([`transaction_while_locked`]), for all of it is done again.
///
/// # Errors
///
/// The last error of `attempt`; any other than a lock is answered at once.
// Public for the framework's own crates (durable, sync), not for applications.
#[doc(hidden)]
pub fn again_while_locked<T>(attempt: impl FnMut() -> Result<T, DbError>) -> Result<T, DbError> {
    let began = Instant::now();
    again_while(|| began.elapsed() < BUSY_TIMEOUT, attempt)
}

/// `work` in a transaction that may write, from its start to its commit
/// [again while it is locked out](again_while_locked): what an attempt did
/// before it met the lock is rolled back. The one to give to
/// [`Db::write`](super::Db::write).
///
/// # Errors
///
/// As [`again_while_locked`].
// Public as the one above is.
#[doc(hidden)]
pub fn transaction_while_locked<T>(
    connection: &mut Connection,
    mut work: impl FnMut(&Transaction<'_>) -> Result<T, DbError>,
) -> Result<T, DbError> {
    again_while_locked(|| {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = work(&transaction)?;
        transaction.commit()?;
        Ok(value)
    })
}

/// [`again_while_locked`], for as long as `goes_on` says so.
pub(crate) fn again_while<T>(
    goes_on: impl Fn() -> bool,
    mut attempt: impl FnMut() -> Result<T, DbError>,
) -> Result<T, DbError> {
    let mut pause = Duration::from_millis(1);
    loop {
        match attempt() {
            Err(error) if is_locked(&error) && goes_on() => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(20));
            }
            done => return done,
        }
    }
}

/// Whether a lock of another connection was in the way, so that another try
/// may do. "Busy" is what a file says, after its own wait: another process
/// writes to it.
pub(crate) fn is_locked(error: &DbError) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(error, DbError::Sqlite(error)
        if matches!(error.sqlite_error_code(), Some(DatabaseBusy | DatabaseLocked)))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::super::Db;
    use super::{again_while, again_while_locked, transaction_while_locked};

    // A statement that meets a lock in memory is refused at once.
    #[test]
    fn what_a_lock_keeps_out_is_tried_again_whole_and_nothing_else_is() {
        let db = Db::memory("again", 2).unwrap();
        let tables = "CREATE TABLE one (n INTEGER); CREATE TABLE two (n INTEGER);
                      INSERT INTO two VALUES (0)";
        db.blocking_writer().unwrap().execute_batch(tables).unwrap();
        let reader = db.get().unwrap();
        let mut statement = reader.prepare("SELECT n FROM two").unwrap();
        let mut rows = Some(statement.query([]).unwrap());
        assert!(rows.as_mut().unwrap().next().unwrap().is_some());

        let tries = Cell::new(0);
        transaction_while_locked(&mut db.blocking_writer().unwrap(), |transaction| {
            tries.set(tries.get() + 1);
            if tries.get() == 3 {
                rows = None;
            }
            transaction.execute("INSERT INTO one VALUES (1)", [])?;
            transaction.execute("UPDATE two SET n = n + 1", [])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(tries.get(), 3);
        let sum = "SELECT (SELECT count(*) FROM one) + (SELECT n FROM two)";
        let sum: i64 = db.get().unwrap().query_row(sum, [], |row| row.get(0)).unwrap();
        assert_eq!(sum, 2, "each was done once");

        let missing = || {
            tries.set(tries.get() + 1);
            Ok(db.get()?.execute_batch("SELECT * FROM missing")?)
        };
        again_while_locked(missing).unwrap_err();
        assert_eq!(tries.get(), 4, "a lock is not what kept it out");
    }

    #[test]
    fn a_lock_that_stays_is_answered_in_the_end() {
        let db = Db::memory("again-ends", 2).unwrap();
        let writer = db.blocking_writer().unwrap();
        writer
            .execute_batch("CREATE TABLE t (n INTEGER); BEGIN; INSERT INTO t VALUES (1)")
            .unwrap();
        let (left, tries) = (Cell::new(3), Cell::new(0));
        let goes_on = || left.replace(left.get() - 1) > 0;
        let refused = again_while(goes_on, || {
            tries.set(tries.get() + 1);
            Ok(db.get()?.query_row("SELECT n FROM t", [], |row| row.get::<_, i64>(0))?)
        });
        assert!(refused.unwrap_err().to_string().contains("locked"));
        assert_eq!(tries.get(), 4);
    }
}

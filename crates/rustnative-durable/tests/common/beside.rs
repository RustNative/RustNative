//! What is to wait for another connection's lock, in a database in memory:
//! SQLite refuses there at once what it would wait for in a file.

use std::fmt::Debug;
use std::pin::{Pin, pin};
use std::time::Duration;

use rustnative_server::db::Db;

/// The answer of `work`, which is to write to `table` while it is being read:
/// it is not done before that is over.
pub async fn beside_a_reader<T: Debug>(db: &Db, table: &str, work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    let reader = db.get().unwrap();
    let mut statement = reader.prepare(&format!("SELECT * FROM {table}")).unwrap();
    let mut rows = statement.query([]).unwrap();
    assert!(rows.next().unwrap().is_some(), "{table} has a row");
    waits(work.as_mut()).await;
    drop(rows);
    work.await
}

/// The answer of `work`, which is to read what `sql` writes to: it is not done
/// before that is committed.
pub async fn beside_a_write<T: Debug>(db: &Db, sql: &str, work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    let writer = db.blocking_writer().unwrap();
    writer.execute_batch(&format!("BEGIN; {sql}")).unwrap();
    waits(work.as_mut()).await;
    writer.execute_batch("COMMIT").unwrap();
    drop(writer);
    work.await
}

async fn waits<T: Debug>(work: Pin<&mut impl Future<Output = T>>) {
    tokio::select! {
        biased;
        done = work => panic!("it did not wait: {done:?}"),
        () = tokio::time::sleep(Duration::from_millis(30)) => {}
    }
}

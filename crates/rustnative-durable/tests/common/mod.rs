//! What the tests on a paused clock share.

use std::time::Duration;

use rustnative_server::db::Db;

/// Keeps the paused clock with `db`. Tokio moves that clock to the next
/// timer as soon as none of its tasks can go on, and a write does not count:
/// it is on the database's own thread. So a lease or a time limit could run
/// out while the write it waits for takes a few microseconds. With this, the
/// clock moves by 10 ms at most while one is under way.
pub fn steady(db: &Db) {
    let db = db.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            written(&db).await;
        }
    });
}

/// Returns once the writes asked for so far are done; the paused clock
/// stands still meanwhile.
///
/// The write has a task of its own, since no other thread may wake the one
/// that yields. Such a wake takes the place of the task's own, and until that
/// thread has put it into Tokio's queue, no task seems able to go on: the clock
/// went to the next timer, once in some hundred runs.
pub async fn written(db: &Db) {
    let db = db.clone();
    let last = tokio::spawn(async move { drop(db.write(|_| Ok(())).await) });
    while !last.is_finished() {
        tokio::task::yield_now().await;
    }
}

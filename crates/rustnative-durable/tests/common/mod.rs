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
pub async fn written(db: &Db) {
    let mut last = std::pin::pin!(db.write(|_| Ok(())));
    loop {
        tokio::select! {
            biased;
            _ = &mut last => return,
            () = tokio::task::yield_now() => {}
        }
    }
}

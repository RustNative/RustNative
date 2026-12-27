//! Task 8.3 E6: two processes writing one database file at once lose no
//! write and see no error. A file of its own, for the process it starts.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_server::RequestScope;
use rustnative_server::db::{Db, DbError};

const DATABASE: &str = "RUSTNATIVE_TEST_TWO_WRITERS";
const ROUNDS: i64 = 10;

/// The database, by one connection that does not wait for the disk: who has
/// the lock is the same without, and a slow disk held one commit, and so the
/// lock, for longer than the other process waits for it.
fn open(path: &str) -> Db {
    let db = Db::open(path, 1).unwrap();
    db.blocking_writer().unwrap().execute_batch("PRAGMA synchronous = OFF").unwrap();
    db
}

/// Adds one to the counter: reads it, calls `between`, writes what it read
/// and one. The shape that loses an update, or fails, when the lock comes
/// after the read. Says how it ended: `wrote`, or the error.
async fn add_one(db: &Db, between: impl FnOnce() + Send + 'static) -> String {
    let added: Result<(), DbError> = db
        .transaction(&RequestScope::default(), |transaction| {
            let n: i64 = transaction.query_row("SELECT n FROM counter", [], |row| row.get(0))?;
            between();
            transaction.execute("UPDATE counter SET n = ?1", [n + 1])?;
            Ok(())
        })
        .await;
    added.map_or_else(|error| error.to_string(), |()| "wrote".to_owned())
}

/// The other process: [`two_processes_write_at_once_without_an_error_or_a_lost_write`]
/// runs this binary again with [`DATABASE`] set. For each line it is sent it
/// adds one, saying `has read` and then how that ended.
#[tokio::test]
#[ignore = "run by the test beside it, in a process of its own"]
async fn writer() {
    let Ok(path) = std::env::var(DATABASE) else { return };
    let db = open(&path);
    for _ in std::io::stdin().lock().lines() {
        let end = add_one(&db, || eprintln!("has read")).await;
        eprintln!("{end}");
    }
}

/// The next line, which comes: the limit is for a process that is gone.
fn next(lines: &Receiver<String>) -> String {
    lines.recv_timeout(Duration::from_secs(60)).expect("the other process says something")
}

// Each round one process waits for one write of the other, never for a turn
// among many: SQLite's wait for its lock is no queue, and a writer that is
// passed over again and again gives up.
#[tokio::test]
async fn two_processes_write_at_once_without_an_error_or_a_lost_write() {
    let folder = std::env::temp_dir().join(format!("rn-two-writers-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("app.db");
    let db = open(path.to_str().unwrap());
    db.blocking_writer()
        .unwrap()
        .execute_batch("CREATE TABLE counter (n INTEGER NOT NULL); INSERT INTO counter VALUES (0);")
        .unwrap();
    let mut other = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "writer", "--ignored", "--nocapture"])
        .env(DATABASE, &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (say, lines) = channel();
    let said = BufReader::new(other.stderr.take().unwrap());
    std::thread::spawn(move || said.lines().map_while(Result::ok).try_for_each(|l| say.send(l)));
    let other_side = Arc::new(Mutex::new((other.stdin.take().unwrap(), lines)));

    let mut ends = Vec::new();
    for _ in 0..ROUNDS {
        let side = Arc::clone(&other_side);
        let (tell, told) = channel();
        // The other begins while this one is between its read and its write.
        // It can read only once this one is done, so the wait for it to say
        // so runs out; a wait too short for the machine finds less, and
        // never fails.
        let between = move || {
            let (stdin, lines) = &mut *side.lock().unwrap();
            writeln!(stdin, "add one").unwrap();
            let early = lines.recv_timeout(Duration::from_millis(300));
            tell.send(early != Err(RecvTimeoutError::Timeout)).unwrap();
        };
        let end = add_one(&db, between).await;
        let early = told.recv().unwrap_or_else(|_| panic!("a writer saw an error: {end}"));
        ends.push(end);
        let (_, lines) = &*other_side.lock().unwrap();
        if !early {
            assert_eq!(next(lines), "has read");
        }
        ends.push(next(lines));
    }
    drop(other_side);
    assert!(other.wait().unwrap().success());
    let kept: i64 =
        db.get().unwrap().query_row("SELECT n FROM counter", [], |row| row.get(0)).unwrap();
    drop(db);
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(ends.iter().all(|end| end == "wrote"), "a writer saw an error: {ends:?}");
    assert_eq!(kept, 2 * ROUNDS, "writes were lost");
}

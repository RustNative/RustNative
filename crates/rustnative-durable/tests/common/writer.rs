//! Another one that writes to the database, while the test looks on.

use std::sync::mpsc;

use rustnative_server::db::Db;

/// Holds the database's writer on a thread of its own until it is dropped.
pub struct Held(Option<mpsc::Sender<&'static str>>, Option<std::thread::JoinHandle<()>>);

pub fn hold_the_writer(db: &Db) -> Held {
    let (held, holds) = line_up_for_the_writer(db);
    holds.recv().unwrap();
    held
}

/// The same, behind those who wait already; it says when it holds it.
pub fn line_up_for_the_writer(db: &Db) -> (Held, mpsc::Receiver<()>) {
    let (release, released) = mpsc::channel::<&str>();
    let (say, holds) = mpsc::channel();
    let db = db.clone();
    let thread = std::thread::spawn(move || {
        let held = db.blocking_writer().unwrap();
        say.send(()).unwrap();
        for sql in released {
            held.execute_batch(sql).unwrap();
        }
    });
    (Held(Some(release), Some(thread)), holds)
}

impl Held {
    /// Writes with it, before it is dropped. The test's own thread must not hold
    /// the writer it has another task of that thread wait for: `Db` refuses that.
    pub fn write(&self, sql: &'static str) {
        self.0.as_ref().unwrap().send(sql).unwrap();
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        drop(self.0.take());
        self.1.take().unwrap().join().unwrap();
    }
}

//! Migrations with up and down paths and a dry run.
//!
//! A migration is a pair of files in the migrations directory,
//! `0001_create_users.up.sql` and `0001_create_users.down.sql`, applied in
//! name order. Applied migrations are recorded in `_migrations`, each in
//! its own transaction, so a failed one leaves the database as it was.
//!
//! The record holds the SHA-256 of the `up` that ran (with `\n` line ends,
//! so a checkout's line endings do not matter). An applied migration that
//! was edited since is refused rather than ignored: the database is not
//! what the files say it is. The record's own format is in `_formats`
//! ([`OwnTables`]); another one is refused, and nothing is applied.
//!
//! A program from before 2026-12 that applies a migration beside this one
//! records it without a checksum. Such a migration is not compared: an edit
//! of it is not noticed.
//!
//! Foreign keys are off while a migration or a rollback runs, as SQLite's own
//! procedure for changing a table asks: with them on, the `DROP TABLE` of a
//! table that is rebuilt deletes the rows of every table that refers to it by
//! `ON DELETE CASCADE`. In exchange nothing is committed that leaves more
//! rows of a table without the row they refer to than there were, or a table
//! that no row can be written to any more, as what it refers to is gone or is
//! no key now: it is refused by name. Rows that were like that before are
//! said once in the error log, and stay.
//! So a `DELETE` in a migration takes no rows of other tables with it, nor
//! does an `UPDATE` of a key change them; it names them itself (migration,
//! 2026-12: it cascaded).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{Connection, ErrorCode, TransactionBehavior};
use rustnative_core::log;
use sha2::{Digest, Sha256};

use super::{DbError, OwnTables};

const TABLES: OwnTables = OwnTables {
    name: "migrations",
    format: 2,
    create: "CREATE TABLE IF NOT EXISTS _migrations (name TEXT PRIMARY KEY NOT NULL, applied_at INTEGER NOT NULL, checksum TEXT)",
    // Every migration would be applied again, to a database that has them.
    deleted: None,
};

/// One migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// Its name (`0001_create_users`).
    pub name: String,
    /// The SQL that applies it.
    pub up: String,
    /// The SQL that reverses it.
    pub down: String,
}

/// The checksum of a migration's `up`.
pub(crate) fn checksum(up: &str) -> String {
    crate::security::hex(&Sha256::digest(up.replace("\r\n", "\n")))
}

/// The checksums `up` says it replaces (`-- replaces <checksum>`), which a
/// squash writes at its head.
pub(crate) fn replaced(up: &str) -> impl Iterator<Item = &str> {
    up.lines().map_while(|line| line.strip_prefix("-- replaces ")).map(str::trim)
}

/// A connection whose foreign keys are off until this is dropped, by an
/// error or a panic too: every later write of a [`Db`](super::Db) goes through
/// the same one. Inside a transaction SQLite ignores the setting, so this is
/// around it.
struct Unenforced<'a> {
    connection: &'a mut Connection,
    enforced: bool,
}

impl<'a> Unenforced<'a> {
    fn new(connection: &'a mut Connection) -> Result<Self, DbError> {
        let enforced = connection.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
        let this = Self { connection, enforced };
        this.enforce(false)?;
        Ok(this)
    }

    /// Turns them on or off, and sees that they are: SQLite ignores it without
    /// an error while a transaction is open, one whose rollback failed too.
    fn enforce(&self, on: bool) -> Result<(), DbError> {
        self.connection.pragma_update(None, "foreign_keys", on)?;
        let is: bool =
            self.connection.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
        if is == on {
            Ok(())
        } else {
            Err(DbError::Refused("a transaction is still open on this connection".to_owned()))
        }
    }
}

impl Drop for Unenforced<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.enforce(self.enforced) {
            log::error(&format!(
                "rustnative-server: foreign keys stay off on this connection: {error}"
            ));
        }
    }
}

/// A table, and one it refers to.
type Pair = (String, String);

/// What the tables refer to, read before a migration and after it. SQLite
/// tells names apart without their case, so they are in lower case here.
struct References {
    /// Every table, and its root page: a table that is renamed keeps it.
    pages: BTreeMap<String, i64>,
    /// Which columns of a table refer to which of another, in their order. A
    /// key that names no column of the other one has none there.
    refer: BTreeMap<Pair, Vec<(String, Option<String>)>>,
    /// How many rows refer to a row that is not there.
    dangling: BTreeMap<Pair, u64>,
    /// The tables SQLite checks no row of, as they refer to columns that are
    /// no key ("foreign key mismatch"). None can be written while keys are
    /// enforced, and a later migration may be what mends it.
    unchecked: BTreeSet<String>,
}

impl References {
    fn of(connection: &Connection) -> Result<Self, DbError> {
        let pages = connection
            .prepare("SELECT lower(name), rootpage FROM sqlite_schema WHERE type = 'table'")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<String, i64>>>()?;
        let mut refer = BTreeMap::<Pair, Vec<_>>::new();
        let mut keys = connection.prepare(
            "SELECT lower(child.name), lower(key.\"table\"), lower(key.\"from\"), lower(key.\"to\") \
             FROM sqlite_schema child, pragma_foreign_key_list(child.name) key \
             WHERE child.type = 'table' ORDER BY 1, 2, key.id, key.seq",
        )?;
        let mut keys = keys.query([])?;
        while let Some(row) = keys.next()? {
            let pair = (row.get(0)?, row.get(1)?);
            refer.entry(pair).or_default().push((row.get(2)?, row.get(3)?));
        }
        let (mut dangling, mut unchecked) = (BTreeMap::new(), BTreeSet::new());
        let mut check = connection.prepare(
            "SELECT lower(\"table\"), lower(parent), COUNT(*) FROM pragma_foreign_key_check(?1) \
             GROUP BY 1, 2",
        )?;
        for table in pages.keys() {
            let rows = check
                .query_map([table], |row| {
                    let count: i64 = row.get(2)?;
                    Ok(((row.get(0)?, row.get(1)?), u64::try_from(count).unwrap_or_default()))
                })
                .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>);
            match rows {
                Ok(rows) => dangling.extend(rows),
                Err(error) if error.sqlite_error_code() == Some(ErrorCode::Unknown) => {
                    unchecked.insert(table.clone());
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Self { pages, refer, dangling, unchecked })
    }

    /// Says what was wrong before anything ran.
    fn say(&self) {
        say(self.dangling.iter().map(|(pair, count)| (pair, *count)));
        if !self.unchecked.is_empty() {
            log::error(&format!(
                "rustnative-server: a reference to columns that are no key keeps SQLite from \
                 checking, and from writing, the rows of: {}",
                self.unchecked.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
            ));
        }
    }

    /// The name that `table`, one of `after`, has in this: its own, or the one
    /// it was renamed from.
    ///
    /// ponytail: a new table may be given the page of one that was dropped, and
    /// is then taken for that one renamed. For the rows it can hide only its own
    /// new ones; [`closed`] asks for the same columns as well.
    fn named<'a>(&'a self, after: &'a Self, table: &'a String) -> &'a String {
        if self.pages.contains_key(table) {
            return table;
        }
        let page = after.pages.get(table).filter(|page| **page > 0);
        let renamed = self.pages.iter().find(|(_, had)| Some(*had) == page);
        renamed.map_or(table, |(name, _)| name)
    }
}

fn listed<'a>(rows: impl IntoIterator<Item = (&'a Pair, u64)>) -> String {
    rows.into_iter()
        .map(|((table, parent), count)| {
            format!("{table}: {count} without the row in {parent} they refer to")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Says which rows were without theirs before a migration, if any were.
fn say<'a>(rows: impl IntoIterator<Item = (&'a Pair, u64)>) {
    let rows = listed(rows);
    if !rows.is_empty() {
        log::error(&format!(
            "rustnative-server: rows that were like this before the migrations, and stay: {rows}"
        ));
    }
}

/// The tables that took rows `before` and take none now, and why.
fn closed(before: &References, after: &References) -> Vec<String> {
    let still = after
        .refer
        .keys()
        .map(|(table, parent)| {
            (before.named(after, table).clone(), before.named(after, parent).clone())
        })
        .collect::<BTreeSet<Pair>>();
    // What `table` referred to, and was there.
    let sound = |table: &String| {
        let table = table.clone();
        before.refer.iter().filter(move |((child, parent), _)| {
            *child == table && before.pages.contains_key(parent)
        })
    };
    let mut closed = Vec::new();
    for table in &after.unchecked {
        let had = before.named(after, table);
        if !before.unchecked.contains(had) && sound(had).any(|(pair, _)| still.contains(pair)) {
            closed.push(format!("{table} refers to columns that are no key now"));
        }
    }
    for ((table, parent), columns) in &after.refer {
        if after.pages.contains_key(parent) {
            continue;
        }
        let had = before.named(after, table);
        // The parent was dropped; or it was renamed, which the reference
        // followed, and dropped under that name. A reference to a table that
        // is still to be made is neither. A new table may have the name or the
        // page of one that was dropped, and refers by other columns.
        // ponytail: by the same columns, it is refused though nothing is gone;
        // a column renamed together with such a parent is not noticed.
        let same = before.pages.get(had) == after.pages.get(table);
        if sound(had).any(|(pair, was)| {
            let same = same && was.iter().all(|column| columns.contains(column));
            pair.1 == *parent || (same && !still.contains(pair))
        }) {
            closed.push(format!("{table} refers to {parent}, which is gone"));
        }
    }
    closed
}

/// Refuses when `what` left rows without theirs that had it `before`, or a
/// table that takes no row any more.
///
/// ponytail: counted for each two tables, so what mends one row and breaks
/// another between the same two passes. The rows themselves have no name
/// that a rebuilt table keeps.
fn nothing_lost(connection: &Connection, before: &References, what: &str) -> Result<(), DbError> {
    let after = References::of(connection)?;
    let closed = closed(before, &after);
    if !closed.is_empty() {
        return Err(DbError::Refused(format!(
            "{what} would leave a table that no row can be written to ({}); to rebuild a table, \
             make the new one with its keys, copy the rows, drop the old one, and rename the new \
             one, in that order (nothing of it was kept)",
            closed.join("; ")
        )));
    }
    let (mut made, mut found) = (Vec::new(), Vec::new());
    for (pair, count) in &after.dangling {
        let had = (before.named(&after, &pair.0).clone(), before.named(&after, &pair.1).clone());
        // Nobody could tell before this mended the key.
        if before.unchecked.contains(&had.0) {
            found.push((pair, *count));
            continue;
        }
        let more = count.saturating_sub(before.dangling.get(&had).copied().unwrap_or_default());
        if more > 0 {
            made.push((pair, more));
        }
    }
    if made.is_empty() {
        say(found);
        return Ok(());
    }
    Err(DbError::Refused(format!(
        "{what} would leave rows that refer to a row that is gone ({}); a migration runs with \
         foreign keys off, so delete or change those rows in it too (nothing of it was kept)",
        listed(made)
    )))
}

/// An ordered set of migrations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Migrations(pub Vec<Migration>);

impl Migrations {
    /// Reads a migrations directory.
    ///
    /// # Errors
    ///
    /// The directory or a file cannot be read, or an `up` has no `down`.
    pub fn from_dir(directory: impl AsRef<Path>) -> std::io::Result<Self> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(directory.as_ref())? {
            let name = entry?.file_name();
            names.extend(
                name.to_str().and_then(|name| name.strip_suffix(".up.sql")).map(str::to_owned),
            );
        }
        // By name, not by file name: `query!` orders them the same way.
        names.sort();
        let read = |name: &str, kind: &str| {
            std::fs::read_to_string(directory.as_ref().join(format!("{name}.{kind}.sql")))
        };
        let migrations = names
            .into_iter()
            .map(|name| Ok(Migration { up: read(&name, "up")?, down: read(&name, "down")?, name }))
            .collect::<std::io::Result<Vec<_>>>()?;
        Ok(Self(migrations))
    }

    /// Refuses a database that applied something else under one of these
    /// names (`L9-F24`).
    fn verify(&self, connection: &Connection) -> Result<(), DbError> {
        if !Self::recorded(connection)? {
            return Ok(());
        }
        let mut statement =
            connection.prepare("SELECT checksum FROM _migrations WHERE name = ?1")?;
        for migration in &self.0 {
            let mut rows = statement.query([&migration.name])?;
            let Some(ran) = rows.next()?.map(|row| row.get::<_, Option<String>>(0)).transpose()?
            else {
                continue;
            };
            if ran.is_some_and(|ran| {
                ran != checksum(&migration.up) && !replaced(&migration.up).any(|old| old == ran)
            }) {
                return Err(DbError::Refused(format!(
                    "{} was edited after this database applied it; put the applied text back and \
                     make the change in a new migration (nothing was applied)",
                    migration.name
                )));
            }
        }
        Ok(())
    }

    /// Whether there is a record of migrations, which this program can read.
    fn recorded(connection: &Connection) -> Result<bool, DbError> {
        TABLES.check(connection)?;
        Ok(!super::schema::columns(connection, "_migrations")?.is_empty())
    }

    /// The applied migrations' names, in order. It writes nothing, so a
    /// connection from [`Db::get`](super::Db::get) will do, on a database
    /// that never had a migration too.
    ///
    /// # Errors
    ///
    /// SQLite refused, or the record is in another format.
    pub fn applied(connection: &Connection) -> Result<Vec<String>, DbError> {
        if !Self::recorded(connection)? {
            return Ok(Vec::new());
        }
        let mut statement = connection.prepare("SELECT name FROM _migrations ORDER BY name")?;
        let names = statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(names)
    }

    /// What [`Self::apply`] would run: the dry run, which writes nothing.
    ///
    /// # Errors
    ///
    /// SQLite refused, the record is in another format, or an applied
    /// migration was edited since.
    pub fn pending(&self, connection: &Connection) -> Result<Vec<&Migration>, DbError> {
        let applied = Self::applied(connection)?;
        self.verify(connection)?;
        Ok(self.0.iter().filter(|migration| !applied.contains(&migration.name)).collect())
    }

    /// Applies every pending migration; returns their names.
    ///
    /// # Errors
    ///
    /// A migration failed, or would leave rows that refer to a row that is
    /// gone or a table that no row can be written to (it and the ones after it
    /// are not applied); or an applied one was edited since, or the record is
    /// in another format (nothing is applied).
    pub fn apply(&self, connection: &mut Connection) -> Result<Vec<String>, DbError> {
        self.apply_unenforced(Unenforced::new(connection)?.connection)
    }

    fn apply_unenforced(&self, connection: &mut Connection) -> Result<Vec<String>, DbError> {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        TABLES.open(&transaction)?;
        transaction.commit()?;
        let pending = self.pending(connection)?.into_iter().cloned().collect::<Vec<_>>();
        let mut done = Vec::new();
        for migration in pending {
            // Immediate, then asked again: another process may have applied
            // it since `pending` was read.
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if Self::applied(&transaction)?.contains(&migration.name) {
                continue;
            }
            let before = References::of(&transaction)?;
            if done.is_empty() {
                before.say();
            }
            transaction.execute_batch(&migration.up)?;
            nothing_lost(&transaction, &before, &migration.name)?;
            transaction.execute(
                "INSERT INTO _migrations (name, applied_at, checksum) VALUES (?1, strftime('%s','now'), ?2)",
                [&migration.name, &checksum(&migration.up)],
            )?;
            transaction.commit()?;
            done.push(migration.name);
        }
        Ok(done)
    }

    /// What [`Self::rollback`] would reverse, in the order it would: the
    /// dry run.
    ///
    /// # Errors
    ///
    /// SQLite refused, the record is in another format, `target` is not
    /// applied, or one to reverse is not in this set.
    pub fn reversing(
        &self,
        connection: &Connection,
        target: Option<&str>,
    ) -> Result<Vec<&Migration>, DbError> {
        let refused = DbError::Refused;
        let applied = Self::applied(connection)?;
        let keep = match target {
            None => 0,
            Some(target) => {
                applied.iter().position(|name| name == target).ok_or_else(|| {
                    refused(format!("{target} is not an applied migration; nothing was reversed"))
                })? + 1
            }
        };
        applied[keep..]
            .iter()
            .rev()
            .map(|name| {
                self.0.iter().find(|migration| &migration.name == name).ok_or_else(|| {
                    refused(format!(
                        "{name} is applied but not in the migrations; nothing was reversed"
                    ))
                })
            })
            .collect()
    }

    /// Reverses applied migrations, newest first, until `target` is the
    /// newest applied (`None` reverses them all); returns their names.
    ///
    /// # Errors
    ///
    /// SQLite refused, the record is in another format, `target` is not
    /// applied, one to reverse is not in this set, a down migration failed, or
    /// they would leave rows that refer to a row that is gone or a table that
    /// no row can be written to. The rollback is one transaction, so in every
    /// case nothing is reversed.
    pub fn rollback(
        &self,
        connection: &mut Connection,
        target: Option<&str>,
    ) -> Result<Vec<String>, DbError> {
        self.rollback_unenforced(Unenforced::new(connection)?.connection, target)
    }

    fn rollback_unenforced(
        &self,
        connection: &mut Connection,
        target: Option<&str>,
    ) -> Result<Vec<String>, DbError> {
        // Immediate: the plan is read under the same write lock that
        // carries it out, so a concurrent `apply` cannot change it between.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        TABLES.open(&transaction)?;
        // L10-F9: the whole plan is checked before any of it runs, so a
        // mistyped target reverses nothing rather than everything.
        let reverse = self.reversing(&transaction, target)?;
        // Review 4: every step in one transaction, so a down that fails
        // part-way leaves the steps before it unreversed too.
        let before = References::of(&transaction)?;
        before.say();
        let mut undone = Vec::new();
        for migration in reverse {
            transaction.execute_batch(&migration.down)?;
            transaction.execute("DELETE FROM _migrations WHERE name = ?1", [&migration.name])?;
            undone.push(migration.name.clone());
        }
        nothing_lost(&transaction, &before, "the rollback")?;
        transaction.commit()?;
        Ok(undone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every write of a `Db` goes through the connection that ran the
    // migration.
    #[test]
    fn foreign_keys_are_on_again_after_a_panic() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection.pragma_update(None, "foreign_keys", true).unwrap();
        let on = |connection: &Connection| -> bool {
            connection.pragma_query_value(None, "foreign_keys", |row| row.get(0)).unwrap()
        };
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let held = Unenforced::new(&mut connection).unwrap();
            assert!(!on(held.connection));
            let _transaction = held.connection.transaction().unwrap();
            panic!("a bug below a migration");
        }));
        assert!(ended.is_err());
        assert!(on(&connection));
    }

    // rusqlite says nothing of a rollback that fails, and SQLite nothing of a
    // setting it ignores then.
    #[test]
    fn foreign_keys_that_stay_off_are_not_taken_for_on() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection.pragma_update(None, "foreign_keys", true).unwrap();
        let held = Unenforced::new(&mut connection).unwrap();
        held.connection.execute_batch("BEGIN").unwrap();
        let error = held.enforce(true).unwrap_err().to_string();
        assert!(error.contains("transaction is still open"), "{error}");
        held.connection.execute_batch("ROLLBACK").unwrap();
        held.enforce(true).unwrap();
    }
}

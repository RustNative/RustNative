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

use std::path::Path;

use rusqlite::{Connection, TransactionBehavior};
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
    /// A migration failed (it and the ones after it are not applied), or
    /// an applied one was edited since or the record is in another format
    /// (nothing is applied).
    pub fn apply(&self, connection: &mut Connection) -> Result<Vec<String>, DbError> {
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
            transaction.execute_batch(&migration.up)?;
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
    /// applied, one to reverse is not in this set, or a down migration
    /// failed. The rollback is one transaction, so in every case nothing is
    /// reversed.
    pub fn rollback(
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
        let mut undone = Vec::new();
        for migration in reverse {
            transaction.execute_batch(&migration.down)?;
            transaction.execute("DELETE FROM _migrations WHERE name = ?1", [&migration.name])?;
            undone.push(migration.name.clone());
        }
        transaction.commit()?;
        Ok(undone)
    }
}

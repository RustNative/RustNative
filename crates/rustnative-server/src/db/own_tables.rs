//! The framework's own tables, and the format their rows are in.
//!
//! What the framework keeps in the application's database (`_jobs`,
//! `_migrations`, …) outlives the program that wrote it. `_formats` holds
//! one number for each group of such tables, and [`OwnTables::open`] is the
//! one way in: it makes the tables, or finds that this program can read
//! them, or refuses. It never drops one.
//!
//! `_formats` itself has no format. Its two columns are for good; another
//! shape of it would be another table.

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::DbError;
use super::ident::quoted;
use super::schema::{Column, columns};

/// A group of the framework's own tables that one module writes and reads.
///
/// ```
/// use rustnative_server::db::rusqlite::TransactionBehavior;
/// use rustnative_server::db::{Db, OwnTables};
/// # use rustnative_server::db::DbError;
///
/// const TABLES: OwnTables = OwnTables {
///     name: "stamps",
///     format: 1,
///     create: "CREATE TABLE IF NOT EXISTS _stamps (id INTEGER PRIMARY KEY, at INTEGER NOT NULL)",
///     deleted: Some("every stamp is lost"),
/// };
///
/// # fn main() -> Result<(), DbError> {
/// let db = Db::memory("own-tables", 1)?;
/// let mut connection = db.blocking_writer()?;
/// let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
/// TABLES.open(&transaction)?;
/// transaction.commit()?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct OwnTables {
    /// What `_formats` knows them by, and a refusal calls them.
    pub name: &'static str,
    /// The format this program writes, and the only one it reads. Any
    /// change to what the rows look like is the next number, and so is one
    /// to an index or a constraint: only columns are compared, and `IF NOT
    /// EXISTS` keeps an old index of the same name.
    pub format: i64,
    /// Makes the tables and their indexes, each `IF NOT EXISTS`. A table
    /// that a later format renames or no longer has is not found by the names
    /// in here: its owner looks for it first, or the program starts empty
    /// beside the old rows.
    pub create: &'static str,
    /// What is so once the tables are deleted, which a refusal says with the
    /// advice to do it: "every waiting job is lost". `None` for tables that
    /// must not be deleted while the rest of the database stays: a refusal
    /// then advises only what is safe.
    pub deleted: Option<&'static str>,
}

impl OwnTables {
    /// Makes the tables, or finds them in this program's format.
    ///
    /// Tables of no recorded format are taken for this one if their columns
    /// are exactly the ones this program makes: they are from before
    /// `_formats`, or from a program that ended between two of them. Where
    /// some of them are missing, the others have to be empty: an empty table
    /// in the place of a lost one would be read as if nothing had happened.
    ///
    /// The transaction is one begun `Immediate`, and it is where the owner
    /// does the rest of its opening too: of two programs that start on one
    /// file, the second then finds all of it or nothing. (One begun
    /// `Deferred` fails at once, instead of waiting, while another writes.)
    ///
    /// # Errors
    ///
    /// The tables are in another format, or have other columns, or one is
    /// missing beside rows in another: [`DbError::Refused`], and nothing was
    /// changed. Or SQLite refused.
    pub fn open(&self, transaction: &Transaction<'_>) -> Result<(), DbError> {
        let recorded = self.recorded(transaction)?;
        transaction.execute_batch(self.create)?;
        if !recorded {
            transaction.execute_batch(
                "CREATE TABLE IF NOT EXISTS _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL)",
            )?;
            transaction.execute(
                "INSERT OR REPLACE INTO _formats (name, format) VALUES (?1, ?2)",
                params![self.name, self.format],
            )?;
        }
        Ok(())
    }

    /// Refuses what [`Self::open`] would refuse, and writes nothing: for a
    /// reader, which may find no tables at all.
    ///
    /// # Errors
    ///
    /// As [`Self::open`].
    pub fn check(&self, connection: &Connection) -> Result<(), DbError> {
        self.recorded(connection).map(drop)
    }

    /// Whether `_formats` says that the tables are in this format. It does
    /// not, and they may be opened, where there are none or where they are
    /// this program's in all but the record. What may not be opened is an
    /// error, whatever is recorded.
    fn recorded(&self, connection: &Connection) -> Result<bool, DbError> {
        let format = if columns(connection, "_formats")?.is_empty() {
            None
        } else {
            connection
                .query_row("SELECT format FROM _formats WHERE name = ?1", [self.name], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?
        };
        let (mut present, mut missing) = (Vec::new(), Vec::new());
        let mut same = true;
        let mut rows = false;
        for (table, made) in self.tables()? {
            let found = by_name(columns(connection, &table)?);
            if found.is_empty() {
                missing.push(table);
                continue;
            }
            same &= found == made;
            rows = rows
                || connection.prepare(&format!("SELECT 1 FROM {}", quoted(&table)))?.exists([])?;
            present.push(table);
        }
        let recorded = format == Some(self.format);
        // A number whose tables a person deleted, as they were told to, says
        // nothing about the next ones.
        if present.is_empty() {
            return Ok(recorded);
        }
        let Self { name, format: reads, deleted, .. } = self;
        let (is, way_out) = if !same || (format.is_some() && !recorded) {
            let written = match format {
                // An older program made them, which knows no `_formats`,
                // after the ones the number is of were deleted.
                Some(_) if recorded => {
                    "recorded in a format whose columns they do not have".to_owned()
                }
                Some(format) => format!("in format {format}"),
                None => "in a format from before formats were recorded".to_owned(),
            };
            (
                format!("are {written}, and this program reads {reads}"),
                "run the version of the program that wrote them, or put back a backup from before",
            )
        } else if rows && !missing.is_empty() {
            // An empty one in its place would say that there was nothing in
            // it: that no step of a workflow has run, for one.
            (
                format!("are not all there: {} is missing", missing.join(", ")),
                "put back a backup that has it",
            )
        } else {
            return Ok(recorded);
        };
        let tables = present.join(", ");
        let or = match deleted {
            Some(deleted) => {
                let together = if present.len() > 1 { ", all of them together" } else { "" };
                format!(", or delete {tables}{together}, after which {deleted}")
            }
            None => format!(". Do not delete {tables}"),
        };
        Err(DbError::Refused(format!(
            "the {name} tables of this database {is}: {way_out}{or} (nothing was changed)"
        )))
    }

    /// The tables [`Self::create`] makes, and their columns, as SQLite
    /// describes them.
    fn tables(&self) -> Result<Vec<(String, Vec<Column>)>, DbError> {
        let made = Connection::open_in_memory()?;
        made.execute_batch(self.create)?;
        let names = made
            .prepare(
                "SELECT name FROM sqlite_schema WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        names
            .into_iter()
            .map(|name| {
                let columns = by_name(columns(&made, &name)?);
                Ok((name, columns))
            })
            .collect()
    }
}

/// In one order: a column added in place comes last, and one made with its
/// table does not.
fn by_name(mut columns: Vec<Column>) -> Vec<Column> {
    columns.sort_by(|one, other| one.name.cmp(&other.name));
    columns
}

//! Migrations generated from model changes (`C38`).
//!
//! The model is declared in `schema.toml`; the migrations directory is the
//! history. [`diff`] compares the model with the schema the migrations
//! produce and writes the next migration — up and down — asking about
//! anything that might be a rename rather than a drop and an add. SQLite
//! cannot change a column's type, `NOT NULL`, default, or key in place, so
//! such a change is refused ([`Unalterable`]) for a person to write. The CLI
//! runs it as `rustnative db diff`; [`squash`] folds a history into one
//! migration.
//!
//! ```toml
//! [tables.users]
//! columns = [
//!   { name = "id", type = "INTEGER", primary_key = true },
//!   { name = "email", type = "TEXT", not_null = true },
//! ]
//! ```

#![expect(
    clippy::let_underscore_must_use,
    reason = "every result this module discards is a `write!` into a `String`, which cannot fail"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::DbError;
use super::ident::quoted;
use super::migrate::{Migration, Migrations, checksum, replaced};

/// A column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    /// Its name.
    pub name: String,
    /// Its SQL type.
    #[serde(rename = "type")]
    pub kind: String,
    /// `NOT NULL`.
    #[serde(default)]
    pub not_null: bool,
    /// Part of the primary key.
    #[serde(default)]
    pub primary_key: bool,
    /// Its default, as SQL.
    #[serde(default)]
    pub default: Option<String>,
}

impl Column {
    fn definition(&self) -> String {
        let mut sql = format!("{} {}", quoted(&self.name), self.kind);
        if self.primary_key {
            sql.push_str(" PRIMARY KEY");
        }
        if self.not_null {
            sql.push_str(" NOT NULL");
        }
        if let Some(default) = &self.default {
            // SQLite reports an expression without the parentheses it needs.
            let bare = default.strip_prefix(['+', '-']).unwrap_or(default);
            let literal = default.starts_with(['\'', '"', '('])
                || bare.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
            let (open, close) = if literal { ("", "") } else { ("(", ")") };
            let _ = write!(sql, " DEFAULT {open}{default}{close}");
        }
        sql
    }

    /// What of this column `other` declares differently, each as SQLite
    /// would be told it.
    fn differences(&self, other: &Self) -> Vec<(&'static str, String, String)> {
        let said = |column: &Self| {
            let default = column.default.as_deref().unwrap_or("none").trim();
            let default = default
                .strip_prefix('(')
                .and_then(|rest| rest.strip_suffix(')'))
                .filter(|inner| !inner.contains(['(', ')']))
                .unwrap_or(default);
            // `NOT NULL` says nothing more about the row id.
            let row_id = column.primary_key && column.kind.eq_ignore_ascii_case("INTEGER");
            [
                ("type", column.kind.to_ascii_uppercase()),
                ("not_null", (column.not_null || row_id).to_string()),
                ("default", default.to_owned()),
                ("primary_key", column.primary_key.to_string()),
            ]
        };
        said(self)
            .into_iter()
            .zip(said(other))
            .filter(|(mine, theirs)| mine != theirs)
            .map(|((property, from), (_, to))| (property, from, to))
            .collect()
    }
}

/// A table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Table {
    /// Its columns, in order.
    pub columns: Vec<Column>,
    /// The order of the columns in a primary key of several, where it is
    /// not the order they are declared in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_order: Vec<String>,
}

impl Table {
    /// The primary key's columns, in the key's order.
    fn key(&self) -> Vec<&str> {
        if !self.key_order.is_empty() {
            return self.key_order.iter().map(String::as_str).collect();
        }
        self.columns
            .iter()
            .filter(|column| column.primary_key)
            .map(|column| column.name.as_str())
            .collect()
    }
}

/// Whether two lists of names hold the same ones, in any order.
fn same_names(one: &[&str], other: &[&str]) -> bool {
    let sorted =
        |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
    one.len() == other.len() && sorted(one) == sorted(other)
}

/// Why `schema.toml` is not a schema: where, and what was expected
/// (migration, 2026-12: [`Schema::parse`] returned a `String`; this prints
/// the same text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError(toml::de::Error);

impl std::fmt::Display for SchemaError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for SchemaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// The columns of `table` (its name bound, never written into SQL); none
/// for a table that does not exist.
pub(crate) fn columns(connection: &Connection, table: &str) -> rusqlite::Result<Vec<Column>> {
    connection
        .prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1)")?
        .query_map([table], |row| {
            Ok(Column {
                name: row.get(0)?,
                kind: row.get(1)?,
                not_null: row.get::<_, i64>(2)? != 0,
                default: row.get(3)?,
                primary_key: row.get::<_, i64>(4)? != 0,
            })
        })?
        .collect()
}

/// A schema: tables by name.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Schema {
    /// The tables.
    pub tables: BTreeMap<String, Table>,
}

impl Schema {
    /// Parses `schema.toml`.
    ///
    /// # Errors
    ///
    /// It is not a valid schema, or a `key_order` does not name exactly
    /// the table's `primary_key` columns.
    pub fn parse(text: &str) -> Result<Self, SchemaError> {
        let schema: Self = toml::from_str(text).map_err(SchemaError)?;
        for (name, table) in &schema.tables {
            let declared = Table { key_order: Vec::new(), ..table.clone() };
            if !same_names(&table.key(), &declared.key()) {
                return Err(SchemaError(serde::de::Error::custom(format!(
                    "tables.{name}: key_order does not name the primary_key columns"
                ))));
            }
        }
        Ok(schema)
    }

    /// The schema of a database.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub fn of(connection: &Connection) -> Result<Self, DbError> {
        let mut statement = connection.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND name NOT IN ('_migrations', '_formats') ORDER BY name",
        )?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut tables = BTreeMap::new();
        for name in names {
            let mut table = Table { columns: columns(connection, &name)?, ..Table::default() };
            let key_order = connection
                .prepare("SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk")?
                .query_map([&name], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            if table.key() != key_order {
                table.key_order = key_order;
            }
            tables.insert(name, table);
        }
        Ok(Self { tables })
    }

    /// The schema `migrations` produce.
    ///
    /// # Errors
    ///
    /// A migration fails.
    pub fn from_migrations(migrations: &Migrations) -> Result<Self, DbError> {
        let mut connection = Connection::open_in_memory()?;
        migrations.apply(&mut connection)?;
        Self::of(&connection)
    }
}

/// A column that disappeared while another of the same type appeared in
/// the same table: perhaps a rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PossibleRename {
    /// The table.
    pub table: String,
    /// The column that went.
    pub from: String,
    /// The column that came.
    pub to: String,
}

/// The next migration, and the renames it could not decide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Applies the change.
    pub up: String,
    /// Reverses it.
    pub down: String,
    /// Drop-and-add pairs that might be renames; confirm them and diff
    /// again with them in `renames`.
    pub possible_renames: Vec<PossibleRename>,
}

/// Changes SQLite cannot make to a table in place: to an existing column,
/// or a new column that a table with rows does not take. A generated rebuild
/// of the table would drop what the model does not carry (`UNIQUE`,
/// `REFERENCES`, `CHECK`, indexes), so [`diff`] refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unalterable {
    /// `table.column: property from → to`, each one.
    pub changes: Vec<String>,
    /// Where nothing but new columns is in the way: the drop-and-add pairs
    /// that might be renames, for with those confirmed there may be no new
    /// column. Else empty.
    pub possible_renames: Vec<PossibleRename>,
}

impl std::fmt::Display for Unalterable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "SQLite cannot change these columns in place: {}; write this migration by hand \
             (make the new table, copy the rows, drop the old one, rename), then diff again; \
             nothing was written",
            self.changes.join("; ")
        )
    }
}

impl std::error::Error for Unalterable {}

impl Plan {
    /// Whether there is nothing to do.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.up.is_empty()
    }
}

/// Whether a table that has rows takes `column` as an addition; if not, why.
/// SQLite is asked, for it takes more from an empty table: a development
/// database would accept what the one with data refuses.
fn addable(column: &Column) -> Result<(), String> {
    Connection::open_in_memory()
        .and_then(|connection| {
            connection.execute_batch(&format!(
                "CREATE TABLE a (b); INSERT INTO a VALUES (1); ALTER TABLE a ADD COLUMN {};",
                Column { name: "c".into(), ..column.clone() }.definition()
            ))
        })
        .map_err(|error| error.to_string())
}

fn create(name: &str, table: &Table) -> String {
    let key: Vec<String> = table.key().into_iter().map(quoted).collect();
    let mut parts: Vec<String> = Vec::new();
    for column in &table.columns {
        // A key of several columns is the table's, not any one column's.
        let primary_key = column.primary_key && key.len() == 1;
        parts.push(Column { primary_key, ..column.clone() }.definition());
    }
    if key.len() > 1 {
        parts.push(format!("PRIMARY KEY ({})", key.join(", ")));
    }
    format!("CREATE TABLE {} ({});\n", quoted(name), parts.join(", "))
}

/// The migration from `current` to `desired`. `renames` are confirmed
/// renames (`PossibleRename`s answered yes).
///
/// # Errors
///
/// An existing column's type, `NOT NULL`, default, or key changed; then
/// there is no migration at all, not one without that change (`L9-F24`;
/// migration, 2026-12: this returned the plan and left the change out). Or a
/// new column is one that a table with rows does not take: `NOT NULL` without
/// a default, or a default that is an expression (migration, 2026-12: this
/// wrote it, and it failed on the first database with data).
pub fn diff(
    current: &Schema,
    desired: &Schema,
    renames: &[PossibleRename],
) -> Result<Plan, Unalterable> {
    let (mut up, mut down) = (String::new(), String::new());
    let mut changes = Vec::new();
    let mut refused_additions = 0;
    let mut possible = Vec::new();
    for (name, table) in &desired.tables {
        let Some(existing) = current.tables.get(name) else {
            up.push_str(&create(name, table));
            down.insert_str(0, &format!("DROP TABLE {};\n", quoted(name)));
            continue;
        };
        let has = |columns: &[Column], column: &str| {
            columns.iter().any(|candidate| candidate.name == column)
        };
        let confirmed: Vec<&PossibleRename> =
            renames.iter().filter(|rename| &rename.table == name).collect();
        for column in &table.columns {
            let was = confirmed
                .iter()
                .find(|rename| rename.to == column.name)
                .map_or(&column.name, |rename| &rename.from);
            match existing.columns.iter().find(|candidate| &candidate.name == was) {
                Some(old) => {
                    for (property, from, to) in old.differences(column) {
                        changes.push(format!("{name}.{}: {property} {from} → {to}", column.name));
                    }
                }
                None if column.primary_key => {
                    changes.push(format!("{name}.{}: a new primary_key column", column.name));
                }
                None => {}
            }
        }
        let (was, is) = (existing.key(), table.key());
        if was != is && same_names(&was, &is) {
            let (was, is) = (was.join(", "), is.join(", "));
            changes.push(format!("{name}: primary_key ({was}) → ({is})"));
        }
        let table_name = name;
        let name = quoted(name);
        for rename in &confirmed {
            let (from, to) = (quoted(&rename.from), quoted(&rename.to));
            let _ = writeln!(up, "ALTER TABLE {name} RENAME COLUMN {from} TO {to};");
            down.insert_str(0, &format!("ALTER TABLE {name} RENAME COLUMN {to} TO {from};\n"));
        }
        let added: Vec<&Column> = table
            .columns
            .iter()
            .filter(|column| {
                !has(&existing.columns, &column.name)
                    && !confirmed.iter().any(|rename| rename.to == column.name)
            })
            .collect();
        let removed: Vec<&Column> = existing
            .columns
            .iter()
            .filter(|column| {
                !has(&table.columns, &column.name)
                    && !confirmed.iter().any(|rename| rename.from == column.name)
            })
            .collect();
        for gone in &removed {
            if gone.primary_key {
                changes.push(format!("{table_name}.{}: primary_key column removed", gone.name));
            }
            if let Some(came) = added.iter().find(|came| came.kind.eq_ignore_ascii_case(&gone.kind))
            {
                possible.push(PossibleRename {
                    table: table_name.clone(),
                    from: gone.name.clone(),
                    to: came.name.clone(),
                });
            }
        }
        for column in &added {
            // A key's column is among the changes already.
            if let Some(why) = (!column.primary_key).then(|| addable(column).err()).flatten() {
                refused_additions += 1;
                changes.push(format!(
                    "{table_name}.{}: a new column that a table with rows does not take ({why}); \
                     give it a default that is a constant",
                    column.name
                ));
            }
            let _ = writeln!(up, "ALTER TABLE {name} ADD COLUMN {};", column.definition());
            down.insert_str(
                0,
                &format!("ALTER TABLE {name} DROP COLUMN {};\n", quoted(&column.name)),
            );
        }
        for column in &removed {
            let _ = writeln!(up, "ALTER TABLE {name} DROP COLUMN {};", quoted(&column.name));
            // Its data is gone, so nobody but a person knows what to put there.
            let note = if addable(column).is_err() {
                "-- A table with rows does not take this column back as it was: before you roll \
                 back, give it a default here.\n"
            } else {
                ""
            };
            down.insert_str(
                0,
                &format!("{note}ALTER TABLE {name} ADD COLUMN {};\n", column.definition()),
            );
        }
    }
    for (name, table) in &current.tables {
        if !desired.tables.contains_key(name) {
            let _ = writeln!(up, "DROP TABLE {};", quoted(name));
            down.insert_str(0, &create(name, table));
        }
    }
    if !changes.is_empty() {
        if changes.len() > refused_additions {
            possible.clear();
        }
        return Err(Unalterable { changes, possible_renames: possible });
    }
    Ok(Plan { up, down, possible_renames: possible })
}

/// What `sqlite_schema` holds of the application: its type, name, table,
/// and text (none for the index behind a `UNIQUE`). In an order the
/// statements can be run in: a table before its indexes, and a trigger after
/// the table or view it is on.
type Object = (String, String, String, Option<String>);

fn objects(connection: &Connection) -> rusqlite::Result<Vec<Object>> {
    connection
        .prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_schema \
             WHERE tbl_name NOT IN ('_migrations', '_formats') AND tbl_name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
             AND tbl_name NOT IN \
                 (SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'shadow') \
             ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 WHEN 'view' THEN 2 \
                 ELSE 3 END, rowid",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
        .collect()
}

/// Folds `migrations` into one, named `name`, that creates their result:
/// the whole of it, in the text the migrations gave it (`UNIQUE`,
/// `REFERENCES`, `CHECK`, indexes, views, triggers).
/// It begins with `-- replaces <checksum>` for each migration of that name
/// it stands in for, so a database that applied one of those stays current.
///
/// # Errors
///
/// A migration fails; or they leave something a schema does not hold (rows
/// in a table, an `AUTOINCREMENT` counter that has moved, a
/// `user_version`), or something its own text does not make
/// again. The message names it, and there is no migration without it
/// (migration, 2026-12: it was left out).
pub fn squash(migrations: &Migrations, name: &str) -> Result<Migration, DbError> {
    let refused = |reason: String| DbError::Refused(format!("nothing was squashed: {reason}"));
    let mut connection = Connection::open_in_memory()?;
    migrations.apply(&mut connection)?;
    let made = objects(&connection)?;

    let version = "SELECT (SELECT user_version FROM pragma_user_version), \
                   (SELECT application_id FROM pragma_application_id)";
    let numbers: (i64, i64) =
        connection.query_row(version, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if numbers != (0, 0) {
        return Err(refused("the migrations set user_version or application_id".into()));
    }
    let mut up = String::new();
    if let Some(same) = migrations.0.iter().find(|migration| migration.name == name) {
        let own = checksum(&same.up);
        for one in replaced(&same.up).chain([own.as_str()]) {
            up.extend(["-- replaces ", one, "\n"]);
        }
    }
    let mut down = String::new();
    for (kind, object, _, sql) in &made {
        if kind == "table" {
            let any = format!("SELECT EXISTS (SELECT 1 FROM {})", quoted(object));
            if connection.query_row(&any, [], |row| row.get::<_, bool>(0))? {
                return Err(refused(format!(
                    "the migrations leave rows in {object}, which one that makes the schema would \
                     lose; keep them in the history, or write those rows from the application"
                )));
            }
        }
        let Some(sql) = sql else { continue };
        up.extend([sql.as_str(), ";\n"]);
        // An index goes with its table.
        if kind != "index" {
            down.insert_str(
                0,
                &format!("DROP {} {};\n", kind.to_ascii_uppercase(), quoted(object)),
            );
        }
    }
    // The counter outlives the rows it numbered: ids given once would be
    // given again. The table is there once one has `AUTOINCREMENT`.
    let counts = "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_sequence')";
    if connection.query_row(counts, [], |row| row.get::<_, bool>(0))? {
        let moved = "SELECT max(name) FROM sqlite_sequence WHERE seq > 0";
        if let Some(table) =
            connection.query_row(moved, [], |row| row.get::<_, Option<String>>(0))?
        {
            return Err(refused(format!(
                "the migrations leave the AUTOINCREMENT counter of {table} moved on, and one that \
                 makes the schema would start it over; keep them in the history"
            )));
        }
    }
    // A table may go before one that refers to it.
    if !down.is_empty() {
        down.insert_str(0, "PRAGMA defer_foreign_keys = ON;\n");
    }

    let sorted = |mut objects: Vec<Object>| {
        objects.sort();
        objects
    };
    let again = Connection::open_in_memory()?;
    again.execute_batch(&up)?;
    let (made, again) = (sorted(made), sorted(objects(&again)?));
    if let Some((kind, object, ..)) = made
        .iter()
        .find(|one| !again.contains(one))
        .or_else(|| again.iter().find(|one| !made.contains(one)))
    {
        return Err(refused(format!("the {kind} {object} is not made again by its own text")));
    }
    Ok(Migration { name: name.to_owned(), up, down })
}

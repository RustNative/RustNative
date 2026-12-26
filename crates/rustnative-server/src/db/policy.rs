//! Data-layer authorization (`C39`): row policies declared next to the
//! schema, enforced for every read through them — queries and
//! subscriptions alike — and tested against fixtures.
//!
//! A policy gives, for a principal, the [`Condition`] a row of its table
//! must meet. [`RowPolicies::select`] wraps a query of the table in that
//! condition, so a read cannot forget it; a table with no policy is not
//! readable through them at all. Tables and columns are names, quoted into
//! the SQL as names, and a condition's text is written in the source, so
//! data only ever arrives as a parameter.
//!
//! ```
//! use rustnative_server::db::policy::{Condition, RowPolicies};
//!
//! struct User { id: i64, admin: bool }
//!
//! let policies = RowPolicies::<User>::new().table("notes", |user| {
//!     if user.admin {
//!         Condition::everything()
//!     } else {
//!         Condition::raw_sql("owner = ?", [user.id.into()])
//!     }
//! });
//! let (sql, params) = policies.select(&User { id: 7, admin: false }, "notes", &["id", "title"]).unwrap();
//! assert_eq!(sql, "SELECT notes.id, notes.title FROM notes WHERE (owner = ?)");
//! assert_eq!(params.len(), 1);
//! assert!(policies.select(&User { id: 7, admin: false }, "secrets", &["id"]).is_none());
//! ```
//!
//! A condition cannot be formatted from data:
//!
//! ```compile_fail,E0716
//! use rustnative_server::db::policy::{Condition, RowPolicies};
//!
//! let policies = RowPolicies::<String>::new()
//!     .table("notes", |name| Condition::raw_sql(&format!("owner = '{name}'"), []));
//! ```
//!
//! Migration, 2026-12 (`L9-F17`): a rule returned `(String, Vec<Value>)`
//! and returns a [`Condition`]; `select` took its columns as one SQL string
//! and takes their names.

use std::collections::BTreeMap;

use rusqlite::types::Value;

use super::ident::{column, quoted};

/// What a row must meet to be read.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    sql: &'static str,
    params: Vec<Value>,
}

impl Condition {
    /// The SQL condition `sql`, written in the source, with a `?` for each
    /// of `params`. The text reaches SQLite as it is: anything that varies
    /// with the principal belongs in `params`.
    #[must_use]
    pub fn raw_sql(sql: &'static str, params: impl IntoIterator<Item = Value>) -> Self {
        Self { sql, params: params.into_iter().collect() }
    }

    /// Every row.
    #[must_use]
    pub fn everything() -> Self {
        Self::raw_sql("1 = 1", [])
    }

    /// No row.
    #[must_use]
    pub fn nothing() -> Self {
        Self::raw_sql("1 = 0", [])
    }
}

type Rule<P> = Box<dyn Fn(&P) -> Condition + Send + Sync>;

/// Row policies for principals of type `P`.
pub struct RowPolicies<P> {
    rules: BTreeMap<String, Rule<P>>,
}

impl<P> Default for RowPolicies<P> {
    fn default() -> Self {
        Self { rules: BTreeMap::new() }
    }
}

impl<P> RowPolicies<P> {
    /// No tables readable yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The rule for `table`.
    #[must_use]
    pub fn table(
        mut self,
        table: &str,
        rule: impl Fn(&P) -> Condition + Send + Sync + 'static,
    ) -> Self {
        self.rules.insert(table.to_owned(), Box::new(rule));
        self
    }

    /// `SELECT columns FROM table` limited to the rows `principal` may
    /// read, or `None` for a table with no policy.
    #[must_use]
    pub fn select(
        &self,
        principal: &P,
        table: &str,
        columns: &[&str],
    ) -> Option<(String, Vec<Value>)> {
        let columns: Vec<String> = columns.iter().map(|name| column(table, name)).collect();
        self.read(principal, table, &columns.join(", "))
    }

    /// [`Self::select`] of an SQL `projection` made here.
    fn read(&self, principal: &P, table: &str, projection: &str) -> Option<(String, Vec<Value>)> {
        let Condition { sql, params } = self.rules.get(table)?(principal);
        Some((format!("SELECT {projection} FROM {} WHERE ({sql})", quoted(table)), params))
    }

    /// Whether `principal` may read the row of `table` with `rowid` — the
    /// check a subscription makes before sending a changed row.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub fn may_read(
        &self,
        connection: &rusqlite::Connection,
        principal: &P,
        table: &str,
        rowid: i64,
    ) -> rusqlite::Result<bool> {
        let Some((sql, mut params)) = self.read(principal, table, "1") else { return Ok(false) };
        params.push(Value::Integer(rowid));
        connection
            .prepare(&format!("{sql} AND rowid = ?"))?
            .exists(rusqlite::params_from_iter(params.iter()))
    }

    /// The fixture harness: runs `principal`'s read of `table` against
    /// `connection` (loaded with fixture rows) and returns the rows'
    /// `column` values, for a test to compare with what it should see.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub fn visible(
        &self,
        connection: &rusqlite::Connection,
        principal: &P,
        table: &str,
        column: &str,
    ) -> rusqlite::Result<Vec<Value>> {
        let Some((sql, params)) = self.select(principal, table, &[column]) else {
            return Ok(Vec::new());
        };
        let mut statement = connection.prepare(&format!("{sql} ORDER BY rowid"))?;
        let rows =
            statement.query_map(rusqlite::params_from_iter(params.iter()), |row| row.get(0))?;
        rows.collect()
    }
}

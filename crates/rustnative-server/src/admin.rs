//! The generated administrative surface: list, view, create, edit, and
//! delete for every table of the model (`schema.toml`), served under
//! `/admin` to principals a policy allows.
//!
//! Table and column names come from the model, never from the request, and
//! are quoted into the SQL as names; values are bound parameters; every page
//! is escaping [`Html`] with the request-forgery token in its forms. The
//! framework's own tables (`_jobs`, `_migrations`, …) are not served.
//!
//! Every create, change, and deletion is recorded in `_admin_audit` in the
//! transaction that makes it, so there is no change without its record: when
//! (`at`, Unix seconds), who (`principal`, as JSON), what (`action`,
//! `table_name`, `row_id`), and which columns were written (`columns`, their
//! names; the values, which may be secrets, are not copied). `row_id` is what
//! names the row (below), as the database holds it; a change of the key
//! itself is recorded under both. A row id names a row only while the row is
//! there: SQLite may give it to another after a deletion or a `VACUUM`. What
//! the database does by itself is not recorded: the rows a foreign key's
//! `ON DELETE` or `ON UPDATE` removes or changes in other tables, and what a
//! trigger writes.
//!
//! A `BLOB` is shown as its size and cannot be edited, and saving a form
//! writes only what was changed in it. A form carries a digest of the row it
//! showed (`_shown`), of every column, those left out of the page too: when
//! the row has changed since, or another has its place, saving and deleting
//! are a `409` and write nothing, so no one undoes another's change without
//! seeing it, or changes a row they never saw. The page that says so has a
//! link to the row as it is now, and what was typed, and so has the `404` of a
//! row that is gone. The digest is of this row alone, by its table and its key
//! too, and is keyed as the owners of deferred writes are
//! ([`crate::deferred`]), so that a short code cannot be guessed from it. A
//! change without the digest is a `400` (migration, 2026-12: it was
//! not checked): a script reads the row's form first, and sends the `_shown`
//! it finds there.
//!
//! A row is named by its key, or by its row id where the key is several
//! columns, or none, or a column of no type (whose `1` and `'1'` are two
//! keys). A table with neither, nothing naming one of its rows, is not
//! served. A row whose key is `NULL` or a `BLOB` is listed without a link.
//!
//! A column whose name says that it holds a secret ([`SECRET_NAMES`]) is
//! hidden until [`Admin::showing`] names it, and so is one with a foreign key
//! to it, which holds the same value: it is not written here, and read only
//! for the digest, so no page, no address and no record has its value; the
//! pages say its name, and that it is hidden. A row whose key is such a column
//! is named by its row id, and a table without another name for its rows is not
//! served. [`Admin::hiding`] leaves out other columns no one should read here.
//! A table with a column named as a field of the forms' own (`_shown`, `_csrf`)
//! is not served unless that column is left out.

use std::ops::ControlFlow;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use http::StatusCode;
use rusqlite::types::Value;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use rustnative_core::Route;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::auth::{Policy, Principal};
use crate::config::Secret;
use crate::db::ident::{column, quoted};
use crate::db::schema::{Column, Schema, Table};
use crate::db::{Db, DbError, OwnTables};
use crate::deferred::{AppKey, OwnerKey};
use crate::request::{FromRequest, MountPrefix, Path, Query, RequestContext};
use crate::response::{Html, IntoResponse, Redirect, Response, ServerError, percent_encode};
use crate::security::CsrfToken;
use crate::{ServerApp, get};

/// What the name of a column that holds a secret has in it, as whole words,
/// however they are joined: `password_hash`, `API_TOKEN`, `accessToken` and
/// `api-key` are hidden, and so is `tokens_used`, a number that
/// [`Admin::showing`] brings back; `hashtag` is not. In a table named so
/// (`api_keys`, `recovery_codes`) a column that is called just `key`, `value`
/// or `code` is one too.
pub const SECRET_NAMES: &[&str] = &[
    "password",
    "passwords",
    "passwd",
    "passwds",
    "pwd",
    "pwds",
    "passphrase",
    "passphrases",
    "passcode",
    "passcodes",
    "credential",
    "credentials",
    "secret",
    "secrets",
    "token",
    "tokens",
    "recovery",
    "recoveries",
    "api_key",
    "api_keys",
    "apikey",
    "apikeys",
    "private_key",
    "private_keys",
    "otp",
    "otps",
    "totp",
    "totps",
    "hash",
    "hashes",
];

/// The words of a name, small, each between underscores: `_api_key_` of
/// `apiKey`, `APIKey`, `api-key` and `API_KEY2`.
fn words(name: &str) -> String {
    let letters = name.chars().collect::<Vec<_>>();
    let small = |at: usize| letters.get(at).is_some_and(|letter| letter.is_lowercase());
    let mut words = String::from("_");
    for (at, letter) in letters.iter().enumerate() {
        // A capital after a small letter, or the last of several before one;
        // but the `s` of `OTPs` is no word's.
        let plural = letters.get(at + 1) == Some(&'s') && !small(at + 2);
        let begins =
            letter.is_uppercase() && at > 0 && (small(at - 1) || (small(at + 1) && !plural));
        if (begins || !letter.is_alphabetic()) && !words.ends_with('_') {
            words.push('_');
        }
        if letter.is_alphabetic() {
            words.extend(letter.to_lowercase());
        }
    }
    if !words.ends_with('_') {
        words.push('_');
    }
    words
}

/// Whether `column` of `table` is named as a secret is ([`SECRET_NAMES`]).
fn is_secret(table: &str, column: &str) -> bool {
    let says = |words: &str| SECRET_NAMES.iter().any(|name| words.contains(&format!("_{name}_")));
    let column = words(column);
    says(&column)
        || (["_key_", "_value_", "_code_"].contains(&column.as_str()) && says(&words(table)))
}

/// The admin surface over `db`, described by `schema`.
#[derive(Clone)]
pub struct Admin {
    db: Db,
    schema: Arc<Schema>,
    /// The columns shown though [`is_secret`] says no: table and name.
    shown: Arc<Vec<(String, String)>>,
}

/// A table as it is served.
struct Served<'a> {
    name: &'a str,
    /// The columns that are read and written.
    columns: Vec<&'a Column>,
    /// The names of those that are not, being secrets.
    hidden: Vec<&'a str>,
    /// What names one row, in SQL: its key, or its row id.
    key: String,
}

fn page(title: &str, body: &Html) -> Response {
    Html::trusted("<!doctype html><meta charset=\"utf-8\"><title>")
        .text(title)
        .and_trusted("</title><h1>")
        .text(title)
        .and_trusted("</h1>")
        .html(body)
        .into_response()
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Integer(integer) => integer.to_string(),
        Value::Real(real) => real.to_string(),
        Value::Text(text) => text.clone(),
        Value::Blob(blob) => format!("({} bytes)", blob.len()),
    }
}

fn input_type(column: &Column) -> &'static str {
    let kind = column.kind.to_ascii_uppercase();
    if kind.contains("INT") || kind.contains("REAL") || kind.contains("NUM") {
        "number"
    } else {
        "text"
    }
}

fn parse(column: &Column, raw: &str) -> Value {
    if raw.is_empty() && !column.not_null {
        return Value::Null;
    }
    let kind = column.kind.to_ascii_uppercase();
    if kind.contains("INT") {
        raw.parse().map_or_else(|_| Value::Text(raw.to_owned()), Value::Integer)
    } else if kind.contains("REAL") || kind.contains("FLOA") || kind.contains("DOUB") {
        raw.parse().map_or_else(|_| Value::Text(raw.to_owned()), Value::Real)
    } else {
        Value::Text(raw.to_owned())
    }
}

/// Whether a form shows this column's size instead of its value.
fn is_blob(column: &Column, value: &Value) -> bool {
    matches!(value, Value::Blob(_)) || column.kind.to_ascii_uppercase().contains("BLOB")
}

/// Whether `raw` is what the form showed for `value`: a browser sends a
/// one-line field without the line ends the value has.
fn unchanged(value: &Value, raw: &str) -> bool {
    let one_line = |text: &str| text.replace(['\r', '\n'], "");
    one_line(raw) == one_line(&text(value))
}

/// The form field that carries [`fingerprint`] of what the form showed.
const SHOWN: &str = "_shown";

/// The fields of a form that are no column's.
const OURS: [&str; 2] = ["_csrf", SHOWN];

/// A digest of the row `id` of `table` with these values, which differs when
/// one of them does; under a key, for a secret can be among them.
fn fingerprint(key: &Secret<[u8; 32]>, table: &str, id: &str, values: &[Value]) -> String {
    // A key of any length will do.
    let Ok(mut hash) = Hmac::<Sha256>::new_from_slice(key.expose()) else { return String::new() };
    hash.update(b"rustnative admin row");
    let name = [table, id].map(|name| Value::Text(name.to_owned()));
    for value in name.iter().chain(values) {
        let (kind, bytes): (u8, Vec<u8>) = match value {
            Value::Null => (0, Vec::new()),
            Value::Integer(integer) => (1, integer.to_le_bytes().to_vec()),
            Value::Real(real) => (2, real.to_le_bytes().to_vec()),
            Value::Text(text) => (3, text.as_bytes().to_vec()),
            Value::Blob(blob) => (4, blob.clone()),
        };
        hash.update(&[kind]);
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    URL_SAFE_NO_PAD.encode(hash.finalize().into_bytes())
}

/// Whether text compared to this column is first converted to what the
/// column holds, by its affinity: without, `'1'` in an address never finds
/// the key `1`. `ANY` is a type of its own in a `STRICT` table only; the row
/// id does in both.
fn converts(column: &Column) -> bool {
    let kind = column.kind.to_ascii_uppercase();
    ["INT", "CHAR", "CLOB", "TEXT"].iter().any(|one| kind.contains(one))
        || !(kind.is_empty() || kind == "ANY" || kind.contains("BLOB"))
}

/// The path segment that names the row `id`: itself, or `~` and its base64
/// where a path cannot carry it (`a/b`) or it means something else (`new`).
fn segment(id: &str) -> String {
    let plain = Route::parse("/:id").ok().and_then(|route| route.build(&[("id", id)]));
    match plain {
        Some(path) if !id.is_empty() && id != "new" && !id.starts_with('~') => {
            path.strip_prefix('/').unwrap_or(&path).to_owned()
        }
        _ => format!("~{}", URL_SAFE_NO_PAD.encode(id)),
    }
}

/// The row [`segment`] named.
fn row_id(segment: String) -> Result<String, ServerError> {
    let Some(encoded) = segment.strip_prefix('~') else { return Ok(segment) };
    let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| ServerError::not_found())?;
    String::from_utf8(bytes).map_err(|_| ServerError::not_found())
}

/// How many rows a listing shows at once.
const PAGE: u32 = 200;

/// `?page=`, from 0.
#[derive(Deserialize)]
struct Paging {
    #[serde(default)]
    page: u32,
}

/// The key of the digests in the forms, which every instance has that shares
/// the sessions' key, the tokens', or `ServerApp::owner_key`.
struct DigestKey(Secret<[u8; 32]>);

impl FromRequest for DigestKey {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        let own = request.value::<OwnerKey>().map(|key| &key.0);
        let key = own.or_else(|| request.value::<AppKey>().map(|key| &key.0));
        Ok(Self(key.cloned().ok_or_else(|| ServerError::internal("no key for a form's digest"))?))
    }
}

/// Who is asking, and where the application is mounted.
struct Visit {
    prefix: String,
    /// The principal, as JSON.
    who: String,
    key: Secret<[u8; 32]>,
}

impl Visit {
    fn new<P: Serialize>(
        prefix: MountPrefix,
        key: DigestKey,
        who: &P,
    ) -> Result<Self, ServerError> {
        let who = serde_json::to_string(who)
            .map_err(|error| ServerError::internal(format!("the principal: {error}")))?;
        Ok(Self { prefix: prefix.0, who, key: key.0 })
    }

    /// The address of `table`, or of `row` in it.
    fn address(&self, table: &str, row: Option<&str>) -> String {
        let table = percent_encode(table);
        let row = row.map_or_else(String::new, |row| format!("/{}", segment(row)));
        format!("{}/admin/{table}{row}", self.prefix)
    }
}

/// A write to one row.
struct Change<'a> {
    action: &'static str,
    table: &'a str,
    /// The row's key before the change; none for a new row.
    before: Option<String>,
    columns: Vec<&'a str>,
    /// It returns the key of each row it writes.
    sql: String,
    values: Vec<Value>,
}

/// What a refused write tells the administrator: which kind of rule it
/// broke. SQLite's own text is logged (`STANDARDS.md` SEC-18).
fn refused(error: &rusqlite::Error) -> ServerError {
    rustnative_core::log::error(&format!("rustnative-server: admin: {error}"));
    ServerError::bad_request(
        if error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
            "The database refused this change: a value is missing, already used, or refers to a row that does not exist"
        } else {
            "The database refused this change"
        },
    )
}

fn failed(error: rusqlite::Error) -> ServerError {
    DbError::from(error).into()
}

const AUDIT: OwnTables = OwnTables {
    name: "admin-audit",
    format: 1,
    create: "CREATE TABLE IF NOT EXISTS _admin_audit (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, \
             principal TEXT NOT NULL, action TEXT NOT NULL, table_name TEXT NOT NULL, \
             row_id TEXT NOT NULL, columns TEXT NOT NULL)",
    deleted: Some("nothing says who changed what until then"),
};

/// Carries out `change` and records it, or does neither.
fn write(
    transaction: Transaction<'_>,
    visit: &Visit,
    change: &Change<'_>,
) -> Result<Response, ServerError> {
    let written = transaction
        .prepare(&change.sql)
        .and_then(|mut statement| {
            statement
                .query_map(rusqlite::params_from_iter(&change.values), |row| {
                    Ok(text(&row.get::<_, Value>(0)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|error| refused(&error))?;
    let Some(after) = written.first() else { return Err(ServerError::not_found()) };
    AUDIT.open(&transaction)?;
    let columns = change.columns.join(", ");
    for row in change.before.iter().filter(|before| *before != after).chain([after]) {
        transaction
            .execute(
                "INSERT INTO _admin_audit (at, principal, action, table_name, row_id, columns) \
                 VALUES (strftime('%s','now'), ?1, ?2, ?3, ?4, ?5)",
                [visit.who.as_str(), change.action, change.table, row, &columns],
            )
            .map_err(failed)?;
    }
    transaction.commit().map_err(|error| refused(&error))?;
    Ok(Redirect::see_other(visit.address(change.table, None)).into_response())
}

impl Admin {
    /// The surface over `db` and its model.
    #[must_use]
    pub fn new(db: Db, mut schema: Schema) -> Self {
        schema.tables.retain(|name, _| !name.starts_with('_'));
        Self { db, schema: Arc::new(schema), shown: Arc::default() }
    }

    /// Shows `column` of `table`, and lets it be changed, though its name is
    /// a secret's ([`SECRET_NAMES`]): a `hash` that is a file's checksum. A
    /// name the model does not have shows nothing.
    #[must_use]
    pub fn showing(mut self, table: &str, column: &str) -> Self {
        Arc::make_mut(&mut self.shown).push((table.to_owned(), column.to_owned()));
        self
    }

    /// Leaves the columns with these names out, of every table, besides those
    /// whose names say that they are secrets. Neither the listing nor a form
    /// shows them or says their names, and none sets them. A key's columns
    /// stay, for they name the row.
    #[must_use]
    pub fn hiding(mut self, columns: &[&str]) -> Self {
        for table in Arc::make_mut(&mut self.schema).tables.values_mut() {
            table.columns.retain(|column| {
                column.primary_key
                    || !columns.iter().any(|name| column.name.eq_ignore_ascii_case(name))
            });
        }
        self
    }

    /// Runs `work`, which reads, on the database's own threads, not the one
    /// answering requests.
    async fn run(
        self,
        work: impl FnOnce(&Self, &mut Connection) -> Result<Response, ServerError> + Send + 'static,
    ) -> Result<Response, ServerError> {
        let db = self.db.clone();
        db.run(move |connection| Ok(work(&self, connection))).await?
    }

    /// [`Self::run`], with the connection that writes, in its turn.
    async fn write(
        self,
        work: impl FnOnce(&Self, &mut Connection) -> Result<Response, ServerError> + Send + 'static,
    ) -> Result<Response, ServerError> {
        let db = self.db.clone();
        db.write(move |connection| Ok(work(&self, connection))).await?
    }

    /// The columns of `table` with a foreign key to one that is a secret, by
    /// way of others too: they hold its value.
    fn referring(&self, connection: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
        connection
            .prepare(
                // A foreign key that names no columns is to the table's key.
                // One may write the names in other letters than their tables
                // do, whose words are then others (`accesstoken`); what it
                // names is not there at times, and then its own word counts.
                "WITH RECURSIVE refers (own, seq, of, col) AS ( \
                     SELECT \"from\", seq, \"table\", \"to\" FROM pragma_foreign_key_list(?1) \
                     UNION \
                     SELECT own, one.seq, one.\"table\", one.\"to\" \
                     FROM refers JOIN pragma_foreign_key_list(refers.of) AS one \
                     WHERE one.\"from\" = coalesce(refers.col, (SELECT name \
                         FROM pragma_table_info(refers.of) WHERE pk = refers.seq + 1)) \
                         COLLATE NOCASE) \
                 SELECT own, \
                     coalesce((SELECT name FROM sqlite_schema \
                         WHERE type = 'table' AND name = of COLLATE NOCASE), of), \
                     coalesce((SELECT name FROM pragma_table_info(of) WHERE CASE \
                         WHEN col IS NULL THEN pk = seq + 1 \
                         ELSE name = col COLLATE NOCASE END), col) \
                 FROM refers",
            )?
            .query_map([table], |row| {
                let to: Option<String> = row.get(2)?;
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, to))
            })?
            .filter_map(|one| match one {
                Ok((own, of, Some(to))) => self.is_hidden(&of, &to).then_some(Ok(own)),
                Ok((.., None)) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    /// Whether the application shows `column` of `table` whatever its name.
    fn is_shown(&self, table: &str, column: &str) -> bool {
        self.shown
            .iter()
            .any(|(of, shown)| table.eq_ignore_ascii_case(of) && column.eq_ignore_ascii_case(shown))
    }

    fn is_hidden(&self, table: &str, column: &str) -> bool {
        is_secret(table, column) && !self.is_shown(table, column)
    }

    fn table(&self, connection: &Connection, name: &str) -> Result<Served<'_>, ServerError> {
        let (name, table) =
            self.schema.tables.get_key_value(name).ok_or_else(ServerError::not_found)?;
        let referring = self.referring(connection, name).map_err(failed)?;
        let is_hidden = |column: &Column| {
            let refers = referring.iter().any(|own| own.eq_ignore_ascii_case(&column.name));
            self.is_hidden(name, &column.name) || (refers && !self.is_shown(name, &column.name))
        };
        // Saved, the column would get the field's value.
        if table.columns.iter().any(|column| OURS.contains(&column.name.as_str())) {
            return Err(ServerError::bad_request(
                "A column of this table has the name of a field that the forms here use, so it cannot be administered here unless that column is hidden",
            ));
        }
        let key = Self::key(table).filter(|key| !is_hidden(key));
        if key.is_none() {
            // Then `rowid` must be the row id, not a column, or nothing; and
            // not a key that is hidden, which an `INTEGER` one is.
            let hidden = |one: &Column| {
                one.primary_key && one.kind.eq_ignore_ascii_case("INTEGER") && is_hidden(one)
            };
            let taken = connection
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM pragma_table_list \
                                    WHERE schema = 'main' AND name = ?1 AND wr) \
                         OR EXISTS (SELECT 1 FROM pragma_table_info(?1) \
                                    WHERE name = 'rowid' COLLATE NOCASE)",
                    [name],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(failed)?;
            if taken || Self::key(table).is_some_and(hidden) {
                return Err(ServerError::bad_request(
                    "Nothing names one row of this table, so it cannot be administered here",
                ));
            }
        }
        Ok(Served {
            name,
            columns: table.columns.iter().filter(|one| !is_hidden(one)).collect(),
            hidden: table
                .columns
                .iter()
                .filter(|one| is_hidden(one))
                .map(|one| one.name.as_str())
                .collect(),
            key: column(name, key.map_or("rowid", |key| key.name.as_str())),
        })
    }

    /// The one column that names a row, if there is one: not one of several
    /// (alone it could name many rows), nor one [`converts`] is false for.
    fn key(table: &Table) -> Option<&Column> {
        let mut keys = table.columns.iter().filter(|column| column.primary_key);
        match (keys.next(), keys.next()) {
            (Some(only), None) if converts(only) => Some(only),
            _ => None,
        }
    }

    /// The key of the row `id` as the database holds it, the values that are
    /// served, and the digest of all it has.
    fn row(
        connection: &Connection,
        visit: &Visit,
        table: &Served<'_>,
        id: &str,
    ) -> Result<(String, Vec<Value>, String), ServerError> {
        let Served { name, key, .. } = table;
        let columns = table.columns.iter().map(|one| column(name, &one.name));
        let selected = std::iter::once(key.clone()).chain(columns).collect::<Vec<_>>().join(", ");
        connection
            .query_row(
                &format!("SELECT {selected}, {0}.* FROM {0} WHERE {key} = ?1", quoted(name)),
                [id],
                |row| {
                    let served = table.columns.len();
                    let mut values = (1..row.as_ref().column_count())
                        .map(|index| row.get(index))
                        .collect::<Result<Vec<Value>, _>>()?;
                    let all = values.split_off(served);
                    let id = text(&row.get(0)?);
                    let digest = fingerprint(&visit.key, name, &id, &all);
                    Ok((id, values, digest))
                },
            )
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => ServerError::not_found(),
                error => failed(error),
            })
    }

    fn index(&self, prefix: &str) -> Response {
        let mut body = Html::trusted("<ul>");
        for name in self.schema.tables.keys() {
            body = body
                .and_trusted("<li><a href=\"")
                .text(&format!("{prefix}/admin/{}", percent_encode(name)))
                .and_trusted("\">")
                .text(name)
                .and_trusted("</a></li>");
        }
        page("Administration", &body.and_trusted("</ul>"))
    }

    fn list(
        &self,
        connection: &Connection,
        visit: &Visit,
        name: &str,
        number: u32,
    ) -> Result<Response, ServerError> {
        let Served { name, columns, hidden, key } = self.table(connection, name)?;
        let columns = columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>();
        let selected = std::iter::once(key.clone())
            .chain(columns.iter().map(|one| column(name, one)))
            .collect::<Vec<_>>()
            .join(", ");
        // One row more than the page, to know whether another follows.
        // ponytail: OFFSET reads the rows it skips; page by key if an
        // administrator ever needs the far end of a large table.
        let mut rows = connection
            .prepare(&format!(
                "SELECT {selected} FROM {} ORDER BY {key} LIMIT ?1 OFFSET ?2",
                quoted(name)
            ))
            .and_then(|mut statement| {
                statement
                    .query_map([i64::from(PAGE) + 1, i64::from(number) * i64::from(PAGE)], |row| {
                        (0..=columns.len())
                            .map(|index| row.get::<_, Value>(index))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(failed)?;
        let more = rows.len() > PAGE as usize;
        rows.truncate(PAGE as usize);
        let here = visit.address(name, None);
        let mut body =
            Html::trusted("<p><a href=\"").text(&here).and_trusted("/new\">New</a></p><table><tr>");
        for column in &columns {
            body = body.and_trusted("<th>").text(column).and_trusted("</th>");
        }
        for column in &hidden {
            body = body.and_trusted("<th>").text(column).and_trusted(" (hidden)</th>");
        }
        body = body.and_trusted("</tr>");
        for row in rows {
            // Nothing in an address equals `NULL`, or says a `BLOB`.
            let mut id =
                Some(&row[0]).filter(|key| !matches!(key, Value::Null | Value::Blob(_))).map(text);
            body = body.and_trusted("<tr>");
            for value in row.iter().skip(1) {
                body = if let Some(id) = id.take() {
                    body.and_trusted("<td><a href=\"")
                        .text(&visit.address(name, Some(&id)))
                        .and_trusted("\">")
                        .text(&text(value))
                        .and_trusted("</a></td>")
                } else {
                    body.and_trusted("<td>").text(&text(value)).and_trusted("</td>")
                };
            }
            body = body.and_trusted("</tr>");
        }
        body = body.and_trusted("</table>");
        let link = |body: Html, number: u32, label: &'static str| {
            body.and_trusted("<a href=\"")
                .text(&format!("{here}?page={number}"))
                .and_trusted("\">")
                .text(label)
                .and_trusted("</a> ")
        };
        if number > 0 {
            body = link(body, number - 1, "Previous");
        }
        if let Some(next) = number.checked_add(1).filter(|_| more) {
            body = link(body, next, "Next");
        }
        Ok(page(name, &body))
    }

    fn form(
        &self,
        connection: &Connection,
        visit: &Visit,
        name: &str,
        id: Option<&str>,
        csrf: &str,
    ) -> Result<Response, ServerError> {
        let table = self.table(connection, name)?;
        let name = table.name;
        let (values, digest) = match id {
            Some(id) => {
                let (_, values, digest) = Self::row(connection, visit, &table, id)?;
                (values, digest)
            }
            None => (vec![Value::Null; table.columns.len()], String::new()),
        };
        let shown = |body: Html| {
            body.and_trusted("<input type=\"hidden\" name=\"")
                .text(SHOWN)
                .and_trusted("\" value=\"")
                .text(&digest)
                .and_trusted("\">")
        };
        let mut body =
            Html::trusted("<form method=\"post\"><input type=\"hidden\" name=\"_csrf\" value=\"")
                .text(csrf)
                .and_trusted("\">");
        if id.is_some() {
            body = shown(body);
        }
        for (column, value) in table.columns.iter().zip(&values) {
            if column.primary_key && column.kind.eq_ignore_ascii_case("INTEGER") {
                continue;
            }
            if is_blob(column, value) {
                body = body.and_trusted("<p>").text(&column.name).and_trusted(" ");
                body = body.text(&text(value)).and_trusted("</p>");
                continue;
            }
            // A number field would show text as nothing, and send that.
            let kind = if matches!(value, Value::Text(_)) { "text" } else { input_type(column) };
            body = body
                .and_trusted("<p><label>")
                .text(&column.name)
                .and_trusted(" <input name=\"")
                .text(&column.name)
                .and_trusted("\" type=\"")
                .text(kind)
                .and_trusted("\" value=\"")
                .text(&text(value))
                .and_trusted(if column.not_null {
                    "\" required></label></p>"
                } else {
                    "\"></label></p>"
                });
        }
        for column in &table.hidden {
            body = body.and_trusted("<p>").text(column).and_trusted(" (hidden)</p>");
        }
        body = body.and_trusted("<button>Save</button></form>");
        if let Some(id) = id {
            body = body
                .and_trusted("<form method=\"post\" action=\"")
                .text(&visit.address(name, Some(id)))
                .and_trusted("/delete\"><input type=\"hidden\" name=\"_csrf\" value=\"")
                .text(csrf)
                .and_trusted("\">");
            body = shown(body).and_trusted("<button>Delete</button></form>");
        }
        Ok(page(name, &body))
    }

    /// The key and the values of the row `id`, if it is still the one whose
    /// form `fields` were sent from; otherwise the page that says so, with
    /// what was typed. Asked in the transaction that writes, so nothing
    /// changes the row between the two.
    fn seen(
        connection: &Connection,
        visit: &Visit,
        table: &Served<'_>,
        id: &str,
        fields: &[(String, String)],
    ) -> Result<ControlFlow<Response, (String, Vec<Value>)>, ServerError> {
        let found = match Self::row(connection, visit, table, id) {
            Ok(found) => Some(found),
            Err(error) if error.status() == StatusCode::NOT_FOUND => None,
            Err(error) => return Err(error),
        };
        let mut shown = fields.iter().filter(|(field, _)| field == SHOWN).peekable();
        let differs =
            |seen: &str, digest: &str| !crate::constant_time_eq(seen.as_bytes(), digest.as_bytes());
        let (status, title, why, now) = match found {
            None => (
                StatusCode::NOT_FOUND,
                "This row is gone",
                "This row is no longer there, so nothing was changed.",
                None,
            ),
            Some((_, values, _)) if shown.peek().is_none() => (
                StatusCode::BAD_REQUEST,
                "Nothing was changed",
                "This form does not say which row it showed, so nothing was changed.",
                Some(values),
            ),
            Some((_, values, digest)) if shown.any(|(_, seen)| differs(seen, &digest)) => (
                StatusCode::CONFLICT,
                "This row has changed",
                "This row has changed since you opened it, or another row has its place now, \
                 so nothing was changed.",
                Some(values),
            ),
            Some((key, values, _)) => return Ok(ControlFlow::Continue((key, values))),
        };
        let body = Html::trusted("<p>").text(why).and_trusted("</p><p><a href=\"");
        let mut body = if now.is_some() {
            body.text(&visit.address(table.name, Some(id)))
                .and_trusted("\">Open the row as it is now</a></p>")
        } else {
            body.text(&visit.address(table.name, None)).and_trusted("\">Open the table</a></p>")
        };
        let mut first = true;
        for (index, column) in table.columns.iter().enumerate() {
            let Some((_, typed)) = fields.iter().find(|(field, _)| *field == column.name) else {
                continue;
            };
            let value = now.as_ref().and_then(|values| values.get(index));
            if value.is_some_and(|value| unchanged(value, typed)) {
                continue;
            }
            if std::mem::take(&mut first) {
                body = body.and_trusted(if now.is_some() {
                    "<p>What you sent, where it differs from what the row holds now:</p>"
                } else {
                    "<p>What you sent:</p>"
                });
            }
            body = body
                .and_trusted("<p>")
                .text(&column.name)
                .and_trusted("</p><pre>")
                .text(typed)
                .and_trusted("</pre>");
        }
        let mut answer = page(title, &body);
        *answer.status_mut() = status;
        Ok(ControlFlow::Break(answer))
    }

    fn save(
        &self,
        connection: &mut Connection,
        visit: &Visit,
        name: &str,
        id: Option<&str>,
        fields: &[(String, String)],
    ) -> Result<Response, ServerError> {
        let table = self.table(connection, name)?;
        let Served { name, ref key, .. } = table;
        // The write lock before the read: what is compared is what is there.
        let transaction =
            connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(failed)?;
        let (before, shown) = match id {
            Some(id) => match Self::seen(&transaction, visit, &table, id, fields)? {
                ControlFlow::Continue((key, values)) => (Some(key), values),
                ControlFlow::Break(refused) => return Ok(refused),
            },
            None => (None, vec![Value::Null; table.columns.len()]),
        };
        let mut named = false;
        let mut columns = Vec::new();
        let mut values = Vec::new();
        for (column, value) in table.columns.iter().zip(&shown) {
            let Some((_, raw)) = fields.iter().find(|(field, _)| *field == column.name) else {
                continue;
            };
            named = true;
            if is_blob(column, value) || (before.is_some() && unchanged(value, raw)) {
                continue;
            }
            columns.push(column.name.as_str());
            values.push(parse(column, raw));
        }
        if !named {
            return Err(ServerError::bad_request("The form names no column of this table"));
        }
        if columns.is_empty() {
            return Ok(Redirect::see_other(visit.address(name, None)).into_response());
        }
        let targets = columns.iter().map(|one| quoted(one)).collect::<Vec<_>>();
        let sql = if let Some(id) = id {
            let assignments = targets
                .iter()
                .enumerate()
                .map(|(index, column)| format!("{column} = ?{}", index + 1))
                .collect::<Vec<_>>();
            values.push(Value::Text(id.to_owned()));
            format!(
                "UPDATE {} SET {} WHERE {key} = ?{} RETURNING {key}",
                quoted(name),
                assignments.join(", "),
                values.len()
            )
        } else {
            let placeholders =
                (1..=targets.len()).map(|index| format!("?{index}")).collect::<Vec<_>>();
            format!(
                "INSERT INTO {} ({}) VALUES ({}) RETURNING {key}",
                quoted(name),
                targets.join(", "),
                placeholders.join(", ")
            )
        };
        let action = if id.is_some() { "update" } else { "create" };
        write(transaction, visit, &Change { action, table: name, before, columns, sql, values })
    }

    fn delete(
        &self,
        connection: &mut Connection,
        visit: &Visit,
        name: &str,
        id: &str,
        fields: &[(String, String)],
    ) -> Result<Response, ServerError> {
        let table = self.table(connection, name)?;
        let Served { name, ref key, .. } = table;
        let transaction =
            connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(failed)?;
        if let ControlFlow::Break(refused) = Self::seen(&transaction, visit, &table, id, fields)? {
            return Ok(refused);
        }
        write(
            transaction,
            visit,
            &Change {
                action: "delete",
                table: name,
                before: None,
                columns: Vec::new(),
                sql: format!("DELETE FROM {} WHERE {key} = ?1 RETURNING {key}", quoted(name)),
                values: vec![Value::Text(id.to_owned())],
            },
        )
    }
}

/// The form's fields, in order.
struct Fields(Vec<(String, String)>);

impl FromRequest for Fields {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        let text = std::str::from_utf8(request.body())
            .map_err(|_| ServerError::bad_request("The form is not UTF-8"))?;
        Ok(Self(
            crate::request::form_pairs(text)?
                .into_iter()
                .filter(|(key, _)| key != "_csrf")
                .collect(),
        ))
    }
}

impl ServerApp {
    /// Serves `admin` under `/admin` to principals `Pol` allows. `P` is
    /// serialized into the audit record of what each one changes (migration,
    /// 2026-12: this asks for `P: Serialize`, as `Authentication<P>` does).
    #[must_use]
    pub fn admin<P, Pol>(self, admin: Admin) -> Self
    where
        P: Serialize + Clone + Send + Sync + 'static,
        Pol: Policy<P>,
    {
        let (index, listing, creating, editing, deleting) =
            (admin.clone(), admin.clone(), admin.clone(), admin.clone(), admin);
        self.route(
            "/admin",
            get(move |prefix: MountPrefix| {
                let admin = index.clone();
                async move { admin.index(&prefix.0) }
            })
            .authorized::<P, Pol>(),
        )
        .route(
            "/admin/:table",
            get(
                move |Path(table): Path<String>,
                      Query(paging): Query<Paging>,
                      prefix: MountPrefix,
                      key: DigestKey,
                      Principal(who): Principal<P>| {
                    let admin = listing.clone();
                    async move {
                        let visit = Visit::new(prefix, key, &who)?;
                        admin
                            .run(move |admin, connection| {
                                admin.list(connection, &visit, &table, paging.page)
                            })
                            .await
                    }
                },
            )
            .authorized::<P, Pol>(),
        )
        .route(
            "/admin/:table/new",
            get({
                let creating = creating.clone();
                move |Path(table): Path<String>,
                      token: CsrfToken,
                      prefix: MountPrefix,
                      key: DigestKey,
                      Principal(who): Principal<P>| {
                    let admin = creating.clone();
                    async move {
                        let visit = Visit::new(prefix, key, &who)?;
                        admin
                            .run(move |admin, connection| {
                                admin.form(connection, &visit, &table, None, &token.0)
                            })
                            .await
                    }
                }
            })
            .post(
                move |Path(table): Path<String>,
                      Fields(fields): Fields,
                      prefix: MountPrefix,
                      key: DigestKey,
                      Principal(who): Principal<P>| {
                    let admin = creating.clone();
                    async move {
                        let visit = Visit::new(prefix, key, &who)?;
                        admin
                            .write(move |admin, connection| {
                                admin.save(connection, &visit, &table, None, &fields)
                            })
                            .await
                    }
                },
            )
            .authorized::<P, Pol>(),
        )
        .route(
            "/admin/:table/:id",
            get({
                let editing = editing.clone();
                move |Path((table, id)): Path<(String, String)>,
                      token: CsrfToken,
                      prefix: MountPrefix,
                      key: DigestKey,
                      Principal(who): Principal<P>| {
                    let admin = editing.clone();
                    async move {
                        let id = row_id(id)?;
                        let visit = Visit::new(prefix, key, &who)?;
                        admin
                            .run(move |admin, connection| {
                                admin.form(connection, &visit, &table, Some(&id), &token.0)
                            })
                            .await
                    }
                }
            })
            .post(
                move |Path((table, id)): Path<(String, String)>,
                      Fields(fields): Fields,
                      prefix: MountPrefix,
                      key: DigestKey,
                      Principal(who): Principal<P>| {
                    let admin = editing.clone();
                    async move {
                        let id = row_id(id)?;
                        let visit = Visit::new(prefix, key, &who)?;
                        admin
                            .write(move |admin, connection| {
                                admin.save(connection, &visit, &table, Some(&id), &fields)
                            })
                            .await
                    }
                },
            )
            .authorized::<P, Pol>(),
        )
        .route(
            "/admin/:table/:id/delete",
            crate::post(
                move |Path((table, id)): Path<(String, String)>,
                      Fields(fields): Fields,
                      prefix: MountPrefix,
                      key: DigestKey,
                      Principal(who): Principal<P>| {
                    let admin = deleting.clone();
                    async move {
                        let id = row_id(id)?;
                        let visit = Visit::new(prefix, key, &who)?;
                        admin
                            .write(move |admin, connection| {
                                admin.delete(connection, &visit, &table, &id, &fields)
                            })
                            .await
                    }
                },
            )
            .authorized::<P, Pol>(),
        )
    }
}

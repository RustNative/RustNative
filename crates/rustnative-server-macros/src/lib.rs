//! `query!`: SQL checked against the schema at compile time (`PLAN.md`
//! Milestone 49).
//!
//! At expansion the macro applies the crate's `migrations/*.up.sql` to an
//! in-memory SQLite database and prepares the statement there. A misspelt
//! table or column, a syntax error, or the wrong number of parameters is a
//! compile error with SQLite's own message; the row type is inferred from
//! the result columns.
//!
//! A column is an `Option` unless it can be shown never to be `NULL`: it
//! comes straight from a `NOT NULL` column, and nothing in the statement (an
//! outer join, an aggregate over no rows, a scalar subquery, a view, a
//! compound `SELECT`) could put a `NULL` in its place. An expression with no
//! declared type is a `rusqlite` `Value`.
//!
//! A macro cannot watch a directory, so a crate that uses `query!` has a
//! `build.rs` that does; without one, a migration added later would not be
//! seen, and `query!` refuses to expand:
//!
//! ```ignore
//! fn main() {
//!     println!("cargo:rerun-if-changed=migrations");
//! }
//! ```
//!
//! Migration, 2026-12 (`L9-F24`, `L9-F57`): add that `build.rs`; a column
//! that an outer join or an aggregate can leave `NULL` is now an `Option`;
//! a column named as a Rust keyword is the raw identifier (`row.r#type`),
//! or, for `self`, `super`, and `crate`, has a `_` after it.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::HashSet;
use std::path::PathBuf;

use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, Ident, LitStr, Token};

struct Input {
    sql: LitStr,
    params: Vec<Expr>,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let sql: LitStr = input.parse()?;
        let params = if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
            Punctuated::<Expr, Token![,]>::parse_terminated(input)?.into_iter().collect()
        } else {
            Vec::new()
        };
        Ok(Self { sql, params })
    }
}

/// A query checked against the crate's migrations; see the crate docs.
///
/// ```ignore
/// let users = query!("SELECT id, name FROM users WHERE id = ?", id).fetch_all(&connection)?;
/// println!("{}", users[0].name);
/// ```
#[proc_macro]
pub fn query(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as Input);
    match expand(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn migrations() -> Result<Vec<PathBuf>, String> {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").map_err(|e| e.to_string())?);
    // `OUT_DIR` is set for a crate with a build script.
    watched(
        std::env::var_os("OUT_DIR").is_some(),
        std::fs::read_to_string(root.join("build.rs")).ok().as_deref(),
    )?;
    let directory = root.join("migrations");
    let failed = |error: std::io::Error| format!("{}: {error}", directory.display());
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&directory).map_err(failed)? {
        let name = entry.map_err(failed)?.file_name();
        names.extend(name.to_str().and_then(|n| n.strip_suffix(".up.sql")).map(str::to_owned));
    }
    // By name without the suffix, as `Migrations::from_dir` orders them:
    // the file names sort differently (`0001_a.up.sql`, `0001_a-b.up.sql`).
    names.sort();
    Ok(names.iter().map(|name| directory.join(format!("{name}.up.sql"))).collect())
}

/// Whether cargo rebuilds this crate when a migration is added: its build
/// script watches `migrations`, or names nothing, and so watches the package.
fn watched(has_build_script: bool, text: Option<&str>) -> Result<(), String> {
    // What it prints, not what a comment says of it. Text that is no Rust
    // does not build either.
    let literals = text.and_then(|text| text.parse().ok()).map_or_else(Vec::new, literals);
    let says = |what: &str| literals.iter().any(|literal| literal.contains(what));
    let names_others = says("rerun-if-") && !says("migrations");
    if has_build_script && !names_others {
        return Ok(());
    }
    Err("this crate needs a build.rs whose main prints \"cargo:rerun-if-changed=migrations\"; \
         without it a migration added later would not be seen"
        .to_owned())
}

/// The literals in `tokens`, without those of documentation comments.
fn literals(tokens: proc_macro2::TokenStream) -> Vec<String> {
    use proc_macro2::TokenTree;

    let mut found = Vec::new();
    for token in tokens {
        match token {
            TokenTree::Literal(literal) => found.push(literal.to_string()),
            TokenTree::Group(group) => {
                let first = group.stream().into_iter().next();
                if !matches!(first, Some(TokenTree::Ident(name)) if name == "doc") {
                    found.extend(literals(group.stream()));
                }
            }
            TokenTree::Ident(_) | TokenTree::Punct(_) => {}
        }
    }
    found
}

/// The columns that are never `NULL`, as (table, column), and the row id of
/// a table that has no column of that name. Names are compared as SQLite
/// reports them.
///
/// An `INTEGER PRIMARY KEY` is the row id, unless the key has an index of its
/// own (`INTEGER PRIMARY KEY DESC`): then it holds `NULL` like any column.
fn not_null(connection: &rusqlite::Connection) -> rusqlite::Result<HashSet<(String, String)>> {
    connection
        .prepare(
            "SELECT m.name, c.name FROM sqlite_master m, pragma_table_info(m.name) c
             WHERE m.type = 'table' AND (c.\"notnull\" OR (c.pk = 1 AND upper(c.type) = 'INTEGER'
                 AND NOT EXISTS (SELECT 1 FROM pragma_index_list(m.name) WHERE origin = 'pk')))
             UNION SELECT m.name, 'rowid' FROM sqlite_master m WHERE m.type = 'table'
                 AND NOT EXISTS (SELECT 1 FROM pragma_table_info(m.name) WHERE lower(name) = 'rowid')",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

/// The words of `sql` in capitals, without what is in quotes or comments,
/// each with its parenthesis depth.
fn words(sql: &str) -> Vec<(String, usize)> {
    let mut words = Vec::new();
    let (mut word, mut depth) = (String::new(), 0usize);
    let mut rest = sql.chars().peekable();
    while let Some(c) = rest.next() {
        if c.is_alphanumeric() || c == '_' {
            word.extend(c.to_uppercase());
            continue;
        }
        if !word.is_empty() {
            words.push((std::mem::take(&mut word), depth));
        }
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '\'' | '"' | '`' | '[' => {
                let close = if c == '[' { ']' } else { c };
                while rest.next().is_some_and(|inner| inner != close) {}
            }
            '-' if rest.peek() == Some(&'-') => while rest.next().is_some_and(|c| c != '\n') {},
            '/' if rest.peek() == Some(&'*') => {
                rest.next();
                let mut last = ' ';
                for inner in rest.by_ref() {
                    if last == '*' && inner == '/' {
                        break;
                    }
                    last = inner;
                }
            }
            _ => {}
        }
    }
    if !word.is_empty() {
        words.push((word, depth));
    }
    words
}

/// Whether a result column of `sql` that comes from a `NOT NULL` column can
/// be `NULL` all the same. Unsure means yes.
fn may_add_nulls(connection: &rusqlite::Connection, sql: &str) -> rusqlite::Result<bool> {
    let words = words(sql);
    let has = |name: &str| words.iter().any(|(word, _)| word == name);
    if ["LEFT", "RIGHT", "FULL", "OUTER", "UNION", "EXCEPT", "INTERSECT"].iter().any(|w| has(w)) {
        return Ok(true);
    }
    // A subquery in the result columns or in `FROM`; one in `WHERE` only
    // chooses rows.
    let before_where = words.iter().take_while(|(word, depth)| word != "WHERE" || *depth > 0);
    if before_where.filter(|(word, _)| word == "SELECT").count() > 1 {
        return Ok(true);
    }
    // A view's own statement is not looked into.
    let views: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'view'",
        [],
        |row| row.get(0),
    )?;
    if views > 0 {
        return Ok(true);
    }
    // An aggregate over no rows is one row of `NULL`s, unless grouped.
    let mut statement = connection.prepare(&format!("EXPLAIN {sql}"))?;
    let mut rows = statement.raw_query();
    let mut aggregates = false;
    while let Some(row) = rows.next()? {
        aggregates |= row.get::<_, String>(1)? == "AggFinal";
    }
    Ok(aggregates && !words.iter().any(|(word, depth)| word == "GROUP" && *depth == 0))
}

fn rust_type(declared: Option<&str>) -> proc_macro2::TokenStream {
    let declared = declared.unwrap_or("").to_ascii_uppercase();
    if declared.contains("INT") {
        quote!(i64)
    } else if declared.contains("CHAR") || declared.contains("TEXT") || declared.contains("CLOB") {
        quote!(::std::string::String)
    } else if declared.contains("REAL") || declared.contains("FLOA") || declared.contains("DOUB") {
        quote!(f64)
    } else if declared.contains("BOOL") {
        quote!(bool)
    } else if declared.contains("BLOB") {
        quote!(::std::vec::Vec<u8>)
    } else {
        // An expression (`COUNT(*)`, `MAX(x)`) has no declared type.
        quote!(::rustnative_server::db::rusqlite::types::Value)
    }
}

fn expand(input: &Input) -> syn::Result<proc_macro2::TokenStream> {
    let span = input.sql.span();
    let fail = |message: String| syn::Error::new(span, message);
    let sql = input.sql.value();
    let files = migrations()
        .map_err(|error| fail(format!("query!: cannot read the migrations: {error}")))?;
    let connection =
        rusqlite::Connection::open_in_memory().map_err(|error| fail(error.to_string()))?;
    for file in &files {
        let text = std::fs::read_to_string(file).map_err(|error| fail(error.to_string()))?;
        connection.execute_batch(&text).map_err(|error| {
            fail(format!("query!: migration {} fails: {error}", file.display()))
        })?;
    }
    let statement = connection.prepare(&sql).map_err(|error| fail(format!("query!: {error}")))?;
    let expected = statement.parameter_count();
    if expected != input.params.len() {
        return Err(fail(format!(
            "query!: the statement takes {expected} parameter(s), {} given",
            input.params.len()
        )));
    }
    let columns = columns(&connection, &statement, &sql).map_err(|error| match error {
        ColumnError::Sqlite(error) => fail(format!("query!: {error}")),
        ColumnError::Twice(name) => {
            fail(format!("query!: two result columns are named `{name}`; name one of them with AS"))
        }
    })?;

    // Rebuild when a migration changes.
    let tracked = files.iter().map(|file| {
        let path = file.to_string_lossy().into_owned();
        quote!(
            const _: &str = include_str!(#path);
        )
    });
    let params = input.params.iter().map(|param| quote!(::rustnative_server::db::param(&(#param))));

    if columns.is_empty() {
        return Ok(quote! {{
            #(#tracked)*
            ::rustnative_server::db::Query::<()>::new(#sql, vec![#(#params),*], |_| Ok(()))
        }});
    }

    let mut fields = Vec::new();
    let mut reads = Vec::new();
    for (index, Column { field, declared, nullable }) in columns.iter().enumerate() {
        let base = rust_type(declared.as_deref());
        let kind = if *nullable { quote!(::std::option::Option<#base>) } else { base };
        fields.push(quote!(pub #field: #kind));
        reads.push(quote!(#field: row.get(#index)?));
    }
    Ok(quote! {{
        #(#tracked)*
        #[derive(Debug, Clone, PartialEq, ::rustnative_server::serde::Serialize)]
        #[serde(crate = "::rustnative_server::serde")]
        struct Row { #(#fields),* }
        ::rustnative_server::db::Query::<Row>::new(#sql, vec![#(#params),*], |row| Ok(Row { #(#reads),* }))
    }})
}

/// A result column, as the row type has it.
struct Column {
    field: Ident,
    declared: Option<String>,
    nullable: bool,
}

#[derive(Debug)]
enum ColumnError {
    Sqlite(rusqlite::Error),
    /// Two columns would be one field.
    Twice(String),
}

impl From<rusqlite::Error> for ColumnError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// The result columns of `statement`, prepared from `sql`.
fn columns(
    connection: &rusqlite::Connection,
    statement: &rusqlite::Statement<'_>,
    sql: &str,
) -> Result<Vec<Column>, ColumnError> {
    let required = not_null(connection)?;
    let may_add_nulls = may_add_nulls(connection, sql)?;
    let mut fields = HashSet::new();
    let mut columns = Vec::new();
    for (column, origin) in statement.columns().iter().zip(statement.columns_with_metadata()) {
        let field = field(column.name());
        if !fields.insert(field.to_string()) {
            return Err(ColumnError::Twice(column.name().to_owned()));
        }
        let present = origin
            .origin_name()
            .zip(origin.table_name())
            .is_some_and(|(name, table)| required.contains(&(table.to_owned(), name.to_owned())));
        let declared = column.decl_type().map(str::to_owned);
        // An undeclared column is a `Value`, which holds `NULL` itself.
        let nullable = declared.is_some() && (may_add_nulls || !present);
        columns.push(Column { field, declared, nullable });
    }
    Ok(columns)
}

/// The field for a result column: its name in lower case, with `_` for what
/// an identifier cannot hold, raw where it is a keyword.
fn field(name: &str) -> Ident {
    let mut cleaned: String =
        name.chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() { character.to_ascii_lowercase() } else { '_' }
            })
            .collect();
    if cleaned.chars().next().is_none_or(|first| first.is_ascii_digit()) {
        cleaned.insert_str(0, "c_");
    }
    // Neither a plain identifier nor allowed as a raw one.
    if matches!(cleaned.as_str(), "self" | "super" | "crate" | "_") {
        cleaned.push('_');
    }
    // `gen` is a keyword from the 2024 edition, which syn does not know.
    if cleaned != "gen" && syn::parse_str::<Ident>(&cleaned).is_ok() {
        Ident::new(&cleaned, Span::call_site())
    } else {
        Ident::new_raw(&cleaned, Span::call_site())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(extra: &str) -> rusqlite::Connection {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        connection
            .execute_batch(&format!(
                "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
                 CREATE TABLE notes (id INTEGER PRIMARY KEY, owner INTEGER, name TEXT, type TEXT NOT NULL);
                 CREATE TABLE \"a\"\"b\" (x INTEGER, y INTEGER, PRIMARY KEY (x, y)); {extra}"
            ))
            .unwrap();
        connection
    }

    /// Each column of `sql`, marked `?` where it is an `Option`.
    fn row_of(connection: &rusqlite::Connection, sql: &str) -> Vec<String> {
        columns(connection, &connection.prepare(sql).unwrap(), sql)
            .unwrap()
            .iter()
            .map(|column| format!("{}{}", column.field, if column.nullable { "?" } else { "" }))
            .collect()
    }

    // L9-F24: by origin, not by name, and never `NOT NULL` where a `NULL`
    // can come back.
    #[test]
    fn a_column_is_required_only_when_it_cannot_be_null() {
        let connection = schema("");
        for (sql, row) in [
            ("SELECT id, name FROM users", &["id", "name"][..]),
            ("SELECT name FROM notes", &["name?"]),
            ("SELECT u.name AS who FROM users u JOIN notes n ON n.owner = u.id", &["who"]),
            (
                "SELECT n.id, u.name FROM notes n LEFT JOIN users u ON u.id = n.owner",
                &["id?", "name?"],
            ),
            ("SELECT (SELECT name FROM users WHERE id = 9) AS who", &["who?"]),
            ("SELECT name FROM users WHERE id IN (SELECT owner FROM notes)", &["name"]),
            ("SELECT name FROM users UNION SELECT name FROM notes", &["name?"]),
            ("SELECT name, MAX(id) AS top FROM users", &["name?", "top"]),
            ("SELECT name, COUNT(*) AS n FROM users GROUP BY name", &["name", "n"]),
            ("SELECT name FROM users WHERE name = 'left' -- outer", &["name"]),
            ("SELECT x FROM \"a\"\"b\"", &["x?"]),
        ] {
            assert_eq!(row_of(&connection, sql), row, "{sql}");
        }
        let connection = schema(
            "CREATE VIEW owners AS SELECT u.name FROM notes n LEFT JOIN users u ON u.id = n.owner;",
        );
        assert_eq!(row_of(&connection, "SELECT name FROM owners"), ["name?"]);
    }

    // Review L7: both were read as the row id, which is never `NULL`.
    #[test]
    fn a_column_is_the_row_id_only_when_it_is() {
        let connection = schema(
            "CREATE TABLE named (rowid TEXT, n TEXT);
             CREATE TABLE falling (id INTEGER PRIMARY KEY DESC, n TEXT);",
        );
        for (sql, row) in [
            ("SELECT rowid FROM named", ["rowid?"]),
            ("SELECT id FROM falling", ["id?"]),
            ("SELECT id FROM users", ["id"]),
        ] {
            assert_eq!(row_of(&connection, sql), row, "{sql}");
        }
        assert_eq!(row_of(&connection, "SELECT rowid FROM \"a\"\"b\""), ["rowid"]);
    }

    // L9-F57: a column named as a keyword has a field.
    #[test]
    fn a_keyword_column_is_a_raw_identifier() {
        assert_eq!(row_of(&schema(""), "SELECT type FROM notes"), ["r#type"]);
        for name in ["match", "self", "Self", "super", "crate", "_", "?", "1", "COUNT(*)", "async"]
        {
            let field = field(name);
            assert!(
                syn::parse_str::<syn::ItemStruct>(&format!("struct Row {{ {field}: i64 }}"))
                    .is_ok(),
                "{name}: {field}"
            );
        }
        let connection = schema("");
        let sql = "SELECT u.name, n.name FROM users u, notes n";
        let twice = columns(&connection, &connection.prepare(sql).unwrap(), sql);
        assert!(matches!(twice, Err(ColumnError::Twice(name)) if name == "name"));
    }

    // L9-F24: a crate cargo would not rebuild for a new migration is refused.
    #[test]
    fn a_build_script_must_watch_the_migrations() {
        assert!(watched(false, None).is_err());
        assert!(watched(true, Some(r#"println!("cargo:rerun-if-changed=src");"#)).is_err());
        assert!(watched(true, Some(r#"println!("cargo:rerun-if-changed=migrations");"#)).is_ok());
        assert!(watched(true, Some("fn main() {}")).is_ok(), "cargo then watches the package");
        assert!(watched(true, None).is_ok(), "a build script kept elsewhere");
        // Review L7: a comment is not a watch.
        for comment in ["// migrations", "/* migrations */", "/// Not migrations."] {
            let text =
                format!("{comment}\nfn main() {{ println!(\"cargo:rerun-if-changed=src\"); }}");
            assert!(watched(true, Some(&text)).is_err(), "{comment}");
        }
    }
}

//! `_formats`: the framework's own tables are made, found, or refused, and
//! never dropped (`docs/formats.md`).

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Barrier;

use rustnative_server::db::rusqlite::{Connection, TransactionBehavior};
use rustnative_server::db::{Db, DbError, OwnTables};

const LETTERS: OwnTables = OwnTables {
    name: "letters",
    format: 2,
    create: "CREATE TABLE IF NOT EXISTS _letters (id INTEGER PRIMARY KEY, body TEXT NOT NULL, sent INTEGER);
             CREATE TABLE IF NOT EXISTS _stamps (name TEXT PRIMARY KEY, worth INTEGER NOT NULL DEFAULT 1);
             CREATE INDEX IF NOT EXISTS _letters_sent ON _letters (sent);",
    deleted: Some("every letter is lost"),
};

fn open(tables: OwnTables, connection: &mut Connection) -> Result<(), DbError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tables.open(&transaction)?;
    transaction.commit()?;
    Ok(())
}

/// A database of its own in which `before` was run.
fn database(before: &str) -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(before).unwrap();
    connection
}

/// Everything SQLite describes, and what `_formats` says.
fn all(connection: &Connection) -> (Vec<String>, Vec<(String, i64)>) {
    let objects = connection
        .prepare("SELECT name || ': ' || coalesce(sql, '') FROM sqlite_schema ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap();
    let formats = if objects.iter().any(|object| object.starts_with("_formats:")) {
        connection
            .prepare("SELECT name, format FROM _formats ORDER BY name")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    } else {
        Vec::new()
    };
    (objects, formats)
}

fn recorded(connection: &Connection) -> Vec<(String, i64)> {
    all(connection).1
}

/// The refusal of a database in which `before` was run, after it was shown
/// that neither way of asking changed anything.
fn refusal(before: &str) -> String {
    let mut connection = database(before);
    let was = all(&connection);
    let checked = LETTERS.check(&connection).unwrap_err().to_string();
    let Err(DbError::Refused(opened)) = open(LETTERS, &mut connection) else {
        panic!("it was opened, or SQLite refused");
    };
    assert_eq!(checked, opened);
    assert_eq!(all(&connection), was);
    opened
}

#[test]
fn a_new_database_gets_the_tables_and_their_format() {
    let mut connection = database("");
    LETTERS.check(&connection).unwrap();
    assert_eq!(all(&connection).0, [""; 0], "a check writes nothing");
    open(LETTERS, &mut connection).unwrap();
    assert_eq!(recorded(&connection), [("letters".to_owned(), 2)]);
    connection.execute("INSERT INTO _letters (body) VALUES ('kept')", []).unwrap();

    let was = all(&connection);
    open(LETTERS, &mut connection).unwrap();
    LETTERS.check(&connection).unwrap();
    assert_eq!(all(&connection), was);
    let kept: String =
        connection.query_row("SELECT body FROM _letters", [], |row| row.get(0)).unwrap();
    assert_eq!(kept, "kept");
}

#[test]
fn a_group_says_nothing_of_another() {
    const PARCELS: OwnTables = OwnTables {
        name: "parcels",
        format: 7,
        create: "CREATE TABLE IF NOT EXISTS _parcels (id INTEGER PRIMARY KEY)",
        deleted: Some("every parcel is lost"),
    };
    let mut connection = database("");
    open(LETTERS, &mut connection).unwrap();
    open(PARCELS, &mut connection).unwrap();
    open(LETTERS, &mut connection).unwrap();
    assert_eq!(recorded(&connection), [("letters".to_owned(), 2), ("parcels".to_owned(), 7)]);
}

#[test]
fn tables_from_before_the_record_are_taken_if_their_columns_are_todays() {
    // One was added in place, so it comes last.
    let mut connection = database(
        "CREATE TABLE _letters (id INTEGER PRIMARY KEY, sent INTEGER, body TEXT NOT NULL);
         CREATE TABLE _stamps (name TEXT PRIMARY KEY, worth INTEGER NOT NULL DEFAULT 1);
         INSERT INTO _letters (body) VALUES ('kept');",
    );
    LETTERS.check(&connection).unwrap();
    open(LETTERS, &mut connection).unwrap();
    assert_eq!(recorded(&connection), [("letters".to_owned(), 2)]);
    let kept: i64 =
        connection.query_row("SELECT count(*) FROM _letters", [], |row| row.get(0)).unwrap();
    assert_eq!(kept, 1);
}

/// One of the two tables, without a recorded format and with it.
fn one_of_two() -> [String; 2] {
    let letters =
        "CREATE TABLE _letters (id INTEGER PRIMARY KEY, body TEXT NOT NULL, sent INTEGER);";
    let record = "CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
         INSERT INTO _formats VALUES ('letters', 2);";
    [letters.to_owned(), format!("{record} {letters}")]
}

#[test]
fn a_first_start_that_was_cut_off_half_way_is_finished() {
    for before in one_of_two() {
        let mut connection = database(&before);
        LETTERS.check(&connection).unwrap();
        open(LETTERS, &mut connection).unwrap();
        assert_eq!(recorded(&connection), [("letters".to_owned(), 2)]);
        connection.execute("INSERT INTO _stamps (name) VALUES ('made')", []).unwrap();
    }
}

#[test]
fn a_table_that_is_gone_is_not_made_anew_beside_rows_in_another() {
    for before in one_of_two() {
        let refused = refusal(&format!("{before} INSERT INTO _letters (body) VALUES ('kept');"));
        assert!(refused.contains("_stamps is missing"), "{refused}");
        assert!(refused.contains("delete _letters, after which every letter is lost"), "{refused}");
    }
}

#[test]
fn other_columns_without_a_record_are_refused_by_the_tables_names() {
    let stamps = "CREATE TABLE _stamps (name TEXT PRIMARY KEY, worth INTEGER NOT NULL DEFAULT 1);";
    for letters in [
        // One too few, one too many, another type, and one that may be null.
        "id INTEGER PRIMARY KEY, body TEXT NOT NULL",
        "id INTEGER PRIMARY KEY, body TEXT NOT NULL, sent INTEGER, stamp TEXT",
        "id INTEGER PRIMARY KEY, body BLOB NOT NULL, sent INTEGER",
        "id INTEGER PRIMARY KEY, body TEXT, sent INTEGER",
    ] {
        let refused = refusal(&format!("CREATE TABLE _letters ({letters}); {stamps}"));
        assert!(refused.contains("from before formats were recorded"), "{refused}");
        assert!(refused.contains("delete _letters, _stamps, all of them together"), "{refused}");
        assert!(refused.contains("reads 2") && refused.contains("_letters, _stamps"), "{refused}");
    }
}

#[test]
fn no_one_is_told_to_delete_what_must_stay() {
    let kept = OwnTables { deleted: None, ..LETTERS };
    let connection = database("CREATE TABLE _letters (id INTEGER PRIMARY KEY)");
    let refused = kept.check(&connection).unwrap_err().to_string();
    assert!(refused.contains("run the version of the program that wrote them"), "{refused}");
    assert!(
        refused.contains("put back a backup from before. Do not delete _letters ("),
        "{refused}"
    );
    assert!(!refused.contains("or delete"), "{refused}");
}

// The tables a number is of were deleted, and a program from before
// `_formats` made its own.
#[test]
fn a_number_does_not_hide_other_columns() {
    let refused = refusal(
        "CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
         INSERT INTO _formats VALUES ('letters', 2);
         CREATE TABLE _letters (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
         CREATE TABLE _stamps (name TEXT PRIMARY KEY, worth INTEGER NOT NULL DEFAULT 1);",
    );
    assert!(refused.contains("whose columns they do not have"), "{refused}");
    assert!(refused.contains("reads 2") && refused.contains("_letters, _stamps"), "{refused}");
}

#[test]
fn another_format_is_refused_with_both_numbers_until_its_tables_are_gone() {
    for format in [1, 3] {
        let before = format!(
            "CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
             INSERT INTO _formats VALUES ('letters', {format});"
        );
        // Of the same columns too: what is in them may mean something else.
        let refused = refusal(&format!("{before} {}", LETTERS.create));
        assert!(refused.contains(&format!("in format {format}")), "{refused}");
        assert!(refused.contains("reads 2") && refused.contains("_letters, _stamps"), "{refused}");

        // And with the tables deleted, as it says, the number is no hindrance.
        let mut connection = database(&before);
        open(LETTERS, &mut connection).unwrap();
        assert_eq!(recorded(&connection), [("letters".to_owned(), 2)]);
    }
}

#[test]
fn an_owner_that_fails_after_opening_leaves_nothing() {
    let mut connection = database("");
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
    LETTERS.open(&transaction).unwrap();
    drop(transaction);
    assert_eq!(all(&connection).0, [""; 0]);
}

#[test]
fn programs_that_start_at_once_all_open_the_tables() {
    let path = std::env::temp_dir().join(format!("rn-own-tables-{}.db", std::process::id()));
    let path = path.to_str().unwrap();
    let programs = [(); 8].map(|()| Db::open(path, 1).unwrap());
    let start = &Barrier::new(programs.len());
    std::thread::scope(|scope| {
        for db in &programs {
            scope.spawn(move || {
                start.wait();
                let mut connection = db.blocking_writer().unwrap();
                open(LETTERS, &mut connection).unwrap();
            });
        }
    });
    drop(programs);
    let found = recorded(&Connection::open(path).unwrap());
    for ending in ["", "-wal", "-shm"] {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: SQLite removes the last two itself"
        )]
        let _ = std::fs::remove_file(format!("{path}{ending}"));
    }
    assert_eq!(found, [("letters".to_owned(), 2)]);
}

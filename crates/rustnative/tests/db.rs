//! `rustnative db` (`PLAN.md` Milestone 49): the next migration from the
//! model with a confirmed rename, applied with a dry run first, reversed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::process::Command;

use rustnative_server::db::rusqlite;

#[test]
fn migrations_come_from_the_model() {
    let project = std::env::temp_dir().join(format!("rustnative-db-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&project);
    std::fs::create_dir_all(project.join("migrations")).unwrap();
    std::fs::write(
        project.join("rustnative.toml"),
        "[app]\nname = \"db\"\nid = \"dev.rustnative.db\"\ndisplay-name = \"Db\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("migrations/0001_users.up.sql"),
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '');",
    )
    .unwrap();
    std::fs::write(project.join("migrations/0001_users.down.sql"), "DROP TABLE users;").unwrap();
    std::fs::write(
        project.join("schema.toml"),
        "[tables.users]\ncolumns = [\n  { name = \"id\", type = \"INTEGER\", primary_key = true },\n  \
         { name = \"display_name\", type = \"TEXT\", not_null = true, default = \"''\" },\n]\n",
    )
    .unwrap();

    let run = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_rustnative"))
            .current_dir(&project)
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    run(&["db", "diff", "rename_name", "--rename", "users.name:display_name"]);
    let up = std::fs::read_to_string(project.join("migrations/0002_rename_name.up.sql")).unwrap();
    assert_eq!(up, "ALTER TABLE users RENAME COLUMN name TO display_name;\n");
    assert!(run(&["db", "diff", "again", "--no-prompt"]).contains("nothing to write"));

    let dry = run(&["db", "migrate", "app.db", "--dry-run", "--create"]);
    assert!(dry.contains("would apply 0001_users") && dry.contains("would apply 0002_rename_name"));
    assert!(run(&["db", "migrate", "app.db", "--create"]).contains("applied 0002_rename_name"));
    assert!(
        run(&["db", "rollback", "app.db", "--to", "0001_users"])
            .contains("reversed 0002_rename_name")
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

/// A project with one `users` migration and a model that renames `name`,
/// and a runner that returns whether the command succeeded and its output.
fn project(name: &str) -> (std::path::PathBuf, impl Fn(&[&str]) -> (bool, String)) {
    let project = std::env::temp_dir().join(format!("rustnative-db-{name}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&project);
    std::fs::create_dir_all(project.join("migrations")).unwrap();
    std::fs::write(
        project.join("rustnative.toml"),
        "[app]\nname = \"db\"\nid = \"dev.rustnative.db\"\ndisplay-name = \"Db\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("migrations/0001_users.up.sql"),
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '');",
    )
    .unwrap();
    std::fs::write(project.join("migrations/0001_users.down.sql"), "DROP TABLE users;").unwrap();
    std::fs::write(
        project.join("migrations/0002_notes.up.sql"),
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL);",
    )
    .unwrap();
    std::fs::write(project.join("migrations/0002_notes.down.sql"), "DROP TABLE notes;").unwrap();
    std::fs::write(
        project.join("schema.toml"),
        "[tables.users]\ncolumns = [\n  { name = \"id\", type = \"INTEGER\", primary_key = true },\n  \
         { name = \"display_name\", type = \"TEXT\", not_null = true, default = \"''\" },\n]\n\
         [tables.notes]\ncolumns = [\n  { name = \"id\", type = \"INTEGER\", primary_key = true },\n  \
         { name = \"title\", type = \"TEXT\", not_null = true },\n]\n",
    )
    .unwrap();
    let root = project.clone();
    let run = move |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_rustnative"))
            .current_dir(&root)
            .args(arguments)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (output.status.success(), text)
    };
    (project, run)
}

fn applied(database: &std::path::Path) -> Vec<String> {
    let connection = rusqlite::Connection::open(database).unwrap();
    let mut statement = connection.prepare("SELECT name FROM _migrations ORDER BY name").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

// L10-F9: `--to` names a migration that is not applied (a typo).
#[test]
fn rollback_to_a_name_not_applied_is_refused_and_reverses_nothing() {
    let (project, run) = project("rollback-typo");
    assert!(run(&["db", "migrate", "app.db", "--create"]).0);
    let (ok, text) = run(&["db", "rollback", "app.db", "--to", "0001_user"]);
    assert!(!ok && text.contains("0001_user"), "{text}");
    assert_eq!(applied(&project.join("app.db")), ["0001_users", "0002_notes"]);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// L10-F9: without a word on how far, everything was reversed, with its data.
#[test]
fn a_rollback_says_how_far_it_goes() {
    let (project, run) = project("rollback-all");
    let database = project.join("app.db");
    assert!(run(&["db", "migrate", "app.db", "--create"]).0);
    for arguments in [
        &["db", "rollback", "app.db"][..],
        &["db", "rollback", "app.db", "--dry-run"],
        &["db", "rollback", "app.db", "--all", "--to", "0001_users"],
    ] {
        let (ok, text) = run(arguments);
        assert!(!ok && text.contains("--all") && text.contains("--to"), "{arguments:?}: {text}");
        assert_eq!(applied(&database), ["0001_users", "0002_notes"], "{arguments:?}");
    }
    let (ok, text) = run(&["db", "rollback", "app.db", "--all"]);
    assert!(ok && text.contains("0002_notes") && text.contains("0001_users"), "{text}");
    assert_eq!(applied(&database), [] as [String; 0]);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// L10.10: the plan is printed, newest first, and nothing of it is done; what
// the rollback would refuse, its dry run does too.
#[test]
fn a_rollback_can_be_looked_at_before_it_is_made() {
    let (project, run) = project("rollback-dry");
    let database = project.join("app.db");
    assert!(run(&["db", "migrate", "app.db", "--create"]).0);
    let before = std::fs::read(&database).unwrap();
    let (ok, text) = run(&["db", "rollback", "app.db", "--all", "--dry-run"]);
    let at = |name: &str| text.find(&format!("would reverse {name}"));
    assert!(ok && at("0002_notes").is_some() && at("0002_notes") < at("0001_users"), "{text}");
    let (ok, text) = run(&["db", "rollback", "app.db", "--to", "0001_users", "--dry-run"]);
    assert!(ok && text.contains("0002_notes") && !text.contains("0001_users"), "{text}");
    let (ok, text) = run(&["db", "rollback", "app.db", "--to", "0001_user", "--dry-run"]);
    assert!(!ok && text.contains("0001_user"), "{text}");
    assert_eq!(std::fs::read(&database).unwrap(), before, "not a byte is changed");
    assert_eq!(applied(&database), ["0001_users", "0002_notes"]);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// L10-F21: a mistyped database path is refused, not created; a new database
// is made only when asked for.
#[test]
fn a_database_that_does_not_exist_is_refused_not_created() {
    let (project, run) = project("typo");
    for arguments in [
        &["db", "migrate", "prdo.db"][..],
        &["db", "migrate", "prdo.db", "--dry-run"],
        &["db", "rollback", "prdo.db", "--all"],
        &["db", "grant-admin", "prdo.db", "ada"],
    ] {
        let (ok, text) = run(arguments);
        assert!(!ok && text.contains("prdo.db"), "{arguments:?}: {text}");
        assert!(arguments[1] != "migrate" || text.contains("--create"), "{arguments:?}: {text}");
        assert!(!project.join("prdo.db").exists(), "{arguments:?} created the file");
    }
    // L10-F21 (review 7): a file that is not an SQLite database, empty
    // ones included, is refused and left as it was, even with --create.
    std::fs::write(project.join("notes.txt"), "not a database").unwrap();
    std::fs::write(project.join("empty.db"), "").unwrap();
    for file in ["notes.txt", "empty.db"] {
        for arguments in [&["db", "migrate", file][..], &["db", "migrate", file, "--create"]] {
            let (ok, text) = run(arguments);
            assert!(!ok && text.contains("not an SQLite database"), "{arguments:?}: {text}");
        }
    }
    assert_eq!(std::fs::read_to_string(project.join("notes.txt")).unwrap(), "not a database");
    assert_eq!(std::fs::metadata(project.join("empty.db")).unwrap().len(), 0);
    assert!(run(&["db", "migrate", "prdo.db", "--create"]).0);
    assert_eq!(applied(&project.join("prdo.db")), ["0001_users", "0002_notes"]);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// L10-F18 (3): `--no-prompt` never drops a column it suspects was renamed;
// the drop has to be named, as a rename is.
#[test]
fn a_possible_rename_is_never_dropped_unasked() {
    let (project, run) = project("no-prompt");
    let (ok, text) = run(&["db", "diff", "rename", "--no-prompt"]);
    assert!(!ok && text.contains("users.name:display_name") && text.contains("--drop"), "{text}");
    let (ok, text) = run(&["db", "diff", "rename"]);
    assert!(!ok, "no answer on stdin is not a yes or a no: {text}");
    assert!(!project.join("migrations/0003_rename.up.sql").exists());
    // Review 6: a --drop that names no column that looks renamed is a typo.
    let (ok, text) = run(&[
        "db",
        "diff",
        "rename",
        "--no-prompt",
        "--drop",
        "users.nmae",
        "--drop",
        "users.name",
    ]);
    assert!(!ok && text.contains("users.nmae"), "{text}");
    assert!(!project.join("migrations/0003_rename.up.sql").exists());
    let (ok, text) = run(&["db", "diff", "rename", "--no-prompt", "--drop", "users.name"]);
    assert!(ok, "{text}");
    let up = std::fs::read_to_string(project.join("migrations/0003_rename.up.sql")).unwrap();
    assert!(up.contains("DROP COLUMN name"), "{up}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// L9-F24: SQLite cannot change a column in place, so the whole diff is
// refused, naming each change; the additions beside it are not written.
#[test]
fn a_changed_column_refuses_the_whole_diff() {
    let (project, run) = project("changed");
    std::fs::write(
        project.join("schema.toml"),
        "[tables.users]\ncolumns = [\n  { name = \"id\", type = \"INTEGER\", primary_key = true },\n  \
         { name = \"name\", type = \"BLOB\", default = \"'x'\" },\n  \
         { name = \"email\", type = \"TEXT\" },\n]\n\
         [tables.notes]\ncolumns = [\n  { name = \"id\", type = \"INTEGER\", primary_key = true },\n  \
         { name = \"title\", type = \"TEXT\", not_null = true },\n]\n",
    )
    .unwrap();
    let (ok, text) = run(&["db", "diff", "change", "--no-prompt"]);
    assert!(!ok, "{text}");
    for said in ["users.name: type", "users.name: not_null", "users.name: default", "by hand"] {
        assert!(text.contains(said), "{said}: {text}");
    }
    assert_eq!(std::fs::read_dir(project.join("migrations")).unwrap().count(), 4);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// Review of server and sync, 10: a renamed column without a default is asked
// about before the addition it looks like is refused.
#[test]
fn a_new_column_without_a_default_is_refused_unless_it_is_a_rename() {
    let (project, run) = project("needs-default");
    let model = std::fs::read_to_string(project.join("schema.toml")).unwrap();
    std::fs::write(
        project.join("schema.toml"),
        model.replace("not_null = true, default = \"''\"", "not_null = true"),
    )
    .unwrap();
    let (ok, text) = run(&["db", "diff", "next", "--no-prompt"]);
    assert!(!ok && text.contains("--rename users.name:display_name"), "{text}");
    let (ok, text) = run(&["db", "diff", "next", "--drop", "users.name"]);
    assert!(!ok && text.contains("users.display_name: a new column"), "{text}");
    assert_eq!(std::fs::read_dir(project.join("migrations")).unwrap().count(), 4);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// L10-F18 (3): an unreadable history is not an empty one.
#[test]
fn diff_refuses_a_history_it_cannot_read() {
    let (project, run) = project("unreadable");
    std::fs::remove_file(project.join("migrations/0002_notes.down.sql")).unwrap();
    let (ok, text) = run(&["db", "diff", "again", "--rename", "users.name:display_name"]);
    assert!(!ok && text.contains("migrations"), "{text}");
    assert!(!project.join("migrations/0001_again.up.sql").exists());
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// L10-F18 (3): a database the old history migrated is current under the
// squashed one: nothing to apply, and nothing it applied is forgotten.
#[test]
fn squash_keeps_deployed_databases_current() {
    let (project, run) = project("squash");
    assert!(run(&["db", "migrate", "app.db", "--create"]).0);
    let (ok, text) = run(&["db", "squash"]);
    assert!(ok, "{text}");
    let (ok, text) = run(&["db", "migrate", "app.db", "--dry-run"]);
    assert!(ok && !text.contains("would apply"), "{text}");
    assert!(run(&["db", "migrate", "fresh.db", "--create"]).0);
    let fresh = rusqlite::Connection::open(project.join("fresh.db")).unwrap();
    assert!(fresh.prepare("SELECT id, name FROM users").is_ok());
    assert!(fresh.prepare("SELECT id, title FROM notes").is_ok());
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

// L10-F6: the first administrator is granted once, from the command line.
#[test]
fn the_first_administrator_is_granted_from_the_command_line() {
    let (project, run) = project("grant");
    let database = project.join("app.db");
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, \
             password_hash TEXT NOT NULL, admin INTEGER NOT NULL DEFAULT 0);
             INSERT INTO accounts (name, password_hash) VALUES ('ada', 'x'), ('grace', 'x');",
        )
        .unwrap();
    let admins = || -> Vec<String> {
        let mut statement =
            connection.prepare("SELECT name FROM accounts WHERE admin ORDER BY name").unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let (ok, text) = run(&["db", "grant-admin", "app.db", "nobody"]);
    assert!(!ok && text.contains("nobody"), "{text}");
    assert!(run(&["db", "grant-admin", "app.db", "ada"]).0);
    assert_eq!(admins(), ["ada"]);
    let (ok, text) = run(&["db", "grant-admin", "app.db", "grace"]);
    assert!(!ok && text.contains("already"), "a one-time grant: {text}");
    assert_eq!(admins(), ["ada"]);
    drop(connection);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

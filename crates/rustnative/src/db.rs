//! `rustnative db` (`PLAN.md` Milestone 49, `C38`): migrations generated
//! from the model, applied with a dry run, reversed, and squashed.
//!
//! The model is `schema.toml`; the history is `migrations/`. `db diff`
//! writes the next migration pair; when a column disappears while another
//! of its type appears, it asks whether that is a rename (or takes the
//! answer from `--rename table.from:to` or `--drop table.column`), so data
//! is not dropped by accident; a possible rename is never dropped unasked.
//!
//! `migrate`, `rollback`, and `grant-admin` open an existing database and
//! refuse a path that is not one (a typo would otherwise create an empty
//! database and report success); `migrate --create` makes a new one.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use rustnative_server::db::migrate::{Migration, Migrations};
use rustnative_server::db::rusqlite::{Connection, OpenFlags};
use rustnative_server::db::schema::{PossibleRename, Schema, diff, squash};

use crate::error::{Error, Result};
use crate::project::Project;

/// `rustnative db`.
#[derive(Debug, clap::Subcommand)]
pub enum DbCommand {
    /// Write the next migration from the model (`schema.toml`).
    Diff {
        /// The new migration's name (`add_email`).
        name: String,
        /// Confirmed renames, `table.from:to`; without them, a possible
        /// rename is asked about.
        #[arg(long = "rename")]
        renames: Vec<String>,
        /// Confirmed drops, `table.column`: a column that looks renamed
        /// but whose data is to go.
        #[arg(long = "drop")]
        drops: Vec<String>,
        /// Never ask: a possible rename not named by `--rename` or `--drop`
        /// is an error, and nothing is written.
        #[arg(long)]
        no_prompt: bool,
    },
    /// Apply pending migrations to a database file.
    Migrate {
        /// The database file.
        database: PathBuf,
        /// List what would be applied, and apply nothing.
        #[arg(long)]
        dry_run: bool,
        /// Make the database if the file does not exist (without this, a
        /// path that is not a database is refused).
        #[arg(long)]
        create: bool,
    },
    /// Reverse migrations, and lose what they hold: down to `--to`, or
    /// `--all` of them.
    #[command(group(clap::ArgGroup::new("how_far").required(true).args(["to", "all"])))]
    Rollback {
        /// The database file.
        database: PathBuf,
        /// The migration to stop at (it stays applied). A name that is not
        /// applied is refused, and nothing is reversed.
        #[arg(long)]
        to: Option<String>,
        /// Reverse every migration: every table they made goes, with its rows.
        #[arg(long)]
        all: bool,
        /// List what would be reversed, and reverse nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Fold every migration into one. It keeps the newest migration's
    /// name, so a database already at the newest has nothing to apply; the
    /// previous history is kept in `migrations.before-squash`.
    Squash,
    /// Make `name` the first administrator in the auth kit's database:
    /// once, from here; later grants are made by an administrator on
    /// `/admin`. Signing up never grants it.
    GrantAdmin {
        /// The database file.
        database: PathBuf,
        /// The account's name.
        name: String,
    },
}

fn io(what: String) -> impl FnOnce(std::io::Error) -> Error {
    move |cause| Error::Io { what, cause }
}

fn usage(error: impl std::fmt::Display) -> Error {
    Error::Usage(error.to_string())
}

/// The history in `directory`: empty when there is no directory yet, an
/// error when it cannot be read (L10-F18: an unreadable history is not an
/// empty one; diffing against it would recreate every table).
fn history(directory: &Path) -> Result<Migrations> {
    if !directory.exists() {
        return Ok(Migrations::default());
    }
    Migrations::from_dir(directory).map_err(io(format!("read {}", directory.display())))
}

/// What every SQLite database file starts with.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Opens the database at `path`, which must exist unless `create`
/// (L10-F21); `hint` ends the refusal. A file that exists must start with
/// the SQLite header: an empty file, or any other file, is refused rather
/// than turned into a database.
fn open(path: &Path, create: bool, hint: &str) -> Result<Connection> {
    if path.exists() {
        let mut header = [0; 16];
        let read = std::fs::File::open(path)
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut header));
        if read.is_err() || &header != SQLITE_HEADER {
            return Err(usage(format!(
                "{} is not an SQLite database; nothing was changed",
                path.display()
            )));
        }
    } else if !create {
        return Err(usage(format!("{} does not exist; nothing was changed{hint}", path.display())));
    }
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    Connection::open_with_flags(path, flags)
        .map_err(|error| usage(format!("{}: {error}", path.display())))
}

fn next_number(migrations: &Migrations) -> u32 {
    migrations
        .0
        .iter()
        .filter_map(|migration| migration.name.split('_').next()?.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1
}

fn write_pair(directory: &Path, migration: &Migration) -> Result<()> {
    std::fs::create_dir_all(directory).map_err(io(format!("create {}", directory.display())))?;
    for (kind, sql) in [("up", &migration.up), ("down", &migration.down)] {
        let path = directory.join(format!("{}.{kind}.sql", migration.name));
        crate::files::write(&path, sql)?;
        println!("db: wrote {}", path.display());
    }
    Ok(())
}

fn parse_drop(text: &str) -> Result<(String, String)> {
    text.split_once('.')
        .map(|(table, column)| (table.to_owned(), column.to_owned()))
        .ok_or_else(|| usage(format!("{text:?}: expected table.column")))
}

fn parse_rename(text: &str) -> Result<PossibleRename> {
    let (table, columns) =
        text.split_once('.').ok_or_else(|| usage(format!("{text:?}: expected table.from:to")))?;
    let (from, to) = columns
        .split_once(':')
        .ok_or_else(|| usage(format!("{text:?}: expected table.from:to")))?;
    Ok(PossibleRename { table: table.into(), from: from.into(), to: to.into() })
}

/// Runs a `db` command in the project containing `here`.
///
/// # Errors
///
/// The project, model, migrations, or database cannot be read or written;
/// a possible rename is unanswered; a database path is not a database; a
/// rollback target is not applied; or a grant is refused.
pub fn run(here: &Path, command: &DbCommand) -> Result<()> {
    let project = Project::find(here)?;
    let directory = project.root.join("migrations");
    match command {
        DbCommand::Diff { name, renames, drops, no_prompt } => {
            let model_path = project.root.join("schema.toml");
            let model = std::fs::read_to_string(&model_path)
                .map_err(io(format!("read {}", model_path.display())))?;
            let desired = Schema::parse(&model).map_err(usage)?;
            let history = history(&directory)?;
            let current = Schema::from_migrations(&history).map_err(usage)?;
            let mut confirmed =
                renames.iter().map(|rename| parse_rename(rename)).collect::<Result<Vec<_>>>()?;
            let drops = drops.iter().map(|drop| parse_drop(drop)).collect::<Result<Vec<_>>>()?;
            // A new column that SQLite refuses may be a renamed one: ask first.
            let possible_renames = match diff(&current, &desired, &confirmed) {
                Ok(plan) => plan.possible_renames,
                Err(refused) if refused.possible_renames.is_empty() => return Err(usage(refused)),
                Err(refused) => refused.possible_renames,
            };
            // Review 6: a `--drop` that names no column that looks renamed
            // is a typo, not a no-op.
            if let Some((table, column)) = drops.iter().find(|(table, column)| {
                !possible_renames
                    .iter()
                    .any(|possible| &possible.table == table && &possible.from == column)
            }) {
                return Err(usage(format!(
                    "`--drop {table}.{column}` names no column that looks renamed; nothing was written"
                )));
            }
            let stdin = std::io::stdin();
            // L10-F18: a column that may have been renamed is dropped only
            // when someone said so, here or with `--drop`.
            for possible in possible_renames {
                let PossibleRename { table, from, to } = &possible;
                if drops.iter().any(|(drop_table, column)| drop_table == table && column == from) {
                    continue;
                }
                let unresolved = || {
                    usage(format!(
                        "`{table}.{from}` went and `{table}.{to}` came: pass \
                         `--rename {table}.{from}:{to}` to keep its data, or \
                         `--drop {table}.{from}` to drop it; nothing was written"
                    ))
                };
                if *no_prompt {
                    return Err(unresolved());
                }
                print!(
                    "db: did `{table}.{from}` become `{to}`? A rename keeps its data; otherwise it is dropped. [y/n] "
                );
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a prompt that cannot be flushed to the terminal is not worth failing the command for"
                )]
                let _ = std::io::stdout().flush();
                let mut answer = String::new();
                stdin.lock().read_line(&mut answer).map_err(io("read the answer".into()))?;
                match answer.trim().to_ascii_lowercase().as_str() {
                    "y" | "yes" => confirmed.push(possible),
                    "n" | "no" => {}
                    // No answer (the end of input) is neither.
                    _ => return Err(unresolved()),
                }
            }
            let plan = diff(&current, &desired, &confirmed).map_err(usage)?;
            if plan.is_empty() {
                println!("db: the model and the migrations agree; nothing to write");
                return Ok(());
            }
            let migration = Migration {
                name: format!("{:04}_{name}", next_number(&history)),
                up: plan.up,
                down: plan.down,
            };
            write_pair(&directory, &migration)
        }
        DbCommand::Migrate { database, dry_run, create } => {
            let migrations = Migrations::from_dir(&directory)
                .map_err(io(format!("read {}", directory.display())))?;
            let mut connection = if *dry_run && *create && !database.exists() {
                // A dry run makes nothing: a new database is an empty one.
                Connection::open_in_memory().map_err(usage)?
            } else {
                open(database, *create, " (pass --create to make a new database)")?
            };
            if *dry_run {
                for migration in migrations.pending(&connection).map_err(usage)? {
                    println!("db: would apply {}\n{}", migration.name, migration.up);
                }
                return Ok(());
            }
            for name in migrations.apply(&mut connection).map_err(usage)? {
                println!("db: applied {name}");
            }
            Ok(())
        }
        // `to` is `None` only with `--all`: the parser refuses neither.
        DbCommand::Rollback { database, to, dry_run, .. } => {
            let migrations = Migrations::from_dir(&directory)
                .map_err(io(format!("read {}", directory.display())))?;
            let mut connection = open(database, false, "")?;
            if *dry_run {
                // Never committed: reading the plan makes the bookkeeping
                // table where there is none.
                let looking = connection.transaction().map_err(usage)?;
                for migration in migrations.reversing(&looking, to.as_deref()).map_err(usage)? {
                    println!("db: would reverse {}\n{}", migration.name, migration.down);
                }
                return Ok(());
            }
            for name in migrations.rollback(&mut connection, to.as_deref()).map_err(usage)? {
                println!("db: reversed {name}");
            }
            Ok(())
        }
        DbCommand::Squash => {
            let migrations = Migrations::from_dir(&directory)
                .map_err(io(format!("read {}", directory.display())))?;
            // L10-F18: the result keeps the newest name, which every
            // database already at the newest has recorded, so squashing
            // rewrites no history a deployed database relies on. One that
            // is behind is refused by `migrate` (its tables exist); bring
            // it to the newest with the kept history first.
            let newest = migrations
                .0
                .last()
                .ok_or_else(|| usage("there are no migrations to squash"))?
                .name
                .clone();
            let squashed = squash(&migrations, &newest).map_err(usage)?;
            let old = directory.with_file_name("migrations.before-squash");
            std::fs::rename(&directory, &old)
                .map_err(io(format!("move {}", directory.display())))?;
            println!("db: the previous history is kept in {}", old.display());
            write_pair(&directory, &squashed)
        }
        DbCommand::GrantAdmin { database, name } => {
            let connection = open(database, false, "")?;
            // L10-F6: one statement, so two grants cannot both be first.
            let granted = connection
                .execute(
                    "UPDATE accounts SET admin = 1 WHERE name = ?1 \
                     AND NOT EXISTS (SELECT 1 FROM accounts WHERE admin)",
                    [name],
                )
                .map_err(|error| {
                    usage(format!(
                        "{}: {error} (is it the auth kit's database?)",
                        database.display()
                    ))
                })?;
            if granted == 1 {
                println!("db: {name} administers {}", database.display());
                return Ok(());
            }
            let exists = connection
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM accounts WHERE name = ?1)",
                    [name],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(usage)?;
            Err(usage(if exists {
                "an administrator already exists; nothing was changed (an administrator grants \
                 others on /admin)"
                    .to_owned()
            } else {
                format!("no account is named {name:?}; nothing was changed (it signs up first)")
            }))
        }
    }
}

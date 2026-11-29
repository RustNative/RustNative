//! Accounts: sign-up, sign-in, sign-out, and who is signed in — generated
//! by `rustnative generate kit auth` (`PLAN.md` Milestone 52, `C57-3`).
//! It is ordinary code in your project: change it as you need.
//!
//! - Passwords are hashed with Argon2id; a name is taken once.
//! - The session lives in a sealed cookie; every change needs the
//!   request-forgery token, as every unsafe request does. Signing in
//!   issues a new session id, and signing out revokes the old one, so a
//!   copy of the cookie stops working too.
//! - Signing up never makes an administrator. Grant the first one from
//!   the command line, once: `rustnative db grant-admin <database> <name>`;
//!   an administrator grants others on `/admin`.
//! - `/auth/me` is for signed-in accounts only.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustnative_server::auth::password;
use rustnative_server::auth::session::{Session, SessionInfo, Sessions};
use rustnative_server::auth::{Authentication, PRINCIPAL_KEY, Principal};
use rustnative_server::config::Secret;
use rustnative_server::db::{Db, DbError, rusqlite};
use rustnative_server::{Json, ServerApp, ServerError, State, get, post};
use serde::{Deserialize, Serialize};

/// How long a session lasts after its last change.
const LIFETIME: Duration = Duration::from_secs(12 * 3600);

/// A signed-in account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// Its id.
    pub id: i64,
    /// Its name.
    pub name: String,
    /// Whether it administered the application when it signed in. The
    /// admin kit's policy reads the database instead, so a grant or a
    /// demotion counts from the next request.
    pub admin: bool,
}

/// What sign-up and sign-in send.
#[derive(Debug, Clone, Deserialize)]
pub struct Credentials {
    /// The account's name.
    pub name: String,
    /// Its password.
    pub password: String,
}

/// Creates the accounts table, and the record of signed-out sessions, if
/// they are missing.
///
/// # Errors
///
/// The database refused.
pub fn migrate(db: &Db) -> Result<(), DbError> {
    db.get().execute_batch(
        "CREATE TABLE IF NOT EXISTS accounts (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            password_hash TEXT NOT NULL,
            admin INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS signed_out (
            session TEXT PRIMARY KEY NOT NULL,
            until INTEGER NOT NULL
        );",
    )?;
    Ok(())
}

/// A hash that matches no password, verified for an unknown name so that
/// it takes as long to answer as a known one.
fn unknown_name_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| password::hash("no account has this password").unwrap_or_default())
}

async fn sign_up(
    session: Session,
    State(db): State<Db>,
    Json(credentials): Json<Credentials>,
) -> Result<Json<Account>, ServerError> {
    let name = credentials.name.trim().to_owned();
    if name.is_empty() {
        return Err(ServerError::bad_request("An account needs a name"));
    }
    if credentials.password.chars().count() < 8 {
        return Err(ServerError::bad_request("A password needs at least 8 characters"));
    }
    let hash = password::hash(&credentials.password).map_err(ServerError::internal)?;
    let stored = name.clone();
    let id = db
        .run(move |connection| {
            // No account administers by signing up; see the module notes.
            connection.execute(
                "INSERT INTO accounts (name, password_hash) VALUES (?1, ?2)",
                (&stored, &hash),
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
        .map_err(|error| match error {
            DbError::Sqlite(rusqlite::Error::SqliteFailure(failure, _))
                if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                ServerError::bad_request("That name is taken")
            }
            other => ServerError::from(other),
        })?;
    let account = Account { id, name, admin: false };
    session.renew();
    session.set(PRINCIPAL_KEY, &account);
    Ok(Json(account))
}

async fn sign_in(
    session: Session,
    State(db): State<Db>,
    Json(credentials): Json<Credentials>,
) -> Result<Json<Account>, ServerError> {
    let name = credentials.name.trim().to_owned();
    let row: Option<(i64, String, bool)> = db
        .get()
        .query_row(
            "SELECT id, password_hash, admin FROM accounts WHERE name = ?1",
            [&name],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok();
    // The same answer, after the same work, for an unknown name and a
    // wrong password.
    let Some((id, hash, admin)) = row else {
        let _ = password::verify(&credentials.password, unknown_name_hash());
        return Err(ServerError::unauthorized());
    };
    if !password::verify(&credentials.password, &hash) {
        return Err(ServerError::unauthorized());
    }
    let account = Account { id, name, admin };
    // A new id: one seen before signing in is not the one signed in.
    session.renew();
    session.set(PRINCIPAL_KEY, &account);
    Ok(Json(account))
}

async fn sign_out(session: Session, State(db): State<Db>) -> Result<Json<bool>, ServerError> {
    let id = session.id();
    if !id.is_empty() {
        // Remembered for as long as the cookie could last, so a copy of
        // it is refused too.
        let until = i64::try_from(LIFETIME.as_secs()).unwrap_or(i64::MAX);
        db.run(move |connection| {
            connection.execute("DELETE FROM signed_out WHERE until < unixepoch()", [])?;
            connection.execute(
                "INSERT OR REPLACE INTO signed_out (session, until) VALUES (?1, unixepoch() + ?2)",
                (&id, until),
            )?;
            Ok(())
        })
        .await
        .map_err(ServerError::from)?;
    }
    session.clear();
    Ok(Json(true))
}

async fn me(Principal(account): Principal<Account>) -> Json<Account> {
    Json(account)
}

/// Whether a session was signed out. A database error counts as yes.
fn signed_out(db: &Db, session: &SessionInfo) -> bool {
    session.values.contains_key(PRINCIPAL_KEY)
        && db
            .get()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM signed_out WHERE session = ?1)",
                [&session.id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap_or(true)
}

/// Adds sessions and the account routes to `app`, sealing sessions with
/// `key` (32 bytes from your secrets, never from source).
#[must_use]
pub fn routes(app: ServerApp, db: &Db, key: [u8; 32]) -> ServerApp {
    let revocations = db.clone();
    let (before, after) = Sessions::new(&Secret::new(key), LIFETIME)
        .with_revocation(Arc::new(move |session: &SessionInfo| signed_out(&revocations, session)))
        .middleware();
    app.state(db.clone())
        .before(before)
        .after(after)
        .before(Authentication::<Account>::sessions().middleware())
        .route("/auth/sign-up", post(sign_up).public())
        .route("/auth/sign-in", post(sign_in).public())
        .route("/auth/sign-out", post(sign_out).public())
        .route("/auth/me", get(me).signed_in::<Account>())
}

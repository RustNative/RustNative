//! Accounts: sign-up, sign-in, sign-out, and who is signed in — generated
//! by `rustnative generate kit auth` (`PLAN.md` Milestone 52, `C57-3`).
//! It is ordinary code in your project: change it as you need.
//!
//! - Passwords are hashed with Argon2id; a name is taken once.
//! - The session lives in a sealed cookie; every change needs the
//!   request-forgery token, as every unsafe request does. Signing in
//!   issues a new session id, and signing out (or signing in again)
//!   revokes the old one, so a copy of the cookie stops working too.
//! - Every request checks the signed-in account against the database: a
//!   deleted account's sessions end at once, and account ids are never
//!   reused, so nothing of a deleted account passes to a new one.
//! - Signing up never makes an administrator. Grant the first one from
//!   the command line, once: `rustnative db grant-admin <database> <name>`;
//!   an administrator grants others on `/admin`.
//! - `/auth/me` is for signed-in accounts only.

use std::sync::Arc;
use std::time::Duration;

use rustnative_server::app::Before;
use rustnative_server::auth::password;
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::auth::{Authentication, PRINCIPAL_KEY, Principal};
use rustnative_server::config::Secret;
use rustnative_server::db::{Db, DbError, rusqlite};
use rustnative_server::{Json, RequestContext, ServerApp, ServerError, State, get, post};
use serde::{Deserialize, Serialize};

/// How long a session lasts after its last change.
const LIFETIME: Duration = Duration::from_secs(12 * 3600);

/// A well-formed Argon2id hash with the parameters `password::hash` uses
/// (m=19456, t=2, p=1) that matches no password. It is verified for an
/// unknown name, so that answering takes as long as for a known one; keep
/// its parameters equal to your hashes'.
const UNKNOWN_NAME_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$bm8gYWNjb3VudCBoYXMgdGhpcw$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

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
/// they are missing. `AUTOINCREMENT` keeps a deleted account's id from
/// being given to a new one.
///
/// # Errors
///
/// The database refused.
pub fn migrate(db: &Db) -> Result<(), DbError> {
    db.get().execute_batch(
        "CREATE TABLE IF NOT EXISTS accounts (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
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

/// Records `session` as signed out for as long as its cookie could last,
/// so a copy of the cookie is refused too.
async fn revoke(db: &Db, session: String) -> Result<(), ServerError> {
    if session.is_empty() {
        return Ok(());
    }
    let until = i64::try_from(LIFETIME.as_secs()).unwrap_or(i64::MAX);
    db.run(move |connection| {
        connection.execute("DELETE FROM signed_out WHERE until < unixepoch()", [])?;
        connection.execute(
            "INSERT OR REPLACE INTO signed_out (session, until) VALUES (?1, unixepoch() + ?2)",
            (&session, until),
        )?;
        Ok(())
    })
    .await
    .map_err(ServerError::from)
}

/// Signs `account` in on a new session id, first revoking the old id if
/// it was already signed in.
async fn begin(session: &Session, db: &Db, account: &Account) -> Result<(), ServerError> {
    if session.get::<Account>(PRINCIPAL_KEY).is_some() {
        revoke(db, session.id()).await?;
    }
    // A new id: one seen before signing in is not the one signed in.
    session.renew();
    session.set(PRINCIPAL_KEY, account);
    Ok(())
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
    begin(&session, &db, &account).await?;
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
        #[expect(
            clippy::let_underscore_must_use,
            reason = "checked only to spend the same time as for a known name; the answer means nothing"
        )]
        let _ = password::verify(&credentials.password, UNKNOWN_NAME_HASH);
        return Err(ServerError::unauthorized());
    };
    if !password::verify(&credentials.password, &hash) {
        return Err(ServerError::unauthorized());
    }
    let account = Account { id, name, admin };
    begin(&session, &db, &account).await?;
    Ok(Json(account))
}

async fn sign_out(session: Session, State(db): State<Db>) -> Result<Json<bool>, ServerError> {
    revoke(&db, session.id()).await?;
    session.clear();
    Ok(Json(true))
}

async fn me(Principal(account): Principal<Account>) -> Json<Account> {
    Json(account)
}

/// Ends a signed-in session that is no longer good, before anything reads
/// its account: one that was signed out, or whose account is gone or is
/// not the one it signed in as. A database error ends it too.
///
/// ponytail: one blocking SQLite read per signed-in request on the async
/// thread (as in the admin kit's `Admins`), a primary-key lookup on the
/// pool. Past a few thousand signed-in requests a second, cache the answer
/// per session for a few seconds, or move the read into `Db::run`.
fn current_sessions(db: Db) -> Before {
    Arc::new(move |request: &mut RequestContext| {
        let Some(session) = request.value::<Session>() else { return Ok(()) };
        let Some(account) = session.get::<Account>(PRINCIPAL_KEY) else { return Ok(()) };
        let good = db
            .get()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM accounts WHERE id = ?1 AND name = ?2)
                    AND NOT EXISTS (SELECT 1 FROM signed_out WHERE session = ?3)",
                (account.id, &account.name, session.id()),
                |row| row.get::<_, bool>(0),
            )
            .unwrap_or(false);
        if !good {
            session.clear();
        }
        Ok(())
    })
}

/// Adds sessions and the account routes to `app`, sealing sessions with
/// `key` (32 bytes from your secrets, never from source).
#[must_use]
pub fn routes(app: ServerApp, db: &Db, key: [u8; 32]) -> ServerApp {
    let (before, after) = Sessions::new(&Secret::new(key), LIFETIME).middleware();
    app.state(db.clone())
        .before(before)
        .after(after)
        .before(current_sessions(db.clone()))
        .before(Authentication::<Account>::sessions().middleware())
        .route("/auth/sign-up", post(sign_up).public())
        .route("/auth/sign-in", post(sign_in).public())
        .route("/auth/sign-out", post(sign_out).public())
        .route("/auth/me", get(me).signed_in::<Account>())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The algorithm, version, and parameters: everything before the salt.
    fn parameters(hash: &str) -> String {
        hash.split('$').take(4).collect::<Vec<_>>().join("$")
    }

    // L10-F6 (re-review 4): the dummy hash costs what a real one does, so
    // `password::hash` changing its parameters fails here, not silently.
    #[test]
    fn the_unknown_name_hash_has_the_parameters_real_hashes_use() {
        let real = password::hash("x").unwrap_or_default();
        assert!(real.starts_with("$argon2id$"), "{real}");
        assert_eq!(parameters(UNKNOWN_NAME_HASH), parameters(&real));
    }
}

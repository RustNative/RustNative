//! The feature kits `rustnative generate kit` writes (`PLAN.md` Milestone
//! 52, `C57-3`), compiled and exercised as generated: an account signs up,
//! signs in, and is seen; no account administers until the command line
//! grants it; a purchase is validated before its entitlement is recorded,
//! for the account signed in.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::{Duration, Instant};

use bytes::Bytes;
use kits::{admin, auth, commerce};
use rustnative_core::product::Product;
use rustnative_server::db::Db;
use rustnative_server::{AppService, ServerApp};

struct Browser {
    service: AppService,
    cookies: Vec<(String, String)>,
}

impl Browser {
    /// A browser that has loaded a page, so it holds the request-forgery
    /// cookie a form would send back.
    async fn new(service: AppService) -> Self {
        let mut browser = Self { service, cookies: Vec::new() };
        browser.send("GET", "/store/products", None).await;
        browser
    }

    fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn csrf(&self) -> String {
        self.cookies
            .iter()
            .find(|(name, _)| name == "__Host-csrf")
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    }

    async fn send(
        &mut self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> (u16, String) {
        let mut request = http::Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", self.cookie_header());
        if body.is_some() {
            request = request
                .header("content-type", "application/json")
                .header("x-csrf-token", self.csrf());
        }
        let body = body.map_or_else(Bytes::new, |body| Bytes::from(body.to_string()));
        let response = self.service.handle(request.body(body).unwrap(), None).await;
        for value in response.headers().get_all("set-cookie") {
            let pair = value.to_str().unwrap().split(';').next().unwrap();
            let (name, value) = pair.split_once('=').unwrap();
            self.cookies.retain(|(existing, _)| existing != name);
            if !value.is_empty() {
                self.cookies.push((name.to_owned(), value.to_owned()));
            }
        }
        (response.status().as_u16(), String::from_utf8(response.body().to_vec()).unwrap())
    }
}

/// What `rustnative db grant-admin` and a demotion on `/admin` do.
fn set_admin(db: &Db, name: &str, admin: bool) {
    db.writer()
        .unwrap()
        .execute("UPDATE accounts SET admin = ?1 WHERE name = ?2", (admin, name))
        .unwrap();
}

async fn sign_up(service: &AppService, name: &str, password: &str) -> Browser {
    let mut browser = Browser::new(service.clone()).await;
    let (status, body) = browser
        .send(
            "POST",
            "/auth/sign-up",
            Some(serde_json::json!({ "name": name, "password": password })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    browser
}

fn server(name: &str) -> (AppService, Db) {
    let db = Db::memory(name, 2).unwrap();
    auth::migrate(&db).unwrap();
    commerce::migrate(&db).unwrap();
    let store = commerce::Store::new(vec![Product {
        id: "pro".into(),
        title: "Pro".into(),
        price: "$5".into(),
        subscription: true,
    }]);
    let app = auth::routes(ServerApp::new(), &db, [7; 32]).unwrap();
    let app = admin::routes(app, &db).unwrap();
    let app = commerce::routes(app, &db, store);
    (app.into_service(), db)
}

#[tokio::test]
async fn an_account_signs_up_signs_in_and_signs_out() {
    let (service, _) = server("kit-auth");
    let mut browser = Browser::new(service).await;
    assert_eq!(browser.send("GET", "/auth/me", None).await.0, 401, "no one is signed in");

    let credentials = serde_json::json!({ "name": "ada", "password": "analytical engine" });
    assert_eq!(
        browser
            .send(
                "POST",
                "/auth/sign-up",
                Some(serde_json::json!({ "name": "ada", "password": "short" }))
            )
            .await
            .0,
        400
    );
    let (status, body) = browser.send("POST", "/auth/sign-up", Some(credentials.clone())).await;
    assert_eq!(status, 200, "{body}");
    // L10-F6: signing up first grants nothing.
    assert!(body.contains("\"admin\":false"), "no account administers by signing up: {body}");
    assert_eq!(
        browser.send("POST", "/auth/sign-up", Some(credentials.clone())).await.0,
        400,
        "a name is taken once"
    );
    assert!(browser.send("GET", "/auth/me", None).await.1.contains("\"name\":\"ada\""));

    // L10-F6: a copy of the cookie taken before signing out stops working.
    let mut copy = Browser { service: browser.service.clone(), cookies: browser.cookies.clone() };
    browser.send("POST", "/auth/sign-out", Some(serde_json::json!(null))).await;
    assert_eq!(browser.send("GET", "/auth/me", None).await.0, 401, "signed out");
    assert_eq!(copy.send("GET", "/auth/me", None).await.0, 401, "the copied cookie is revoked");
    let wrong = serde_json::json!({ "name": "ada", "password": "difference engine" });
    assert_eq!(browser.send("POST", "/auth/sign-in", Some(wrong)).await.0, 401);
    assert_eq!(browser.send("POST", "/auth/sign-in", Some(credentials)).await.0, 200);
    assert_eq!(browser.send("GET", "/auth/me", None).await.0, 200);
}

#[tokio::test]
async fn only_administrators_reach_the_admin_surface() {
    let (service, db) = server("kit-admin");
    let mut ada = sign_up(&service, "ada", "analytical engine").await;
    let mut grace = sign_up(&service, "grace", "compilers!").await;
    // L10-F6: the first account to sign up is not an administrator.
    assert_eq!(ada.send("GET", "/admin", None).await.0, 403);

    set_admin(&db, "ada", true);
    // The grant counts from the next request: the policy reads the
    // database, not the session's copy.
    let (status, page) = ada.send("GET", "/admin", None).await;
    assert_eq!(status, 200);
    assert!(page.contains("accounts"), "the admin surface lists the tables");
    assert_eq!(grace.send("GET", "/admin", None).await.0, 403);

    // L10-F6: a demotion takes effect on the next request, not in 12 hours.
    set_admin(&db, "ada", false);
    assert_eq!(ada.send("GET", "/admin", None).await.0, 403);
}

#[tokio::test]
async fn a_purchase_is_validated_before_it_is_owned() {
    let (service, _) = server("kit-commerce");
    let mut stranger = Browser::new(service.clone()).await;
    let (_, products) = stranger.send("GET", "/store/products", None).await;
    assert!(products.contains("\"pro\""), "{products}");
    // L10-F7: buying and listing need an account, and are that account's.
    assert_eq!(
        stranger.send("POST", "/store/checkout", Some(serde_json::json!("pro"))).await.0,
        401
    );
    assert_eq!(stranger.send("GET", "/store/owned", None).await.0, 401);

    let mut ada = sign_up(&service, "ada", "analytical engine").await;
    let (status, receipt) =
        ada.send("POST", "/store/checkout", Some(serde_json::json!("pro"))).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(
        ada.send("POST", "/store/checkout", Some(serde_json::json!("free-lunch"))).await.0,
        400
    );
    assert_eq!(ada.send("GET", "/store/owned", None).await.1, "[\"pro\"]");
    let mut grace = sign_up(&service, "grace", "compilers!").await;
    assert_eq!(grace.send("GET", "/store/owned", None).await.1, "[]");
}

fn id_of(body: &str) -> i64 {
    serde_json::from_str::<serde_json::Value>(body).unwrap()["id"].as_i64().unwrap()
}

// L10-F6 (review 1): a deleted account's cookie ends, and its id is never
// given to the next account, so nothing of the old one passes to it.
#[tokio::test]
async fn a_deleted_account_is_signed_out_and_its_id_is_never_reused() {
    let (service, db) = server("kit-deleted");
    let _ = sign_up(&service, "grace", "compilers!").await;
    let mut ada = sign_up(&service, "ada", "analytical engine").await;
    let (_, me) = ada.send("GET", "/auth/me", None).await;
    let first = id_of(&me);
    assert_eq!(ada.send("POST", "/store/checkout", Some(serde_json::json!("pro"))).await.0, 200);

    db.writer().unwrap().execute("DELETE FROM accounts WHERE name = 'ada'", []).unwrap();
    assert_eq!(ada.send("GET", "/auth/me", None).await.0, 401, "the deleted account's cookie ends");
    let entitlements: i64 = db
        .get()
        .unwrap()
        .query_row("SELECT count(*) FROM entitlements", [], |row| row.get(0))
        .unwrap();
    assert_eq!(entitlements, 0, "its entitlements go with it");

    let mut next = Browser::new(service.clone()).await;
    let (status, body) = next
        .send(
            "POST",
            "/auth/sign-up",
            Some(serde_json::json!({ "name": "lin", "password": "a new account" })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_ne!(id_of(&body), first, "a deleted id is not reused");
    assert_eq!(next.send("GET", "/store/owned", None).await.1, "[]");
    assert_eq!(ada.send("GET", "/store/owned", None).await.0, 401);
}

// U47 re-review R11: a database that failed was read as "signed out" and as
// "no such account".
#[tokio::test]
async fn a_failing_database_is_an_error_not_a_sign_out_or_an_unknown_name() {
    let (service, db) = server("kit-failing");
    let mut ada = sign_up(&service, "ada", "analytical engine").await;
    let mut other = Browser::new(service.clone()).await;
    let alter = |sql: &str| db.writer().unwrap().execute_batch(sql).unwrap();

    alter("ALTER TABLE accounts RENAME TO gone");
    assert_eq!(ada.send("GET", "/auth/me", None).await.0, 500, "told of a sign-out");
    let credentials = serde_json::json!({ "name": "ada", "password": "analytical engine" });
    let (status, _) = other.send("POST", "/auth/sign-in", Some(credentials.clone())).await;
    assert_eq!(status, 500, "told of an unknown name");

    alter("ALTER TABLE gone RENAME TO accounts");
    assert_eq!(ada.send("GET", "/auth/me", None).await.0, 200, "the session stayed");
    assert_eq!(other.send("POST", "/auth/sign-in", Some(credentials)).await.0, 200);
}

// U47 re-review R11: who administers cannot be read, so no one does.
#[tokio::test]
async fn no_one_administers_while_the_database_cannot_say_who_does() {
    let (service, db) = server("kit-admin-unread");
    let mut ada = sign_up(&service, "ada", "analytical engine").await;
    set_admin(&db, "ada", true);
    // Only the policy reads this column: the session is still good.
    let alter = |sql: &str| db.writer().unwrap().execute_batch(sql).unwrap();
    alter("ALTER TABLE accounts RENAME COLUMN admin TO unread");
    assert_eq!(ada.send("GET", "/auth/me", None).await.0, 200, "still signed in");
    assert_eq!(ada.send("GET", "/admin", None).await.0, 403, "an error let them in");
    alter("ALTER TABLE accounts RENAME COLUMN unread TO admin");
    assert_eq!(ada.send("GET", "/admin", None).await.0, 200);
}

// U47 re-review R11: it was served, with no tables.
#[test]
fn no_admin_surface_is_made_over_a_database_that_cannot_be_read() {
    let db = Db::memory("kit-admin-fails", 1).unwrap();
    auth::migrate(&db).unwrap();
    let app = auth::routes(ServerApp::new(), &db, [7; 32]).unwrap();
    // Every connection there may be is in use.
    let held: Vec<_> = std::iter::from_fn(|| db.get().ok()).collect();
    assert!(admin::routes(app, &db).is_err(), "an admin surface with no tables");
    drop(held);

    // There is a connection, and another one's open change of the schema
    // keeps it from reading the tables.
    let db = Db::memory("kit-admin-locked", 2).unwrap();
    auth::migrate(&db).unwrap();
    let app = || auth::routes(ServerApp::new(), &db, [7; 32]).unwrap();
    let (first, second) = (app(), app());
    let writer = db.writer().unwrap();
    writer.execute_batch("BEGIN; CREATE TABLE held (x)").unwrap();
    assert!(db.get().is_ok(), "there is a connection");
    assert!(admin::routes(first, &db).is_err(), "an admin surface over tables no one read");
    drop(writer);
    assert!(admin::routes(second, &db).is_ok());
}

// L10-F6 (review 5): signing in as someone else revokes the session that
// was signed in before, so a copy of it stops working.
#[tokio::test]
async fn signing_in_again_revokes_the_previous_session() {
    let (service, _) = server("kit-switch");
    let _ = sign_up(&service, "grace", "compilers!").await;
    let mut ada = sign_up(&service, "ada", "analytical engine").await;
    let mut copy = Browser { service: ada.service.clone(), cookies: ada.cookies.clone() };
    let grace = serde_json::json!({ "name": "grace", "password": "compilers!" });
    assert_eq!(ada.send("POST", "/auth/sign-in", Some(grace)).await.0, 200);
    assert!(ada.send("GET", "/auth/me", None).await.1.contains("\"grace\""));
    assert_eq!(copy.send("GET", "/auth/me", None).await.0, 401, "ada's old session is revoked");
}

// L10-F6 (review 2): an unknown name is answered after the same Argon2
// work as a wrong password. Before the fix it was about 1000 times faster.
// The two alternate in one loop, so drift in the machine's load falls on
// both, and the minimum of each keeps scheduling noise out.
#[tokio::test]
async fn an_unknown_name_takes_as_long_as_a_wrong_password() {
    let (service, _) = server("kit-timing");
    let mut browser = sign_up(&service, "ada", "analytical engine").await;
    let (mut wrong_password, mut unknown_name) = (Duration::MAX, Duration::MAX);
    for _ in 0..5 {
        wrong_password = wrong_password.min(refusal(&mut browser, "ada").await);
        unknown_name = unknown_name.min(refusal(&mut browser, "nobody").await);
    }
    assert!(
        unknown_name * 4 >= wrong_password,
        "unknown name {unknown_name:?}, wrong password {wrong_password:?}"
    );
}

/// How long a refused sign-in as `name` takes.
async fn refusal(browser: &mut Browser, name: &str) -> Duration {
    let started = Instant::now();
    let (status, _) = browser
        .send(
            "POST",
            "/auth/sign-in",
            Some(serde_json::json!({ "name": name, "password": "wrong password" })),
        )
        .await;
    assert_eq!(status, 401);
    started.elapsed()
}

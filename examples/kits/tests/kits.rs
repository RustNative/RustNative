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
    db.get().execute("UPDATE accounts SET admin = ?1 WHERE name = ?2", (admin, name)).unwrap();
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
    let app = auth::routes(ServerApp::new(), &db, [7; 32]);
    let app = admin::routes(app, &db);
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

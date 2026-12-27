//! Task 8.1 E4: every server function of this application asks who is
//! calling and for the forgery token. And a sign-in says when the database
//! failed.

#![cfg(feature = "server")]
#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use web_notes::{Data, User, app};

#[tokio::test]
async fn every_server_function_asks_who_is_calling_and_for_the_forgery_token() {
    use rustnative_server::auth::session::Session;

    let data = Data::Remote { base: "http://127.0.0.1:9".into(), key: String::new() };
    let app = app(data, [4; 32]);
    let functions: Vec<(String, &str)> = app
        .routes()
        .into_iter()
        .filter(|route| {
            route.pattern.starts_with("/_fn/") || route.pattern.starts_with("/_component/")
        })
        .map(|route| (route.pattern, route.access))
        .collect();
    assert_eq!(functions.len(), 1, "a function added here is listed here: {functions:?}");
    let (path, access) = &functions[0];
    assert_ne!(*access, "public");

    let post = |session: Option<&str>| {
        let cookie =
            session.map_or_else(|| "__Host-csrf=t".to_owned(), |s| format!("__Host-csrf=t; {s}"));
        let request = http::Request::post(path.as_str())
            .header("content-type", "application/json")
            .header("cookie", cookie);
        let request = if session.is_none() { request.header("x-csrf-token", "t") } else { request };
        request.body("".into()).unwrap()
    };
    // A session as this application seals it, made by a route of the test.
    let service = app
        .route(
            "/test/sign-in",
            rustnative_server::get(|session: Session| async move {
                session.sign_in(&User { id: 1, name: "ada".into() });
                "signed in"
            })
            .public(),
        )
        .into_service();
    let request = http::Request::get("/test/sign-in").body("".into()).unwrap();
    let signed_in = service.handle(request, None).await;
    let session = signed_in.headers().get_all("set-cookie").iter();
    let session = session
        .filter_map(|value| value.to_str().unwrap().split(';').next())
        .find(|cookie| cookie.starts_with("__Host-session="))
        .unwrap();

    assert_eq!(service.handle(post(None), None).await.status(), 401, "nobody signed in");
    assert_eq!(service.handle(post(Some(session)), None).await.status(), 403, "no token");
}

// U47 re-review R11: a database that failed was read as "no such user".
#[tokio::test]
async fn a_failing_database_is_an_error_not_an_unknown_name() {
    let local = web_notes::local::Local::open(":memory:").unwrap();
    let db = local.db.clone();
    let service = app(Data::Local(local), [4; 32]).into_service();
    for (sql, status, location) in [
        ("", 303, Some("/")),
        ("ALTER TABLE users RENAME TO gone", 500, None),
        ("ALTER TABLE gone RENAME TO users", 303, Some("/")),
    ] {
        db.blocking_writer().unwrap().execute_batch(sql).unwrap();
        let request = http::Request::post("/sign-in")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("cookie", "__Host-csrf=t")
            .body("name=ada&password=analytical+engine&_csrf=t".into())
            .unwrap();
        let response = service.handle(request, None).await;
        let to = response.headers().get("location").map(|at| at.to_str().unwrap());
        assert_eq!((response.status().as_u16(), to), (status, location), "after {sql:?}");
    }
}

/// L6-F28: the sign-in page showed the password as it was typed.
#[tokio::test]
async fn the_sign_in_page_asks_for_the_password_in_a_password_input() {
    let data = Data::Remote { base: "http://127.0.0.1:9".into(), key: String::new() };
    let service = app(data, [4; 32]).into_service();
    let request = http::Request::get("/").body("".into()).unwrap();
    let response = service.handle(request, None).await;
    let page = String::from_utf8(response.body().to_vec()).unwrap();
    let input = page
        .split("<input ")
        .filter_map(|rest| rest.split('>').next())
        .find(|input| input.contains("name=\"password\""))
        .unwrap();
    assert!(input.contains("type=\"password\""), "{input}");
}

#[test]
fn credentials_print_no_password() {
    let credentials = web_notes::Credentials { name: "ada".into(), password: "hunter2".into() };
    let printed = format!("{credentials:?}");
    assert!(printed.contains("ada") && !printed.contains("hunter2"), "{printed}");
}

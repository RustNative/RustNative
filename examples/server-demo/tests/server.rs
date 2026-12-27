//! The notes server end to end (`PLAN.md` Milestone 49's "done when"):
//! authenticated, database-backed, job-processing traffic, through the
//! same typed functions the Windows client calls, and the same view
//! served as a page. The published API contract must hold.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use bytes::Bytes;
use notes_shared::{CreateNote, Credentials, ListNotes, NewNote, NoteSummary, SignIn};
use rustnative_core::server_fn::{ServerFnError, call, fetch_component};
use rustnative_core::{HttpRequest, HttpService, Node};
use rustnative_server::db::Db;
use rustnative_server::jobs::Jobs;
use rustnative_server::local::InProcess;
use rustnative_server::openapi::breaking_changes;
use server_demo::{IndexNote, app, database};

const BASE: &str = "https://notes.example.com";

fn server(name: &str) -> (InProcess, Jobs) {
    let db = Db::memory(name, 2).unwrap();
    database(&db).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<IndexNote>();
    (InProcess(app(&db, &jobs, [4; 32]).unwrap().into_service()), jobs)
}

async fn token(http: &InProcess, name: &str, password: &str) -> Result<String, ServerFnError> {
    call::<SignIn>(http, BASE, &Credentials { name: name.into(), password: password.into() }, &[])
        .await
}

#[tokio::test]
async fn a_signed_in_client_writes_notes_that_jobs_index() {
    let (http, jobs) = server("notes-flow");
    assert!(matches!(
        token(&http, "ada", "wrong").await,
        Err(ServerFnError::Server { status: 401, .. })
    ));
    assert!(matches!(
        call::<ListNotes>(&http, BASE, &(), &[]).await,
        Err(ServerFnError::Server { status: 401, .. })
    ));

    let bearer = format!("Bearer {}", token(&http, "grace", "compiler").await.unwrap());
    let auth = [("authorization", bearer.as_str())];
    let note = call::<CreateNote>(&http, BASE, &NewNote { title: "Buy milk".into() }, &auth)
        .await
        .unwrap();
    assert!(!note.indexed);
    assert!(call::<CreateNote>(&http, BASE, &NewNote { title: " ".into() }, &auth).await.is_err());

    jobs.work_until_idle().await.unwrap();
    let notes = call::<ListNotes>(&http, BASE, &(), &auth).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].indexed, "the job ran");

    // Another person sees none of them.
    let ada = format!("Bearer {}", token(&http, "ada", "analytical engine").await.unwrap());
    assert_eq!(
        call::<ListNotes>(&http, BASE, &(), &[("authorization", ada.as_str())]).await.unwrap(),
        []
    );

    // The server-only component, merged as an ordinary tree.
    let summary =
        fetch_component::<NoteSummary>(&http, BASE, &"grace".to_owned(), &auth).await.unwrap();
    assert_eq!(summary, Node::label("summary", "1 notes, 1 indexed"));
}

#[tokio::test]
async fn the_browser_gets_the_same_view_as_a_page() {
    let (http, _) = server("notes-page");
    let service = http.0.clone();
    let sign_in_form =
        service.handle(http::Request::get("/").body(Bytes::new()).unwrap(), None).await;
    let cookie = sign_in_form.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let csrf = cookie.trim_start_matches("__Host-csrf=").to_owned();

    let signed_in = service
        .handle(
            http::Request::post("/sign-in")
                .header("cookie", &cookie)
                .body(Bytes::from(format!("name=ada&password=analytical+engine&_csrf={csrf}")))
                .unwrap(),
            None,
        )
        .await;
    assert_eq!(signed_in.status(), http::StatusCode::SEE_OTHER);
    let session = signed_in
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|value| value.starts_with("__Host-session="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let page = service
        .handle(
            http::Request::get("/")
                .header("cookie", format!("{cookie}; {session}"))
                .body(Bytes::new())
                .unwrap(),
            None,
        )
        .await;
    let html = String::from_utf8(page.body().to_vec()).unwrap();
    assert!(html.contains("ada&#39;s notes"), "{html}");
    assert!(html.contains("<meta property=\"og:title\""), "the head is rendered");
    let csp = page.headers()["content-security-policy"].to_str().unwrap();
    let nonce = csp.split("'nonce-").nth(1).unwrap().split('\'').next().unwrap();
    assert!(
        html.contains(&format!("<style nonce=\"{nonce}\">")),
        "the page's style passes its own policy"
    );

    // The admin surface is Ada's, not Grace's.
    let admin = service
        .handle(
            http::Request::get("/admin")
                .header("cookie", format!("{cookie}; {session}"))
                .body(Bytes::new())
                .unwrap(),
            None,
        )
        .await;
    assert_eq!(admin.status(), http::StatusCode::OK);
}

#[tokio::test]
async fn the_published_api_contract_holds() {
    let db = Db::memory("notes-contract", 2).unwrap();
    database(&db).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<IndexNote>();
    let app = app(&db, &jobs, [4; 32]).unwrap();
    let current = app.openapi_document("Notes", "1.0.0");
    let http = InProcess(app.into_service());
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/api/v1.json");
    if std::env::var("RUSTNATIVE_BLESS").is_ok_and(|value| value == "1") {
        std::fs::write(path, serde_json::to_string_pretty(&current).unwrap()).unwrap();
    }
    let published: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let breaks = breaking_changes(&published, &current);
    assert!(breaks.is_empty(), "this change breaks clients of v1: {breaks:#?}");

    for (path, status) in [
        ("/healthz", 200),
        ("/readyz", 200),
        ("/sitemap.xml", 200),
        // L9-F41: no operations token, so not served.
        ("/metrics", 404),
        ("/openapi.json", 404),
    ] {
        let response = http.execute(HttpRequest::get(format!("{BASE}{path}"))).await.unwrap();
        assert_eq!(response.status(), status, "{path}");
    }
}

/// `path`, asked as a browser would: `headers`, and a JSON body.
async fn posted(http: &InProcess, path: &str, headers: &[(&str, &str)]) -> u16 {
    let request = headers
        .iter()
        .fold(http::Request::post(path), |request, (name, value)| request.header(*name, *value));
    http.0.handle(request.body(Bytes::from_static(b"null")).unwrap(), None).await.status().as_u16()
}

// U47 re-review R11: it was made, with an admin surface of no tables.
#[test]
fn no_application_is_made_over_a_database_that_cannot_be_read() {
    let db = Db::memory("notes-fails", 1).unwrap();
    database(&db).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<IndexNote>();
    // Every connection there may be is in use.
    let held: Vec<_> = std::iter::from_fn(|| db.get().ok()).collect();
    assert!(app(&db, &jobs, [4; 32]).is_err(), "an admin surface with no tables");
    drop(held);

    // There is a connection, and another one's open change of the schema
    // keeps it from reading the tables.
    let db = Db::memory("notes-locked", 2).unwrap();
    database(&db).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<IndexNote>();
    let writer = db.blocking_writer().unwrap();
    writer.execute_batch("BEGIN; CREATE TABLE held (x)").unwrap();
    assert!(db.get().is_ok(), "there is a connection");
    assert!(app(&db, &jobs, [4; 32]).is_err(), "an admin surface over tables no one read");
    drop(writer);
    assert!(app(&db, &jobs, [4; 32]).is_ok());
}

// Task 8.1 E4: every server function and component of this application is
// listed here. One is added with its protection, or this fails.
#[tokio::test]
async fn every_server_function_asks_who_is_calling_and_for_the_forgery_token() {
    let db = Db::memory("notes-functions", 2).unwrap();
    database(&db).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<IndexNote>();
    let app = app(&db, &jobs, [4; 32]).unwrap();
    let mut functions: Vec<(String, &str)> = app
        .routes()
        .into_iter()
        .filter(|route| ["/_fn/", "/_component/"].iter().any(|at| route.pattern.starts_with(at)))
        .map(|route| (route.pattern, route.access))
        .collect();
    functions.sort();
    let http = InProcess(app.into_service());

    // Ada's session, as her browser holds it.
    let token = "a-forgery-token-of-this-test";
    let csrf = format!("__Host-csrf={token}");
    let form = format!("name=ada&password=analytical+engine&_csrf={token}");
    let request = http::Request::post("/sign-in").header("cookie", &csrf).body(Bytes::from(form));
    let signed_in = http.0.handle(request.unwrap(), None).await;
    let session = signed_in.headers().get_all("set-cookie").iter();
    let session = session
        .filter_map(|value| value.to_str().unwrap().split(';').next())
        .find(|cookie| cookie.starts_with("__Host-session="))
        .unwrap();
    let browser = format!("{csrf}; {session}");

    let json = ("content-type", "application/json");
    let mut seen = Vec::new();
    for (path, access) in &functions {
        let nobody =
            posted(&http, path, &[json, ("cookie", csrf.as_str()), ("x-csrf-token", token)]).await;
        let forged = posted(&http, path, &[json, ("cookie", browser.as_str())]).await;
        // What another site's page can send without asking first.
        let plain =
            posted(&http, path, &[("content-type", "text/plain"), ("cookie", browser.as_str())])
                .await;
        assert!(matches!(plain, 403 | 415), "{path}: {plain}");
        assert_eq!(nobody == 401, *access != "public", "{path}: {nobody}");
        seen.push((path.as_str(), nobody == 401, forged == 403));
    }
    assert_eq!(
        seen,
        [
            // (path, needs someone signed in, needs the forgery token).
            // These two are `csrf_exempt`: the one reads, the other makes a
            // token from a password; neither changes anything.
            ("/_component/note-summary", true, false),
            ("/_fn/auth/sign-in", false, false),
            ("/_fn/notes/create", true, true),
            ("/_fn/notes/list", true, true),
        ]
    );
}

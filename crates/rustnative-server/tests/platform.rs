//! Typed server functions, the API schema and its contract check,
//! generated clients, web metadata, push, the admin surface, server-only
//! components, and server inspection (`PLAN.md` Milestone 49).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use base64::Engine;
use bytes::Bytes;
use hkdf::Hkdf;
use http::StatusCode;
use p256::ecdsa::signature::Verifier;
use p256::elliptic_curve::sec1::ToSec1Point;
use rustnative_core::api_schema::{ApiSchema, object};
use rustnative_core::server_fn::{
    ServerComponentDef, ServerFn, ServerFnError, call, fetch_component,
};
use rustnative_core::{HttpService, Node};
use rustnative_server::admin::Admin;
use rustnative_server::auth::session::Sessions;
use rustnative_server::auth::token::TokenSigner;
use rustnative_server::auth::{Authentication, Policy};
use rustnative_server::components::server_component;
use rustnative_server::config::Secret;
use rustnative_server::db::Db;
use rustnative_server::db::schema::Schema;
use rustnative_server::functions::server_fn;
use rustnative_server::head::{Head, Sitemap};
use rustnative_server::jobs::Jobs;
use rustnative_server::local::InProcess;
use rustnative_server::openapi::{breaking_changes, typescript_client};
use rustnative_server::push::{
    Subscription, SubscriptionKeys, Vapid, apns_request, encrypt_with, fcm_request, wns_request,
};
use rustnative_server::{RequestContext, ServerApp, ServerError};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

#[derive(Debug, Serialize, Deserialize)]
struct Add {
    a: i64,
    b: i64,
}

impl ApiSchema for Add {
    fn schema() -> serde_json::Value {
        object("Add", [("a", i64::schema(), true), ("b", i64::schema(), true)])
    }
}

struct Sum;
impl ServerFn for Sum {
    const PATH: &'static str = "math/sum";
    type Input = Add;
    type Output = i64;
}

/// A document with one operation, `POST /notes`.
fn one_operation(request: &serde_json::Value, answer: &serde_json::Value) -> serde_json::Value {
    let content = |schema: &serde_json::Value| serde_json::json!({ "application/json": { "schema": schema } });
    serde_json::json!({ "paths": { "/notes": { "post": {
        "operationId": "notes.create",
        "requestBody": { "content": content(request) },
        "responses": { "200": { "content": content(answer) } },
    } } } })
}

// L9-F25: only the top level of the answer was compared.
#[test]
fn a_break_inside_a_nested_type_is_found() {
    let text = serde_json::json!({ "type": "string" });
    let number = serde_json::json!({ "type": "integer" });
    let wrap = |inner: &serde_json::Value, required: &[&str]| {
        serde_json::json!({ "type": "object", "title": "Outer", "required": ["a"], "properties": {
            "a": { "type": "array", "items": {
                "type": "object", "title": "Inner", "required": required, "properties": { "b": inner },
            } },
        } })
    };
    let old = wrap(&text, &["b"]);
    let document = one_operation(&old, &old);
    assert_eq!(breaking_changes(&document, &document), [] as [&str; 0]);
    // Another type breaks both ways round.
    for changed in
        [one_operation(&wrap(&number, &["b"]), &old), one_operation(&old, &wrap(&number, &["b"]))]
    {
        let breaks = breaking_changes(&document, &changed);
        assert!(breaks.len() == 1 && breaks[0].contains("changed type"), "{breaks:?}");
    }
    // Asking for less, or answering with more, breaks no one; the other way
    // round does.
    let loose = wrap(&text, &[]);
    assert_eq!(breaking_changes(&document, &one_operation(&loose, &old)), [] as [&str; 0]);
    assert_eq!(
        breaking_changes(&one_operation(&loose, &loose), &one_operation(&loose, &old)),
        [] as [&str; 0]
    );
    assert_eq!(breaking_changes(&document, &one_operation(&old, &loose)).len(), 1);
    assert_eq!(breaking_changes(&one_operation(&loose, &old), &document).len(), 1);
}

// L9-F25 (review M19): each keyword the framework or an application writes,
// a schema that says less with it and one that says more. Asking for less is
// a break, and so is answering with more.
#[test]
fn every_keyword_is_compared() {
    use serde_json::json;

    let string = || json!({ "type": "string" });
    let any = || json!({});
    let rows = [
        ("type", json!({ "type": "number" }), json!({ "type": "integer" })),
        ("type", any(), string()),
        ("type list", json!({ "type": ["string", "null"] }), string()),
        ("anyOf", json!({ "anyOf": [string(), { "type": "null" }] }), string()),
        ("oneOf", json!({ "oneOf": [string(), { "type": "null" }] }), string()),
        (
            "beside anyOf",
            json!({ "anyOf": [string()] }),
            json!({ "anyOf": [string()], "enum": ["a"] }),
        ),
        (
            "enum",
            json!({ "type": "string", "enum": ["a", "b"] }),
            json!({ "type": "string", "enum": ["a"] }),
        ),
        ("enum", string(), json!({ "type": "string", "enum": ["a"] })),
        ("const", json!({ "enum": ["a", "b"] }), json!({ "const": "a" })),
        (
            "items",
            json!({ "type": "array", "items": any() }),
            json!({ "type": "array", "items": string() }),
        ),
        (
            "prefixItems",
            json!({ "type": "array", "prefixItems": [any(), any()] }),
            json!({ "type": "array", "prefixItems": [any(), string()] }),
        ),
        (
            "properties",
            json!({ "type": "object", "properties": { "a": any() } }),
            json!({ "type": "object", "properties": { "a": string() } }),
        ),
        (
            "required",
            json!({ "type": "object", "properties": { "a": string() } }),
            json!({ "type": "object", "properties": { "a": string() }, "required": ["a"] }),
        ),
        (
            "additionalProperties",
            json!({ "type": "object", "additionalProperties": { "type": "number" } }),
            json!({ "type": "object", "additionalProperties": { "type": "integer" } }),
        ),
    ];
    for (keyword, loose, strict) in &rows {
        let change = |old: &serde_json::Value, new: &serde_json::Value| {
            let asked =
                breaking_changes(&one_operation(old, &string()), &one_operation(new, &string()));
            let told =
                breaking_changes(&one_operation(&string(), old), &one_operation(&string(), new));
            (asked.len(), told.len())
        };
        assert_eq!(change(loose, loose), (0, 0), "{keyword}");
        assert_eq!(change(strict, strict), (0, 0), "{keyword}");
        assert_eq!(change(loose, strict), (1, 0), "{keyword} says more");
        assert_eq!(change(strict, loose), (0, 1), "{keyword} says less");
    }
    // One that is not understood is a break whichever way it goes, and what
    // only describes is none.
    let long = json!({ "type": "string", "minLength": 3 });
    let named = json!({ "type": "string", "title": "Name", "description": "A name" });
    for (one, two, breaks) in
        [(string(), long.clone(), 2), (long, string(), 2), (string(), named, 0)]
    {
        let found = breaking_changes(&one_operation(&one, &one), &one_operation(&two, &two));
        assert_eq!(found.len(), breaks, "{found:?}");
    }
    // A request that refuses unknown fields refuses one it had.
    let had =
        json!({ "type": "object", "properties": { "a": string() }, "additionalProperties": false });
    let none = json!({ "type": "object", "properties": {}, "additionalProperties": false });
    let found = breaking_changes(&one_operation(&had, &any()), &one_operation(&none, &any()));
    assert_eq!(found, ["POST /notes: request field `a` was removed"]);
}

// L9-F25 (review M19)
#[test]
fn an_operation_that_now_asks_who_calls_is_a_break() {
    let text = serde_json::json!({ "type": "string" });
    let with = |access: &str| {
        let mut document = one_operation(&text, &text);
        document["paths"]["/notes"]["post"]["x-access"] = access.into();
        document
    };
    let found = breaking_changes(&with("public"), &with("signed in"));
    assert!(found.len() == 1 && found[0].contains("who may call it"), "{found:?}");
    assert_eq!(breaking_changes(&with("signed in"), &with("public")), [] as [&str; 0]);
}

// Review L8: a file that does not compile, or whose `Record` was the
// application's.
#[test]
fn a_generated_client_takes_no_name_that_means_something_else() {
    let titled = |title: &str| serde_json::json!({ "type": "object", "title": title, "properties": { "a": { "type": "string" } } });
    let mut document = one_operation(&titled("Record"), &titled("Promise"));
    let post = document["paths"]["/notes"]["post"].clone();
    for (path, id) in [("/a", "a-b"), ("/b", "a_b"), ("/c", "delete"), ("/d", "2fa")] {
        document["paths"][path]["post"] = post.clone();
        document["paths"][path]["post"]["operationId"] = id.into();
    }
    let client = typescript_client(&document);
    for expected in [
        "export interface _Record {",
        "export interface _Promise {",
        "input: _Record, headers: Record<string, string>",
        "Promise<_Promise>",
        "function a_b(",
        "function a_b2(",
        "function _delete(",
        "function _2fa(",
        // U47 re-review 2, S1: an answer without a JSON body threw a parse
        // error, and none said what the headers do.
        "response.json().catch(() => null)",
        "{ response })",
    ] {
        assert!(client.contains(expected), "{expected}: {client}");
    }
}

// L9-F25: two shapes of one title were one TypeScript interface, and an
// operation id with an empty or a non-ASCII part panicked.
#[test]
fn a_generated_client_keeps_two_shapes_of_one_title_apart() {
    let shape = |field: &str| {
        serde_json::json!({ "type": "object", "title": "Note", "required": [field], "properties": {
            field: { "type": "string" },
        } })
    };
    let mut document = one_operation(&shape("title"), &shape("content-type"));
    let client = typescript_client(&document);
    assert!(client.contains("export interface Note {\n  title: string;\n}"), "{client}");
    assert!(
        client.contains("export interface Note2 {\n  \"content-type\": string;\n}"),
        "{client}"
    );
    assert!(client.contains("input: Note, ") && client.contains("Promise<Note2>"), "{client}");
    let same = typescript_client(&one_operation(&shape("title"), &shape("title")));
    assert_eq!(same.matches("export interface").count(), 1, "{same}");
    for id in ["notes.", "..", "notes.\u{e9}crire"] {
        document["paths"]["/notes"]["post"]["operationId"] = id.into();
        assert!(typescript_client(&document).contains("export async function"), "{id}");
    }
}

struct Greeting;
impl ServerComponentDef for Greeting {
    const NAME: &'static str = "greeting";
    type Props = String;
}

fn app() -> ServerApp {
    ServerApp::new()
        .openapi("Math", "1.0.0")
        .serve_operations_publicly()
        .function::<Sum>(
            server_fn::<Sum, _, _>(|add: Add| async move {
                if add.b == 0 && add.a == 0 {
                    Err(ServerError::bad_request("nothing to add"))
                } else {
                    Ok(add.a + add.b)
                }
            })
            .csrf_exempt()
            .public(),
        )
        .component::<Greeting>(
            server_component::<Greeting, _, _>(|name: String| async move {
                // A name that is a number is greeted from that many levels down.
                let hello = Node::label("hello", format!("Hello, {name}"));
                let above = name.parse().unwrap_or(2_usize) - 1;
                Ok((1..above).fold(Node::column("greeting", [hello]), |inner, level| {
                    Node::column(format!("level-{level}"), [inner])
                }))
            })
            .csrf_exempt()
            .public(),
        )
        .resource("/sitemap.xml", || {
            let xml = Sitemap::new("https://example.com").page("/", None).xml();
            let mut response = http::Response::new(Bytes::from(xml));
            response
                .headers_mut()
                .insert("content-type", http::HeaderValue::from_static("application/xml"));
            response
        })
}

#[tokio::test]
async fn one_definition_serves_and_calls() {
    let http = InProcess(app().into_service());
    let sum = call::<Sum>(&http, "https://example.com", &Add { a: 2, b: 3 }, &[]).await.unwrap();
    assert_eq!(sum, 5);
    let refused = call::<Sum>(&http, "https://example.com", &Add { a: 0, b: 0 }, &[]).await;
    assert_eq!(
        refused,
        Err(ServerFnError::Server { status: 400, message: "nothing to add".into() })
    );

    let tree = fetch_component::<Greeting>(&http, "https://example.com", &"Ada".to_owned(), &[])
        .await
        .unwrap();
    assert_eq!(
        tree,
        Node::column("greeting", [Node::label("hello", "Hello, Ada")]),
        "merged as an ordinary tree"
    );

    let sitemap = http
        .execute(rustnative_core::HttpRequest::get("https://example.com/sitemap.xml"))
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(sitemap.body_bytes()).contains("<loc>https://example.com/</loc>")
    );
}

// The server sent what its own client could not read, and the client said that
// the answer was no JSON.
#[tokio::test]
async fn a_server_component_deeper_than_a_client_reads_is_an_error_of_the_server() {
    let http = InProcess(app().into_service());
    let fetch = async |levels: usize| {
        fetch_component::<Greeting>(&http, "https://example.com", &levels.to_string(), &[]).await
    };
    let limit = rustnative_core::wire::WireNode::MAX_DEPTH;
    assert_eq!(fetch(limit).await.map(|tree| tree.depth()), Ok(limit));
    let refused = fetch(limit + 1).await;
    assert!(matches!(refused, Err(ServerFnError::Server { status: 500, .. })), "{refused:?}");
}

#[tokio::test]
async fn the_api_schema_comes_from_the_types() {
    let http = InProcess(app().into_service());
    let response = http
        .execute(rustnative_core::HttpRequest::get("https://example.com/openapi.json"))
        .await
        .unwrap();
    let document: serde_json::Value = serde_json::from_slice(response.body_bytes()).unwrap();
    let operation = &document["paths"]["/_fn/math/sum"]["post"];
    assert_eq!(operation["operationId"], "math.sum");
    assert_eq!(
        operation["requestBody"]["content"]["application/json"]["schema"]["required"],
        serde_json::json!(["a", "b"])
    );
    assert_eq!(
        operation["responses"]["200"]["content"]["application/json"]["schema"]["type"],
        "integer"
    );

    // The contract check: compatible with itself, broken by a new required field.
    assert_eq!(breaking_changes(&document, &document), [] as [&str; 0]);
    let mut changed = document.clone();
    changed["paths"]["/_fn/math/sum"]["post"]["requestBody"]["content"]["application/json"]["schema"]
        ["required"] = serde_json::json!(["a", "b", "c"]);
    let breaks = breaking_changes(&document, &changed);
    assert_eq!(breaks, ["POST /_fn/math/sum: request field `c` is now required"]);
    let mut removed = document.clone();
    removed["paths"].as_object_mut().unwrap().remove("/_fn/math/sum");
    assert_eq!(breaking_changes(&document, &removed).len(), 1);

    let client = typescript_client(&document);
    assert!(client.contains("export interface Add {"), "{client}");
    assert!(client.contains("export async function mathSum(base: string, input: Add"), "{client}");
    assert!(client.contains("Promise<number>"));
}

#[test]
fn client_names_survive_non_ascii_and_empty_id_segments() {
    // An id segment starting with a multi-byte character, or an empty one,
    // used to be cut at byte 1.
    let document = serde_json::json!({ "paths": {
        "/_fn/a": { "post": { "operationId": "notes.élan" } },
        "/_fn/b": { "post": { "operationId": "notes..€uro" } },
    }});
    let client = typescript_client(&document);
    assert!(client.contains("export async function notesÉlan("), "{client}");
    assert!(client.contains("export async function notes_uro("), "{client}");
}

#[test]
fn heads_are_escaped_and_validated() {
    let head = Head::new("A \"quoted\" <title>", "short").canonical("/relative").structured_data(
        serde_json::json!({ "@type": "Article", "name": "</script><script>alert(1)" }),
    );
    let problems = head.validate();
    assert_eq!(problems.len(), 2, "{problems:?}");
    let html = head.render("abc");
    assert!(html.as_str().contains("<title>A &quot;quoted&quot; &lt;title&gt;</title>"));
    assert!(
        !html.as_str().contains("</script><script>"),
        "structured data cannot close its script"
    );
    assert!(html.as_str().contains("nonce=\"abc\""));
}

#[test]
fn web_push_encrypts_for_the_subscriber_and_signs_with_vapid() {
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    // The browser's side.
    let ua_secret = p256::SecretKey::from_slice(&[5; 32]).unwrap();
    let ua_public = ua_secret.public_key().to_sec1_point(false);
    let auth = [9u8; 16];
    // The server's side, with a fixed ephemeral key for the test.
    let ephemeral = p256::SecretKey::from_slice(&[7; 32]).unwrap();
    let body = encrypt_with(b"hello", ua_public.as_bytes(), &auth, &ephemeral, [1; 16]).unwrap();

    // Decrypt as the browser would (RFC 8291 section 3.4).
    let salt = &body[..16];
    assert_eq!(u32::from_be_bytes(body[16..20].try_into().unwrap()), 4096);
    assert_eq!(body[20], 65);
    let as_public = p256::PublicKey::from_sec1_bytes(&body[21..86]).unwrap();
    let shared = p256::ecdh::diffie_hellman(ua_secret.to_nonzero_scalar(), as_public.as_affine());
    let mut info = b"WebPush: info\0".to_vec();
    info.extend_from_slice(ua_public.as_bytes());
    info.extend_from_slice(&body[21..86]);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(&auth), shared.raw_secret_bytes()).expand(&info, &mut ikm).unwrap();
    let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let (mut key, mut nonce) = ([0u8; 16], [0u8; 12]);
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut key).unwrap();
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce).unwrap();
    let plain = aes_gcm::Aes128Gcm::new(&key.into())
        .decrypt(&aes_gcm::Nonce::from(nonce), &body[86..])
        .unwrap();
    assert_eq!(plain, b"hello\x02");

    let vapid = Vapid::new(Secret::new([3; 32]), "mailto:ops@example.com");
    let subscription = Subscription {
        endpoint: "https://fcm.googleapis.com/fcm/send/abc".into(),
        keys: SubscriptionKeys {
            p256dh: engine.encode(ua_public.as_bytes()),
            auth: engine.encode(auth),
        },
    };
    let request = vapid.request(&subscription, b"hi", 60).unwrap();
    let authorization =
        request.headers().iter().find(|(name, _)| name == "authorization").unwrap().1.clone();
    let jwt = authorization.strip_prefix("vapid t=").unwrap().split(',').next().unwrap();
    let parts = jwt.split('.').collect::<Vec<_>>();
    let claims: serde_json::Value =
        serde_json::from_slice(&engine.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(claims["aud"], "https://fcm.googleapis.com");
    let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(
        &engine.decode(vapid.public_key().unwrap()).unwrap(),
    )
    .unwrap();
    let signature = p256::ecdsa::Signature::from_slice(&engine.decode(parts[2]).unwrap()).unwrap();
    key.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature).unwrap();
    assert!(
        request
            .headers()
            .iter()
            .any(|(name, value)| name == "content-encoding" && value == "aes128gcm")
    );
}

#[test]
fn native_push_services_get_their_documented_requests() {
    let token = Secret::new("t0k".to_owned());
    let wns =
        wns_request("https://wns2-par02p.notify.windows.com/w/?token=x", &token, b"raw").unwrap();
    assert!(wns.headers().iter().any(|(name, value)| name == "x-wns-type" && value == "wns/raw"));
    let apns = apns_request("abc123", "com.example.notes", &token, "Hi").unwrap();
    assert_eq!(apns.url(), "https://api.push.apple.com/3/device/abc123");
    assert!(
        apns.headers()
            .iter()
            .any(|(name, value)| name == "apns-topic" && value == "com.example.notes")
    );
    let fcm = fcm_request("notes-app", "device", &token, "Title", "Body").unwrap();
    assert_eq!(fcm.url(), "https://fcm.googleapis.com/v1/projects/notes-app/messages:send");
    let message: serde_json::Value = serde_json::from_slice(fcm.body_bytes()).unwrap();
    assert_eq!(message["message"]["token"], "device");
}

#[derive(Clone, Serialize, Deserialize)]
struct Staff {
    admin: bool,
}

struct Admins;
impl Policy<Staff> for Admins {
    const NAME: &'static str = "admins";
    fn allows(staff: &Staff, _: &RequestContext) -> Result<bool, ServerError> {
        Ok(staff.admin)
    }
}

/// An admin surface over `model` at `/app/admin`, and a way to ask it, as
/// an administrator.
struct Desk {
    db: Db,
    service: rustnative_server::AppService,
    signer: TokenSigner,
}

impl Desk {
    fn new(name: &str, model: &str) -> Self {
        let db = Db::memory(name, 1).unwrap();
        db.blocking_writer().unwrap().execute_batch(model).unwrap();
        let schema = Schema::of(&db.get().unwrap()).unwrap();
        let admin = Admin::new(db.clone(), schema);
        Self::serving(db, admin)
    }

    fn serving(db: Db, admin: Admin) -> Self {
        Self::keyed(db, admin, [1; 32])
    }

    fn keyed(db: Db, admin: Admin, key: [u8; 32]) -> Self {
        let signer = TokenSigner::new(Secret::new(key));
        let service = ServerApp::new()
            .prefix("/app")
            .before(Authentication::<Staff>::sessions().tokens(signer.clone()).middleware())
            .admin::<Staff, Admins>(admin)
            .into_service();
        Self { db, service, signer }
    }

    async fn ask(&self, method: &str, path: &str, body: &str) -> (StatusCode, String, String) {
        let who = serde_json::to_string(&Staff { admin: true }).unwrap();
        let request = http::Request::builder()
            .method(method)
            .uri(format!("/app/admin/{path}"))
            .header(
                "authorization",
                format!("Bearer {}", self.signer.issue(who, Duration::from_secs(60))),
            )
            .body(Bytes::from(body.to_owned()))
            .unwrap();
        let response = self.service.handle(request, None).await;
        let location = response.headers().get("location");
        let location = location.map_or_else(String::new, |at| at.to_str().unwrap().to_owned());
        (response.status(), location, String::from_utf8(response.body().to_vec()).unwrap())
    }

    /// Sends the form of the row at `path`, or deletes the row (`/delete`),
    /// as its page would.
    async fn save(&self, path: &str, body: &str) -> (StatusCode, String, String) {
        let form = self.ask("GET", path.trim_end_matches("/delete"), "").await.2;
        self.ask("POST", path, &format!("{body}&_shown={}", digest(&form))).await
    }

    /// (action, table, row, columns) of each record, and that each names
    /// who and when.
    fn audit(&self) -> Vec<(String, String, String, String)> {
        let connection = self.db.get().unwrap();
        let mut statement = connection
            .prepare("SELECT action, table_name, row_id, columns, principal, at FROM _admin_audit ORDER BY id")
            .unwrap();
        let rows = statement.query_map([], |row| {
            assert_eq!(row.get::<_, String>(4)?, r#"{"admin":true}"#);
            assert!(row.get::<_, i64>(5)? > 1_600_000_000);
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        });
        rows.unwrap().map(Result::unwrap).collect()
    }
}

/// The digest of the row that `form` shows.
fn digest(form: &str) -> String {
    let rest = form.split("name=\"_shown\" value=\"").nth(1).unwrap();
    rest.split('"').next().unwrap().to_owned()
}

fn record(action: &str, table: &str, row: &str, columns: &str) -> (String, String, String, String) {
    (action.to_owned(), table.to_owned(), row.to_owned(), columns.to_owned())
}

// L9-F41: links and redirects left the prefix; there was no record of who
// changed what.
#[tokio::test]
async fn the_admin_surface_follows_its_prefix_and_records_each_change() {
    let desk = Desk::new(
        "admin-prefix",
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL UNIQUE, motto TEXT);",
    );
    let (status, location, _) = desk.ask("POST", "notes/new", "title=one&motto=hunter2").await;
    assert_eq!((status, location.as_str()), (StatusCode::SEE_OTHER, "/app/admin/notes"));
    let (_, _, list) = desk.ask("GET", "notes", "").await;
    assert!(list.contains("href=\"/app/admin/notes/1\""), "{list}");
    assert!(list.contains("href=\"/app/admin/notes/new\""), "{list}");
    assert!(!list.contains("\"/admin"), "{list}");
    desk.save("notes/1", "title=two").await;

    // What is refused, or changes nothing, leaves no record.
    desk.ask("POST", "notes/new", "title=other").await;
    let (status, _, page) = desk.ask("POST", "notes/new", "title=other").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!page.contains("UNIQUE") && !page.contains("notes.title"), "SQLite's text: {page}");
    for (method, path) in [("POST", "notes/99"), ("POST", "notes/99/delete"), ("GET", "notes/99")] {
        let (status, ..) = desk.ask(method, path, "title=x").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    desk.save("notes/1/delete", "").await;
    assert_eq!(
        desk.audit(),
        [
            record("create", "notes", "1", "title, motto"),
            record("update", "notes", "1", "title"),
            record("create", "notes", "2", "title"),
            record("delete", "notes", "1", ""),
        ]
    );
    // The framework's own tables, the record among them, are not served.
    let schema = Schema::of(&desk.db.get().unwrap()).unwrap();
    assert!(schema.tables.contains_key("_admin_audit"));
    let desk = Desk::new(
        "admin-hidden",
        "CREATE TABLE _admin_audit (id INTEGER PRIMARY KEY, at INTEGER);",
    );
    assert_eq!(desk.ask("GET", "_admin_audit", "").await.0, StatusCode::NOT_FOUND);
}

// L9-F41: rows past the first 200 could not be reached.
#[tokio::test]
async fn the_admin_surface_pages_through_a_long_table() {
    let desk = Desk::new(
        "admin-pages",
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 401)
         INSERT INTO notes SELECT i, 'note ' || i || '.' FROM n;",
    );
    let next = |number: u32| format!("href=\"/app/admin/notes?page={number}\"");
    let (_, _, first) = desk.ask("GET", "notes", "").await;
    assert!(first.contains("note 200.") && !first.contains("note 201."), "{first}");
    assert!(first.contains(&next(1)) && !first.contains("Previous"), "{first}");
    let (_, _, second) = desk.ask("GET", "notes?page=1", "").await;
    assert!(second.contains("note 201.") && second.contains("note 400."), "{second}");
    assert!(second.contains(&next(0)) && second.contains(&next(2)), "{second}");
    let (_, _, last) = desk.ask("GET", "notes?page=2", "").await;
    assert!(last.contains("note 401.") && !last.contains("Next"), "{last}");
    assert_eq!(desk.ask("GET", "notes?page=4294967295", "").await.0, StatusCode::OK);
    assert_eq!(desk.ask("GET", "notes?page=-1", "").await.0, StatusCode::BAD_REQUEST);
}

// L9-F41 (sibling): one column of a composite key names many rows, so an
// edit or a deletion of one changed them all.
#[tokio::test]
async fn a_row_with_a_composite_key_is_changed_alone() {
    let desk = Desk::new(
        "admin-composite",
        "CREATE TABLE grants (user INTEGER, role TEXT, note TEXT, PRIMARY KEY (user, role));
         INSERT INTO grants VALUES (1, 'reader', 'a'), (1, 'writer', 'b');",
    );
    assert_eq!(desk.save("grants/2", "note=changed").await.0, StatusCode::SEE_OTHER);
    desk.save("grants/1/delete", "").await;
    let left: Vec<(String, String)> = {
        let connection = desk.db.get().unwrap();
        let mut statement = connection.prepare("SELECT role, note FROM grants").unwrap();
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    };
    assert_eq!(left, [("writer".to_owned(), "changed".to_owned())]);
}

// Review M12: a form sent back what it showed in place of a value, and that
// was stored.
#[tokio::test]
async fn saving_a_form_writes_only_what_was_changed_in_it() {
    let desk = Desk::new(
        "admin-unchanged",
        "CREATE TABLE files (id INTEGER PRIMARY KEY, name TEXT, note TEXT, data BLOB, odd);
         INSERT INTO files VALUES (1, 'a', 'two' || char(10) || 'lines', x'00ff10', x'01');",
    );
    let (_, _, form) = desk.ask("GET", "files/1", "").await;
    assert!(form.contains("(3 bytes)") && form.contains("(1 bytes)"), "{form}");
    assert!(!form.contains("name=\"data\"") && !form.contains("name=\"odd\""), "{form}");
    // As a browser sends it: without the line end, and, from an older page,
    // with the sizes.
    let sent = "name=b&note=twolines&data=%283+bytes%29&odd=%281+bytes%29";
    assert_eq!(desk.save("files/1", sent).await.0, StatusCode::SEE_OTHER);
    let kept: (String, String, Vec<u8>, Vec<u8>) = desk
        .db
        .get()
        .unwrap()
        .query_row("SELECT name, note, data, odd FROM files", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap();
    assert_eq!(kept, ("b".into(), "two\nlines".into(), vec![0, 255, 16], vec![1]));
    assert_eq!(desk.save("files/1", "name=b").await.0, StatusCode::SEE_OTHER);
    assert_eq!(desk.audit(), [record("update", "files", "1", "name")], "one change, one record");
}

// Re-review R6: a form opened before someone else's change was saved over it.
#[tokio::test]
async fn a_form_older_than_the_row_changes_nothing() {
    let desk = Desk::new(
        "admin-stale",
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT, body TEXT);
         INSERT INTO notes VALUES (1, 'a', 'b');",
    );
    let (_, _, form) = desk.ask("GET", "notes/1", "").await;
    let (_, _, new) = desk.ask("GET", "notes/new", "").await;
    assert!(!new.contains("_shown"), "a new row has shown nothing");
    let old = digest(&form);
    let theirs = format!("title=theirs&body=b&_shown={old}");
    assert_eq!(desk.ask("POST", "notes/1", &theirs).await.0, StatusCode::SEE_OTHER);
    let mine = format!("title=a&body=mine&_shown={old}");
    let (status, _, page) = desk.ask("POST", "notes/1", &mine).await;
    assert_eq!(status, StatusCode::CONFLICT, "saved over a change it never showed");
    assert!(page.contains("has changed since"), "{page}");
    assert_eq!(desk.audit(), [record("update", "notes", "1", "title")]);

    let (_, _, form) = desk.ask("GET", "notes/1", "").await;
    let mine = format!("title=theirs&body=mine&_shown={}", digest(&form));
    assert_eq!(desk.ask("POST", "notes/1", &mine).await.0, StatusCode::SEE_OTHER);
}

// Re-review 2, S7: a column with the name of a hidden field got its value.
#[tokio::test]
async fn a_column_named_as_a_field_of_the_forms_is_never_written() {
    let desk = Desk::new(
        "admin-own-fields",
        "CREATE TABLE seen (id INTEGER PRIMARY KEY, title TEXT, _shown TEXT);
         INSERT INTO seen VALUES (1, 'a', 'mine');
         CREATE TABLE forged (id INTEGER PRIMARY KEY, title TEXT, _csrf TEXT);
         INSERT INTO forged VALUES (1, 'a', 'mine');",
    );
    for (table, column) in [("seen", "_shown"), ("forged", "_csrf")] {
        let row = format!("{table}/1");
        for (method, body) in [("GET", ""), ("POST", "title=b&_shown=x")] {
            let (status, _, page) = desk.ask(method, &row, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {table}");
            assert!(page.contains("unless that column is hidden"), "{page}");
        }
        let schema = Schema::of(&desk.db.get().unwrap()).unwrap();
        let hidden = Admin::new(desk.db.clone(), schema).hiding(&[column]);
        let hidden = Desk::serving(desk.db.clone(), hidden);
        assert_eq!(hidden.save(&row, "title=b").await.0, StatusCode::SEE_OTHER, "{table}");
        let kept: (String, String) = desk
            .db
            .get()
            .unwrap()
            .query_row(&format!("SELECT title, {column} FROM {table}"), [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(kept, ("b".to_owned(), "mine".to_owned()), "{table}");
    }
}

// Review M13: a new row was recorded under its row id, and any row under
// whatever the address said.
#[tokio::test]
async fn the_audit_names_the_row_by_its_real_key() {
    let desk = Desk::new(
        "admin-keys",
        "CREATE TABLE tags (slug TEXT PRIMARY KEY NOT NULL, note TEXT);
         CREATE TABLE plain (slug TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID;
         CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT);
         INSERT INTO notes VALUES (1, 'a');",
    );
    desk.ask("POST", "tags/new", "slug=red&note=x").await;
    desk.ask("POST", "plain/new", "slug=blue").await;
    desk.save("tags/red", "slug=green&note=x").await;
    desk.save("tags/green/delete", "").await;
    desk.save("notes/01/delete", "").await;
    assert_eq!(
        desk.audit(),
        [
            record("create", "tags", "red", "slug, note"),
            record("create", "plain", "blue", "slug"),
            record("update", "tags", "red", "slug"),
            record("update", "tags", "green", "slug"),
            record("delete", "tags", "green", ""),
            record("delete", "notes", "1", ""),
        ]
    );
}

// L9-F41 (review L9): a key such as `new` or `a/b` had no address of its own.
#[tokio::test]
async fn every_row_has_an_address_or_its_table_is_refused() {
    let desk = Desk::new(
        "admin-addresses",
        "CREATE TABLE tags (slug TEXT PRIMARY KEY NOT NULL, note TEXT, password_hash TEXT);
         INSERT INTO tags VALUES ('new', 'n0', 'h'), ('a/b', 'n1', 'h'), ('~x', 'n2', 'h'), ('é', 'n3', 'h');
         CREATE TABLE pairs (a INTEGER, b INTEGER, PRIMARY KEY (a, b)) WITHOUT ROWID;
         CREATE TABLE odd (rowid INTEGER, b INTEGER);
         CREATE TABLE loose (k PRIMARY KEY, note TEXT);
         INSERT INTO loose VALUES (1, 'n0'), ('1', 'n1'), (x'31', 'n2');
         CREATE TABLE bare (k PRIMARY KEY, note TEXT) WITHOUT ROWID;
         CREATE TABLE gaps (k TEXT PRIMARY KEY, note TEXT);
         INSERT INTO gaps VALUES (NULL, 'n0'), ('', 'n1'), (x'31', 'n2'), ('(1 bytes)', 'n3');",
    );
    // Re-review R7: a key of no type was compared to text, so its rows opened
    // as nothing; one of `NULL` or bytes opened another row, or none.
    for (table, notes) in [("tags", "0123"), ("loose", "012"), ("gaps", "13")] {
        let (_, _, list) = desk.ask("GET", table, "").await;
        let new = format!("{table}/new");
        let links = list
            .split("href=\"/app/admin/")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .filter(|link| **link != *new);
        let mut found = Vec::new();
        for link in links {
            let (status, _, form) = desk.ask("GET", link, "").await;
            assert_eq!(status, StatusCode::OK, "{link}");
            let note = form
                .split("name=\"note\" type=\"text\" value=\"n")
                .nth(1)
                .unwrap_or_else(|| panic!("{link}: {form}"));
            found.extend(note.chars().next());
        }
        found.sort_unstable();
        assert_eq!(found.iter().collect::<String>(), notes, "{table}: each row opens as itself");
    }
    for table in ["pairs", "odd", "bare"] {
        assert_eq!(desk.ask("GET", table, "").await.0, StatusCode::BAD_REQUEST, "{table}");
    }

    let schema = Schema::of(&desk.db.get().unwrap()).unwrap();
    let hidden = Admin::new(desk.db.clone(), schema).hiding(&["password_hash", "slug"]);
    let desk = Desk::serving(desk.db, hidden);
    let (_, _, list) = desk.ask("GET", "tags", "").await;
    assert!(!list.contains("password_hash") && !list.contains(">h<"), "{list}");
    assert!(list.contains("a/b"), "a key is not hidden: {list}");
    desk.save("tags/~YS9i", "note=n9&password_hash=mine").await;
    assert_eq!(desk.audit(), [record("update", "tags", "a/b", "note")]);
}

// L10-F6: a secret was shown because nobody had named its column.
#[tokio::test]
async fn a_column_named_as_a_secret_is_hidden_until_it_is_shown() {
    let model =
        "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT, password TEXT, old_passwd TEXT,
             SECRET_word TEXT, api_token TEXT, recovery_code TEXT, stripe_api_key TEXT,
             private_key_pem TEXT, otp TEXT, password_hash TEXT NOT NULL DEFAULT 'planted-0',
             hashtag TEXT, author TEXT, api TEXT, key TEXT);
         INSERT INTO people VALUES (1, 'ada', 'planted-1', 'planted-2', 'planted-3', 'planted-4',
             'planted-5', 'planted-6', 'planted-7', 'planted-8', 'planted-9', 'seen-1', 'seen-2',
             'seen-3', 'seen-4');
         CREATE TABLE links (token TEXT PRIMARY KEY, note TEXT);
         INSERT INTO links VALUES ('planted-a', 'n1');
         CREATE TABLE codes (otp INTEGER PRIMARY KEY, note TEXT);
         INSERT INTO codes VALUES (123456, 'n1');
         CREATE TABLE seals (hash TEXT PRIMARY KEY, note TEXT) WITHOUT ROWID;
         CREATE TABLE files (id INTEGER PRIMARY KEY, hash TEXT, secret TEXT);
         INSERT INTO files VALUES (1, 'checksum', 'planted-b');";
    let desk = Desk::new("admin-secrets", model);
    let hidden = [
        "password",
        "old_passwd",
        "SECRET_word",
        "api_token",
        "recovery_code",
        "stripe_api_key",
        "private_key_pem",
        "otp",
        "password_hash",
    ];
    for path in ["people", "people/1", "people/new"] {
        let (status, _, page) = desk.ask("GET", path, "").await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(!page.contains("planted"), "{path}: {page}");
        for column in hidden {
            // Said by its name, so that nobody misses it, and no field.
            assert!(page.contains(&format!(">{column} (hidden)<")), "{path} {column}: {page}");
            assert!(!page.contains(&format!("name=\"{column}\"")), "{path} {column}: {page}");
        }
        for seen in ["hashtag", "author", "api", "key"] {
            assert!(!page.contains(&format!(">{seen} (hidden)")), "{path} {seen}: {page}");
        }
        assert_eq!(page.matches("seen-").count(), if path == "people/new" { 0 } else { 4 });
    }

    // Nor is one written, or named in the record; and who has not the
    // server's key cannot try short codes until one makes the form's digest.
    let schema = Schema::of(&desk.db.get().unwrap()).unwrap();
    let other = Desk::keyed(desk.db.clone(), Admin::new(desk.db.clone(), schema), [2; 32]);
    let (_, _, ours) = desk.ask("GET", "people/1", "").await;
    let (_, _, theirs) = other.ask("GET", "people/1", "").await;
    assert_ne!(digest(&ours), digest(&theirs));
    desk.db.blocking_writer().unwrap().execute("UPDATE people SET otp = 'planted-c'", []).unwrap();
    let sent = "name=lin&otp=mine&password_hash=mine";
    assert_eq!(desk.save("people/1", sent).await.0, StatusCode::SEE_OTHER);
    assert_eq!(desk.save("people/1", "otp=mine").await.0, StatusCode::BAD_REQUEST);
    let kept: (String, String) = desk
        .db
        .get()
        .unwrap()
        .query_row("SELECT otp, password_hash FROM people", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(kept, ("planted-c".to_owned(), "planted-9".to_owned()));

    // A key names its row in addresses and in the record: the row id does.
    let (_, _, list) = desk.ask("GET", "links", "").await;
    assert!(list.contains("/app/admin/links/1\"") && !list.contains("planted"), "{list}");
    assert_eq!(desk.save("links/1", "note=n2").await.0, StatusCode::SEE_OTHER);
    assert_eq!(desk.ask("GET", "links/planted-a", "").await.0, StatusCode::NOT_FOUND);
    for table in ["codes", "seals"] {
        let (status, _, page) = desk.ask("GET", table, "").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{table}: {page}");
        assert!(!page.contains("123456"), "{page}");
    }
    assert_eq!(
        desk.audit(),
        [record("update", "people", "1", "name"), record("update", "links", "1", "note")]
    );

    // Shown when the application says so, in that table alone.
    let schema = Schema::of(&desk.db.get().unwrap()).unwrap();
    let shown =
        Admin::new(desk.db.clone(), schema).showing("files", "hash").showing("codes", "otp");
    let desk = Desk::serving(desk.db, shown);
    let (_, _, form) = desk.ask("GET", "files/1", "").await;
    assert!(form.contains("name=\"hash\" type=\"text\" value=\"checksum\""), "{form}");
    assert!(form.contains(">secret (hidden)<") && !form.contains("planted"), "{form}");
    assert!(desk.ask("GET", "codes", "").await.2.contains("/app/admin/codes/123456\""));
    assert!(desk.ask("GET", "people", "").await.2.contains(">otp (hidden)<"));
}

#[tokio::test]
async fn a_column_named_for_several_secrets_is_hidden_too() {
    let several = [
        "passwords",
        "old_passwds",
        "client_secrets",
        "api_tokens",
        "recoveries",
        "api_keys",
        "private_keys_pem",
        "otps",
        "code_hashes",
        "tokens_used",
    ];
    let columns = several.map(|name| format!(", {name} TEXT DEFAULT 'planted'")).concat();
    let model = format!(
        "CREATE TABLE people (id INTEGER PRIMARY KEY{columns}, author TEXT);
         INSERT INTO people (author) VALUES ('seen');"
    );
    let desk = Desk::new("admin-several-secrets", &model);
    let page = desk.ask("GET", "people/1", "").await.2;
    assert!(page.contains("seen") && !page.contains("planted"), "{page}");
    for column in several {
        assert!(page.contains(&format!(">{column} (hidden)<")), "{column}: {page}");
    }

    // A number of tokens is no secret, and the application can say so.
    let schema = Schema::of(&desk.db.get().unwrap()).unwrap();
    let shown = Admin::new(desk.db.clone(), schema).showing("people", "tokens_used");
    let page = Desk::serving(desk.db, shown).ask("GET", "people/1", "").await.2;
    assert_eq!(page.matches("planted").count(), 1, "{page}");
}

#[tokio::test]
async fn a_secret_is_known_by_its_words_however_they_are_joined() {
    let secrets = [
        "passwordHash",
        "apiKey",
        "accessToken",
        "APIKeyID",
        "userOTPs",
        "api-token",
        "private key",
        "Token2",
        "totp",
        "pwd",
        "passphrase",
        "passcode",
        "apikeys",
        "credentials",
    ];
    let seen = ["Hashtag", "tokenizer", "keyboard", "key", "value", "code", "author"];
    let planted = secrets.map(|name| format!(", \"{name}\" TEXT DEFAULT 'planted'")).concat();
    let shown = seen.map(|name| format!(", \"{name}\" TEXT DEFAULT 'seen'")).concat();
    // In a table that is named as a secret is, a `key` is one.
    let desk = Desk::new(
        "admin-words",
        &format!(
            "CREATE TABLE people (id INTEGER PRIMARY KEY{planted}{shown});
             INSERT INTO people (id) VALUES (1);
             CREATE TABLE apiKeys (id INTEGER PRIMARY KEY, owner TEXT, \"Key\" TEXT, value TEXT);
             INSERT INTO apiKeys VALUES (1, 'seen', 'planted', 'planted');
             CREATE TABLE recovery_codes (id INTEGER PRIMARY KEY, code TEXT, key_owner TEXT);
             INSERT INTO recovery_codes VALUES (1, 'planted', 'seen');"
        ),
    );
    let ours: [(&str, &[&str], usize); 3] = [
        ("people/1", &secrets, seen.len()),
        ("apiKeys/1", &["Key", "value"], 1),
        ("recovery_codes/1", &["code"], 1),
    ];
    for (path, hidden, visible) in ours {
        let page = desk.ask("GET", path, "").await.2;
        for column in hidden {
            assert!(page.contains(&format!(">{column} (hidden)<")), "{path} {column}: {page}");
        }
        assert!(!page.contains("planted"), "{path}: {page}");
        assert_eq!(page.matches("value=\"seen\"").count(), visible, "{path}: {page}");
    }
}

#[tokio::test]
async fn a_foreign_key_to_a_hidden_column_is_hidden_with_it() {
    let desk = Desk::new(
        "admin-referring",
        "CREATE TABLE links (token TEXT PRIMARY KEY, note TEXT);
         CREATE TABLE clicks (id INTEGER PRIMARY KEY, link TEXT UNIQUE REFERENCES Links, page TEXT);
         CREATE TABLE sales (id INTEGER PRIMARY KEY, came_by TEXT REFERENCES clicks (LINK),
             click INTEGER REFERENCES clicks, of INTEGER REFERENCES sales (id));
         INSERT INTO links VALUES ('planted', 'n1');
         INSERT INTO clicks VALUES (7, 'planted', 'seen');
         INSERT INTO sales VALUES (1, 'planted', 7, 1);",
    );
    // What refers to it by way of another holds the same value.
    for (path, column) in [("clicks", "link"), ("clicks/7", "link"), ("sales", "came_by")] {
        let page = desk.ask("GET", path, "").await.2;
        assert!(page.contains(&format!(">{column} (hidden)<")), "{path}: {page}");
        assert!(!page.contains("planted"), "{path}: {page}");
    }
    // The names of a reference in other letters than the column's own, and
    // one to a table that is not there.
    let other = Desk::new(
        "admin-referring-letters",
        "PRAGMA foreign_keys = OFF;
         CREATE TABLE links (id INTEGER PRIMARY KEY, accessToken TEXT UNIQUE);
         CREATE TABLE userTokens (key TEXT PRIMARY KEY);
         CREATE TABLE one (id INTEGER PRIMARY KEY, link TEXT REFERENCES LINKS (accesstoken));
         CREATE TABLE two (id INTEGER PRIMARY KEY, link TEXT REFERENCES usertokens (KEY));
         CREATE TABLE three (id INTEGER PRIMARY KEY, link TEXT REFERENCES usertokens);
         CREATE TABLE four (id INTEGER PRIMARY KEY, link TEXT REFERENCES gone (api_token));
         INSERT INTO one VALUES (1, 'planted');
         INSERT INTO two VALUES (1, 'planted');
         INSERT INTO three VALUES (1, 'planted');
         INSERT INTO four VALUES (1, 'planted');",
    );
    for table in ["one", "two", "three", "four"] {
        let page = other.ask("GET", &format!("{table}/1"), "").await.2;
        assert!(page.contains(">link (hidden)<"), "{table}: {page}");
        assert!(!page.contains("planted"), "{table}: {page}");
    }
    let sale = desk.ask("GET", "sales/1", "").await.2;
    assert!(sale.contains("name=\"click\" type=\"number\" value=\"7\""), "{sale}");
    assert_eq!(desk.save("clicks/7", "link=mine").await.0, StatusCode::BAD_REQUEST);

    // Shown with the column it refers to, or by itself.
    let schema = Schema::of(&desk.db.get().unwrap()).unwrap();
    let admin = Admin::new(desk.db.clone(), schema);
    let both = Desk::serving(desk.db.clone(), admin.clone().showing("links", "token"));
    assert!(both.ask("GET", "sales/1", "").await.2.contains("value=\"planted\""));
    let own = Desk::serving(desk.db, admin.showing("clicks", "link"));
    assert!(own.ask("GET", "clicks/7", "").await.2.contains("value=\"planted\""));
    assert!(!own.ask("GET", "links", "").await.2.contains("planted"));
}

// SQLite gives a row's id to another row after a deletion or a `VACUUM`.
#[tokio::test]
async fn an_old_form_never_changes_the_row_that_took_its_rows_place() {
    // The two rows differ in what the page does not show alone.
    for (name, model, next) in [
        (
            "admin-place-hidden",
            "CREATE TABLE rows (token TEXT PRIMARY KEY, note TEXT);",
            "INSERT INTO rows VALUES ('t2', 'same')",
        ),
        (
            "admin-place-number",
            "CREATE TABLE rows (id INTEGER PRIMARY KEY, token TEXT, note TEXT);",
            "INSERT INTO rows (token, note) VALUES ('t2', 'same')",
        ),
    ] {
        let desk = Desk::new(name, model);
        let change = |sql: &str| desk.db.blocking_writer().unwrap().execute_batch(sql).unwrap();
        change("INSERT INTO rows (token, note) VALUES ('t1', 'same')");
        let (_, _, form) = desk.ask("GET", "rows/1", "").await;
        let sent = format!("note=mine&_shown={}", digest(&form));

        change(&format!("DELETE FROM rows; {next}"));
        for path in ["rows/1", "rows/1/delete"] {
            let (status, _, page) = desk.ask("POST", path, &sent).await;
            assert_eq!(status, StatusCode::CONFLICT, "{name} {path}: {page}");
        }
        let kept: (String, String) = desk
            .db
            .get()
            .unwrap()
            .query_row("SELECT token, note FROM rows", [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        assert_eq!(kept, ("t2".to_owned(), "same".to_owned()), "{name}");

        // The row's own form does both; the one that deletes has the digest too.
        let form = desk.ask("GET", "rows/1", "").await.2;
        assert_eq!(digest(form.split("/delete\"").nth(1).unwrap()), digest(&form));
        let sent = format!("note=mine&_shown={}", digest(&form));
        assert_eq!(desk.ask("POST", "rows/1", &sent).await.0, StatusCode::SEE_OTHER, "{name}");
        let sent = format!("_shown={}", digest(&desk.ask("GET", "rows/1", "").await.2));
        assert_eq!(desk.ask("POST", "rows/1/delete", &sent).await.0, StatusCode::SEE_OTHER);
        assert_eq!(desk.ask("GET", "rows/1", "").await.0, StatusCode::NOT_FOUND, "{name}");
    }
}

/// The notes of both tables, those of `one` first.
fn notes(desk: &Desk) -> Vec<String> {
    let connection = desk.db.get().unwrap();
    let mut all = connection
        .prepare("SELECT note FROM one UNION ALL SELECT '|' UNION ALL SELECT note FROM two")
        .unwrap();
    all.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

// A row's digest is of that row alone, and a change without it is refused:
// `400` where there is none, `409` where it is any other.
#[tokio::test]
async fn a_change_is_refused_without_the_digest_of_that_very_row() {
    // Named by their row ids, the rows are equal in every column.
    let desk = Desk::new(
        "admin-digest",
        "CREATE TABLE one (note TEXT);
         CREATE TABLE two (note TEXT);
         INSERT INTO one VALUES ('same'), ('same');
         INSERT INTO two VALUES ('same');",
    );
    let shown = digest(&desk.ask("GET", "one/1", "").await.2);
    let refused = [
        ("one/1", String::new(), StatusCode::BAD_REQUEST),
        ("one/1", "&_shown=".to_owned(), StatusCode::CONFLICT),
        ("one/1", "&_shown=%00".to_owned(), StatusCode::CONFLICT),
        ("one/1", format!("&_shown={shown}0"), StatusCode::CONFLICT),
        ("one/1", format!("&_shown={shown}&_shown=x"), StatusCode::CONFLICT),
        ("one/2", format!("&_shown={shown}"), StatusCode::CONFLICT),
        ("two/1", format!("&_shown={shown}"), StatusCode::CONFLICT),
    ];
    for (row, sent, status) in &refused {
        for path in [(*row).to_owned(), format!("{row}/delete")] {
            let (answered, _, page) = desk.ask("POST", &path, &format!("note=mine{sent}")).await;
            assert_eq!(answered, *status, "{path} {sent:?}: {page}");
            assert!(page.contains("nothing was changed"), "{path} {sent:?}: {page}");
        }
    }
    assert_eq!(notes(&desk), ["same", "same", "|", "same"]);

    let sent = format!("note=mine&_shown={shown}");
    assert_eq!(desk.ask("POST", "one/1", &sent).await.0, StatusCode::SEE_OTHER);
    assert_eq!(notes(&desk), ["mine", "same", "|", "same"]);
    assert_eq!(desk.audit(), [record("update", "one", "1", "note")], "no refusal is recorded");
}

// Who is refused is told why, and does not lose what they typed.
#[tokio::test]
async fn a_refused_change_says_why_and_shows_what_was_typed() {
    let desk = Desk::new(
        "admin-typed",
        "CREATE TABLE one (id INTEGER PRIMARY KEY, note TEXT, kept TEXT, token TEXT);
         INSERT INTO one VALUES (1, 'old', 'as it was', 't1');",
    );
    let change = |sql: &str| desk.db.blocking_writer().unwrap().execute_batch(sql).unwrap();
    let shown = digest(&desk.ask("GET", "one/1", "").await.2);
    let sent = format!("note=%3Cb%3Emine&kept=as+it+was&token=sent-secret&_shown={shown}");

    change("UPDATE one SET token = 't2'");
    let (status, _, page) = desk.ask("POST", "one/1", &sent).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(page.contains("This row has changed since you opened it"), "{page}");
    assert!(page.contains("href=\"/app/admin/one/1\""), "it leads to the row: {page}");
    assert!(page.contains("<pre>&lt;b&gt;mine</pre>"), "what was typed, escaped: {page}");
    assert!(!page.contains("as it was"), "what is the same is not repeated: {page}");
    assert!(!page.contains("sent-secret") && !page.contains("t2"), "{page}");

    change("DELETE FROM one");
    let (status, _, page) = desk.ask("POST", "one/1", &sent).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(page.contains("no longer there"), "{page}");
    assert!(page.contains("href=\"/app/admin/one\""), "it leads to the table: {page}");
    assert!(page.contains("<pre>&lt;b&gt;mine</pre>"), "{page}");
    assert!(!page.contains("sent-secret"), "{page}");
}

#[tokio::test]
async fn admin_audit_v1_is_still_appended_to() {
    let desk =
        Desk::new("formats-admin-audit-v1", include_str!("fixtures/formats/admin-audit-v1.sql"));
    desk.ask("POST", "notes/new", "title=new").await;
    assert_eq!(
        desk.audit(),
        [record("update", "notes", "7", "title, stars"), record("create", "notes", "1", "title")]
    );

    // A change that cannot be recorded is not made.
    desk.db.blocking_writer().unwrap().execute("UPDATE _formats SET format = 2", []).unwrap();
    let (status, ..) = desk.ask("POST", "notes/new", "title=unrecorded").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(desk.audit().len(), 2);
    let (_, _, list) = desk.ask("GET", "notes", "").await;
    assert!(list.contains("new") && !list.contains("unrecorded"), "{list}");
}

#[tokio::test]
async fn the_admin_surface_is_generated_and_guarded() {
    let db = Db::memory("admin", 1).unwrap();
    db.blocking_writer()
        .unwrap()
        .execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL, stars INTEGER);",
        )
        .unwrap();
    let schema = Schema::of(&db.get().unwrap()).unwrap();
    let signer = TokenSigner::new(Secret::new([1; 32]));
    let (before, after) =
        Sessions::new(&Secret::new([2; 32]), Duration::from_secs(60)).middleware();
    let jobs = Jobs::new(db.clone()).unwrap();
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<Staff>::sessions().tokens(signer.clone()).middleware())
        .admin::<Staff, Admins>(Admin::new(db.clone(), schema))
        .inspection::<Staff, Admins>(jobs)
        .into_service();
    let bearer = |admin: bool| {
        format!(
            "Bearer {}",
            signer.issue(serde_json::to_string(&Staff { admin }).unwrap(), Duration::from_secs(60))
        )
    };
    let send = |method: &str, uri: &str, auth: String, body: &str| {
        http::Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", auth)
            .body(Bytes::from(body.to_owned()))
            .unwrap()
    };

    assert_eq!(
        service.handle(send("GET", "/admin", bearer(false), ""), None).await.status(),
        StatusCode::FORBIDDEN
    );
    let created = service
        .handle(
            send("POST", "/admin/notes/new", bearer(true), "title=%3Cb%3Ebold%3C%2Fb%3E&stars=3"),
            None,
        )
        .await;
    assert_eq!(created.status(), StatusCode::SEE_OTHER);
    let list = service.handle(send("GET", "/admin/notes", bearer(true), ""), None).await;
    let page = String::from_utf8(list.body().to_vec()).unwrap();
    assert!(page.contains("&lt;b&gt;bold&lt;/b&gt;"), "escaped: {page}");
    assert_eq!(
        service.handle(send("GET", "/admin/secrets", bearer(true), ""), None).await.status(),
        StatusCode::NOT_FOUND
    );
    let edit = service.handle(send("GET", "/admin/notes/1", bearer(true), ""), None).await;
    let edit_page = String::from_utf8(edit.body().to_vec()).unwrap();
    assert!(edit_page.contains("name=\"_csrf\""), "{} {edit_page}", edit.status());
    let renamed = format!("title=renamed&stars=&_shown={}", digest(&edit_page));
    service.handle(send("POST", "/admin/notes/1", bearer(true), &renamed), None).await;
    let title: String = db
        .get()
        .unwrap()
        .query_row("SELECT title FROM notes WHERE id = 1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(title, "renamed");
    let edit = service.handle(send("GET", "/admin/notes/1", bearer(true), ""), None).await;
    let shown = format!("_shown={}", digest(std::str::from_utf8(edit.body()).unwrap()));
    service.handle(send("POST", "/admin/notes/1/delete", bearer(true), &shown), None).await;
    let count: i64 =
        db.get().unwrap().query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);

    let mut inspect = send("POST", "/__inspect", bearer(true), r#"{"request":"jobs"}"#);
    inspect
        .headers_mut()
        .insert("content-type", http::HeaderValue::from_static("application/json"));
    let inspected = service.handle(inspect, None).await;
    let reply: rustnative_core::inspect::Reply = serde_json::from_slice(inspected.body()).unwrap();
    assert!(
        matches!(reply, rustnative_core::inspect::Reply::Ok(serde_json::Value::Array(_))),
        "{reply:?}"
    );
}

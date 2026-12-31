//! The security defaults, exactly (plan task 8.1, 8.2): a change to a
//! default header, cookie attribute, limit, or password cost fails here and
//! has to be made on purpose. Then the source gates: no secret compared with
//! `==`, and no SQL built from text outside the data layer.
//!
//! The server findings of the 2026-10-12 review, and the test that holds
//! each (in this folder, or the unit tests of the source file named):
//!
//! | Finding | Test |
//! |---|---|
//! | 13: the cache replayed a page's nonce and token | `deploy.rs` `a_response_carrying_one_visitor_s_secrets_is_never_replayed_to_another`; `app.rs` `a_cached_route_never_replays_a_personalised_answer` |
//! | 14: the cache ignored variance and size | `deploy.rs` `cached_responses_vary_by_language`; unit tests of `src/cache.rs` |
//! | 15: one rate-limit bucket behind a proxy | `src/security.rs` `a_trusted_proxy_s_forwarded_client_keys_the_request`, `an_untrusted_peer_cannot_choose_its_bucket`; `app.rs` `an_ipv6_client_is_limited_by_its_64` |
//! | 16: passkey challenges could be replayed | `auth.rs` `a_synced_passkey_s_assertion_cannot_be_replayed` |
//! | P2: passkeys did not check user verification | `auth.rs` `a_passkey_registers_then_signs_in_once_per_counter` |
//! | P2: a bearer header skipped the forgery check | `app.rs` `a_bearer_header_beside_any_cookie_is_checked_for_forgery` |
//! | P2: no key rotation or revocation of sessions | `auth.rs` `a_rotated_key_keeps_sessions_and_reseals_them`, `a_revoked_session_opens_as_none` |

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use http::Request;
use rustnative_server::auth::password;
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::config::Secret;
use rustnative_server::{Cookie, Security, ServerApp, get};

async fn visit(session: Session) -> &'static str {
    session.set("theme", &"dark");
    "hello"
}

#[tokio::test]
async fn a_default_response_has_exactly_these_headers_and_cookies() {
    let (before, after) =
        Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).middleware();
    let service =
        ServerApp::new().before(before).after(after).route("/", get(visit).public()).into_service();
    let response = service.handle(Request::get("/").body(Bytes::new()).unwrap(), None).await;

    let mut headers = BTreeMap::new();
    let mut cookies = BTreeMap::new();
    for (name, value) in response.headers() {
        let value = value.to_str().unwrap();
        if name == "set-cookie" {
            let (cookie, attributes) = value.split_once("; ").unwrap();
            let (cookie, sealed) = cookie.split_once('=').unwrap();
            assert!(!sealed.is_empty(), "{cookie}");
            cookies.insert(cookie.to_owned(), attributes.to_owned());
        } else {
            assert_eq!(headers.insert(name.as_str().to_owned(), value.to_owned()), None, "{name}");
        }
    }
    // What is left of the hour it was sealed for: a second may pass before the
    // answer is written.
    let session = cookies.get_mut("__Host-session").unwrap();
    let (attributes, left) = session.split_once("; Max-Age=").unwrap();
    let left: u64 = left.parse().unwrap();
    assert!((3540..=3600).contains(&left), "{left}");
    *session = attributes.to_owned();
    let csp = headers.remove("content-security-policy").unwrap();
    let nonce = csp.split("'nonce-").nth(1).unwrap().split('\'').next().unwrap().to_owned();
    assert!(nonce.len() >= 22, "128 bits: {nonce}");
    assert_eq!(
        csp.replace(&nonce, "N"),
        "default-src 'self'; script-src 'self' 'nonce-N'; style-src 'self' 'nonce-N'; \
         img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; \
         form-action 'self'"
    );
    // What the pipeline adds that is not about security.
    for unrelated in ["content-length", rustnative_server::deferred::OWNER] {
        headers.remove(unrelated);
    }
    let expected = [
        ("content-type", "text/plain; charset=utf-8"),
        (
            "permissions-policy",
            "accelerometer=(), ambient-light-sensor=(), bluetooth=(), camera=(), \
             clipboard-read=(), display-capture=(), geolocation=(), gyroscope=(), hid=(), \
             magnetometer=(), microphone=(), midi=(), payment=(), serial=(), usb=(), web-share=()",
        ),
        ("referrer-policy", "strict-origin-when-cross-origin"),
        ("strict-transport-security", "max-age=31536000; includeSubDomains"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
    ];
    let expected: BTreeMap<_, _> =
        expected.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
    assert_eq!(headers, expected);
    let expected = [
        // The page's script sends it back, so it may read it.
        ("__Host-csrf", "Path=/; Secure; SameSite=Strict"),
        ("__Host-session", "Path=/; Secure; HttpOnly; SameSite=Lax"),
    ];
    let expected: BTreeMap<_, _> =
        expected.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
    assert_eq!(cookies, expected);
    assert_eq!(
        Cookie::new("theme", "dark").unwrap().to_string(),
        "theme=dark; Path=/; Secure; HttpOnly; SameSite=Lax"
    );
}

#[test]
fn the_default_limits_are_these() {
    let loopback = ["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()];
    assert_eq!(
        Security::default(),
        Security {
            body_limit: 1024 * 1024,
            rate_limit: Some((120, Duration::from_secs(60))),
            csrf: true,
            hsts: true,
            cross_origin_isolation: false,
            capabilities: Vec::new(),
            trusted_proxies: loopback.to_vec(),
            max_connections: 1024,
            header_timeout: Duration::from_secs(30),
            min_send_rate: 4096,
            body_timeout: Duration::from_secs(30),
            handler_timeout: Duration::from_secs(60),
            shutdown_grace: Duration::from_secs(10),
        }
    );
}

// Task 8.2: OWASP's minimum for Argon2id.
#[test]
fn a_password_hash_costs_at_least_what_owasp_asks() {
    let stored = password::hash("a test password").unwrap();
    let mut parts = stored.split('$').skip(1);
    assert_eq!(parts.next(), Some("argon2id"));
    assert_eq!(parts.next(), Some("v=19"));
    let costs: BTreeMap<&str, u32> = parts
        .next()
        .unwrap()
        .split(',')
        .map(|cost| cost.split_once('=').unwrap())
        .map(|(name, value)| (name, value.parse().unwrap()))
        .collect();
    assert!(costs["m"] >= 19456 && costs["t"] >= 2 && costs["p"] >= 1, "{costs:?}");
    assert!(parts.next().unwrap().len() >= 22, "a 128-bit salt");
}

/// Each source file of this crate by its path under `src`, without its
/// comments and test module.
fn sources() -> BTreeMap<String, String> {
    let into = sources_of("rustnative-server");
    assert!(into.contains_key("auth/token.rs"), "the scan found the sources");
    into
}

/// The same of the crate in the folder `name` beside this one.
fn sources_of(name: &str) -> BTreeMap<String, String> {
    fn read(folder: &Path, root: &Path, into: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                read(&path, root, into);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let name = path.strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/");
                let text = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
                let code = text.split("#[cfg(test)]\nmod ").next().unwrap();
                let lines = code.lines().filter(|line| !line.trim_start().starts_with("//"));
                into.insert(name, lines.flat_map(|line| [line, "\n"]).collect());
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(name).join("src");
    let mut into = BTreeMap::new();
    read(&root, &root, &mut into);
    into
}

/// The lines of `code` that compare something named like a secret, each
/// with the lines before and after it that `rustfmt` wrapped from it.
fn compared_secrets(code: &str) -> Vec<String> {
    const SECRETS: [&str; 13] = [
        "token",
        "secret",
        "csrf",
        "signature",
        "verifier",
        "challenge",
        "nonce",
        "state",
        "password",
        "expose",
        "seal",
        "digest",
        "mac",
    ];
    let mut statements: Vec<String> = Vec::new();
    for line in code.lines().map(str::trim) {
        let goes_on = ["== ", "!= ", "."].iter().any(|start| line.starts_with(start));
        match statements.last_mut() {
            Some(before) if goes_on || before.ends_with(" ==") || before.ends_with(" !=") => {
                *before = format!("{before} {line}");
            }
            _ => statements.push(line.to_owned()),
        }
    }
    let secret = |text: &str| {
        let text = text.to_ascii_lowercase();
        text.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| SECRETS.contains(&word))
    };
    statements
        .into_iter()
        .filter(|line| line.contains(" == ") || line.contains(" != "))
        .filter(|line| secret(line))
        .collect()
}

// Task 8.2: `==` stops at the first difference, which times how much of a
// guess was right.
#[test]
fn no_secret_is_compared_with_the_equality_operator() {
    let planted = "if given_token == expected {\nif a.expose() != b {\nif name == key {\n\
                   let same = self.signature_of(message)\n    == given;\n\
                   let same = given ==\n    self.digest;\nlet same = 1;";
    assert_eq!(compared_secrets(planted).len(), 4, "the gate sees each: {planted}");
    // What holds secrets, with what each may compare: the crate, the lines
    // in it, and a file that must have been read.
    let crates: [(&str, &str, &[&str]); 5] = [
        (
            "rustnative-server",
            "auth/token.rs",
            // The form field's name, not its value.
            &[r#"(key, _)| key != "_csrf")"#, r#"(key == "_csrf").then_some(value)"#],
        ),
        (
            "rustnative-sync",
            "live.rs",
            // A session's own data: whether a screen changed since it was
            // sealed, whether that seal is the one last sent, whether an
            // event was refused, and whose session it is. And the lengths of
            // two passwords, which are not secret: one of another length is
            // compared all the same.
            &[
                "last.state == state",
                "sealed_sent.as_ref() != Some(sealed)",
                "state.refused != before",
                "session.owner == *principal",
                "held.len() == password.len()",
            ],
        ),
        // Which refresh a request waited for, and a state machine's states.
        (
            "rustnative-data",
            "http.rs",
            &["state.refreshes != *seen", "*from == state &&", "next != self.state"],
        ),
        // The type of an input.
        ("rustnative-web", "dom.rs", &[r#"self.get("type") == Some("password")"#]),
        // The progress of an operation, asked again until it changes, and
        // whose operation it is. Whether an idempotency key came again with
        // the same message: a digest of the message, which lets nobody in,
        // and the answer (422) says whether it matched.
        (
            "rustnative-durable",
            "operations.rs",
            &["last.as_ref() != Some(&state)", "entry.owner == owner", "self.digest != *digest"],
        ),
    ];
    for (name, holds, allowed) in crates {
        let sources = sources_of(name);
        assert!(sources.contains_key(holds), "{name}: the scan found the sources");
        let found: Vec<(&String, String)> = sources
            .iter()
            .flat_map(|(file, code)| {
                compared_secrets(code).into_iter().map(move |line| (file, line))
            })
            .collect();
        for (file, line) in &found {
            assert!(
                allowed.iter().any(|allowed| line.contains(allowed)),
                "{name} {file}: compare with `constant_time_eq`: {line}"
            );
        }
        for allowed in allowed {
            assert!(
                found.iter().any(|(_, line)| line.contains(allowed)),
                "{name}: nothing compares {allowed:?} any more; take it out of this list"
            );
        }
    }
}

/// Whether `code` formats a statement: a string that starts like one, in
/// a call that builds text.
fn formats_sql(code: &str) -> bool {
    ["format!(", "write!(", "writeln!(", "push_str("].iter().any(|build| {
        code.split(build).skip(1).any(|rest| {
            // The call's own string, not one of a later statement.
            let text = rest.split_once('"').filter(|(before, _)| !before.contains(';'));
            let text = text.map_or("", |(_, text)| text);
            ["SELECT ", "INSERT ", "UPDATE ", "DELETE ", "CREATE ", "DROP ", "ALTER ", "PRAGMA "]
                .iter()
                .any(|verb| text.starts_with(verb))
        })
    })
}

// Task L9a.5, L9-F13, L9-F17: names enter SQL only where `db::ident` quotes
// them; `data.rs` `a_name_is_never_read_as_sql` holds those files to it.
#[test]
fn sql_is_built_from_text_only_in_the_data_layer() {
    assert!(formats_sql(r#"let sql = format!("SELECT {a}");"#), "the gate sees one");
    let mut builds: Vec<String> = Vec::new();
    for (file, code) in sources() {
        if formats_sql(&code) {
            assert!(code.contains("quoted("), "{file} builds SQL without `db::ident`");
            assert!(!code.contains(r#"\"{"#) || file == "db/ident.rs", "{file} quotes by hand");
            builds.push(file);
        }
    }
    assert_eq!(
        builds,
        ["admin.rs", "db/mod.rs", "db/own_tables.rs", "db/policy.rs", "db/schema.rs"]
    );
}

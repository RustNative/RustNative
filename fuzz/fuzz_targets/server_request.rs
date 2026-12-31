//! What a server reads from another machine: the first byte picks the
//! reader — a form body or query string (into a map and into typed
//! fields), the `Cookie` lines (against a reference reading),
//! `X-Forwarded-For` behind a trusted proxy, `traceparent`, a chunked
//! HTTP/1.1 body, a function URL event, a bearer token, and a passkey's
//! COSE key.
#![no_main]
use std::collections::HashMap;
use std::net::IpAddr;

use http::{HeaderMap, HeaderValue};
use libfuzzer_sys::fuzz_target;
use rustnative_observe::trace::SpanContext;
use rustnative_server::Security;
use rustnative_server::auth::token::TokenSigner;
use rustnative_server::config::Secret;
use rustnative_server::fuzzing::{chunked, cose_key, lambda_event};
use rustnative_web::request::{MAX_FIELDS, form_pairs, from_pairs};

/// Stands in for a server function's arguments. A JSON body is read by
/// `serde_json` itself and is not fuzzed here.
#[derive(serde::Deserialize)]
#[allow(dead_code, reason = "only parsed")]
struct Fields {
    name: Option<String>,
    count: Option<i64>,
    ratio: Option<f64>,
    on: Option<bool>,
    tags: Option<Vec<String>>,
}

/// One header per line of `text`, under `name`.
fn headers(name: &'static str, text: &[u8]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for line in text.split(|&byte| byte == b'\n') {
        if let Ok(value) = HeaderValue::from_bytes(line) {
            map.append(name, value);
        }
    }
    map
}

/// The reference reading of cookie `name`: the first `;`-separated pair,
/// in header order, that is `name=value` once the spaces and tabs around it
/// are dropped (RFC 6265 § 5.4's `cookie-string`).
fn cookie<'a>(map: &'a HeaderMap, name: &str) -> Option<&'a str> {
    for header in map.get_all("cookie") {
        for pair in header.as_bytes().split(|&byte| byte == b';') {
            let Ok(pair) = std::str::from_utf8(pair) else { continue };
            let pair = pair.trim_matches([' ', '\t']);
            if let Some(value) = pair.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')) {
                return Some(value);
            }
        }
    }
    None
}

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else { return };
    let text = String::from_utf8_lossy(rest);
    match pick % 8 {
        0 => {
            if let Ok(pairs) = form_pairs(&text) {
                assert!(pairs.len() <= MAX_FIELDS);
                let _ = from_pairs::<HashMap<String, String>>(pairs.clone());
                let _ = from_pairs::<Fields>(pairs);
            }
        }
        1 => {
            let map = headers("cookie", rest);
            for name in ["__Host-session", "_csrf", "a", ""] {
                assert_eq!(rustnative_server::fuzzing::cookie(&map, name), cookie(&map, name));
            }
        }
        2 => {
            let proxy: IpAddr = [10, 0, 0, 1].into();
            let security = Security { trusted_proxies: vec![proxy], ..Security::default() };
            let map = headers("x-forwarded-for", rest);
            let client = security.client_address(Some(proxy), &map);
            assert!(client.is_some(), "a known peer always yields a client");
            assert!(security.client_address(None, &map).is_none());
        }
        3 => {
            if let Some(context) = SpanContext::from_traceparent(&text) {
                // What is sent on is what was read: the same ids and flag.
                let sent = context.traceparent();
                assert!(text.trim().get(2..).is_some_and(|rest| rest.starts_with(&sent[2..53])));
                assert_eq!(SpanContext::from_traceparent(&sent), Some(context));
            }
        }
        4 => {
            if let Some(length) = chunked(rest) {
                assert!(length < rest.len(), "more came out than was carried");
            }
        }
        5 => {
            if let Ok(event) = serde_json::from_slice(rest) {
                if let Some(length) = lambda_event(&event) {
                    assert!(length <= rest.len(), "a body longer than its event");
                }
            }
        }
        6 => {
            let signer = TokenSigner::new(Secret::new([9; 32]));
            assert!(signer.verify(&text).is_none(), "a token nobody signed");
        }
        _ => {
            let _ = cose_key(rest);
        }
    }
});

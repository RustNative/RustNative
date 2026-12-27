//! The portable services against the device's own (Phase 6). Each runs on
//! the instrumentation thread, as a service called from a background task
//! does; what needs the main thread gets there through the services' own
//! posting, while the main looper keeps running.

use std::future::Future;
use std::time::Duration;

use rustnative_core::i18n::{Date, DateStyle, LocaleService};
use rustnative_core::industrial::{PrintJob, PrintService};
use rustnative_core::product::{CommerceService, PushService, SecureStorage};
use rustnative_core::{
    ClipboardService, FileDialogKind, FileDialogRequest, FileDialogService, HttpRequest,
    HttpService, Locale, Permission, PermissionService, PermissionState, StateStore, SystemService,
    UrlPolicy,
};
use rustnative_data::{Conditions, ImageDecoder};

use super::harness::{Instrumentation, java};
use crate::jni_host::{Arg, Class, call};
use crate::services::{
    AndroidClipboard, AndroidConditions, AndroidFileDialogs, AndroidHttp, AndroidLocale,
    AndroidPermissions, AndroidPrinting, AndroidPush, AndroidSecureStorage, AndroidStore,
    AndroidSystem, BitmapDecoder, FileStateStore, cache_dir,
};

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

pub(super) fn the_clipboard_round_trips(_: &Instrumentation) {
    block_on(AndroidClipboard.write_text("from the suite".into())).expect("written");
    let read = block_on(AndroidClipboard.read_text()).expect("read");
    // Not `assert_eq!`: it prints what was read, perhaps the user's own.
    assert!(read.as_deref() == Some("from the suite"), "another text");
}

pub(super) fn a_url_nothing_opens_says_so(_: &Instrumentation) {
    let policy = UrlPolicy::default().allow_scheme("rustnative-nothing-handles-this").unwrap();
    let system = AndroidSystem::default().with_url_policy(policy);
    let error = block_on(system.open_url("rustnative-nothing-handles-this://x".into()))
        .expect_err("unhandled");
    assert!(error.to_string().contains("nothing on this device opens"), "{error}");
    let error = block_on(AndroidSystem::default().open_url("file:///sdcard/x".into()))
        .expect_err("refused");
    assert!(error.to_string().contains("not opened"), "{error}");
}

// U45 review R14: only a refusal was tested, so an opener that was never
// called would have passed.
pub(super) fn a_url_the_policy_allows_reaches_what_opens_it(instrumentation: &Instrumentation) {
    let watch = |on| {
        call(&instrumentation.0, "watchUrls", "(Z)V", &[Arg::Bool(on)]).expect("watched");
    };
    let urls =
        ["https://example.com/a?b=c&d#e", "mailto:someone@example.com", "file:///etc/passwd"];
    watch(true);
    let answers = urls.map(|url| {
        let answer = block_on(AndroidSystem::default().open_url(url.into()));
        let opened = call(&instrumentation.0, "opened", "()[Ljava/lang/String;", &[]);
        (answer.is_ok(), opened.expect("what was opened").strings())
    });
    watch(false);
    for (url, (answered, opened)) in urls.into_iter().zip(answers) {
        let allowed = !url.starts_with("file:");
        assert_eq!(answered, allowed, "{url}");
        let expected = if allowed { vec!["android.intent.action.VIEW", url] } else { Vec::new() };
        assert_eq!(opened, expected, "what {url} opened");
    }
}

pub(super) fn a_notification_posts_on_its_channel_with_its_actions(
    instrumentation: &Instrumentation,
) {
    let package = package();
    instrumentation.shell(&format!("pm grant {package} android.permission.POST_NOTIFICATIONS"));
    let system = AndroidSystem::on_channel("suite");
    let id = system
        .notify_with_actions("Suite", "A notification", &[("archive".into(), "Archive".into())])
        .expect("posted");
    let showing = || java(Class::Services, "notificationShowing", "(I)Z", &[Arg::Int(id)]).bool();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !showing() {
        assert!(std::time::Instant::now() < until, "the notification never showed");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        java(Class::Services, "channelExists", "(Ljava/lang/String;)Z", &[Arg::Str("suite")])
            .bool(),
        "the channel was created"
    );
    java(Class::Services, "cancelNotification", "(I)V", &[Arg::Int(id)]);
}

pub(super) fn permission_states_follow_the_system(instrumentation: &Instrumentation) {
    // Revoking a granted runtime permission kills the process (Android's
    // rule), so the suite reads the states it can reach without that: a
    // declared permission never asked for, then granted.
    let package = package();
    let before = AndroidPermissions.state(Permission::Camera).expect("state");
    assert!(matches!(before, PermissionState::NotAsked | PermissionState::Granted), "{before:?}");
    instrumentation.shell(&format!("pm grant {package} android.permission.CAMERA"));
    assert_eq!(
        AndroidPermissions.state(Permission::Camera).expect("state"),
        PermissionState::Granted
    );
    // A request for what is granted answers at once, without a prompt.
    assert_eq!(
        block_on(AndroidPermissions.request(Permission::Camera)).expect("answered"),
        PermissionState::Granted
    );
    // Undeclared in the manifest: never grantable, and not a crash.
    let contacts = AndroidPermissions.state(Permission::Contacts).expect("state");
    assert!(!contacts.allows_use(), "{contacts:?}");
}

pub(super) fn secure_storage_round_trips_in_the_keystore(instrumentation: &Instrumentation) {
    let store = AndroidSecureStorage;
    store.put("token", b"s3cret").expect("sealed");
    assert_eq!(store.get("token").expect("opened").as_deref(), Some(&b"s3cret"[..]));
    store.put("token", b"rotated").expect("replaced");
    assert_eq!(store.get("token").expect("opened").as_deref(), Some(&b"rotated"[..]));
    store.delete("token").expect("deleted");
    assert_eq!(store.get("token").expect("opened"), None);
    // A phone keeps the key in its TEE or StrongBox; the emulator's
    // Keystore is software, and the answer says so.
    let emulator = instrumentation.shell("getprop ro.kernel.qemu").trim() == "1"
        || instrumentation.shell("getprop ro.boot.qemu").trim() == "1";
    assert_eq!(
        store.traits().hardware_backed,
        !emulator,
        "the answer is the device's (emulator: {emulator})"
    );
}

pub(super) fn http_honours_the_platform_policy_and_pins(_: &Instrumentation) {
    // The network security config's default: no cleartext to any host (the
    // suite's own config allows 127.0.0.1 alone).
    let error = block_on(AndroidHttp::new().execute(HttpRequest::get("http://localhost:9/")))
        .expect_err("cleartext");
    assert!(error.to_string().to_lowercase().contains("cleartext"), "{error}");
    // A pinned host is never reached over plain HTTP.
    let pins = rustnative_core::CertificatePins::new().pin("example.com", [0; 32]).expect("a host");
    let pinned = AndroidHttp::new().with_pins(pins.clone());
    let error =
        block_on(pinned.execute(HttpRequest::get("http://example.com/"))).expect_err("pinned");
    assert!(error.to_string().contains("pinned"), "{error}");
    assert!(AndroidConditions.network(), "this suite runs on a device with a network");
    {
        let response =
            block_on(AndroidHttp::new().execute(HttpRequest::get("https://example.com/")))
                .expect("a response");
        assert_eq!(response.status(), 200);
        assert!(String::from_utf8_lossy(response.body_bytes()).contains("Example Domain"));
        let error = block_on(pinned.execute(HttpRequest::get("https://example.com/")))
            .expect_err("a wrong pin");
        assert!(error.to_string().contains("matches none of its pins"), "{error}");
        // L6-F33: with the pin the server's certificate has, a request with a
        // body is answered; with a wrong one, refused as one without is.
        let post = || {
            HttpRequest::new(rustnative_core::Method::Post, "https://example.com/")
                .body(b"a body".to_vec())
        };
        let right = rustnative_core::CertificatePins::new()
            .pin("example.com", shown(&error))
            .expect("a host");
        let answer = block_on(AndroidHttp::new().with_pins(right).execute(post()));
        assert!(answer.expect("a pinned request with a body").status() >= 200);
        let refused = block_on(pinned.execute(post())).expect_err("a wrong pin");
        assert!(refused.to_string().contains("matches none of its pins"), "{refused}");
    }
}

/// The digest a refusal names, of the certificate that was shown.
fn shown(error: &rustnative_core::ServiceError) -> [u8; 32] {
    let error = error.to_string();
    let digest = error.rsplit(' ').next().unwrap_or_default();
    let digest: Vec<u8> = digest
        .as_bytes()
        .chunks_exact(2)
        .filter_map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect();
    digest.try_into().unwrap_or_else(|_| panic!("no digest in: {error}"))
}

/// Trusts the suite's TLS server until it goes, however the test ends.
struct Trusted;

impl Trusted {
    fn new() -> Self {
        java(Class::Probe, "tlsTrusted", "(Z)V", &[Arg::Bool(true)]);
        Self
    }
}

impl Drop for Trusted {
    fn drop(&mut self) {
        java(Class::Probe, "tlsTrusted", "(Z)V", &[Arg::Bool(false)]);
    }
}

// L6-F33: a certificate from a trusted authority, but not the pinned one.
// The server is the witness: it says what it was sent.
pub(super) fn a_server_without_the_pinned_certificate_is_sent_nothing(_: &Instrumentation) {
    use rustnative_core::{CertificatePins, Method};
    let port = match java(Class::Probe, "tlsServer", "()I", &[]) {
        crate::jni_host::Ret::Int(port) => port,
        other => panic!("no port: {other:?}"),
    };
    let _trusted = Trusted::new();
    let received = || {
        java(Class::Probe, "tlsReceived", "()Ljava/lang/String;", &[]).string().unwrap_or_default()
    };
    let url = format!("https://localhost:{port}/private");
    let secret = |method, url: &str| {
        HttpRequest::new(method, url).header("X-Secret", "s3cret").expect("a header")
    };
    // Unpinned, it is a server like any other, and hears the request.
    let unpinned = secret(Method::Get, &url).redirects(rustnative_core::services::Redirects::Stop);
    block_on(AndroidHttp::new().execute(unpinned)).expect("an answer");
    assert!(received().contains("s3cret"), "the server says what it hears");

    let wrong = AndroidHttp::new()
        .with_pins(CertificatePins::new().pin("localhost", [0; 32]).expect("a host"));
    let refused = block_on(wrong.execute(secret(Method::Get, &url))).expect_err("a wrong pin");
    let digest = shown(&refused);
    let sending = secret(Method::Post, &url).body(b"s3cret".to_vec());
    shown(&block_on(wrong.execute(sending)).expect_err("a wrong pin"));
    // The spellings Android's own client reads as the same host.
    for spelled in ["%6Cocalhost", "ｌocalhost", "localhost.", "LOCALHOST", "x@localhost"] {
        let url = format!("https://{spelled}:{port}/private");
        block_on(wrong.execute(secret(Method::Get, &url))).expect_err(spelled);
    }
    let split = format!("https://localhost:{port}\\.example/");
    block_on(wrong.execute(secret(Method::Get, &split))).expect_err("a backslash");
    // Led there by a host without pins, under its name and under another.
    for host in ["localhost", "%6Cocalhost"] {
        let location = format!("Location: https://{host}:{port}/private\r\n");
        let from = loopback(move |_| answer("302 Found", &location, ""));
        let first = format!("http://127.0.0.1:{from}/");
        block_on(wrong.execute(HttpRequest::get(first))).expect_err(host);
    }
    assert_eq!(received(), "", "nothing reached a server without the pinned certificate");

    // The pinned certificate is answered, and its redirect is the answer:
    // what was meant for this host does not go on to another.
    let right = AndroidHttp::new()
        .with_pins(CertificatePins::new().pin("LOCALHOST.", digest).expect("a host"));
    let moved = block_on(right.execute(secret(Method::Get, &url))).expect("an answer");
    assert_eq!(moved.status(), 302);
    assert!(received().contains("s3cret"));
    // The next request is held to its own pins, not to that connection's.
    shown(&block_on(wrong.execute(secret(Method::Get, &url))).expect_err("a wrong pin"));
    assert_eq!(received(), "");
}

/// The application's cache of HTTP answers, until it goes.
struct Cache;

impl Cache {
    fn new() -> Self {
        java(Class::Probe, "httpCache", "(Z)V", &[Arg::Bool(true)]);
        Self
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        java(Class::Probe, "httpCache", "(Z)V", &[Arg::Bool(false)]);
    }
}

// Re-review R1: with a verifier for each request, no connection was used
// twice, not even by a client without pins, whose cached answers failed.
pub(super) fn a_connection_is_reused_only_under_the_pins_that_approved_it(_: &Instrumentation) {
    use rustnative_core::CertificatePins;
    let port = java(Class::Probe, "tlsServer", "()I", &[]).int();
    let _trusted = Trusted::new();
    let url = format!("https://localhost:{port}/");
    let get = |client: &AndroidHttp| {
        let request = HttpRequest::get(&url).redirects(rustnative_core::services::Redirects::Stop);
        block_on(client.execute(request))
    };
    let made = || java(Class::Probe, "tlsConnections", "()I", &[]).int();
    let received = || {
        java(Class::Probe, "tlsReceived", "()Ljava/lang/String;", &[]).string().unwrap_or_default()
    };
    let pinned = |digest| {
        AndroidHttp::new()
            .with_pins(CertificatePins::new().pin("localhost", digest).expect("a host"))
    };

    let plain = AndroidHttp::new();
    for _ in 0..2 {
        get(&plain).expect("an answer");
    }
    assert_eq!(made(), 1, "two requests without pins share a connection");
    let wrong = pinned([0; 32]);
    received();
    let digest = shown(&get(&wrong).expect_err("a wrong pin"));
    let right = pinned(digest);
    for client in [&right, &right.clone()] {
        assert_eq!(get(client).expect("an answer").status(), 302);
    }
    assert_eq!(made(), 1, "a client with pins reuses its own, and not one made without pins");
    // Both connections are open, and neither was let through by these.
    received();
    shown(&get(&wrong).expect_err("a wrong pin"));
    assert_eq!((made(), received().as_str()), (0, ""), "sent over another's connection");
    get(&pinned(digest)).expect("an answer");
    assert_eq!(made(), 1, "another client with the same pins makes its own");

    // The application's cache answers a client without pins, and no other.
    let _cache = Cache::new();
    get(&plain).expect("an answer");
    received();
    get(&plain).expect("a cached answer");
    assert_eq!(received(), "", "the cache answered");
    get(&right).expect("an answer");
    assert_ne!(received(), "", "a client with pins hears the server");
}

// Re-review R2: the person left for the launcher, came back through the
// icon, and was never asked again.
pub(super) fn an_updates_question_is_asked_again_when_it_was_lost(
    instrumentation: &Instrumentation,
) {
    let activity = super::harness::on_main(super::harness::test_activity);
    let seen = call(
        &instrumentation.0,
        "lostQuestion",
        "(Landroid/app/Activity;)[Ljava/lang/String;",
        &[Arg::Obj(&activity)],
    )
    .expect("the update was opened")
    .strings();
    assert_eq!(
        seen,
        ["1", "1", "1", "2", "2", "0"],
        "shown; back just now; under the dialog; back for good; accepted; declined"
    );
}

pub(super) fn an_update_that_ends_says_how(instrumentation: &Instrumentation) {
    let ended = call(&instrumentation.0, "endedUpdates", "()[Ljava/lang/String;", &[])
        .expect("the updates were opened")
        .strings();
    assert_eq!(
        ended,
        [
            "the installation was declined: said",
            "the installer ended the update without saying why",
            "0"
        ],
        "declined; gone without a word; sessions left by a process that is gone"
    );
}

// Re-review R3: side by side, the other window's pause left none in front.
pub(super) fn the_window_still_in_front_counts(_: &Instrumentation) {
    let front = super::harness::on_main(|| {
        java(
            Class::Instrumentation,
            "front",
            "(Landroid/app/Activity;)Ljava/lang/String;",
            &[Arg::Obj(&super::harness::test_activity())],
        )
        .string()
    });
    assert_eq!(
        front.as_deref(),
        Some("false true true"),
        "beside another; the other paused; none resumed"
    );
}

// L6-F59: an update that arrives while the person is elsewhere.
pub(super) fn an_updates_question_waits_for_an_activity_and_not_for_ever(
    instrumentation: &Instrumentation,
) {
    let activity = super::harness::on_main(super::harness::test_activity);
    let seen = call(
        &instrumentation.0,
        "unansweredUpdate",
        "(Landroid/app/Activity;)[Ljava/lang/String;",
        &[Arg::Obj(&activity)],
    )
    .expect("the update was opened")
    .strings();
    assert_eq!(
        seen,
        ["0", "1", "1", "nobody confirmed the update in time", "0"],
        "asked while paused, once resumed, resumed again; the outcome; earlier sessions left"
    );
}

/// A server on 127.0.0.1 that answers each request by its path, for as long
/// as the suite's process lives.
pub(super) fn loopback(answer: impl Fn(&str) -> Vec<u8> + Send + 'static) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("an address").port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let head = String::from_utf8_lossy(&request[..read]).into_owned();
            if let Err(error) = stream.write_all(&answer(head.split(' ').nth(1).unwrap_or("/"))) {
                rustnative_core::log::error(&format!(
                    "the suite's server could not answer: {error}"
                ));
            }
        }
    });
    port
}

/// An HTTP answer that closes its connection.
pub(super) fn answer(status: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

// `HttpRequest::redirected` answers a request that follows none itself, so a
// client that asked it for the policy went one hop and no further.
pub(super) fn redirects_are_followed_as_far_as_the_request_allows(_: &Instrumentation) {
    let port = loopback(|path| match path {
        "/1" => answer("302 Found", "Location: /2\r\n", ""),
        "/2" => answer("302 Found", "Location: /3\r\n", ""),
        "/3" => answer("302 Found", "Location: /end\r\n", ""),
        "/end" => answer("200 OK", "", "the end"),
        _ => answer("302 Found", "Location: /round\r\n", ""),
    });
    let get = |path: &str| HttpRequest::get(format!("http://127.0.0.1:{port}{path}"));
    let client = AndroidHttp::new();
    let end = block_on(client.execute(get("/1"))).expect("an answer");
    assert_eq!((end.status(), end.body_bytes()), (200, b"the end".as_slice()));
    let stop = get("/1").redirects(rustnative_core::services::Redirects::Stop);
    assert_eq!(block_on(client.execute(stop)).expect("an answer").status(), 302);
    block_on(client.execute(get("/round"))).expect_err("a circle");
}

/// The real client, against the suite's own server.
struct Loopback(u16);

impl rustnative_conformance::services::ServiceHost for Loopback {
    fn services(&self) -> rustnative_core::Services {
        rustnative_core::Services::default().with_http(std::sync::Arc::new(AndroidHttp::new()))
    }
    fn block_on<F: Future>(&self, future: F) -> F::Output {
        block_on(future)
    }
    fn http_origin(&self) -> Option<String> {
        Some(format!("http://127.0.0.1:{}", self.0))
    }
}

pub(super) fn the_client_keeps_the_conformance_suites_http_promises(_: &Instrumentation) {
    let port = loopback(|path| match path {
        "/conformance/moved" => answer("302 Found", "Location: /conformance/echo\r\n", ""),
        _ => answer("200 OK", "X-Conformance: yes\r\n", "hello"),
    });
    assert_eq!(
        rustnative_conformance::services::http(&Loopback(port)),
        rustnative_conformance::services::Outcome::Passed
    );
}

pub(super) fn icu_formats_collates_and_cases(_: &Instrumentation) {
    let german = Locale::new("de-DE");
    assert_eq!(AndroidLocale.format_number(&german, 1234.5, 2), "1.234,50");
    assert!(AndroidLocale.format_currency(&german, 3.5, "EUR").contains('€'));
    let date = AndroidLocale.format_date(
        &Locale::new("en-US"),
        Date { year: 2026, month: 9, day: 24 },
        DateStyle::Long,
    );
    assert_eq!(date, "September 24, 2026");
    // Swedish sorts ä after z; English beside a.
    assert_eq!(AndroidLocale.compare(&Locale::new("sv-SE"), "ä", "z"), std::cmp::Ordering::Greater);
    assert_eq!(AndroidLocale.compare(&Locale::new("en-US"), "ä", "z"), std::cmp::Ordering::Less);
    assert_eq!(AndroidLocale.to_upper(&Locale::new("tr-TR"), "i"), "İ");
}

fn bmp() -> Vec<u8> {
    // 4×2, 24-bit, all red.
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54_u32 + 24).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54_u32.to_le_bytes());
    out.extend_from_slice(&40_u32.to_le_bytes());
    out.extend_from_slice(&4_i32.to_le_bytes());
    out.extend_from_slice(&2_i32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&24_u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for _ in 0..8 {
        out.extend_from_slice(&[0, 0, 255]);
    }
    out
}

pub(super) fn images_decode_and_downscale(_: &Instrumentation) {
    let image = BitmapDecoder.decode(&bmp(), Some((2, 2))).expect("decoded");
    assert_eq!((image.width(), image.height()), (2, 1));
    assert_eq!(&image.pixels()[..4], &[255, 0, 0, 255], "RGBA red");
    assert_eq!(BitmapDecoder.dimensions(&bmp()), Some((4, 2)), "read without decoding");
    let whole = BitmapDecoder.decode(&bmp(), None).expect("decoded");
    assert_eq!((whole.width(), whole.height()), (4, 2));
    assert!(BitmapDecoder.decode(b"not an image", None).is_err());
    let _ = AndroidConditions.charging();
}

pub(super) fn a_share_opens_the_share_sheet(instrumentation: &Instrumentation) {
    call(&instrumentation.0, "watchChoosers", "()V", &[]).expect("watching");
    AndroidSystem::default().share("hello", Some("Suite")).expect("offered");
    let opened = call(&instrumentation.0, "choosers", "()I", &[]).expect("counted").int();
    assert_eq!(opened, 1);
}

pub(super) fn a_print_job_becomes_a_pdf(_: &Instrumentation) {
    let output = cache_dir().expect("a cache directory").join("suite.pdf");
    // What an earlier run printed must not pass for this one's (L6-F48).
    match std::fs::remove_file(&output) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => panic!("{error}"),
        _ => {}
    }
    let job = PrintJob {
        title: "Suite".into(),
        pages: vec![vec!["Line one".into(), "Line two".into()], vec!["Page two".into()]],
        printer: None,
        output: Some(output.clone()),
    };
    AndroidPrinting.print(&job).expect("printed");
    let pdf = std::fs::read(&output).expect("the PDF");
    assert!(pdf.starts_with(b"%PDF"), "a PDF");
    assert_eq!(
        String::from_utf8_lossy(&pdf).matches("/Type /Page\n").count()
            + String::from_utf8_lossy(&pdf).matches("/Type /Page ").count(),
        2,
        "two pages"
    );
}

pub(super) fn state_persists_in_the_application_files(_: &Instrumentation) {
    let store = FileStateStore::for_application().expect("a store");
    assert!(store.directory().ends_with("rustnative/state"));
    store.save("suite", b"kept").expect("saved");
    let reopened = FileStateStore::for_application().expect("a store");
    assert_eq!(reopened.load("suite").expect("loaded").as_deref(), Some(&b"kept"[..]));
    reopened.remove("suite").expect("removed");
}

pub(super) fn push_and_billing_say_why_they_are_unavailable(_: &Instrumentation) {
    let push = block_on(AndroidPush.register(&["news".into()])).expect_err("no Firebase here");
    assert!(push.reason.contains("Firebase"), "{}", push.reason);
    let store = block_on(AndroidStore.products()).expect_err("no billing");
    assert!(store.reason.contains("Play Billing"), "{}", store.reason);
}

pub(super) fn a_dismissed_document_picker_answers_none(instrumentation: &Instrumentation) {
    let request = FileDialogRequest {
        kind: FileDialogKind::OpenFile,
        title: None,
        filters: vec![("Text".into(), vec!["txt".into()])],
        owner: None,
    };
    let (answered, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || answered.send(block_on(AndroidFileDialogs.show(request))));
    // The picker is another application's activity: wait for it, then back out.
    let until = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let front = instrumentation.shell("dumpsys activity activities");
        let resumed = front
            .lines()
            .find(|line| line.contains("topResumedActivity") || line.contains("mResumedActivity"))
            .unwrap_or_default()
            .to_owned();
        if !resumed.is_empty() && !resumed.contains(&package()) {
            break;
        }
        assert!(std::time::Instant::now() < until, "the picker never came up: {resumed}");
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_millis(500));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asserts on the effect below, not on what the call returns"
    )]
    let _ = call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(4)]);
    // Bounded: a picker that never answers fails here, not the whole run.
    let chosen = answer
        .recv_timeout(Duration::from_secs(15))
        .expect("the picker answered in time")
        .expect("answered");
    assert_eq!(chosen, None, "backing out chooses nothing");
    instrumentation.bring_to_front();
}

pub(super) fn package() -> String {
    java(Class::Services, "packageName", "()Ljava/lang/String;", &[]).string().unwrap_or_default()
}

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
    HttpService, Locale, Permission, PermissionService, PermissionState, ServiceErrorKind,
    StateStore, SystemService, UrlPolicy,
};
use rustnative_data::{Conditions, ImageDecoder};

use super::harness::{Instrumentation, java, on_main};
use crate::jni_host::{Arg, Class, call};
use crate::services::{
    AndroidClipboard, AndroidConditions, AndroidDocuments, AndroidFileDialogs, AndroidHttp,
    AndroidLocale, AndroidPermissions, AndroidPrinting, AndroidPush, AndroidSecureStorage,
    AndroidStore, AndroidSystem, AndroidWork, BitmapDecoder, FileStateStore, cache_dir,
};
use crate::update::{
    AndroidUpdater, Decision, PayloadKind, TrustedKey, UpdateError, UpdateManifest, from_play,
    public_key,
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

// A service may be called from any thread. Before Android 9 the clipboard's
// was refused to one without a looper, until the main thread had asked for it.
pub(super) fn every_system_service_is_there_on_any_thread(_: &Instrumentation) {
    let failures =
        java(Class::Probe, "servicesOffTheMainThread", "()Ljava/lang/String;", &[]).string();
    assert_eq!(failures.as_deref(), Some(""));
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

/// Two permissions no other test asks for, as the suite's application has
/// them from before it was ever asked.
struct NeverAsked<'a>(&'a Instrumentation);

impl<'a> NeverAsked<'a> {
    const NAMES: [&'static str; 3] =
        ["BLUETOOTH_CONNECT", "READ_MEDIA_IMAGES", "READ_MEDIA_VISUAL_USER_SELECTED"];

    fn begin(instrumentation: &'a Instrumentation) -> Self {
        Self::forget(instrumentation);
        Self(instrumentation)
    }

    fn forget(instrumentation: &Instrumentation) {
        for name in Self::NAMES {
            instrumentation.shell(&format!(
                "pm clear-permission-flags {} android.permission.{name} user-set user-fixed",
                package()
            ));
        }
        java(Class::Probe, "forgetAsked", "()V", &[]);
    }
}

impl Drop for NeverAsked<'_> {
    fn drop(&mut self) {
        Self::forget(self.0);
    }
}

/// What a request for a permission is answered with.
type Answered = std::sync::mpsc::Receiver<Result<PermissionState, rustnative_core::ServiceError>>;

fn ask(permission: Permission) -> Answered {
    let (answered, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || answered.send(block_on(AndroidPermissions.request(permission))));
    answer
}

fn told(answer: &Answered, what: &str) -> PermissionState {
    let answer = answer
        .recv_timeout(Duration::from_secs(15))
        .unwrap_or_else(|_| panic!("{what}: nobody was told"));
    answer.expect("a state")
}

fn state(permission: Permission) -> PermissionState {
    AndroidPermissions.state(permission).expect("a state")
}

/// Android's question about a permission, answered as a person does.
struct Prompt<'a>(&'a Instrumentation);

impl Prompt<'_> {
    fn begin(instrumentation: &Instrumentation) -> Prompt<'_> {
        if instrumentation.api_level() < 34 {
            super::harness::skip("the suite presses the buttons of Android 14's questions");
        }
        Prompt(instrumentation)
    }

    fn press(&self, ids: &[&str]) -> bool {
        let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        call(&self.0.0, "pressInPrompt", "([Ljava/lang/String;)Z", &[Arg::Strs(&ids)])
            .is_ok_and(crate::jni_host::Ret::bool)
    }

    /// Waits until it is there.
    fn comes(&self, what: &str) {
        let end = std::time::Instant::now() + Duration::from_secs(15);
        while !self.press(&[]) {
            assert!(std::time::Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Closes it without a choice, a second after it came.
    fn close(&self) {
        std::thread::sleep(Duration::from_secs(1));
        call(&self.0.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(4)]).expect("back");
    }

    /// Refuses, again until somebody is told: a prompt that is on its way out
    /// still has its buttons, and one more press does nothing there.
    fn refuse(&self, answer: &Answered, what: &str) -> PermissionState {
        const REFUSE: [&str; 2] =
            ["permission_deny_button", "permission_deny_and_dont_ask_again_button"];
        let end = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            self.press(&REFUSE);
            if let Ok(answer) = answer.recv_timeout(Duration::from_millis(300)) {
                return answer.expect("a state");
            }
            assert!(std::time::Instant::now() < end, "{what}: nobody was told");
        }
    }
}

// The first of two requests had the only prompt Android shows an activity,
// and the other was "permanently denied" with nobody asked; so was one whose
// prompt the person closed.
pub(super) fn only_a_refusal_refuses_a_permission(instrumentation: &Instrumentation) {
    use PermissionState::{Denied, NotAsked, PermanentlyDenied};
    let prompt = Prompt::begin(instrumentation);
    let _again = NeverAsked::begin(instrumentation);
    assert_eq!((state(Permission::Bluetooth), state(Permission::Photos)), (NotAsked, NotAsked));

    // Two at once: each has its own prompt, one after the other.
    let first = ask(Permission::Bluetooth);
    prompt.comes("the first prompt");
    let second = ask(Permission::Photos);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(state(Permission::Photos), NotAsked, "it waits for the first");
    assert!(second.try_recv().is_err(), "nobody was asked, and nobody is told");
    assert_eq!(prompt.refuse(&first, "refused"), Denied);
    assert_eq!(prompt.refuse(&second, "refused after the first"), Denied);

    // Closed without a choice: the state is what it was.
    java(Class::Probe, "forgetAsked", "()V", &[]);
    let closed = ask(Permission::Bluetooth);
    prompt.comes("a prompt again");
    prompt.close();
    assert_eq!(told(&closed, "closed after a refusal"), Denied);
    NeverAsked::forget(instrumentation);
    let closed = ask(Permission::Bluetooth);
    prompt.comes("the prompt of one never asked");
    prompt.close();
    assert_eq!(told(&closed, "closed"), NotAsked);

    // Refused twice, Android asks no more; nor does it when that is not
    // remembered here, neither the one nor the other.
    for wanted in [Denied, PermanentlyDenied] {
        java(Class::Probe, "forgetAsked", "()V", &[]);
        let answer = ask(Permission::Bluetooth);
        prompt.comes("each its prompt");
        // As long as a person takes: an answer at once is Android's own.
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(prompt.refuse(&answer, "refused"), wanted);
    }
    assert_eq!(told(&ask(Permission::Bluetooth), "at once"), PermanentlyDenied);
    java(Class::Probe, "forgetAsked", "()V", &[]);
    assert_eq!(told(&ask(Permission::Bluetooth), "with no prompt"), PermanentlyDenied);
    // One the manifest does not name is nobody's to allow.
    assert_eq!(told(&ask(Permission::Contacts), "undeclared"), PermanentlyDenied);
    instrumentation.bring_to_front();
}

// Android shows no prompt for an application nobody looks at. A request made
// then waits for the person.
pub(super) fn a_request_made_out_of_sight_waits_for_the_person(instrumentation: &Instrumentation) {
    let prompt = Prompt::begin(instrumentation);
    let _again = NeverAsked::begin(instrumentation);
    instrumentation.shell("input keyevent KEYCODE_HOME");
    instrumentation.wait_for("the application to leave", Duration::from_secs(10), || {
        java(Class::Services, "resumed", "()Landroid/app/Activity;", &[]).obj().is_none()
    });
    let answer = ask(Permission::Bluetooth);
    std::thread::sleep(Duration::from_secs(1));
    let told_or_asked = (answer.try_recv().is_ok(), prompt.press(&[]));
    instrumentation.bring_to_front();
    assert_eq!(told_or_asked, (false, false), "it waits");
    prompt.comes("the prompt, once the person is back");
    assert_eq!(prompt.refuse(&answer, "refused"), PermissionState::Denied);
}

// An application's own activity around a `RustNativeView` tells nobody what
// Android answered. Made anew while the prompt was up it was another one, the
// request was never over, and no other was made in this process. One that
// ended soon after it had asked was a refusal, for good.
pub(super) fn a_request_outlives_an_activity_and_no_more(instrumentation: &Instrumentation) {
    use PermissionState::{Denied, NotAsked};
    let hosts = || on_main(|| java(Class::Probe, "hosts", "()I", &[]).int());
    let host = |name: &'static str| on_main(move || java(Class::Probe, name, "()V", &[]));
    let open = || {
        let before = hosts();
        on_main(|| {
            let args = [Arg::Obj(&super::harness::test_activity())];
            java(Class::Probe, "openHost", "(Landroid/app/Activity;)V", &args);
        });
        instrumentation.wait_for("the other activity", Duration::from_secs(10), move || {
            java(Class::Probe, "hosts", "()I", &[]).int() > before
        });
    };
    let prompt = Prompt::begin(instrumentation);
    let _again = NeverAsked::begin(instrumentation);

    open();
    let first = ask(Permission::Bluetooth);
    prompt.comes("the prompt");
    host("remakeHost");
    std::thread::sleep(Duration::from_secs(1));
    assert!(first.try_recv().is_err(), "the prompt is still up");
    assert_eq!(prompt.refuse(&first, "refused after the activity was made anew"), Denied);
    let second = ask(Permission::Photos);
    prompt.comes("the next prompt");

    // Its activity ends, and the prompt is nobody's.
    host("endHost");
    assert_eq!(told(&second, "ended with its activity"), NotAsked);
    prompt.close();
    instrumentation.bring_to_front();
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

/// The services in an application Android does not know, until it goes.
struct UnknownPackage;

impl UnknownPackage {
    fn stands() -> Self {
        java(Class::Probe, "unknownPackage", "(Z)V", &[Arg::Bool(true)]);
        Self
    }
}

impl Drop for UnknownPackage {
    fn drop(&mut self) {
        crate::jni_host::best_effort(Class::Probe, "unknownPackage", "(Z)V", &[Arg::Bool(false)]);
    }
}

// U51k's review of group 3, U4: "I could not look" was taken for "not from
// Google Play", which forbids what was then allowed.
pub(super) fn an_update_is_refused_while_nobody_knows_who_installed_the_application(
    _: &Instrumentation,
) {
    const SECRET: [u8; 32] = [7; 32];
    const APP: &str = "dev.rustnative.devicetests";
    let manifest = UpdateManifest {
        app: APP.into(),
        version: "1.1.0".parse().expect("a version"),
        url: "https://example.com/x".into(),
        sha256: rustnative_update::sha256_hex(b"apk"),
        size: 3,
        rollout: 100,
        payload: PayloadKind::Application,
        expires: u64::MAX,
    }
    .sign(&SECRET);
    let root = cache_dir().expect("a directory").join("update-test");
    let keys = [TrustedKey::new(&public_key(&SECRET)).expect("a key")];
    let updater = AndroidUpdater::new(&root, APP, &keys, "1.0.0").expect("an updater");
    let Ok(Decision::Update(update)) = updater.check(&manifest) else { panic!("an update") };
    // Not what the manifest signs, so that nothing is ever installed: what
    // is refused is who installed the application, or else the package.
    let install = || updater.install(&update, &b"???"[..]);
    assert_eq!(from_play(), Ok(false), "the suite is installed over USB");
    assert_eq!(install(), Err(UpdateError::BadDigest), "it may update itself");
    let unknown = UnknownPackage::stands();
    let refused = install();
    let asked = from_play();
    drop(unknown);
    let Err(UpdateError::Io(why)) = &refused else { panic!("not refused for that: {refused:?}") };
    assert!(why.to_string().contains("who installed"), "{why}");
    assert_eq!(asked, Err(UpdateError::Io(why.clone())), "neither yes nor no");
    std::fs::remove_dir_all(root).expect("removed");
}

/// `RnLostKeystore.stand`: the device's Keystore again when it goes.
struct Keystore;

impl Keystore {
    const NOT_THERE: i32 = 1;
    const FAILING: i32 = 2;
    const REFUSING: i32 = 3;
    const KEY_DAMAGED: i32 = 4;
    const KEY_INVALIDATED: i32 = 5;
    const KEY_GONE_IN_USE: i32 = 6;
    const SILENT: i32 = 7;
    const SILENT_ONCE: i32 = 8;
    const SILENT_AGAIN: i32 = 9;
    const SILENT_THRICE: i32 = 10;

    fn stands(stand: i32) -> Self {
        java(Class::Probe, "keystore", "(I)V", &[Arg::Int(stand)]);
        Self
    }
}

impl Drop for Keystore {
    fn drop(&mut self) {
        crate::jni_host::best_effort(Class::Probe, "keystore", "(I)V", &[Arg::Int(0)]);
    }
}

/// Secure storage on an older Android, until it goes.
struct OlderKeystore;

impl OlderKeystore {
    fn stands() -> Self {
        java(Class::Probe, "keystoreAs", "(I)V", &[Arg::Int(30)]);
        Self
    }
}

impl Drop for OlderKeystore {
    fn drop(&mut self) {
        crate::jni_host::best_effort(Class::Probe, "keystoreAs", "(I)V", &[Arg::Int(0)]);
    }
}

// Before Android 12 a Keystore that fails finds no key, and says no more: the
// key was made anew then, and opened nothing that was sealed before.
pub(super) fn an_older_keystore_that_finds_no_key_is_asked_whether_it_finds_any(
    _: &Instrumentation,
) {
    let _older = OlderKeystore::stands();
    let store = AndroidSecureStorage;
    let kept = |after: &str| {
        let secret = store.get("older").unwrap_or_else(|error| panic!("{after}: {error}"));
        assert_eq!(secret.as_deref(), Some(&b"s3cret"[..]), "{after}");
    };
    store.put("older", b"s3cret").expect("sealed");
    for (stand, what) in [
        (Keystore::SILENT, "one that finds nothing"),
        (Keystore::SILENT_AGAIN, "one that fails again"),
        (Keystore::SILENT_THRICE, "one that is well again too late"),
    ] {
        let stands = Keystore::stands(stand);
        let refused = store.put("older", b"other").expect_err(what);
        assert_eq!(refused.kind(), ServiceErrorKind::Unavailable, "{what}, put: {refused}");
        drop(stands);
        let stands = Keystore::stands(stand);
        let refused = store.get("older").expect_err(what);
        assert_eq!(refused.kind(), ServiceErrorKind::Unavailable, "{what}, get: {refused}");
        drop(stands);
        kept(what);
    }
    // It failed for one look: the key is found at the next.
    let stands = Keystore::stands(Keystore::SILENT_ONCE);
    kept("one that failed once");
    drop(stands);
    let stands = Keystore::stands(Keystore::SILENT_ONCE);
    store.put("second", b"another").expect("sealed with the key there is");
    drop(stands);
    kept("a secret sealed after one failure");
    // The key is gone, and the Keystore well.
    java(Class::Probe, "forgetKey", "()V", &[]);
    let refused = store.get("older").expect_err("no key");
    assert_eq!(refused.kind(), ServiceErrorKind::Other, "{refused}");
    assert!(refused.to_string().contains("cannot be opened"), "{refused}");
    store.put("older", b"s3cret").expect("sealed with a new key");
    kept("a new key");
    let probe = [Arg::Str("rustnative.secure-storage.probe")];
    let left = java(Class::Probe, "hasKey", "(Ljava/lang/String;)Z", &probe).bool();
    assert!(!left, "the key it asked with is gone again");
    store.delete("older").expect("deleted");
    store.delete("second").expect("deleted");
}

// Plan 3.6: a Keystore that failed for a moment was taken for one without a
// key, and the new key it was given opened nothing that was sealed before.
pub(super) fn a_keystore_that_fails_says_so_and_keeps_every_secret(
    instrumentation: &Instrumentation,
) {
    // Before Android 13 it does not say which of the two failed.
    let told = instrumentation.api_level() >= 33;
    let store = AndroidSecureStorage;
    let kept = |after: &str| {
        let secret = store.get("kept").unwrap_or_else(|error| panic!("{after}: {error}"));
        assert_eq!(secret.as_deref(), Some(&b"s3cret"[..]), "{after}");
    };
    store.put("kept", b"s3cret").expect("sealed");
    // Nothing says that the key is gone: it stays, whatever is asked.
    let mut failures =
        vec![(Keystore::NOT_THERE, ServiceErrorKind::Unavailable, "a Keystore not there")];
    if told {
        failures.push((Keystore::FAILING, ServiceErrorKind::Unavailable, "a failing one"));
        failures.push((Keystore::REFUSING, ServiceErrorKind::Other, "a refusing one"));
    }
    for (stand, kind, what) in failures {
        let stands = Keystore::stands(stand);
        let refused = store.put("kept", b"other").expect_err(what);
        assert_eq!(refused.kind(), kind, "{what}, put: {refused}");
        let refused = store.get("kept").expect_err(what);
        assert_eq!(refused.kind(), kind, "{what}, get: {refused}");
        assert_eq!(store.get("no such").expect("not asked"), None, "{what}");
        drop(stands);
        kept(what);
    }
    // The key is gone for good: what it sealed cannot be opened, which is not
    // "nothing there", and new secrets are sealed with a new one.
    let mut losses = vec![(Keystore::KEY_INVALIDATED, "an invalidated key")];
    let gone_in_use = (Keystore::KEY_GONE_IN_USE, "a key gone when it is used");
    if instrumentation.api_level() >= 31 {
        losses.push(gone_in_use);
    } else {
        // Before Android 12 the cipher fails without saying why: that is an
        // error too, and never an empty secret. The next look finds no key.
        let stands = Keystore::stands(gone_in_use.0);
        let refused = store.get("kept").expect_err(gone_in_use.1);
        assert_eq!(refused.kind(), ServiceErrorKind::Other, "{}: {refused}", gone_in_use.1);
        drop(stands);
        kept(gone_in_use.1);
    }
    if told {
        losses.push((Keystore::KEY_DAMAGED, "a damaged key"));
    }
    let lost = |what: &str| {
        let refused = store.get("kept").expect_err(what);
        assert_eq!(refused.kind(), ServiceErrorKind::Other, "{what}: {refused}");
        assert!(refused.to_string().contains("cannot be opened"), "{what}: {refused}");
    };
    for (stand, what) in losses {
        let stands = Keystore::stands(stand);
        lost(what);
        store.put("kept", b"s3cret").unwrap_or_else(|error| panic!("{what}: {error}"));
        drop(stands);
        kept(what);
    }
    // As after a restored backup, which has the files and not the key. Many
    // at once make one key between them.
    for round in 0..5 {
        java(Class::Probe, "forgetKey", "()V", &[]);
        lost("no key");
        let names: Vec<String> = (0..8).map(|name| format!("at once {name}")).collect();
        std::thread::scope(|threads| {
            for name in &names {
                threads.spawn(|| store.put(name, name.as_bytes()).expect("sealed"));
            }
            // And under one name: one of them is kept, whole.
            for each in 1..=8_u8 {
                let secret = vec![each; usize::from(each) * 4096];
                threads.spawn(move || store.put("one name", &secret).expect("sealed"));
            }
        });
        let one = store.get("one name").expect("whole").expect("kept");
        assert_eq!(one, vec![one[0]; usize::from(one[0]) * 4096], "{round}");
        store.delete("one name").expect("deleted");
        for name in &names {
            let secret = store.get(name).unwrap_or_else(|error| panic!("{round}, {name}: {error}"));
            assert_eq!(secret.as_deref(), Some(name.as_bytes()), "{round}");
            store.delete(name).expect("deleted");
        }
        lost("another key");
    }
    store.delete("kept").expect("deleted");
}

pub(super) fn http_honours_the_platform_policy_and_pins(_: &Instrumentation) {
    // The network security config's default: no cleartext to any host (the
    // suite's own config allows 127.0.0.1 alone).
    let error = block_on(AndroidHttp::new().execute(HttpRequest::get("http://localhost:9/")))
        .expect_err("cleartext");
    assert!(error.to_string().to_lowercase().contains("cleartext"), "{error}");
    // A pinned host is never reached over plain HTTP.
    let pins = rustnative_core::CertificatePins::new()
        .pin("example.com", [0; 32], [1; 32])
        .expect("a host");
    let pinned = AndroidHttp::new().with_pins(pins.clone());
    let error =
        block_on(pinned.execute(HttpRequest::get("http://example.com/"))).expect_err("pinned");
    assert!(error.to_string().contains("pinned"), "{error}");
    assert!(
        AndroidConditions.network().expect("asked"),
        "this suite runs on a device with a network"
    );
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
            .pin("example.com", shown(&error), [1; 32])
            .expect("a host");
        let answer = block_on(AndroidHttp::new().with_pins(right).execute(post()));
        assert!(answer.expect("a pinned request with a body").status() >= 200);
        let refused = block_on(pinned.execute(post())).expect_err("a wrong pin");
        assert!(refused.to_string().contains("matches none of its pins"), "{refused}");
    }
}

/// The digest a refusal names, of the key that was shown.
fn shown(error: &rustnative_core::ServiceError) -> [u8; 32] {
    let error = error.to_string();
    let digest = error.rsplit(' ').next().unwrap_or_default();
    let digest: Vec<u8> = digest
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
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

fn bytes(method: &'static str, signature: &'static str, arguments: &[Arg<'_>]) -> Vec<u8> {
    match java(Class::Probe, method, signature, arguments) {
        crate::jni_host::Ret::Bytes(Some(bytes)) => bytes,
        other => panic!("no bytes from {method}: {other:?}"),
    }
}

/// The subject public key info of the suite's key `number`.
fn key_info(number: i32) -> Vec<u8> {
    bytes("tlsKey", "(I)[B", &[Arg::Int(number)])
}

/// The port of a server that shows the suite's key `number`, in a certificate
/// with the number `serial`.
fn tls_server(serial: u8, number: i32) -> i32 {
    let key = key_info(number);
    let certificate =
        rustnative_conformance::certificates::certificate("localhost", serial, &key, |signed| {
            bytes("tlsSign", "(I[B)[B", &[Arg::Int(number), Arg::Bytes(signed)])
        });
    java(Class::Probe, "tlsServer", "(I[B)I", &[Arg::Int(number), Arg::Bytes(&certificate)]).int()
}

// L6-F33: a pin named the certificate, so its renewal locked every
// application out. The pins here are made as `openssl` makes them, of the
// keys alone.
pub(super) fn a_renewed_certificate_and_the_backup_keys_are_answered_and_another_keys_is_sent_nothing(
    _: &Instrumentation,
) {
    let pin = |number| -> [u8; 32] {
        let digest = bytes("sha256", "([B)[B", &[Arg::Bytes(&key_info(number))]);
        digest.try_into().expect("a SHA-256 digest")
    };
    let pins = rustnative_core::CertificatePins::new()
        .pin("localhost", pin(1), pin(2))
        .expect("two keys of a host");
    let client = AndroidHttp::new().with_pins(pins);
    let _trusted = Trusted::new();
    let received = || {
        java(Class::Probe, "tlsReceived", "()Ljava/lang/String;", &[]).string().unwrap_or_default()
    };
    received();
    for (serial, key, answered) in [(1, 1, true), (2, 1, true), (1, 2, true), (1, 3, false)] {
        let url = format!("https://localhost:{}/", tls_server(serial, key));
        let request = HttpRequest::new(rustnative_core::Method::Post, url).body(b"s3cret".to_vec());
        let outcome = block_on(client.execute(request));
        if answered {
            assert_eq!(outcome.expect("a pinned key").status(), 302, "{serial} of key {key}");
            assert!(received().contains("s3cret"));
        } else {
            assert_eq!(shown(&outcome.expect_err("another key")), pin(key));
            assert_eq!(received(), "", "sent to a server without a pinned key");
        }
    }
}

// L6-F33: a certificate from a trusted authority, but not for a pinned key.
// The server is the witness: it says what it was sent.
pub(super) fn a_server_without_the_pinned_certificate_is_sent_nothing(_: &Instrumentation) {
    use rustnative_core::{CertificatePins, Method};
    let port = tls_server(1, 1);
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
        .with_pins(CertificatePins::new().pin("localhost", [0; 32], [1; 32]).expect("a host"));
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
        .with_pins(CertificatePins::new().pin("LOCALHOST.", digest, [1; 32]).expect("a host"));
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
    let port = tls_server(1, 1);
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
            .with_pins(CertificatePins::new().pin("localhost", digest, [1; 32]).expect("a host"))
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
    // Before a pin is refused, which closes the connection it was shown.
    get(&pinned(digest)).expect("an answer");
    assert_eq!(made(), 1, "another client with the same pins makes its own");
    // These connections are open, and none was let through by these pins.
    received();
    shown(&get(&wrong).expect_err("a wrong pin"));
    assert_eq!((made(), received().as_str()), (0, ""), "sent over another's connection");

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
    let port = loopback(|path| rustnative_conformance::services::http_answer(path).to_vec());
    assert_eq!(
        rustnative_conformance::services::http(&Loopback(port)),
        rustnative_conformance::services::Outcome::Passed
    );
}

// The platform's own timeouts begin again with every byte, so a server that
// is slow and never silent is ended by the request's deadline or by nothing.
pub(super) fn a_slow_server_does_not_outlast_the_time_limit(_: &Instrumentation) {
    use std::io::{Read, Write};
    const LIMIT: Duration = Duration::from_millis(800);
    // Ten seconds of a byte at a time, or of a body nobody takes.
    const STEPS: u32 = 100;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("an address").port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut request = [0_u8; 1024];
                let read = stream.read(&mut request).unwrap_or(0);
                let begin: &[u8] = match String::from_utf8_lossy(&request[..read]).split(' ').nth(1)
                {
                    Some("/head") => b"HTTP/1.1 200 OK\r\nX-Slow: ",
                    Some("/body") => b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n",
                    _ => b"",
                };
                let mut open = stream.write_all(begin).is_ok();
                for _ in 0..STEPS {
                    std::thread::sleep(Duration::from_millis(100));
                    open = open && (begin.is_empty() || stream.write_all(b"a").is_ok());
                    if !open {
                        break;
                    }
                }
            });
        }
    });
    let url = |path: &str| format!("http://127.0.0.1:{port}/{path}");
    for (what, request) in [
        ("a head", HttpRequest::get(url("head"))),
        ("a body", HttpRequest::get(url("body"))),
        // More than the two sockets hold.
        (
            "a request's body",
            HttpRequest::new(rustnative_core::Method::Post, url("take")).body(vec![0; 16 << 20]),
        ),
    ] {
        let started = std::time::Instant::now();
        let error = block_on(AndroidHttp::new().execute(request.timeout(LIMIT)))
            .expect_err("no answer came whole");
        let took = started.elapsed();
        assert!(error.to_string().contains("timed out"), "{what}: {error}");
        assert!(took < Duration::from_secs(4), "{what} held the request for {took:?}");
    }
}

/// The requests a server read whole: on which connection, which on it, and
/// its line.
type Requests = std::sync::Arc<std::sync::Mutex<Vec<(usize, usize, String)>>>;

/// A server that keeps its connections, and ends one, with no answer, once it
/// has read a request to `/order` on it that is not its first. Its port, and
/// what it read.
fn forgetful() -> (u16, Requests) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let read = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&read);
    std::thread::spawn(move || {
        for (connection, stream) in listener.incoming().flatten().enumerate() {
            let seen = std::sync::Arc::clone(&seen);
            std::thread::spawn(move || {
                let mut out = stream.try_clone().expect("a second handle");
                let mut stream = BufReader::new(stream);
                for nth in 0.. {
                    let (mut first, mut length) = (String::new(), 0);
                    loop {
                        let mut line = String::new();
                        if stream.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let line = line.trim_end().to_ascii_lowercase();
                        if line.is_empty() {
                            break;
                        }
                        if first.is_empty() {
                            first.clone_from(&line);
                        }
                        if let Some(said) = line.strip_prefix("content-length:") {
                            length = said.trim().parse().expect("a length");
                        }
                    }
                    if stream.read_exact(&mut vec![0; length]).is_err() {
                        return;
                    }
                    let line = format!("{first} {length}");
                    let ends = nth > 0 && line.contains("/order");
                    seen.lock().expect("unpoisoned").push((connection, nth, line));
                    if ends {
                        return;
                    }
                    if out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, read)
}

// Android's client kept the body, and sent the request again by itself when a
// connection it used before ended without an answer.
pub(super) fn an_order_is_sent_once(_: &Instrumentation) {
    use rustnative_core::Method::{Patch, Post, Put};
    let mut wrong = Vec::new();
    for (method, body) in [(Post, "one"), (Post, ""), (Put, "one"), (Patch, "one")] {
        let (port, read) = forgetful();
        let url = |path: &str| format!("http://127.0.0.1:{port}/{path}");
        let http = AndroidHttp::new();
        let first = block_on(http.execute(HttpRequest::get(url("menu")))).expect("the menu");
        assert_eq!(first.body_bytes(), b"ok");
        let order = HttpRequest::new(method.clone(), url("order")).body(body.as_bytes().to_vec());
        let answer = block_on(http.execute(order));
        let read = read.lock().expect("unpoisoned").clone();
        let orders: Vec<_> = read.iter().filter(|(_, _, line)| line.contains("/order")).collect();
        // On the connection of the first request, or this shows nothing.
        assert!(orders.first().is_some_and(|(_, nth, _)| *nth == 1), "reused: {read:?}");
        if orders.len() != 1 || answer.is_ok() {
            wrong.push(format!("{method:?} {body:?}: read {orders:?}, told {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The channel only the shared suites post on.
const SUITES_CHANNEL: &str = "conformance";

/// The device's own services as an application gets them, for the shared
/// suites. It offers no clipboard: that is the person's, and has a test and
/// a host of its own.
#[derive(Default)]
struct Device {
    /// Where the documents suite writes.
    document: Option<String>,
    posted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// Notifications on [`SUITES_CHANNEL`], and how many were posted: the system
/// shows one a moment after it took it.
struct Posting(AndroidSystem, std::sync::Arc<std::sync::atomic::AtomicUsize>);

#[async_trait::async_trait]
impl SystemService for Posting {
    async fn open_url(&self, url: String) -> Result<(), rustnative_core::ServiceError> {
        self.0.open_url(url).await
    }

    async fn notify(
        &self,
        title: String,
        body: String,
    ) -> Result<(), rustnative_core::ServiceError> {
        self.0.notify(title, body).await?;
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

impl rustnative_conformance::services::ServiceHost for Device {
    fn services(&self) -> rustnative_core::Services {
        use std::sync::Arc;
        let system = AndroidSystem::on_channel(SUITES_CHANNEL);
        rustnative_core::Services::default()
            .with_secure_storage(Arc::new(AndroidSecureStorage))
            .with_state_store(Arc::new(FileStateStore::for_application().expect("a store")))
            .with_documents(Arc::new(AndroidDocuments))
            .with_work(Arc::new(AndroidWork))
            .with_system(Arc::new(Posting(system, Arc::clone(&self.posted))))
            .with_share(Arc::new(AndroidSystem::default()))
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        block_on(future)
    }

    fn document_location(&self) -> Option<String> {
        self.document.clone()
    }

    fn notifications_shown(&self) -> Option<Vec<(String, String)>> {
        let posted = self.posted.load(std::sync::atomic::Ordering::SeqCst);
        let until = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let shown = java(
                Class::Probe,
                "notifications",
                "(Ljava/lang/String;)[Ljava/lang/String;",
                &[Arg::Str(SUITES_CHANNEL)],
            )
            .strings();
            if shown.len() >= posted * 2 || std::time::Instant::now() > until {
                return Some(
                    shown
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|shown| (shown[0].clone(), shown[1].clone()))
                        .collect(),
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn shares_unseen(&self) -> Option<&'static str> {
        Some("the test of the suite reads what the share sheet is asked to offer, itself")
    }
}

pub(super) fn stored_values_and_secrets_keep_the_conformance_suites_promises(_: &Instrumentation) {
    use rustnative_conformance::services::{Outcome, secure_storage, state_store, storage};
    let device = Device::default();
    assert_eq!(state_store(&device), Outcome::Passed);
    assert_eq!(secure_storage(&device), Outcome::Passed);
    // The backend has no `StorageService`: an application's values are in
    // its state store. One that is added runs the suite here.
    assert_eq!(storage(&device), Outcome::Unsupported);
}

/// A document of another application's, gone when this is.
struct Document(String);

impl Document {
    /// None before Android 10, whose provider takes none without a
    /// permission.
    fn new() -> Option<Self> {
        java(Class::Probe, "newDocument", "()Ljava/lang/String;", &[]).string().map(Self)
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        let uri = [Arg::Str(&self.0)];
        java(Class::Probe, "deleteDocument", "(Ljava/lang/String;)V", &uri);
    }
}

// The application's own provider is refused (L6-F58), so the document is
// one the system's media provider keeps.
pub(super) fn a_document_keeps_the_conformance_suites_promises(_: &Instrumentation) {
    use rustnative_conformance::services::{Outcome, documents};
    let Some(document) = Document::new() else { return };
    let device = Device { document: Some(document.0.clone()), ..Device::default() };
    assert_eq!(documents(&device), Outcome::Passed);
}

/// Whether the suites' job may end.
static JOB_MAY_END: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn scheduled_work_keeps_the_conformance_suites_promises(_: &Instrumentation) {
    use rustnative_conformance::services::{Outcome, work};
    use std::sync::atomic::Ordering;
    JOB_MAY_END.store(false, Ordering::SeqCst);
    // Work without constraints may start at once. It is pending until it
    // has ended, so it does not end before the suite has asked.
    AndroidWork::register("rustnative.conformance.sync", || {
        let until = std::time::Instant::now() + Duration::from_secs(30);
        while !JOB_MAY_END.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    });
    let outcome = work(&Device::default());
    JOB_MAY_END.store(true, Ordering::SeqCst);
    assert_eq!(outcome, Outcome::Passed);
}

/// Takes the channel away, and with it what was posted on it.
struct Channel;

impl Channel {
    fn delete() {
        let channel = [Arg::Str(SUITES_CHANNEL)];
        java(Class::Probe, "deleteChannel", "(Ljava/lang/String;)V", &channel);
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        Self::delete();
    }
}

pub(super) fn notifications_keep_the_conformance_suites_promises(
    instrumentation: &Instrumentation,
) {
    use rustnative_conformance::services::{Outcome, notifications};
    let package = package();
    instrumentation.shell(&format!("pm grant {package} android.permission.POST_NOTIFICATIONS"));
    // One an earlier run left.
    Channel::delete();
    let _channel = Channel;
    assert_eq!(notifications(&Device::default()), Outcome::Passed);
}

// The share sheet itself does not open: what it is asked to offer is read.
pub(super) fn a_share_keeps_the_conformance_suites_promises(instrumentation: &Instrumentation) {
    use rustnative_conformance::services::{Outcome, share};
    call(&instrumentation.0, "watchChoosers", "()V", &[]).expect("watching");
    let outcome = share(&Device::default());
    let offered = call(&instrumentation.0, "offered", "()[Ljava/lang/String;", &[])
        .expect("what was offered")
        .strings();
    assert_eq!(outcome, Outcome::Passed);
    // Android's sheet has a text and a subject. The link follows the text;
    // the node it came from is not told, as the sheet points at none.
    assert_eq!(
        offered,
        [
            "android.intent.action.SEND",
            "text/plain",
            "Look at this — ✓\nhttps://example.com/notes/7",
            "A note"
        ]
    );
}

/// The clipboard alone: the suite writes to it.
struct Clipboard;

impl rustnative_conformance::services::ServiceHost for Clipboard {
    fn services(&self) -> rustnative_core::Services {
        rustnative_core::Services::default().with_clipboard(std::sync::Arc::new(AndroidClipboard))
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        block_on(future)
    }
}

pub(super) fn the_clipboard_keeps_the_conformance_suites_promises(_: &Instrumentation) {
    assert_eq!(
        rustnative_conformance::services::clipboard(&Clipboard),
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
    AndroidConditions.charging().expect("asked");
}

// A camera stores a picture as its sensor lay and says how it was held, which
// Android's decoder does not look at: a photo taken upright lay on its side.
pub(super) fn a_photo_is_shown_as_it_was_held(_: &Instrumentation) {
    rustnative_conformance::pictures::a_photo_is_shown_as_it_was_held(
        |bytes| BitmapDecoder.dimensions(bytes),
        |bytes, fit| BitmapDecoder.decode(bytes, fit),
    );
}

// Android 8.0 reads how the camera was held only in a picture of 5000 bytes or
// more.
pub(super) fn a_small_photo_is_read_by_android_8_too(_: &Instrumentation) {
    for length in [180, 4_999, 5_000, 5_001] {
        let given = java(Class::Probe, "exifGiven", "(I)I", &[Arg::Int(length)]).int();
        assert_eq!(given, 5_000, "a picture of {length} bytes");
    }
}

// L8-F2: the codec keeps all of such a picture, whatever the subsampling.
pub(super) fn a_large_picture_is_refused_before_its_codec_keeps_it(_: &Instrumentation) {
    rustnative_conformance::pictures::a_large_picture_is_refused_before_it_is_kept(
        |bytes| {
            let image = BitmapDecoder.decode(bytes, Some((256, 256)))?;
            Ok((image.width(), image.height()))
        },
        || rustnative_conformance::pictures::peak_memory().expect("Android tells it"),
    );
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

/// The sheets of a PDF of `pages`: the lines with ink, the dots
/// of ink, and those outside the text's place, of each.
fn printed(name: &str, pages: Vec<Vec<String>>) -> Vec<[i32; 3]> {
    let output = cache_dir().expect("a cache directory").join(name);
    let path = output.to_string_lossy().into_owned();
    let job = PrintJob { title: name.into(), pages, printer: None, output: Some(output) };
    AndroidPrinting.print(&job).expect("printed");
    let inked = java(Class::Probe, "inked", "(Ljava/lang/String;)[I", &[Arg::Str(&path)]).ints();
    std::fs::remove_file(path).expect("removed");
    inked.as_chunks::<3>().0.iter().map(|sheet| [sheet[0], sheet[1], sheet[2]]).collect()
}

pub(super) fn a_print_job_leaves_nothing_out(_: &Instrumentation) {
    let whole = |sheets: &[[i32; 3]]| {
        sheets.iter().fold([0; 3], |sum, sheet| [0, 1, 2].map(|at| sum[at] + sheet[at]))
    };
    let sheets = printed("many.pdf", vec![(1..=120).map(|line| format!("Line {line}")).collect()]);
    let [lines, _, outside] = whole(&sheets);
    assert_eq!((lines, outside), (120, 0), "120 lines are on the paper: {sheets:?}");
    assert!(sheets.len() > 1 && sheets[0][0] > 40, "a sheet is filled before the next: {sheets:?}");

    // As much ink as its words have one below the other, whatever breaks it.
    let words: Vec<String> = (100..140).map(|word| format!("word{word}")).collect();
    let [_, ink, _] = whole(&printed("words.pdf", vec![words.clone()]));
    for (name, line) in [("spaces.pdf", words.join(" ")), ("one.pdf", words.concat())] {
        let sheets = printed(name, vec![vec![line]]);
        let [lines, inked, outside] = whole(&sheets);
        assert!((3..=6).contains(&lines) && outside == 0, "{name} is broken: {sheets:?}");
        assert!((inked - ink).abs() * 20 < ink, "{name} has all of it: {inked} of {ink}");
    }

    let sheets = printed("pages.pdf", vec![vec!["First".into()], vec![], vec!["Third".into()]]);
    let lines: Vec<i32> = sheets.iter().map(|sheet| sheet[0]).collect();
    assert_eq!(lines, [1, 0, 1], "each page begins a sheet, an empty one too");
    assert_eq!(printed("none.pdf", Vec::new()), [[0; 3]], "a job without pages is an empty sheet");
}

/// The jobs that wait for the print UI, by the sheets each has.
fn waiting() -> Vec<usize> {
    let directory = cache_dir().expect("a cache directory").join("rustnative-print");
    let mut sheets: Vec<usize> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .map(|file| {
            let path = file.path().to_string_lossy().into_owned();
            java(Class::Probe, "inked", "(Ljava/lang/String;)[I", &[Arg::Str(&path)]).ints().len()
                / 3
        })
        .collect();
    sheets.sort_unstable();
    sheets
}

pub(super) fn a_print_job_waits_in_a_file_of_its_own(instrumentation: &Instrumentation) {
    let features = instrumentation.shell("pm list features");
    if !features.contains("android.software.print") {
        super::harness::skip("this device does not print");
    }
    let job = |sheets: usize| PrintJob {
        title: format!("Suite {sheets}"),
        pages: vec![vec!["Line".into()]; sheets],
        printer: None,
        output: None,
    };
    AndroidPrinting.print(&job(1)).expect("printed");
    AndroidPrinting.print(&job(2)).expect("printed while the first one waits");
    assert_eq!(waiting(), [1, 2], "each is what it was");
    // Nobody prints here: once the person leaves the print UI, they go.
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while !waiting().is_empty() {
        assert!(std::time::Instant::now() < until, "left behind: {:?}", waiting());
        let shown = instrumentation.shell("dumpsys activity activities");
        if shown.lines().any(|line| line.contains("Resumed") && line.contains("printspooler")) {
            instrumentation.shell("input keyevent KEYCODE_BACK");
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    instrumentation.bring_to_front();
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
    // From the shell: Android 8 lets a test press no key in another
    // application's window. Again when it was too early for the picker, or
    // closed something of its own. Bounded: one that never answers fails
    // here, not the whole run.
    let chosen = (0..10).find_map(|_| {
        std::thread::sleep(Duration::from_millis(500));
        instrumentation.shell("input keyevent KEYCODE_BACK");
        answer.recv_timeout(Duration::from_secs(2)).ok()
    });
    // Before anything is said of it: one left open would hide the window
    // from every test after this.
    instrumentation.bring_to_front();
    let chosen = chosen.expect("the picker answered in time").expect("answered");
    assert_eq!(chosen, None, "backing out chooses nothing");
}

pub(super) fn package() -> String {
    java(Class::Services, "packageName", "()Ljava/lang/String;", &[]).string().unwrap_or_default()
}

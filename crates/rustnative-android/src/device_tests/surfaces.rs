//! Surfaces beyond the window, and background work (Phase 6): what the
//! application sends is read back from the system's own records.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use rustnative_core::surfaces::{
    JumpTask, OngoingActivity, SurfaceCommand, TileState, TrayMenuItem, WidgetContent,
};
use rustnative_core::{
    Application, Component, Event, Node, Permission, PermissionService, PermissionState,
    ServiceError, Size, Window,
};
use rustnative_data::Constraints;

use super::harness::{Instrumentation, java};
use crate::jni_host::{Arg, Class};
use crate::services::{AndroidPermissions, AndroidWork, job_id};
use crate::surfaces::{apply_one, ongoing_id};

fn wait(what: &str, done: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn a_widget_keeps_what_the_application_sent(_: &Instrumentation) {
    apply_one(SurfaceCommand::UpdateWidget {
        id: "glance".into(),
        content: WidgetContent {
            title: "Today".into(),
            // The separators of an older version, in what somebody wrote
            // (L6-F36).
            lines: vec!["3 tasks".into(), "paid\u{1}pay\u{2}Pay again".into()],
            actions: vec![TrayMenuItem::new("open", "Open")],
        },
    });
    let stored = java(
        Class::Services,
        "widgetContent",
        "(Ljava/lang/String;)Ljava/lang/String;",
        &[Arg::Str("glance")],
    )
    .string()
    .unwrap_or_default();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stored).expect("an object"),
        serde_json::json!({
            "title": "Today",
            "lines": ["3 tasks", "paid\u{1}pay\u{2}Pay again"],
            "actions": [["open", "Open"]],
        }),
    );
}

/// The surface actions [`Listener`] heard.
static HEARD: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn heard() -> Vec<String> {
    HEARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

struct Listener;

impl Component for Listener {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("listener", "Listening")
    }
    fn update(&mut self, event: Event) {
        if let Event::SurfaceAction { action, .. } = event {
            HEARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(action);
        }
    }
}

// L6-F58: another application shares by address, and could name a file only
// the receiver can read. The test hands the addresses over itself: a real
// second application has not been tried.
pub(super) fn a_share_cannot_name_the_receivers_own_files(_: &Instrumentation) {
    let shared = |uri: &str| {
        java(Class::Probe, "shared", "(Ljava/lang/String;)[Ljava/lang/String;", &[Arg::Str(uri)])
            .strings()
    };
    let file = crate::services::files_dir().expect("a files directory").join("suite.txt");
    std::fs::write(&file, "private").expect("written");
    let file = format!("file://{}", file.display());
    assert!(shared(&file).is_empty(), "a file is no document");
    assert!(crate::read_document(&file).is_err(), "nor is it read as one");
    // A document of the application's own provider, in this profile and by
    // the profile's number.
    for user in ["", "0@"] {
        let own = format!("content://{user}{}.rn.test/private", package());
        assert!(shared(&own).is_empty(), "{own}");
        assert!(crate::read_document(&own).is_err(), "{own}");
    }
    let document = "content://settings/system/font_scale";
    assert_eq!(shared(document).first().map(String::as_str), Some(document));
}

/// What [`Receiver`] was sent.
static RECEIVED: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Receiver;

impl Component for Receiver {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("receiver", "Receiving")
    }
    fn update(&mut self, event: Event) {
        let said = match event {
            Event::DeepLink { url } => format!("link {url}"),
            Event::ShareReceived { share } => {
                let items: Vec<_> = share.items.iter().map(|item| item.uri.as_str()).collect();
                format!("{:?} {:?} {items:?}", share.text, share.subject)
            }
            _ => return,
        };
        RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(said);
    }
}

// Any application can start the launcher activity with an intent of its own
// making: an extra of another type, or of a class nobody here has, was an
// error of the backend, and the application ended.
pub(super) fn no_intent_ends_the_application(instrumentation: &Instrumentation) {
    use super::harness::{Harness, keep, on_main, stop_running, test_activity, with_kept};
    // Before Android 13 one extra nobody can read takes the others with it.
    let apart = instrumentation.api_level() >= 33;
    let words = r#"Some("words") None []"#;
    let document = r#"["content://settings/system/font_scale"]"#;
    let with_document = format!(r#"Some("words") None {document}"#);
    let alone = format!("None None {document}");
    let mut wrong = Vec::new();
    for (how, wanted) in [
        ("a string", Some(words)),
        ("a point", Some(words)),
        ("a list for one", Some(words)),
        ("an unknown class", apart.then_some(words)),
        ("garbled extras", None),
        ("strings", Some(words)),
        ("one for a list", Some(words)),
        ("a mixture", Some(with_document.as_str())),
        ("numbers", Some(alone.as_str())),
        ("half a character", Some("Some(\"a\u{fffd}\u{fffd}\u{fffd}b\") None []")),
        ("a clip", Some(words)),
        // An address that is no path.
        ("rustnativetest:a", Some("link rustnativetest:a")),
        ("no address", None),
        ("a document", Some(with_document.as_str())),
    ] {
        RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        // Another application each time: one that has ended hears no more.
        let activity = on_main(|| {
            let window = Window::new("Receiver", Size::new(300, 200));
            keep(Harness::launch(Application::new(Receiver, window)));
            test_activity()
        });
        crate::jni_host::call(
            &instrumentation.0,
            "sendStrange",
            "(Landroid/app/Activity;Ljava/lang/String;)V",
            &[Arg::Obj(&activity), Arg::Str(how)],
        )
        .expect("sent");
        let (ended, why) = on_main(|| {
            with_kept(|harness| {
                harness.pump();
                harness.ended()
            })
        });
        let heard = RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if ended || heard != wanted.map(str::to_owned).into_iter().collect::<Vec<_>>() {
            wrong.push(format!("{how}: heard {heard:?}, not {wanted:?}; ended: {ended} {why:?}"));
        }
    }
    on_main(stop_running);
    let dropped =
        crate::jni_host::call_static(Class::Probe, "dropsStrange", "()Ljava/lang/String;", &[]);
    match dropped.map(crate::jni_host::Ret::string) {
        Ok(Some(told)) if crate::intents::drop_data(&told).text() == Some("words") => {}
        other => wrong.push(format!("a drop with an intent nobody can read: {other:?}")),
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// docs/android.md: a deep link has one of the application's `url-schemes`.
// Its activity is exported, and an intent that names it goes past its filters.
pub(super) fn only_a_link_of_a_declared_scheme_arrives(instrumentation: &Instrumentation) {
    use super::harness::{Harness, keep, on_main, stop_running, test_activity, with_kept};
    RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    let activity = on_main(|| {
        let window = Window::new("Receiver", Size::new(300, 200));
        keep(Harness::launch(Application::new(Receiver, window)));
        test_activity()
    });
    let ours = ["rustnativetest://open/1?a=b#c", "rustnativetest:a"];
    let foreign = [
        "other://open/1",
        "rustnativetest2://open/1",
        "https://example.com/",
        "mailto:a",
        "file:///etc/passwd",
        "content://settings/system/font_scale",
        "javascript:alert(1)",
    ];
    for address in [ours[0]].iter().chain(&foreign).chain(&[ours[1]]) {
        crate::jni_host::call(
            &instrumentation.0,
            "sendStrange",
            "(Landroid/app/Activity;Ljava/lang/String;)V",
            &[Arg::Obj(&activity), Arg::Str(address)],
        )
        .expect("sent");
    }
    on_main(|| with_kept(Harness::pump));
    on_main(stop_running);
    let heard = RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(heard, ours.map(|address| format!("link {address}")));
}

// docs/android.md: a share is of one of the application's `share-types`, which
// an intent that names the activity goes past as well. What the sender says of
// the whole and what each document is may differ: both have to be declared.
pub(super) fn only_a_share_of_a_declared_type_arrives(_: &Instrumentation) {
    // Another application's: of a declared type, of one that is not, and one
    // nobody knows, for which the sender's word is all there is.
    let ours = "content://settings/system/font_scale";
    let other = "content://settings/system";
    let nobody = "content://nobody.invalid/1";
    let own = "vnd.android.cursor.item/system";
    let told = |how: &str| {
        java(Class::Probe, "told", "(Ljava/lang/String;)[Ljava/lang/String;", &[Arg::Str(how)])
            .strings()
    };
    let send = |words: &str, documents: &[&str]| {
        let mut all = vec!["send", words, ""];
        all.extend(documents);
        all.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let nothing = vec![String::new()];
    let mut wrong = Vec::new();
    for (how, wanted) in [
        ("text/x-rustnative|words".to_owned(), send("words", &[])),
        ("Text/X-RustNative; charset=utf-8|words".to_owned(), send("words", &[])),
        ("text/plain|words".to_owned(), nothing.clone()),
        ("text/*|words".to_owned(), nothing.clone()),
        ("*/*|words".to_owned(), nothing.clone()),
        ("|words".to_owned(), nothing.clone()),
        // Declared, but words are no picture.
        ("image/png|words".to_owned(), nothing.clone()),
        (format!("image/png|words|{nobody}"), send("words", &[nobody, "image/png"])),
        (format!("image/jpeg||{nobody}"), nothing.clone()),
        // A pattern says nothing of a document nobody knows.
        (format!("image/*||{nobody}"), nothing.clone()),
        (format!("*/*|words|{nobody}"), nothing.clone()),
        // The document's own type is asked as well, and so is the sender's.
        (format!("*/*||{ours}"), send("", &[ours, own])),
        (format!("image/png||{ours}"), send("", &[ours, own])),
        (format!("image/jpeg||{ours}"), nothing.clone()),
        (format!("image/png|words|{other}"), nothing.clone()),
        // Of several, those of a declared type.
        (
            format!("image/png||{other}|{ours}|{nobody}|{other}"),
            send("", &[ours, own, nobody, "image/png"]),
        ),
        (format!("*/*||{other}|{nobody}"), nothing.clone()),
        (format!("video/mp4||{ours}|{ours}"), nothing.clone()),
    ] {
        let heard = told(&how);
        if heard != wanted {
            wrong.push(format!("{how}: {heard:?}, not {wanted:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// Android may end the process while the person is in the picker. The answer
// came to the next one, where nobody waits for it, and was dropped.
pub(super) fn a_document_chosen_for_an_ended_run_arrives(_: &Instrumentation) {
    use super::harness::{Harness, keep, on_main, stop_running, with_kept};
    // Codes of `RnServices.pickDocument` that nobody in this run asked with.
    const TO_OPEN: i32 = 0x5200 + 0x1000 + 0xfff;
    const TO_SAVE: i32 = 0x5200 + 0xfff;
    let heard = |request: i32, result: i32| {
        RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        on_main(move || {
            let window = Window::new("Receiver", Size::new(300, 200));
            keep(Harness::launch(Application::new(Receiver, window)));
            let chosen = java(
                Class::Probe,
                "chosen",
                "(Ljava/lang/String;)Landroid/content/Intent;",
                &[Arg::Str("content://settings/system/font_scale")],
            );
            crate::services::activity_result(request, result, chosen.obj());
            with_kept(super::harness::Harness::settle);
            stop_running();
        });
        RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    };
    assert_eq!(heard(TO_OPEN, -1), [r#"None None ["content://settings/system/font_scale"]"#]);
    assert_eq!(heard(TO_OPEN, 0), [""; 0], "nothing was chosen");
    assert_eq!(heard(TO_SAVE, -1), [""; 0], "a place to save to is no document to read");
    // One that would be ours to open a document, but for its size.
    assert_eq!(heard(0x8205, -1), [""; 0], "another part of the application asked for it");
    let run = || java(Class::Services, "nextRun", "()I", &[]).int();
    assert_ne!(run(), run(), "each run counts from another place");
}

// An activity keeps its intent, and each one made in its place told it anew.
pub(super) fn a_share_is_received_once(instrumentation: &Instrumentation) {
    use super::harness::{Harness, keep, on_main, stop_running, test_activity, with_kept};
    let received = || RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    let activity = on_main(|| {
        let window = Window::new("Receiver", Size::new(300, 200));
        keep(Harness::launch(Application::new(Receiver, window)));
        test_activity()
    });
    crate::jni_host::call(
        &instrumentation.0,
        "sendStrange",
        "(Landroid/app/Activity;Ljava/lang/String;)V",
        &[Arg::Obj(&activity), Arg::Str("a document")],
    )
    .expect("sent");
    let shows = || {
        on_main(|| {
            with_kept(|harness| {
                harness.pump();
                harness.with_registry(|registry| {
                    registry.windows[&rustnative_core::WindowId::PRIMARY].activity_id
                })
            })
        })
    };
    let first = shows();
    assert_eq!(received().len(), 1, "the share");
    on_main(move || {
        crate::jni_host::call(&activity, "recreate", "()V", &[]).expect("recreated");
    });
    wait("another activity", || ![0, first].contains(&shows()));
    instrumentation.wait_idle();
    shows();
    on_main(stop_running);
    assert_eq!(received().len(), 1, "told again: {:?}", received());

    let told = |recents| java(Class::Probe, "toldFrom", "(Z)Z", &[Arg::Bool(recents)]).bool();
    assert_eq!((told(false), told(true)), (false, true), "from a link, and from Recents");
    let knows = |told| {
        on_main(move || java(Class::Probe, "embeddedKnows", "(Z)Z", &[Arg::Bool(told)]).bool())
    };
    assert_eq!((knows(false), knows(true)), (false, true), "in another application's activity");
}

// L6-F39: any application can start the launcher activity with the extra.
pub(super) fn only_a_debuggable_build_is_inspected(_: &Instrumentation) {
    let inspects =
        |debuggable| java(Class::Probe, "inspects", "(Z)Z", &[Arg::Bool(debuggable)]).bool();
    assert!(inspects(true));
    assert!(!inspects(false));
}

// L6-F57: only the application's own components bring a surface's action.
// Another application (here the shell) cannot start the one that does.
pub(super) fn only_the_application_itself_can_tap_its_surfaces(instrumentation: &Instrumentation) {
    HEARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    super::harness::on_main(|| {
        let window = Window::new("Listener", Size::new(300, 200));
        super::harness::keep(super::harness::Harness::launch(Application::new(Listener, window)));
    });
    // `am` runs as the shell, and says so on its own output when refused.
    instrumentation.shell(&format!(
        "am start -n {}/dev.rustnative.android.RnSurfaceActivity \
         -a android.intent.action.VIEW \
         -d rustnative-surface://tap?surface=notification&action=forged",
        package()
    ));
    // Nor do the extras that once were a tap, on the launcher's activity,
    // which anyone may start.
    let activity = super::harness::on_main(super::harness::test_activity);
    crate::jni_host::call(
        &instrumentation.0,
        "forgeOldTap",
        "(Landroid/app/Activity;Ljava/lang/String;)V",
        &[Arg::Obj(&activity), Arg::Str("forged")],
    )
    .expect("sent");
    std::thread::sleep(Duration::from_secs(1));
    super::harness::on_main(|| super::harness::with_kept(super::harness::Harness::pump));
    assert_eq!(heard(), Vec::<String>::new(), "a forged tap reached the application");
    let tapped = crate::jni_host::call(
        &instrumentation.0,
        "tapSurface",
        "(Ljava/lang/String;Ljava/lang/String;)Z",
        &[Arg::Str("notification"), Arg::Str("archive")],
    );
    assert!(tapped.is_ok_and(crate::jni_host::Ret::bool), "the application came forward");
    wait("the application's own tap", || {
        super::harness::on_main(|| super::harness::with_kept(super::harness::Harness::pump));
        heard() == ["archive"]
    });
    super::harness::on_main(super::harness::stop_running);
}

// L6-F72: the extras alone told two taps apart, which Android does not
// compare, so the later one's stood in both; the request codes that were to
// help were hashes, equal for `Aa` and `BB`, and of two names run together.
pub(super) fn each_tap_has_a_pending_intent_of_its_own(_: &Instrumentation) {
    let share = |a: (&str, &str), b: (&str, &str)| {
        java(
            Class::Probe,
            "sharePending",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z",
            &[Arg::Str(a.0), Arg::Str(a.1), Arg::Str(b.0), Arg::Str(b.1)],
        )
        .bool()
    };
    let taps = [
        ("notification", "open"),
        ("notification", "archive"),
        ("widget", "open"),
        ("tile", "Aa"),
        ("tile", "BB"),
        ("ab", "c"),
        ("a", "bc"),
        ("a", ""),
        ("", "a"),
        ("a&action=b", "c"),
        ("a", "b&action=c"),
    ];
    for (at, a) in taps.into_iter().enumerate() {
        assert!(share(a, a), "{a:?} is one tap");
        for b in &taps[..at] {
            assert!(!share(a, *b), "{a:?} and {b:?} are two");
        }
    }
}

// L6-F72: each process counted from 1, so a new run's first notification
// replaced the last run's.
pub(super) fn a_new_run_takes_a_notification_id_of_its_own(_: &Instrumentation) {
    let runs: Vec<Vec<i32>> = (0..3)
        .map(|_| java(Class::Probe, "notificationOfAnotherRun", "()[I", &[]).ints())
        .collect();
    for pair in runs.windows(2) {
        assert_ne!(pair[0][0], pair[1][0], "each is a process of its own: {runs:?}");
        assert_eq!(pair[1][1], pair[0][1] + 1, "it counts on from the last run's: {runs:?}");
    }
}

pub(super) fn a_tile_keeps_its_state(_: &Instrumentation) {
    apply_one(SurfaceCommand::UpdateTile {
        id: "toggle".into(),
        state: TileState { label: "Focus".into(), subtitle: Some("On".into()), active: true },
    });
    let state = java(
        Class::Services,
        "tileState",
        "(Ljava/lang/String;)[Ljava/lang/String;",
        &[Arg::Str("toggle")],
    )
    .strings();
    assert_eq!(state, ["Focus", "On", "1"]);
}

pub(super) fn an_ongoing_activity_shows_until_it_ends(instrumentation: &Instrumentation) {
    instrumentation.shell(&format!("pm grant {} android.permission.POST_NOTIFICATIONS", package()));
    let id = ongoing_id("upload");
    let showing =
        move || java(Class::Services, "notificationShowing", "(I)Z", &[Arg::Int(id)]).bool();
    apply_one(SurfaceCommand::Ongoing {
        id: "upload".into(),
        activity: OngoingActivity {
            title: "Uploading".into(),
            body: "2 of 5".into(),
            progress: Some(0.4),
            actions: vec![TrayMenuItem::new("cancel", "Cancel")],
        },
    });
    wait("the ongoing notification", showing);
    apply_one(SurfaceCommand::EndOngoing { id: "upload".into() });
    wait("the ongoing notification to go", move || !showing());
}

/// The first of the suite: a later one allows notifications, and Android
/// ends a process it takes a permission from.
pub(super) fn an_ongoing_activity_nobody_sees_is_not_called_shown(
    instrumentation: &Instrumentation,
) {
    if instrumentation.api_level() < 33 {
        // The switch in the settings is asked there, and `appops`, which a
        // command can set, is not.
        super::harness::skip("before Android 13 no command forbids an application's notifications");
    }
    if AndroidPermissions.state(Permission::Notifications) == Ok(PermissionState::Granted) {
        super::harness::skip("notifications are allowed already, and it ends us to forbid them");
    }
    let id = ongoing_id("unseen");
    let said = java(
        Class::Services,
        "ongoing",
        "(ILjava/lang/String;Ljava/lang/String;I[Ljava/lang/String;)Ljava/lang/String;",
        &[Arg::Int(id), Arg::Str("Uploading"), Arg::Str("2 of 5"), Arg::Int(40), Arg::Strs(&[])],
    )
    .string();
    let shows = java(Class::Services, "notificationShowing", "(I)Z", &[Arg::Int(id)]).bool();
    assert!(!shows, "it shows");
    assert!(said.is_some(), "nobody sees it, and nobody is told");
}

pub(super) fn the_jump_list_becomes_launcher_shortcuts(_: &Instrumentation) {
    apply_one(SurfaceCommand::JumpList(vec![
        JumpTask { label: "New note".into(), arguments: "new".into() },
        JumpTask { label: "Search".into(), arguments: "search".into() },
    ]));
    let labels = java(Class::Services, "shortcuts", "()[Ljava/lang/String;", &[]).strings();
    assert_eq!(labels, ["New note", "Search"]);
}

static RAN: AtomicBool = AtomicBool::new(false);
/// Whether [`a_constrained_job_runs_through_job_scheduler`] has asked for its job.
static ASKED: AtomicBool = AtomicBool::new(false);

pub(super) fn a_constrained_job_runs_through_job_scheduler(instrumentation: &Instrumentation) {
    RAN.store(false, Ordering::SeqCst);
    ASKED.store(false, Ordering::SeqCst);
    // Where there is a network the job may begin at once, and one that has
    // ended is no longer pending: it does not end before the test has asked.
    AndroidWork::register("suite", || {
        let until = Instant::now() + Duration::from_secs(10);
        while !ASKED.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        RAN.store(true, Ordering::SeqCst);
        false
    });
    AndroidWork::schedule("suite", Constraints { network: true, charging: false, max_delay: None })
        .expect("scheduled");
    let pending = AndroidWork::is_pending("suite");
    ASKED.store(true, Ordering::SeqCst);
    assert!(pending.expect("asked"), "the job waits for its constraints");
    // Forced, as `adb shell cmd jobscheduler run -f` does: the scheduler
    // starts `RnJobService`, which runs the registered handler.
    instrumentation.shell(&format!("cmd jobscheduler run -f {} {}", package(), job_id("suite")));
    wait("the job to run", || RAN.load(Ordering::SeqCst));
    wait("the job to finish", || !AndroidWork::is_pending("suite").expect("asked"));
}

/// The runs of [`a_stopped_job_ends_before_it_runs_again`]: those begun,
/// those at work, the most at work at once, and those that saw the stop.
static BEGUN: AtomicU32 = AtomicU32::new(0);
static WORKING: AtomicU32 = AtomicU32::new(0);
static MOST: AtomicU32 = AtomicU32::new(0);
static STOPPED: AtomicU32 = AtomicU32::new(0);

fn run_now(instrumentation: &Instrumentation, name: &str) {
    AndroidWork::schedule(name, Constraints { network: true, charging: false, max_delay: None })
        .expect("scheduled");
    instrumentation.shell(&run_command(name));
}

fn run_command(name: &str) -> String {
    format!("cmd jobscheduler run -f {} {}", package(), job_id(name))
}

pub(super) fn a_stopped_job_ends_before_it_runs_again(instrumentation: &Instrumentation) {
    for count in [&BEGUN, &WORKING, &MOST, &STOPPED] {
        count.store(0, Ordering::SeqCst);
    }
    AndroidWork::register("suite.long", || {
        MOST.fetch_max(WORKING.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        if BEGUN.fetch_add(1, Ordering::SeqCst) == 0 {
            // The first run works until it is stopped, and ends its step.
            let until = Instant::now() + Duration::from_secs(5);
            while !AndroidWork::is_stopped() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            STOPPED.fetch_add(u32::from(AndroidWork::is_stopped()), Ordering::SeqCst);
            std::thread::sleep(Duration::from_secs(1));
        }
        WORKING.fetch_sub(1, Ordering::SeqCst);
        false
    });
    assert!(!AndroidWork::is_stopped(), "this is no job");
    run_now(instrumentation, "suite.long");
    wait("the first run", || BEGUN.load(Ordering::SeqCst) == 1);
    // Scheduled anew while it runs: Android stops that run.
    run_now(instrumentation, "suite.long");
    wait("the second run", || {
        // Until the stop is through, Android begins no other.
        instrumentation.shell(&run_command("suite.long"));
        BEGUN.load(Ordering::SeqCst) == 2
    });
    wait("both to end", || WORKING.load(Ordering::SeqCst) == 0);
    assert_eq!(STOPPED.load(Ordering::SeqCst), 1, "the first run heard that it is stopped");
    assert_eq!(MOST.load(Ordering::SeqCst), 1, "one run at a time");
    wait("the job to finish", || !AndroidWork::is_pending("suite.long").expect("asked"));
}

pub(super) fn a_job_that_panics_is_tried_again(instrumentation: &Instrumentation) {
    static TRIED: AtomicU32 = AtomicU32::new(0);
    TRIED.store(0, Ordering::SeqCst);
    AndroidWork::register("suite.panics", || {
        assert!(TRIED.fetch_add(1, Ordering::SeqCst) > 0, "the first try fails, as the test wants");
        false
    });
    run_now(instrumentation, "suite.panics");
    // Android may have begun it by itself before it was told to: then that was
    // the first try, and the second may be through by now.
    wait("the first try", || TRIED.load(Ordering::SeqCst) >= 1);
    // It is pending again only once Android has heard how the first one went.
    wait("the second try", || {
        instrumentation.shell(&run_command("suite.panics"));
        TRIED.load(Ordering::SeqCst) == 2
    });
    wait("the job to finish", || !AndroidWork::is_pending("suite.panics").expect("asked"));
}

// What Android keeps of the job, and not what it was asked.
pub(super) fn a_job_waits_no_longer_than_it_was_told(_: &Instrumentation) {
    // A device that charges may begin the job at once, and one that has ended
    // is no longer known: this one works until it is stopped.
    AndroidWork::register("late", || {
        let until = Instant::now() + Duration::from_secs(10);
        while !AndroidWork::is_stopped() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    });
    let kept = |max_delay| {
        let constraints = Constraints { network: false, charging: true, max_delay };
        AndroidWork::schedule("late", constraints)?;
        let delay = java(Class::Probe, "jobDelay", "(I)J", &[Arg::Int(job_id("late"))]).long();
        AndroidWork::cancel("late")?;
        Ok::<_, ServiceError>(delay)
    };
    assert_eq!(kept(Some(Duration::from_secs(3_600))), Ok(3_600_000), "an hour");
    assert_eq!(kept(None), Ok(0), "no limit, and none left of the last");
    // From Android 15 on less than a quarter of an hour may be refused: the
    // application is told so, and nothing is scheduled in its place.
    match kept(Some(Duration::from_secs(60))) {
        Ok(delay) => assert_eq!(delay, 60_000, "a minute"),
        Err(refused) => {
            assert!(refused.to_string().contains("deadline"), "{refused}");
            assert!(!AndroidWork::is_pending("late").expect("asked"), "it was refused");
        }
    }
}

// Android 8 and 9 refuse a job that waits for nothing, and 10 takes it.
pub(super) fn a_job_that_waits_for_nothing_waits_for_no_time_before_android_10(
    _: &Instrumentation,
) {
    let must_wait = |sdk, network, charging, delay| {
        let job = [Arg::Int(sdk), Arg::Bool(network), Arg::Bool(charging), Arg::Long(delay)];
        java(Class::Jobs, "mustWait", "(IZZJ)Z", &job).bool()
    };
    assert!(must_wait(26, false, false, -1) && must_wait(28, false, false, -1));
    assert!(!must_wait(29, false, false, -1), "as it was from Android 10 on");
    for (network, charging, delay) in [(true, false, -1), (false, true, -1), (false, false, 0)] {
        assert!(!must_wait(28, network, charging, delay), "it waits for something already");
    }
}

fn package() -> String {
    java(Class::Services, "packageName", "()Ljava/lang/String;", &[]).string().unwrap_or_default()
}

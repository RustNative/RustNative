//! Surfaces beyond the window, and background work (Phase 6): what the
//! application sends is read back from the system's own records.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustnative_core::surfaces::{
    JumpTask, OngoingActivity, SurfaceCommand, TileState, TrayMenuItem, WidgetContent,
};
use rustnative_core::{Application, Component, Event, Node, Size, Window};
use rustnative_data::Constraints;

use super::harness::{Instrumentation, java};
use crate::jni_host::{Arg, Class};
use crate::services::{AndroidWork, job_id};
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
            lines: vec!["3 tasks".into(), "1 overdue".into()],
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
            "lines": ["3 tasks", "1 overdue"],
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
// the receiver can read.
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

pub(super) fn the_jump_list_becomes_launcher_shortcuts(_: &Instrumentation) {
    apply_one(SurfaceCommand::JumpList(vec![
        JumpTask { label: "New note".into(), arguments: "new".into() },
        JumpTask { label: "Search".into(), arguments: "search".into() },
    ]));
    let labels = java(Class::Services, "shortcuts", "()[Ljava/lang/String;", &[]).strings();
    assert_eq!(labels, ["New note", "Search"]);
}

static RAN: AtomicBool = AtomicBool::new(false);

pub(super) fn a_constrained_job_runs_through_job_scheduler(instrumentation: &Instrumentation) {
    RAN.store(false, Ordering::SeqCst);
    AndroidWork::register("suite", || {
        RAN.store(true, Ordering::SeqCst);
        false
    });
    AndroidWork::schedule("suite", Constraints { network: true, charging: false, max_delay: None })
        .expect("scheduled");
    assert!(AndroidWork::is_pending("suite"), "the job waits for its constraints");
    // Forced, as `adb shell cmd jobscheduler run -f` does: the scheduler
    // starts `RnJobService`, which runs the registered handler.
    instrumentation.shell(&format!("cmd jobscheduler run -f {} {}", package(), job_id("suite")));
    wait("the job to run", || RAN.load(Ordering::SeqCst));
    wait("the job to finish", || !AndroidWork::is_pending("suite"));
}

fn package() -> String {
    java(Class::Services, "packageName", "()Ljava/lang/String;", &[]).string().unwrap_or_default()
}

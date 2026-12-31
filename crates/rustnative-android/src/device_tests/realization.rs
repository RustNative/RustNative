//! The realized tree on a real device (Phase 1): every kind is its platform
//! view, placed where the layout engine put it; taps and typing reach
//! components; the framework never echoes; scrolling renders nothing; a
//! task on another thread wakes the main looper; measurement is the
//! host's; churn returns the census; and the shared guarantee suites hold.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rustnative_conformance::host::{ConformanceHost, Driver, Means, Offer, Unsupported};
use rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted;
use rustnative_core::{
    AccessibilityRole, AccessibleAction, Alignment, Application, CalendarDate, ColumnStyle,
    Component, ComponentContext, Composition, Event, KeyCode, KeyModifiers, LayoutDirection,
    LayoutStyle, Lifecycle, MotionPreference, Node, NodeId, Overflow, Platform as _, Rect,
    ServiceError, Services, Size, SizeMode, StateChange, StateStore, Window, WindowId,
};

use super::harness::{Harness, Instrumentation, java, keep, on_main, with_kept};
use crate::backend::Work;
use crate::jni_host::{Arg, Class, JavaRef, Ret};
use crate::units::to_px;

/// Every kind of node the mapping names.
struct Gallery {
    count: u32,
    text: String,
    changes: u32,
    on: bool,
    value: i64,
    renders: u32,
}

impl Component for Gallery {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { count: 0, text: String::new(), changes: 0, on: false, value: 3, renders: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            vec![
                Node::label("count", format!("Count: {}", self.count)),
                Node::button("increment", "Increment"),
                Node::text_input("field", self.text.clone()),
                Node::label("echo", format!("Typed: {} ({} changes)", self.text, self.changes)),
                Node::checkbox("check", "Check", self.on),
                Node::toggle("toggle", "Toggle", self.on),
                Node::radio("radio", "Radio", self.on),
                Node::slider("slider", self.value, 0, 10),
                Node::progress("progress", Some(40)),
                Node::select("select", ["One", "Two", "Three"], Some(1)),
                Node::date_picker("date", CalendarDate::new(2026, 10, 6).unwrap_or_default()),
                Node::spinner("spinner", self.value, 0, 10),
                Node::separator("separator"),
                Node::link("link", "A link"),
                Node::multiline_text("notes", "Line one\nLine two"),
                Node::label("renders", format!("{}", self.renders)),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("increment") => self.count += 1,
            Event::TextChanged { target, value } if target == NodeId::from_key("field") => {
                self.text = value;
                self.changes += 1;
            }
            Event::Toggled { target, on } if target == NodeId::from_key("check") => self.on = on,
            // The toggle reports, but this component keeps it controlled by
            // `on`: a refusal must show.
            Event::ValueChanged { target, value } if target == NodeId::from_key("slider") => {
                self.value = value;
            }
            _ => {}
        }
    }
    fn render(&mut self, _context: &mut ComponentContext<'_, ()>) -> Node {
        self.renders += 1;
        self.view()
    }
}

fn gallery() -> Application {
    Application::new(Gallery::new(()), Window::new("Gallery", Size::new(360, 800)))
}

pub(super) fn every_kind_is_its_platform_view_at_its_rectangle(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(gallery());
        for (key, class) in [
            ("root", "dev.rustnative.android.RnLayout"),
            ("count", "android.widget.TextView"),
            ("increment", "android.widget.Button"),
            ("field", "android.widget.EditText"),
            ("check", "android.widget.CheckBox"),
            ("toggle", "android.widget.Switch"),
            ("radio", "android.widget.RadioButton"),
            ("slider", "android.widget.SeekBar"),
            ("progress", "android.widget.ProgressBar"),
            ("select", "dev.rustnative.android.RnReadOnly$Choice"),
            ("date", "android.widget.Button"),
            ("spinner", "dev.rustnative.android.RnStepper"),
            ("separator", "android.view.View"),
            ("link", "android.widget.TextView"),
            ("notes", "android.widget.EditText"),
        ] {
            assert_eq!(harness.class_of(key), class, "`{key}` is realized as {class}");
        }
        assert_eq!(harness.text("count").as_deref(), Some("Count: 0"));
        assert_eq!(harness.text("increment").as_deref(), Some("Increment"));
        assert_eq!(harness.text("date").as_deref(), Some("2026-10-06"));
        let density = harness.density();
        for key in ["count", "increment", "field", "check", "slider", "select", "notes"] {
            let rect = harness.placed(key).unwrap_or_else(|| panic!("`{key}` was laid out"));
            let left = to_px(rect.x, density);
            let top = to_px(rect.y, density);
            let expected = [
                left,
                top,
                to_px(rect.x + rect.width, density) - left,
                to_px(rect.y + rect.height, density) - top,
            ];
            assert_eq!(
                harness.frame(key),
                expected,
                "`{key}` sits where the layout engine put it ({rect:?} dp at {density})"
            );
            assert!(rect.height > 0 && rect.width > 0, "`{key}` has a size");
        }
    });
}

pub(super) fn a_tap_reaches_update(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(gallery());
        harness.click("increment");
        harness.click("increment");
        assert_eq!(harness.text("count").as_deref(), Some("Count: 2"));
    });
}

pub(super) fn typing_reports_each_change_and_the_framework_never_echoes(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(gallery());
        let field = harness.expect("field");
        for text in ["h", "hi"] {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test asserts on the effect below, not on what the call returns"
            )]
            let _ = crate::jni_host::call(
                &field,
                "setText",
                "(Ljava/lang/CharSequence;)V",
                &[Arg::Str(text)],
            );
            harness.pump();
        }
        assert_eq!(harness.text("echo").as_deref(), Some("Typed: hi (2 changes)"));
        // A render that sets the field to what it already shows reports
        // nothing: a tap elsewhere renders, and the count stays.
        harness.click("increment");
        assert_eq!(harness.text("echo").as_deref(), Some("Typed: hi (2 changes)"));
        assert_eq!(harness.text("field").as_deref(), Some("hi"));
    });
}

pub(super) fn controls_report_and_stay_controlled(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(gallery());
        harness.click("check");
        let checked = |key: &str| {
            crate::jni_host::call(&harness.expect(key), "isChecked", "()Z", &[])
                .is_ok_and(crate::jni_host::Ret::bool)
        };
        assert!(checked("check"), "the check box reported, and the component took it");
        assert!(checked("toggle"), "the switch follows the component's state");
        // The switch's own change is not the component's: it reports, the
        // component ignores it, and the switch shows the component's value.
        harness.click("toggle");
        assert!(checked("toggle"), "a refused change is undone");
        // A value the person sets on the seek bar arrives as `ValueChanged`.
        let slider = harness.expect("slider");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test asserts on the effect below, not on what the call returns"
        )]
        let _ = crate::jni_host::call(&slider, "setProgress", "(I)V", &[Arg::Int(7)]);
        harness.pump();
        // `setProgress` from code is not the person's (`fromUser` is false),
        // so the component still has 3.
        let progress = crate::jni_host::call(&slider, "getProgress", "()I", &[])
            .map_or(-1, crate::jni_host::Ret::int);
        assert_eq!(progress, 7);
        assert_eq!(
            harness.with_application(|application| {
                let mut value = String::new();
                application.view().visit(&mut |node, _, _| {
                    if let Node::Control(control) = node
                        && node.id() == NodeId::from_key("spinner")
                    {
                        value = format!("{:?}", control.control());
                    }
                });
                value
            }),
            format!("{:?}", rustnative_core::Control::Spinner { value: 3, min: 0, max: 10 })
        );
    });
}

/// A long scrolling column.
struct Long;

impl Component for Long {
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
        Node::column_with_layout(
            "list",
            (0..60).map(|index| Node::label(format!("row-{index}"), format!("Row {index}"))),
            LayoutStyle::default().height(SizeMode::Fill),
            ColumnStyle::default().overflow(Overflow::Scroll),
        )
    }
    fn update(&mut self, _event: Event) {}
}

pub(super) fn scrolling_renders_nothing(_: &Instrumentation) {
    on_main(|| {
        let harness =
            Harness::launch(Application::new(Long, Window::new("Long", Size::new(360, 400))));
        assert_eq!(harness.class_of("list"), "android.widget.ScrollView");
        let before = harness.census();
        let list = harness.expect("list");
        java(
            Class::Views,
            "scrollTo",
            "(Landroid/view/View;II)V",
            &[Arg::Obj(&list), Arg::Int(0), Arg::Int(400)],
        );
        harness.pump();
        let offset =
            java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &[Arg::Obj(&list)])
                .ints();
        assert_eq!(offset.get(1).copied(), Some(400), "the scroll view scrolled");
        assert_eq!(harness.census(), before, "no view was made or destroyed by scrolling");
    });
}

/// A component whose task finishes on another thread.
struct Waiter {
    answer: Option<u32>,
    started: bool,
}

impl Component for Waiter {
    type Props = ();
    type Message = u32;
    fn new((): ()) -> Self {
        Self { answer: None, started: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label(
            "answer",
            self.answer.map_or_else(|| "waiting".to_owned(), |answer| answer.to_string()),
        )
    }
    fn update(&mut self, _event: Event) {}
    fn message(&mut self, answer: u32) {
        self.answer = Some(answer);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, u32>) -> Node {
        if !std::mem::replace(&mut self.started, true) {
            let (reply, answer) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = reply.send(42);
            });
            let _ = context.spawn(async move { answer.await.unwrap_or(0) });
        }
        self.view()
    }
}

pub(super) fn a_task_on_another_thread_wakes_the_main_looper(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Waiter::new(()),
            Window::new("Waiter", Size::new(200, 100)),
        ));
        harness.pump_until("the task's answer", Duration::from_secs(5), |harness| {
            harness.text("answer").as_deref() == Some("42")
        });
    });
}

/// Persists how often its button was tapped.
struct Tally {
    taps: u32,
}

impl Component for Tally {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { taps: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("tap", self.taps.to_string())
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.persisted("taps", 0_u32).set(&self.taps);
        self.view()
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.taps += 1;
        }
    }
}

/// A disk that answers no write until the test lets go of its end of the
/// gate, and what it was asked to write and wrote.
struct SlowDisk {
    gate: Mutex<mpsc::Receiver<()>>,
    asked: Mutex<Vec<String>>,
    saved: Mutex<Vec<String>>,
}

impl StateStore for SlowDisk {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Ok(None)
    }
    fn save(&self, _key: &str, value: &[u8]) -> Result<(), ServiceError> {
        let value = String::from_utf8_lossy(value).into_owned();
        self.asked.lock().unwrap().push(value.clone());
        // An end, so that a main thread that waits fails the test, and does
        // not hang it.
        let opened = self.gate.lock().unwrap().recv_timeout(Duration::from_secs(10));
        assert!(opened.is_err(), "nothing is sent, the end is dropped");
        self.saved.lock().unwrap().push(value);
        Ok(())
    }
    fn remove(&self, _key: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        match change(None) {
            StateChange::Save(value) => self.save(key, &value),
            _ => Ok(()),
        }
    }
}

// U51 A33: nothing was saved while a person worked, so a process that was
// killed lost all of it; and a save must not keep a touch waiting.
pub(super) fn state_is_saved_while_a_person_works_and_no_touch_waits_for_the_disk(
    instrumentation: &Instrumentation,
) {
    let (open, gate) = mpsc::channel();
    let disk = Arc::new(SlowDisk {
        gate: Mutex::new(gate),
        asked: Mutex::default(),
        saved: Mutex::default(),
    });
    let store = Arc::<SlowDisk>::clone(&disk);
    on_main(move || {
        keep(Harness::launch(Application::with_services(
            Tally::new(()),
            Window::new("Tally", Size::new(200, 100)),
            Services::default().with_state_store(store),
        )));
    });
    let store = Arc::clone(&disk);
    instrumentation.wait_for("a save nothing asked for", Duration::from_secs(8), move || {
        !store.asked.lock().unwrap().is_empty()
    });
    assert!(disk.saved.lock().unwrap().is_empty(), "the main thread waited for the disk");
    // Changed again while the first value is on its way.
    on_main(|| {
        with_kept(|harness| {
            harness.click("tap");
            assert_eq!(harness.text("tap").as_deref(), Some("1"));
        });
    });
    assert!(disk.saved.lock().unwrap().is_empty(), "the main thread waited for the disk");
    drop(open);
    on_main(|| {
        with_kept(|harness| {
            harness.with_registry(|registry| {
                let saving = Work::Lifecycle(WindowId::PRIMARY, crate::protocol::LC_SAVE, 0);
                registry.handle(saving).expect("the state is saved");
            });
        });
    });
    assert_eq!(*disk.saved.lock().unwrap(), ["0", "1"], "both are written, the newest last");
}

/// A store that refuses its first two writes, and when each was asked for.
#[derive(Default)]
struct FullDisk {
    asked: Mutex<Vec<std::time::Instant>>,
}

impl StateStore for FullDisk {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Ok(None)
    }
    fn save(&self, _key: &str, _value: &[u8]) -> Result<(), ServiceError> {
        let mut asked = self.asked.lock().unwrap();
        asked.push(std::time::Instant::now());
        if asked.len() < 3 { Err(ServiceError::new("the disk is full")) } else { Ok(()) }
    }
    fn remove(&self, _key: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        match change(None) {
            StateChange::Save(value) => self.save(key, &value),
            _ => Ok(()),
        }
    }
}

// U51k review: a save the store refused waited for a person's next touch.
pub(super) fn a_refused_save_is_made_again_after_a_longer_pause_and_no_touch(
    instrumentation: &Instrumentation,
) {
    let disk = Arc::new(FullDisk::default());
    let store = Arc::<FullDisk>::clone(&disk);
    on_main(move || {
        keep(Harness::launch(Application::with_services(
            Tally::new(()),
            Window::new("Tally", Size::new(200, 100)),
            Services::default().with_state_store(store),
        )));
    });
    let store = Arc::clone(&disk);
    instrumentation.wait_for("the third try", Duration::from_secs(20), move || {
        store.asked.lock().unwrap().len() >= 3
    });
    let asked = disk.asked.lock().unwrap().clone();
    assert!(asked[2] - asked[1] > asked[1] - asked[0], "the pauses do not grow: {asked:?}");
    // The timer that looks what became of the last one is the last.
    instrumentation.wait_for("no save left to make", Duration::from_secs(20), || {
        with_kept(|harness| harness.with_registry(|registry| registry.timers.is_empty()))
    });
}

static YIELDS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Waits for an answer from another thread, then yields 1,000 times on the
/// main thread, counting.
struct Yielder {
    started: bool,
}

impl Component for Yielder {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { started: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("still", "a screen nothing changes")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !std::mem::replace(&mut self.started, true) {
            let (reply, answer) = tokio::sync::oneshot::channel::<()>();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = reply.send(());
            });
            context.spawn_local(async move {
                let _answered = answer.await;
                for _ in 0..1_000 {
                    YIELDS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let mut yielded = false;
                    std::future::poll_fn(|cx| {
                        if std::mem::replace(&mut yielded, true) {
                            std::task::Poll::Ready(())
                        } else {
                            cx.waker().wake_by_ref();
                            std::task::Poll::Pending
                        }
                    })
                    .await;
                }
            });
        }
        self.view()
    }
}

/// R1: a local task that yields 1,000 times, started by a completion on
/// another thread, finishes on a still screen with no input. Its pumps go
/// on through the idle handler, and nothing but that handler's own message
/// wakes the looper: this thread only watches a counter, since anything it
/// sent to the main thread (`on_main`, `waitForIdleSync`) would wake the
/// looper itself and hide a stall.
pub(super) fn a_yielding_task_finishes_on_a_still_screen(_: &Instrumentation) {
    YIELDS.store(0, std::sync::atomic::Ordering::SeqCst);
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Yielder::new(()),
            Window::new("Yielder", Size::new(200, 100)),
        ));
        super::harness::keep(harness);
    });
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while YIELDS.load(std::sync::atomic::Ordering::SeqCst) < 1_000 {
        let yields = YIELDS.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            std::time::Instant::now() < until,
            "the task stalled after {yields} of 1000 yields with nothing to wake the looper"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How many results [`Relay`] was given.
static RESULTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Two tasks on other threads: the second one's result comes while the
/// component is still at the first one's, so in the middle of a pump.
struct Relay {
    begun: bool,
}

impl Component for Relay {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { begun: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("still", "Still")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !std::mem::replace(&mut self.begun, true) {
            // Both long after the harness has let go of the main thread.
            for wait in [500, 700] {
                let _ = context.spawn(async move {
                    std::thread::sleep(Duration::from_millis(wait));
                });
            }
        }
        self.view()
    }
    fn message(&mut self, (): ()) {
        if RESULTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    fn update(&mut self, _event: Event) {}
}

// Such a result was handed over only when something else woke the window: the
// idle callback that a pump asks for looked for tasks, not for results. This
// thread sends the main one nothing, as above.
pub(super) fn a_result_that_comes_during_a_pump_is_handed_over(_: &Instrumentation) {
    RESULTS.store(0, std::sync::atomic::Ordering::SeqCst);
    on_main(|| {
        super::harness::keep(Harness::launch(Application::new(
            Relay::new(()),
            Window::new("Relay", Size::new(200, 100)),
        )));
    });
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while RESULTS.load(std::sync::atomic::Ordering::SeqCst) < 2 {
        let results = RESULTS.load(std::sync::atomic::Ordering::SeqCst);
        assert!(std::time::Instant::now() < until, "{results} of 2 results were handed over");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Labels of growing length, one of them constrained.
struct Labels;

impl Component for Labels {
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
        let long = "A label long enough that it must wrap onto several lines in a narrow column";
        Node::column(
            "root",
            [
                // A column stretches its children across; these take their text's width.
                Node::label_with_layout(
                    "short",
                    "Hi",
                    LayoutStyle::default().width(SizeMode::Auto).align_self(Alignment::Start),
                ),
                Node::label_with_layout(
                    "longer",
                    "Hello, world",
                    LayoutStyle::default().width(SizeMode::Auto).align_self(Alignment::Start),
                ),
                Node::label_with_layout(
                    "wrapped",
                    long,
                    LayoutStyle::default().width(SizeMode::Fixed(120)).align_self(Alignment::Start),
                ),
                Node::label("one-line", "A label"),
            ],
        )
    }
    fn update(&mut self, _event: Event) {}
}

pub(super) fn labels_measure_with_their_text_and_wrap(_: &Instrumentation) {
    on_main(|| {
        let harness =
            Harness::launch(Application::new(Labels, Window::new("Labels", Size::new(360, 600))));
        let short = harness.placed("short").expect("laid out");
        let longer = harness.placed("longer").expect("laid out");
        assert!(longer.width > short.width, "more text is wider: {short:?} {longer:?}");
        let wrapped = harness.placed("wrapped").expect("laid out");
        let one_line = harness.placed("one-line").expect("laid out");
        assert_eq!(wrapped.width, 120);
        assert!(
            wrapped.height >= one_line.height * 3,
            "it wraps: {wrapped:?} against {one_line:?}"
        );
        // The text view draws it in as many lines as it was measured at.
        let lines = crate::jni_host::call(&harness.expect("wrapped"), "getLineCount", "()I", &[])
            .map_or(0, crate::jni_host::Ret::int);
        assert!(lines >= 3, "the view wraps too ({lines} lines)");
    });
}

/// A list whose length the test changes.
struct Churn {
    rows: u32,
}

impl Component for Churn {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { rows: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            std::iter::once(Node::button("more", "More"))
                .chain(
                    (0..self.rows)
                        .map(|index| Node::label(format!("row-{index}"), format!("{index}"))),
                )
                .collect::<Vec<_>>(),
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.rows = if self.rows >= 40 { 0 } else { self.rows + 20 };
        }
    }
}

pub(super) fn churn_returns_the_census_to_its_baseline(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Churn::new(()),
            Window::new("Churn", Size::new(360, 600)),
        ));
        let baseline = harness.realized();
        for _ in 0..30 {
            harness.click("more");
        }
        // 30 clicks: 20, 40, 0, … ending at 0 rows.
        let (created, destroyed) = harness.census();
        assert_eq!(harness.realized(), baseline);
        assert_eq!(
            usize::try_from(created - destroyed).unwrap_or(usize::MAX),
            baseline,
            "every view made was released"
        );
        // Ten rounds of 20 and then 40 rows: 400 rows made and released.
        assert!(created >= 400, "the churn made views ({created})");
    });
}

/// A field that can hide what is typed, and as many rows as asked for.
struct Secret {
    masked: bool,
    rows: u32,
}

impl Component for Secret {
    type Props = u32;
    type Message = ();
    fn new(rows: u32) -> Self {
        Self { masked: true, rows }
    }
    fn props(&self) -> &u32 {
        &self.rows
    }
    fn set_props(&mut self, rows: u32) {
        self.rows = rows;
    }
    fn view(&self) -> Node {
        let rows = (0..self.rows).map(|row| Node::label(format!("row-{row}"), "row"));
        Node::column(
            "root",
            [
                Node::text_input("secret", "hunter2").masked(self.masked),
                Node::button("show", "Show"),
            ]
            .into_iter()
            .chain(rows),
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.masked = !self.masked;
        }
    }
}

fn secret(rows: u32) -> Harness {
    Harness::launch(Application::new(Secret::new(rows), Window::new("Secret", Size::new(360, 600))))
}

// L6-F28, L6-F34: a masked field is Android's own password field, and
// showing what it holds keeps the view (its focus, caret, and keyboard).
pub(super) fn a_masked_field_shows_and_tells_no_text(instrumentation: &Instrumentation) {
    // A service is told of a change up to 100 ms after it, and reads what was
    // there before until then. Nothing it reads on the way may have the text
    // of a field that is `masked`.
    let read_until = |shown: &str, masked: bool| {
        let until = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            instrumentation.wait_idle();
            let tree = instrumentation.dump_accessibility();
            assert!(
                !masked || !tree.contains("hunter2"),
                "a screen reader is not told the password:\n{tree}"
            );
            if tree.contains(shown) {
                return tree;
            }
            assert!(std::time::Instant::now() < until, "a service reads {shown:?}:\n{tree}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let identity = |harness: &Harness| {
        java(
            Class::Probe,
            "identity",
            "(Landroid/view/View;)I",
            &[Arg::Obj(&harness.expect("secret"))],
        )
        .int()
    };
    let before = on_main(move || {
        let harness = secret(0);
        let before = identity(&harness);
        super::harness::keep(harness);
        before
    });
    // By its id: some devices draw the text of a button in capitals.
    let tree = read_until("\tshow\t", true);
    let password = |tree: &str| {
        tree.lines().any(|line| line.split('\t').nth(5).is_some_and(|flags| flags.contains('p')))
    };
    assert!(password(&tree), "it is told that this is a password:\n{tree}");
    let after = on_main(move || {
        super::harness::with_kept(|harness| {
            harness.click("show");
            identity(harness)
        })
    });
    assert_eq!(before, after, "the same view, shown in place");
    let tree = read_until("\thunter2\t", false);
    assert!(!password(&tree), "shown:\n{tree}");
}

// L6-F43: laying out what has not changed tells no view anything, so its
// cost does not grow with the views. Nor does it when the keyboard takes some
// of the window: every view is placed again then, and each where it was.
pub(super) fn laying_out_the_same_tree_again_calls_no_view(_: &Instrumentation) {
    on_main(|| {
        let calls = |rows, keyboard| {
            let harness = secret(rows);
            harness.settle();
            let again = || {
                harness.with_registry(|registry| {
                    let window = registry.windows.get_mut(&WindowId::PRIMARY).expect("a window");
                    window.renderer.as_mut().expect("rendered").safe_area.bottom += keyboard;
                    registry.relayout(WindowId::PRIMARY).expect("laid out");
                });
            };
            // The first one may still have something to say.
            again();
            let before = crate::jni_host::counts::calls();
            again();
            crate::jni_host::counts::calls() - before
        };
        for keyboard in [0, 1] {
            let (few, many) = (calls(10, keyboard), calls(60, keyboard));
            assert_eq!(few, many, "calls grew with the views, the keyboard by {keyboard}");
        }
    });
}

/// A field that leaves the container it was in, as that goes, is replaced,
/// or stays.
struct Mover {
    step: u32,
    text: String,
}

impl Component for Mover {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { step: 0, text: "typed".into() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let field = Node::text_input("field", self.text.as_str());
        let next = Node::button("next", "Next");
        let children = match self.step {
            0 => vec![next, Node::column("box", [field])],
            // Out of a container that goes.
            1 => vec![next, field],
            2 => vec![field, next, Node::column("other", [])],
            // Into one, which then becomes a scrolling view: another class.
            3 => vec![next, Node::column("other", [field])],
            4 => vec![
                next,
                Node::column_with_layout(
                    "other",
                    [field],
                    LayoutStyle::default(),
                    ColumnStyle::default().overflow(Overflow::Scroll),
                ),
            ],
            // Out of it as it is replaced by the plain one again.
            _ => vec![next, Node::column("other", []), field],
        };
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.step += 1,
            Event::TextChanged { value, .. } => self.text = value,
            _ => {}
        }
    }
}

// The same, while an input method is in the middle of a word.
pub(super) fn a_field_moved_during_a_composition_goes_on_with_it(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Mover::new(()),
            Window::new("Mover", Size::new(360, 600)),
        ));
        let field = harness.expect("field");
        java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&field)]);
        let composing = |text: &str| {
            java(
                Class::Probe,
                "composing",
                "(Landroid/view/View;Ljava/lang/String;)Ljava/lang/String;",
                &[Arg::Obj(&field), Arg::Str(text)],
            )
            .string()
            .unwrap_or_default()
        };
        assert_eq!(composing("wor"), "wor");
        harness.pump();
        for step in 1..=5 {
            harness.click("next");
            harness.settle();
            assert_eq!(composing(""), "wor", "step {step}: the word was ended");
        }
        // The next letter replaces the word begun, and is not added to it.
        assert_eq!(composing("word"), "word");
        harness.pump();
        let text = harness.text("field").unwrap_or_default();
        assert_eq!(text.matches("wor").count(), 1, "{text}");
    });
}

/// A field that goes into a container: one that is hidden, or one that the
/// same update shows. Its button says how often it lost the focus.
struct Hider {
    step: u32,
    lost: u32,
}

impl Component for Hider {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { step: 0, lost: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let field = Node::text_input("field", "typed");
        let next = Node::button("next", format!("Lost {}", self.lost));
        let children = match self.step {
            0 | 2 => vec![next, field, Node::column("box", []).hidden(true)],
            1 => vec![next, Node::column("box", [field]).hidden(true)],
            _ => vec![next, Node::column("box", [field])],
        };
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.step += 1,
            Event::FocusLost { target } if target.local_key().as_deref() == Some("field") => {
                self.lost += 1;
            }
            _ => {}
        }
    }
}

// Android takes the focus from what it hides, and not from what is moved
// into something hidden: the person typed where nobody can see.
pub(super) fn a_field_moved_out_of_sight_gives_the_focus_up(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Hider::new(()),
            Window::new("Hider", Size::new(360, 600)),
        ));
        let field = harness.expect("field");
        let view = [Arg::Obj(&field)];
        let focus = || java(Class::Views, "focus", "(Landroid/view/View;)V", &view);
        let focused = || java(Class::Views, "hasFocus", "(Landroid/view/View;)Z", &view).bool();
        focus();
        assert!(focused(), "the field has the focus");
        harness.click("next");
        assert!(!focused(), "a hidden field has the focus");
        let node = harness.node("field");
        let known =
            harness.with_registry(|registry| registry.windows[&WindowId::PRIMARY].input.focused);
        assert!(node.is_some() && known != node, "the node was not told");
        assert_eq!(harness.text("next").as_deref(), Some("Lost 1"), "it hears so once");
        harness.click("next");
        focus();
        assert!(focused(), "the field has the focus again");
        // Into a container the same update shows: it keeps it.
        harness.click("next");
        assert!(focused(), "a field that is shown lost the focus");
        assert_eq!(harness.text("next").as_deref(), Some("Lost 1"), "it was told so");
    });
}

/// A field, and buttons that hide it, hide what it is in, and show both.
/// "show" says how often the field lost the focus.
struct Veil {
    hidden: Option<String>,
    lost: u32,
}

impl Component for Veil {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { hidden: None, lost: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let hidden = |key: &str| self.hidden.as_deref() == Some(key);
        let field = Node::text_input("field", "typed").hidden(hidden("hide field"));
        Node::column(
            "root",
            [
                Node::button("show", format!("Lost {}", self.lost)),
                Node::button("hide field", "Hide the field"),
                Node::button("hide box", "Hide the box"),
                Node::column("box", [field]).hidden(hidden("hide box")),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } => {
                self.hidden = target.local_key();
            }
            Event::FocusLost { target } if target.local_key().as_deref() == Some("field") => {
                self.lost += 1;
            }
            _ => {}
        }
    }
}

// Android takes the focus from what a render hides while nobody listens: the
// node heard nothing, and went on being the one keys were for.
pub(super) fn a_field_a_render_hides_hears_that_it_lost_the_focus(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Veil::new(()),
            Window::new("Veil", Size::new(360, 600)),
        ));
        let field = [Arg::Obj(&harness.expect("field"))];
        let node = harness.node("field");
        assert!(node.is_some(), "the field is in the tree");
        let known =
            || harness.with_registry(|registry| registry.windows[&WindowId::PRIMARY].input.focused);
        for (hide, lost) in [("hide field", "Lost 1"), ("hide box", "Lost 2")] {
            harness.click("show");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &field);
            harness.pump();
            assert_eq!(known(), node, "the field has the focus");
            harness.click(hide);
            assert_eq!(harness.text("show").as_deref(), Some(lost), "{hide}: it hears so once");
            assert_ne!(known(), node, "{hide}: keys are for it still");
            // Core would tell the node now if it took it for the focused one.
            harness.with_application(|application| {
                application.adopt_focus(WindowId::PRIMARY, None);
            });
            harness.click("show");
            assert_eq!(harness.text("show").as_deref(), Some(lost), "{hide}: core has it focused");
        }
    });
}

// The old view stayed in the window, owned by nothing, when the new one
// could not be made.
pub(super) fn a_view_that_cannot_be_replaced_is_not_left_behind(_: &Instrumentation) {
    on_main(|| {
        crate::register_foreign("suite.none", Size::new(10, 10), |_| None);
        let harness = Harness::launch(Application::new(
            Hider::new(()),
            Window::new("Hider", Size::new(360, 600)),
        ));
        let field = harness.expect("field");
        let attached =
            || crate::jni_host::call(&field, "isAttachedToWindow", "()Z", &[]).is_ok_and(Ret::bool);
        assert!(attached());
        let tree = Node::column(
            "root",
            [
                Node::button("next", "Next"),
                Node::foreign("field", "suite.none", LayoutStyle::default()),
                Node::column("box", []).hidden(true),
            ],
        );
        // By the renderer alone: a render that fails ends the application,
        // and its views with it.
        let failed = harness.with_registry(|registry| {
            let runtime = registry.windows.get_mut(&WindowId::PRIMARY).expect("the window");
            let (size, root) = (runtime.size, runtime.root.clone().expect("its root"));
            let renderer = runtime.renderer.as_mut().expect("its views");
            let theme = renderer.theme.clone();
            renderer
                .render(&tree, &theme, LayoutDirection::Ltr, &root, size, |_, _| Vec::new())
                .is_err()
        });
        assert!(failed, "no view can be made");
        assert!(!attached(), "the old view is still in the window");
    });
}

// Moves were applied after removals: the field left the window with the
// container, and the keyboard with it.
pub(super) fn a_focused_field_outlives_the_container_it_leaves(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Mover::new(()),
            Window::new("Mover", Size::new(360, 600)),
        ));
        let field = harness.expect("field");
        let view = [Arg::Obj(&field)];
        java(Class::Views, "focus", "(Landroid/view/View;)V", &view);
        let focused = || java(Class::Views, "hasFocus", "(Landroid/view/View;)Z", &view).bool();
        let same = |harness: &Harness| {
            let identity = |view: &JavaRef| {
                java(Class::Probe, "identity", "(Landroid/view/View;)I", &[Arg::Obj(view)]).int()
            };
            identity(&harness.expect("field")) == identity(&field)
        };
        assert!(focused(), "the field has the focus");
        for step in 1..=5 {
            harness.click("next");
            harness.settle();
            assert!(same(&harness), "step {step}: another view");
            assert!(focused(), "step {step}: the focus went");
            assert_eq!(harness.text("field").as_deref(), Some("typed"), "step {step}");
        }
    });
}

// The secret was in the field when it was unmasked to show something else,
// for whatever listens to the text to be told.
pub(super) fn a_field_is_emptied_before_it_is_unmasked(_: &Instrumentation) {
    on_main(|| {
        let harness = secret(0);
        let heard = java(
            Class::Probe,
            "heardUnmasked",
            "(Landroid/view/View;Ljava/lang/String;)Ljava/lang/String;",
            &[Arg::Obj(&harness.expect("secret")), Arg::Str("shown")],
        )
        .string()
        .unwrap_or_default();
        assert!(heard.contains("shown") && !heard.contains("hunter2"), "{heard:?}");
    });
}

struct TenThousand;

impl Component for TenThousand {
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
        Node::column(
            "root",
            [Node::list_box("list", (0..10_000).map(|row| format!("{row}")), None)],
        )
    }
    fn update(&mut self, _event: Event) {}
}

// Plan 6.6, appendix D8: 10,000 strings go to Java in one array without
// 10,000 local references standing. Since API 26 the table grows and no
// overflow ends the process, so the references are counted: while the array
// is handed over, the runtime writes its reference tables to the log.
pub(super) fn a_list_of_ten_thousand_items_is_handed_over(instrumentation: &Instrumentation) {
    let mark = format!("rn-references-{}", std::process::id());
    let handed = mark.clone();
    on_main(move || {
        let rows: Vec<String> = (0..10_000).map(|row| format!("{row}")).collect();
        let args = [Arg::Str(&handed), Arg::Strs(&rows)];
        java(Class::Probe, "references", "(Ljava/lang/String;[Ljava/lang/String;)V", &args);
    });
    let log = instrumentation.shell(&format!("logcat -d -v raw --pid={}", std::process::id()));
    let dump = log.split(mark.as_str()).nth(1).expect("the tables are between the two marks");
    // `local reference table dump:`, and in it `Last 10 entries (of 12):`.
    let locals = dump.split("local reference table dump:").nth(1).expect("the local references");
    let (_, standing) = locals.split_once("(of ").expect("how many there are");
    let standing: usize = standing
        .split(')')
        .next()
        .and_then(|count| count.parse().ok())
        .expect("how many there are");
    assert!(
        standing < 100,
        "{standing} local references stand while 10,000 strings are handed over"
    );
    on_main(|| {
        let harness = Harness::launch(Application::new(
            TenThousand,
            Window::new("Long", Size::new(360, 600)),
        ));
        let count = crate::jni_host::call(&harness.expect("list"), "getCount", "()I", &[])
            .map_or(0, Ret::int);
        assert_eq!(count, 10_000);
    });
}

/// The device harness as a conformance host, with the instrumentation.
struct AndroidHost(JavaRef);

struct AndroidDriver<'a> {
    harness: &'a Harness,
    /// What [`Driver::input_method`] asked each node's view for.
    connections: HashMap<String, JavaRef>,
    instrumentation: JavaRef,
}

impl Driver for AndroidDriver<'_> {
    fn click(&mut self, key: &str) {
        self.harness.click(key);
    }

    fn type_text(&mut self, key: &str, text: &str) {
        let field = self.harness.expect(key);
        for character in text.chars() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test asserts on the effect below, not on what the call returns"
            )]
            let _ = crate::jni_host::call(
                &field,
                "append",
                "(Ljava/lang/CharSequence;)V",
                &[Arg::Str(&character.to_string())],
            );
            self.harness.pump();
        }
    }

    fn scroll(&mut self, key: &str, dy: i32) {
        let view = self.harness.expect(key);
        let offset =
            java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &[Arg::Obj(&view)])
                .ints();
        let y = offset.get(1).copied().unwrap_or(0) + to_px(dy, self.harness.density());
        java(
            Class::Views,
            "scrollTo",
            "(Landroid/view/View;II)V",
            &[Arg::Obj(&view), Arg::Int(offset.first().copied().unwrap_or(0)), Arg::Int(y)],
        );
        self.harness.pump();
    }

    fn scroll_offset(&self, key: &str) -> i32 {
        // Read back from the view (L4-F17), in device pixels.
        let view = self.harness.expect(key);
        java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &[Arg::Obj(&view)])
            .ints()
            .get(1)
            .copied()
            .unwrap_or_else(|| panic!("`{key}` reported no scroll offset"))
    }

    fn advance(&mut self, duration: Duration) {
        let until = std::time::Instant::now() + duration;
        while std::time::Instant::now() < until {
            self.harness.pump();
            // The looper is not idle until they return either: the callback
            // the backend asked for is run here.
            let asked = self.harness.with_registry(|registry| {
                registry.idle_asked.load(std::sync::atomic::Ordering::Acquire)
            });
            if asked {
                crate::backend::idle();
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // The suites run on the main looper, so Choreographer calls nothing
        // until they return: its frame is run here, on the real clock.
        self.harness
            .with_registry(|registry| {
                let window = WindowId::PRIMARY;
                if registry.windows[&window].animation.timeline.is_active() {
                    return crate::animation::frame(registry, window, 0);
                }
                Ok(())
            })
            .expect("a frame");
        self.harness.pump();
    }

    fn set_motion(&mut self, motion: MotionPreference) -> Result<(), Unsupported> {
        self.harness.with_registry(|registry| registry.traits.motion = motion);
        self.harness.with_application(|application| application.set_motion_preference(motion));
        Ok(())
    }

    fn top(&self, key: &str) -> Result<i32, Unsupported> {
        self.frame(key).map(|frame| frame.y)
    }

    // In device pixels, from the window's root.
    fn frame(&self, key: &str) -> Result<Rect, Unsupported> {
        // Where it was told to be, once laid out: the looper would do that
        // before it draws.
        self.harness.settle();
        // Its offset in each parent up to the root, less what each scrolled.
        let int = |view: &JavaRef, method: &str| {
            crate::jni_host::call(view, method, "()I", &[]).map_or(0, Ret::int)
        };
        let root = self.harness.root().expect("the window has a root");
        let mut view = self.harness.expect(key);
        let mut frame = Rect::new(0, 0, int(&view, "getWidth"), int(&view, "getHeight"));
        while !same(&view, &root) {
            let parent = call_obj(&view, "getParent", "()Landroid/view/ViewParent;", &[])
                .unwrap_or_else(|| panic!("`{key}` is not inside the root"));
            frame.x += int(&view, "getLeft") - int(&parent, "getScrollX");
            frame.y += int(&view, "getTop") - int(&parent, "getScrollY");
            view = parent;
        }
        Ok(frame)
    }

    fn realized_objects(&self) -> usize {
        self.harness.realized()
    }

    // U38 fix round 1 (review H1): keys are real KeyEvents dispatched to the
    // activity, as the window delivers them: the backend's shortcut check
    // (`RnActivity.dispatchKeyEvent`) sees each first, then the focused
    // view. Tab and the arrows are then the focus navigation the view root
    // performs for one nothing consumed (`ViewRootImpl`'s
    // `performFocusNavigation`).
    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let code = key_code(key).ok_or(Unsupported)?;
        // Among radio buttons an arrow moves the focus by place and chooses
        // nothing, a gap `rustnative_conformance::gaps` declares. It is
        // pressed only where one is read-only, to see that it stays as it is,
        // and in rows, whose component moves the focus.
        let arrow = matches!(key, KeyCode::ArrowDown | KeyCode::ArrowRight);
        if arrow && !self.has_read_only_radio() && !self.goes_along_rows(key, modifiers) {
            return Err(Unsupported);
        }
        let meta = meta_state(modifiers);
        let activity = super::harness::test_activity();
        let mut consumed = false;
        for action in [0, 1] {
            consumed |= self.key_event(&activity, action, code, 0, meta);
        }
        let direction = match key {
            KeyCode::Tab if modifiers.shift => Some(FOCUS_BACKWARD),
            KeyCode::Tab => Some(FOCUS_FORWARD),
            KeyCode::ArrowDown => Some(FOCUS_DOWN),
            KeyCode::ArrowRight => Some(FOCUS_RIGHT),
            _ => None,
        };
        if let Some(direction) = direction.filter(|_| !consumed) {
            let root = self.harness.root().ok_or(Unsupported)?;
            let focused = call_obj(&root, "findFocus", "()Landroid/view/View;", &[]);
            let next = match &focused {
                Some(focused) => call_obj(
                    focused,
                    "focusSearch",
                    "(I)Landroid/view/View;",
                    &[Arg::Int(direction)],
                ),
                None => None,
            };
            let moved = match next.or(focused.is_none().then(|| root.clone())) {
                Some(view) => {
                    crate::jni_host::call(&view, "requestFocus", "(I)Z", &[Arg::Int(direction)])
                        .is_ok_and(Ret::bool)
                }
                None => false,
            };
            assert!(moved || focused.is_some(), "{key:?} focused something");
            self.harness.pump();
        }
        Ok(())
    }

    // Android sends the press of a held key again and again, with a count.
    fn hold(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let code = key_code(key).ok_or(Unsupported)?;
        let meta = meta_state(modifiers);
        let activity = super::harness::test_activity();
        for repeat in 0..=3 {
            self.key_event(&activity, 0, code, repeat, meta);
        }
        self.key_event(&activity, 1, code, 0, meta);
        Ok(())
    }

    fn focused(&self) -> Result<Option<String>, Unsupported> {
        let root = self.harness.root().ok_or(Unsupported)?;
        let Some(focused) = call_obj(&root, "findFocus", "()Landroid/view/View;", &[]) else {
            return Ok(None);
        };
        // The focus may be inside a node's view; walk up to the first view
        // that realizes a node.
        let keys: Vec<String> = self.harness.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .and_then(|runtime| runtime.renderer.as_ref())
                .map(|renderer| {
                    renderer.snapshot.nodes().filter_map(|node| node.id.local_key()).collect()
                })
                .unwrap_or_default()
        });
        let mut view = Some(focused);
        while let Some(current) = view {
            for key in &keys {
                if self.harness.view(key).is_some_and(|realized| same(&realized, &current)) {
                    return Ok(Some(key.clone()));
                }
            }
            view = call_obj(&current, "getParent", "()Landroid/view/ViewParent;", &[]);
        }
        Ok(None)
    }

    // These enter through `RnActivity`, `RnLayout` and `RnPointer`, as the
    // system's own calls do, not through the backend entry points below them
    // (U38 re-review 1, R4).

    // The root laid out at another size, as a resized window's is. Nothing
    // else lays it out before the suite has looked: the suites keep the main
    // thread.
    fn resize(&mut self, size: Size) -> Result<(), Unsupported> {
        let root = self.harness.root().ok_or(Unsupported)?;
        let density = self.harness.density();
        let width = to_px(i32::try_from(size.width).unwrap_or(i32::MAX), density);
        let height = to_px(i32::try_from(size.height).unwrap_or(i32::MAX), density);
        crate::jni_host::call(
            &root,
            "layout",
            "(IIII)V",
            &[Arg::Int(0), Arg::Int(0), Arg::Int(width), Arg::Int(height)],
        )
        .unwrap_or_else(|error| panic!("the root took another size: {error}"));
        self.harness.pump();
        Ok(())
    }

    // `Instrumentation.callActivityOnPause` and `callActivityOnResume`: what
    // the system's own activity thread calls to pause and resume one.
    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        let method = match lifecycle {
            Lifecycle::Suspending => "callActivityOnPause",
            Lifecycle::Resuming => "callActivityOnResume",
            _ => return Err(Unsupported),
        };
        crate::jni_host::call(
            &self.instrumentation,
            method,
            "(Landroid/app/Activity;)V",
            &[Arg::Obj(&super::harness::test_activity())],
        )
        .unwrap_or_else(|error| panic!("{method}: {error}"));
        self.harness.pump();
        Ok(())
    }

    // The callback the system invokes for back. The suite's activity is not
    // the launcher's, so back asks its window to close.
    fn request_close(&mut self) -> Result<bool, Unsupported> {
        let asked = java(
            Class::Probe,
            "back",
            "(Ldev/rustnative/android/RnActivity;)Z",
            &[Arg::Obj(&super::harness::test_activity())],
        )
        .bool();
        assert!(asked, "the activity keeps back while it would leave the window");
        self.harness.pump();
        let (closed, error) = self.harness.ended();
        assert!(error.is_none(), "closing the window failed: {error:?}");
        Ok(closed)
    }

    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        self.mouse(key, (0, 0), ACTION_HOVER_ENTER, 0, 0);
        self.mouse(key, (0, 0), ACTION_HOVER_MOVE, 0, 8);
        Ok(())
    }

    // What a mouse's press, drag and release send: the button's own events
    // between the contact's.
    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        self.mouse(key, (0, 0), ACTION_DOWN, BUTTON_PRIMARY, 0);
        self.mouse(key, (0, 0), ACTION_BUTTON_PRESS, BUTTON_PRIMARY, 0);
        self.mouse(key, (dx / 2, dy / 2), ACTION_MOVE, BUTTON_PRIMARY, 8);
        self.mouse(key, (dx, dy), ACTION_MOVE, BUTTON_PRIMARY, 16);
        self.mouse(key, (dx, dy), ACTION_BUTTON_RELEASE, 0, 24);
        self.mouse(key, (dx, dy), ACTION_UP, 0, 24);
        Ok(())
    }

    // The field reports each step of a composition as its text, as a keyboard
    // that composes every word needs (`gaps`).
    fn compose(&mut self, _key: &str, _preedit: &str, _commit: &str) -> Result<(), Unsupported> {
        Err(Unsupported)
    }

    // The same connection for each step, as the system's keyboard holds it,
    // also after focus has left the view.
    fn input_method(&mut self, key: &str, step: Composition) -> Result<(), Unsupported> {
        if !self.connections.contains_key(key) {
            let connection = input_connection(key, &self.harness.expect(key));
            self.connections.insert(key.to_owned(), connection);
        }
        let connection = &self.connections[key];
        match step {
            // An `InputConnection` is not told that a composition starts.
            Composition::Started => {}
            Composition::Updated { text, .. } => {
                self.say(key, connection, "setComposingText", &text);
            }
            Composition::Committed { text } => self.say(key, connection, "commitText", &text),
            Composition::Cancelled => {
                self.say(key, connection, "setComposingText", "");
                let done = crate::jni_host::call(connection, "finishComposingText", "()Z", &[]);
                assert!(done.is_ok(), "`{key}` finishes composing");
                self.harness.pump();
            }
        }
        Ok(())
    }

    // What the field's own Paste does, without the person's clipboard where
    // Android can (`RnProbe.paste`).
    fn paste(&mut self, key: &str, text: &str) -> Result<(), Unsupported> {
        let field = self.at_end(key);
        let pasted = java(
            Class::Probe,
            "paste",
            "(Landroid/widget/TextView;Ljava/lang/String;)Z",
            &[Arg::Obj(&field), Arg::Str(text)],
        )
        .bool();
        self.harness.pump();
        assert!(pasted, "`{key}` took the paste");
        Ok(())
    }

    // U38 fix round 1 (review H1): ACTION_CLICK through the view's own
    // `performAccessibilityAction` — the call the system makes on the
    // main thread when a screen reader acts (`RnAccess` is the delegate
    // that turns it into the portable action). UiAutomation's route
    // (`Instrumentation::perform_accessibility_action`) waits on the main
    // thread, which runs these suites.
    fn accessibility_action(
        &mut self,
        key: &str,
        action: AccessibleAction,
    ) -> Result<(), Unsupported> {
        if !matches!(action, AccessibleAction::Invoke) {
            return Err(Unsupported);
        }
        assert!(self.click_as_a_service(&self.harness.expect(key)), "`{key}` took ACTION_CLICK");
        Ok(())
    }

    // To the view itself, which asks nobody whether a person could reach it:
    // `performClick` and `performAccessibilityAction` run a disabled view's
    // listeners, and a text field tells of any change of its text.
    fn offer(&mut self, key: &str, input: Offer) -> Result<(), Unsupported> {
        let Some(view) = self.harness.view(key) else { return Ok(()) };
        match input {
            Offer::Click => self.harness.click(key),
            Offer::Text(character) => self.type_text(key, &character.to_string()),
            Offer::Invoke => {
                self.click_as_a_service(&view);
            }
            Offer::Key(character) => {
                let held =
                    crate::jni_host::call(&view, "requestFocus", "()Z", &[]).is_ok_and(Ret::bool);
                self.harness.pump();
                if held {
                    return self.press(KeyCode::Character(character), KeyModifiers::default());
                }
                // Through the activity it would go to the view that has the
                // focus.
                let code = key_code(KeyCode::Character(character)).ok_or(Unsupported)?;
                for action in [0, 1] {
                    self.key_event(&view, action, code, 0, 0);
                }
            }
        }
        Ok(())
    }

    // Keys and fingers go to the activity as its window hands them over, and
    // what opens is chosen from (`RnProbe.change`); no clipboard is touched
    // from Android 12 on.
    fn change(&mut self, key: &str, means: Means) -> Result<(), Unsupported> {
        self.harness.settle();
        let did = java(
            Class::Probe,
            "change",
            "(Ldev/rustnative/android/RnActivity;Landroid/view/View;Ljava/lang/String;)Z",
            &[
                Arg::Obj(&super::harness::test_activity()),
                Arg::Obj(&self.harness.expect(key)),
                Arg::Str(&format!("{means:?}")),
            ],
        )
        .bool();
        self.harness.settle();
        if did { Ok(()) } else { Err(Unsupported) }
    }

    fn shown(&self, key: &str) -> Result<String, Unsupported> {
        self.harness.settle();
        self.probe("shown", key).string().ok_or(Unsupported)
    }

    fn copied(&mut self, key: &str) -> Result<String, Unsupported> {
        self.harness.settle();
        self.probe("copied", key).string().ok_or(Unsupported)
    }

    fn told_read_only(&self, key: &str) -> Result<bool, Unsupported> {
        self.harness.settle();
        let view = [Arg::Obj(&self.harness.expect(key))];
        Ok(java(Class::Probe, "toldReadOnly", "(Landroid/view/View;)Z", &view).bool())
    }
}

const KEYCODE_DPAD_UP: i32 = 19;
const KEYCODE_DPAD_DOWN: i32 = 20;
const KEYCODE_DPAD_RIGHT: i32 = 22;
const KEYCODE_TAB: i32 = 61;
const KEYCODE_SPACE: i32 = 62;
const KEYCODE_ENTER: i32 = 66;
const KEYCODE_ESCAPE: i32 = 111;
const KEYCODE_F2: i32 = 132;
// `MotionEvent` actions and its first button.
const ACTION_DOWN: i32 = 0;
const ACTION_UP: i32 = 1;
const ACTION_MOVE: i32 = 2;
const ACTION_HOVER_MOVE: i32 = 7;
const ACTION_HOVER_ENTER: i32 = 9;
const ACTION_BUTTON_PRESS: i32 = 11;
const ACTION_BUTTON_RELEASE: i32 = 12;
const BUTTON_PRIMARY: i32 = 1;
const META_SHIFT_ON: i32 = 0x1;
const META_ALT_ON: i32 = 0x2;
const META_CTRL_ON: i32 = 0x1000;
const FOCUS_BACKWARD: i32 = 1;
const FOCUS_FORWARD: i32 = 2;
const FOCUS_RIGHT: i32 = 66;
const FOCUS_DOWN: i32 = 130;

/// `modifiers` as a `KeyEvent` has them.
fn meta_state(modifiers: KeyModifiers) -> i32 {
    (if modifiers.shift { META_SHIFT_ON } else { 0 })
        | if modifiers.ctrl { META_CTRL_ON } else { 0 }
        | if modifiers.alt { META_ALT_ON } else { 0 }
}

/// The code of `key`, one of those the suites press.
fn key_code(key: KeyCode) -> Option<i32> {
    match key {
        KeyCode::Tab => Some(KEYCODE_TAB),
        KeyCode::Enter => Some(KEYCODE_ENTER),
        KeyCode::Space => Some(KEYCODE_SPACE),
        KeyCode::Escape => Some(KEYCODE_ESCAPE),
        KeyCode::Function(2) => Some(KEYCODE_F2),
        KeyCode::ArrowUp => Some(KEYCODE_DPAD_UP),
        KeyCode::ArrowDown => Some(KEYCODE_DPAD_DOWN),
        KeyCode::ArrowRight => Some(KEYCODE_DPAD_RIGHT),
        // KEYCODE_A is 29, and the alphabet follows it.
        KeyCode::Character(character) if character.is_ascii_lowercase() => {
            Some(29 + i32::from(u8::try_from(character).unwrap_or(b'a') - b'a'))
        }
        _ => None,
    }
}

impl AndroidDriver<'_> {
    /// Hands `target`, an activity or a view, a key going down (0), for the
    /// `repeat`th time after the first, or up (1); whether it took it.
    fn key_event(&self, target: &JavaRef, action: i32, code: i32, repeat: i32, meta: i32) -> bool {
        let event = new_object(
            "android/view/KeyEvent",
            "(JJIIII)V",
            &[
                Arg::Long(0),
                Arg::Long(0),
                Arg::Int(action),
                Arg::Int(code),
                Arg::Int(repeat),
                Arg::Int(meta),
            ],
        );
        let taken = crate::jni_host::call(
            target,
            "dispatchKeyEvent",
            "(Landroid/view/KeyEvent;)Z",
            &[Arg::Obj(&event)],
        )
        .is_ok_and(Ret::bool);
        self.harness.pump();
        taken
    }

    /// Performs a screen reader's click on `view`; whether it took it.
    fn click_as_a_service(&self, view: &JavaRef) -> bool {
        const ACTION_CLICK: i32 = 16;
        let taken = crate::jni_host::call(
            view,
            "performAccessibilityAction",
            "(ILandroid/os/Bundle;)Z",
            &[Arg::Int(ACTION_CLICK), Arg::Null],
        )
        .is_ok_and(Ret::bool);
        self.harness.pump();
        taken
    }

    /// Whether `key` goes along rows of which one takes the focus.
    fn goes_along_rows(&self, key: KeyCode, modifiers: KeyModifiers) -> bool {
        self.harness.with_registry(|registry| {
            let runtime = registry.windows.get(&WindowId::PRIMARY);
            let renderer = runtime.and_then(|runtime| runtime.renderer.as_ref());
            renderer.is_some_and(|renderer| {
                renderer.snapshot.nodes().any(|node| {
                    node.accessibility.is_focusable()
                        && renderer.snapshot.goes_along_rows(node.id, key, modifiers)
                })
            })
        })
    }

    fn has_read_only_radio(&self) -> bool {
        self.harness.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .and_then(|runtime| runtime.renderer.as_ref())
                .is_some_and(|renderer| {
                    renderer.snapshot.nodes().any(|node| {
                        node.accessibility.role() == AccessibilityRole::RadioButton
                            && node.accessibility.is_read_only()
                    })
                })
        })
    }

    /// What the probe's `method` says of `key`'s view.
    fn probe(&self, method: &str, key: &str) -> Ret {
        let view = self.harness.expect(key);
        java(Class::Probe, method, "(Landroid/view/View;)Ljava/lang/String;", &[Arg::Obj(&view)])
    }

    /// An input method's `method` with `text`, through `connection` to `key`.
    fn say(&self, key: &str, connection: &JavaRef, method: &str, text: &str) {
        let done = crate::jni_host::call(
            connection,
            method,
            "(Ljava/lang/CharSequence;I)Z",
            &[Arg::Str(text), Arg::Int(1)],
        )
        .is_ok_and(Ret::bool);
        assert!(done, "`{key}` took {method}");
        self.harness.pump();
    }

    /// One event of a mouse at `at` (dp from the middle of `key`), `millis`
    /// after the first, handed to the activity as its window hands it.
    fn mouse(&self, key: &str, at: (i32, i32), action: i32, buttons: i32, millis: i64) {
        const START: i64 = 1_000;
        #[allow(clippy::cast_precision_loss, reason = "a few pixels")]
        let px = |length: i32| to_px(length, self.harness.density()) as f32;
        java(
            Class::Probe,
            "mouse",
            "(Ldev/rustnative/android/RnActivity;Landroid/view/View;FFIIJJ)Z",
            &[
                Arg::Obj(&super::harness::test_activity()),
                Arg::Obj(&self.harness.expect(key)),
                Arg::Float(px(at.0)),
                Arg::Float(px(at.1)),
                Arg::Int(action),
                Arg::Int(buttons),
                Arg::Long(START),
                Arg::Long(START + millis),
            ],
        );
        self.harness.pump();
    }

    /// Focuses the text field `key` with the caret after its text.
    fn at_end(&self, key: &str) -> JavaRef {
        let field = self.harness.expect(key);
        let length = crate::jni_host::call(&field, "length", "()I", &[]).map_or(0, Ret::int);
        let focused =
            crate::jni_host::call(&field, "requestFocus", "()Z", &[]).is_ok_and(Ret::bool);
        assert!(focused, "`{key}` takes focus");
        let placed = crate::jni_host::call(&field, "setSelection", "(I)V", &[Arg::Int(length)]);
        assert!(placed.is_ok(), "the caret moves to the end of `{key}`");
        self.harness.pump();
        field
    }
}

/// The connection `view`, which realizes `key`, gives an input method.
fn input_connection(key: &str, view: &JavaRef) -> JavaRef {
    let info = new_object("android/view/inputmethod/EditorInfo", "()V", &[]);
    call_obj(
        view,
        "onCreateInputConnection",
        "(Landroid/view/inputmethod/EditorInfo;)Landroid/view/inputmethod/InputConnection;",
        &[Arg::Obj(&info)],
    )
    .unwrap_or_else(|| panic!("`{key}` gives an input method no connection"))
}

/// Whether `a` and `b` are the same Java object.
fn same(a: &JavaRef, b: &JavaRef) -> bool {
    crate::jni_host::same_object(a, b)
}

/// Calls `method` on `target` for an object result.
fn call_obj(target: &JavaRef, method: &str, signature: &str, args: &[Arg<'_>]) -> Option<JavaRef> {
    crate::jni_host::call(target, method, signature, args).ok().and_then(Ret::obj)
}

/// A new `class` object, made with the constructor `signature`.
fn new_object(class: &str, signature: &str, args: &[Arg<'_>]) -> JavaRef {
    crate::jni_host::construct(class, signature, args)
        .unwrap_or_else(|error| panic!("cannot make a {class}: {error}"))
}

impl ConformanceHost for AndroidHost {
    fn name(&self) -> &'static str {
        "android"
    }

    fn run<C, F>(&mut self, window: Window, root: F, script: &mut dyn FnMut(&mut dyn Driver))
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        let harness = Harness::launch(Application::new(root(), window));
        let instrumentation = self.0.clone();
        script(&mut AndroidDriver {
            harness: &harness,
            connections: HashMap::new(),
            instrumentation,
        });
    }
}

pub(super) fn a_run_outside_an_activitys_start_gives_the_application_back(_: &Instrumentation) {
    on_main(|| {
        let refused = a_refused_start_leaves_it_unstarted(|application| {
            crate::AndroidPlatform::new().run(application)
        });
        assert!(matches!(refused, crate::Error::NoActivity), "{refused:?}");
    });
}

pub(super) fn the_shared_guarantee_suites_hold_on_android(instrumentation: &Instrumentation) {
    // Tab moves the focus out of touch mode, which an earlier test's tap leaves on.
    let _keys = instrumentation.touch_mode(false);
    // Android gives the rows of a list what a service is told of them only
    // while one listens, which none does before the first test that asks one.
    assert!(instrumentation.listened_to(), "a service listens");
    let instrumentation = instrumentation.0.clone();
    on_main(|| rustnative_conformance::suites::all(&mut AndroidHost(instrumentation)));
}

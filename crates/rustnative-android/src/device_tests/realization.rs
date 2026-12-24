//! The realized tree on a real device (Phase 1): every kind is its platform
//! view, placed where the layout engine put it; taps and typing reach
//! components; the framework never echoes; scrolling renders nothing; a
//! task on another thread wakes the main looper; measurement is the
//! host's; churn returns the census; and the shared guarantee suites hold.

use std::time::Duration;

use rustnative_conformance::host::{ConformanceHost, Driver, Unsupported};
use rustnative_core::{
    AccessibleAction, Alignment, Application, CalendarDate, ColumnStyle, Component,
    ComponentContext, Event, KeyCode, KeyModifiers, LayoutStyle, Lifecycle, Node, NodeId, Overflow,
    Size, SizeMode, Window, WindowId,
};

use super::harness::{Harness, Instrumentation, java, on_main};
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
            ("select", "android.widget.Spinner"),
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
                    if let Node::Control(control) = node {
                        if node.id() == NodeId::from_key("spinner") {
                            value = format!("{:?}", control.control());
                        }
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

/// The device harness as a conformance host.
struct AndroidHost;

struct AndroidDriver<'a> {
    harness: &'a Harness,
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
            std::thread::sleep(Duration::from_millis(2));
        }
        self.harness.pump();
    }

    fn realized_objects(&self) -> usize {
        self.harness.realized()
    }

    // U38 fix round 1 (review H1): keys are real KeyEvents dispatched to the
    // activity, as the window delivers them: the backend's shortcut check
    // (`RnActivity.dispatchKeyEvent`) sees each first, then the focused
    // view. Tab is then the focus navigation the view root performs for an
    // unconsumed Tab (`ViewRootImpl`'s `performFocusNavigation`).
    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let code = match key {
            KeyCode::Tab => KEYCODE_TAB,
            // KEYCODE_A is 29, and the alphabet follows it.
            KeyCode::Character(character) if character.is_ascii_lowercase() => {
                29 + i32::from(u8::try_from(character).unwrap_or(b'a') - b'a')
            }
            _ => return Err(Unsupported),
        };
        let meta = if modifiers.shift { META_SHIFT_ON } else { 0 }
            | if modifiers.ctrl { META_CTRL_ON } else { 0 }
            | if modifiers.alt { META_ALT_ON } else { 0 };
        let activity = super::harness::test_activity();
        let mut consumed = false;
        for action in [0, 1] {
            let event = new_object(
                "android/view/KeyEvent",
                "(JJIIII)V",
                &[
                    Arg::Long(0),
                    Arg::Long(0),
                    Arg::Int(action),
                    Arg::Int(code),
                    Arg::Int(0),
                    Arg::Int(meta),
                ],
            );
            consumed |= crate::jni_host::call(
                &activity,
                "dispatchKeyEvent",
                "(Landroid/view/KeyEvent;)Z",
                &[Arg::Obj(&event)],
            )
            .is_ok_and(Ret::bool);
            self.harness.pump();
        }
        if code == KEYCODE_TAB && !consumed {
            let direction = if modifiers.shift { FOCUS_BACKWARD } else { FOCUS_FORWARD };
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
            assert!(moved || focused.is_some(), "Tab focused something");
            self.harness.pump();
        }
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

    // What `Activity.onPause` and `onResume` report to the backend
    // (`RnActivity`'s `nativeLifecycle`), on the primary window.
    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        let what = match lifecycle {
            Lifecycle::Suspending => crate::protocol::LC_PAUSE,
            Lifecycle::Resuming => crate::protocol::LC_RESUME,
            _ => return Err(Unsupported),
        };
        crate::backend::post(crate::backend::Work::Lifecycle(WindowId::PRIMARY, what, 0));
        self.harness.pump();
        Ok(())
    }

    // Pointer frames enter where the root layout hands every MotionEvent to
    // the backend (`RnLayout.dispatchTouchEvent` → `RnPointer.offer` →
    // `nativePointer`), as a mouse (`TOOL_TYPE_MOUSE`), in root pixels.
    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        let (x, y) = self.origin(key);
        let at = |offset: f32| (x + offset, y + offset);
        self.pointer(ACTION_HOVER_ENTER, at(10.0), 0);
        self.pointer(ACTION_HOVER_MOVE, at(12.0), 0);
        Ok(())
    }

    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        let (x, y) = self.origin(key);
        let density = self.harness.density();
        #[expect(clippy::cast_precision_loss, reason = "a drag of a few hundred pixels")]
        let (to_x, to_y) = (x + 10.0 + dx as f32 * density, y + 10.0 + dy as f32 * density);
        self.pointer(ACTION_HOVER_MOVE, (x + 10.0, y + 10.0), 0);
        self.pointer(ACTION_DOWN, (x + 10.0, y + 10.0), BUTTON_PRIMARY);
        self.pointer(ACTION_MOVE, (to_x, to_y), BUTTON_PRIMARY);
        self.pointer(ACTION_UP, (to_x, to_y), 0);
        Ok(())
    }

    // An input method composes through the field's own InputConnection
    // (`onCreateInputConnection`), the object the system's keyboard holds.
    fn compose(&mut self, key: &str, preedit: &str, commit: &str) -> Result<(), Unsupported> {
        let field = self.at_end(key);
        let info = new_object("android/view/inputmethod/EditorInfo", "()V", &[]);
        let connection = call_obj(
            &field,
            "onCreateInputConnection",
            "(Landroid/view/inputmethod/EditorInfo;)Landroid/view/inputmethod/InputConnection;",
            &[Arg::Obj(&info)],
        )
        .unwrap_or_else(|| panic!("`{key}` gives an input method no connection"));
        for (method, text) in [("setComposingText", preedit), ("commitText", commit)] {
            let done = crate::jni_host::call(
                &connection,
                method,
                "(Ljava/lang/CharSequence;I)Z",
                &[Arg::Str(text), Arg::Int(1)],
            )
            .is_ok_and(Ret::bool);
            assert!(done, "`{key}` took {method}");
            self.harness.pump();
        }
        Ok(())
    }

    // The field's own Paste (`onTextContextMenuItem(android.R.id.paste)`)
    // from the system clipboard, which is put back as it was afterwards.
    fn paste(&mut self, key: &str, text: &str) -> Result<(), Unsupported> {
        const PASTE: i32 = 0x0102_0022;
        let field = self.at_end(key);
        let clipboard = call_obj(
            &super::harness::test_activity(),
            "getSystemService",
            "(Ljava/lang/String;)Ljava/lang/Object;",
            &[Arg::Str("clipboard")],
        )
        .expect("the clipboard service");
        let previous = call_obj(&clipboard, "getPrimaryClip", "()Landroid/content/ClipData;", &[]);
        let clip = static_obj(
            "android/content/ClipData",
            "newPlainText",
            "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;",
            &[Arg::Str("conformance"), Arg::Str(text)],
        );
        let set = |clip: &JavaRef| {
            crate::jni_host::call(
                &clipboard,
                "setPrimaryClip",
                "(Landroid/content/ClipData;)V",
                &[Arg::Obj(clip)],
            )
            .is_ok()
        };
        assert!(set(&clip), "the clipboard took the text");
        let pasted =
            crate::jni_host::call(&field, "onTextContextMenuItem", "(I)Z", &[Arg::Int(PASTE)])
                .is_ok_and(Ret::bool);
        self.harness.pump();
        let restored = match &previous {
            Some(previous) => set(previous),
            None => crate::jni_host::call(&clipboard, "clearPrimaryClip", "()V", &[]).is_ok(),
        };
        assert!(pasted, "`{key}` took the paste");
        assert!(restored, "the clipboard is put back");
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
        const ACTION_CLICK: i32 = 16;
        if !matches!(action, AccessibleAction::Invoke) {
            return Err(Unsupported);
        }
        let view = self.harness.expect(key);
        let taken = crate::jni_host::call(
            &view,
            "performAccessibilityAction",
            "(ILandroid/os/Bundle;)Z",
            &[Arg::Int(ACTION_CLICK), Arg::Null],
        )
        .is_ok_and(crate::jni_host::Ret::bool);
        assert!(taken, "`{key}` took ACTION_CLICK");
        self.harness.pump();
        Ok(())
    }
}

const KEYCODE_TAB: i32 = 61;
const META_SHIFT_ON: i32 = 0x1;
const META_ALT_ON: i32 = 0x2;
const META_CTRL_ON: i32 = 0x1000;
const FOCUS_BACKWARD: i32 = 1;
const FOCUS_FORWARD: i32 = 2;
const ACTION_DOWN: i32 = 0;
const ACTION_UP: i32 = 1;
const ACTION_MOVE: i32 = 2;
const ACTION_HOVER_MOVE: i32 = 7;
const ACTION_HOVER_ENTER: i32 = 9;
const TOOL_TYPE_MOUSE: i32 = 3;
const BUTTON_PRIMARY: i32 = 1;

impl AndroidDriver<'_> {
    /// Where `key`'s view starts, in its root's pixels: its offsets in each
    /// parent up to the root, less what each parent scrolled.
    fn origin(&self, key: &str) -> (f32, f32) {
        let root = self.harness.root().expect("the window has a root");
        let int = |view: &JavaRef, method: &str| {
            crate::jni_host::call(view, method, "()I", &[]).map_or(0, Ret::int)
        };
        let (mut x, mut y) = (0, 0);
        let mut view = self.harness.expect(key);
        while !same(&view, &root) {
            x += int(&view, "getLeft");
            y += int(&view, "getTop");
            let Some(parent) = call_obj(&view, "getParent", "()Landroid/view/ViewParent;", &[])
            else {
                panic!("`{key}` is not inside the root");
            };
            x -= int(&parent, "getScrollX");
            y -= int(&parent, "getScrollY");
            view = parent;
        }
        #[expect(clippy::cast_precision_loss, reason = "a screen's pixels")]
        (x as f32, y as f32)
    }

    fn pointer(&self, action: i32, (x, y): (f32, f32), buttons: i32) {
        let frame = crate::input::PointerFrame {
            action,
            action_index: 0,
            ids: vec![0],
            tools: vec![TOOL_TYPE_MOUSE],
            values: vec![x, y, 0.5, 0.0, 0.0, 0.0, 0.0],
            buttons,
            meta: 0,
            time: 0,
        };
        crate::backend::answer(WindowId::PRIMARY, |registry| {
            crate::input::pointer(registry, WindowId::PRIMARY, &frame)
        });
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

/// Calls the static `method` of `class`, for an object result.
fn static_obj(class: &str, method: &str, signature: &str, args: &[Arg<'_>]) -> JavaRef {
    crate::jni_host::call_static_of(class, method, signature, args)
        .ok()
        .and_then(Ret::obj)
        .unwrap_or_else(|| panic!("{class}.{method} gave nothing"))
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
        script(&mut AndroidDriver { harness: &harness });
    }
}

pub(super) fn the_shared_guarantee_suites_hold_on_android(_: &Instrumentation) {
    on_main(|| rustnative_conformance::suites::all(&mut AndroidHost));
}

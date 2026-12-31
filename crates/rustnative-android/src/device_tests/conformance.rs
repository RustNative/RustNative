//! The new-backend checklist's Android rows that need a device
//! (`docs/conformance/new-backend-checklist.md`): cursors per node,
//! per-property mappers, and the panic policy at the JNI boundary.

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, CalendarDate, ColumnStyle, Component,
    ComponentContext, Cursor, DrawList, Event, ImageData, InputInterest, LayoutStyle, Node, NodeId,
    NodeKind, Overflow, Rect, Size, SizeMode, VirtualElement, Window, WindowId, WindowRequests,
};

use super::harness::{Harness, Instrumentation, java, on_main};
use crate::jni_host::{Arg, Class, call};
use crate::{MappedProperty, MapperMode, MapperTarget, register_mapper};

struct Panel;

impl Component for Panel {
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
            [
                Node::button("go", "Go").with_cursor(Cursor::Pointer),
                Node::label("count", "unchanged"),
                Node::button("boom", "Boom"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { target } = event {
            assert!(
                target != rustnative_core::NodeId::from_key("boom"),
                "a deliberate panic in a handler"
            );
        }
    }
}

fn application() -> Application {
    Application::new(Panel, Window::new("Conformance", Size::new(320, 240)))
}

fn launch() -> Harness {
    Harness::launch(application())
}

pub(super) fn a_node_s_cursor_is_its_view_s_pointer_icon(_: &Instrumentation) {
    on_main(|| {
        let harness = launch();
        let shows = |key: &str, icon: i32| {
            java(
                Class::Views,
                "showsCursor",
                "(Landroid/view/View;I)Z",
                &[Arg::Obj(&harness.expect(key)), Arg::Int(icon)],
            )
            .bool()
        };
        assert!(
            shows("go", crate::input::pointer_icon(Cursor::Pointer)),
            "the hand over the button"
        );
        assert!(
            !shows("count", crate::input::pointer_icon(Cursor::Pointer)),
            "the label keeps its own"
        );
    });
}

/// The mappers a test registers, gone when it ends however it ends (L6-F48).
struct Mappers;

impl Drop for Mappers {
    fn drop(&mut self) {
        crate::clear_mappers();
    }
}

pub(super) fn mappers_extend_and_replace_what_the_backend_applies(_: &Instrumentation) {
    on_main(|| {
        let _mappers = Mappers;
        let application = application();
        register_mapper(
            application.ui_thread(),
            MapperTarget::Kind(NodeKind::Button),
            MappedProperty::Text,
            MapperMode::Extend,
            |context| {
                crate::jni_host::best_effort(
                    Class::Views,
                    "setTooltip",
                    "(Landroid/view/View;Ljava/lang/String;)V",
                    &[Arg::Obj(&context.view.0), Arg::Str("added by a mapper")],
                );
            },
        );
        register_mapper(
            application.ui_thread(),
            MapperTarget::Key("count".into()),
            MappedProperty::Text,
            MapperMode::Replace,
            |context| {
                crate::jni_host::best_effort(
                    Class::Views,
                    "setText",
                    "(Landroid/view/View;Ljava/lang/String;)V",
                    &[Arg::Obj(&context.view.0), Arg::Str("drawn my way")],
                );
            },
        );
        let harness = Harness::launch(application);
        let tooltip = java(
            Class::Views,
            "tooltip",
            "(Landroid/view/View;)Ljava/lang/String;",
            &[Arg::Obj(&harness.expect("go"))],
        )
        .string();
        assert_eq!(tooltip.as_deref(), Some("added by a mapper"));
        assert_eq!(harness.text("count").as_deref(), Some("drawn my way"), "replaced");
        assert_eq!(crate::active_mappers().len(), 2, "the inspector lists both");
    });
}

/// Every kind of view the churn makes, there or not.
struct Mounted(bool);

impl Component for Mounted {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(false)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let fixed = LayoutStyle::new().width(SizeMode::Fixed(40)).height(SizeMode::Fixed(40));
        let mut children = vec![Node::button("switch", "Switch")];
        if self.0 {
            children.push(Node::column(
                "mounted",
                vec![
                    Node::label("label", "A label"),
                    Node::button("button", "A button").with_cursor(Cursor::Pointer),
                    Node::link("link", "A link"),
                    Node::text_input("field", "text"),
                    Node::text_input("secret", "text").masked(true),
                    Node::multiline_text("notes", "One\nTwo"),
                    Node::checkbox("check", "A check", true),
                    Node::toggle("toggle", "A toggle", true),
                    Node::radio("radio", "A radio", true),
                    Node::slider("slider", 4, 0, 10),
                    Node::progress("progress", Some(40)),
                    Node::spinner("spinner", 4, 0, 10),
                    Node::select("select", ["One", "Two"], Some(0)),
                    Node::date_picker("date", CalendarDate::new(2026, 10, 6).unwrap_or_default()),
                    Node::list_box("list", ["One", "Two"], None),
                    Node::separator("separator"),
                    Node::tab_bar("tabs", ["One", "Two"], 0, LayoutStyle::new()),
                    Node::image(
                        "image",
                        ImageData::rgba(1, 1, vec![1, 2, 3, 255], false).expect("an image"),
                    ),
                    Node::canvas("canvas", DrawList::new(), fixed).with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::Canvas).element(
                            VirtualElement::new(
                                "element",
                                AccessibilityInfo::new(AccessibilityRole::Image).name("Inside"),
                                Rect::new(0, 0, 10, 10),
                            ),
                        ),
                    ),
                    Node::native_surface("surface", fixed),
                    Node::row("row", [Node::label("inner", "Inside")])
                        .with_input(InputInterest::new().drop_target()),
                    Node::column_with_layout(
                        "scroll",
                        [Node::label("deep", "Inside")],
                        fixed,
                        ColumnStyle::default().overflow(Overflow::Scroll),
                    ),
                ],
            ));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.0 = !self.0;
        }
    }
}

// Plan 6.3: a hundred mounts and unmounts, after ten to warm the caches,
// leave no JNI global reference and no view behind. It counts the references
// Rust holds: what the Java side makes and keeps, other than the view, is not
// seen.
pub(super) fn a_hundred_mounts_leave_no_reference_and_no_view(instrumentation: &Instrumentation) {
    on_main(|| {
        super::harness::keep(Harness::launch(Application::new(
            Mounted(false),
            Window::new("Mounted", Size::new(360, 700)),
        )));
    });
    let cycle = |watched: bool| {
        on_main(move || {
            super::harness::with_kept(|harness| {
                harness.click("switch");
                harness.settle();
                if watched {
                    let mounted = harness.expect("mounted");
                    java(Class::Probe, "watch", "(Landroid/view/View;)V", &[Arg::Obj(&mounted)]);
                }
                harness.click("switch");
                harness.settle();
            });
        });
        // The looper runs what the views posted, which may hold them.
        instrumentation.wait_idle();
    };
    let globals = || on_main(crate::jni_host::counts::globals);
    for _ in 0..10 {
        cycle(false);
    }
    let children = || {
        on_main(|| {
            super::harness::with_kept(|harness| {
                let root = harness.expect("root");
                java(Class::Probe, "children", "(Landroid/view/View;)I", &[Arg::Obj(&root)]).int()
            })
        })
    };
    let (before, shown) = (globals(), children());
    for _ in 0..100 {
        cycle(true);
    }
    assert_eq!(globals(), before, "global references piled up");
    assert_eq!(children(), shown, "views were left in the window");
    // The column and at least the view of each kind in it, each time.
    let watched = java(Class::Probe, "watched", "()I", &[]).int();
    assert!(watched >= 100 * 23, "only {watched} views were watched");
    // Off the main thread, which may still have a view on its stack.
    let leaked = java(Class::Probe, "leaked", "()Ljava/lang/String;", &[]).string();
    let leaked = leaked.expect("the views still held");
    // One may be Android's, where its own list of children holds it.
    let excused =
        (26..=30).contains(&instrumentation.api_level()).then_some(super::heap::DRAWING_ORDER);
    let (holders, androids) =
        if leaked.is_empty() { (String::new(), 0) } else { super::heap::holders_but(excused) };
    assert!(
        holders.is_empty() && androids == leaked.lines().count(),
        "views nothing shows are still held, {androids} by Android alone:\n{leaked}{holders}"
    );
}

/// Opens a second window when asked.
struct Opener {
    windows: Option<WindowRequests>,
}

struct Second;

impl Component for Second {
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
        Node::label("second", "The second window")
    }
    fn update(&mut self, _event: Event) {}
}

impl Component for Opener {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { windows: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("open", "Open")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let (Event::Click { .. }, Some(windows)) = (event, &self.windows) {
            windows.open(Second, Window::new("Second", Size::new(300, 200)), None);
        }
    }
}

// L6-F42: a closed window leaves nothing behind.
pub(super) fn a_second_window_is_an_activity_until_it_closes(instrumentation: &Instrumentation) {
    /// The windows other than the primary one: how many, and how many shown.
    fn others() -> (usize, usize) {
        super::harness::with_kept(|harness| {
            harness.with_registry(|registry| {
                let others = registry.windows.iter().filter(|(id, _)| **id != WindowId::PRIMARY);
                others.fold((0, 0), |(all, shown), (_, runtime)| {
                    (all + 1, shown + usize::from(runtime.renderer.is_some()))
                })
            })
        })
    }
    on_main(|| {
        super::harness::keep(Harness::launch(Application::new(
            Opener::new(()),
            Window::new("Opener", Size::new(360, 400)),
        )));
        super::harness::with_kept(|harness| harness.click("open"));
    });
    let soon = std::time::Duration::from_secs(10);
    instrumentation.wait_for("the second window's activity", soon, || others() == (1, 1));
    on_main(|| {
        super::harness::with_kept(|harness| {
            harness.with_registry(|registry| {
                let ids = registry.with_application(|application| application.window_ids());
                let second = ids.into_iter().find(|id| *id != WindowId::PRIMARY);
                registry
                    .close_requested(second.expect("the second window"))
                    .expect("asked to close");
            });
        });
    });
    instrumentation.wait_for("the window to go", soon, || others() == (0, 0));
    instrumentation.bring_to_front();
}

/// Has [`Opener`] open its second window, and waits for that.
fn open_second(instrumentation: &Instrumentation) {
    on_main(|| {
        super::harness::keep(Harness::launch(Application::new(
            Opener::new(()),
            Window::new("Opener", Size::new(360, 400)),
        )));
        super::harness::with_kept(|harness| harness.click("open"));
    });
    let soon = std::time::Duration::from_secs(10);
    instrumentation.wait_for("the second window", soon, || shown() == [true, true]);
}

/// Of each window, the primary one first, whether its views are there.
fn shown() -> Vec<bool> {
    each_window(|runtime| runtime.renderer.is_some())
}

fn each_window<R>(read: impl Fn(&crate::registry::WindowRuntime) -> R) -> Vec<R> {
    super::harness::with_kept(|harness| {
        harness.with_registry(|registry| {
            let mut windows: Vec<_> = registry.windows.iter().collect();
            windows.sort_unstable_by_key(|(id, _)| **id);
            windows.into_iter().map(|(_, runtime)| read(runtime)).collect()
        })
    })
}

/// Closes the windows [`Opener`] opened, and brings the first one back.
fn close_second(instrumentation: &Instrumentation) {
    on_main(|| {
        super::harness::with_kept(|harness| {
            harness.with_registry(|registry| {
                let all: Vec<WindowId> = registry.windows.keys().copied().collect();
                for opened in all.into_iter().filter(|id| *id != WindowId::PRIMARY) {
                    registry.close_requested(opened).expect("asked to close");
                }
            });
        });
    });
    let soon = std::time::Duration::from_secs(10);
    instrumentation.wait_for("the window to go", soon, || shown() == [true]);
    instrumentation.bring_to_front();
}

// Android starts no activity for an application nobody sees, and does not
// say so. The window was taken to be on its way for ever.
pub(super) fn a_window_asked_for_out_of_sight_opens_on_return(instrumentation: &Instrumentation) {
    /// The suite's process may start activities at any time: they are
    /// refused in its activity instead.
    fn refuse(refusing: bool) {
        let activity = super::harness::test_activity();
        let signature = "(Landroid/app/Activity;Z)V";
        java(Class::Probe, "refuse", signature, &[Arg::Obj(&activity), Arg::Bool(refusing)]);
    }
    let soon = std::time::Duration::from_secs(10);
    on_main(|| {
        super::harness::keep(Harness::launch(Application::new(
            Opener::new(()),
            Window::new("Opener", Size::new(360, 400)),
        )));
    });
    instrumentation.shell("input keyevent KEYCODE_HOME");
    instrumentation
        .wait_for("the window to leave", soon, || each_window(|runtime| runtime.hidden) == [true]);
    on_main(|| {
        refuse(true);
        super::harness::with_kept(|harness| harness.click("open"));
    });
    assert_eq!(on_main(shown), [true, false], "it is on its way");
    on_main(|| refuse(false));
    instrumentation.bring_to_front();
    let came = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        instrumentation.wait_for("the second window", soon, || shown() == [true, true]);
    }));
    close_second(instrumentation);
    assert!(came.is_ok(), "it never came");
}

// Review of the row above: the first window's activity was the only one asked,
// and a window that nobody was asked for was taken to be on its way for ever.
pub(super) fn a_window_opens_from_whichever_window_is_there(instrumentation: &Instrumentation) {
    open_second(instrumentation);
    let soon = std::time::Duration::from_secs(10);
    // Android has taken the first window's activity, and then every one.
    for (all, windows) in [(false, 3), (true, 4)] {
        on_main(move || {
            super::harness::with_kept(|harness| {
                let taken = harness.with_registry(|registry| {
                    let gone = registry.windows.iter_mut();
                    let gone = gone.filter(|(id, _)| all || **id == WindowId::PRIMARY);
                    gone.map(|(id, runtime)| (*id, runtime.activity.take())).collect::<Vec<_>>()
                });
                harness.click("open");
                harness.with_registry(|registry| {
                    for (id, activity) in taken {
                        registry.windows.get_mut(&id).expect("the window").activity = activity;
                    }
                    if all {
                        // What the next activity in front does.
                        registry.open_the_refused().expect("asked for again");
                    }
                });
            });
        });
        let came = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            instrumentation.wait_for("the window", soon, move || shown() == vec![true; windows]);
        }));
        if came.is_err() {
            close_second(instrumentation);
            panic!("it never came, with every activity gone: {all}");
        }
    }
    close_second(instrumentation);
}

// Whichever window came first gave all of them its display's density.
pub(super) fn a_window_has_the_density_of_its_own_display(instrumentation: &Instrumentation) {
    /// The dots per inch of each window, with the first one's display
    /// `times` as dense as it is.
    fn densities(times: f32) -> Vec<i64> {
        on_main(move || {
            java(
                Class::Probe,
                "onDisplay",
                "(Landroid/app/Activity;F)V",
                &[Arg::Obj(&super::harness::test_activity()), Arg::Float(times)],
            );
            super::harness::with_kept(|harness| {
                harness.with_registry(|registry| {
                    registry.refresh_host_traits().expect("the traits");
                });
            });
            each_window(|runtime| {
                #[expect(clippy::cast_possible_truncation, reason = "a density is small")]
                let dots = (runtime.density * 160.0).round() as i64;
                dots
            })
        })
    }
    open_second(instrumentation);
    let before = densities(1.0);
    let moved = densities(2.0);
    let back = densities(1.0);
    close_second(instrumentation);
    assert_eq!(before[0], before[1], "both are on one display");
    assert_eq!(moved, [2 * before[0], before[1]], "the first one's display is twice as dense");
    assert_eq!(back, before);
}

/// Keeps its window whenever that is asked to close, and asks again itself.
struct Stays {
    windows: Option<WindowRequests>,
    asked: u32,
}

impl Component for Stays {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { windows: None, asked: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::button("quit", "Quit"), Node::label("asked", format!("{}", self.asked))],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let Some(windows) = &self.windows else { return };
        match event {
            Event::Click { .. } => windows.quit(),
            Event::WindowCloseRequested { window } => {
                self.asked += 1;
                windows.keep_open(window);
                // An end, for a build that never leaves the loop.
                if self.asked < 1_000 {
                    windows.quit();
                }
            }
            _ => {}
        }
    }
}

// L6-F38: a window its component keeps is not closed; and one that asks
// again each time leaves the looper its other turns.
pub(super) fn a_refused_close_keeps_the_window_and_the_looper_running(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Stays::new(()),
            Window::new("Stays", Size::new(320, 240)),
        ));
        harness.click("quit");
        let asked = harness.text("asked").and_then(|asked| asked.parse::<u32>().ok());
        let asked = asked.expect("a number");
        assert!(asked > 0, "the component was asked");
        assert!(asked < 1_000, "asked {asked} times in one turn");
        assert!(!harness.ended().0, "and the window stayed");
    });
}

// An activity outlives its application, and its last callbacks come when
// another one runs: window ids begin again in each.
pub(super) fn an_activity_let_go_reaches_no_other_application(_: &Instrumentation) {
    use crate::protocol::{LC_DESTROY, LC_DESTROY_FINISHING, LC_STOP};
    let activity = |harness: &Harness| {
        harness.with_registry(|registry| registry.windows[&WindowId::PRIMARY].activity_id)
    };
    on_main(move || {
        let harness = launch();
        let old = activity(&harness);
        drop(harness);
        let harness = launch();
        for step in [LC_STOP, LC_DESTROY, LC_DESTROY_FINISHING] {
            crate::backend::lifecycle(old, step, 0);
        }
        harness.pump();
        assert!(!harness.ended().0, "another application ended");
        assert!(harness.view("go").is_some(), "or lost its views");
        harness.with_registry(|registry| {
            assert!(!registry.windows[&WindowId::PRIMARY].backgrounded, "or heard it is unseen");
        });
    });
}

pub(super) fn a_panicking_handler_ends_the_application_not_the_process(_: &Instrumentation) {
    on_main(|| {
        let harness = launch();
        harness.click("boom");
        harness.pump();
        let (ended, error) = harness.ended();
        assert!(ended, "the default policy ends the application");
        let error = error.unwrap_or_default();
        assert!(error.contains("a deliberate panic"), "with the panic's message: {error}");
        // The process — and the JVM — are still here: this test returns.
    });
}

/// What [`Draft`] heard of the application's end.
static ENDED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// A persisted number, whose component fails at a button, and at the end too
/// if it is told to.
struct Draft {
    fails_at_the_end: bool,
    number: Option<rustnative_core::Persisted<u32>>,
}

impl Draft {
    fn add(&self, more: u32) {
        self.number.as_ref().expect("rendered").update(|number| *number += more);
    }
}

impl Component for Draft {
    type Props = bool;
    type Message = ();
    fn new(fails_at_the_end: bool) -> Self {
        Self { fails_at_the_end, number: None }
    }
    fn props(&self) -> &bool {
        &self.fails_at_the_end
    }
    fn set_props(&mut self, fails: bool) {
        self.fails_at_the_end = fails;
    }
    fn view(&self) -> Node {
        Node::label("number", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let number = context.persisted("number", 0_u32);
        let shown = number.get();
        self.number = Some(number);
        Node::column(
            "root",
            [
                Node::label("number", shown.to_string()),
                Node::button("add", "Add"),
                Node::button("boom", "Boom"),
                Node::button("callback", "Callback"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("add") => self.add(1),
            // What Java calls while this work runs, and fails at.
            Event::Click { target } if target == NodeId::from_key("callback") => {
                crate::jni_host::guard::<()>("nativeViewEvent", || {
                    panic!("a deliberate panic in a callback")
                });
            }
            Event::Click { .. } => panic!("a deliberate panic in a handler"),
            Event::Lifecycle(step) => {
                ENDED.lock().unwrap().push(format!("{step:?}"));
                // As a component that keeps a draft until the end.
                self.add(10);
                assert!(!self.fails_at_the_end, "a deliberate panic at the end");
            }
            _ => {}
        }
    }
}

// A run that failed told nobody that it ended and saved nothing, so what was
// changed since the last timed save was lost; Windows and GTK do both.
// After a panic in a callback that Java made while work ran, its activities
// stayed open besides, with a dead application in them.
pub(super) fn a_run_that_fails_is_told_so_and_saves(_: &Instrumentation) {
    use rustnative_core::{PanicPolicy, Services};
    let finishes = || {
        let activity = super::harness::test_activity();
        call(&activity, "finishes", "()I", &[]).expect("the suite's activity").int()
    };
    let run = |policy: PanicPolicy, fails: bool, button: &'static str| {
        on_main(move || {
            let directory = crate::services::cache_dir().expect("a directory").join("failed-run");
            // Not there the first time.
            drop(std::fs::remove_dir_all(&directory));
            let launch = |fails| {
                let store = crate::FileStateStore::in_directory(&directory).expect("a store");
                let mut application = Application::with_services(
                    Draft::new(fails),
                    Window::new("Draft", Size::new(200, 200)),
                    Services::default().with_state_store(std::sync::Arc::new(store)),
                );
                application.set_panic_policy(policy);
                Harness::launch(application)
            };
            ENDED.lock().unwrap().clear();
            let harness = launch(fails);
            harness.click("add");
            let before = finishes();
            harness.click(button);
            harness.pump();
            let (ended, error) = harness.ended();
            assert!(ended && error.is_some_and(|error| error.contains("a deliberate panic in a")));
            // Its activity's own end, which comes after.
            let activity = harness.with_registry(|all| all.windows[&WindowId::PRIMARY].activity_id);
            crate::backend::lifecycle(activity, crate::protocol::LC_DESTROY_FINISHING, 0);
            harness.pump();
            let heard = std::mem::take(&mut *ENDED.lock().unwrap());
            let asked = finishes() - before;
            drop(harness);
            (heard, launch(false).text("number"), asked)
        })
    };
    let told = (vec!["Terminating".to_owned()], Some("11".to_owned()), 1);
    assert_eq!(run(PanicPolicy::Terminate, false, "boom"), told);
    // The first window cannot be closed for it, so the application ends.
    assert_eq!(run(PanicPolicy::CloseWindow, false, "boom"), told);
    let fails_at_the_end = run(PanicPolicy::Terminate, true, "boom");
    assert_eq!(fails_at_the_end, told, "what fails at the end is saved as well");
    for fails in [false, true] {
        assert_eq!(run(PanicPolicy::Terminate, fails, "callback"), told, "in a callback");
    }
}

// L3-F6. Capture stays on for the rest of the process, and keeps the tree of
// each render for its reports, so this test is the suite's last.
pub(super) fn a_panic_in_a_callback_leaves_one_bounded_report(_: &Instrumentation) {
    use rustnative_core::PanicPolicy;
    crate::crash::install("1.0.0").expect("the application has a files directory");
    let directory = crate::services::files_dir().expect("a files directory").join("crashes");
    // Earlier runs left theirs: only what is new counts.
    let ids = || -> std::collections::HashSet<String> {
        crate::crash::reports(&directory).into_iter().map(|report| report.id).collect()
    };
    let new_since = |before: &std::collections::HashSet<String>| {
        let mut reports = crate::crash::reports(&directory);
        reports.retain(|report| !before.contains(&report.id));
        reports
    };
    let launch_under = |policy| {
        on_main(move || {
            let mut application = application();
            application.set_panic_policy(policy);
            super::harness::keep(Harness::launch(application));
        });
    };
    let click = || {
        on_main(|| {
            super::harness::with_kept(|harness| {
                harness.click("boom");
                harness.pump();
                harness.ended()
            })
        })
    };

    let before = ids();
    launch_under(PanicPolicy::ReportAndContinue);
    // In the looper's own callback, with nothing of the suite around it.
    crate::looper::post(|| panic!("a callback panicked on purpose"));
    // And in a component's handler, twice.
    for _ in 0..2 {
        assert!(!click().0, "the policy keeps the application running");
    }
    let reports = new_since(&before);
    assert_eq!(reports.len(), 1, "three panics within the interval, one report: {reports:#?}");
    assert!(reports[0].contained, "the policy contained it: {:#?}", reports[0]);
    let message = &reports[0].message;
    assert!(
        message.contains("panicked in looper task: a callback panicked on purpose"),
        "the report names the callback: {message}"
    );

    let before = ids();
    launch_under(PanicPolicy::Terminate);
    assert!(click().0, "the policy ends the application");
    let reports = new_since(&before);
    assert_eq!(reports.len(), 1, "{reports:#?}");
    assert!(!reports[0].contained, "a crash is no diagnostic: {:#?}", reports[0]);
    let message = &reports[0].message;
    assert!(message.contains("a deliberate panic in a handler"), "what happened: {message}");
    assert!(reports[0].dump.is_none(), "Android writes no dump: {:#?}", reports[0]);

    // One that panics at its end too has crashed once. What came second is a
    // contained panic, of which one was reported within the interval already.
    let before = ids();
    let (ended, error) = on_main(|| {
        let mut application =
            Application::new(Draft::new(true), Window::new("Draft", Size::new(200, 200)));
        application.set_panic_policy(PanicPolicy::Terminate);
        let harness = Harness::launch(application);
        harness.click("boom");
        harness.ended()
    });
    assert!(ended && error.is_some_and(|error| error.contains("in a handler")));
    let reports = new_since(&before);
    assert_eq!(reports.len(), 1, "{reports:#?}");
    assert!(!reports[0].contained && reports[0].message.contains("in a handler"), "{reports:#?}");
}

pub(super) fn the_inspector_reads_the_realized_views_over_its_socket(_: &Instrumentation) {
    use rustnative_core::inspect::{Reply, Request, send_request};
    let endpoint = on_main(|| {
        let mut application = Application::new(Panel, Window::new("Inspect", Size::new(320, 240)));
        let endpoint = application.enable_inspection(None).expect("the server starts");
        super::harness::keep(Harness::launch(application));
        endpoint
    });
    // Answered on the main thread when the server wakes the looper, as a
    // request from `rustnative inspect` is.
    let reply = send_request(&endpoint, &Request::Realized { window: None }).expect("an answer");
    let Reply::Ok(value) = reply else { panic!("an answer, not {reply:?}") };
    let objects = value.as_array().cloned().unwrap_or_default();
    let go = objects.iter().find(|object| object["key"] == "go").expect("the button is listed");
    assert_eq!(go["host_type"], "android.widget.Button");
    assert!(go["handle"].as_str().is_some_and(|handle| handle.starts_with("0x")));
    let hello = send_request(&endpoint, &Request::Hello).expect("an answer");
    let Reply::Ok(hello) = hello else { panic!("hello") };
    assert_eq!(hello["backend"], "android-views");
    on_main(super::harness::stop_running);
}

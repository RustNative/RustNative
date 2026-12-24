//! Responsiveness on the native backend (`PLAN.md` Milestone 54): a hidden
//! screen's periodic task stops and resumes when shown, and an idle window
//! with nothing to do receives no wakes at all.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use rustnative_core::{
    Application, Component, ComponentContext, Event, Node, NodeId, Size, SuspendRule, TaskScope,
    Window, WindowId,
};
use windows_sys::Win32::Graphics::Gdi::{GetUpdateRect, InvalidateRect};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_PAINT, WM_TIMER};

use super::harness::NativeHarness;

static TICKS: AtomicU32 = AtomicU32::new(0);

struct Ticker {
    scope: Option<TaskScope>,
}

impl Ticker {
    fn arm(&self) {
        if let Some(scope) = &self.scope {
            let scheduler = scope.scheduler().clone();
            scope.spawn_with(SuspendRule::Defer, async move {
                scheduler.sleep(Duration::from_millis(100)).await;
            });
        }
    }
}

impl Component for Ticker {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { scope: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("ticker", "ticking")
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        TICKS.fetch_add(1, Ordering::SeqCst);
        self.arm();
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.scope.is_none() {
            self.scope = Some(context.task_scope());
            self.arm();
        }
        self.view()
    }
}

struct Screens {
    hidden: bool,
}

impl Component for Screens {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { hidden: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("screens", [])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("toggle")) {
            self.hidden = !self.hidden;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let ticker = context.child::<Ticker>("ticker").hidden(self.hidden);
        Node::column("screens", [Node::button("toggle", "Toggle"), ticker])
    }
}

/// Pumps for `duration` of real time, returning every message handled.
fn pump_for(harness: &mut NativeHarness, duration: Duration) -> Vec<u32> {
    let deadline = Instant::now() + duration;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        seen.extend(harness.pump_counting());
        std::thread::sleep(Duration::from_millis(5));
    }
    seen
}

#[test]
fn a_hidden_screen_stops_its_periodic_work_and_an_idle_window_is_not_woken() {
    let mut application =
        Application::new(Screens::new(()), Window::new("responsive", Size::new(300, 200)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    pump_for(&mut harness, Duration::from_millis(600));
    let shown = TICKS.load(Ordering::SeqCst);
    assert!(shown >= 3, "ticking while shown: {shown}");

    harness.click(WindowId::PRIMARY, "toggle");
    // The tick in flight, and the system's own trailing work: a themed
    // (comctl32 6) button paints through uxtheme's buffered-paint cache,
    // which uxtheme frees about a second after its last use with a one-shot
    // thread timer. That timer follows the last paint, not idleness, and
    // never repeats, so it is let pass before idleness is measured.
    pump_for(&mut harness, Duration::from_millis(1500));
    let at_hide = TICKS.load(Ordering::SeqCst);
    // Idle: the only periodic work is suspended, so nothing wakes the
    // window — no timer, no scheduler wake, nothing — for two seconds.
    let idle = pump_for(&mut harness, Duration::from_secs(2));
    assert_eq!(TICKS.load(Ordering::SeqCst), at_hide, "no ticks while hidden");
    assert!(!idle.contains(&WM_TIMER), "no timer wakes while idle: {idle:?}");
    assert!(idle.is_empty(), "no wakes of any kind while idle: {idle:?}");

    harness.click(WindowId::PRIMARY, "toggle");
    pump_for(&mut harness, Duration::from_millis(600));
    assert!(TICKS.load(Ordering::SeqCst) >= at_hide + 3, "ticking again once shown");
}

static SPINS: AtomicU32 = AtomicU32::new(0);
static POKES: AtomicU32 = AtomicU32::new(0);

/// Spawns, once, a local task that wakes itself on every poll and never
/// finishes: `yield_now` forever.
struct Spinner {
    spun: bool,
}

impl Component for Spinner {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { spun: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("spinner", [Node::label("state", "spinning"), Node::button("poke", "Poke")])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("poke")) {
            POKES.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !self.spun {
            self.spun = true;
            context.task_scope().spawn_local(std::future::poll_fn(|cx| {
                SPINS.fetch_add(1, Ordering::SeqCst);
                cx.waker().wake_by_ref();
                std::task::Poll::<()>::Pending
            }));
        }
        self.view()
    }
}

/// L3-F22, L3-RP2: a task that wakes itself forever is polled once a pump,
/// and the next pump waits behind paint and input rather than being posted
/// ahead of them, so the window keeps painting while the task runs.
#[test]
fn a_task_that_wakes_itself_forever_leaves_the_window_painting() {
    let mut application =
        Application::new(Spinner::new(()), Window::new("spinning", Size::new(300, 200)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    pump_for(&mut harness, Duration::from_millis(200));
    let hwnd = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.window);
    let before = SPINS.load(Ordering::SeqCst);
    // SAFETY: `hwnd` is the harness's live top-level window.
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    let seen = pump_for(&mut harness, Duration::from_millis(400));
    let spins = SPINS.load(Ordering::SeqCst) - before;
    assert!(spins >= 3, "the task keeps running: {spins} polls");
    assert!(seen.contains(&WM_PAINT), "the window painted while it ran");
    // SAFETY: as above; a null rectangle asks only whether one exists.
    let unpainted = unsafe { GetUpdateRect(hwnd, std::ptr::null_mut(), 0) } != 0;
    assert!(!unpainted, "nothing is left unpainted");
    // Input reaches the window while the task runs, and the task goes on.
    let pokes = POKES.load(Ordering::SeqCst);
    harness.click(WindowId::PRIMARY, "poke");
    assert_eq!(POKES.load(Ordering::SeqCst), pokes + 1, "the click was handled");
    let after_click = SPINS.load(Ordering::SeqCst);
    pump_for(&mut harness, Duration::from_millis(100));
    assert!(SPINS.load(Ordering::SeqCst) > after_click, "the task kept running after the click");
}

/// R2: outside wakes while a task spins do not add continuations beside
/// the one already queued. Each wake's pump leaves the task ready, and the
/// window still has exactly one resume outstanding: a posted
/// `SCHEDULE_RESUME` or the tasks timer, never one per wake.
#[test]
fn wakes_while_a_task_spins_leave_one_resume_queued() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        KillTimer, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
    };
    let mut application =
        Application::new(Spinner::new(()), Window::new("spinning", Size::new(300, 200)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    pump_for(&mut harness, Duration::from_millis(100));
    let hwnd = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.window);
    for _ in 0..100 {
        // SAFETY: `hwnd` is the harness's live top-level window; a wake.
        let posted = unsafe { PostMessageW(hwnd, super::WM_FRAMEWORK_SCHEDULE, 0, 0) } != 0;
        assert!(posted, "the wake was queued");
    }
    // Handle everything but the resumes, which are counted and left unrun,
    // as if still waiting in the queue. A timer's resume arrives a tick
    // after the queue empties, so an empty queue is waited on for up to a
    // second before the count is taken (S9).
    let mut resumes = 0;
    let mut quiet_ms = 0;
    let mut message = MSG::default();
    for _ in 0..10_000 {
        // SAFETY: as in `NativeHarness::try_pump`.
        let available =
            unsafe { PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0;
        if !available {
            if resumes == 0 && quiet_ms < 1_000 {
                quiet_ms += 1;
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            assert_eq!(resumes, 1, "{resumes} continuations were queued; exactly one");
            let outstanding = harness.with_runtime(WindowId::PRIMARY, |runtime| {
                runtime.with_application(|application| {
                    application
                        .scheduler_for(WindowId::PRIMARY)
                        .is_some_and(rustnative_core::Scheduler::resume_outstanding)
                })
            });
            assert!(outstanding, "and the scheduler holds it as outstanding");
            return;
        }
        let posted_resume = message.message == super::WM_FRAMEWORK_SCHEDULE
            && message.wParam == super::SCHEDULE_RESUME;
        let timer_resume =
            message.message == WM_TIMER && message.wParam == super::runtime::TASKS_TIMER_ID;
        if timer_resume {
            // SAFETY: the window's own timer; killed so it is seen once.
            unsafe { KillTimer(hwnd, super::runtime::TASKS_TIMER_ID) };
        }
        if posted_resume || timer_resume {
            resumes += 1;
            continue;
        }
        let _step = super::message_loop::handle_message(&message).expect("a handled message");
    }
    panic!("the queue did not drain: {resumes} continuations so far");
}

/// Sends itself a deferrable message from every one it receives: deferred
/// work that never ends.
struct Restless {
    callback: Option<rustnative_core::Callback<()>>,
}

impl Component for Restless {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { callback: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("restless", "restless")
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        if let Some(callback) = &self.callback {
            callback.send_with(rustnative_core::Priority::Deferrable, ());
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.callback.is_none() {
            let callback = context.callback();
            callback.send_with(rustnative_core::Priority::Deferrable, ());
            self.callback = Some(callback);
        }
        self.view()
    }
}

/// R6: deferred work that never ends still fails the harness loudly; the
/// rule that takes a busy task's resumes as drained applies only while no
/// deferred work waits.
#[test]
#[should_panic(expected = "did not drain")]
fn endless_deferred_work_still_fails_to_drain() {
    let mut application =
        Application::new(Restless::new(()), Window::new("restless", Size::new(200, 100)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.pump();
}

static DEFERRED_DELIVERED: AtomicU32 = AtomicU32::new(0);

/// Sends itself one deferrable message per click on "defer".
struct Deferring {
    callback: Option<rustnative_core::Callback<()>>,
}

impl Component for Deferring {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { callback: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("defer", "Defer")
    }
    fn update(&mut self, event: Event) {
        let clicked =
            matches!(event, Event::Click { target } if target == NodeId::from_key("defer"));
        if let Some(callback) = self.callback.as_ref().filter(|_| clicked) {
            callback.send_with(rustnative_core::Priority::Deferrable, ());
        }
    }
    fn message(&mut self, (): ()) {
        DEFERRED_DELIVERED.fetch_add(1, Ordering::SeqCst);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.callback.is_none() {
            self.callback = Some(context.callback());
        }
        self.view()
    }
}

/// S3: deferred work queued while paint waits is resumed by the tasks
/// timer, which arrives a tick after the queue empties; the harness waits
/// for it instead of taking the empty queue for drained.
#[test]
fn deferred_work_resumed_by_the_tasks_timer_is_waited_for() {
    DEFERRED_DELIVERED.store(0, Ordering::SeqCst);
    let mut application =
        Application::new(Deferring::new(()), Window::new("deferring", Size::new(200, 100)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let hwnd = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.window);
    // Paint waits when the click asks for its resume: the timer, not a post.
    // SAFETY: `hwnd` is the harness's live top-level window.
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    harness.click(WindowId::PRIMARY, "defer");
    assert_eq!(DEFERRED_DELIVERED.load(Ordering::SeqCst), 1, "the deferred message was delivered");
}

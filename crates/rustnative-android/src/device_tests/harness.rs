//! The device suite's harness: an application realized in the test
//! activity, driven the way the GTK harness drives one on Linux.
//!
//! A test's body runs on the main thread ([`on_main`]); input injected
//! through the instrumentation (`Instrumentation.sendPointerSync`) runs on
//! the instrumentation thread, which is where the suite itself runs.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use rustnative_core::{Application, NodeId, WindowId};

use crate::backend::Backend;
use crate::jni_host::{Arg, Class, JavaRef, Ret, call, call_static};
use crate::on_screen;
use crate::registry::WindowRegistry;

thread_local! {
    /// The test activity and its root, once it exists (main thread).
    static ACTIVITY: RefCell<Option<(JavaRef, JavaRef)>> = const { RefCell::new(None) };
    /// A harness a test keeps across several trips to the main thread
    /// (main thread).
    static KEPT: RefCell<Option<Harness>> = const { RefCell::new(None) };
    /// The harness running now, if any (main thread).
    static RUNNING: RefCell<Option<std::rc::Rc<Backend>>> = const { RefCell::new(None) };
}

/// The test activity (main thread).
pub(crate) fn test_activity() -> JavaRef {
    ACTIVITY
        .with(|slot| slot.borrow().as_ref().map(|(activity, _)| activity.clone()))
        .expect("the test activity exists")
}

/// The test activity was created, with an `intent` to tell. The system makes
/// it anew when its theme's colours change (night, their contrast), which no
/// manifest can take in place; a running harness then goes on in the new one,
/// as an application does (`entry::activity_created`).
pub(crate) fn activity_ready(activity: JavaRef, root: JavaRef, intent: Option<JavaRef>) {
    ACTIVITY.with(|slot| *slot.borrow_mut() = Some((activity.clone(), root.clone())));
    if RUNNING.with(|running| running.borrow().is_none()) {
        return;
    }
    crate::backend::post(crate::backend::Work::Call(Box::new(move |registry| {
        let intent = intent.as_ref();
        if let Err(error) = registry.attach_activity(WindowId::PRIMARY, activity, root, intent) {
            rustnative_core::log::error(&format!(
                "attaching the suite's new activity failed: {error}"
            ));
        }
    })));
}

/// Keeps `harness` for later trips to the main thread ([`with_kept`]), so a
/// test can let the main looper run (a configuration change, an activity
/// result) between steps.
pub(crate) fn keep(harness: Harness) {
    KEPT.with(|kept| *kept.borrow_mut() = Some(harness));
}

/// Runs `f` with the kept harness (main thread).
///
/// # Panics
///
/// When no harness is kept.
pub(crate) fn with_kept<R>(f: impl FnOnce(&Harness) -> R) -> R {
    KEPT.with(|kept| f(kept.borrow().as_ref().expect("a harness is kept")))
}

/// Stops whatever harness a test left running (main thread).
pub(crate) fn stop_running() {
    drop(KEPT.with(|kept| kept.borrow_mut().take()));
    if let Some(previous) = RUNNING.with(|running| running.borrow_mut().take()) {
        previous.stop();
    }
}

/// Why a test did not run ([`skip`]).
pub(crate) struct Skipped(pub(crate) String);

/// Ends the test here (instrumentation thread): what it checks cannot come
/// about on this device. The run names it and says `why`; a test that only
/// returned would count as one that passed.
pub(crate) fn skip(why: &str) -> ! {
    // Not a panic: nobody has to hear of one.
    std::panic::resume_unwind(Box::new(Skipped(why.to_owned())))
}

/// Runs `task` on the main thread and returns what it returned.
pub(crate) fn on_main<R: Send + 'static>(task: impl FnOnce() -> R + Send + 'static) -> R {
    crate::looper::on_main(task)
}

/// An application realized in the test activity, for one test.
pub(crate) struct Harness {
    backend: std::rc::Rc<Backend>,
}

impl Harness {
    /// Realizes `application` in the test activity (main thread).
    ///
    /// # Panics
    ///
    /// When there is no test activity, or attaching fails.
    pub(crate) fn launch(application: Application) -> Self {
        if let Some(previous) = RUNNING.with(|running| running.borrow_mut().take()) {
            previous.stop();
        }
        let (activity, root) =
            ACTIVITY.with(|slot| slot.borrow().clone()).expect("the test activity exists");
        let backend = Backend::start(application);
        let attached = backend.guarded(WindowId::PRIMARY, |registry| {
            registry.attach_activity(WindowId::PRIMARY, activity, root, None)?;
            Ok((registry.flow(), ()))
        });
        if let Some(error) = backend.take_error() {
            panic!("attaching the application failed: {error}");
        }
        assert!(attached.is_some(), "attaching the application failed");
        RUNNING.with(|running| *running.borrow_mut() = Some(std::rc::Rc::clone(&backend)));
        let harness = Self { backend };
        harness.settle();
        harness
    }

    /// Runs whatever is queued: the backend's work, and the looper's
    /// cross-thread tasks (a woken scheduler).
    pub(crate) fn pump(&self) {
        // Rounds, as the looper's turns: what one queues runs in the next.
        for _ in 0..4 {
            crate::looper::run_pending();
            self.backend.drain();
        }
    }

    /// Lays the views out now, so their geometry can be read.
    pub(crate) fn settle(&self) {
        self.pump();
        if let Some(root) = self.root() {
            crate::jni_host::best_effort(
                Class::Views,
                "layoutNow",
                "(Landroid/view/View;)V",
                &[Arg::Obj(&root)],
            );
        }
    }

    /// Pumps until `done` holds or `timeout` passes.
    ///
    /// # Panics
    ///
    /// When `timeout` passes first.
    pub(crate) fn pump_until(
        &self,
        what: &str,
        timeout: Duration,
        mut done: impl FnMut(&Self) -> bool,
    ) {
        let until = Instant::now() + timeout;
        loop {
            self.pump();
            if done(self) {
                return;
            }
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Whether the application has ended, and the failure that ended it.
    pub(crate) fn ended(&self) -> (bool, Option<String>) {
        (self.backend.is_finished(), self.backend.take_error().map(|error| error.to_string()))
    }

    /// Runs `f` against the backend's state.
    pub(crate) fn with_registry<R>(&self, f: impl FnOnce(&mut WindowRegistry) -> R) -> R {
        self.backend.enter(f)
    }

    /// Runs `f` against the application.
    pub(crate) fn with_application<R>(&self, f: impl FnOnce(&mut Application) -> R) -> R {
        self.with_registry(|registry| registry.with_application(f))
    }

    /// The window's root layout.
    pub(crate) fn root(&self) -> Option<JavaRef> {
        self.with_registry(|registry| {
            registry.windows.get(&WindowId::PRIMARY).and_then(|runtime| runtime.root.clone())
        })
    }

    /// The view realizing the node keyed `key`.
    pub(crate) fn view(&self, key: &str) -> Option<JavaRef> {
        let id = self.node(key)?;
        self.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .and_then(|runtime| runtime.renderer.as_ref())
                .and_then(|renderer| renderer.view(id).cloned())
        })
    }

    /// The view realizing `key`.
    ///
    /// # Panics
    ///
    /// When nothing realizes it.
    pub(crate) fn expect(&self, key: &str) -> JavaRef {
        self.view(key).unwrap_or_else(|| panic!("no view realizes `{key}`"))
    }

    /// The node keyed `key` in the realized tree (a key is local to its
    /// component; the first match is taken).
    pub(crate) fn node(&self, key: &str) -> Option<NodeId> {
        self.with_registry(|registry| {
            let renderer = registry.windows.get(&WindowId::PRIMARY)?.renderer.as_ref()?;
            renderer
                .snapshot
                .nodes()
                .find(|node| node.id.local_key().as_deref() == Some(key))
                .map(|node| node.id)
        })
    }

    /// Clicks `key`'s view the way a tap does (`View.performClick`).
    pub(crate) fn click(&self, key: &str) {
        let view = self.expect(key);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test asserts on the effect below, not on what the call returns"
        )]
        let _ = call(&view, "performClick", "()Z", &[]);
        self.pump();
    }

    /// The Java class of `key`'s view.
    pub(crate) fn class_of(&self, key: &str) -> String {
        crate::rendering::controls::class_name(&self.expect(key))
    }

    /// `key`'s view's frame in its parent, in pixels.
    pub(crate) fn frame(&self, key: &str) -> [i32; 4] {
        self.settle();
        crate::rendering::controls::frame(&self.expect(key))
    }

    /// `key`'s view's text.
    pub(crate) fn text(&self, key: &str) -> Option<String> {
        crate::rendering::controls::text(&self.expect(key))
    }

    /// The display density.
    pub(crate) fn density(&self) -> f32 {
        self.with_registry(|registry| {
            registry.windows.get(&WindowId::PRIMARY).map_or(1.0, |runtime| runtime.density)
        })
    }

    /// Where the layout engine placed `key` (physical dp), if it did.
    pub(crate) fn placed(&self, key: &str) -> Option<rustnative_core::Rect> {
        let id = self.node(key)?;
        self.with_registry(|registry| {
            registry.windows.get(&WindowId::PRIMARY)?.renderer.as_ref()?.placed.get(&id).copied()
        })
    }

    /// How many views the window realizes.
    pub(crate) fn realized(&self) -> usize {
        self.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .and_then(|runtime| runtime.renderer.as_ref())
                .map_or(0, |renderer| renderer.registry.len())
        })
    }

    /// Created and destroyed host objects so far.
    pub(crate) fn census(&self) -> (u64, u64) {
        self.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .and_then(|runtime| runtime.renderer.as_ref())
                .map_or((0, 0), |renderer| (renderer.registry.created, renderer.registry.destroyed))
        })
    }
}

/// The time in milliseconds since 1970, as `logcat -v epoch` counts it.
fn since_1970() -> u128 {
    std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis()
}

/// Calls a static method of a host-library class (a test's probe).
///
/// # Panics
///
/// When the call fails.
pub(crate) fn java(class: Class, name: &str, signature: &str, args: &[Arg<'_>]) -> Ret {
    call_static(class, name, signature, args).unwrap_or_else(|error| panic!("{name}: {error}"))
}

impl Drop for Harness {
    fn drop(&mut self) {
        // One launched since has stopped this one, and is the one running:
        // stopping again would leave it without a backend.
        let running = RUNNING.with(|running| {
            running.borrow_mut().take_if(|running| std::rc::Rc::ptr_eq(running, &self.backend))
        });
        if let Some(running) = running {
            running.stop();
        }
    }
}

/// The instrumentation, for injecting input (instrumentation thread).
pub(crate) struct Instrumentation(pub(crate) JavaRef);

/// Puts a setting of the device back when it goes, however the test ends
/// (L6-F48): a failed test left the person's phone dark, or its text large.
pub(crate) struct Restore<'a> {
    instrumentation: &'a Instrumentation,
    command: String,
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        if !self.command.is_empty() {
            self.instrumentation.shell(&self.command);
        }
    }
}

/// Puts touch mode back when it goes, so that no later test depends on
/// which ran before it.
pub(crate) struct TouchMode<'a> {
    instrumentation: &'a Instrumentation,
    had: bool,
}

impl Drop for TouchMode<'_> {
    fn drop(&mut self) {
        if !self.instrumentation.put_touch_mode(self.had) {
            rustnative_core::log::error("the touch mode was not put back");
        }
    }
}

/// Lets the keyboard see the test activity's keys again when it goes.
pub(crate) struct PastKeyboard<'a>(&'a Instrumentation);

impl Drop for PastKeyboard<'_> {
    fn drop(&mut self) {
        self.0.pass_keyboard(false);
    }
}

/// Gives the test activity's window the focus again when it goes.
pub(crate) struct WithoutFocus<'a>(&'a Instrumentation);

impl Drop for WithoutFocus<'_> {
    fn drop(&mut self) {
        self.0.window_focus(true);
    }
}

/// An input device that is pulled out when it goes.
pub(crate) struct Plugged<'a>(&'a Instrumentation);

impl Plugged<'_> {
    /// Moves it a little way.
    ///
    /// # Panics
    ///
    /// When it is not there any more.
    pub(crate) fn nudge(&self) {
        call(&self.0.0, "nudge", "()V", &[]).expect("it moves");
    }
}

impl Drop for Plugged<'_> {
    fn drop(&mut self) {
        if call(&self.0.0, "pull", "()V", &[]).is_err() {
            rustnative_core::log::error("the input device was not pulled out");
        }
    }
}

impl Instrumentation {
    /// Takes the focus from the test activity's window until the answer
    /// goes, as a dialog does or the other half of a split screen: what is
    /// touched is still touched.
    ///
    /// # Panics
    ///
    /// When it keeps it.
    pub(crate) fn without_window_focus(&self) -> WithoutFocus<'_> {
        let without = WithoutFocus(self);
        assert!(self.window_focus(false), "the window lets go of the focus");
        without
    }

    fn window_focus(&self, on: bool) -> bool {
        let activity = on_main(test_activity);
        let args = [Arg::Obj(&activity), Arg::Bool(on)];
        call(&self.0, "windowFocus", "(Landroid/app/Activity;Z)Z", &args).is_ok_and(Ret::bool)
    }

    /// Leaves the test activity for the launcher and returns to it.
    ///
    /// # Panics
    ///
    /// When it cannot be asked for.
    pub(crate) fn leave_and_return(&self) {
        let activity = on_main(test_activity);
        call(&self.0, "leaveAndReturn", "(Landroid/app/Activity;)V", &[Arg::Obj(&activity)])
            .expect("left and returned");
    }

    /// Injected keys reach the test activity and not the keyboard until the
    /// answer goes. A phone's keyboard that still held the field of an
    /// earlier test took the key for that field, and showed itself.
    pub(crate) fn past_keyboard(&self) -> PastKeyboard<'_> {
        self.pass_keyboard(true);
        PastKeyboard(self)
    }

    fn pass_keyboard(&self, pass: bool) {
        let activity = on_main(test_activity);
        let args = [Arg::Obj(&activity), Arg::Bool(pass)];
        call(&self.0, "keysPassTheKeyboard", "(Landroid/app/Activity;Z)V", &args)
            .expect("the window's flags");
    }

    /// Puts the test activity in touch mode or out of it until the answer
    /// goes. In touch mode only what a tap can focus takes the focus: a
    /// button does not.
    ///
    /// # Panics
    ///
    /// When its window does not follow.
    pub(crate) fn touch_mode(&self, on: bool) -> TouchMode<'_> {
        let had = on_main(|| {
            java(
                Class::Instrumentation,
                "inTouchMode",
                "(Landroid/app/Activity;)Z",
                &[Arg::Obj(&test_activity())],
            )
            .bool()
        });
        let mode = TouchMode { instrumentation: self, had };
        assert!(self.put_touch_mode(on), "the window's touch mode is not {on}");
        mode
    }

    fn put_touch_mode(&self, on: bool) -> bool {
        let activity = on_main(test_activity);
        let args = [Arg::Obj(&activity), Arg::Bool(on)];
        call(&self.0, "touchMode", "(Landroid/app/Activity;Z)Z", &args).is_ok_and(Ret::bool)
    }

    /// Taps `view` near its lower edge, as a finger does.
    ///
    /// # Panics
    ///
    /// When the tap cannot be sent ([`Self::touch`]).
    #[track_caller]
    pub(crate) fn tap(&self, view: &JavaRef) {
        self.touch(view, false);
    }

    /// Presses and releases Tab with the modifiers `meta`, as a keyboard does.
    ///
    /// # Panics
    ///
    /// When the key cannot be sent.
    pub(crate) fn tab(&self, meta: i32) {
        for action in [0, 1] {
            let event = crate::jni_host::construct(
                "android/view/KeyEvent",
                "(JJIIII)V",
                &[
                    Arg::Long(0),
                    Arg::Long(0),
                    Arg::Int(action),
                    Arg::Int(61),
                    Arg::Int(0),
                    Arg::Int(meta),
                ],
            )
            .expect("a key event");
            call(&self.0, "sendKeySync", "(Landroid/view/KeyEvent;)V", &[Arg::Obj(&event)])
                .expect("a key");
        }
        self.wait_idle();
    }

    /// Drags a finger over `view` and back to where it went down.
    ///
    /// # Panics
    ///
    /// When the drag cannot be sent ([`Self::touch`]).
    #[track_caller]
    pub(crate) fn drag(&self, view: &JavaRef) {
        self.touch(view, true);
    }

    /// Touches `view`. Android refuses a touch that would fall on another
    /// application's window. Then this says which line of a test asked for
    /// it, what the system wrote as it refused, and what is on the screen by
    /// now: that window may have gone since. Of a person's device it names no
    /// other program, and does not read the log ([`crate::on_screen`]).
    #[track_caller]
    fn touch(&self, view: &JavaRef, drag: bool) {
        let args = [Arg::Obj(view), Arg::Bool(drag)];
        // Only the clock is read before the touch: a look at the log would
        // give the window it may fall on the time to go.
        let before = since_1970();
        if let Err(error) = call(&self.0, "tap", "(Landroid/view/View;Z)V", &args) {
            let during = before..=since_1970();
            // The windows first, as they may change.
            let dump = self.shell("dumpsys window -a");
            let ours = super::services::package();
            let device = self.device(&ours);
            let wrote = if let on_screen::Device::Emulator = device {
                let log = self.shell("logcat -d -v epoch -s InputDispatcher");
                on_screen::refusal(&log, &during).map_or_else(
                    || "the system's log has no line for it".to_owned(),
                    |line| format!("the system wrote at the refusal: {line}"),
                )
            } else {
                "the system's log is not read on a person's device".to_owned()
            };
            let windows = on_screen::told(&dump, device);
            let (kind, place) = (if drag { "drag" } else { "tap" }, std::panic::Location::caller());
            panic!("the {kind} at {place}: {error}\n{wrote}\non the screen after it:\n{windows}");
        }
        self.wait_idle();
    }

    /// Sets `key` in the `settings` table `table` until the answer goes.
    /// No shell reads the command ([`Self::shell`]): it is split at spaces,
    /// so a value with `$` or `;` in it arrives as it is. One that is there
    /// already is not written.
    ///
    /// # Panics
    ///
    /// When the device does not say what the setting is: it is not changed.
    pub(crate) fn set(&self, table: &str, key: &str, value: &str) -> Restore<'_> {
        let had = self.shell(&format!("settings get {table} {key}"));
        if had.trim_end_matches(['\r', '\n']) == value {
            return Restore { instrumentation: self, command: String::new() };
        }
        let command = crate::restore::setting(table, key, &had)
            .unwrap_or_else(|| panic!("the device did not say what {table} {key} is"));
        let restore = Restore { instrumentation: self, command };
        self.shell(&format!("settings put {table} {key} {value}"));
        restore
    }

    /// Turns night mode on or off until the answer goes.
    ///
    /// # Panics
    ///
    /// When the device does not say what the mode is: it is not changed.
    pub(crate) fn night(&self, on: bool) -> Restore<'_> {
        let had = self.shell("cmd uimode night");
        let command = crate::restore::night(&had)
            .unwrap_or_else(|| panic!("the device did not say its night mode: {had:?}"));
        let restore = Restore { instrumentation: self, command };
        self.shell(if on { "cmd uimode night yes" } else { "cmd uimode night no" });
        restore
    }

    /// Plugs a mouse of the kernel's own (`uinput`) into the device until the
    /// answer goes.
    ///
    /// # Panics
    ///
    /// When the shell cannot be reached.
    pub(crate) fn mouse(&self) -> Plugged<'_> {
        // EV_KEY and EV_REL; BTN_LEFT, BTN_RIGHT, BTN_MIDDLE; REL_X, REL_Y.
        self.plug("1,2", "272,273,274", "0,1")
    }

    /// Plugs a game controller in, as [`Self::mouse`].
    ///
    /// # Panics
    ///
    /// When the shell cannot be reached.
    pub(crate) fn controller(&self) -> Plugged<'_> {
        // EV_KEY; BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_START.
        self.plug("1", "304,305,307,308,315", "")
    }

    fn plug(&self, events: &str, keys: &str, axes: &str) -> Plugged<'_> {
        let signature = "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V";
        let args = [Arg::Str(events), Arg::Str(keys), Arg::Str(axes)];
        call(&self.0, "plug", signature, &args).expect("an input device");
        Plugged(self)
    }

    /// Runs `command` as the shell user (`UiAutomation.executeShellCommand`)
    /// and returns its output.
    pub(crate) fn shell(&self, command: &str) -> String {
        call(&self.0, "shell", "(Ljava/lang/String;)Ljava/lang/String;", &[Arg::Str(command)])
            .ok()
            .and_then(Ret::string)
            .unwrap_or_default()
    }

    /// Whether this is an emulator. One that does not say so is taken for a
    /// person's device.
    pub(crate) fn is_emulator(&self) -> bool {
        ["ro.kernel.qemu", "ro.boot.qemu"]
            .iter()
            .any(|name| self.shell(&format!("getprop {name}")).trim() == "1")
    }

    /// Whose device it is, for a failure that tells of it. `ours` is the
    /// package of the suite.
    pub(crate) fn device<'a>(&self, ours: &'a str) -> on_screen::Device<'a> {
        if self.is_emulator() {
            on_screen::Device::Emulator
        } else {
            on_screen::Device::Persons { ours }
        }
    }

    /// The API level of the device: 26 is Android 8.0.
    pub(crate) fn api_level(&self) -> u32 {
        self.shell("getprop ro.build.version.sdk").trim().parse().expect("the API level")
    }

    /// Waits until `done` holds on the main thread, letting the main looper
    /// run in between.
    ///
    /// # Panics
    ///
    /// When `timeout` passes first.
    pub(crate) fn wait_for(
        &self,
        what: &str,
        timeout: Duration,
        done: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) {
        assert!(self.comes_true(timeout, done), "timed out waiting for {what}");
    }

    /// Whether `done` holds on the main thread before `timeout` passes, the
    /// main looper running in between.
    pub(crate) fn comes_true(
        &self,
        timeout: Duration,
        done: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) -> bool {
        let until = Instant::now() + timeout;
        loop {
            self.wait_idle();
            let check = done.clone();
            if on_main(move || {
                crate::looper::run_pending();
                check()
            }) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The active window's accessibility tree (`RnInstrumentation.dumpAccessibility`).
    pub(crate) fn dump_accessibility(&self) -> String {
        call(&self.0, "dumpAccessibility", "()Ljava/lang/String;", &[])
            .ok()
            .and_then(Ret::string)
            .unwrap_or_default()
    }

    /// Connects a service, and says whether the application knows of it.
    pub(crate) fn listened_to(&self) -> bool {
        call(&self.0, "listenedTo", "()Z", &[]).is_ok_and(Ret::bool)
    }

    /// Has the announcements a service is sent kept, for [`Self::announced`].
    pub(crate) fn hear_announcements(&self) {
        call(&self.0, "hearAnnouncements", "()V", &[]).expect("listening for announcements");
    }

    /// Their texts, in the order they came.
    pub(crate) fn announced(&self) -> Vec<String> {
        let said = call(&self.0, "announced", "()Ljava/lang/String;", &[]).ok();
        let said = said.and_then(Ret::string).unwrap_or_default();
        said.lines().map(str::to_owned).collect()
    }

    /// Performs accessibility `action` on the node found by `key` (view id
    /// or content description), as a screen reader does.
    pub(crate) fn perform_accessibility_action(&self, key: &str, action: i32, value: f32) -> bool {
        call(
            &self.0,
            "performAccessibilityAction",
            "(Ljava/lang/String;IF)Z",
            &[Arg::Str(key), Arg::Int(action), Arg::Float(value)],
        )
        .is_ok_and(Ret::bool)
    }

    /// Presses the first link in the text of the node `key`, as a screen
    /// reader does. Whether it was told of one.
    pub(crate) fn press_link(&self, key: &str) -> bool {
        call(&self.0, "pressLink", "(Ljava/lang/String;)Z", &[Arg::Str(key)]).is_ok_and(Ret::bool)
    }

    /// Brings the test activity back in front (a screen reader's tutorial
    /// can cover it when the screen reader starts).
    pub(crate) fn bring_to_front(&self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test asserts on the effect below, not on what the call returns"
        )]
        let _ = call(&self.0, "bringToFront", "()V", &[]);
    }

    /// Whether a screen reader is exploring by touch.
    pub(crate) fn touch_exploration(&self) -> bool {
        call(&self.0, "touchExploration", "()Z", &[]).is_ok_and(Ret::bool)
    }

    /// Waits until the main thread is idle.
    pub(crate) fn wait_idle(&self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test asserts on the effect below, not on what the call returns"
        )]
        let _ = call(&self.0, "waitForIdleSync", "()V", &[]);
    }
}

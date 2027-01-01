//! Every environment key this backend feeds, seen to arrive in a component
//! of a real activity after the device changed as a person changes it
//! (task 3.6 step 2): its settings, its application's language, a mouse, the
//! way it is held, a shared screen.

use std::time::Duration;

use rustnative_conformance::host_keys::{Feed, HostKeys};
use rustnative_core::environment::EnvValue;
use rustnative_core::{
    Application, ColorScheme, Contrast, EdgeInsets, EnvKey, Idioms, LayoutDirection, Locale,
    MotionPreference, PointerPrecision, Posture, Rect, Scalar, Size, SizeClasses, Window,
    WindowMode, keys,
};

use super::harness::{Harness, Instrumentation, java, keep, on_main, test_activity};
use crate::jni_host::{Arg, Class, Ret};
use crate::units::to_dp;

/// Android feeds every key but one.
const FEEDS: [(&str, Feed); 15] = [
    (keys::LOCALE.name(), Feed::Host),
    (keys::LAYOUT_DIRECTION.name(), Feed::Host),
    (keys::TEXT_SCALE.name(), Feed::Host),
    (keys::SIZE_CLASS.name(), Feed::Host),
    (keys::COLOR_SCHEME.name(), Feed::Host),
    (keys::REDUCED_MOTION.name(), Feed::Host),
    (keys::CONTRAST.name(), Feed::Host),
    // Neither the emulator nor a phone folds: the suite stands in for the
    // system's folding component (`RnProbe.Folding`), and what listens to it
    // is the backend's own.
    (keys::POSTURE.name(), Feed::Host),
    (keys::SAFE_AREA.name(), Feed::Host),
    (keys::WINDOW_MODE.name(), Feed::Host),
    (keys::WINDOW_WIDTH.name(), Feed::Host),
    (keys::POINTER.name(), Feed::Host),
    (keys::CAPABILITIES.name(), Feed::Host),
    (keys::IDIOMS.name(), Feed::Host),
    (keys::KEY_NAMES.name(), Feed::Nothing("the machine the code runs on, which is its default")),
];

/// The keys, and those whose value has not come: a run names them all.
struct Keys<'a> {
    instrumentation: &'a Instrumentation,
    seen: HostKeys,
    missing: Vec<String>,
}

impl Keys<'_> {
    /// `value` of `key` is to come, now that the device says so.
    fn expect<T: EnvValue>(&mut self, key: &EnvKey<T>, value: &T, after: &str) {
        let (reader, name, wanted) = (self.seen.clone(), key.name(), format!("{value:?}"));
        let expected = wanted.clone();
        if self.instrumentation.comes_true(Duration::from_secs(5), move || {
            reader.last(name).as_deref() == Some(expected.as_str())
        }) {
            // One that never left its old value came back to it for nothing.
            let arrived = std::panic::AssertUnwindSafe(|| self.seen.arrived(key, value));
            if let Err(fault) = std::panic::catch_unwind(arrived) {
                let said = rustnative_core::scheduler::panic_message(fault.as_ref());
                self.missing.push(format!("after {after}: {said}"));
            }
        } else {
            let last = self.seen.last(name);
            let over = if name == keys::SAFE_AREA.name() {
                format!(" (over the window: {})", on_main(covers))
            } else {
                String::new()
            };
            self.missing.push(format!("`{name}` is {last:?} after {after}, not {wanted}{over}"));
            if let (true, why) = on_main(|| super::harness::with_kept(Harness::ended)) {
                panic!("the application ended: {why:?}\n{}", self.missing.join("\n"));
            }
        }
    }
}

/// What the system says of the window, in dp but for the widths.
struct Told {
    area: EdgeInsets,
    /// Its width and height, and its display's width, in pixels.
    pixels: [i32; 3],
    size: (u32, u32),
}

/// Asks the system, and not the backend.
fn told(density: f32, direction: LayoutDirection) -> Told {
    let facts = on_main(|| {
        let activity = test_activity();
        java(Class::Probe, "window", "(Landroid/app/Activity;)[I", &[Arg::Obj(&activity)]).ints()
    });
    let dp = |pixels: i32| to_dp(pixels, density);
    let (left, right) = (dp(facts[0]), dp(facts[2]));
    let (start, end) =
        if direction == LayoutDirection::Rtl { (right, left) } else { (left, right) };
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "a window's size in pixels, small and positive"
    )]
    let whole = |pixels: i32| (pixels as f32 / density).floor() as u32;
    Told {
        area: EdgeInsets::logical(dp(facts[1]), end, dp(facts[3]), start),
        pixels: [facts[4], facts[5], facts[6]],
        size: (whole(facts[4]), whole(facts[5])),
    }
}

/// What the system says covers the window, one by one, in pixels (main thread).
pub(super) fn covers() -> String {
    let activity = [Arg::Obj(&test_activity())];
    java(Class::Probe, "covers", "(Landroid/app/Activity;)Ljava/lang/String;", &activity)
        .string()
        .unwrap_or_default()
}

/// The activity's window is `wide`r than high, or not, and laid out so.
fn turned(instrumentation: &Instrumentation, wide: bool) -> bool {
    instrumentation.comes_true(Duration::from_secs(15), move || {
        super::harness::with_kept(|harness| {
            let [_, _, width, height] =
                harness.root().map_or([0; 4], |root| crate::rendering::controls::frame(&root));
            height > 0 && (width > height) == wide
        })
    })
}

fn capabilities() -> rustnative_core::PlatformCapabilities {
    on_main(crate::capabilities::current)
}

/// The application's own language, until the answer goes.
struct Language;

impl Language {
    fn begin(tag: &'static str) -> Self {
        let language = Self;
        Self::set(tag);
        language
    }

    fn set(tag: &'static str) {
        on_main(move || {
            let signature = "(Landroid/app/Activity;Ljava/lang/String;)V";
            java(Class::Probe, "language", signature, &[Arg::Obj(&test_activity()), Arg::Str(tag)]);
        });
    }
}

impl Drop for Language {
    fn drop(&mut self) {
        Self::set("");
    }
}

/// Has the window forget what the device can do.
fn forget_capabilities() {
    on_main(|| {
        super::harness::with_kept(|harness| {
            harness.with_registry(|registry| {
                let nothing = rustnative_core::PlatformCapabilities::default();
                registry.capabilities = nothing.clone();
                registry.with_application(|application| {
                    application.set_environment(&keys::CAPABILITIES, nothing);
                });
                registry.render(rustnative_core::WindowId::PRIMARY).expect("rendered");
            });
        });
    });
}

/// Whether the suite's activity can be seen (main thread).
fn started() -> bool {
    super::harness::with_kept(|harness| {
        harness.with_registry(|registry| {
            registry
                .windows
                .get(&rustnative_core::WindowId::PRIMARY)
                .is_some_and(|runtime| runtime.started)
        })
    })
}

/// An empty activity until the answer goes, which has the screen or a part of
/// it.
struct Shared;

impl Shared {
    /// It covers the suite's own.
    fn before() -> Self {
        on_main(|| {
            java(Class::Probe, "openBeside", ACTIVITY, &[Arg::Obj(&test_activity())]);
        });
        Self
    }

    /// The two share the screen.
    fn begin(instrumentation: &Instrumentation) -> Self {
        let shared = Self::before();
        let task = on_main(|| {
            crate::jni_host::call(&test_activity(), "getTaskId", "()I", &[]).map_or(0, Ret::int)
        });
        // The empty one is in front; the suite's own task goes beside it.
        let covered = instrumentation.comes_true(Duration::from_secs(10), || !started());
        assert!(covered, "the empty activity did not come to the front");
        instrumentation.shell(&format!(
            "dumpsys activity service SystemUIService WMShell splitscreen moveToSideStage {task} 1"
        ));
        shared
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        on_main(|| {
            java(Class::Probe, "closeBeside", ACTIVITY, &[Arg::Obj(&test_activity())]);
        });
    }
}

/// A stand-in for the system's folding component, which the activity attached
/// next listens to, until the answer goes.
struct Folding;

impl Folding {
    fn begin() -> Self {
        Self::stand(true);
        Self
    }

    fn stand(stand: bool) {
        on_main(move || {
            java(Class::Probe, "folds", "(Z)V", &[Arg::Bool(stand)]);
        });
    }
}

impl Drop for Folding {
    fn drop(&mut self) {
        Self::stand(false);
    }
}

const ACTIVITY: &str = "(Landroid/app/Activity;)V";

pub(super) fn every_key_android_feeds_arrives_in_the_window(instrumentation: &Instrumentation) {
    let api = instrumentation.api_level();
    if api < 33 {
        super::harness::skip("an application has a language of its own from Android 13 on");
    }
    // Each change has to be one, whatever the device was set to.
    let _day = instrumentation.night(false);
    let _plain = instrumentation.set("system", "font_scale", "1.0");
    let _moving = instrumentation.set("global", "animator_duration_scale", "1");
    let _faint = instrumentation.set("secure", "high_text_contrast_enabled", "0");
    let _held = instrumentation.set("system", "accelerometer_rotation", "0");
    let _upright = instrumentation.set("system", "user_rotation", "0");
    let own = Language::begin("fr-FR");
    instrumentation.wait_idle();

    let seen = HostKeys::new("android", &FEEDS);
    let reader = seen.clone();
    let folding = Folding::begin();
    let density = on_main(move || {
        let window = Window::new("Keys", Size::new(360, 400));
        let harness = Harness::launch(Application::new(reader.root(), window));
        let density = harness.density();
        keep(harness);
        density
    });
    let mut keys = Keys { instrumentation, seen, missing: Vec::new() };
    let mut direction = LayoutDirection::Ltr;

    // A keyboard an earlier test had is part of the safe area until it has
    // gone, and that may be when the window gets the focus again below: the
    // bars would come back without it.
    super::input::no_keyboard(instrumentation, "at the start");
    let clear = instrumentation
        .comes_true(Duration::from_secs(10), || covers().ends_with("keyboard [0, 0, 0, 0]"));
    assert!(clear, "a keyboard covers the window at the start: {}", on_main(covers));

    // What it is told at the start.
    keys.expect(&keys::POINTER, &PointerPrecision::Coarse, "the start");
    keys.expect(&keys::CAPABILITIES, &capabilities(), "the start");
    keys.expect(&keys::IDIOMS, &Idioms::android(), "the start");
    let start = told(density, direction);
    keys.expect(&keys::SAFE_AREA, &start.area, "the start");
    keys.expect(&keys::WINDOW_WIDTH, &start.size.0, "the start");

    // The device's settings.
    {
        let _night = instrumentation.night(true);
        keys.expect(&keys::COLOR_SCHEME, &ColorScheme::Dark, "night fell");
    }
    keys.expect(&keys::COLOR_SCHEME, &ColorScheme::Light, "the night was over");
    {
        let _large = instrumentation.set("system", "font_scale", "1.3");
        keys.expect(&keys::TEXT_SCALE, &Scalar::new(1.3), "the text was set larger");
    }
    {
        let _strong = instrumentation.set("secure", "high_text_contrast_enabled", "1");
        keys.expect(&keys::CONTRAST, &Contrast::High, "text was set to high contrast");
    }
    keys.expect(&keys::CONTRAST, &Contrast::Standard, "it was set back");
    // `UiModeManager` tells of the contrast of the colours from Android 14 on.
    if api >= 34 {
        {
            let _level = instrumentation.set("secure", "contrast_level", "1.0");
            keys.expect(&keys::CONTRAST, &Contrast::High, "the colours got a high contrast");
        }
        keys.expect(&keys::CONTRAST, &Contrast::Standard, "the colours were set back");
    }
    {
        let _still = instrumentation.set("global", "animator_duration_scale", "0");
        keys.expect(&keys::REDUCED_MOTION, &MotionPreference::Reduced, "animations went off");
    }
    keys.expect(&keys::REDUCED_MOTION, &MotionPreference::Full, "animations went on again");

    // A mouse, and a game controller: a device may say it has a pen, which
    // can all that a mouse can.
    {
        let mouse = instrumentation.mouse();
        // The system may take a moment to know it: it is moved until that is
        // heard.
        for _ in 0..20 {
            mouse.nudge();
            let moved = keys.seen.clone();
            if instrumentation.comes_true(Duration::from_millis(250), move || {
                moved.last(keys::POINTER.name()).as_deref() == Some("Fine")
            }) {
                break;
            }
        }
        keys.expect(&keys::POINTER, &PointerPrecision::Fine, "the mouse moved");
    }
    {
        let without = capabilities();
        let controller = instrumentation.controller();
        let had = without.clone();
        if !instrumentation
            .comes_true(Duration::from_secs(10), move || crate::capabilities::current() != had)
        {
            keys.missing.push("the device has no controller, though one was plugged in".to_owned());
        }
        keys.expect(&keys::CAPABILITIES, &capabilities(), "a controller was plugged in");
        drop(controller);
        keys.expect(&keys::CAPABILITIES, &without, "the controller was pulled out");
    }

    // Two ways a permission becomes another. The system kills an application
    // that loses one, so the suite cannot take one away: it has the window
    // forget what the device can do, and sees that each way reads it again.
    let all = capabilities();
    let nothing = rustnative_core::PlatformCapabilities::default();
    forget_capabilities();
    keys.expect(&keys::CAPABILITIES, &nothing, "the suite had them forgotten");
    on_main(|| {
        java(Class::Probe, "answered", "()V", &[]);
    });
    keys.expect(&keys::CAPABILITIES, &all, "the person answered");
    forget_capabilities();
    keys.expect(&keys::CAPABILITIES, &nothing, "the suite had them forgotten again");
    let other = Shared::before();
    let gone = instrumentation.comes_true(Duration::from_secs(10), || !started());
    if !gone {
        keys.missing.push("another application did not cover this one".to_owned());
    }
    drop(other);
    on_main(|| {
        java(Class::Probe, "comeBack", ACTIVITY, &[Arg::Obj(&test_activity())]);
    });
    keys.expect(&keys::CAPABILITIES, &all, "the person came back from another application");

    // The system's bars.
    let bars = |shown: bool| {
        on_main(move || {
            let args = [Arg::Obj(&test_activity()), Arg::Bool(shown)];
            java(Class::Probe, "bars", "(Landroid/app/Activity;Z)V", &args);
        });
    };
    bars(false);
    keys.expect(&keys::SAFE_AREA, &EdgeInsets::default(), "the bars went away");
    bars(true);
    keys.expect(&keys::SAFE_AREA, &start.area, "the bars came back");

    // The application's own language: another, and one that is right to left.
    keys.expect(&keys::LOCALE, &Locale::new("fr-FR"), "the application's language was set");
    Language::set("ar-EG");
    keys.expect(&keys::LOCALE, &Locale::new("ar-EG"), "it was set to another");
    keys.expect(&keys::LAYOUT_DIRECTION, &LayoutDirection::Rtl, "that is right to left");
    direction = LayoutDirection::Rtl;

    // The device on its side, and then two applications beside each other.
    let sideways = instrumentation.set("system", "user_rotation", "1");
    let on_its_side = turned(instrumentation, true);
    assert!(on_its_side, "the window did not turn\n{}", keys.missing.join("\n"));
    let wide = told(density, direction);
    keys.expect(&keys::WINDOW_WIDTH, &wide.size.0, "the device was turned");
    keys.expect(&keys::SIZE_CLASS, &SizeClasses::of(wide.size.0, wide.size.1), "it was turned");
    let whole = wide.pixels[0];
    let shared = Shared::begin(instrumentation);
    let narrower = instrumentation.comes_true(Duration::from_secs(10), move || {
        super::harness::with_kept(|harness| {
            let [_, _, width, _] =
                harness.root().map_or([0; 4], |root| crate::rendering::controls::frame(&root));
            width > 0 && width < whole
        })
    });
    if narrower {
        let half = told(density, direction);
        #[allow(clippy::cast_precision_loss, reason = "pixel widths, far inside f32's exact range")]
        let fraction = Scalar::new(half.pixels[0] as f32 / half.pixels[2] as f32);
        keys.expect(&keys::WINDOW_MODE, &WindowMode::Split { fraction }, "the screen was shared");
        drop(shared);
        keys.expect(&keys::WINDOW_MODE, &WindowMode::Full, "it had the screen to itself again");
    } else {
        let ours = super::services::package();
        let tasks = instrumentation.shell("am stack list");
        let tasks = crate::on_screen::tasks(&tasks, instrumentation.device(&ours));
        keys.missing.push(format!("the window does not share the screen: {tasks:#?}"));
    }

    // A fold across the middle, half open.
    on_main(|| {
        let fold = [Arg::Int(0), Arg::Int(600), Arg::Int(900), Arg::Int(630)];
        java(Class::Probe, "halfOpen", "(IIII)V", &fold);
    });
    let px = |pixels: i32| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "small")]
        let dp = (pixels as f32 / density).round() as i32;
        dp
    };
    let hinge = Rect::new(0, px(600), px(900), px(30));
    keys.expect(&keys::POSTURE, &Posture::HalfOpened { hinge }, "it was half folded");

    on_main(|| {
        java(Class::Probe, "flat", "()V", &[]);
    });
    drop(folding);
    keys.expect(&keys::POSTURE, &Posture::Flat, "it lay flat again");

    // The next test finds the device as this one did.
    drop(sideways);
    drop(own);
    keys.expect(&keys::LAYOUT_DIRECTION, &LayoutDirection::Ltr, "it has the device's language");
    let upright = turned(instrumentation, false);
    assert!(keys.missing.is_empty(), "{}", keys.missing.join("\n"));
    assert!(upright, "the window did not turn back");
    keys.seen.finish();
}

// Review of the host keys: before Android 13 the setting's observer is told
// before the animators are, and nothing tells of them afterwards, so what was
// switched on again stayed off. The rule is seen here, on any Android.
pub(super) fn before_android_13_animations_follow_their_setting(_: &Instrumentation) {
    let animates = |setting: bool, animators: bool| {
        on_main(move || {
            let args = [Arg::Bool(setting), Arg::Bool(animators)];
            java(Class::Probe, "animates", "(ZZ)Z", &args).bool()
        })
    };
    assert!(animates(true, true), "both are on");
    assert!(!animates(false, true), "the setting went off, and the animators do not know it yet");
    assert!(!animates(false, false), "now they do");
    assert!(animates(true, false), "it went on again, and they do not know it yet");
    assert!(animates(true, true), "now they do");
    assert!(!animates(true, false), "something else stopped them, as a battery saver may");
    assert!(animates(true, true), "and let them go on");
}

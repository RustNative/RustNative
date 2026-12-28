//! The typed environment: values that flow down the tree (`C15`).
//!
//! A component that needs the locale, the layout direction, the person's
//! text size, the colour scheme, or whether motion is reduced does not ask
//! the host — it reads the environment, which every backend feeds from the
//! host's own settings. A subtree can override a value for everything
//! beneath it ([`crate::ComponentContext::provide_env`]), which is how a
//! preview renders one screen in Arabic inside an English application, or
//! a dialog forces the dark scheme.
//!
//! Reads are tracked. When a value changes, exactly the components that
//! read it re-render (the invalidation contract, `docs/invalidation.md`):
//! a locale switch does not re-render a component that never looked at the
//! locale.
//!
//! Upward *preferences* go the other way: a descendant publishes a value
//! ([`crate::ComponentContext::prefer`]) that its ancestors read, reduced
//! with [`Preference::reduce`], on their next render — how a screen deep in
//! a navigation stack tells the window what title it wants.
//!
//! # Example
//!
//! ```
//! use rustnative_core::{ColorScheme, Component, ComponentContext, ComponentTree, Event, Node, keys};
//!
//! struct Badge;
//! impl Component for Badge {
//!     type Props = ();
//!     type Message = ();
//!     fn new((): ()) -> Self { Self }
//!     fn props(&self) -> &() { &() }
//!     fn set_props(&mut self, (): ()) {}
//!     fn view(&self) -> Node { Node::label("badge", "") }
//!     fn update(&mut self, _: Event) {}
//!     fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
//!         let scheme = context.env(&keys::COLOR_SCHEME);
//!         Node::label("badge", format!("{scheme:?}"))
//!     }
//! }
//!
//! let mut tree = ComponentTree::new(Badge);
//! tree.set_environment(&keys::COLOR_SCHEME, ColorScheme::Dark);
//! let Node::Label(label) = tree.view() else { unreachable!() };
//! assert_eq!(label.text(), "Dark");
//!
//! // The rendered label, in markup:
//! assert_eq!(rustnative_core::rsx! { <Label key="badge" text="Dark" /> }, tree.view());
//! ```

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crate::input::Scalar;
use crate::layout::{EdgeInsets, LayoutDirection, Rect};
use crate::panic::Kept;

/// A typed key into the environment.
///
/// `name` identifies the key and must be unique across a program — the
/// framework's own keys are namespaced `rustnative.*`; an application's
/// should be namespaced by its crate. `default` is the value when nothing
/// has set or provided one.
pub struct EnvKey<T: 'static> {
    name: &'static str,
    default: fn() -> T,
}

impl<T> EnvKey<T> {
    /// A key named `name` whose value is `default()` until set.
    #[must_use]
    pub const fn new(name: &'static str, default: fn() -> T) -> Self {
        Self { name, default }
    }

    /// The key's name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// The key's default value.
    #[must_use]
    pub fn default_value(&self) -> T {
        (self.default)()
    }
}

impl<T> fmt::Debug for EnvKey<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("EnvKey").field(&self.name).finish()
    }
}

/// What an environment value must be: cheap to clone, comparable (so an
/// unchanged value invalidates nothing), and shareable with the host.
pub trait EnvValue: Clone + PartialEq + Send + Sync + fmt::Debug + 'static {}
impl<T: Clone + PartialEq + Send + Sync + fmt::Debug + 'static> EnvValue for T {}

/// Formats a type-erased stored value for diagnostics.
type DebugFn = dyn Fn(&(dyn Any + Send + Sync)) -> String + Send + Sync;

/// One stored value and the version it was set at.
#[derive(Clone)]
pub(crate) struct Stored {
    pub(crate) version: u64,
    /// A [`Kept`] one: the last to hold it may be anyone.
    pub(crate) value: Arc<dyn Any + Send + Sync>,
    pub(crate) debug: Arc<DebugFn>,
}

impl Stored {
    pub(crate) fn new<T: EnvValue>(version: u64, value: T) -> Self {
        Self {
            version,
            value: Arc::new(Kept::new("an environment value", value)),
            debug: Arc::new(|value| {
                let value = value.downcast_ref::<Kept<T>>();
                value.map_or_else(String::new, |value| format!("{:?}", **value))
            }),
        }
    }

    pub(crate) fn get<T: EnvValue>(&self) -> Option<T> {
        self.value.downcast_ref::<Kept<T>>().map(|value| T::clone(value))
    }

    pub(crate) fn same_as<T: EnvValue>(&self, value: &T) -> bool {
        self.value.downcast_ref::<Kept<T>>().is_some_and(|current| **current == *value)
    }
}

/// A set of environment values — the root of a window's environment, or
/// what one subtree provides.
#[derive(Clone, Default)]
pub struct Environment {
    pub(crate) values: HashMap<&'static str, Stored>,
}

impl fmt::Debug for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        let mut names: Vec<_> = self.values.keys().collect();
        names.sort();
        for name in names {
            let stored = &self.values[name];
            map.entry(name, &(stored.debug)(&*stored.value));
        }
        map.finish()
    }
}

impl Environment {
    /// An empty environment: every key reads as its default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The value of `key`, or its default.
    #[must_use]
    pub fn get<T: EnvValue>(&self, key: &EnvKey<T>) -> T {
        self.values.get(key.name).and_then(Stored::get).unwrap_or_else(|| key.default_value())
    }

    /// Sets `key` to `value` at `version`, returning whether the value
    /// changed.
    pub(crate) fn set<T: EnvValue>(&mut self, key: &EnvKey<T>, value: T, version: u64) -> bool {
        if self.values.get(key.name).is_some_and(|stored| stored.same_as(&value)) {
            return false;
        }
        self.values.insert(key.name, Stored::new(version, value));
        true
    }

    /// The names of every value set here.
    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.values.keys().copied()
    }

    /// Each value, formatted for diagnostics (the inspector's view); empty
    /// for one whose `Debug` panics.
    #[must_use]
    pub fn describe(&self) -> Vec<(&'static str, String)> {
        let mut out: Vec<_> = self
            .values
            .iter()
            .map(|(name, stored)| {
                let text = crate::panic::seen(name, || (stored.debug)(&*stored.value));
                (*name, text.unwrap_or_default())
            })
            .collect();
        out.sort_by_key(|(name, _)| *name);
        out
    }
}

/// A value descendants publish upward, combined across publishers.
pub trait Preference: EnvValue {
    /// Combines `self` (what was accumulated so far, in tree order) with
    /// `next` (the next publisher's value).
    #[must_use]
    fn reduce(self, next: Self) -> Self;
}

/// A typed key for an upward preference.
pub struct PreferenceKey<T: 'static> {
    name: &'static str,
    _value: std::marker::PhantomData<fn() -> T>,
}

impl<T> PreferenceKey<T> {
    /// A preference named `name`.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self { name, _value: std::marker::PhantomData }
    }

    /// The preference's name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<T> fmt::Debug for PreferenceKey<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PreferenceKey").field(&self.name).finish()
    }
}

// ---------------------------------------------------------------------------
// The framework's own values
// ---------------------------------------------------------------------------

/// The host's colour scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorScheme {
    /// Dark text on light surfaces.
    #[default]
    Light,
    /// Light text on dark surfaces.
    Dark,
}

/// The host's contrast setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Contrast {
    /// Ordinary contrast.
    #[default]
    Standard,
    /// The person asked for high contrast; the host's own colours win.
    High,
}

/// A coarse width or height class (`C22`): what an adaptive layout decides
/// by, rather than by device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum SizeClass {
    /// Narrower (or shorter) than 600 logical pixels: a phone held upright.
    Compact,
    /// 600 to 839: a small tablet, a phone on its side, a narrow window.
    #[default]
    Medium,
    /// 840 and up: a tablet, a desktop window.
    Expanded,
}

impl SizeClass {
    /// The class of a `length` in logical pixels.
    #[must_use]
    pub const fn of(length: u32) -> Self {
        if length < 600 {
            Self::Compact
        } else if length < 840 {
            Self::Medium
        } else {
            Self::Expanded
        }
    }
}

/// The size classes of both axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SizeClasses {
    /// The width class.
    pub width: SizeClass,
    /// The height class.
    pub height: SizeClass,
}

impl SizeClasses {
    /// The classes of a `width × height` area.
    #[must_use]
    pub const fn of(width: u32, height: u32) -> Self {
        Self { width: SizeClass::of(width), height: SizeClass::of(height) }
    }
}

/// A named minimum width, as the utility vocabulary's responsive variants
/// (`sm:`, `md:`, …) use it. The values are Tailwind CSS v4's defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Breakpoint {
    /// 640 logical pixels.
    Sm,
    /// 768.
    Md,
    /// 1024.
    Lg,
    /// 1280.
    Xl,
    /// 1536.
    Xxl,
}

impl Breakpoint {
    /// Every breakpoint, smallest first.
    pub const ALL: [Self; 5] = [Self::Sm, Self::Md, Self::Lg, Self::Xl, Self::Xxl];

    /// Its minimum width in logical pixels.
    #[must_use]
    pub const fn min_width(self) -> u32 {
        match self {
            Self::Sm => 640,
            Self::Md => 768,
            Self::Lg => 1024,
            Self::Xl => 1280,
            Self::Xxl => 1536,
        }
    }

    /// Whether a width of `width` reaches this breakpoint.
    #[must_use]
    pub const fn reached_by(self, width: u32) -> bool {
        width >= self.min_width()
    }
}

/// How a foldable (or any multi-panel) device is held (`C22`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Posture {
    /// One flat surface — every host without a hinge.
    #[default]
    Flat,
    /// Half-open, with the hinge (in window coordinates) that content should
    /// not straddle.
    HalfOpened {
        /// The hinge's area.
        hinge: Rect,
    },
    /// Fully open with a hinge that occludes nothing but still divides.
    Separated {
        /// The hinge's area.
        hinge: Rect,
    },
}

/// Whether the window has the display to itself.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum WindowMode {
    /// A normal window, or a full-screen app.
    #[default]
    Full,
    /// Sharing the display side by side (split-screen, a snap layout):
    /// the fraction of the display's width it has, from 0 to 1.
    Split {
        /// The share of the display.
        fraction: Scalar,
    },
    /// Floating over another application's window: the iPad's overlay
    /// window, a desktop's always-on-top utility window. A backend reports
    /// it where its window manager produces it; the browser never does.
    Overlay,
}

/// A locale, as a BCP 47 tag (`en-US`, `ar-EG`, `pl`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Locale {
    tag: String,
}

impl Default for Locale {
    fn default() -> Self {
        Self::new("en-US")
    }
}

impl Locale {
    /// The locale tagged `tag`.
    #[must_use]
    pub fn new(tag: impl Into<String>) -> Self {
        Self { tag: tag.into() }
    }

    /// The locale a POSIX name (`pt_BR.UTF-8`, `sr_RS@latin`: the value of
    /// `LC_ALL`, `LC_MESSAGES` or `LANG`) asks for, or `None` for `C`,
    /// `POSIX` and `C.UTF-8`, which ask for none, and for what is no such
    /// name.
    ///
    /// ```
    /// use rustnative_core::Locale;
    ///
    /// assert_eq!(Locale::from_posix("sr_RS@latin"), Some(Locale::new("sr-Latn-RS")));
    /// assert_eq!(Locale::from_posix("C.UTF-8"), None);
    /// ```
    #[must_use]
    pub fn from_posix(name: &str) -> Option<Self> {
        // `language[_territory][.codeset][@modifier]`
        let (name, modifier) = name.split_once('@').unwrap_or((name, ""));
        let mut parts = name.split('.').next().unwrap_or_default().split('_');
        let mut tag = parts.next()?.to_ascii_lowercase();
        if !(2..=3).contains(&tag.len()) || !tag.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            return None;
        }
        let script = match modifier {
            "latin" => "-Latn",
            "cyrillic" => "-Cyrl",
            "devanagari" => "-Deva",
            _ => "",
        };
        tag.push_str(script);
        if let Some(territory) = parts.next().filter(|territory| !territory.is_empty()) {
            tag.push('-');
            tag.push_str(&territory.to_ascii_uppercase());
        }
        Some(Self::new(tag))
    }

    /// Its BCP 47 tag.
    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// Its primary language subtag, lower-cased (`ar` for `ar-EG`).
    #[must_use]
    pub fn language(&self) -> String {
        self.tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase()
    }

    /// The direction its script is written in: right-to-left for Arabic,
    /// Hebrew, Persian, Urdu, Pashto, Sindhi, Uyghur, Yiddish, Dhivehi, and
    /// Kurdish (Sorani); left-to-right otherwise. A tag with an explicit
    /// script subtag (`az-Arab`) decides by the script.
    #[must_use]
    pub fn direction(&self) -> LayoutDirection {
        const RTL_LANGUAGES: [&str; 11] =
            ["ar", "he", "iw", "fa", "ur", "ps", "sd", "ug", "yi", "dv", "ckb"];
        const RTL_SCRIPTS: [&str; 6] = ["arab", "hebr", "thaa", "syrc", "nkoo", "adlm"];
        let lower = self.tag.to_ascii_lowercase();
        let mut parts = lower.split(['-', '_']);
        let language = parts.next().unwrap_or("");
        // BCP 47: the script comes before the first singleton (`-u-`,
        // `-t-`, `-x-`), and a four-character variant starts with a digit.
        if let Some(script) = parts
            .take_while(|part| part.len() != 1)
            .find(|part| part.len() == 4 && part.bytes().all(|byte| byte.is_ascii_alphabetic()))
        {
            return if RTL_SCRIPTS.contains(&script) {
                LayoutDirection::Rtl
            } else {
                LayoutDirection::Ltr
            };
        }
        if RTL_LANGUAGES.contains(&language) { LayoutDirection::Rtl } else { LayoutDirection::Ltr }
    }
}

/// The framework's own environment keys, fed from host traits by every
/// backend so no component queries the host directly.
///
/// Each has one way in, so two readers of a trait never disagree. Everything
/// that follows a trait (the style variants, the
/// [`crate::ComponentContext`] shorthands) reads it here.
///
/// | key | fed by |
/// | --- | --- |
/// | `LOCALE` | [`crate::Application::set_locale`], with the host's locale |
/// | `LAYOUT_DIRECTION` | [`crate::Application::set_locale`], from the locale |
/// | `TEXT_SCALE` | the backend, from the host's text size |
/// | `SIZE_CLASS` | [`crate::Application`], from each window's size |
/// | `COLOR_SCHEME` | the backend, from the host's colour scheme |
/// | `REDUCED_MOTION` | [`crate::Application::set_motion_preference`], with the host's setting |
/// | `CONTRAST` | the backend, from the host's contrast setting |
/// | `POSTURE` | the backend, per window, where a device folds |
/// | `SAFE_AREA` | the backend, per window, where a host has insets |
/// | `WINDOW_MODE` | the backend, per window, where windows share a display |
/// | `WINDOW_WIDTH` | [`crate::Application`], from each window's size |
/// | `POINTER` | the backend, per window, where a finger can be the pointer |
/// | `CAPABILITIES` | the backend, from what it realizes |
/// | `KEY_NAMES` | the machine the code runs on; for a page, its reader's |
/// | `IDIOMS` | the backend, from the conventions of its host |
pub mod keys {
    use super::{
        ColorScheme, Contrast, EnvKey, Idioms, Locale, PointerPrecision, Posture, SizeClasses,
        WindowMode,
    };
    use crate::animation::MotionPreference;
    use crate::input::Scalar;
    use crate::layout::{EdgeInsets, LayoutDirection};

    /// The locale strings and formats follow.
    pub const LOCALE: EnvKey<Locale> = EnvKey::new("rustnative.locale", Locale::default);
    /// The layout direction, normally the locale's.
    pub const LAYOUT_DIRECTION: EnvKey<LayoutDirection> =
        EnvKey::new("rustnative.layout-direction", LayoutDirection::default);
    /// The person's text size, as a multiple of the host's default.
    pub const TEXT_SCALE: EnvKey<Scalar> = EnvKey::new("rustnative.text-scale", || Scalar::ONE);
    /// The window's size classes.
    pub const SIZE_CLASS: EnvKey<SizeClasses> =
        EnvKey::new("rustnative.size-class", SizeClasses::default);
    /// The host's colour scheme.
    pub const COLOR_SCHEME: EnvKey<ColorScheme> =
        EnvKey::new("rustnative.color-scheme", ColorScheme::default);
    /// Whether motion should be reduced.
    pub const REDUCED_MOTION: EnvKey<MotionPreference> =
        EnvKey::new("rustnative.reduced-motion", MotionPreference::default);
    /// The host's contrast setting.
    pub const CONTRAST: EnvKey<Contrast> = EnvKey::new("rustnative.contrast", Contrast::default);
    /// The device's posture.
    pub const POSTURE: EnvKey<Posture> = EnvKey::new("rustnative.posture", Posture::default);
    /// Insets content must stay clear of: notches, rounded corners, system
    /// bars.
    pub const SAFE_AREA: EnvKey<EdgeInsets> =
        EnvKey::new("rustnative.safe-area", EdgeInsets::default);
    /// Whether the window shares the display.
    pub const WINDOW_MODE: EnvKey<WindowMode> =
        EnvKey::new("rustnative.window-mode", WindowMode::default);
    /// The window's width in logical pixels — what the `sm:`/`md:`/…
    /// style variants key to (`PLAN.md` Milestone 58). Read it only when
    /// you need the number: every resize changes it; the size classes
    /// change only at their thresholds.
    pub const WINDOW_WIDTH: EnvKey<u32> = EnvKey::new("rustnative.window-width", || 1024);
    /// The primary pointer's precision (`pointer-coarse:`/`pointer-fine:`).
    pub const POINTER: EnvKey<PointerPrecision> =
        EnvKey::new("rustnative.pointer", PointerPrecision::default);
    /// What the backend realizing this window genuinely realizes
    /// (`PLAN.md` 2.5): set by every backend before the first render and
    /// whenever its answer changes (a keyboard attached, a tray host
    /// started), so a component asks for a capability rather than for a
    /// platform. Empty until a backend sets it — a tree rendered with no
    /// host (a server page, a unit test) is told nothing is available.
    pub const CAPABILITIES: EnvKey<crate::capability::PlatformCapabilities> =
        EnvKey::new("rustnative.capabilities", crate::capability::PlatformCapabilities::default);

    /// What the person's modifier keys are called, for a shortcut shown in
    /// text ([`crate::Shortcut::label_for`]).
    pub const KEY_NAMES: EnvKey<crate::KeyNames> =
        EnvKey::new("rustnative.key-names", crate::KeyNames::host);
    /// How the host lays out and dismisses things. Where no backend sets it (a
    /// server's page, a terminal), it is Windows'.
    pub const IDIOMS: EnvKey<Idioms> = EnvKey::new("rustnative.idioms", Idioms::default);

    /// The name of every key above.
    pub const ALL: [&str; 15] = [
        LOCALE.name(),
        LAYOUT_DIRECTION.name(),
        TEXT_SCALE.name(),
        SIZE_CLASS.name(),
        COLOR_SCHEME.name(),
        REDUCED_MOTION.name(),
        CONTRAST.name(),
        POSTURE.name(),
        SAFE_AREA.name(),
        WINDOW_MODE.name(),
        WINDOW_WIDTH.name(),
        POINTER.name(),
        CAPABILITIES.name(),
        KEY_NAMES.name(),
        IDIOMS.name(),
    ];
}

/// How a host lays out and dismisses things: what differs even for the same
/// control (`C23`). The whole table for Windows is `docs/idioms/windows.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Idioms {
    /// Whether the confirming button comes before the cancelling one
    /// (Windows: OK, Cancel) or after (macOS, GNOME, Android: Cancel, OK).
    pub confirm_first: bool,
    /// Whether Escape cancels a dialog.
    pub escape_dismisses: bool,
}

impl Idioms {
    /// Windows: OK then Cancel, Escape cancels.
    #[must_use]
    pub const fn windows() -> Self {
        Self { confirm_first: true, escape_dismisses: true }
    }

    /// Apple's systems: Cancel then OK, Escape cancels.
    #[must_use]
    pub const fn macos() -> Self {
        Self { confirm_first: false, escape_dismisses: true }
    }

    /// GNOME: Cancel then OK, Escape cancels.
    #[must_use]
    pub const fn gnome() -> Self {
        Self { confirm_first: false, escape_dismisses: true }
    }

    /// Android: the dismissing action and then the confirming one, which is
    /// at the end; Escape cancels, as Back does.
    #[must_use]
    pub const fn android() -> Self {
        Self { confirm_first: false, escape_dismisses: true }
    }

    /// Those of `platform`, as a browser names it (`navigator.platform`,
    /// `Sec-CH-UA-Platform`): Windows' where it names none.
    ///
    /// ```
    /// use rustnative_core::Idioms;
    ///
    /// assert_eq!(Idioms::of("MacIntel"), Idioms::macos());
    /// assert_eq!(Idioms::of(""), Idioms::windows());
    /// ```
    #[must_use]
    pub fn of(platform: &str) -> Self {
        let platform = platform.to_ascii_lowercase();
        let begins = |names: &[&str]| names.iter().any(|name| platform.starts_with(name));
        if platform.is_empty() || begins(&["win"]) {
            Self::windows()
        } else if begins(&["mac", "ios", "iphone", "ipad", "ipod"]) {
            Self::macos()
        } else if begins(&["android"]) {
            Self::android()
        } else {
            // Linux, by which an Android browser may go too, and Chrome OS.
            Self::gnome()
        }
    }
}

impl Default for Idioms {
    /// Windows'.
    fn default() -> Self {
        Self::windows()
    }
}

/// The precision of the host's primary pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PointerPrecision {
    /// A mouse, trackpad, or pen.
    #[default]
    Fine,
    /// A finger.
    Coarse,
}

/// Whether `insets` is all zero — a host with no safe-area constraints.
#[must_use]
pub fn is_unconstrained(insets: EdgeInsets) -> bool {
    insets == EdgeInsets::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_says_which_system_it_runs_on() {
        for (first, systems) in [
            (true, ["Win32", "Windows", ""].as_slice()),
            (false, ["MacIntel", "macOS", "iPhone", "iOS", "Android", "Linux x86_64"].as_slice()),
        ] {
            for system in systems {
                assert_eq!(Idioms::of(system).confirm_first, first, "{system}");
            }
        }
    }

    // L3-RP9: only the script subtag decides, never a four-letter value
    // inside an extension (`-u-nu-latn`) or a variant (`-1996`).
    #[test]
    fn a_unicode_extension_does_not_change_a_locales_direction() {
        for tag in
            ["ar-EG-u-nu-latn", "he-IL-u-ca-gregory-nu-latn", "fa-IR-u-nu-latn", "ur-PK-u-nu-latn"]
        {
            assert_eq!(Locale::new(tag).direction(), LayoutDirection::Rtl, "{tag}");
        }
        assert_eq!(Locale::new("en-US-u-nu-arab").direction(), LayoutDirection::Ltr);
        assert_eq!(Locale::new("az-Arab-IR-u-nu-latn").direction(), LayoutDirection::Rtl);
        assert_eq!(Locale::new("de-DE-1996").direction(), LayoutDirection::Ltr);
        assert_eq!(Locale::new("ar-x-latn").direction(), LayoutDirection::Rtl);
    }

    #[test]
    fn locales_know_their_direction() {
        assert_eq!(Locale::new("ar-EG").direction(), LayoutDirection::Rtl);
        assert_eq!(Locale::new("he").direction(), LayoutDirection::Rtl);
        assert_eq!(Locale::new("en-US").direction(), LayoutDirection::Ltr);
        assert_eq!(Locale::new("pl").direction(), LayoutDirection::Ltr);
        assert_eq!(Locale::new("az-Arab").direction(), LayoutDirection::Rtl);
        assert_eq!(Locale::new("ar-Latn").direction(), LayoutDirection::Ltr);
        assert_eq!(Locale::new("ar-EG").language(), "ar");
    }

    #[test]
    fn posix_names_become_bcp47_tags() {
        let tag = |name: &str| Locale::from_posix(name).map(|locale| locale.tag().to_owned());
        assert_eq!(tag("en_US.UTF-8").as_deref(), Some("en-US"));
        assert_eq!(tag("pt_BR").as_deref(), Some("pt-BR"));
        assert_eq!(tag("ar_EG.UTF-8").as_deref(), Some("ar-EG"));
        assert_eq!(tag("sr_RS@latin").as_deref(), Some("sr-Latn-RS"));
        assert_eq!(tag("de_DE.UTF-8@euro").as_deref(), Some("de-DE"));
        assert_eq!(tag("de").as_deref(), Some("de"));
        for none in ["", "C", "C.UTF-8", "POSIX", "/usr/share/locale/x"] {
            assert_eq!(tag(none), None, "{none:?}");
        }
    }

    #[test]
    fn size_classes_follow_the_documented_breakpoints() {
        assert_eq!(SizeClass::of(599), SizeClass::Compact);
        assert_eq!(SizeClass::of(600), SizeClass::Medium);
        assert_eq!(SizeClass::of(839), SizeClass::Medium);
        assert_eq!(SizeClass::of(840), SizeClass::Expanded);
        assert!(Breakpoint::Md.reached_by(768));
        assert!(!Breakpoint::Md.reached_by(767));
    }

    // Task 3.6: every key is in `ALL` and has one feeder in the table.
    #[test]
    fn every_key_is_listed_with_the_one_thing_that_feeds_it() {
        let source = include_str!("environment.rs");
        let (docs, keys_module) = source.split_once("\npub mod keys {").unwrap();
        let (declared, _) = keys_module.split_once("pub const ALL").unwrap();
        let mut names = Vec::new();
        for declaration in declared.split("pub const ").skip(1) {
            let (constant, rest) = declaration.split_once(": EnvKey<").unwrap();
            let name = rest.split('"').nth(1).unwrap();
            let row = format!("/// | `{constant}` | ");
            assert_eq!(docs.matches(&row).count(), 1, "{constant} has one row in the table");
            names.push(name);
        }
        assert_eq!(names, keys::ALL);
    }

    #[test]
    fn setting_an_equal_value_changes_nothing() {
        let mut environment = Environment::new();
        assert!(environment.set(&keys::COLOR_SCHEME, ColorScheme::Dark, 1));
        assert!(!environment.set(&keys::COLOR_SCHEME, ColorScheme::Dark, 2));
        assert_eq!(environment.get(&keys::COLOR_SCHEME), ColorScheme::Dark);
        assert_eq!(environment.get(&keys::CONTRAST), Contrast::Standard, "unset reads as default");
        assert_eq!(environment.describe(), vec![("rustnative.color-scheme", "Dark".to_owned())]);
    }
}

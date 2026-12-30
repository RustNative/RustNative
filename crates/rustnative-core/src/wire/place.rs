//! What a page knows of the place a component of it goes on in: the
//! `env` a WebAssembly subtree and a Live session are begun with, and the
//! traits of the person's browser that they are told from then on.
//!
//! A page is rendered before any browser is known, so a server assumes one: a
//! light scheme, ordinary contrast, full motion, a fine pointer, a window
//! 1024 wide. The first view of the other side assumes the same, or it would
//! not be the server's markup; the runtime tells it the real ones as soon as it
//! has taken the markup over, and again at each change. What the page itself
//! provides around the component stays.

use serde::{Deserialize, Serialize};

use crate::environment::{
    ColorScheme, Contrast, EnvKey, EnvValue, Locale, PointerPrecision, SizeClass, SizeClasses, keys,
};
use crate::layout::LayoutDirection;
use crate::{Capability, ComponentContext, ComponentTree, MotionPreference, PlatformCapabilities};

/// The host traits that are known. In [`WirePlace::provided`]: those the page
/// provides around the component. From a browser: its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireTraits {
    /// Whether the colour scheme is dark.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dark: Option<bool>,
    /// Whether the person wants less motion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduced: Option<bool>,
    /// Whether the person wants more contrast.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contrast: Option<bool>,
    /// Whether the pointer is a coarse one, a finger.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coarse: Option<bool>,
    /// The window's width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// A width and a height of the window's size classes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<(u32, u32)>,
}

/// Where on a page a component goes on, as the page says it: `env` in a
/// subtree's data. It comes back by way of the browser, so a session trusts
/// none of it: it chooses words and their direction, and grants nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WirePlace {
    /// The language, a BCP 47 tag. What is none, or is longer than 255
    /// characters, counts as absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// The layout direction: `ltr` or `rtl`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// What the page provides around the component, which its host does not
    /// change.
    #[serde(skip_serializing_if = "WireTraits::is_empty")]
    pub provided: WireTraits,
    /// The platform the browser says it runs on, as it spells it (`macOS`,
    /// `Win32`): the runtime adds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

impl WirePlace {
    /// The place of the component of `context`.
    #[must_use]
    pub fn of<M: Send + 'static>(context: &mut ComponentContext<'_, M>) -> Self {
        let rtl = context.env(&keys::LAYOUT_DIRECTION).is_rtl();
        Self {
            locale: Some(context.env(&keys::LOCALE).tag().to_owned()),
            dir: Some(if rtl { "rtl" } else { "ltr" }.to_owned()),
            provided: WireTraits::provided(context),
            platform: None,
        }
    }

    /// Gives `tree` what is known of its place, before it renders.
    pub fn tell(&self, tree: &mut ComponentTree) {
        if let Some(locale) = self.locale.as_ref().filter(|tag| is_tag(tag)) {
            tree.set_environment(&keys::LOCALE, Locale::new(locale.as_str()));
        }
        if let Some(dir) = &self.dir {
            let direction = if dir == "rtl" { LayoutDirection::Rtl } else { LayoutDirection::Ltr };
            tree.set_environment(&keys::LAYOUT_DIRECTION, direction);
        }
        self.provided.tell(tree, &WireTraits::default());
    }
}

/// Whether `text` can be a language's tag. Each component that renders copies
/// the tag, and each message shown looks through it: a long one would make all
/// of a session dear.
fn is_tag(text: &str) -> bool {
    (1..=255).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// What a component can do whose Live session a browser shows: what its
/// elements and the session's frames carry. Its services are the server's, and
/// no pointer event reaches it.
#[must_use]
pub fn session_capabilities() -> PlatformCapabilities {
    PlatformCapabilities::new([
        Capability::Cursors,
        Capability::Ime,
        Capability::RightToLeft,
        Capability::HostTraits,
        Capability::CustomDrawing,
    ])
}

/// The shortest length of `class`.
const fn length(class: SizeClass) -> u32 {
    match class {
        SizeClass::Compact => 0,
        SizeClass::Medium => 600,
        SizeClass::Expanded => 840,
    }
}

impl WireTraits {
    /// Whether none is known.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Those an ancestor of the component of `context` provides.
    #[must_use]
    pub fn provided<M: Send + 'static>(context: &mut ComponentContext<'_, M>) -> Self {
        Self {
            dark: context.provided_env(&keys::COLOR_SCHEME).map(|it| it == ColorScheme::Dark),
            reduced: context
                .provided_env(&keys::REDUCED_MOTION)
                .map(|it| it == MotionPreference::Reduced),
            contrast: context.provided_env(&keys::CONTRAST).map(|it| it == Contrast::High),
            coarse: context.provided_env(&keys::POINTER).map(|it| it == PointerPrecision::Coarse),
            width: context.provided_env(&keys::WINDOW_WIDTH),
            area: context
                .provided_env(&keys::SIZE_CLASS)
                .map(|it| (length(it.width), length(it.height))),
        }
    }

    /// Gives `tree` those that `fixed`, the page's own, does not have.
    pub fn tell(&self, tree: &mut ComponentTree, fixed: &Self) {
        fn set<T: Copy, V: EnvValue>(
            tree: &mut ComponentTree,
            key: &EnvKey<V>,
            told: Option<T>,
            fixed: Option<T>,
            value: impl Fn(T) -> V,
        ) {
            if let (Some(told), None) = (told, fixed) {
                tree.set_environment(key, value(told));
            }
        }
        set(tree, &keys::COLOR_SCHEME, self.dark, fixed.dark, |dark| {
            if dark { ColorScheme::Dark } else { ColorScheme::Light }
        });
        set(tree, &keys::REDUCED_MOTION, self.reduced, fixed.reduced, |reduced| {
            if reduced { MotionPreference::Reduced } else { MotionPreference::Full }
        });
        set(tree, &keys::CONTRAST, self.contrast, fixed.contrast, |high| {
            if high { Contrast::High } else { Contrast::Standard }
        });
        set(tree, &keys::POINTER, self.coarse, fixed.coarse, |coarse| {
            if coarse { PointerPrecision::Coarse } else { PointerPrecision::Fine }
        });
        set(tree, &keys::WINDOW_WIDTH, self.width, fixed.width, |width| width);
        set(tree, &keys::SIZE_CLASS, self.area, fixed.area, |(width, height)| {
            SizeClasses::of(width, height)
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{Component, Event, Node};

    struct Empty;
    impl Component for Empty {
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
            Node::label("empty", "")
        }
        fn update(&mut self, _: Event) {}
    }

    fn told(told: serde_json::Value, fixed: serde_json::Value) -> ComponentTree {
        let mut tree = ComponentTree::new(Empty);
        let [told, fixed] =
            [told, fixed].map(|traits| serde_json::from_value::<WireTraits>(traits).unwrap());
        told.tell(&mut tree, &fixed);
        tree
    }

    // Plan Task 3.6, item 6: a subtree read the defaults in every browser.
    #[test]
    fn every_trait_told_is_in_the_environment_but_for_the_pages_own() {
        let all = json!({
            "dark": true, "reduced": true, "contrast": true, "coarse": true,
            "width": 390, "area": [390, 844],
        });
        let tree = told(all.clone(), json!({}));
        assert_eq!(tree.environment(&keys::COLOR_SCHEME), ColorScheme::Dark);
        assert_eq!(tree.environment(&keys::REDUCED_MOTION), MotionPreference::Reduced);
        assert_eq!(tree.environment(&keys::CONTRAST), Contrast::High);
        assert_eq!(tree.environment(&keys::POINTER), PointerPrecision::Coarse);
        assert_eq!(tree.environment(&keys::WINDOW_WIDTH), 390);
        assert_eq!(tree.environment(&keys::SIZE_CLASS), SizeClasses::of(390, 844));

        let own = json!({
            "dark": false, "reduced": false, "contrast": false, "coarse": false,
            "width": 1024, "area": [840, 600],
        });
        let tree = told(all, own);
        assert_eq!(tree.root_environment().names().count(), 0, "the page's own stay");
    }

    #[test]
    fn a_size_class_crosses_as_a_length_of_it() {
        for class in [SizeClass::Compact, SizeClass::Medium, SizeClass::Expanded] {
            assert_eq!(SizeClass::of(length(class)), class);
        }
    }

    // OWED (web-hosts): a session's tree had the default language on every page.
    #[test]
    fn a_place_is_in_the_environment_of_the_tree_that_goes_on_there() {
        let mut tree = ComponentTree::new(Empty);
        let place = json!({ "locale": "ar", "dir": "rtl", "provided": { "dark": true }, "platform": "macOS" });
        let place: WirePlace = serde_json::from_value(place).unwrap();
        place.tell(&mut tree);
        assert_eq!(tree.environment(&keys::LOCALE).tag(), "ar");
        assert!(tree.environment(&keys::LAYOUT_DIRECTION).is_rtl());
        assert_eq!(tree.environment(&keys::COLOR_SCHEME), ColorScheme::Dark);

        let mut tree = ComponentTree::new(Empty);
        WirePlace::default().tell(&mut tree);
        assert_eq!(tree.root_environment().names().count(), 0, "nothing is known of it");
    }

    // Review of the Live session's place: it comes from a client, and had no
    // bound.
    #[test]
    fn a_language_that_is_no_tag_counts_as_absent() {
        let locale = |tag: &str| {
            let mut tree = ComponentTree::new(Empty);
            let place = WirePlace { locale: Some(tag.to_owned()), ..WirePlace::default() };
            place.tell(&mut tree);
            tree.root_environment().names().count()
        };
        for tag in ["ar", "zh-Hant-TW", "de_AT", "a".repeat(255).as_str()] {
            assert_eq!(locale(tag), 1, "{tag}");
        }
        for tag in ["", "ar\nx", "ar x", "d\u{e9}", "de/../x", "a".repeat(256).as_str()] {
            assert_eq!(locale(tag), 0, "{tag:?}");
        }
    }
}

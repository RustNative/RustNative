//! The place a component goes on in, read from its environment and given to
//! the tree on the other side: what [`WirePlace`] and [`WireTraits`] do with
//! this module's [`ComponentContext`] and [`ComponentTree`].

use super::{ComponentContext, ComponentTree};
use crate::environment::{
    ColorScheme, Contrast, EnvKey, EnvValue, Locale, PointerPrecision, SizeClass, SizeClasses, keys,
};
use crate::layout::LayoutDirection;
use crate::wire::{WirePlace, WireTraits};
use crate::{Idioms, MotionPreference};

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

    /// Gives `tree` what its browser is like, once it has taken the page's
    /// markup over: `traits`, and the idioms of the platform the browser named.
    /// What the page provides stays.
    pub fn tell_browser(&self, tree: &mut ComponentTree, traits: &WireTraits) {
        traits.tell(tree, &self.provided);
        let idioms = self.platform.as_deref().map(Idioms::of);
        WireTraits { idioms, ..WireTraits::default() }.tell(tree, &self.provided);
    }
}

/// Whether `text` can be a language's tag. Each component that renders copies
/// the tag, and each message shown looks through it: a long one would make all
/// of a session dear.
fn is_tag(text: &str) -> bool {
    (1..=255).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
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
            idioms: context.provided_env(&keys::IDIOMS),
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
        set(tree, &keys::IDIOMS, self.idioms, fixed.idioms, |idioms| idioms);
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
            "width": 390, "area": [390, 844], "idioms": Idioms::macos(),
        });
        let tree = told(all.clone(), json!({}));
        assert_eq!(tree.environment(&keys::COLOR_SCHEME), ColorScheme::Dark);
        assert_eq!(tree.environment(&keys::REDUCED_MOTION), MotionPreference::Reduced);
        assert_eq!(tree.environment(&keys::CONTRAST), Contrast::High);
        assert_eq!(tree.environment(&keys::POINTER), PointerPrecision::Coarse);
        assert_eq!(tree.environment(&keys::WINDOW_WIDTH), 390);
        assert_eq!(tree.environment(&keys::SIZE_CLASS), SizeClasses::of(390, 844));
        assert_eq!(tree.environment(&keys::IDIOMS), Idioms::macos());

        let own = json!({
            "dark": false, "reduced": false, "contrast": false, "coarse": false,
            "width": 1024, "area": [840, 600], "idioms": Idioms::windows(),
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

    // Review of the components, 9: nothing read the platform the page sent.
    #[test]
    fn a_browsers_idioms_come_after_its_first_view_but_for_the_pages_own() {
        let idioms = |provided: serde_json::Value| {
            let mut tree = ComponentTree::new(Empty);
            let place = json!({ "provided": provided, "platform": "macOS" });
            let place: WirePlace = serde_json::from_value(place).unwrap();
            place.tell(&mut tree);
            let first = tree.environment(&keys::IDIOMS);
            place.tell_browser(&mut tree, &WireTraits::default());
            (first, tree.environment(&keys::IDIOMS))
        };
        let (windows, macos) = (Idioms::windows(), Idioms::macos());
        assert_eq!(idioms(json!({})), (windows, macos), "the first view is the server's");
        assert_eq!(idioms(json!({ "idioms": windows })), (windows, windows), "the page's own");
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

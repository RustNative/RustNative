//! What the person's browser is like, as the components of a WebAssembly
//! subtree read it from their environment.
//!
//! A page is rendered before any browser is known, so a server assumes one: a
//! light scheme, ordinary contrast, full motion, a fine pointer, a window
//! 1024 wide. A subtree's first view assumes the same, or it would not be the
//! server's markup; the runtime (`traits` in `rn-wasm.js`) tells it the real
//! ones as soon as it has taken the markup over, and again at each change.
//! What the page itself provides around the subtree stays.

use rustnative_core::environment::{ColorScheme, Contrast, PointerPrecision, SizeClass};
use rustnative_core::{
    Capability, ComponentContext, ComponentTree, EnvKey, EnvValue, MotionPreference,
    PlatformCapabilities, SizeClasses, keys,
};
use serde::{Deserialize, Serialize};

/// The traits that are known. From a page: those it provides around the
/// subtree. From the runtime: all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Traits {
    #[serde(skip_serializing_if = "Option::is_none")]
    dark: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reduced: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contrast: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coarse: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    /// A width and a height of the window's size classes.
    #[serde(skip_serializing_if = "Option::is_none")]
    area: Option<(u32, u32)>,
    /// Whether the page may use the clipboard, and has a storage. Never from a
    /// page: what a module can do is the browser's to say.
    #[serde(skip_serializing_if = "Option::is_none")]
    clipboard: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage: Option<bool>,
}

/// The shortest length of `class`.
const fn length(class: SizeClass) -> u32 {
    match class {
        SizeClass::Compact => 0,
        SizeClass::Medium => 600,
        SizeClass::Expanded => 840,
    }
}

impl Traits {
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
            clipboard: None,
            storage: None,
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
        if self.clipboard.is_some() || self.storage.is_some() {
            let lacks = |capability| match capability {
                Capability::Clipboard => self.clipboard == Some(false),
                Capability::Storage => self.storage == Some(false),
                _ => false,
            };
            let has = capabilities().iter().filter(|it| !lacks(*it)).collect::<Vec<_>>();
            tree.set_environment(&keys::CAPABILITIES, PlatformCapabilities::new(has));
        }
    }
}

/// What a component of a module can do in a browser that offers it: its three
/// services, its input, and what it draws. The rest of what the Web realizes
/// ([`crate::capabilities`]) a client component's effects do, and the page.
#[must_use]
pub fn capabilities() -> PlatformCapabilities {
    PlatformCapabilities::new([
        Capability::Http,
        Capability::Storage,
        Capability::Clipboard,
        Capability::Hover,
        Capability::Cursors,
        Capability::Touch,
        Capability::Pen,
        Capability::Ime,
        Capability::RightToLeft,
        Capability::HostTraits,
        Capability::CustomDrawing,
    ])
}

#[cfg(test)]
mod tests {
    use rustnative_core::{Component, Event, Node};
    use serde_json::json;

    use super::*;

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
            [told, fixed].map(|traits| serde_json::from_value::<Traits>(traits).unwrap());
        told.tell(&mut tree, &fixed);
        tree
    }

    // Plan Task 3.6, item 6: a subtree read the defaults in every browser.
    #[test]
    fn every_trait_told_is_in_the_environment_but_for_the_pages_own() {
        let all = json!({
            "dark": true, "reduced": true, "contrast": true, "coarse": true,
            "width": 390, "area": [390, 844], "clipboard": false, "storage": true,
        });
        let tree = told(all.clone(), json!({}));
        assert_eq!(tree.environment(&keys::COLOR_SCHEME), ColorScheme::Dark);
        assert_eq!(tree.environment(&keys::REDUCED_MOTION), MotionPreference::Reduced);
        assert_eq!(tree.environment(&keys::CONTRAST), Contrast::High);
        assert_eq!(tree.environment(&keys::POINTER), PointerPrecision::Coarse);
        assert_eq!(tree.environment(&keys::WINDOW_WIDTH), 390);
        assert_eq!(tree.environment(&keys::SIZE_CLASS), SizeClasses::of(390, 844));
        let can = tree.environment(&keys::CAPABILITIES);
        assert!(can.supports(Capability::Storage) && !can.supports(Capability::Clipboard));

        let own = json!({
            "dark": false, "reduced": false, "contrast": false, "coarse": false,
            "width": 1024, "area": [840, 600],
        });
        let tree = told(all, own);
        let given: Vec<_> = tree.root_environment().names().collect();
        assert_eq!(given, [keys::CAPABILITIES.name()], "the page's own stay");
    }

    #[test]
    fn a_size_class_crosses_as_a_length_of_it() {
        for class in [SizeClass::Compact, SizeClass::Medium, SizeClass::Expanded] {
            assert_eq!(SizeClass::of(length(class)), class);
        }
    }
}

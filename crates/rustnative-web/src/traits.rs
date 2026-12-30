//! What a component of a WebAssembly module can do in the person's browser.
//! What the browser is like, a session is told too:
//! [`rustnative_core::wire::WireTraits`].

use rustnative_core::{Capability, ComponentTree, PlatformCapabilities, keys};
use serde::Deserialize;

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

/// What the browser offers a module's component, as the runtime tells it
/// beside its traits (`traits` in `rn-wasm.js`).
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub struct Offers {
    /// Whether the page may use the clipboard.
    clipboard: Option<bool>,
    /// Whether it has a storage.
    storage: Option<bool>,
}

impl Offers {
    /// Gives `tree` what a module can do here.
    pub fn tell(self, tree: &mut ComponentTree) {
        if self.clipboard.is_none() && self.storage.is_none() {
            return;
        }
        let lacks = |capability| match capability {
            Capability::Clipboard => self.clipboard == Some(false),
            Capability::Storage => self.storage == Some(false),
            _ => false,
        };
        let has = capabilities().iter().filter(|it| !lacks(*it)).collect::<Vec<_>>();
        tree.set_environment(&keys::CAPABILITIES, PlatformCapabilities::new(has));
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::{Component, Event, Node};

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

    // Plan Task 3.6, item 6
    #[test]
    fn a_module_can_do_what_its_browser_offers() {
        let mut tree = ComponentTree::new(Empty);
        let told = serde_json::json!({ "dark": true, "clipboard": false, "storage": true });
        serde_json::from_value::<Offers>(told).unwrap().tell(&mut tree);
        let can = tree.environment(&keys::CAPABILITIES);
        assert!(can.supports(Capability::Storage) && !can.supports(Capability::Clipboard));
    }
}

//! Render modes in the browser (`C07-1`, `C33`): a subtree held on the
//! server — its events go there over a WebSocket, and the trees it renders
//! come back and are patched in — and `Auto`, which is held on the server
//! until the browser has the component's client module, then runs it there,
//! from the server session's last state.
//!
//! [`Live`] is the component a page puts where such a subtree goes. It
//! renders the component on the server for the page's first bytes and
//! registers it as a live island; the runtime connects to `url`, where the
//! application serves the component's sessions (`rustnative-sync`'s
//! `LiveServer`, with [`encode`] as its browser encoding).
//!
//! | Mode | How |
//! |---|---|
//! | static | render the component in the page; no island |
//! | server-interactive | [`LiveProps::server`] |
//! | client-interactive | a client component (`#[client]`), [`crate::Client`] |
//! | auto | [`LiveProps::auto`] |

use std::collections::HashMap;
use std::sync::Arc;

use rustnative_core::wire::{ComponentNames, WirePlace, session_capabilities};
use rustnative_core::{Component, ComponentContext, ComponentId, Event, Node, keys};
use serde::Serialize;
use serde_json::{Value, json};

use crate::client::{Client, ClientLogic, ClientModule, Island, IslandKind, ServerRender};
use crate::css::StyleSheet;
use crate::dom::{Marks, Realizer};
use crate::image::{ImageFiles, ImageStore};

/// The query parameter that names a live part at its page's own address.
pub const PART: &str = "_rn_live";

/// A live subtree: the component, its initial props, where its sessions
/// are served, and the client module that takes over in `Auto` mode.
pub struct LiveProps<C: Component> {
    /// The WebSocket path of its sessions (`/_rn/live/notes`), or `?_rn_live=`
    /// and a name for one at the address of the page itself ([`Self::here`]).
    pub url: String,
    /// The component's props: the page's first paint. A new session starts
    /// from `LiveApp::root(None)`, not from these. In `Auto` mode the browser
    /// has them, all of them and readable, as the client module's start until
    /// the session sends its own state, so the server never trusts them; for a
    /// component held on the server they stay there (`L7-F8`).
    pub props: C::Props,
    /// In `Auto` mode, the client module that takes over.
    pub then: Option<&'static ClientModule>,
}

impl<C: Component> Clone for LiveProps<C> {
    fn clone(&self) -> Self {
        Self { url: self.url.clone(), props: self.props.clone(), then: self.then }
    }
}

impl<C: Component> PartialEq for LiveProps<C> {
    fn eq(&self, other: &Self) -> bool {
        self.url == other.url
            && self.props == other.props
            && self.then.map(|m| m.name) == other.then.map(|m| m.name)
    }
}

impl<C: Component> LiveProps<C> {
    /// Server-interactive, with its sessions at the page's own address, by
    /// `name` (`rustnative_sync::live::LiveRoute::live` on the page's route):
    /// it is served to whoever gets the page, and the page's middleware and
    /// guard say who that is. This is the way for a part of a page that is not
    /// everybody's.
    pub fn here(name: &str, props: C::Props) -> Self {
        Self::server(format!("?{PART}={name}"), props)
    }

    /// Server-interactive: held on the server for as long as the page is
    /// open. Who is served at `url` is said where it is mounted.
    pub fn server(url: impl Into<String>, props: C::Props) -> Self {
        Self { url: url.into(), props, then: None }
    }
}

impl<S: ClientLogic> LiveProps<Client<S>> {
    /// `Auto`, with its sessions at the page's own address, as
    /// [`LiveProps::here`].
    ///
    /// Once the client module runs, the state is the browser's: it stays on the
    /// screen when the person may not get the page any more.
    pub fn auto_here(name: &str, state: S) -> Self {
        Self::auto(format!("?{PART}={name}"), state)
    }

    /// `Auto`: held on the server until the browser has the client module,
    /// then run in the browser from the session's last state.
    pub fn auto(url: impl Into<String>, state: S) -> Self {
        Self { url: url.into(), props: state, then: Some(S::MODULE) }
    }
}

/// See the [module documentation](self).
pub struct Live<C: Component> {
    props: LiveProps<C>,
}

impl<C: Component> Component for Live<C>
where
    C::Props: Serialize,
{
    type Props = LiveProps<C>;
    type Message = ();

    fn new(props: LiveProps<C>) -> Self {
        Self { props }
    }

    fn props(&self) -> &LiveProps<C> {
        &self.props
    }

    fn set_props(&mut self, props: LiveProps<C>) {
        self.props = props;
    }

    fn view(&self) -> Node {
        Node::column("live", [])
    }

    fn update(&mut self, _: Event) {}

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let page = context.services().extension::<ServerRender>();
        // On a page, with what its session can do, or the first frame would
        // change it before the person's eyes. Elsewhere no session follows.
        if page.is_some() {
            context.provide_env(&keys::CAPABILITIES, session_capabilities());
        }
        // What takes this markup over does not know the reader's keys, so
        // both name none's.
        context.provide_env(&keys::KEY_NAMES, rustnative_core::KeyNames::Other);
        let node = context.child_with_props::<C, _>("live", self.props.props.clone(), C::new);
        if let Some(render) = page {
            let env = WirePlace::of(context);
            // Only a client module starts from them.
            let state = self
                .props
                .then
                .map_or(Ok(Value::Null), |_| serde_json::to_value(&self.props.props));
            // At the page's own address: a session is of the page with its
            // query, as the components in it read it.
            let url = &self.props.url;
            let part = url.strip_prefix('?');
            // Asked for only here: it marks the component dynamic.
            let here = part.and_then(|part| Some((part, crate::request::request(context)?)));
            let url = match here {
                Some((part, page)) if page.query.is_empty() => {
                    format!("{}?{part}", on_this_site(&page.path))
                }
                Some((part, page)) => {
                    format!("{}?{}&{part}", on_this_site(&page.path), page.query)
                }
                None => url.clone(),
            };
            if let (Some(owner), Ok(state)) = (node.id().owner(), state) {
                render.register(Island {
                    owner,
                    placed_by: Some(context.id()),
                    kind: IslandKind::Live { url, then: self.props.then, env },
                    state,
                    persist: false,
                });
            }
        }
        node
    }
}

/// `path` as an address on this site. A path comes as it was sent, and as an
/// address `//host` is another host's. A browser reads `\` as `/` there, and
/// passes over tabs and line breaks. The routes pass over repeated slashes, so
/// the page is the same.
fn on_this_site(path: &str) -> String {
    let below = path.trim_start_matches(|c: char| matches!(c, '/' | '\\') || c <= ' ');
    format!("/{below}")
}

/// Where the images one browser is shown by a live session are served from:
/// the application's image store, which keeps the ones of the last frame for
/// as long as this lives.
#[derive(Clone)]
pub struct LiveImages {
    store: Arc<ImageStore>,
    assets: String,
    invite: Arc<dyn Fn(&str) + Send + Sync>,
    shown: Vec<ImageFiles>,
}

impl std::fmt::Debug for LiveImages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveImages").field("shown", &self.shown).finish_non_exhaustive()
    }
}

impl LiveImages {
    /// Images served from `store`, with addresses below `assets`
    /// (`/_rn/`), as the application's pages have them. `invite` is told the
    /// name (`ImageStore::find`) of each image a frame names that the one
    /// before did not: the browser asks for it because the server told it to.
    #[must_use]
    pub fn new(
        store: Arc<ImageStore>,
        assets: String,
        invite: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Self {
        Self { store, assets, invite, shown: Vec::new() }
    }

    /// A frame shows `shown`. The one before held its own until now, so an
    /// image in both stayed in the store.
    fn show(&mut self, shown: Vec<ImageFiles>) {
        let before = std::mem::replace(&mut self.shown, shown);
        for new in self.shown.iter().filter(|it| before.iter().all(|old| old.name != it.name)) {
            (self.invite)(&new.name);
        }
    }
}

/// A live session's tree as the browser patches it: its elements and the
/// rules they need. `names` are what the page calls the components in it
/// (`ComponentTree::component_names`, `ComponentNames::after`): events name
/// their targets by them (`WireKeys::named`). `options` are what the browser
/// said when it connected: the island's id `scope` (`i0-`) and how its parent
/// lays it out (`flow`). An image, drawn on a canvas or a node of its own, is
/// named by its address in `images`, as the page names it; without them, and
/// where the store has no room for it, the element carries it.
///
/// Migration (2026-12): `names` and `images` are new. Give the default names
/// where no page rendered the tree before, and `None` where no application
/// serves its images.
#[must_use]
pub fn encode(
    view: &Node,
    names: &ComponentNames,
    options: &Value,
    images: Option<&mut LiveImages>,
) -> Value {
    let scope = options.get("scope").and_then(Value::as_str).unwrap_or_default();
    let flow = options.get("flow").unwrap_or(&Value::Null);
    let mut sheet = StyleSheet::new();
    let marks = Marks {
        images: images.as_ref().map(|it| (Arc::clone(&it.store), it.assets.clone())),
        names: HashMap::from([(ComponentId::ROOT, names.clone())]),
        ..Marks::default()
    };
    let mut realizer = Realizer::with_marks(&mut sheet, scope, view, &marks);
    let element = realizer.island(view, flow);
    let shown = realizer.image_files();
    if let Some(images) = images {
        images.show(shown);
    }
    json!({ "element": element, "rules": sheet.entries() })
}

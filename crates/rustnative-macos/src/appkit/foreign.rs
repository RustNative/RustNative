//! Views that the framework did not write, as leaves of the tree, and the
//! system's own content built on them (`rustnative_apple::content`).
//!
//! | Host content | View |
//! |---|---|
//! | Web | `WKWebView` |
//! | Media | `AVPlayerView`, with the system's controls |
//! | Camera | a view of the camera's own layer, once the person lets the application use it |

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol as _};
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{NSColor, NSControl, NSView};
use objc2_foundation::NSRect;
use objc2_quartz_core::CALayer;
use rustnative_apple::content::{self, Camera, Page, Player};
use rustnative_apple::foreign::{Factories, NoView};
use rustnative_apple::framework;
use rustnative_core::{HostContent, NodeId, Size, UiThread};

use crate::{Error, NativeContext};

thread_local! {
    static FACTORIES: Factories<NSView> = Factories::default();
}

/// Has `create` make the view of every foreign node of `kind`
/// ([`rustnative_core::Node::foreign`]). `preferred` is the view's natural
/// size, which layout uses where the node does not fix one. `create` runs as
/// the node is first shown, and returns `None` if it could not make one.
///
/// Tab stops at the node, and goes through the views in it, if its
/// accessibility says that it is focusable.
///
/// A view that the application keeps too outlives its node, and can be given
/// to another.
///
/// ```ignore
/// register_foreign(application.ui_thread(), "colour", Size::new(48, 32), |main| {
///     Some(Retained::into_super(Retained::into_super(NSColorWell::new(main))))
/// });
/// ```
pub fn register_foreign(
    _ui: &UiThread,
    kind: impl Into<String>,
    preferred: Size,
    create: impl Fn(MainThreadMarker) -> Option<Retained<NSView>> + 'static,
) {
    FACTORIES.with(|factories| factories.register(kind.into(), preferred, create));
}

/// What a view of the system's own content needs as long as it is there.
#[derive(Debug)]
enum Hosted {
    Page { _page: Page },
    Player { _player: Player },
    Camera { _camera: Camera },
}

/// A view that the framework did not write.
#[derive(Debug)]
pub(crate) struct Foreign {
    pub(crate) view: Retained<NSView>,
    pub(crate) kind: String,
    _hosted: Option<Hosted>,
}

/// The natural size of a foreign kind, if it is known.
pub(crate) fn preferred_size(kind: &str) -> Option<Size> {
    FACTORIES
        .with(|factories| factories.preferred(kind))
        .or_else(|| HostContent::from_kind(kind).map(|content| content::preferred_size(&content)))
}

/// Makes the view for a node of `kind`. A factory of the application's for the
/// exact kind comes before the system's own content.
pub(crate) fn create(kind: &str, node: NodeId, main: MainThreadMarker) -> Result<Foreign, Error> {
    let made = match FACTORIES.with(|factories| factories.create(kind, main)) {
        Some(made) => made.map(|view| (view, None)),
        None => match HostContent::from_kind(kind) {
            Some(content) => hosted(&content, main).map(|(view, hosted)| (view, Some(hosted))),
            None => Err(NoView::because("no factory is registered")),
        },
    };
    made.map(|(view, hosted)| Foreign { view, kind: kind.to_owned(), _hosted: hosted }).map_err(
        |refused| Error::ForeignUnavailable {
            kind: kind.to_owned(),
            reason: refused.reason(),
            context: NativeContext::none().with_node(node),
        },
    )
}

fn hosted(
    content: &HostContent,
    main: MainThreadMarker,
) -> Result<(Retained<NSView>, Hosted), NoView> {
    const NO_VIEW: NoView = NoView::because("the system made no view for it");
    match content {
        HostContent::Web { url } => {
            // What a test's pages store is not the person's to keep.
            let page = Page::open(url, !cfg!(test), main)?;
            let view = page.view().clone().downcast::<NSView>().map_err(|_| NO_VIEW)?;
            Ok((view, Hosted::Page { _page: page }))
        }
        HostContent::Media { source } => {
            let player = Player::open(source, main)?;
            let class = framework::class("AVKit", c"AVPlayerView").ok_or(NO_VIEW)?;
            // SAFETY: a view made by its own constructor on the main thread,
            // and given a player.
            let view: Retained<AnyObject> = unsafe {
                let view: Retained<AnyObject> = msg_send![class, new];
                let () = msg_send![&view, setPlayer: &**player.player()];
                view
            };
            let view = view.downcast::<NSView>().map_err(|_| NO_VIEW)?;
            Ok((view, Hosted::Player { _player: player }))
        }
        HostContent::Camera { device } => {
            let camera = Camera::new(main)?;
            let view = NSView::initWithFrame(main.alloc(), NSRect::ZERO);
            // SAFETY: a preview layer is a layer. (Its class cannot be asked:
            // it answers in a way that `objc2` does not read.)
            let layer: Retained<CALayer> =
                unsafe { Retained::cast_unchecked(camera.layer().clone()) };
            layer.setBackgroundColor(Some(&NSColor::blackColor().CGColor()));
            // In this order the layer is the view's to place, and not to draw.
            view.setLayer(Some(&layer));
            view.setWantsLayer(true);
            // A test would turn the person's camera on.
            if !cfg!(test) {
                camera.start(*device);
            }
            Ok((view, Hosted::Camera { _camera: camera }))
        }
    }
}

/// Whether `view` is a web page, which goes among its links by itself.
pub(crate) fn is_page(view: &NSView) -> bool {
    AnyClass::get(c"WKWebView").is_some_and(|class| view.isKindOfClass(class))
}

/// The views in `view`, itself included, that Tab goes to, in order, and the
/// one that has the keyboard `now`: a view may have it from a click alone.
pub(crate) fn key_views(view: &NSView, now: Option<&NSView>) -> Vec<Retained<NSView>> {
    fn add(view: &NSView, now: Option<&NSView>, found: &mut Vec<Retained<NSView>>) {
        if view.canBecomeKeyView() || now.is_some_and(|now| std::ptr::eq(now, view)) {
            found.push(objc2::Message::retain(view));
            // What a page or a control is made of (the editor that a field is
            // written in) is its own.
            if is_page(view) || view.downcast_ref::<NSControl>().is_some() {
                return;
            }
        }
        for child in view.subviews() {
            add(&child, now, found);
        }
    }
    let mut found = Vec::new();
    add(view, now, &mut found);
    found
}

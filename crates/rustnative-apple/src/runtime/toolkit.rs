//! What a backend supplies: its views, its windows, and its loop.

use std::cell::RefCell;
use std::rc::Rc;
use std::thread::LocalKey;

use objc2::MainThreadMarker;
use rustnative_core::{
    ClipboardAction, Color, DrawList, IntrinsicMeasurer, LayoutDirection, NodeId, Rect, Scalar,
    ScrollOffset, Size, Theme, TreeNode, VirtualElement, WindowId, WindowPresentation,
};

use super::{
    Backend, Described, Exposed, HostTraits, Objects, Registry, Tables, WindowRuntime, WindowSpec,
    Work,
};
use crate::Error;

/// Where a backend keeps the one that runs on the main thread: a
/// `thread_local!` of its own, since a generic function cannot hold one.
pub type Slot<T> = LocalKey<RefCell<Option<Rc<Backend<T>>>>>;

/// How a node is to look, apart from its content.
#[derive(Debug, Clone, Copy)]
pub struct Painted<'a> {
    /// The theme the node's style is resolved against.
    pub theme: &'a Theme,
    /// The theme that stands for the system's own look: what a node resolves
    /// to the same in both is left to the system.
    pub baseline: &'a Theme,
    /// The opacity to draw it at now.
    pub opacity: Scalar,
    /// The text colour an animation has reached.
    pub foreground: Option<Color>,
    /// The background an animation has reached.
    pub background: Option<Color>,
}

/// A toolkit of retained views that the caller places.
///
/// One value serves a whole run. Its methods take `&self`, so a callback that
/// the toolkit makes while one of them runs finds nothing borrowed; it posts
/// its work, which waits (`runtime::post`).
pub trait Toolkit: Sized + 'static {
    /// The backend's name, as errors and the inspector say it.
    const NAME: &'static str;

    /// A view that holds the views of a container's children.
    type Container: Clone;
    /// What realizes one node.
    type Object;
    /// A window.
    type Window;
    /// What has the keyboard, and what is selected in it: what a render
    /// takes note of and gives back.
    type Focus;
    /// What measures text and controls for a layout pass.
    type Measurer<'a>: IntrinsicMeasurer
    where
        Self: 'a;
    /// What draws frames while it is held.
    type Frames;
    /// Work only this toolkit has.
    type Work;
    /// What the inspector's overlay is drawn in.
    type Overlay;

    /// Where the running backend is kept.
    fn slot() -> &'static Slot<Self>;
    /// Proof of the main thread.
    fn main(&self) -> MainThreadMarker;

    /// Holds the thread in the system's loop until [`Self::stop_loop`].
    fn run_loop(&self);
    /// Ends [`Self::run_loop`] soon.
    fn stop_loop(&self);

    /// Makes what realizes `node` in `window`, showing its content.
    ///
    /// # Errors
    ///
    /// The view could not be made.
    fn create(&self, node: &TreeNode, window: WindowId) -> Result<Self::Object, Error>;
    /// Whether `object` can no longer realize `node`.
    fn needs_replacement(&self, object: &Self::Object, node: &TreeNode) -> bool;
    /// Whether another row of a virtual list may take `object` over.
    fn is_reusable(&self, object: &Self::Object) -> bool;
    /// Shows `node`'s content (its text, value, and choices). What the view
    /// says about it is not the person's doing and is not reported.
    fn update(&self, object: &Self::Object, node: &TreeNode);
    /// Shows `node`'s style, visibility, and whether it can be used.
    fn paint(&self, object: &mut Self::Object, node: &TreeNode, painted: Painted<'_>);
    /// Shows only an opacity, as an animation reaches it.
    fn set_opacity(&self, object: &Self::Object, opacity: Scalar);

    /// Where `object`'s children go, if it is a container.
    fn container(&self, object: &Self::Object) -> Option<Self::Container>;
    /// Puts `object` into `container`, in front of what is there.
    fn attach(&self, container: &Self::Container, object: &Self::Object);
    /// Takes `object` out of its container.
    fn detach(&self, object: &Self::Object);
    /// Whether `object` is directly in `container`.
    fn is_in(&self, container: &Self::Container, object: &Self::Object) -> bool;
    /// Puts the objects of `container` into this order.
    fn arrange(&self, container: &Self::Container, objects: &[&Self::Object]);
    /// A number that names a container for as long as it lives.
    fn container_key(&self, container: &Self::Container) -> usize;
    /// Places `object` at `rect` in its container.
    fn place(&self, object: &Self::Object, rect: Rect);
    /// Has `object` and what it is made of read in `direction`.
    fn turn(&self, object: &Self::Object, direction: LayoutDirection);
    /// The size of what the root node is placed in, if it has one yet.
    fn size_of(&self, root: &Self::Container) -> Option<Size>;
    /// Gives the content that `object` scrolls its size: `size`, or as much
    /// as shows of it where that is more. Right to left, what is in it is
    /// placed from the right end of the larger of `size` and `object` itself.
    fn set_content(&self, object: &Self::Object, size: Size);
    /// How far `object`'s content is scrolled from its start: its left end,
    /// or its right one where it reads from right to left.
    fn scroll_offset(&self, object: &Self::Object) -> ScrollOffset;
    /// Scrolls `object`'s content to `offset` from its start, or as far as it
    /// goes, at once.
    fn scroll_to(&self, object: &Self::Object, offset: ScrollOffset);

    /// The measurer of a layout pass.
    fn measurer(&self) -> Self::Measurer<'_>;
    /// Forgets what was measured: the fonts or the theme changed.
    fn forget_measurements(&self);
    /// Takes the text scale explicit fonts are multiplied by. Returns whether
    /// it is another than before.
    fn set_text_scale(&self, scale: Scalar) -> bool;

    /// What has the keyboard in the window of `root`.
    fn focus(&self, root: &Self::Container) -> Option<Self::Focus>;
    /// The node `focus` is in.
    fn focus_node(&self, focus: &Self::Focus, objects: &Objects<Self>) -> Option<NodeId>;
    /// Gives the keyboard back to `node`, which had it as `focus` says,
    /// unless something else has it by now.
    fn restore_focus(
        &self,
        root: &Self::Container,
        focus: Self::Focus,
        node: NodeId,
        objects: &Objects<Self>,
    );
    /// Moves the keyboard on from `focus` within `object`, if that is of
    /// several parts and has another one to go to. Whether it moved.
    fn tab_inside(&self, _focus: &Self::Focus, _object: &Self::Object, _backwards: bool) -> bool {
        false
    }
    /// Whether Tab is for what has the keyboard as `focus` says to hear: a web
    /// page goes among its own links, and asks for the next view at its end.
    fn hears_tab(&self, _focus: &Self::Focus) -> bool {
        false
    }
    /// Gives the keyboard to what comes after all that is in `root`, or before
    /// it, where the window has more than that. Whether there is something.
    fn leave(&self, _root: &Self::Container, _backwards: bool) -> bool {
        false
    }
    /// Gives `object` the keyboard; whether it took it.
    fn take_focus(&self, object: &Self::Object) -> bool;
    /// Takes the keyboard from whatever has it in the window of `root`.
    fn clear_focus(&self, root: &Self::Container);
    /// Whether the person reaches `node`, which `object` realizes, with Tab,
    /// by the system's setting.
    fn is_tab_stop(&self, object: &Self::Object, node: &TreeNode) -> bool;
    /// Whether what has the keyboard as `focus` says edits its own text.
    fn is_native_text(&self, focus: &Self::Focus) -> bool;
    /// Ends what is being composed in the window of `root`.
    fn end_composition(&self, root: &Self::Container);
    /// Where the caret of the drawn text `object` is, for an input method's
    /// window.
    fn set_caret(&self, object: &Self::Object, area: Rect);
    /// What was typed into the drawn text `object` is no longer what is
    /// before its caret.
    fn forget_typed(&self, object: &Self::Object);
    /// What has the keyboard tells what a person typed that it holds back
    /// until they are done: a number.
    fn settle(&self, focus: &Self::Focus);
    /// What the clipboard holds to paste.
    fn pasted(&self) -> ClipboardAction;

    /// The node whose view is the deepest at `at` in `root`.
    fn hit(
        &self,
        root: &Self::Container,
        at: (f64, f64),
        objects: &Objects<Self>,
    ) -> Option<NodeId>;
    /// `at` in `root`, in `object`'s own coordinates.
    fn local(&self, root: &Self::Container, object: &Self::Object, at: (f64, f64)) -> (f64, f64);

    /// Tells assistive technology of `object` what changed from `previous`
    /// to `next`.
    fn expose(
        &self,
        object: &Self::Object,
        node: &TreeNode,
        previous: Option<&Exposed>,
        next: &Exposed,
        objects: &Objects<Self>,
    );
    /// Gives `object` its declared elements, which no view realizes.
    fn expose_elements(
        &self,
        object: &Self::Object,
        node: &TreeNode,
        elements: &[VirtualElement],
        window: WindowId,
    );
    /// Has assistive technology say `text`, at once if `assertive`.
    fn announce(&self, object: &Self::Object, text: &str, assertive: bool);

    /// Opens the window `id`, not shown yet, and what its root is placed in.
    ///
    /// # Errors
    ///
    /// The window could not be made.
    fn open(
        registry: &mut Registry<Self>,
        id: WindowId,
        spec: &WindowSpec,
    ) -> Result<(Self::Window, Self::Container), Error>;
    /// Shows the window `id`, whose first tree is in it.
    fn show(registry: &mut Registry<Self>, id: WindowId);
    /// Closes a window that has left the registry.
    fn close(registry: &mut Registry<Self>, runtime: WindowRuntime<Self>);
    /// How `window` is presented.
    fn presentation(&self, window: &Self::Window) -> WindowPresentation;
    /// Calls for a frame (`Work::Frame`) as often as the display of `root`
    /// draws one.
    fn frames(&self, root: &Self::Container, window: WindowId) -> Self::Frames;

    /// The system's settings now.
    fn host_traits(&self) -> HostTraits;
    /// Does work only this toolkit has.
    ///
    /// # Errors
    ///
    /// The work failed in a way the run cannot go on after.
    fn handle(registry: &mut Registry<Self>, work: Self::Work) -> Result<(), Error>;
    /// The window a piece of this toolkit's work is for.
    fn window_of(work: &Self::Work) -> Option<WindowId>;
    /// What `object` is, for the inspector.
    fn describe(&self, object: &Self::Object) -> Described;
    /// Where `object` is in `root`, from its top left.
    fn rect_within(&self, root: &Self::Container, object: &Self::Object) -> Option<Rect>;
    /// What this backend can do.
    fn tables(&self) -> Tables;
    /// Draws `list` over all that is in `root`, in `shown` if that is there.
    /// What is under it is used as without it.
    fn show_overlay(
        &self,
        root: &Self::Container,
        shown: Option<&Self::Overlay>,
        list: &DrawList,
    ) -> Self::Overlay;
    /// Takes the overlay away.
    fn hide_overlay(&self, overlay: &Self::Overlay);
    /// The windows follow the application again: menus, and what it asked of
    /// the system's surfaces.
    fn synced(registry: &mut Registry<Self>);
    /// The person's own change of a field that no component has heard of yet.
    fn next_typed(&self) -> Option<Work<Self>>;
    /// The run is over: gives back what the toolkit holds of the process.
    fn release(&self);
}

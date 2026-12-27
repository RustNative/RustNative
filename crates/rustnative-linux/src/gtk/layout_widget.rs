//! `RnLayout`: the framework's container widget.
//!
//! GTK's own containers (`GtkBox`, `GtkGrid`) run GTK's layout. This
//! framework's layout is its own — the portable engine in
//! `rustnative_core::layout`, the same on every backend — so a container
//! here is a widget that *places* its children rather than arranging them:
//! the renderer computes every rectangle and hands each child its
//! rectangle ([`RnLayout::place`]), and `size_allocate` gives each child
//! exactly that. This is the GTK form of the Windows backend positioning
//! child `HWND`s with `SetWindowPos`.
//!
//! A container never asks for space of its own (its parent's rectangle
//! for it is final), except the content of a scroll container, which
//! reports its content size so `GtkScrolledWindow` knows how far it
//! scrolls ([`RnLayout::set_content_size`]). The content of a virtual list
//! is longer than a widget can be, so it is an [`RnList`], which scrolls
//! itself.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use rustnative_core::{ContentSize, LayoutDirection, Point, Rect, ScrollOffset};

mod imp {
    use super::{Cell, HashMap, Point, Rect, RefCell, glib};
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    /// A callback told the container's new size.
    pub(crate) type ResizeCallback = Box<dyn Fn(i32, i32)>;

    #[derive(Default)]
    pub struct RnLayout {
        /// Each child's rectangle, in this container's coordinates.
        pub(super) placements: RefCell<HashMap<gtk::Widget, Rect>>,
        /// The size this container asks for: `None` for an ordinary
        /// container (its parent decides), the content size for the
        /// content of a scroll container.
        pub(super) content_size: Cell<Option<(i32, i32)>>,
        /// How far from its rectangle each child is allocated: how far an
        /// [`RnList`](super::RnList) is scrolled, how far right the content
        /// of another container that scrolls starts from right to left
        /// (`LayoutResult::host_inset`), and zero anywhere else.
        pub(super) shift: Cell<Point>,
        /// Told the new size when an allocation changes it (a window's
        /// root, whose size is the window's).
        pub(super) on_resize: RefCell<Option<ResizeCallback>>,
        /// Told the size on every allocation (a native surface's host,
        /// which must follow moves as well as resizes).
        pub(super) on_allocate: RefCell<Option<ResizeCallback>>,
        pub(super) last_size: Cell<(i32, i32)>,
        /// Virtual elements, listed before the widget children to
        /// assistive technology (`gtk::virtual_accessible`).
        pub(super) virtual_children: RefCell<Vec<crate::gtk::virtual_accessible::RnVirtual>>,
    }

    /// Moves focus into the child that has it, else to the next (or, going
    /// backward, previous) child that takes it; from the start if none has.
    fn focus_child_after(
        container: &gtk::Widget,
        direction: gtk::DirectionType,
        backward: bool,
    ) -> bool {
        let step = |child: &gtk::Widget| {
            if backward { child.prev_sibling() } else { child.next_sibling() }
        };
        let mut child = container
            .focus_child()
            .or_else(|| if backward { container.last_child() } else { container.first_child() });
        while let Some(current) = child {
            // GTK itself passes over a hidden or insensitive child.
            if current.child_focus(direction) {
                return true;
            }
            child = step(&current);
        }
        false
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RnLayout {
        const NAME: &'static str = "RnLayout";
        type Type = super::RnLayout;
        type ParentType = gtk::Widget;
        // Re-implemented so its accessible children can lead with the
        // virtual elements.
        type Interfaces = (gtk::Accessible,);

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("rn-layout");
        }
    }

    impl ObjectImpl for RnLayout {
        fn dispose(&self) {
            crate::gtk::backend::guarded(
                "RnLayout::dispose",
                None,
                || (),
                || {
                    // The map holds its children strongly; a disposed container
                    // must not keep them alive.
                    self.placements.borrow_mut().clear();
                    self.on_resize.borrow_mut().take();
                    self.on_allocate.borrow_mut().take();
                    self.virtual_children.borrow_mut().clear();
                    while let Some(child) = self.obj().first_child() {
                        child.unparent();
                    }
                },
            );
        }
    }

    impl AccessibleImpl for RnLayout {
        fn first_accessible_child(&self) -> Option<gtk::Accessible> {
            crate::gtk::backend::guarded(
                "RnLayout::first_accessible_child",
                None,
                || None,
                || {
                    self.virtual_children
                        .borrow()
                        .first()
                        .map(|element| element.clone().upcast())
                        .or_else(|| self.parent_first_accessible_child())
                },
            )
        }
    }

    impl WidgetImpl for RnLayout {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            crate::gtk::backend::guarded(
                "RnLayout::request_mode",
                crate::gtk::registry::window_of(&*self.obj()),
                || gtk::SizeRequestMode::ConstantSize,
                || gtk::SizeRequestMode::ConstantSize,
            )
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            crate::gtk::backend::guarded(
                "RnLayout::measure",
                crate::gtk::registry::window_of(&*self.obj()),
                || (0, 0, -1, -1),
                || {
                    let size = self.content_size.get().map_or(0, |(width, height)| {
                        if orientation == gtk::Orientation::Horizontal { width } else { height }
                    });
                    (size, size, -1, -1)
                },
            )
        }

        // GTK sorts a container's children by where their centers are; the
        // framework's order is the declared one, on every backend. The rest
        // is `gtk_widget_real_focus`.
        fn focus(&self, direction: gtk::DirectionType) -> bool {
            crate::gtk::backend::guarded(
                "RnLayout::focus",
                crate::gtk::registry::window_of(&*self.obj()),
                || false,
                || {
                    let backward = match direction {
                        gtk::DirectionType::TabForward => false,
                        gtk::DirectionType::TabBackward => true,
                        _ => return self.parent_focus(direction),
                    };
                    let container = self.obj();
                    let container: &gtk::Widget = container.upcast_ref();
                    if !container.is_focusable() {
                        return focus_child_after(container, direction, backward);
                    }
                    let focus = container.root().and_then(|root| RootExt::focus(&root));
                    match focus {
                        Some(focus) if focus == *container => {
                            !backward && focus_child_after(container, direction, backward)
                        }
                        Some(focus) if focus.is_ancestor(container) => {
                            focus_child_after(container, direction, backward)
                                || (backward && container.grab_focus())
                        }
                        _ if backward => {
                            focus_child_after(container, direction, backward)
                                || container.grab_focus()
                        }
                        _ => {
                            container.grab_focus()
                                || focus_child_after(container, direction, backward)
                        }
                    }
                },
            )
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            crate::gtk::backend::guarded(
                "RnLayout::size_allocate",
                crate::gtk::registry::window_of(&*self.obj()),
                || (),
                || {
                    if self.last_size.replace((width, height)) != (width, height) {
                        if let Some(callback) = self.on_resize.borrow().as_ref() {
                            callback(width, height);
                        }
                    }
                    if let Some(callback) = self.on_allocate.borrow().as_ref() {
                        callback(width, height);
                    }
                    let shift = self.shift.get();
                    let placements = self.placements.borrow();
                    let mut child = self.obj().first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        let rect = placements.get(&widget).copied().unwrap_or_default();
                        // GTK requires a measure before every allocation; the
                        // result is not used, because the framework's layout has
                        // already decided the size.
                        let _ = widget.measure(gtk::Orientation::Horizontal, -1);
                        let size = rect.size();
                        let child_width = i32::try_from(size.width).unwrap_or(i32::MAX);
                        let child_height = i32::try_from(size.height).unwrap_or(i32::MAX);
                        let _ = widget.measure(gtk::Orientation::Vertical, child_width);
                        let at = Point::new(rect.x, rect.y).moved_by(shift);
                        widget.size_allocate(
                            &gtk::Allocation::new(at.x, at.y, child_width, child_height),
                            -1,
                        );
                    }
                },
            );
        }
    }
}

glib::wrapper! {
    /// The framework's container widget (see the module documentation).
    pub struct RnLayout(ObjectSubclass<imp::RnLayout>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl RnLayout {
    /// A container with the accessible `role`, which GTK fixes at
    /// construction.
    pub(crate) fn with_role(role: gtk::AccessibleRole) -> Self {
        glib::Object::builder().property("accessible-role", role).build()
    }

    /// Adds `child` as this container's last child.
    pub(crate) fn append(&self, child: &impl IsA<gtk::Widget>) {
        child.as_ref().set_parent(self);
    }

    /// Removes `child`, which must be a child of this container.
    pub(crate) fn remove(&self, child: &impl IsA<gtk::Widget>) {
        let child = child.upcast_ref::<gtk::Widget>();
        self.imp().placements.borrow_mut().remove(child);
        if child.parent().as_ref() == Some(self.upcast_ref()) {
            child.unparent();
        }
    }

    /// Gives `child` its rectangle. Returns whether it moved.
    pub(crate) fn place(&self, child: &impl IsA<gtk::Widget>, rect: Rect) -> bool {
        let previous = self
            .imp()
            .placements
            .borrow_mut()
            .insert(child.upcast_ref::<gtk::Widget>().clone(), rect);
        let moved = previous != Some(rect);
        if moved {
            self.queue_allocate();
        }
        moved
    }

    /// The rectangle `child` was given, if any.
    #[cfg(test)]
    pub(crate) fn placement(&self, child: &impl IsA<gtk::Widget>) -> Option<Rect> {
        self.imp().placements.borrow().get(child.upcast_ref::<gtk::Widget>()).copied()
    }

    /// Asks for `size` (the content of a scroll container), or nothing.
    pub(crate) fn set_content_size(&self, size: Option<(i32, i32)>) {
        if self.imp().content_size.replace(size) != size {
            self.queue_resize();
        }
    }

    /// Allocates every child `right` of its rectangle.
    pub(crate) fn set_inset(&self, right: i32) {
        let shift = Point::new(right, 0);
        if self.imp().shift.replace(shift) != shift {
            self.queue_allocate();
        }
    }

    /// Lists `elements` as this container's first accessible children.
    pub(crate) fn set_virtual_children(
        &self,
        elements: Vec<crate::gtk::virtual_accessible::RnVirtual>,
    ) {
        *self.imp().virtual_children.borrow_mut() = elements;
    }

    /// Calls `callback` with the size on every allocation.
    pub(crate) fn on_allocated(&self, callback: impl Fn(i32, i32) + 'static) {
        *self.imp().on_allocate.borrow_mut() = Some(Box::new(callback));
    }

    /// Calls `callback` with the new size whenever an allocation changes it.
    pub(crate) fn on_resized(&self, callback: impl Fn(i32, i32) + 'static) {
        *self.imp().on_resize.borrow_mut() = Some(Box::new(callback));
    }

    /// The size GTK last allocated.
    #[cfg(test)]
    pub(crate) fn allocated_size(&self) -> (i32, i32) {
        self.imp().last_size.get()
    }
}

impl Default for RnLayout {
    fn default() -> Self {
        Self::with_role(gtk::AccessibleRole::Generic)
    }
}

/// What a subclass of [`RnLayout`] implements.
pub(crate) trait RnLayoutImpl: WidgetImpl {}

// SAFETY: `RnLayout`'s class and instance structs are GTK's widget structs
// with nothing added (its state lives in the Rust `imp` struct), so a
// subclass's class and instance extend them exactly as they would extend
// `GtkWidget`'s.
unsafe impl<T: RnLayoutImpl> IsSubclassable<T> for RnLayout {}

/// The content of a virtual list, which GTK scrolls by its adjustments
/// alone (`GtkScrollable`).
///
/// A `GtkViewport` scrolls by moving a widget as large as the content, and a
/// widget's size and place are an `int`, drawn through a `float`: rows past
/// 2^31 pixels had no place, and rows past 2^24 not their own. The
/// adjustments are `double`s and span the whole content, so the scroll bar
/// and everything that scrolls are the platform's; this widget stays as
/// large as what shows, and allocates the few children there are where they
/// show.
mod list_imp {
    use std::cell::{Cell, RefCell};
    use std::sync::OnceLock;

    use gtk::glib;
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    use super::{ContentSize, LayoutDirection, ScrollOffset, pixels};

    /// Something watched, and the handler that watches it.
    type Watched<T> = RefCell<Option<(T, glib::SignalHandlerId)>>;

    pub(super) type Beyond = (glib::WeakRef<gtk::Widget>, (i64, i64));

    #[derive(Default)]
    pub struct RnList {
        pub(super) horizontal: Watched<gtk::Adjustment>,
        pub(super) vertical: Watched<gtk::Adjustment>,
        pub(super) extent: Cell<ContentSize>,
        /// Where in the content the children's rectangles count from.
        pub(super) origin: Cell<ScrollOffset>,
        /// The children further off than their rectangle says
        /// ([`rustnative_core::VirtualLists::beyond`]), and by how much.
        pub(super) beyond: RefCell<Vec<Beyond>>,
        /// `hscroll-policy` and `vscroll-policy`: kept for whoever asks. The
        /// list asks for no space, so they decide nothing.
        policies: Cell<[Option<gtk::ScrollablePolicy>; 2]>,
        root: Watched<gtk::Root>,
    }

    impl RnList {
        fn watch(&self, slot: &Watched<gtk::Adjustment>, adjustment: Option<gtk::Adjustment>) {
            let list = self.obj().downgrade();
            let watched = adjustment.map(|adjustment| {
                let handler = adjustment.connect_value_changed(crate::gtk::callbacks::callback!(
                    "RnList value-changed",
                    list.upgrade().and_then(|list| crate::gtk::registry::window_of(&list)),
                    || (),
                    move |_| {
                        if let Some(list) = list.upgrade() {
                            list.queue_allocate();
                        }
                    }
                ));
                (adjustment, handler)
            });
            if let Some((adjustment, handler)) = slot.replace(watched) {
                adjustment.disconnect(handler);
            }
            self.obj().queue_allocate();
        }

        /// Tells `slot`'s adjustment how much of `total` a viewport of
        /// `length` shows; returns how far it is scrolled from the start.
        fn configure(
            slot: &Watched<gtk::Adjustment>,
            total: u64,
            length: i32,
            from_end: bool,
        ) -> u64 {
            // Cloned, not borrowed: configuring it calls whoever watches it.
            let adjustment = slot.borrow().as_ref().map(|(adjustment, _)| adjustment.clone());
            let Some(adjustment) = adjustment else { return 0 };
            let page = f64::from(length);
            let upper = pixels(total).max(page);
            let mut value = adjustment.value();
            if from_end {
                // As `GtkViewport`: it stays as far from its right end.
                let past = adjustment.upper() - (value + adjustment.page_size());
                value = upper - past - page;
            }
            let value = value.clamp(0.0, upper - page);
            adjustment.configure(value, 0.0, upper, page * 0.1, page * 0.9, page);
            super::offset_of(&adjustment, from_end)
        }

        /// Scrolls to what has the focus, as a `GtkViewport` does.
        fn reveal_focus(&self) {
            let list = self.obj();
            let focus = list.root().and_then(|root| RootExt::focus(&root));
            let Some(focus) = focus.filter(|focus| focus.is_ancestor(&*list)) else { return };
            let layout: &super::RnLayout = list.upcast_ref();
            let child = std::iter::successors(Some(focus.clone()), gtk::Widget::parent)
                .take_while(|widget| widget != layout.upcast_ref::<gtk::Widget>())
                .last();
            let Some(child) = child else { return };
            let Some(rect) = layout.imp().placements.borrow().get(&child).copied() else { return };
            // Its place in the content is told by what laid it out, not by
            // its bounds in the list: those are of the last allocation, and
            // of an `f32`, which is 64 pixels coarse far off.
            let (Some(whole), Some(part)) =
                (child.compute_bounds(&child), focus.compute_bounds(&child))
            else {
                return;
            };
            let (x, y) = (part.x() - whole.x(), part.y() - whole.y());
            let (dx, dy) = self
                .beyond
                .borrow()
                .iter()
                .find(|(held, _)| held.upgrade().as_ref() == Some(&child))
                .map_or((0, 0), |(_, by)| *by);
            let origin = self.origin.get().scrolled_by(dx, dy);
            let mirrored = super::from_right(&*list);
            for (slot, offset, from_end, start, length) in [
                (
                    &self.horizontal,
                    origin.x,
                    mirrored,
                    f64::from(rect.x) + f64::from(x),
                    part.width(),
                ),
                (&self.vertical, origin.y, false, f64::from(rect.y) + f64::from(y), part.height()),
            ] {
                let adjustment = slot.borrow().as_ref().map(|(adjustment, _)| adjustment.clone());
                if let Some(adjustment) = adjustment {
                    let start = super::value_at(&adjustment, offset, from_end) + start;
                    adjustment.clamp_page(start, start + f64::from(length));
                }
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RnList {
        const NAME: &'static str = "RnList";
        type Type = super::RnList;
        type ParentType = super::RnLayout;
        type Interfaces = (gtk::Scrollable,);

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("rn-list");
        }
    }

    impl ObjectImpl for RnList {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                ["hadjustment", "vadjustment", "hscroll-policy", "vscroll-policy"]
                    .map(glib::ParamSpecOverride::for_interface::<gtk::Scrollable>)
                    .into()
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            crate::gtk::backend::guarded(
                "RnList::set_property",
                crate::gtk::registry::window_of(&*self.obj()),
                || (),
                || {
                    let [horizontal, vertical] = self.policies.get();
                    match pspec.name() {
                        "hadjustment" => self.watch(&self.horizontal, value.get().ok().flatten()),
                        "vadjustment" => self.watch(&self.vertical, value.get().ok().flatten()),
                        "hscroll-policy" => self.policies.set([value.get().ok(), vertical]),
                        "vscroll-policy" => self.policies.set([horizontal, value.get().ok()]),
                        _ => {}
                    }
                },
            );
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            crate::gtk::backend::guarded(
                "RnList::property",
                crate::gtk::registry::window_of(&*self.obj()),
                || glib::Value::from_type(pspec.value_type()),
                || {
                    let adjustment = |slot: &Watched<gtk::Adjustment>| {
                        slot.borrow().as_ref().map(|(adjustment, _)| adjustment.clone()).to_value()
                    };
                    let policy = |policy: Option<gtk::ScrollablePolicy>| {
                        policy.unwrap_or(gtk::ScrollablePolicy::Minimum).to_value()
                    };
                    let [horizontal, vertical] = self.policies.get();
                    match pspec.name() {
                        "hadjustment" => adjustment(&self.horizontal),
                        "vadjustment" => adjustment(&self.vertical),
                        "hscroll-policy" => policy(horizontal),
                        "vscroll-policy" => policy(vertical),
                        _ => glib::Value::from_type(pspec.value_type()),
                    }
                },
            )
        }

        fn dispose(&self) {
            crate::gtk::backend::guarded(
                "RnList::dispose",
                None,
                || (),
                || {
                    for slot in [&self.horizontal, &self.vertical] {
                        if let Some((adjustment, handler)) = slot.take() {
                            adjustment.disconnect(handler);
                        }
                    }
                },
            );
        }
    }

    impl ScrollableImpl for RnList {
        // Not left out: the default asks the parent class, and `RnLayout`
        // does not scroll.
        fn border(&self) -> Option<gtk::Border> {
            crate::gtk::backend::guarded(
                "RnList::border",
                crate::gtk::registry::window_of(&*self.obj()),
                || None,
                || None,
            )
        }
    }

    impl WidgetImpl for RnList {
        fn root(&self) {
            crate::gtk::backend::guarded(
                "RnList::root",
                crate::gtk::registry::window_of(&*self.obj()),
                || (),
                || {
                    self.parent_root();
                    let list = self.obj().downgrade();
                    let root = self.obj().root().map(|root| {
                        let handler = root.connect_notify_local(
                            Some("focus-widget"),
                            crate::gtk::callbacks::callback!(
                                "RnList focus-widget",
                                list.upgrade()
                                    .and_then(|list| crate::gtk::registry::window_of(&list)),
                                || (),
                                move |_, _| {
                                    if let Some(list) = list.upgrade() {
                                        list.imp().reveal_focus();
                                    }
                                }
                            ),
                        );
                        (root, handler)
                    });
                    self.root.replace(root);
                },
            );
        }

        fn unroot(&self) {
            crate::gtk::backend::guarded(
                "RnList::unroot",
                crate::gtk::registry::window_of(&*self.obj()),
                || (),
                || {
                    if let Some((root, handler)) = self.root.take() {
                        root.disconnect(handler);
                    }
                    self.parent_unroot();
                },
            );
        }

        // Read the other way, it stays as far from its start.
        fn direction_changed(&self, previous: gtk::TextDirection) {
            crate::gtk::backend::guarded(
                "RnList::direction_changed",
                crate::gtk::registry::window_of(&*self.obj()),
                || (),
                || {
                    self.parent_direction_changed(previous);
                    let adjustment =
                        self.horizontal.borrow().as_ref().map(|(adjustment, _)| adjustment.clone());
                    if let Some(adjustment) = adjustment {
                        let end = adjustment.upper() - adjustment.page_size();
                        adjustment.set_value(end - adjustment.value());
                    }
                },
            );
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            crate::gtk::backend::guarded(
                "RnList::size_allocate",
                crate::gtk::registry::window_of(&*self.obj()),
                || (),
                || {
                    let extent = self.extent.get();
                    let list = self.obj();
                    let rtl = super::from_right(&*list);
                    let direction = if rtl { LayoutDirection::Rtl } else { LayoutDirection::Ltr };
                    let offset = ScrollOffset::new(
                        Self::configure(&self.horizontal, extent.width, width, rtl),
                        Self::configure(&self.vertical, extent.height, height, false),
                    );
                    let layout: &super::RnLayout = list.upcast_ref();
                    let shift = offset.physical_shift(self.origin.get(), direction);
                    layout.imp().shift.set(shift);
                    self.parent_size_allocate(width, height, baseline);
                },
            );
        }
    }

    impl super::RnLayoutImpl for RnList {}
}

glib::wrapper! {
    /// The content of a virtual list (see `list_imp`).
    pub struct RnList(ObjectSubclass<list_imp::RnList>)
        @extends RnLayout, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Scrollable;
}

impl RnList {
    /// An empty list, for a `GtkScrolledWindow` to scroll.
    pub(crate) fn create() -> Self {
        let list: Self = glib::Object::builder()
            .property("accessible-role", gtk::AccessibleRole::Generic)
            .build();
        list.set_overflow(gtk::Overflow::Hidden);
        list
    }

    /// Which children lie further off than their rectangles say, and by how
    /// much: for a focus that moves to one.
    pub(crate) fn set_beyond(&self, held: Vec<(gtk::glib::WeakRef<gtk::Widget>, (i64, i64))>) {
        self.imp().beyond.replace(held);
    }

    /// Scrolls over `extent`, its children's rectangles counting from
    /// `origin` in it.
    pub(crate) fn set_extent(&self, extent: ContentSize, origin: ScrollOffset) {
        let imp = self.imp();
        let before = (imp.extent.replace(extent), imp.origin.replace(origin));
        if before == (extent, origin) {
            return;
        }
        // An offset asked for before the next allocation may lie in what the
        // list just grew by.
        for (slot, length, from_end) in [
            (&imp.horizontal, extent.width, from_right(self)),
            (&imp.vertical, extent.height, false),
        ] {
            let adjustment = slot.borrow().as_ref().map(|(adjustment, _)| adjustment.clone());
            if let Some(adjustment) = adjustment {
                let offset = offset_of(&adjustment, from_end);
                adjustment.set_upper(adjustment.upper().max(pixels(length)));
                if from_end {
                    scroll_to(&adjustment, offset, true);
                }
            }
        }
        self.queue_allocate();
    }
}

/// A length in a container's content as an adjustment holds it.
#[allow(
    clippy::cast_precision_loss,
    reason = "lengths stop at 2^53 (`ExtentCache`), up to which an `f64` is exact"
)]
pub(crate) fn pixels(length: u64) -> f64 {
    length as f64
}

/// Whether the content of `widget` starts at its right edge.
pub(crate) fn from_right(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.as_ref().direction() == gtk::TextDirection::Rtl
}

/// How far `adjustment` is scrolled from the start of what it scrolls, in
/// whole pixels. GTK counts from the left whichever way a widget reads, so
/// the start is an adjustment's end where the content starts at the right
/// (`from_end`).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "rounded, and held at zero"
)]
pub(crate) fn offset_of(adjustment: &gtk::Adjustment, from_end: bool) -> u64 {
    let value = adjustment.value();
    let offset = if from_end { adjustment.upper() - adjustment.page_size() - value } else { value };
    offset.round().max(0.0) as u64
}

/// The value of `adjustment` at `offset` from the start of what it scrolls:
/// the other way round from [`offset_of`].
fn value_at(adjustment: &gtk::Adjustment, offset: u64, from_end: bool) -> f64 {
    let offset = pixels(offset);
    if from_end { adjustment.upper() - adjustment.page_size() - offset } else { offset }
}

/// Scrolls `adjustment` to `offset` from the start of what it scrolls.
pub(crate) fn scroll_to(adjustment: &gtk::Adjustment, offset: u64, from_end: bool) {
    adjustment.set_value(value_at(adjustment, offset, from_end));
}

/// A container that is itself a custom control to assistive technology: it
/// declared an Invoke action (which AT-SPI performs as "activate", through
/// the widget's activate signal) or a range value (which AT-SPI sets
/// through the `Value` interface, `GtkAccessibleRange`). Kept a separate
/// type so that ordinary containers do not advertise either.
mod control_imp {
    use std::cell::RefCell;
    use std::sync::OnceLock;

    use gtk::glib;
    use gtk::glib::subclass::Signal;
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    pub(crate) type ValueCallback = Box<dyn Fn(f64)>;

    #[derive(Default)]
    pub struct RnControl {
        pub(super) on_set_value: RefCell<Option<ValueCallback>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RnControl {
        const NAME: &'static str = "RnControl";
        type Type = super::RnControl;
        type ParentType = super::RnLayout;
        type Interfaces = (gtk::AccessibleRange,);

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("rn-control");
            klass.set_activate_signal_from_name("activate");
            klass.install_action(
                "activate",
                None,
                crate::gtk::callbacks::callback!(
                    @unbound "RnControl activate action",
                    crate::gtk::registry::window_of(control),
                    || (),
                    move |control, _, _| {
                        control.emit_by_name::<()>("activate", &[]);
                    }
                ),
            );
        }
    }

    impl ObjectImpl for RnControl {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| vec![Signal::builder("activate").action().build()])
        }

        fn dispose(&self) {
            crate::gtk::backend::guarded(
                "RnControl::dispose",
                None,
                || (),
                || {
                    self.on_set_value.borrow_mut().take();
                },
            );
        }
    }

    impl WidgetImpl for RnControl {}
    impl super::RnLayoutImpl for RnControl {}
    impl AccessibleImpl for RnControl {}

    impl AccessibleRangeImpl for RnControl {
        fn set_current_value(&self, value: f64) -> bool {
            crate::gtk::backend::guarded(
                "RnControl::set_current_value",
                crate::gtk::registry::window_of(&*self.obj()),
                || false,
                || match self.on_set_value.borrow().as_ref() {
                    Some(callback) => {
                        callback(value);
                        true
                    }
                    None => false,
                },
            )
        }
    }
}

glib::wrapper! {
    /// A container that is a custom control (see `control_imp`).
    pub struct RnControl(ObjectSubclass<control_imp::RnControl>)
        @extends RnLayout, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleRange, gtk::Buildable, gtk::ConstraintTarget;
}

impl RnControl {
    /// A custom control with the accessible `role`.
    pub(crate) fn with_role(role: gtk::AccessibleRole) -> Self {
        glib::Object::builder().property("accessible-role", role).build()
    }

    /// Calls `callback` when assistive technology activates the control.
    pub(crate) fn on_activated(&self, callback: impl Fn() + 'static) {
        let control = self.downgrade();
        self.connect_local(
            "activate",
            false,
            crate::gtk::callbacks::callback!(
                "RnControl activate",
                control.upgrade().and_then(|control| crate::gtk::registry::window_of(&control)),
                || None,
                move |_| {
                    callback();
                    None
                }
            ),
        );
    }

    /// Calls `callback` when assistive technology sets its value.
    pub(crate) fn on_value_requested(&self, callback: impl Fn(f64) + 'static) {
        *self.imp().on_set_value.borrow_mut() = Some(Box::new(callback));
    }
}

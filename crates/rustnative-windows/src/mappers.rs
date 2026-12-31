//! Per-property native mappers (`C24`): the escape hatch at the
//! granularity applications actually need.
//!
//! Every property this backend applies to a native control — its text,
//! its appearance, its accessibility annotations, its visibility — goes
//! through a mapper for that `(control kind, property)`. The built-in
//! mapper is the default; an application may **extend** it (its function
//! runs after the default, with the control's `HWND`, to add what the
//! portable model has no word for) or **replace** it (its function runs
//! instead, for a control the application wants to present its own way).
//! A mapper may target every control of a kind, or one node by the key its
//! author wrote.
//!
//! Registrations are per UI thread, made once the application is built,
//! before or during `run`, with its proof of that thread, and are
//! listed by [`active_mappers`] — what the inspector reports (`C24-2`), so
//! a customization is never invisible.
//!
//! ```no_run
//! use rustnative_core::NodeKind;
//! use rustnative_windows::{MappedProperty, MapperMode, MapperTarget, register_mapper};
//!
//! # use rustnative_core::{Application, Component, Event, Node, Size, Window};
//! # struct Hello;
//! # impl Component for Hello {
//! #     type Props = ();
//! #     type Message = ();
//! #     fn new((): ()) -> Self { Self }
//! #     fn props(&self) -> &() { &() }
//! #     fn set_props(&mut self, (): ()) {}
//! #     fn view(&self) -> Node { Node::label("hello", "Hello") }
//! #     fn update(&mut self, _: Event) {}
//! # }
//! let application = Application::new(Hello, Window::new("Hello", Size::new(320, 200)));
//! // Every button also gets a tooltip-worthy extended style — here, just a
//! // marker in the window's user data would do; any Win32 call is allowed
//! // on the `HWND`.
//! register_mapper(
//!     application.ui_thread(),
//!     MapperTarget::Kind(NodeKind::Button),
//!     MappedProperty::Text,
//!     MapperMode::Extend,
//!     |context| {
//!         let _hwnd = context.hwnd;
//!     },
//! );
//! ```

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{NodeKind, TreeNode, UiThread};

/// A property the backend applies to native controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MappedProperty {
    /// A label's or button's caption, a text field's value.
    Text,
    /// Font and colours.
    Style,
    /// Accessible name, role, and description annotations.
    Accessibility,
    /// Shown or hidden.
    Visibility,
}

/// What a mapper applies to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MapperTarget {
    /// Every control of this kind.
    Kind(NodeKind),
    /// The one node created with this key.
    Key(String),
}

/// How a registered mapper relates to the built-in one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MapperMode {
    /// Runs after the built-in mapper.
    ///
    /// Write the property for every node the mapper is called for, also
    /// where that is the default: a virtual list's control goes on to
    /// another row with what the mapper did to it for the last one.
    Extend,
    /// Runs instead of the built-in mapper. A virtual list's control goes on
    /// to another row only where the same mappers apply, and arrives there
    /// enabled, shown, without the last row's font, text or value: what the
    /// mapper does not set is not set. What the mapper itself did to it for
    /// the last row is still there, so write the property for every node the
    /// mapper is called for, as with [`Self::Extend`].
    Replace,
}

/// What a mapper is given.
#[derive(Debug)]
pub struct MapperContext<'a> {
    /// The control's `HWND`, as an integer.
    pub hwnd: isize,
    /// The node being applied, as the backend sees it.
    pub node: &'a TreeNode,
}

type MapperFn = Rc<dyn Fn(&MapperContext<'_>)>;

struct Registration {
    /// Which registration this is, of all ever made on this thread.
    #[cfg(windows)]
    serial: u64,
    target: MapperTarget,
    property: MappedProperty,
    mode: MapperMode,
    // Read only by the Win32 renderer; on another OS a mapper can still be
    // registered (the API is portable) but nothing runs it.
    #[cfg_attr(not(windows), allow(dead_code, reason = "run only by the Win32 renderer"))]
    mapper: MapperFn,
}

thread_local! {
    static MAPPERS: RefCell<Vec<Registration>> = const { RefCell::new(Vec::new()) };
    #[cfg(windows)]
    static REGISTERED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Registers `mapper` for `property` on `target`. A later registration for
/// the same target, property, and mode replaces an earlier one.
///
/// `ui` is the proof of being on the application's thread
/// (`Application::ui_thread`): a mapper is kept by the thread that registers
/// it, and one registered on any other would never run (`L6-F23`). So this
/// does not compile:
///
/// ```compile_fail
/// use rustnative_windows::{MappedProperty, MapperMode, MapperTarget, register_mapper};
///
/// std::thread::spawn(|| {
///     let target = MapperTarget::Key("go".to_owned());
///     register_mapper(target, MappedProperty::Text, MapperMode::Extend, |_| ());
/// });
/// ```
pub fn register_mapper(
    _ui: &UiThread,
    target: MapperTarget,
    property: MappedProperty,
    mode: MapperMode,
    mapper: impl Fn(&MapperContext<'_>) + 'static,
) {
    #[cfg(windows)]
    let serial = REGISTERED.with(|registered| registered.replace(registered.get() + 1));
    MAPPERS.with(|mappers| {
        let mut mappers = mappers.borrow_mut();
        mappers.retain(|existing| {
            !(existing.target == target && existing.property == property && existing.mode == mode)
        });
        mappers.push(Registration {
            #[cfg(windows)]
            serial,
            target,
            property,
            mode,
            mapper: Rc::new(mapper),
        });
    });
}

/// Removes every registered mapper on this thread.
pub fn clear_mappers() {
    MAPPERS.with(|mappers| mappers.borrow_mut().clear());
}

/// One active customization, for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapperInfo {
    /// What it applies to.
    pub target: MapperTarget,
    /// Which property.
    pub property: MappedProperty,
    /// Extend or replace.
    pub mode: MapperMode,
}

/// Every mapper registered on this thread.
#[must_use]
pub fn active_mappers() -> Vec<MapperInfo> {
    MAPPERS.with(|mappers| {
        mappers
            .borrow()
            .iter()
            .map(|registration| MapperInfo {
                target: registration.target.clone(),
                property: registration.property,
                mode: registration.mode,
            })
            .collect()
    })
}

/// The registrations that apply to `node`, whatever the property.
#[cfg(windows)]
pub(crate) fn applying(node: &TreeNode) -> std::collections::BTreeSet<u64> {
    let key = node.id.local_key();
    MAPPERS.with(|mappers| {
        let mappers = mappers.borrow();
        let applies = |registration: &&Registration| match &registration.target {
            MapperTarget::Kind(target) => *target == node.kind,
            MapperTarget::Key(target) => key.as_deref() == Some(target.as_str()),
        };
        mappers.iter().filter(applies).map(|registration| registration.serial).collect()
    })
}

/// Whether a mapper has a say in `property` of `node`.
#[cfg(windows)]
pub(crate) fn has_a_say(node: &TreeNode, property: MappedProperty) -> bool {
    [MapperMode::Replace, MapperMode::Extend]
        .into_iter()
        .any(|mode| !matching(node, property, mode).is_empty())
}

#[cfg_attr(not(windows), allow(dead_code, reason = "used only by the Win32 renderer"))]
fn matching(node: &TreeNode, property: MappedProperty, mode: MapperMode) -> Vec<MapperFn> {
    let key = node.id.local_key();
    MAPPERS.with(|mappers| {
        let mappers = mappers.borrow();
        // A key-targeted mapper is more specific than a kind-targeted one,
        // so for `Replace` it wins; both run for `Extend`, kind first.
        let mut kind: Vec<MapperFn> = Vec::new();
        let mut keyed: Vec<MapperFn> = Vec::new();
        for registration in mappers.iter().filter(|r| r.property == property && r.mode == mode) {
            match &registration.target {
                MapperTarget::Kind(target) if *target == node.kind => {
                    kind.push(Rc::clone(&registration.mapper));
                }
                MapperTarget::Key(target) if key.as_deref() == Some(target.as_str()) => {
                    keyed.push(Rc::clone(&registration.mapper));
                }
                _ => {}
            }
        }
        match mode {
            MapperMode::Replace => keyed.into_iter().chain(kind).take(1).collect(),
            MapperMode::Extend => kind.into_iter().chain(keyed).collect(),
        }
    })
}

/// Applies `property` to `hwnd` for `node`: the replacement if one is
/// registered, otherwise `built_in`; then every extension. Returns what the
/// built-in mapper returned, or `replaced` when it was replaced.
///
/// Text mappers, registered or built in, write the text for the framework,
/// so what the control sends about it (an `EDIT`'s `EN_CHANGE`) is muted
/// (`native::context::quietly`): a mapper's write is never reported as the
/// person's edit (L6-F21, U31).
#[cfg(windows)]
pub(crate) fn apply<R>(
    hwnd: windows_sys::Win32::Foundation::HWND,
    node: &TreeNode,
    property: MappedProperty,
    replaced: R,
    built_in: impl FnOnce() -> R,
) -> R {
    if property == MappedProperty::Text {
        crate::native::context::quietly(|| apply_loudly(hwnd, node, property, replaced, built_in))
    } else {
        apply_loudly(hwnd, node, property, replaced, built_in)
    }
}

#[cfg(windows)]
fn apply_loudly<R>(
    hwnd: windows_sys::Win32::Foundation::HWND,
    node: &TreeNode,
    property: MappedProperty,
    replaced: R,
    built_in: impl FnOnce() -> R,
) -> R {
    let context = MapperContext { hwnd: hwnd as isize, node };
    let replacement = matching(node, property, MapperMode::Replace);
    let result = if let Some(replace) = replacement.first() {
        replace(&context);
        replaced
    } else {
        built_in()
    };
    for extend in matching(node, property, MapperMode::Extend) {
        extend(&context);
    }
    result
}

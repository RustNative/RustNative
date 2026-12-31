//! Creating, updating, and destroying the native Win32 window for one node.
//!
//! Everything in this module answers a single question: *which Win32 window
//! class and styles realize this `NodeKind`, and how is its text kept in
//! sync?* It deliberately knows nothing about visual styling, accessibility,
//! layout, or scrolling — the standards audit's P1.21 finding calls out
//! exactly this mixing ("changing layout should not modify HWND creation";
//! "accessibility semantics should not be implemented inside generic control
//! creation"), and keeping those out is what makes adding a control kind a
//! change to this file alone.
//!
//! # Failure and ownership
//!
//! Every creation path here has the same shape: create the window, check
//! for the documented null-handle failure, then hand ownership to the
//! registry — and if *that* fails, destroy the window before returning,
//! because at that point this function is still its only owner. A container
//! creates two windows and unwinds both. That is the audit's "resource
//! ownership belongs to RAII resource types, not to high-level renderer
//! methods" rule at the one boundary where a raw handle unavoidably exists:
//! between `CreateWindowExW` returning and the registry adopting it.

use std::num::NonZeroIsize;
use std::ptr::{null, null_mut};

use rustnative_core::{NodeKind, TreeNode};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::SystemServices::{SS_LEFT, SS_NOPREFIX};
use windows_sys::Win32::UI::Controls::{
    EM_EMPTYUNDOBUFFER, EM_GETPASSWORDCHAR, EM_SETPASSWORDCHAR,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CreateWindowExW, ES_AUTOHSCROLL, ES_LEFT, ES_PASSWORD, SetWindowTextW,
    WM_GETTEXTLENGTH, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_CONTROLPARENT,
    WS_VISIBLE,
};

use super::super::CONTAINER_CLASS_NAME;
use super::super::graphics::canvas::{self, CANVAS_CLASS_NAME};
use super::super::graphics::surface::{self, SURFACE_CLASS_NAME};
use super::super::registry::{NativeObject, NativeObjectRegistry};
use super::super::util::{destroy_window, module_instance, wide, window_text};
use super::super::win32::{best_effort, informational, must_succeed};
use super::native_controls;
use super::tabs::{self, TAB_CLASS_NAME};
use crate::Error;
use crate::error::NativeContext;
use crate::ffi::menu_label;

/// Creates the native object realizing `node` and registers it under
/// `node.id`.
///
/// Controls are created *without* `WS_TABSTOP`, even for kinds that are
/// conventionally keyboard-focusable. Keyboard participation is a property
/// of the node's portable accessibility model, not of its control class, so
/// it is applied immediately afterwards by
/// [`super::accessibility::AccessibilityBridge`] from the node's actual
/// declared focusability. An earlier revision baked `WS_TABSTOP` into the
/// creation styles for buttons and text inputs regardless of what the node
/// declared, which the standards audit's P1.16 finding names directly
/// ("text inputs are created with `WS_TABSTOP` regardless of the portable
/// focusability flag").
pub(crate) fn create(
    registry: &mut NativeObjectRegistry,
    node: &TreeNode,
    parent: HWND,
) -> Result<(), Error> {
    match node.kind {
        NodeKind::Column | NodeKind::Row => create_container(registry, node, parent),
        NodeKind::Label => create_simple(
            registry,
            node,
            parent,
            "STATIC",
            SS_LEFT | SS_NOPREFIX,
            NativeObject::Label,
        ),
        NodeKind::Button => create_simple(
            registry,
            node,
            parent,
            "BUTTON",
            BS_PUSHBUTTON as u32,
            NativeObject::Button,
        ),
        NodeKind::TextInput => create_simple(
            registry,
            node,
            parent,
            "EDIT",
            // Masked before it is given its text, which is then never shown
            // nor answered to another process (L6-F28); `mask` changes it.
            WS_BORDER
                | ES_LEFT as u32
                | ES_AUTOHSCROLL as u32
                | if node.masked { ES_PASSWORD as u32 } else { 0 },
            NativeObject::TextInput,
        ),
        NodeKind::TabBar => {
            tabs::ensure_class();
            create_simple(
                registry,
                node,
                parent,
                TAB_CLASS_NAME,
                WS_CLIPSIBLINGS,
                NativeObject::TabBar,
            )?;
            if let (Some(object), Some(labels)) = (registry.get(node.id), &node.tabs) {
                tabs::sync(object.hwnd(), labels);
            }
            Ok(())
        }
        NodeKind::Control => create_control(registry, node, parent),
        NodeKind::Canvas => {
            let hwnd = create_own(node, parent, CANVAS_CLASS_NAME)?;
            canvas::attach(hwnd, node.draw_list.clone().unwrap_or_default());
            adopt(registry, node, hwnd, NativeObject::Canvas, "CANVAS")
        }
        NodeKind::Surface if node.foreign.is_some() => {
            let kind = node.foreign.clone().unwrap_or_default();
            let control = super::super::foreign::create(&kind, parent, node.id)?;
            let ownership = control.ownership;
            if let Err(error) = registry
                .insert(node.id, NativeObject::Foreign { hwnd: control.hwnd, kind, ownership })
            {
                super::super::foreign::release(control.hwnd, ownership);
                return Err(error);
            }
            Ok(())
        }
        NodeKind::Surface => {
            let hwnd = create_own(node, parent, SURFACE_CLASS_NAME)?;
            // `create_own` refuses a null handle.
            let Some(window) = NonZeroIsize::new(hwnd as isize) else { return Ok(()) };
            let id = surface::register(window);
            if let Err(error) = registry.insert(node.id, NativeObject::Surface { hwnd, id }) {
                surface::release(hwnd);
                return Err(error);
            }
            Ok(())
        }
    }
}

/// Creates the native control a `Control` node asks for (see
/// `native_controls`); an image is one of this crate's canvases.
fn create_control(
    registry: &mut NativeObjectRegistry,
    node: &TreeNode,
    parent: HWND,
) -> Result<(), Error> {
    let Some(control) = &node.control else { return Ok(()) };
    let tag = native_controls::tag(control);
    let (hwnd, companion) = if let rustnative_core::Control::Image { .. } = control {
        let hwnd = create_own(node, parent, CANVAS_CLASS_NAME)?;
        canvas::attach(hwnd, native_controls::image_draw_list(control));
        (hwnd, None)
    } else {
        native_controls::create(control, parent).ok_or_else(|| {
            Error::windows_api_in(
                "CreateWindowExW(control)",
                NativeContext::none().with_node(node.id),
            )
        })?
    };
    let object = NativeObject::Control { hwnd, companion, tag };
    if let Err(error) = registry.insert(node.id, object) {
        destroy_orphan(hwnd, "control");
        if let Some(companion) = companion {
            destroy_orphan(companion, "control");
        }
        return Err(error);
    }
    Ok(())
}

/// Creates a window of one of this crate's own graphics classes, which
/// paint themselves (a canvas) or are painted by the application (a
/// surface) — never by a system control class.
fn create_own(node: &TreeNode, parent: HWND, class_name: &'static str) -> Result<HWND, Error> {
    let class = wide(class_name);
    // SAFETY: `class` names a class `register_window_classes` registered
    // before any window exists; `parent` is a live HWND owned by the
    // renderer; a null `lpParam` is not read by either class's procedure.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            parent,
            null_mut(),
            module_instance(),
            null(),
        )
    };
    if hwnd.is_null() {
        return Err(Error::windows_api_in(
            if class_name == CANVAS_CLASS_NAME {
                "CreateWindowExW(CANVAS)"
            } else {
                "CreateWindowExW(SURFACE)"
            },
            NativeContext::none().with_node(node.id),
        ));
    }
    Ok(hwnd)
}

/// Whether the native object currently registered for `node` is still the
/// right *kind* of object for it.
///
/// A node can keep its identity across a rerender while changing kind (a
/// `Label` becoming a `Button` under the same key). Win32 has no way to
/// change a live window's class, so the only correct response is to tear
/// the old window down and build the new one.
pub(crate) fn needs_replacement(registry: &NativeObjectRegistry, node: &TreeNode) -> bool {
    let fits = match (node.kind, registry.get(node.id)) {
        (NodeKind::Column | NodeKind::Row, Some(NativeObject::Container { .. }))
        | (NodeKind::Label, Some(NativeObject::Label(_)))
        | (NodeKind::Button, Some(NativeObject::Button(_)))
        | (NodeKind::TextInput, Some(NativeObject::TextInput(_)))
        | (NodeKind::Canvas, Some(NativeObject::Canvas(_)))
        | (NodeKind::TabBar, Some(NativeObject::TabBar(_))) => true,
        (NodeKind::Surface, Some(NativeObject::Surface { .. })) => node.foreign.is_none(),
        (NodeKind::Control, Some(NativeObject::Control { tag, .. })) => {
            node.control.as_ref().map(native_controls::tag) == Some(*tag)
        }
        // A different factory kind is a different object.
        (NodeKind::Surface, Some(NativeObject::Foreign { kind, .. })) => {
            node.foreign.as_deref() == Some(kind.as_str())
        }
        _ => false,
    };
    !fits
}

/// Runs `write`, which writes `node`'s text to `hwnd`, with the control
/// masked as `node` says (L6-F28), whoever does the writing: masked before a
/// secret arrives, and unmasked only once the text it held is replaced: not
/// when that failed.
///
/// `EM_SETPASSWORDCHAR` sets and clears `ES_PASSWORD` with it, which is what
/// makes Windows refuse the text to other processes and to Copy.
pub(crate) fn mask<R, E>(
    hwnd: HWND,
    node: &TreeNode,
    write: impl FnOnce() -> Result<R, E>,
) -> Result<R, E> {
    /// `●`, which Windows' own password fields show.
    const DOT: usize = 0x25CF;
    if node.kind != NodeKind::TextInput {
        return write();
    }
    let set = |dot: usize| {
        // Neither message has a failure to report.
        if (native_controls::send(hwnd, EM_GETPASSWORDCHAR, 0, 0) != 0) != (dot != 0) {
            informational(native_controls::send(hwnd, EM_SETPASSWORDCHAR, dot, 0));
            informational(super::super::util::invalidate(hwnd, true));
        }
    };
    if node.masked {
        set(DOT);
    }
    let written = write();
    if !node.masked && written.is_ok() {
        set(0);
    }
    written
}

/// Empties a control whose node is gone, as [`update_text`] fills it, and
/// answers whether nothing is left of its text. A text field also forgets
/// what the person could undo.
pub(crate) fn empty(object: &NativeObject) -> bool {
    let hwnd = object.hwnd();
    // SAFETY: `hwnd` is a live window owned by the caller; the text is
    // NUL-terminated and alive for the call.
    let write = || unsafe { SetWindowTextW(hwnd, [0].as_ptr()) } != 0;
    let forget_typing = || {
        let written = write();
        informational(native_controls::send(hwnd, EM_EMPTYUNDOBUFFER, 0, 0));
        written && native_controls::send(hwnd, WM_GETTEXTLENGTH, 0, 0) == 0
    };
    crate::native::context::quietly(|| match object {
        NativeObject::TextInput(_) => forget_typing(),
        NativeObject::Label(_) | NativeObject::Button(_) => write(),
        NativeObject::Control { companion, tag, .. } => {
            native_controls::blank(hwnd, *companion, tag);
            if *tag == "image" {
                canvas::set_draw_list(hwnd, &rustnative_core::DrawList::new());
            }
            !holds_typing(object) || forget_typing()
        }
        NativeObject::Canvas(_) => {
            canvas::set_draw_list(hwnd, &rustnative_core::DrawList::new());
            true
        }
        NativeObject::TabBar(_) => {
            tabs::clear(hwnd);
            true
        }
        NativeObject::Container { .. }
        | NativeObject::Surface { .. }
        | NativeObject::Foreign { .. } => true,
    })
}

/// Whether a person types into `object`: an `EDIT`, which keeps what was
/// typed for Undo.
pub(crate) fn holds_typing(object: &NativeObject) -> bool {
    matches!(
        object,
        NativeObject::TextInput(_) | NativeObject::Control { tag: "spinner" | "multiline", .. }
    )
}

/// Writes `node`'s text to its native control, if that control displays
/// text at all.
///
/// Returns whether the caller should suppress the resulting change
/// notification: a native `EDIT` raises `EN_CHANGE` for text *this* code
/// wrote, indistinguishably from text the person typed, and echoing that
/// back as a `TextChanged` event would loop the component against itself.
/// The text is also compared before writing, so an unchanged value neither
/// disturbs the caret nor raises a notification in the first place.
pub(crate) fn update_text(registry: &NativeObjectRegistry, node: &TreeNode) -> Result<bool, Error> {
    // The framework's own write: what the control sends about it (an
    // `EDIT`'s `EN_CHANGE`) is muted (`native::context::quietly`), never
    // reported as the person's edit. Only the write itself (and the text
    // mappers around it, `mappers::apply`); a foreign factory runs unmuted.
    crate::native::context::quietly(|| update_text_quietly(registry, node))
}

fn update_text_quietly(registry: &NativeObjectRegistry, node: &TreeNode) -> Result<bool, Error> {
    let Some(object) = registry.get(node.id) else {
        return Ok(false);
    };
    let hwnd = object.hwnd();

    match node.kind {
        NodeKind::Column | NodeKind::Row | NodeKind::Surface => Ok(false),
        NodeKind::Control => {
            let Some(control) = &node.control else { return Ok(false) };
            if let rustnative_core::Control::Image { .. } = control {
                canvas::set_draw_list(hwnd, &native_controls::image_draw_list(control));
                return Ok(false);
            }
            let companion = match object {
                NativeObject::Control { companion, .. } => *companion,
                _ => None,
            };
            // An `EDIT`-backed control raises `EN_CHANGE` for text written
            // here; `update_text` writes it quietly.
            let edited = match control {
                rustnative_core::Control::Spinner { value, .. } => {
                    window_text(hwnd) != value.to_string()
                }
                rustnative_core::Control::MultilineText { value } => {
                    !native_controls::shows_lines(hwnd, value)
                }
                _ => false,
            };
            native_controls::sync(hwnd, companion, control);
            Ok(edited)
        }
        // A tab bar's content is its labels and selection; an update is
        // only emitted when one of them changed.
        NodeKind::TabBar => {
            if let Some(labels) = &node.tabs {
                tabs::sync(hwnd, labels);
            }
            Ok(false)
        }
        // A canvas's content is its draw list: handed to the window, which
        // repaints only if it actually changed.
        NodeKind::Canvas => {
            canvas::set_draw_list(hwnd, &node.draw_list.clone().unwrap_or_default());
            Ok(false)
        }
        NodeKind::Label | NodeKind::Button => {
            let text = caption(node);
            // SAFETY: `hwnd` is a live HWND owned by the registry entry
            // matched above; `text` is a NUL-terminated wide buffer kept
            // alive for the duration of this synchronous call.
            let written = unsafe { SetWindowTextW(hwnd, text.as_ptr()) } != 0;
            // Best effort: a static or button that failed to update its
            // caption shows stale text until the next update, which is a
            // visual defect rather than a state inconsistency — unlike the
            // `EDIT` case below, nothing else keys off this text.
            best_effort(written, "SetWindowTextW(caption)", "the control shows stale text");
            Ok(false)
        }
        NodeKind::TextInput => {
            let Some(value) = node.text.as_deref() else {
                return Ok(false);
            };
            if window_text(hwnd) == value {
                return Ok(false);
            }
            let text = wide(value);
            // SAFETY: as above.
            let written = unsafe { SetWindowTextW(hwnd, text.as_ptr()) } != 0;
            // Must succeed, unlike a caption: the component's state now says
            // the field holds `value`, and a field that silently kept its old
            // content would leave the two permanently disagreeing with no
            // event to reconcile them.
            must_succeed(written, "SetWindowTextW(EDIT)")
                .map_err(|error| error.or_context(context_of(node, hwnd)))?;
            Ok(true)
        }
    }
}

/// What a control is given to show `node`'s text: `BUTTON` underlines the
/// letter after an `&`, and has no style that says not to (L6-F29, L6-F75).
fn caption(node: &TreeNode) -> Vec<u16> {
    let text = node.text.as_deref().unwrap_or_default();
    if node.kind == NodeKind::Button { menu_label(text) } else { wide(text) }
}

/// Creates one of the predefined system control classes.
fn create_simple(
    registry: &mut NativeObjectRegistry,
    node: &TreeNode,
    parent: HWND,
    class_name: &'static str,
    extra_style: u32,
    wrap: fn(HWND) -> NativeObject,
) -> Result<(), Error> {
    // Not a field's: an `EDIT` keeps its text itself, and what it is created
    // with stays the window's caption for as long as it lives, which any
    // process reads with `GetWindowText`, password or not (L6-F28). The
    // renderer writes it next (`Renderer::apply_node`).
    let text = if node.kind == NodeKind::TextInput { wide("") } else { caption(node) };
    let class = wide(class_name);
    // SAFETY: `class`/`text` are NUL-terminated wide buffers naming a
    // predefined system window class and the initial window text; `parent`
    // is a live HWND owned by the renderer (or the top-level window passed
    // down from `render`); a null `lpParam` is a documented valid value
    // these classes' default window procedures do not read; a null return
    // (checked below) is `CreateWindowExW`'s documented failure signal.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | extra_style,
            0,
            0,
            0,
            0,
            parent,
            null_mut(),
            module_instance(),
            null(),
        )
    };
    if node.kind == NodeKind::TextInput {
        native_controls::take_text_of_any_length(hwnd);
    }
    adopt(registry, node, hwnd, wrap, class_name)
}

/// Creates the viewport/content window pair backing a scrollable container.
fn create_container(
    registry: &mut NativeObjectRegistry,
    node: &TreeNode,
    parent: HWND,
) -> Result<(), Error> {
    let class = wide(CONTAINER_CLASS_NAME);
    // SAFETY: `class` is a NUL-terminated wide buffer naming the window
    // class `register_window_classes` registers before any window is
    // created; `parent` is a live HWND owned by the renderer (or the
    // top-level window passed down from `render`); a null `lpParam` is a
    // documented valid value the resulting `WM_NCCREATE`/`WM_CREATE`
    // handlers here do not read; a null return (checked below) is
    // `CreateWindowExW`'s documented failure signal.
    //
    // `WS_EX_CONTROLPARENT` marks the viewport as a container Win32's own
    // dialog-style keyboard navigation should recurse into rather than
    // treat as a leaf.
    let viewport = unsafe {
        CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.as_ptr(),
            null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            parent,
            null_mut(),
            module_instance(),
            null(),
        )
    };
    must_succeed(!viewport.is_null(), "CreateWindowExW(CONTAINER_VIEWPORT)")
        .map_err(|error| error.or_context(NativeContext::none().with_node(node.id)))?;

    // SAFETY: same reasoning as the `viewport` creation above; `viewport`
    // was just checked non-null and is the live parent HWND for this child.
    let content = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            viewport,
            null_mut(),
            module_instance(),
            null(),
        )
    };
    if content.is_null() {
        let error = Error::windows_api_in(
            "CreateWindowExW(CONTAINER_CONTENT)",
            NativeContext::none().with_node(node.id).with_handle(viewport as usize),
        );
        destroy_orphan(viewport, "CONTAINER_VIEWPORT");
        return Err(error);
    }

    if let Err(error) = registry.insert(node.id, NativeObject::Container { viewport, content }) {
        // Destroying the viewport would take the content window with it —
        // Win32 destroys a window's children — but both are named
        // explicitly so the intent survives any future change to which of
        // the two is the parent.
        destroy_orphan(content, "CONTAINER_CONTENT");
        destroy_orphan(viewport, "CONTAINER_VIEWPORT");
        return Err(error);
    }

    Ok(())
}

/// Hands a freshly created window to the registry, tearing it down if the
/// registry refuses it.
fn adopt(
    registry: &mut NativeObjectRegistry,
    node: &TreeNode,
    hwnd: HWND,
    wrap: fn(HWND) -> NativeObject,
    class_name: &'static str,
) -> Result<(), Error> {
    if hwnd.is_null() {
        return Err(Error::windows_api_in(
            match class_name {
                "STATIC" => "CreateWindowExW(STATIC)",
                "BUTTON" => "CreateWindowExW(BUTTON)",
                TAB_CLASS_NAME => "CreateWindowExW(SysTabControl32)",
                _ => "CreateWindowExW(EDIT)",
            },
            NativeContext::none().with_node(node.id),
        ));
    }
    if let Err(error) = registry.insert(node.id, wrap(hwnd)) {
        destroy_orphan(hwnd, class_name);
        return Err(error);
    }
    Ok(())
}

/// The diagnostic context for a failure concerning one realized node.
fn context_of(node: &TreeNode, hwnd: HWND) -> NativeContext {
    NativeContext::none().with_node(node.id).with_handle(hwnd as usize)
}

/// Destroys a window that was created but never adopted by the registry, so
/// this call site is provably its only owner.
fn destroy_orphan(hwnd: HWND, what: &'static str) {
    // `hwnd` was created moments ago by this module and has not been handed
    // to the registry (every caller reaches here only on a failure path
    // before or during adoption), so nothing else holds it.
    let destroyed = destroy_window(hwnd);
    // Best effort: this is already an error path, and a leaked window
    // handle is a lesser problem than masking the error that led here.
    best_effort(destroyed, "DestroyWindow(orphan)", what);
}

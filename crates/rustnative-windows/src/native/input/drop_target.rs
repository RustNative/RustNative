//! Drag-and-drop into a window, through OLE's `IDropTarget`.
//!
//! Each top-level window registers one [`DropTarget`] COM object with
//! `RegisterDragDrop`. While something is dragged over the window, OLE
//! calls it on this (the UI) thread from inside its own message dispatch —
//! never while this window's `Runtime` is already borrowed, because the loop
//! holds no runtime borrow across `DispatchMessageW` (see
//! `message_loop::handle_message`). Each call resolves the runtime through
//! [`with_runtime`], exactly like a window procedure.
//!
//! The target node is found by walking *this window's own* child windows
//! under the drop point ([`deepest_child_at`]) rather than asking
//! `WindowFromPoint`, which would answer with whatever window is topmost on
//! the desktop: OLE has already established that the drop is over this
//! window, and the question here is only which of its nodes.
//!
//! A component accepts a drag by answering `DragEnter`/`DragOver` with
//! `InputRequests::set_drop_effect`; the answer is applied when that
//! dispatch finishes and read back here before returning to OLE.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use rustnative_core::{DragData, DropEffect, Event, NodeId, Point};
use windows::Win32::Foundation::POINTL;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget,
    RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows_sys::Win32::Foundation::{HGLOBAL, HWND, POINT};

use super::super::dpi::node_point;
use super::super::runtime::Runtime;
use super::super::uia::reachable;
use super::super::win32::{best_effort, ignored_by_contract};
use super::pointer::{deepest_child_at, interested_ancestor};

/// `CF_UNICODETEXT`.
const CF_UNICODETEXT: u16 = 13;
/// `CF_HDROP`.
const CF_HDROP: u16 = 15;

/// One window's in-progress drag.
#[derive(Debug, Default)]
pub(crate) struct DragState {
    data: Option<DragData>,
    target: Option<NodeId>,
    /// The latest answer from the target's component.
    pub(crate) effect: DropEffect,
    /// The registered COM object, kept so the window can revoke it and so
    /// tests can drive it exactly as OLE does.
    pub(crate) registration: Option<IDropTarget>,
}

/// Registers `runtime`'s window as a drop target. Best effort: a thread
/// without OLE initialized (an application that initialized COM as
/// multithreaded before handing this thread to the framework) simply does
/// not accept drops.
pub(crate) fn register(runtime: &mut Runtime) {
    let target: IDropTarget = DropTarget { window: runtime.window as usize }.into();
    // SAFETY: `runtime.window` is this runtime's live top-level HWND, and
    // `target` is a valid `IDropTarget` OLE AddRefs for as long as the
    // registration lasts.
    let registered = unsafe { RegisterDragDrop(handle(runtime.window), &target) }.is_ok();
    best_effort(registered, "RegisterDragDrop", "the window does not accept drops");
    if registered {
        runtime.input.drag.registration = Some(target);
    }
}

/// Revokes the registration made by [`register`]; called from `WM_DESTROY`
/// while the window still exists, as `RevokeDragDrop` requires.
pub(crate) fn revoke(hwnd: HWND) {
    // SAFETY: `hwnd` is live inside its own `WM_DESTROY`. Revoking a window
    // that never registered (OLE was unavailable) is a refused no-op.
    ignored_by_contract(unsafe { RevokeDragDrop(handle(hwnd)) });
}

/// Forgets the registration `revoke` ended, once the window's runtime can
/// be reached.
pub(crate) fn forget(runtime: &mut Runtime) {
    runtime.input.drag.registration = None;
}

fn handle(hwnd: HWND) -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(hwnd)
}

fn to_native(effect: DropEffect) -> DROPEFFECT {
    match effect {
        DropEffect::Copy => DROPEFFECT_COPY,
        DropEffect::Move => DROPEFFECT_MOVE,
        DropEffect::Link => DROPEFFECT_LINK,
        DropEffect::None => DROPEFFECT_NONE,
    }
}

/// The effect to report to OLE: what the component asked for, if the drag
/// source allows it, otherwise nothing.
pub(crate) fn negotiate(requested: DropEffect, allowed: DROPEFFECT) -> DROPEFFECT {
    let wanted = to_native(requested);
    if wanted.0 & allowed.0 == 0 { DROPEFFECT_NONE } else { wanted }
}

/// Extracts the portable subset of a drag's data: files and plain text.
pub(crate) fn extract(data: &IDataObject) -> DragData {
    let mut drag = DragData::new();
    if let Some(files) = read_files(data) {
        drag = drag.with_files(files);
    }
    if let Some(text) = read_text(data) {
        drag = drag.with_text(text);
    }
    drag
}

fn format(format: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        // `TYMED_HGLOBAL` is a small positive flag (a constant clippy can
        // see is non-negative).
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// What `read` makes of the global memory `data` offers as `wanted`, if it
/// does.
fn with_memory<R>(
    data: &IDataObject,
    wanted: u16,
    read: impl FnOnce(HGLOBAL) -> Option<R>,
) -> Option<R> {
    let request = format(wanted);
    // SAFETY: `request` is a fully initialized `FORMATETC` that outlives
    // the call; a failure (format not offered) is an `Err`.
    let mut medium = unsafe { data.GetData(&raw const request) }.ok()?;
    // SAFETY: a `TYMED_HGLOBAL` medium's union holds an `HGLOBAL`.
    let answer = read(unsafe { medium.u.hGlobal }.0);
    // SAFETY: releases the medium `GetData` handed over, exactly once.
    unsafe { ReleaseStgMedium(&raw mut medium) };
    answer
}

fn read_files(data: &IDataObject) -> Option<Vec<PathBuf>> {
    // SAFETY: the `CF_HDROP` memory lent for this call.
    with_memory(data, CF_HDROP, |memory| unsafe { files_in(memory) })
}

fn read_text(data: &IDataObject) -> Option<String> {
    // SAFETY: the `CF_UNICODETEXT` memory lent for this call.
    with_memory(data, CF_UNICODETEXT, |memory| unsafe {
        crate::ffi::global_bytes(memory, crate::ffi::text_in)
    })
}

/// The files a `CF_HDROP` block names; `None` for one that is not whole.
///
/// # Safety
///
/// `memory` must be a global memory handle that stays allocated during the
/// call.
unsafe fn files_in(memory: HGLOBAL) -> Option<Vec<PathBuf>> {
    // Windows reads the list until it ends, also past the block's end, and
    // the block is another program's (`L6-F24`).
    // SAFETY: this function's own contract.
    if !unsafe { crate::ffi::global_bytes(memory, holds_a_whole_list) }? {
        return None;
    }
    // SAFETY: a live block with a whole list, as just seen; each answer is
    // written to the buffer passed, at most as long as that is.
    let query =
        |index, buffer: Option<&mut [u16]>| unsafe { DragQueryFileW(HDROP(memory), index, buffer) };
    let file = |index| {
        // A length asked for without a buffer leaves out the NUL.
        let mut buffer = vec![0; usize::try_from(query(index, None)).unwrap_or(0) + 1];
        let copied = query(index, Some(&mut buffer));
        buffer.truncate(usize::try_from(copied).unwrap_or(0));
        PathBuf::from(OsString::from_wide(&buffer))
    };
    // This index asks how many there are.
    Some((0..query(u32::MAX, None)).map(file).collect())
}

/// Whether `block` is a `DROPFILES` whose list ends within it: where the list
/// starts, a position, a flag, whether it is of UTF-16 units, and then names,
/// a NUL after each, up to an empty one.
fn holds_a_whole_list(block: &[u8]) -> bool {
    let number = |at: usize| {
        let bytes = block.get(at..at + 4)?;
        bytes.try_into().ok().map(u32::from_ne_bytes)
    };
    let (Some(start), Some(wide)) = (number(0), number(16)) else { return false };
    let Some(list) = usize::try_from(start).ok().and_then(|start| block.get(start..)) else {
        return false;
    };
    let mut name_is_empty = true;
    let mut ends = |nul: bool| std::mem::replace(&mut name_is_empty, nul) && nul;
    if wide == 0 {
        list.iter().any(|byte| ends(*byte == 0))
    } else {
        list.as_chunks::<2>().0.iter().any(|unit| ends(*unit == [0, 0]))
    }
}

fn screen_point(pt: POINTL) -> POINT {
    POINT { x: pt.x, y: pt.y }
}

/// The node a drag at `screen` is over; none in a window behind its dialog,
/// which takes no more from a drag than from a key.
fn target_at(runtime: &Runtime, screen: POINT) -> Option<NodeId> {
    if !reachable(runtime.window).enabled {
        return None;
    }
    let under = deepest_child_at(runtime.window, screen);
    interested_ancestor(runtime, under, rustnative_core::InputInterest::wants_drop)
}

fn local(runtime: &Runtime, id: NodeId, screen: POINT) -> Point {
    node_point(&runtime.renderer, id, screen).unwrap_or(Point::new(screen.x, screen.y))
}

/// Delivers a drag event to `target` and returns the component's answer.
fn ask(runtime: &mut Runtime, event: Event) -> DropEffect {
    runtime.input.drag.effect = DropEffect::None;
    if runtime.dispatch_or_quit(event) { runtime.input.drag.effect } else { DropEffect::None }
}

pub(crate) fn enter(runtime: &mut Runtime, data: DragData, screen: POINT) -> DropEffect {
    runtime.input.drag.data = Some(data.clone());
    runtime.input.drag.target = target_at(runtime, screen);
    match runtime.input.drag.target {
        Some(target) => {
            let position = local(runtime, target, screen);
            ask(runtime, Event::DragEnter { target, data, position })
        }
        None => DropEffect::None,
    }
}

fn over(runtime: &mut Runtime, screen: POINT) -> DropEffect {
    let data = runtime.input.drag.data.clone().unwrap_or_default();
    let next = target_at(runtime, screen);
    let previous = runtime.input.drag.target;
    if previous != next {
        runtime.input.drag.target = next;
        if let Some(previous) = previous
            && !runtime.dispatch_or_quit(Event::DragLeave { target: previous })
        {
            return DropEffect::None;
        }
        return match next {
            Some(target) => {
                let position = local(runtime, target, screen);
                ask(runtime, Event::DragEnter { target, data, position })
            }
            None => DropEffect::None,
        };
    }
    match next {
        Some(target) => {
            let position = local(runtime, target, screen);
            ask(runtime, Event::DragOver { target, data, position })
        }
        None => DropEffect::None,
    }
}

fn leave(runtime: &mut Runtime) {
    let state = std::mem::take(&mut runtime.input.drag.data);
    let target = runtime.input.drag.target.take();
    runtime.input.drag.effect = DropEffect::None;
    if let (Some(target), Some(_)) = (target, state) {
        runtime.dispatch_or_quit(Event::DragLeave { target });
    }
}

fn drop_on(runtime: &mut Runtime, data: DragData, screen: POINT) -> DropEffect {
    // The last answer stands only if the drop lands on the node that gave
    // it; a drop point on a different node (possible if no `DragOver`
    // arrived for the final movement) is re-asked first.
    let accepted = if target_at(runtime, screen) == runtime.input.drag.target {
        runtime.input.drag.effect
    } else {
        over(runtime, screen)
    };
    let target = runtime.input.drag.target.take();
    runtime.input.drag.data = None;
    runtime.input.drag.effect = DropEffect::None;
    match target {
        Some(target) if accepted != DropEffect::None => {
            let position = local(runtime, target, screen);
            if runtime.dispatch_or_quit(Event::Drop { target, data, position }) {
                accepted
            } else {
                DropEffect::None
            }
        }
        _ => DropEffect::None,
    }
}

/// The OLE-facing COM object, in its own module so the lint exceptions
/// its generated code needs stay scoped to it.
#[allow(
    clippy::ref_as_ptr,
    clippy::inline_always,
    reason = "`windows::core::implement` generates this module's COM plumbing; the \
              `#[inline(always)]` accessors and reference-to-pointer casts are its, not ours"
)]
mod com {
    use rustnative_core::DropEffect;
    use windows::Win32::Foundation::POINTL;
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{DROPEFFECT, IDropTarget, IDropTarget_Impl};
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::core::{Ref, implement};
    use windows_sys::Win32::Foundation::HWND;

    use super::super::super::context::with_runtime;
    use super::super::super::message_loop::guarded_com;
    use super::super::super::runtime::Runtime;
    use super::{drop_on, enter, extract, leave, negotiate, over, screen_point};

    /// The COM object OLE calls. Holds only its window's handle (as an integer,
    /// since a COM object must not assume which thread drops it) and resolves
    /// everything else through the runtime on each call.
    // `Agile = false`: `#[implement]` objects are agile by default —
    // they answer `IAgileObject` and aggregate the free-threaded marshaler,
    // so COM hands callers in *other* apartments a direct pointer and they
    // call in on their own threads. This object reaches the window's
    // `Runtime`, which belongs to the UI thread alone, so it must be
    // marshaled into the UI thread's single-threaded apartment instead.
    #[implement(IDropTarget, Agile = false)]
    pub(crate) struct DropTarget {
        pub(crate) window: usize,
    }

    impl DropTarget {
        fn run(&self, f: impl FnOnce(&mut Runtime) -> DropEffect) -> DropEffect {
            with_runtime(self.window as HWND, f).unwrap_or(DropEffect::None)
        }
    }

    /// Writes `effect` through OLE's out-pointer, which carries the source's
    /// allowed effects on the way in.
    ///
    /// # Safety
    ///
    /// `slot` must be the valid `pdwEffect` pointer OLE passed to this call.
    unsafe fn answer(slot: *mut DROPEFFECT, effect: DropEffect) {
        if slot.is_null() {
            return;
        }
        // SAFETY: forwarded from this function's contract.
        unsafe { *slot = negotiate(effect, *slot) };
    }

    impl IDropTarget_Impl for DropTarget_Impl {
        fn DragEnter(
            &self,
            data: Ref<'_, IDataObject>,
            _keys: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            guarded_com("IDropTarget::DragEnter", self.window, || {
                let drag = data.as_ref().map(extract).unwrap_or_default();
                let chosen = self.run(|runtime| enter(runtime, drag, screen_point(*pt)));
                // SAFETY: `effect` is OLE's `pdwEffect` for this call.
                unsafe { answer(effect, chosen) };
                Ok(())
            })
        }

        fn DragOver(
            &self,
            _keys: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            guarded_com("IDropTarget::DragOver", self.window, || {
                let chosen = self.run(|runtime| over(runtime, screen_point(*pt)));
                // SAFETY: as above.
                unsafe { answer(effect, chosen) };
                Ok(())
            })
        }

        fn DragLeave(&self) -> windows::core::Result<()> {
            guarded_com("IDropTarget::DragLeave", self.window, || {
                self.run(|runtime| {
                    leave(runtime);
                    DropEffect::None
                });
                Ok(())
            })
        }

        fn Drop(
            &self,
            data: Ref<'_, IDataObject>,
            _keys: MODIFIERKEYS_FLAGS,
            pt: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            guarded_com("IDropTarget::Drop", self.window, || {
                let drag = data.as_ref().map(extract).unwrap_or_default();
                let chosen = self.run(|runtime| drop_on(runtime, drag, screen_point(*pt)));
                // SAFETY: as above.
                unsafe { answer(effect, chosen) };
                Ok(())
            })
        }
    }
}

pub(crate) use com::DropTarget;

#[cfg(test)]
mod tests {
    use std::os::windows::ffi::OsStrExt;

    use super::*;
    use crate::ffi::GlobalMemory;

    #[test]
    fn negotiation_only_grants_what_the_source_allows() {
        let copy_or_move = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        assert_eq!(negotiate(DropEffect::Move, copy_or_move), DROPEFFECT_MOVE);
        assert_eq!(negotiate(DropEffect::Link, copy_or_move), DROPEFFECT_NONE);
        assert_eq!(negotiate(DropEffect::None, copy_or_move), DROPEFFECT_NONE);
    }

    /// A `DROPFILES` whose list starts at byte `start`, followed by `list`.
    fn block(start: u32, wide: bool, list: &[u16]) -> Vec<u16> {
        let start = [(start & 0xffff) as u16, (start >> 16) as u16];
        let header = [start[0], start[1], 0, 0, 0, 0, 0, 0, u16::from(wide), 0];
        [&header[..], list].concat()
    }

    /// What the program makes of `units` in a block of global memory.
    fn files(units: &[u16]) -> Option<Vec<PathBuf>> {
        let memory = GlobalMemory::holding(units).unwrap();
        // SAFETY: a live block this test owns.
        unsafe { files_in(memory.handle()) }
    }

    // L6-F24: the list is whatever the program the drag comes from made, and
    // `DragQueryFileW` reads one without an end on past its block: measured
    // on Windows 11 (26100), it named files longer than the block, and read
    // from a page that was not there.
    #[test]
    fn a_list_of_dropped_files_ends_with_its_block() {
        let wide = |names: &str| names.encode_utf16().collect::<Vec<u16>>();
        let two = Some(vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b c.txt")]);
        assert_eq!(files(&block(20, true, &wide("C:\\a.txt\0C:\\b c.txt\0\0"))), two);
        assert_eq!(files(&block(20, true, &[0, 0])), Some(Vec::new()), "a list of none");
        // Windows takes any units for a name, half a surrogate pair too, and
        // one changed on the way names no file.
        let odd = files(&block(20, true, &[0x43, 0x3a, 0x5c, 0xd800, 0x61, 0, 0])).unwrap();
        let units = odd.iter().map(|file| file.as_os_str().encode_wide().collect::<Vec<u16>>());
        assert_eq!(units.collect::<Vec<_>>(), [[0x43, 0x3a, 0x5c, 0xd800, 0x61]]);

        // The same in bytes, two to a unit.
        let bytes = b"C:\\a.txt\0C:\\b c.txt\0\0\0";
        let pairs: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_ne_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(files(&block(20, false, &pairs)), two, "a list of bytes");

        // 8 KB, the header's 20 bytes included, as large as asked for.
        let mut endless = block(20, true, &vec![u16::from(b'x'); 4086]);
        assert_eq!(files(&endless), None, "a name without an end");
        *endless.last_mut().unwrap() = 0;
        assert_eq!(files(&endless), None, "a list without an end");
        assert_eq!(files(&block(0x7fff_0000, true, &[0, 0])), None, "a list far outside");
        assert_eq!(files(&[20, 0, 0, 0]), None, "less than a header");
    }
}

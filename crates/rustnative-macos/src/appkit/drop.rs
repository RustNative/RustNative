//! Files and text dragged over a window, from this application or another.
//!
//! The window's content hears of them, and the framework finds the node. A
//! field of the system's has drops of its own, and hears first.

use objc2::ClassType;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSDragOperation, NSDraggingInfo, NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString,
    NSPasteboardURLReadingFileURLsOnlyKey,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSPoint, NSURL};
use rustnative_core::{DragData, DropEffect};

use super::answer;
use super::view::RnView;

/// What `board` carries. Nothing if it has a file without a path of its own:
/// taking the others would lose that one silently.
fn data_of(board: &NSPasteboard) -> DragData {
    // SAFETY: the option's key is the framework's constant, and its value a
    // number, as it is documented.
    let options = unsafe {
        NSDictionary::from_slices(
            &[NSPasteboardURLReadingFileURLsOnlyKey],
            &[NSNumber::new_bool(true).as_ref()],
        )
    };
    let wanted = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: `NSURL` can be read from a pasteboard, with that option.
    let files = unsafe { board.readObjectsForClasses_options(&wanted, Some(&options)) };
    let files = files.unwrap_or_default();
    if !files.is_empty() {
        let paths: Option<Vec<_>> = files
            .iter()
            // A reference to a file by its number is made a path first.
            .map(|file| file.downcast::<NSURL>().ok()?.filePathURL()?.to_file_path())
            .collect();
        return paths.map_or_else(DragData::new, |paths| DragData::new().with_files(paths));
    }
    // SAFETY: the type is the framework's constant.
    let text = unsafe { board.stringForType(NSPasteboardTypeString) };
    text.map_or_else(DragData::new, |text| DragData::new().with_text(text.to_string()))
}

const fn operation_of(effect: DropEffect) -> NSDragOperation {
    match effect {
        DropEffect::None => NSDragOperation::None,
        DropEffect::Copy => NSDragOperation::Copy,
        DropEffect::Move => NSDragOperation::Move,
        DropEffect::Link => NSDragOperation::Link,
    }
}

impl RnView {
    /// Hears of what is dragged over it.
    pub(crate) fn take_drops(&self) {
        // SAFETY: the types are the framework's constants.
        let types = unsafe { [NSPasteboardTypeFileURL, NSPasteboardTypeString] };
        self.registerForDraggedTypes(&NSArray::from_slice(&types));
    }

    fn place_of(&self, drag: &ProtocolObject<dyn NSDraggingInfo>) -> (f64, f64) {
        let NSPoint { x, y } = self.convertPoint_fromView(drag.draggingLocation(), None);
        (x, y)
    }

    /// What a drop now would do, of what the source allows.
    pub(super) fn dragged(&self, drag: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
        let (window, at) = (self.window_id(), self.place_of(drag));
        let data = data_of(&drag.draggingPasteboard());
        let effect = answer(window, |registry| registry.dragged(window, at, data));
        operation_of(effect.unwrap_or_default()) & drag.draggingSourceOperationMask()
    }

    pub(super) fn drag_left(&self) {
        let window = self.window_id();
        answer(window, |registry| registry.drag_left(window));
    }

    pub(super) fn dropped(&self, drag: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
        let (window, at) = (self.window_id(), self.place_of(drag));
        let data = data_of(&drag.draggingPasteboard());
        answer(window, |registry| registry.dropped(window, at, data)).unwrap_or(false)
    }
}

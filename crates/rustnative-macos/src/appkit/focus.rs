//! What has the keyboard in a window, and what is selected in it.

use objc2::rc::Retained;
use objc2_app_kit::{NSResponder, NSText, NSTextView, NSView, NSWindow};
use objc2_foundation::NSRange;

/// Where the keyboard is.
#[derive(Debug, Clone)]
pub(crate) struct Focus {
    /// The view that has it. A field does not itself: it is the delegate of
    /// the window's one field editor, which has it in the field's place.
    pub(crate) view: Retained<NSView>,
    /// What is selected in its text, and that text.
    selection: Option<(NSRange, String)>,
}

/// The field that `responder` edits the text of, or `responder` itself.
fn field_of(responder: &NSResponder) -> Option<Retained<NSView>> {
    let editor = responder.downcast_ref::<NSTextView>().filter(|text| text.isFieldEditor());
    let field = editor.and_then(|editor| {
        let delegate = editor.delegate()?;
        let object: &objc2::runtime::AnyObject = delegate.as_ref();
        object.downcast_ref::<NSView>().map(objc2::Message::retain)
    });
    field.or_else(|| responder.downcast_ref::<NSView>().map(objc2::Message::retain))
}

impl Focus {
    /// Where the keyboard is in `window`, if it is in a view.
    pub(crate) fn of(window: &NSWindow) -> Option<Self> {
        let responder = window.firstResponder()?;
        let view = field_of(&responder)?;
        let selection = responder
            .downcast_ref::<NSText>()
            .map(|text| (text.selectedRange(), text.string().to_string()));
        Some(Self { view, selection })
    }

    /// Whether it is in `view` or something inside it.
    pub(crate) fn is_in(&self, view: &NSView) -> bool {
        self.view.isDescendantOf(view)
    }

    /// Gives the keyboard back to the view that had it, with what was
    /// selected.
    pub(crate) fn give_back(&self, window: &NSWindow) {
        self.give_to(&self.view, window);
    }

    /// Gives the keyboard to `view`, which realizes the same node, and selects
    /// there what was selected if the text is the same.
    pub(crate) fn give_to(&self, view: &NSView, window: &NSWindow) {
        if !window.makeFirstResponder(Some(view)) {
            return;
        }
        let Some((range, content)) = &self.selection else { return };
        if let Some(responder) = window.firstResponder()
            && let Some(text) = responder.downcast_ref::<NSText>()
            && text.string().to_string() == *content
        {
            text.setSelectedRange(*range);
        }
    }
}

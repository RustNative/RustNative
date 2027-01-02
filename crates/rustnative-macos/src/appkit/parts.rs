//! What the system's controls lack for the framework: a state in which a
//! person can read a control but not change it, and a word about what they did
//! to it.
//!
//! A control that is read only keeps the keyboard and its look and does
//! nothing. `AppKit` would show the other state, and a screen reader say it,
//! before the component's is shown again.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class,
    msg_send, sel,
};
use objc2_app_kit::{
    NSButton, NSButtonCell, NSCell, NSControl, NSControlStateValueOn,
    NSControlTextDidChangeNotification, NSControlTextEditingDelegate, NSDatePicker,
    NSDatePickerCell, NSEvent, NSPopUpButton, NSPopUpButtonCell, NSSecureTextField,
    NSSecureTextFieldCell, NSSegmentedCell, NSSegmentedControl, NSSlider, NSSliderCell, NSStepper,
    NSStepperCell, NSSwitch, NSTableColumn, NSTableView, NSTableViewDataSource,
    NSTableViewDelegate, NSTextDelegate, NSTextField, NSTextFieldCell, NSTextFieldDelegate,
    NSTextInputClient as _, NSTextView, NSTextViewDelegate, NSUserInterfaceLayoutDirection, NSView,
};
use objc2_foundation::{
    NSArray, NSInteger, NSNotification, NSNotificationCenter, NSRect, NSString,
};
use rustnative_core::{Event, NodeId, WindowId};

use super::{Work, guarded, post};

/// Whether a person can change a control.
#[derive(Debug, Default)]
pub(crate) struct Held {
    read_only: Cell<bool>,
    /// Whether Enter presses it: a button and a link.
    enters: Cell<bool>,
    /// Whether Space does: a checkbox, a radio button, and a switch, too.
    spaces: Cell<bool>,
    /// Whether the arrows count it up and down: a slider.
    counts: Cell<bool>,
}

/// Return, and Enter of the keypad.
const ENTER: [u16; 2] = [36, 76];
const SPACE: u16 = 49;

/// The keys that change a control which has the keyboard: Space, Return,
/// Enter, the arrows, and those that go by pages.
const CHANGING: [u16; 11] = [36, 49, 76, 115, 116, 119, 121, 123, 124, 125, 126];

/// Where the key `code` takes `slider`, if it moves one: the arrows by one, the
/// pages by a tenth, Home and End to the ends.
fn counted(slider: &NSControl, code: u16) -> Option<f64> {
    let slider = slider.downcast_ref::<NSSlider>()?;
    let (min, max, value) = (slider.minValue(), slider.maxValue(), slider.doubleValue());
    let on = if slider.userInterfaceLayoutDirection() == NSUserInterfaceLayoutDirection::RightToLeft
    {
        -1.0
    } else {
        1.0
    };
    let page = ((max - min) / 10.0).round().max(1.0);
    let to = match code {
        115 => min,
        119 => max,
        116 => value + page,
        121 => value - page,
        123 => value - on,
        124 => value + on,
        125 => value - 1.0,
        126 => value + 1.0,
        _ => return None,
    };
    Some(to.clamp(min, max))
}

/// The names of the actions by which assistive technology changes a control.
const CHANGES: [&str; 4] = ["AXPress", "AXPick", "AXIncrement", "AXDecrement"];

/// `names`, which a control offers assistive technology, without those that
/// change it if it is `read_only`: what cannot be done is not offered, which
/// is how the system tells of it.
fn offered(names: Retained<NSArray<NSString>>, read_only: bool) -> Retained<NSArray<NSString>> {
    if !read_only {
        return names;
    }
    let kept: Vec<_> =
        names.iter().filter(|name| !CHANGES.contains(&name.to_string().as_str())).collect();
    NSArray::from_retained_slice(&kept)
}

/// In a test, says that `cell` was about to open its menu, if it has one, in
/// place of opening it.
#[cfg(test)]
fn opens_no_menu(cell: &NSCell) -> bool {
    let menu = cell.downcast_ref::<NSPopUpButtonCell>().is_some();
    if menu {
        super::testing::menu_opens();
    }
    menu
}

/// Whether the control that `cell` draws is read-only.
fn is_held(cell: &NSCell) -> bool {
    // SAFETY: the view is read on the main thread, where it lives.
    let view = unsafe { cell.controlView() };
    view.is_some_and(|view| view.downcast_ref::<NSControl>().is_some_and(says_held))
}

/// Whether `control` is read-only: it says so itself, or who it speaks to
/// does.
pub(crate) fn says_held(control: &NSControl) -> bool {
    let asks = sel!(rustNativeIsReadOnly);
    // SAFETY: the method, where there is one, is this module's own, which
    // takes nothing.
    unsafe {
        if control.respondsToSelector(asks) {
            return msg_send![control, rustNativeIsReadOnly];
        }
        control.target().is_some_and(|target| {
            target.downcast_ref::<Target>().is_some_and(|target| target.ivars().read_only.get())
        })
    }
}

macro_rules! held {
    (@cell) => { None };
    (@cell $cell:ident) => { Some(<$cell as ClassType>::class()) };
    ($($(#[$doc:meta])* $name:ident, $class:literal, $super:ty $(, $cell:ident)?;)*) => {$(
        define_class!(
            // SAFETY: the superclass asks nothing of a subclass that this one
            // does not do, and it has no `Drop`.
            $(#[$doc])*
            #[unsafe(super($super))]
            #[thread_kind = MainThreadOnly]
            #[name = $class]
            #[ivars = Held]
            #[derive(Debug)]
            pub(crate) struct $name;

            // SAFETY: nothing is asked of an implementation.
            unsafe impl NSObjectProtocol for $name {}

            impl $name {
                #[unsafe(method(mouseDown:))]
                fn mouse_down(&self, event: &NSEvent) {
                    if self.ivars().read_only.get() {
                        if let Some(window) = self.window().filter(|_| self.acceptsFirstResponder())
                        {
                            window.makeFirstResponder(Some(self));
                        }
                        return;
                    }
                    // SAFETY: the superclass's own method, given its own
                    // argument. It returns when the button is let go.
                    unsafe { msg_send![super(self), mouseDown: event] }
                }

                #[unsafe(method(keyDown:))]
                fn key_down(&self, event: &NSEvent) {
                    let Held { read_only, enters, spaces, counts } = self.ivars();
                    if read_only.get() && CHANGING.contains(&event.keyCode()) {
                        return;
                    }
                    let code = event.keyCode();
                    if (spaces.get() && code == SPACE) || (enters.get() && ENTER.contains(&code)) {
                        if !event.isARepeat() {
                            // SAFETY: nobody reads the sender.
                            let () = unsafe { msg_send![self, performClick: self] };
                        }
                        return;
                    }
                    if counts.get()
                        && let Some(value) = counted(self, code)
                    {
                        self.setDoubleValue(value);
                        // SAFETY: the control's own action, for its own target.
                        unsafe { self.sendAction_to(self.action(), self.target().as_deref()) };
                        return;
                    }
                    // SAFETY: the superclass's own method, given its own
                    // argument.
                    unsafe { msg_send![super(self), keyDown: event] }
                }

                #[unsafe(method(cellClass))]
                fn cell_class() -> Option<&'static AnyClass> {
                    held!(@cell $($cell)?)
                }

                #[unsafe(method(performClick:))]
                fn perform_click(&self, sender: Option<&AnyObject>) {
                    if !self.ivars().read_only.get() {
                        // SAFETY: the superclass's own method, given its own
                        // argument.
                        unsafe { msg_send![super(self), performClick: sender] }
                    }
                }

                #[unsafe(method(rustNativeIsReadOnly))]
                fn asked_read_only(&self) -> bool {
                    self.is_read_only()
                }

                // A control without a cell speaks for itself.
                #[unsafe(method_id(accessibilityActionNames))]
                fn action_names(&self) -> Retained<NSArray<NSString>> {
                    // SAFETY: the superclass's own method.
                    let names = unsafe { msg_send![super(self), accessibilityActionNames] };
                    offered(names, self.is_read_only())
                }

                #[unsafe(method(accessibilityPerformAction:))]
                fn perform_action(&self, action: &NSString) {
                    if !(self.is_read_only() && CHANGES.contains(&action.to_string().as_str())) {
                        // SAFETY: the superclass's own method, given its own
                        // argument.
                        unsafe { msg_send![super(self), accessibilityPerformAction: action] }
                    }
                }

                #[unsafe(method(accessibilityIsAttributeSettable:))]
                fn is_settable(&self, attribute: &NSString) -> bool {
                    !(self.is_read_only() && attribute.to_string() != "AXFocused")
                        // SAFETY: the superclass's own method, given its own
                        // argument.
                        && unsafe {
                            msg_send![super(self), accessibilityIsAttributeSettable: attribute]
                        }
                }
            }
        );

        impl $name {
            pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
                let this = Self::alloc(mtm).set_ivars(Held::default());
                // SAFETY: the superclass's own initializer.
                unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
            }

            /// Has the arrows count it up and down by one.
            #[allow(dead_code, reason = "only a slider is counted by it")]
            pub(crate) fn count_by_keys(&self) {
                self.ivars().counts.set(true);
            }

            /// Has Space press it once for each time it is, and Enter if it
            /// `enters`. (The system's controls answer Space only in the
            /// window that has the person's keyboard.)
            #[allow(dead_code, reason = "only buttons and switches are pressed by it")]
            pub(crate) fn press_by_keys(&self, enters: bool) {
                self.ivars().spaces.set(true);
                self.ivars().enters.set(enters);
            }

            #[allow(dead_code, reason = "a strip of tabs is never read-only")]
            pub(crate) fn set_read_only(&self, read_only: bool) {
                self.ivars().read_only.set(read_only);
            }

            #[allow(dead_code, reason = "the macro makes it for every control")]
            pub(crate) fn is_read_only(&self) -> bool {
                self.ivars().read_only.get()
            }
        }
    )*};
}

macro_rules! fields {
    ($($(#[$doc:meta])* $name:ident, $class:literal, $super:ty, $cell:ident, $cell_class:literal,
        $cell_super:ty;)*) => {$(
        define_class!(
            // SAFETY: the superclass asks nothing of a subclass that this one
            // does not do, and it has no `Drop`.
            $(#[$doc])*
            #[unsafe(super($cell_super))]
            #[thread_kind = MainThreadOnly]
            #[name = $cell_class]
            #[derive(Debug)]
            pub(crate) struct $cell;

            impl $cell {
                // The system shows what assistive technology writes, and
                // tells nobody.
                #[unsafe(method(accessibilitySetValue:forAttribute:))]
                fn set_value(&self, value: Option<&AnyObject>, attribute: &NSString) {
                    // SAFETY: read on the main thread, where the view lives.
                    let view = unsafe { self.controlView() };
                    if view.is_some_and(|view| super::is_under(&view)) {
                        return;
                    }
                    let before = self.stringValue();
                    // SAFETY: the superclass's own method, given its own
                    // arguments.
                    let () = unsafe {
                        msg_send![super(self), accessibilitySetValue: value, forAttribute: attribute]
                    };
                    if self.stringValue() != before {
                        // SAFETY: the view is read on the main thread, and the
                        // news is the framework's own, with its own sender.
                        unsafe {
                            NSNotificationCenter::defaultCenter().postNotificationName_object(
                                NSControlTextDidChangeNotification,
                                self.controlView().as_deref().map(AsRef::as_ref),
                            );
                        }
                    }
                }
            }
        );


        define_class!(
            // SAFETY: the superclass asks nothing of a subclass that this one
            // does not do, and it has no `Drop`.
            $(#[$doc])*
            #[unsafe(super($super))]
            #[thread_kind = MainThreadOnly]
            #[name = $class]
            #[derive(Debug)]
            pub(crate) struct $name;

            impl $name {
                #[unsafe(method(cellClass))]
                fn cell_class() -> Option<&'static AnyClass> {
                    Some($cell::class())
                }

                // A text that cannot be edited is read, selected, and copied:
                // the system would have only the mouse at it.
                #[unsafe(method(acceptsFirstResponder))]
                fn accepts_first_responder(&self) -> bool {
                    self.isEnabled() && self.isSelectable()
                }

                #[unsafe(method(becomeFirstResponder))]
                fn become_first_responder(&self) -> bool {
                    // SAFETY: the superclass's own method.
                    let became: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
                    if became && !self.isEditable() && self.currentEditor().is_none() {
                        // SAFETY: nobody reads the sender.
                        unsafe { self.selectText(None) };
                    }
                    became
                }
            }
        );

        impl $name {
            pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
                // SAFETY: the superclass's own initializer.
                unsafe { msg_send![Self::alloc(mtm), init] }
            }
        }
    )*};
}

fields! {
    /// One line of text.
    RnField, "RustNativeField", NSTextField, RnFieldCell, "RustNativeFieldCell", NSTextFieldCell;
    /// One that is not shown.
    RnSecret, "RustNativeSecret", NSSecureTextField, RnSecretCell, "RustNativeSecretCell",
        NSSecureTextFieldCell;
}

define_class!(
    // SAFETY: the superclass asks nothing of a subclass that this one does
    // not do, and it has no `Drop`.
    /// Several lines of text.
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeText"]
    #[derive(Debug)]
    pub(crate) struct RnText;

    impl RnText {
        // (Unlike a field's cell, it says itself that the text changed.)
        #[unsafe(method(setAccessibilityValue:))]
        fn set_accessibility_value(&self, value: Option<&AnyObject>) {
            if !super::is_under(self) {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), setAccessibilityValue: value] }
            }
        }

        #[unsafe(method(setAccessibilitySelectedText:))]
        fn set_accessibility_selected_text(&self, text: Option<&NSString>) {
            if !super::is_under(self) {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), setAccessibilitySelectedText: text] }
            }
        }
    }
);

macro_rules! cells {
    ($($(#[$doc:meta])* $name:ident, $class:literal, $super:ty;)*) => {$(
        define_class!(
            // SAFETY: the superclass asks nothing of a subclass that this one
            // does not do, and it has no `Drop`.
            $(#[$doc])*
            #[unsafe(super($super))]
            #[thread_kind = MainThreadOnly]
            #[name = $class]
            #[derive(Debug)]
            pub(crate) struct $name;

            impl $name {
                #[cfg(test)]
                #[unsafe(method(trackMouse:inRect:ofView:untilMouseUp:))]
                fn track_mouse(
                    &self,
                    event: &NSEvent,
                    rect: NSRect,
                    view: &NSView,
                    until_up: bool,
                ) -> bool {
                    opens_no_menu(self)
                        // SAFETY: the superclass's own method, given its own
                        // arguments.
                        || unsafe {
                            msg_send![
                                super(self),
                                trackMouse: event,
                                inRect: rect,
                                ofView: view,
                                untilMouseUp: until_up
                            ]
                        }
                }

                #[cfg(test)]
                #[unsafe(method(performClickWithFrame:inView:))]
                fn perform_click_with_frame(&self, rect: NSRect, view: &NSView) {
                    if !opens_no_menu(self) {
                        // SAFETY: the superclass's own method, given its own
                        // arguments.
                        unsafe {
                            msg_send![super(self), performClickWithFrame: rect, inView: view]
                        }
                    }
                }

                #[unsafe(method_id(accessibilityActionNames))]
                fn action_names(&self) -> Retained<NSArray<NSString>> {
                    // SAFETY: the superclass's own method.
                    let names = unsafe { msg_send![super(self), accessibilityActionNames] };
                    offered(names, is_held(self))
                }

                #[unsafe(method(accessibilityPerformAction:))]
                fn perform_action(&self, action: &NSString) {
                    if !(is_held(self) && CHANGES.contains(&action.to_string().as_str())) {
                        // SAFETY: the superclass's own method, given its own
                        // argument.
                        unsafe { msg_send![super(self), accessibilityPerformAction: action] }
                    }
                }

                #[unsafe(method(accessibilityIsAttributeSettable:))]
                fn is_settable(&self, attribute: &NSString) -> bool {
                    !(is_held(self) && attribute.to_string() != "AXFocused")
                        // SAFETY: the superclass's own method, given its own
                        // argument.
                        && unsafe {
                            msg_send![super(self), accessibilityIsAttributeSettable: attribute]
                        }
                }
            }
        );
    )*};
}

// Assistive technology speaks to the cell of a control that has one.
cells! {
    /// What a button shows.
    RnButtonCell, "RustNativeButtonCell", NSButtonCell;
    /// What a slider shows.
    RnSliderCell, "RustNativeSliderCell", NSSliderCell;
    /// What a button with a list of choices shows.
    RnSelectCell, "RustNativeSelectCell", NSPopUpButtonCell;
    /// What a date shows.
    RnDateCell, "RustNativeDateCell", NSDatePickerCell;
    /// What the arrows beside a number show.
    RnStepperCell, "RustNativeStepperCell", NSStepperCell;
    /// What a strip of tabs shows.
    RnTabsCell, "RustNativeTabsCell", NSSegmentedCell;
}

held! {
    /// A push button, a checkbox, a radio button, or a link.
    RnButton, "RustNativeButton", NSButton, RnButtonCell;
    /// A switch.
    RnSwitch, "RustNativeSwitch", NSSwitch;
    /// A slider.
    RnSlider, "RustNativeSlider", NSSlider, RnSliderCell;
    /// A button with a list of choices.
    RnSelect, "RustNativeSelect", NSPopUpButton, RnSelectCell;
    /// A list of rows.
    RnTable, "RustNativeTable", NSTableView;
    /// The arrows beside a number.
    RnStepper, "RustNativeStepper", NSStepper, RnStepperCell;
    /// A strip of tabs.
    RnTabs, "RustNativeTabs", NSSegmentedControl, RnTabsCell;
}

/// A date. The system draws one as it did years ago if it is of a subclass,
/// so the window holds the mouse and the keyboard back from one that is
/// read-only ([`held_date`]), and only its cell is ours.
pub(crate) fn date_picker(mtm: MainThreadMarker) -> Retained<NSDatePicker> {
    let picker = NSDatePicker::new(mtm);
    if let Some(cell) = picker.cell() {
        // SAFETY: the cell is of the class that `RnDateCell` is a subclass
        // of, to which it adds nothing that is stored.
        unsafe { AnyObject::set_class(&cell, RnDateCell::class()) };
    }
    picker
}

/// The read-only date that `view` is or is in.
pub(crate) fn held_date(view: &NSView) -> Option<Retained<NSView>> {
    let mut at = Some(view.retain());
    while let Some(view) = at {
        if view.downcast_ref::<NSDatePicker>().is_some() {
            return view.downcast_ref::<NSControl>().is_some_and(says_held).then_some(view);
        }
        at = super::parent_of(&view);
    }
    None
}

/// Whether the key `code` changes a control.
pub(crate) fn changes(code: u16) -> bool {
    CHANGING.contains(&code)
}

/// The number a person types.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Typing {
    /// Whether the field holds what they typed rather than the value.
    pub(crate) open: bool,
    /// The number last told of it.
    pub(crate) told: Option<i64>,
}

/// Who a control tells what a person did with it.
#[derive(Debug)]
pub(crate) struct Ivars {
    window: WindowId,
    node: Cell<NodeId>,
    /// Set while the framework changes a control that speaks of every change.
    pub(crate) quiet: Cell<bool>,
    /// The rows of a list.
    pub(crate) rows: RefCell<Vec<String>>,
    /// What is typed into a number's field.
    pub(crate) typing: Cell<Typing>,
    /// The ends of a number's range.
    pub(crate) range: Cell<(i64, i64)>,
    /// Whether a date is read-only.
    pub(crate) read_only: Cell<bool>,
    /// The component's number.
    pub(crate) value: Cell<i64>,
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeTarget"]
    // (In a box: an id is 16 bytes wide, and the runtime aligns no ivar so.)
    #[ivars = Box<Ivars>]
    #[derive(Debug)]
    pub(crate) struct Target;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        #[unsafe(method(pressed:))]
        fn pressed(&self, _sender: &AnyObject) {
            self.tell(Event::Click { target: self.node() });
        }

        #[unsafe(method(checked:))]
        fn checked(&self, sender: &NSButton) {
            self.tell(Event::Toggled {
                target: self.node(),
                on: sender.state() == NSControlStateValueOn,
            });
        }

        #[unsafe(method(switched:))]
        fn switched(&self, sender: &NSSwitch) {
            self.tell(Event::Toggled {
                target: self.node(),
                on: sender.state() == NSControlStateValueOn,
            });
        }

        #[unsafe(method(slid:))]
        fn slid(&self, sender: &NSControl) {
            self.tell(Event::ValueChanged {
                target: self.node(),
                value: rounded(sender.doubleValue()),
            });
        }

        #[unsafe(method(chosen:))]
        fn chosen(&self, sender: &NSPopUpButton) {
            self.tell(Event::SelectionChanged {
                target: self.node(),
                index: usize::try_from(sender.indexOfSelectedItem()).ok(),
            });
        }

        #[unsafe(method(tabbed:))]
        fn tabbed(&self, sender: &NSSegmentedControl) {
            if let Ok(index) = usize::try_from(sender.selectedSegment()) {
                self.tell(Event::TabSelected { target: self.node(), index });
            }
        }

        #[unsafe(method(dated:))]
        fn dated(&self, sender: &NSDatePicker) {
            if let Some(date) = super::date::of(&sender.dateValue()) {
                self.tell(Event::DateChanged { target: self.node(), date });
            }
        }

        #[unsafe(method(stepped:))]
        fn stepped(&self, sender: &NSStepper) {
            self.ivars().typing.set(Typing::default());
            self.tell(Event::ValueChanged {
                target: self.node(),
                value: rounded(sender.doubleValue()),
            });
        }
    }

    // SAFETY: each method has the signature that the protocol gives it.
    unsafe impl NSControlTextEditingDelegate for Target {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, notification: &NSNotification) {
            guarded("a field's change", Some(self.ivars().window), || (), || {
                // What an input method still composes is not typed yet.
                let composes = |field: &NSTextField| {
                    let editor = field.currentEditor();
                    editor.and_then(|it| it.downcast::<NSTextView>().ok())
                        .is_some_and(|editor| editor.hasMarkedText())
                };
                if let Some(field) = field_of(notification).filter(|field| !composes(field)) {
                    self.typed(&field);
                }
            });
        }

        // The arrow keys count a number up and down.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn does_command(&self, control: &NSControl, _: &NSTextView, command: Sel) -> bool {
            let by = i64::from(command == sel!(moveUp:)) - i64::from(command == sel!(moveDown:));
            by != 0 && self.counts(control, by)
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, notification: &NSNotification) {
            guarded("the end of typing", Some(self.ivars().window), || (), || {
                if let Some(field) = field_of(notification) {
                    self.done(&field);
                }
            });
        }
    }

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSTextFieldDelegate for Target {}

    // SAFETY: the method has the signature that the protocol gives it.
    unsafe impl NSTextDelegate for Target {
        #[unsafe(method(textDidChange:))]
        fn text_did_change(&self, notification: &NSNotification) {
            guarded("a text's change", Some(self.ivars().window), || (), || {
                let view = notification.object().and_then(|it| it.downcast::<NSTextView>().ok());
                if let Some(view) = view.filter(|view| !view.hasMarkedText()) {
                    let value = view.string().to_string();
                    self.tell(Event::TextChanged { target: self.node(), value });
                }
            });
        }
    }

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSTextViewDelegate for Target {}

    // SAFETY: the method has the signature that the protocol gives it.
    unsafe impl NSTableViewDataSource for Target {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> NSInteger {
            NSInteger::try_from(self.ivars().rows.borrow().len()).unwrap_or(NSInteger::MAX)
        }
    }

    // SAFETY: each method has the signature that the protocol gives it.
    unsafe impl NSTableViewDelegate for Target {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            table: &NSTableView,
            _column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<NSView>> {
            self.row_view(table, row)
        }

        #[unsafe(method(tableView:shouldSelectRow:))]
        fn should_select_row(&self, table: &NSTableView, _row: NSInteger) -> bool {
            // The framework's own choice goes past this.
            !table.downcast_ref::<RnTable>().is_some_and(RnTable::is_read_only)
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_did_change(&self, notification: &NSNotification) {
            let table = notification.object().and_then(|it| it.downcast::<NSTableView>().ok());
            if let Some(table) = table.filter(|_| !self.ivars().quiet.get()) {
                self.tell(Event::SelectionChanged {
                    target: self.node(),
                    index: usize::try_from(table.selectedRow()).ok(),
                });
            }
        }
    }
);

/// Who `field` tells what is typed in it.
pub(crate) fn target_of(field: &NSTextField) -> Option<Retained<Target>> {
    let delegate = field.delegate()?;
    let object: &AnyObject = delegate.as_ref();
    object.downcast_ref::<Target>().map(objc2::Message::retain)
}

fn field_of(notification: &NSNotification) -> Option<Retained<NSTextField>> {
    notification.object()?.downcast().ok()
}

impl Target {
    /// The label that shows `row` of a list.
    fn row_view(&self, table: &NSTableView, row: NSInteger) -> Option<Retained<NSView>> {
        let rows = self.ivars().rows.borrow();
        let text = rows.get(usize::try_from(row).ok()?)?;
        let label = NSTextField::labelWithString(&NSString::from_str(text), self.mtm());
        label.setFont(table.font().as_deref());
        Some(Retained::into_super(Retained::into_super(label)))
    }

    pub(crate) fn new(window: WindowId, node: NodeId, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Box::new(Ivars {
            read_only: Cell::new(false),
            window,
            node: Cell::new(node),
            quiet: Cell::new(false),
            rows: RefCell::default(),
            typing: Cell::default(),
            range: Cell::new((i64::MIN, i64::MAX)),
            value: Cell::new(0),
        }));
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), init] }
    }

    pub(crate) fn node(&self) -> NodeId {
        self.ivars().node.get()
    }

    /// Speaks for another node from now on.
    pub(crate) fn speak_for(&self, node: NodeId) {
        self.ivars().node.set(node);
    }

    /// Whether what the control says now is no person's doing. Returns whether
    /// it was so before.
    pub(crate) fn set_quiet(&self, quiet: bool) -> bool {
        self.ivars().quiet.replace(quiet)
    }

    /// Takes the rows of a list. Whether they are others than before.
    pub(crate) fn takes_rows(&self, rows: &[String]) -> bool {
        let changed = *self.ivars().rows.borrow() != rows;
        if changed {
            self.ivars().rows.replace(rows.to_vec());
        }
        changed
    }

    /// Takes the component's number and its range. Whether the field is to
    /// show it: what a person is typing stays as it is while the component
    /// answers it, or says nothing new.
    pub(crate) fn takes_number(&self, value: i64, range: (i64, i64)) -> bool {
        self.ivars().range.set(range);
        let before = self.ivars().value.replace(value);
        let typing = self.ivars().typing.get();
        !typing.open || (typing.told != Some(value) && value != before)
    }

    fn tell(&self, event: Event) {
        post(Work::Event(self.ivars().window, event));
    }

    /// Has `control` say here what a person does with it, by `action`.
    pub(crate) fn hear(&self, control: &NSControl, action: Sel) {
        // SAFETY: this object has the methods that `controls` names, each of
        // which takes the kind of control it is given to; the control's
        // object holds this one for as long as the control.
        unsafe {
            control.setTarget(Some(self));
            control.setAction(Some(action));
        }
    }

    /// As the delegate of a field.
    pub(crate) fn hear_field(&self, field: &NSTextField) {
        // SAFETY: the field does not hold its delegate, and its object holds
        // this one for as long as the field.
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
    }

    /// As the delegate of a list and the source of its rows.
    pub(crate) fn hear_table(&self, table: &NSTableView) {
        // SAFETY: as `hear_field`.
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(self)));
            table.setDelegate(Some(ProtocolObject::from_ref(self)));
        }
    }

    /// Whether the field is one for a number.
    fn is_number(&self) -> bool {
        self.ivars().range.get() != (i64::MIN, i64::MAX)
    }

    /// A person typed into `field`. A number that its range permits is told
    /// as it is typed; one it does not, the 5 on the way to 50 in a field
    /// from 10 on, is not.
    fn typed(&self, field: &NSTextField) {
        let text = field.stringValue().to_string();
        if !self.is_number() {
            self.tell(Event::TextChanged { target: self.node(), value: text });
            return;
        }
        let (min, max) = self.ivars().range.get();
        let number = text.trim().parse::<i64>().ok().filter(|number| (min..=max).contains(number));
        let before = self.ivars().typing.get();
        let news = number.filter(|number| {
            before.told != Some(*number) && (before.open || *number != self.ivars().value.get())
        });
        self.ivars().typing.set(Typing { open: true, told: number.or(before.told) });
        if let Some(value) = news {
            self.tell(Event::ValueChanged { target: self.node(), value });
        }
    }

    /// A person counts the number in `control` on by `by`. Whether it is one
    /// that they may change.
    fn counts(&self, control: &NSControl, by: i64) -> bool {
        let field = control.downcast_ref::<NSTextField>().filter(|field| field.isEditable());
        let Some(field) = field.filter(|_| self.is_number()) else { return false };
        let (min, max) = self.ivars().range.get();
        let typed = self.ivars().typing.take().open.then(|| field.stringValue().to_string());
        let from = typed
            .and_then(|typed| typed.trim().parse::<f64>().ok())
            .map_or(self.ivars().value.get(), rounded);
        let number = from.saturating_add(by).clamp(min, max);
        field.setStringValue(&NSString::from_str(&number.to_string()));
        if number != self.ivars().value.get() {
            self.tell(Event::ValueChanged { target: self.node(), value: number });
        }
        true
    }

    /// A person is done with `field`: what they typed is brought into its
    /// range, and told if that is news.
    pub(crate) fn done(&self, field: &NSTextField) {
        let typing = self.ivars().typing.take();
        if !self.is_number() || !typing.open {
            return;
        }
        let (min, max) = self.ivars().range.get();
        let text = field.stringValue().to_string();
        let value = self.ivars().value.get();
        let number = text.trim().parse::<f64>().map_or(value, rounded).clamp(min, max);
        field.setStringValue(&NSString::from_str(&number.to_string()));
        if number != value {
            self.tell(Event::ValueChanged { target: self.node(), value: number });
        }
    }
}

/// The selectors of [`Target`].
pub(crate) mod says {
    use objc2::runtime::Sel;

    use super::sel;

    pub(crate) fn pressed() -> Sel {
        sel!(pressed:)
    }
    pub(crate) fn checked() -> Sel {
        sel!(checked:)
    }
    pub(crate) fn switched() -> Sel {
        sel!(switched:)
    }
    pub(crate) fn slid() -> Sel {
        sel!(slid:)
    }
    pub(crate) fn chosen() -> Sel {
        sel!(chosen:)
    }
    pub(crate) fn tabbed() -> Sel {
        sel!(tabbed:)
    }
    pub(crate) fn dated() -> Sel {
        sel!(dated:)
    }
    pub(crate) fn stepped() -> Sel {
        sel!(stepped:)
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "a control's value, rounded, in the range its ends gave it"
)]
pub(crate) fn rounded(value: f64) -> i64 {
    value.round() as i64
}

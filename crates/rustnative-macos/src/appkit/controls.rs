//! Making, updating, painting, and placing what realizes each node
//! (`docs/macos.md`, "How the tree is realized").
//!
//! | Node | View |
//! |---|---|
//! | Column, Row | `RnView`; inside an `NSScrollView` when it scrolls |
//! | Label | `NSTextField`, as a label that wraps |
//! | Button | `NSButton`, a push button |
//! | `TextInput` | `NSTextField`; `NSSecureTextField` when masked |
//! | `TabBar` | `NSSegmentedControl` |
//! | Checkbox, Radio | `NSButton` of that type |
//! | Toggle | `NSSwitch` beside its label |
//! | Slider | `NSSlider` |
//! | Progress | `NSProgressIndicator`, a bar |
//! | Select | `NSPopUpButton` |
//! | `ListBox` | `NSTableView` in an `NSScrollView` |
//! | `DatePicker` | `NSDatePicker`, a field with a calendar over it |
//! | Spinner | `NSTextField` beside an `NSStepper` |
//! | Separator | `NSBox`, a separator |
//! | Link | `NSButton` without a border, in the link colour |
//! | `MultilineText` | `NSTextView` in an `NSScrollView` |
//! | Image | `NSImageView` |
//! | Canvas | `RnView` |
//! | Surface | an `RnSurface`, with a Metal layer, in an `RnView` |
//! | Foreign | the application's own view, or the system's content (`super::foreign`) |
//!
//! Each is a control of the system in its own look. A style that the control
//! cannot show puts it, without its bezel, into an `RnView` that does.

use std::cell::RefCell;
use std::collections::HashSet;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{ClassType as _, DefinedClass as _, MainThreadMarker, Message as _, msg_send};
use objc2_app_kit::{
    NSAccessibility as _, NSAttributedStringNSStringDrawing as _, NSBezelStyle, NSBorderType,
    NSBox, NSBoxType, NSButtonType, NSColor, NSControl, NSControlStateValueOff,
    NSControlStateValueOn, NSDatePicker, NSDatePickerElementFlags, NSDatePickerStyle, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSImageScaling, NSImageView,
    NSLineBreakMode, NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView,
    NSSegmentSwitchTracking, NSTableViewStyle, NSTextAlignment, NSTextField, NSTextView,
    NSUserInterfaceLayoutDirection, NSView, NSWindowOrderingMode, NSWritingDirection,
};
use objc2_foundation::{
    NSAttributedString, NSCalendar, NSCalendarIdentifierGregorian, NSDictionary, NSIndexSet,
    NSPoint, NSRect, NSSize, NSString, NSTimeZone,
};
use rustnative_apple::mappers::MappedProperty;
use rustnative_apple::runtime::{Painted, overflow_of, scrolls, takes_text};
use rustnative_core::{
    Control, ControlState, LayoutDirection, NodeId, NodeKind, Overflow, Rect, Size, TreeNode,
    WindowId,
};

use super::foreign::Foreign;
use super::metal::Drawable;
use super::parts::{
    RnButton, RnField, RnSecret, RnSelect, RnSlider, RnStepper, RnSwitch, RnTable, RnTabs, RnText,
    Target, date_picker, says,
};
use super::shadow::Shadow;
use super::styling::{Fonts, Look, Looks, ns_color};
use super::view::{RnView, Tells};
use crate::{Error, mappers};

/// The space between a control and the label or the arrows beside it.
const BESIDE: f64 = 6.0;

/// The views a node is made of.
#[derive(Debug)]
pub(crate) enum Part {
    Layout(Retained<RnView>),
    Scroll(Retained<NSScrollView>, Retained<RnView>),
    Label(Retained<NSTextField>),
    Button(Retained<RnButton>),
    Field(Retained<NSTextField>),
    Tabs(Retained<RnTabs>),
    Check(Retained<RnButton>),
    Toggle { row: Retained<RnView>, switch: Retained<RnSwitch>, label: Retained<NSTextField> },
    Slider(Retained<RnSlider>),
    Progress(Retained<NSProgressIndicator>),
    Select(Retained<RnSelect>),
    List(Retained<NSScrollView>, Retained<RnTable>),
    Date(Retained<NSDatePicker>),
    Number { row: Retained<RnView>, field: Retained<NSTextField>, stepper: Retained<RnStepper> },
    Separator(Retained<NSBox>),
    Link(Retained<RnButton>),
    Text(Retained<NSScrollView>, Retained<NSTextView>),
    Image(Retained<NSImageView>),
    Canvas(Retained<RnView>),
    Surface(Retained<RnView>, Drawable),
    Foreign(Foreign),
}

/// `view` as the plain view it is.
fn plain(view: &NSView) -> Retained<NSView> {
    view.retain()
}

impl Part {
    /// The view that all of it is in.
    pub(crate) fn view(&self) -> Retained<NSView> {
        match self {
            Self::Layout(view) | Self::Canvas(view) | Self::Surface(view, _) => plain(view),
            Self::Foreign(foreign) => plain(&foreign.view),
            Self::Scroll(view, _) | Self::List(view, _) | Self::Text(view, _) => plain(view),
            Self::Label(view) | Self::Field(view) => plain(view),
            Self::Button(view) | Self::Check(view) | Self::Link(view) => plain(view),
            Self::Tabs(view) => plain(view),
            Self::Toggle { row, .. } | Self::Number { row, .. } => plain(row),
            Self::Slider(view) => plain(view),
            Self::Progress(view) => plain(view),
            Self::Select(view) => plain(view),
            Self::Date(view) => plain(view),
            Self::Separator(view) => plain(view),
            Self::Image(view) => plain(view),
        }
    }

    /// The view that has the keyboard, and that assistive technology reads.
    pub(crate) fn speaker(&self) -> Retained<NSView> {
        match self {
            Self::Scroll(_, content) => plain(content),
            Self::List(_, table) => plain(table),
            Self::Text(_, text) => plain(text),
            Self::Toggle { switch, .. } => plain(switch),
            Self::Number { field, .. } => plain(field),
            _ => self.view(),
        }
    }

    /// What makes another kind of foreign view another object.
    fn foreign(&self) -> Option<&str> {
        match self {
            Self::Foreign(foreign) => Some(&foreign.kind),
            _ => None,
        }
    }

    /// Whether it is the application's or the system's own and no control, and
    /// so cannot be told that it is not to be used.
    fn needs_seal(&self) -> bool {
        matches!(self, Self::Foreign(foreign) if foreign.view.downcast_ref::<NSControl>().is_none())
    }

    /// Where the children of a container go.
    pub(crate) fn content(&self) -> Option<&Retained<RnView>> {
        match self {
            Self::Layout(view) | Self::Scroll(_, view) | Self::Canvas(view) => Some(view),
            _ => None,
        }
    }

    /// The controls a person can use or not.
    pub(crate) fn controls(&self) -> Vec<Retained<NSControl>> {
        fn of(control: &NSControl) -> Retained<NSControl> {
            control.retain()
        }
        match self {
            Self::Label(view) | Self::Field(view) => vec![of(view)],
            Self::Button(view) | Self::Check(view) | Self::Link(view) => vec![of(view)],
            Self::Tabs(view) => vec![of(view)],
            Self::Toggle { switch, label, .. } => vec![of(switch), of(label)],
            Self::Slider(view) => vec![of(view)],
            Self::Select(view) => vec![of(view)],
            Self::List(_, table) => vec![of(table)],
            Self::Date(view) => vec![of(view)],
            Self::Number { field, stepper, .. } => vec![of(field), of(stepper)],
            _ => Vec::new(),
        }
    }
}

/// Which views a node needs: another shape is another object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    Plain,
    Scrolling,
    Secret,
    Control(&'static str),
}

/// The shape a node is realized in.
pub(crate) fn shape_of(node: &TreeNode) -> Shape {
    match node.kind {
        NodeKind::Column | NodeKind::Row if scrolls(node) => Shape::Scrolling,
        NodeKind::TextInput if node.masked => Shape::Secret,
        NodeKind::Control => {
            node.control.as_ref().map_or(Shape::Plain, |control| Shape::Control(variant(control)))
        }
        _ => Shape::Plain,
    }
}

/// The name of a control's variant, which decides its view.
const fn variant(control: &Control) -> &'static str {
    match control {
        Control::Checkbox { .. } => "checkbox",
        Control::Radio { .. } => "radio",
        Control::Toggle { .. } => "toggle",
        Control::Slider { .. } => "slider",
        Control::Progress { .. } => "progress",
        Control::Select { .. } => "select",
        Control::ListBox { .. } => "list-box",
        Control::DatePicker { .. } => "date-picker",
        Control::Spinner { .. } => "spinner",
        Control::Link { .. } => "link",
        Control::MultilineText { .. } => "multiline-text",
        Control::Image { .. } => "image",
        _ => "separator",
    }
}

/// What realizes one node.
#[derive(Debug)]
pub(crate) struct HostObject {
    pub(crate) kind: NodeKind,
    shape: Shape,
    pub(crate) part: Part,
    /// The box around the part, if its style needs one.
    boxed: Option<Retained<RnView>>,
    /// What lies over the part in its box, while it is not to be used.
    seal: Option<Retained<NSView>>,
    /// Whether the part has the system's own box.
    bezel: bool,
    /// What the box casts around itself, behind it.
    shadow: Option<Retained<Shadow>>,
    /// Who the part tells what a person does.
    target: Option<Retained<Target>>,
    looks: Looks,
    /// Which way it reads.
    direction: std::cell::Cell<LayoutDirection>,
    /// Where it was placed last.
    placed: std::cell::Cell<Option<Rect>>,
    disabled: bool,
    /// What assistive technology was told that the system's control does not
    /// say by itself.
    told: std::cell::Cell<super::accessibility::Told>,
    /// Hears the part scroll.
    _watch: Option<super::Watch>,
}

impl Drop for HostObject {
    fn drop(&mut self) {
        if self.has_part() {
            super::note_node(&self.part.view(), None);
            if let Part::Foreign(foreign) = &self.part
                && let Some(control) = foreign.view.downcast_ref::<NSControl>()
            {
                hold(control, false);
            }
        }
        if let Some(around) = &self.boxed {
            super::note_node(around, None);
        }
    }
}

thread_local! {
    /// The application's own controls that cannot be used because their node
    /// says so, by address. One that the application itself turned off is not
    /// the framework's to turn on.
    static HELD: RefCell<HashSet<usize>> = RefCell::default();
}

/// Keeps a person from using `control`, which the application made, or lets
/// them again.
fn hold(control: &NSControl, held: bool) {
    let address = super::address(control);
    let changes = HELD.try_with(|all| {
        let mut all = all.borrow_mut();
        if held { control.isEnabled() && all.insert(address) } else { all.remove(&address) }
    });
    if changes == Ok(true) {
        control.setEnabled(!held);
    }
}

/// Creates what realizes `node` in `window`, with its content.
pub(crate) fn create(
    node: &TreeNode,
    window: WindowId,
    fonts: &Fonts,
    mtm: MainThreadMarker,
) -> Result<HostObject, Error> {
    let target = Target::new(window, node.id, mtm);
    let part = match node.kind {
        NodeKind::Column | NodeKind::Row if scrolls(node) => scrolling(window, mtm),
        NodeKind::Column | NodeKind::Row => Part::Layout(RnView::new(window, Tells::Nothing, mtm)),
        NodeKind::Label => Part::Label(label(mtm)),
        NodeKind::Button => {
            let button = push_button(mtm);
            button.press_by_keys(true);
            target.hear(&button, says::pressed());
            Part::Button(button)
        }
        NodeKind::TextInput => {
            let field = if node.masked {
                Retained::into_super(Retained::into_super(RnSecret::new(mtm)))
            } else {
                Retained::into_super(RnField::new(mtm))
            };
            single_line(&field);
            target.hear_field(&field);
            Part::Field(field)
        }
        NodeKind::TabBar => {
            let tabs = RnTabs::new(mtm);
            tabs.setTrackingMode(NSSegmentSwitchTracking::SelectOne);
            target.hear(&tabs, says::tabbed());
            Part::Tabs(tabs)
        }
        NodeKind::Control => {
            control_part(node.control.as_ref().unwrap_or(&Control::Separator), &target, mtm)
        }
        NodeKind::Canvas => Part::Canvas(RnView::new(window, Tells::Nothing, mtm)),
        NodeKind::Surface => {
            if let Some(kind) = &node.foreign {
                let foreign = super::foreign::create(kind, node.id, mtm)?;
                // From now on it is this node's, if it was another's.
                super::note_node(&foreign.view, Some(node.id));
                Part::Foreign(foreign)
            } else {
                let around = RnView::new(window, Tells::Nothing, mtm);
                let drawable = Drawable::within(&around, window, mtm);
                Part::Surface(around, drawable)
            }
        }
    };
    let watch = match &part {
        Part::Scroll(scroll, _) => Some(super::watch_scrolling(scroll, window)),
        _ => None,
    };
    let object = HostObject {
        _watch: watch,
        kind: node.kind,
        shape: shape_of(node),
        part,
        boxed: None,
        seal: None,
        bezel: true,
        shadow: None,
        target: Some(target),
        looks: Looks::default(),
        direction: std::cell::Cell::new(LayoutDirection::Ltr),
        placed: std::cell::Cell::default(),
        disabled: false,
        told: std::cell::Cell::default(),
    };
    object.dress(fonts);
    object.update(node);
    Ok(object)
}

fn scrolling(window: WindowId, mtm: MainThreadMarker) -> Part {
    let scroll = NSScrollView::new(mtm);
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setDrawsBackground(false);
    scroll.setBorderType(NSBorderType::NoBorder);
    let content = RnView::new(window, Tells::Nothing, mtm);
    scroll.setDocumentView(Some(&content));
    Part::Scroll(scroll, content)
}

/// A label that breaks its lines where it has to.
pub(crate) fn label(mtm: MainThreadMarker) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::new(), mtm);
    label.setSelectable(false);
    label
}

pub(crate) fn push_button(mtm: MainThreadMarker) -> Retained<RnButton> {
    let button = RnButton::new(mtm);
    button.setButtonType(NSButtonType::MomentaryPushIn);
    button.setBezelStyle(NSBezelStyle::Push);
    button
}

fn single_line(field: &NSTextField) {
    field.setUsesSingleLineMode(true);
    field.setLineBreakMode(NSLineBreakMode::ByClipping);
    if let Some(cell) = field.cell() {
        cell.setScrollable(true);
    }
}

/// What realizes `control`.
pub(crate) fn control_part(control: &Control, target: &Target, mtm: MainThreadMarker) -> Part {
    match control {
        Control::Checkbox { .. } | Control::Radio { .. } => {
            let button = RnButton::new(mtm);
            let radio = matches!(control, Control::Radio { .. });
            button.setButtonType(if radio { NSButtonType::Radio } else { NSButtonType::Switch });
            button.press_by_keys(false);
            wrap(&button);
            target.hear(&button, says::checked());
            Part::Check(button)
        }
        Control::Toggle { .. } => {
            let row = RnView::new(WindowId::PRIMARY, Tells::Nothing, mtm);
            let (switch, label) = (RnSwitch::new(mtm), label(mtm));
            switch.press_by_keys(false);
            target.hear(&switch, says::switched());
            row.addSubview(&switch);
            row.addSubview(&label);
            // A switch has no words: the label beside it is its name.
            super::accessibility::element_of(&label).setAccessibilityElement(false);
            Part::Toggle { row, switch, label }
        }
        Control::Slider { .. } => {
            let slider = RnSlider::new(mtm);
            slider.setContinuous(true);
            slider.count_by_keys();
            target.hear(&slider, says::slid());
            Part::Slider(slider)
        }
        Control::Progress { .. } => {
            let bar = NSProgressIndicator::new(mtm);
            bar.setStyle(NSProgressIndicatorStyle::Bar);
            bar.setMinValue(0.0);
            bar.setMaxValue(100.0);
            bar.setIndeterminate(false);
            Part::Progress(bar)
        }
        Control::Select { .. } => {
            let select = RnSelect::new(mtm);
            select.setAutoenablesItems(false);
            select.press_by_keys(false);
            target.hear(&select, says::chosen());
            Part::Select(select)
        }
        Control::ListBox { .. } => list(target, mtm),
        Control::DatePicker { .. } => {
            let date = date_picker(mtm);
            date.setDatePickerStyle(NSDatePickerStyle::TextFieldAndStepper);
            date.setDatePickerElements(NSDatePickerElementFlags::YearMonthDay);
            date.setPresentsCalendarOverlay(true);
            // SAFETY: the framework's constant.
            let gregorian = unsafe { NSCalendarIdentifierGregorian };
            date.setCalendar(NSCalendar::calendarWithIdentifier(gregorian).as_deref());
            date.setTimeZone(Some(&NSTimeZone::timeZoneForSecondsFromGMT(0)));
            target.hear(&date, says::dated());
            Part::Date(date)
        }
        Control::Spinner { .. } => {
            let row = RnView::new(WindowId::PRIMARY, Tells::Nothing, mtm);
            let (field, stepper) = (RnField::new(mtm), RnStepper::new(mtm));
            let field: Retained<NSTextField> = Retained::into_super(field);
            single_line(&field);
            stepper.setValueWraps(false);
            // The number has the keyboard, and the arrow keys with it.
            stepper.setRefusesFirstResponder(true);
            target.hear_field(&field);
            target.hear(&stepper, says::stepped());
            row.addSubview(&field);
            row.addSubview(&stepper);
            Part::Number { row, field, stepper }
        }
        Control::Link { .. } => {
            let link = RnButton::new(mtm);
            link.press_by_keys(true);
            link.setButtonType(NSButtonType::MomentaryPushIn);
            link.setBordered(false);
            link.setAlignment(NSTextAlignment::Natural);
            wrap(&link);
            target.hear(&link, says::pressed());
            Part::Link(link)
        }
        Control::MultilineText { .. } => several_lines(target, mtm),
        Control::Image { .. } => {
            let image = NSImageView::new(mtm);
            image.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            Part::Image(image)
        }
        _ => {
            let line = NSBox::new(mtm);
            line.setBoxType(NSBoxType::Separator);
            Part::Separator(line)
        }
    }
}

/// Has a button show its words on as many lines as its width takes.
fn wrap(button: &RnButton) {
    if let Some(cell) = button.cell() {
        cell.setWraps(true);
        cell.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
    }
}

fn list(target: &Target, mtm: MainThreadMarker) -> Part {
    use objc2_app_kit::NSTableColumn;
    let table = RnTable::new(mtm);
    let column = NSTableColumn::initWithIdentifier(mtm.alloc(), &NSString::from_str("rows"));
    table.addTableColumn(&column);
    table.setHeaderView(None);
    table.setStyle(NSTableViewStyle::FullWidth);
    table.setAllowsMultipleSelection(false);
    table.setAllowsEmptySelection(true);
    target.hear_table(&table);
    let scroll = NSScrollView::new(mtm);
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setDocumentView(Some(&table));
    Part::List(scroll, table)
}

fn several_lines(target: &Target, mtm: MainThreadMarker) -> Part {
    // SAFETY: the superclass's own method, which makes what it is asked of;
    // `mtm` says that this is the main thread.
    let scroll: Retained<NSScrollView> =
        unsafe { msg_send![RnText::class(), scrollablePlainDocumentContentTextView] };
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setAutohidesScrollers(true);
    let text = scroll
        .documentView()
        .and_then(|view| view.downcast::<NSTextView>().ok())
        .unwrap_or_else(|| NSTextView::new(mtm));
    text.setRichText(false);
    text.setAllowsUndo(true);
    text.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(target)));
    Part::Text(scroll, text)
}

/// Shows `text` in `field` unless it does already: writing what it has would
/// move the caret of who types in it.
fn show_text(field: &NSTextField, text: &str) {
    if field.stringValue().to_string() != text {
        field.setStringValue(&NSString::from_str(text));
    }
}

/// Lets a person change what is in `field`, or only read and copy it.
fn set_editable(field: &NSTextField, editable: bool) {
    if field.isEditable() == editable {
        return;
    }
    // Who has the keyboard in it goes on at the same place, in an editor that
    // was given to the field as it is now.
    let window = field.window();
    let focus = window.as_ref().and_then(|window| super::focus::Focus::of(window));
    field.setEditable(editable);
    field.setSelectable(true);
    if let (Some(window), Some(focus)) = (window, focus.filter(|focus| focus.is_in(field))) {
        focus.give_back(&window);
    }
}

const fn state(on: bool) -> objc2_app_kit::NSControlStateValue {
    if on { NSControlStateValueOn } else { NSControlStateValueOff }
}

impl HostObject {
    /// The view its container holds.
    pub(crate) fn view(&self) -> Retained<NSView> {
        self.boxed.as_ref().map_or_else(|| self.part.view(), |around| plain(around))
    }

    /// The view behind it in the same container, which shows what it casts.
    pub(crate) fn shadow(&self) -> Option<&Retained<Shadow>> {
        self.shadow.as_ref()
    }

    /// Whether the part is still its own: a view that the application keeps may
    /// by now be another node's, the last one that it was given to.
    pub(crate) fn has_part(&self) -> bool {
        let Part::Foreign(foreign) = &self.part else { return true };
        let node = self.target.as_ref().map(|target| target.node());
        node.is_some() && super::noted(&foreign.view) == node
    }

    /// Whether another node shows all that there was of it.
    pub(crate) fn is_empty(&self) -> bool {
        self.boxed.is_none() && !self.has_part()
    }

    /// Takes it out of its container.
    pub(crate) fn detach(&self) {
        if let Some(shadow) = &self.shadow {
            shadow.removeFromSuperview();
        }
        if let Some(around) = &self.boxed {
            around.removeFromSuperview();
        }
        if self.has_part() {
            self.part.view().removeFromSuperview();
        }
    }

    /// The view that shows the look of the box.
    pub(crate) fn face(&self) -> Option<&Retained<RnView>> {
        match &self.part {
            Part::Layout(view) | Part::Canvas(view) | Part::Surface(view, _) => Some(view),
            _ => self.boxed.as_ref(),
        }
    }

    /// Whether it reads from right to left.
    pub(crate) fn is_rtl(&self) -> bool {
        self.direction.get().is_rtl()
    }

    /// Whether it can no longer realize `node`.
    pub(crate) fn needs_replacement(&self, node: &TreeNode) -> bool {
        let same = |kind| matches!(kind, NodeKind::Column | NodeKind::Row);
        let kinds = self.kind == node.kind || (same(self.kind) && same(node.kind));
        !kinds
            || self.shape != shape_of(node)
            || self.part.foreign() != node.foreign.as_deref()
            || self.told.get().is_gone(node)
    }

    /// Runs `change`, which changes the control for the framework: what the
    /// control says about it is no person's doing.
    fn quietly(&self, change: impl FnOnce()) {
        let Some(target) = &self.target else { return change() };
        let before = target.set_quiet(true);
        change();
        target.set_quiet(before);
    }

    /// Notes what assistive technology was told of it.
    pub(crate) fn note_told(&self, told: super::accessibility::Told) {
        self.told.set(told);
    }

    /// The words on it, if it is a button or a link.
    fn title(&self) -> Option<Retained<NSString>> {
        match &self.part {
            Part::Button(button) | Part::Link(button) | Part::Check(button) => Some(button.title()),
            _ => None,
        }
    }

    /// Shows `node`'s content.
    pub(crate) fn update(&self, node: &TreeNode) {
        let title = self.title();
        self.note(node);
        if !self.has_part() {
            return;
        }
        // What a mapper writes is no person's doing either.
        self.quietly(|| {
            let view = self.part.speaker();
            mappers::apply(&view, node, MappedProperty::Text, || self.show(node));
        });
        if self.title() != title {
            // The colour went with the words that had it.
            self.styled(node, || self.dress_colour(self.looks.of(self.state())));
        }
    }

    /// Does `dress`, or what the application's mappers do in its place or
    /// after it.
    pub(crate) fn styled(&self, node: &TreeNode, dress: impl FnOnce()) {
        if !self.has_part() {
            return;
        }
        mappers::apply(&self.part.speaker(), node, MappedProperty::Style, dress);
    }

    /// Notes which node its views and what they say are of.
    fn note(&self, node: &TreeNode) {
        if self.has_part() {
            super::note_node(&self.part.view(), Some(node.id));
        }
        if let Some(around) = &self.boxed {
            super::note_node(around, Some(node.id));
        }
        if let Some(target) = &self.target {
            target.speak_for(node.id);
        }
    }

    fn show(&self, node: &TreeNode) {
        let text = node.text.as_deref().unwrap_or_default();
        let read_only = node.accessibility.is_read_only();
        match &self.part {
            Part::Label(label) => show_text(label, text),
            Part::Button(button) => {
                if button.title().to_string() != text {
                    button.setTitle(&NSString::from_str(text));
                }
            }
            Part::Field(field) => {
                set_editable(field, !read_only);
                show_text(field, text);
            }
            Part::Tabs(tabs) => {
                if let Some(strip) = &node.tabs {
                    show_tabs(tabs, strip);
                }
            }
            Part::Canvas(view) => {
                if let Some(list) = &node.draw_list {
                    view.set_draw_list(list);
                }
            }
            _ => {
                if let Some(control) = &node.control {
                    self.update_control(control, read_only);
                }
            }
        }
    }

    /// Shows what `control` says.
    pub(crate) fn update_control(&self, control: &Control, read_only: bool) {
        update_part(&self.part, self.target.as_deref(), control, read_only);
    }

    /// Shows `node`'s look, whether it is there, and whether it can be used.
    pub(crate) fn paint(&mut self, node: &TreeNode, painted: &Painted<'_>, fonts: &Fonts) {
        if !self.has_part() {
            return;
        }
        let changed = std::mem::replace(&mut self.disabled, node.disabled) != node.disabled;
        self.set_usable(node);
        let view = self.part.speaker();
        mappers::apply(&view, node, MappedProperty::Style, || {
            self.paint_look(node, painted, fonts, changed);
        });
        if let Some(overflow) = overflow_of(node) {
            self.view().setClipsToBounds(overflow != Overflow::Visible);
        }
        mappers::apply(&view, node, MappedProperty::Visibility, || self.show_hidden(node.hidden));
        self.set_opacity(f64::from(painted.opacity.get()));
        self.set_sealed(node.disabled);
    }

    /// Lays a view over one of the application's or the system's own, which
    /// cannot be told that it is not to be used, and takes the keyboard out of
    /// it; or takes that away. (A control can: [`Self::set_usable`].)
    fn set_sealed(&mut self, sealed: bool) {
        let around = self.boxed.as_ref().filter(|_| sealed && self.part.needs_seal());
        if around.is_some() == self.seal.is_some() {
            return;
        }
        if let Some(seal) = self.seal.take() {
            seal.removeFromSuperview();
        }
        let Some(around) = around else { return };
        self.seal = Some(super::window::shield_over(around));
        if let Some(window) = around.window()
            && super::focus::Focus::of(&window).is_some_and(|focus| focus.is_in(around))
        {
            window.makeFirstResponder(None);
        }
    }

    /// Lets a person use it, or not.
    fn set_usable(&self, node: &TreeNode) {
        for control in self.part.controls() {
            if control.isEnabled() == node.disabled {
                control.setEnabled(!node.disabled);
            }
        }
        match &self.part {
            Part::Text(_, text) => {
                text.setEditable(!node.disabled && !node.accessibility.is_read_only());
                text.setSelectable(!node.disabled);
            }
            Part::Foreign(foreign) => {
                if let Some(control) = foreign.view.downcast_ref::<NSControl>() {
                    hold(control, node.disabled);
                }
            }
            _ => {}
        }
        if let Some(content) = self.part.content() {
            content.set_focusable(node.accessibility.is_focusable() && !node.disabled);
            content.set_takes_text(takes_text(node) && !node.disabled && !node.hidden);
        }
    }

    /// Shows the look that `node`'s style says, which has `changed` if it can
    /// no longer be used as before.
    fn paint_look(&mut self, node: &TreeNode, painted: &Painted<'_>, fonts: &Fonts, changed: bool) {
        let looks = super::styling::looks_of(node, painted);
        let container = matches!(self.part, Part::Layout(_) | Part::Canvas(_) | Part::Surface(..));
        let bare = !container && looks.needs_box();
        let needs = !container
            && (looks.needs_view()
                || node.cursor.is_some()
                || (node.disabled && self.part.needs_seal()));
        let moves = needs != self.boxed.is_some()
            || bare == self.bezel
            || self.looks.padding != looks.padding;
        if needs != self.boxed.is_some() {
            self.set_boxed(needs, node.id);
        }
        if bare == self.bezel {
            self.bezel = !bare;
            self.set_bezel(!bare);
        }
        let casts = looks.casts();
        if casts != self.shadow.is_some() {
            self.set_shadow(casts);
        }
        let changed = self.looks != looks || changed;
        self.looks = looks.clone();
        if let Some(face) = self.face() {
            face.set_disabled(node.disabled);
            face.set_looks(looks);
            face.set_cursor(node.cursor);
        }
        if changed || self.face().is_some() {
            self.dress(fonts);
        } else {
            self.dress_font(fonts, &Look::default());
        }
        if let Some(rect) = self.placed.get().filter(|_| moves) {
            self.place(rect);
        }
    }

    /// The state its look is for.
    fn state(&self) -> ControlState {
        match self.face() {
            Some(face) => face.state(),
            None if self.disabled => ControlState::Disabled,
            None => ControlState::Normal,
        }
    }

    fn show_hidden(&self, hidden: bool) {
        let view = self.view();
        if view.isHidden() != hidden {
            view.setHidden(hidden);
        }
        if let Some(shadow) = &self.shadow {
            shadow.setHidden(hidden);
        }
    }

    pub(crate) fn set_opacity(&self, opacity: f64) {
        if !self.has_part() {
            return;
        }
        let view = self.view();
        if (view.alphaValue() - opacity).abs() > f64::EPSILON {
            view.setAlphaValue(opacity);
        }
        if let Some(shadow) = &self.shadow {
            shadow.setAlphaValue(opacity);
        }
    }

    /// Puts the part into a box of its own, or takes it out.
    fn set_boxed(&mut self, boxed: bool, node: NodeId) {
        self.seal = None;
        let (before, part) = (self.view(), self.part.view());
        let container = super::parent_of(&before);
        let window = part.window();
        let focus = window.as_ref().and_then(|window| super::focus::Focus::of(window));
        let inside = focus.filter(|focus| focus.is_in(&part));
        self.boxed = if boxed {
            let mtm = MainThreadMarker::from(&*part);
            let around = RnView::new(WindowId::PRIMARY, Tells::Nothing, mtm);
            around.setFrame(before.frame());
            if let Some(container) = &container {
                container.replaceSubview_with(&before, &around);
            }
            around.addSubview(&part);
            around.set_focused(inside.is_some());
            // The box says these for both.
            part.setAlphaValue(1.0);
            part.setHidden(false);
            super::note_node(&around, Some(node));
            Some(around)
        } else {
            super::note_node(&before, None);
            part.removeFromSuperview();
            if let Some(container) = &container {
                container.replaceSubview_with(&before, &part);
            }
            None
        };
        if let (Some(window), Some(focus)) = (window, inside) {
            focus.give_back(&window);
        }
    }

    /// Whether the part has the system's own box.
    fn set_bezel(&self, bezel: bool) {
        let border = if bezel { NSBorderType::BezelBorder } else { NSBorderType::NoBorder };
        match &self.part {
            Part::Button(button) => button.setBordered(bezel),
            Part::Select(select) => select.setBordered(bezel),
            Part::Field(field) | Part::Number { field, .. } => {
                field.setBezeled(bezel);
                field.setDrawsBackground(bezel);
            }
            Part::Date(date) => {
                date.setBezeled(bezel);
                date.setDrawsBackground(bezel);
            }
            Part::List(scroll, table) => {
                scroll.setBorderType(border);
                scroll.setDrawsBackground(bezel);
                let clear =
                    if bezel { NSColor::controlBackgroundColor() } else { NSColor::clearColor() };
                table.setBackgroundColor(&clear);
            }
            Part::Text(scroll, text) => {
                scroll.setBorderType(border);
                scroll.setDrawsBackground(bezel);
                text.setDrawsBackground(bezel);
            }
            _ => {}
        }
    }

    fn set_shadow(&mut self, casts: bool) {
        if let Some(shadow) = self.shadow.take() {
            shadow.removeFromSuperview();
        }
        if !casts {
            return;
        }
        let view = self.view();
        let shadow = Shadow::new(MainThreadMarker::from(&*view));
        if let Some(container) = super::parent_of(&view) {
            let below = NSWindowOrderingMode::Below;
            container.addSubview_positioned_relativeTo(&shadow, below, Some(&view));
        }
        self.shadow = Some(shadow);
    }

    /// Shows the look of the state it is in now.
    pub(crate) fn dress(&self, fonts: &Fonts) {
        let look = self.looks.of(self.state());
        if let Some(shadow) = &self.shadow {
            shadow.set_look(look);
            shadow.surround(self.view().frame());
        }
        self.dress_font(fonts, look);
        self.dress_colour(look);
    }

    fn dress_font(&self, fonts: &Fonts, look: &Look) {
        let typography = self.looks.of(ControlState::Normal).typography.as_ref();
        let font = fonts.of(look.typography.as_ref().or(typography));
        for control in self.part.controls() {
            if control.font().as_deref() != Some(&*font) {
                control.setFont(Some(&font));
            }
        }
        if let Part::List(_, table) = &self.part {
            table.setRowHeight(row_height(&font));
        }
        if let Part::Text(_, text) = &self.part
            && text.font().as_deref() != Some(&*font)
        {
            text.setFont(Some(&font));
        }
    }

    fn dress_colour(&self, look: &Look) {
        let color = look.foreground.map(ns_color);
        match &self.part {
            Part::Label(text) | Part::Toggle { label: text, .. } => {
                text.setTextColor(Some(&color.unwrap_or_else(NSColor::labelColor)));
            }
            Part::Field(text) | Part::Number { field: text, .. } => {
                text.setTextColor(Some(&color.unwrap_or_else(NSColor::controlTextColor)));
            }
            Part::Text(_, text) => {
                text.setTextColor(Some(&color.unwrap_or_else(NSColor::textColor)));
            }
            Part::Date(date) => {
                date.setTextColor(&color.unwrap_or_else(NSColor::controlTextColor));
            }
            Part::Link(link) => {
                colour_title(link, Some(&color.unwrap_or_else(NSColor::linkColor)));
            }
            Part::Button(button) | Part::Check(button) => colour_title(button, color.as_deref()),
            _ => {}
        }
    }

    /// Places it at `rect` in its container.
    pub(crate) fn place(&self, rect: Rect) {
        self.placed.set(Some(rect));
        if self.is_empty() {
            return;
        }
        let frame = NSRect::new(
            NSPoint::new(f64::from(rect.x), f64::from(rect.y)),
            NSSize::new(f64::from(rect.width), f64::from(rect.height)),
        );
        let view = self.view();
        if let Some(around) = &self.boxed {
            set_frame(around, frame);
            around.fit_look();
            self.place_within(NSRect::new(NSPoint::ZERO, frame.size));
        } else {
            // The system's controls are larger than they look.
            set_frame(&view, view.frameForAlignmentRect(frame));
            if let Some(face) = self.face() {
                face.fit_look();
            }
        }
        if let Some(shadow) = &self.shadow {
            shadow.surround(frame);
        }
        self.part.arrange(self.direction.get());
    }

    /// Places the part in its box.
    fn place_within(&self, bounds: NSRect) {
        if !self.has_part() {
            return;
        }
        let mut inner = bounds;
        if let Some(padding) = self.looks.padding {
            let [top, end, bottom, start] =
                [padding.top, padding.end, padding.bottom, padding.start].map(f64::from);
            let left = if self.direction.get().is_rtl() { end } else { start };
            inner.origin = NSPoint::new(left, top);
            inner.size = NSSize::new(
                (bounds.size.width - start - end).max(0.0),
                (bounds.size.height - top - bottom).max(0.0),
            );
        }
        // One line of text is in the middle of its box, as in the system's.
        if let Part::Field(field) = &self.part
            && !self.bezel
        {
            let height = field.intrinsicContentSize().height.min(inner.size.height);
            inner.origin.y += ((inner.size.height - height) / 2.0).floor();
            inner.size.height = height;
        }
        let part = self.part.view();
        set_frame(&part, part.frameForAlignmentRect(inner));
    }

    /// Has it and what it is made of read in `direction`.
    pub(crate) fn turn(&self, direction: LayoutDirection) {
        self.direction.set(direction);
        let (reads, writes) = if direction.is_rtl() {
            (NSUserInterfaceLayoutDirection::RightToLeft, NSWritingDirection::RightToLeft)
        } else {
            (NSUserInterfaceLayoutDirection::LeftToRight, NSWritingDirection::LeftToRight)
        };
        if !self.has_part() {
            return;
        }
        let view = self.part.view();
        if view.userInterfaceLayoutDirection() != reads {
            view.setUserInterfaceLayoutDirection(reads);
            self.part.speaker().setUserInterfaceLayoutDirection(reads);
        }
        for control in self.part.controls() {
            control.setUserInterfaceLayoutDirection(reads);
            if control.baseWritingDirection() != writes {
                control.setBaseWritingDirection(writes);
            }
        }
        if let Part::Text(_, text) = &self.part {
            text.setBaseWritingDirection(writes);
        }
    }
}

/// `height` of a list's rows in `font`.
pub(crate) fn row_height(font: &NSFont) -> f64 {
    (font.ascender() - font.descender() + font.leading()).ceil() + 8.0
}

fn set_frame(view: &NSView, frame: NSRect) {
    if view.frame() != frame {
        view.setFrame(frame);
    }
}

/// Shows a button's words in `color`, or in the system's own without one.
fn colour_title(button: &RnButton, color: Option<&NSColor>) {
    let title = button.title();
    let Some(color) = color else {
        // Plain words take the system's colour again.
        if button.attributedTitle().length() > 0 {
            button.setTitle(&title);
        }
        return;
    };
    let font = button.font().unwrap_or_else(|| NSFont::systemFontOfSize(0.0));
    let style = objc2_app_kit::NSMutableParagraphStyle::new();
    style.setAlignment(button.alignment());
    if let Some(cell) = button.cell() {
        style.setLineBreakMode(cell.lineBreakMode());
    }
    // SAFETY: the keys are the framework's constants, and each value is of
    // the class that its key's documentation names.
    let attributes: Retained<NSDictionary<NSString, AnyObject>> = unsafe {
        NSDictionary::from_slices(
            &[
                NSForegroundColorAttributeName,
                NSFontAttributeName,
                objc2_app_kit::NSParagraphStyleAttributeName,
            ],
            &[color.as_ref(), font.as_ref(), style.as_ref()],
        )
    };
    // SAFETY: as above.
    let words = unsafe {
        NSAttributedString::initWithString_attributes(
            <NSAttributedString as objc2::AnyThread>::alloc(),
            &title,
            Some(&attributes),
        )
    };
    button.setAttributedTitle(&words);
}

fn show_tabs(tabs: &RnTabs, strip: &rustnative_core::Tabs) {
    let labels = strip.labels();
    let count = isize::try_from(labels.len()).unwrap_or(0);
    if tabs.segmentCount() != count {
        tabs.setSegmentCount(count);
    }
    for (index, label) in (0..count).zip(labels) {
        let shown = tabs.labelForSegment(index).map(|shown| shown.to_string());
        if shown.as_deref() != Some(label.as_str()) {
            tabs.setLabel_forSegment(&NSString::from_str(label), index);
        }
    }
    let selected = isize::try_from(strip.selected()).unwrap_or(-1);
    if tabs.selectedSegment() != selected && selected < count {
        tabs.setSelectedSegment(selected);
    }
}

#[allow(clippy::cast_precision_loss, reason = "control values are small integers")]
const fn real(value: i64) -> f64 {
    value as f64
}

/// Shows in `part` what `control` says.
pub(crate) fn update_part(
    part: &Part,
    target: Option<&Target>,
    control: &Control,
    read_only: bool,
) {
    match (part, control) {
        (
            Part::Check(check),
            Control::Checkbox { label, checked: on } | Control::Radio { label, selected: on },
        ) => {
            check.set_read_only(read_only);
            if check.title().to_string() != *label {
                check.setTitle(&NSString::from_str(label));
            }
            if check.state() != state(*on) {
                check.setState(state(*on));
            }
        }
        (Part::Toggle { switch, label, .. }, Control::Toggle { label: text, on }) => {
            switch.set_read_only(read_only);
            show_text(label, text);
            if switch.state() != state(*on) {
                switch.setState(state(*on));
            }
        }
        (Part::Slider(slider), Control::Slider { value, min, max }) => {
            slider.set_read_only(read_only);
            slider.setMinValue(real(*min.min(max)));
            slider.setMaxValue(real(*max.max(min)));
            slider.setDoubleValue(real(*value));
        }
        (Part::Number { field, stepper, .. }, Control::Spinner { value, min, max }) => {
            let (min, max) = (*min.min(max), *max.max(min));
            stepper.set_read_only(read_only);
            stepper.setMinValue(real(min));
            stepper.setMaxValue(real(max));
            stepper.setIncrement(1.0);
            stepper.setDoubleValue(real(*value));
            set_editable(field, !read_only);
            if target.is_none_or(|target| target.takes_number(*value, (min, max))) {
                show_text(field, &value.to_string());
            }
        }
        (Part::Progress(bar), Control::Progress { percent }) => {
            let unknown = percent.is_none();
            if bar.isIndeterminate() != unknown {
                bar.setIndeterminate(unknown);
            }
            // SAFETY: nobody sends it.
            unsafe {
                if unknown {
                    bar.startAnimation(None);
                } else {
                    bar.stopAnimation(None);
                }
            }
            if let Some(percent) = percent {
                bar.setDoubleValue(f64::from((*percent).min(100)));
            }
        }
        (Part::Select(select), Control::Select { options, selected }) => {
            select.set_read_only(read_only);
            let shown: Vec<String> =
                select.itemTitles().iter().map(|title| title.to_string()).collect();
            if shown != *options {
                show_options(select, options);
            }
            let wanted = selected.and_then(|index| isize::try_from(index).ok()).unwrap_or(-1);
            if select.indexOfSelectedItem() != wanted {
                select.selectItemAtIndex(wanted);
            }
        }
        (Part::List(_, table), Control::ListBox { items, selected }) => {
            table.set_read_only(read_only);
            if target.is_some_and(|target| target.takes_rows(items)) {
                table.reloadData();
            }
            let wanted = selected.filter(|index| *index < items.len());
            if usize::try_from(table.selectedRow()).ok() != wanted {
                let rows = wanted.map_or_else(NSIndexSet::indexSet, NSIndexSet::indexSetWithIndex);
                table.selectRowIndexes_byExtendingSelection(&rows, false);
            }
        }
        (Part::Date(picker), Control::DatePicker { date }) => {
            if let Some(target) = target {
                target.ivars().read_only.set(read_only);
            }
            if super::date::of(&picker.dateValue()) != Some(*date) {
                picker.setDateValue(&super::date::begin(*date));
            }
        }
        (Part::Link(link), Control::Link { text }) => {
            if link.title().to_string() != *text {
                link.setTitle(&NSString::from_str(text));
            }
        }
        (Part::Text(_, view), Control::MultilineText { value }) => {
            view.setEditable(!read_only);
            if view.string().to_string() != *value {
                view.setString(&NSString::from_str(value));
            }
        }
        (Part::Image(view), Control::Image { image }) => {
            view.setImage(super::canvas::ns_image(image).as_deref());
        }
        _ => {}
    }
}

/// Lists `options`. The button's own way to add one takes away another with
/// the same words.
fn show_options(select: &RnSelect, options: &[String]) {
    select.removeAllItems();
    let Some(menu) = select.menu() else { return };
    for option in options {
        // SAFETY: an item without an action has none to send.
        unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(option),
                None,
                &NSString::new(),
            );
        }
    }
}

impl Part {
    /// Places what the part is made of in the size it has.
    pub(crate) fn arrange(&self, direction: LayoutDirection) {
        let (row, first, second, grows_first) = match self {
            Self::Toggle { row, switch, label } => (row, plain(switch), plain(label), false),
            Self::Number { row, field, stepper } => (row, plain(field), plain(stepper), true),
            Self::List(scroll, table) => {
                if let Some(column) = table.tableColumns().firstObject() {
                    column.setWidth(scroll.contentSize().width);
                }
                return;
            }
            _ => return,
        };
        let size = row.bounds().size;
        let (fixed, grown) = if grows_first { (&second, &first) } else { (&first, &second) };
        let takes = fixed.intrinsicContentSize();
        let rest = (size.width - takes.width - BESIDE).max(0.0);
        let natural = match self {
            Self::Toggle { label, .. } => text_size(label, Some(rest)).height,
            _ => grown.intrinsicContentSize().height,
        };
        let at_start = |width: f64| if direction.is_rtl() { size.width - width } else { 0.0 };
        let at_end = |width: f64| if direction.is_rtl() { 0.0 } else { size.width - width };
        let middle = |height: f64| ((size.height - height) / 2.0).floor().max(0.0);
        let (fixed_x, grown_x) = if grows_first {
            (at_end(takes.width), at_start(rest))
        } else {
            (at_start(takes.width), at_end(rest))
        };
        let height = natural.min(size.height);
        for (view, x, size) in
            [(fixed, fixed_x, takes), (grown, grown_x, NSSize::new(rest, height))]
        {
            let frame = NSRect::new(NSPoint::new(x, middle(size.height)), size);
            set_frame(view, view.frameForAlignmentRect(frame));
        }
    }

    /// How large it is by itself, its words on lines of `width` at most.
    pub(crate) fn natural_size(&self, width: Option<f64>) -> NSSize {
        /// A field or a bar is as wide as its container says; this is its
        /// width where that says nothing.
        const FIELD: f64 = 160.0;
        let or_field = |size: NSSize| {
            NSSize::new(if size.width < 0.0 { FIELD } else { size.width }, size.height)
        };
        match self {
            Self::Label(label) => text_size(label, width),
            Self::Check(button) | Self::Link(button) => {
                let Some(cell) = button.cell() else { return button.intrinsicContentSize() };
                let whole = button.intrinsicContentSize();
                match width.filter(|width| *width < whole.width) {
                    None => whole,
                    Some(width) => {
                        let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(width, TALL));
                        let size = cell.cellSizeForBounds(bounds);
                        NSSize::new(size.width.min(width), size.height)
                    }
                }
            }
            Self::Toggle { switch, label, .. } => {
                let switch = switch.intrinsicContentSize();
                let rest = width.map(|width| (width - switch.width - BESIDE).max(1.0));
                let label = text_size(label, rest);
                let words = if label.width > 0.0 { label.width + BESIDE } else { 0.0 };
                NSSize::new(switch.width + words, switch.height.max(label.height))
            }
            Self::Number { field, stepper, .. } => {
                let stepper = stepper.intrinsicContentSize();
                let own = field.intrinsicContentSize();
                let words = field.attributedStringValue().size().width + 16.0;
                NSSize::new(
                    words.max(48.0) + BESIDE + stepper.width,
                    own.height.max(stepper.height),
                )
            }
            Self::List(_, table) => {
                let rows = table.numberOfRows();
                #[allow(clippy::cast_precision_loss, reason = "a number of rows")]
                let height =
                    rows.max(1) as f64 * (table.rowHeight() + table.intercellSpacing().height);
                let widest = (0..rows)
                    .filter_map(|row| table.viewAtColumn_row_makeIfNecessary(0, row, true))
                    .map(|label| label.fittingSize().width)
                    .fold(0.0, f64::max);
                NSSize::new(widest.max(80.0) + 24.0, height + 2.0)
            }
            Self::Text(_, text) => {
                let line = text.font().map_or(16.0, |font| row_height(&font) - 8.0);
                NSSize::new(1.5 * FIELD, 4.0 * line + 2.0)
            }
            Self::Image(image) => image.image().map_or(NSSize::ZERO, |image| image.size()),
            Self::Separator(_) => NSSize::new(1.0, 1.0),
            other => or_field(other.view().intrinsicContentSize()),
        }
    }
}

/// Taller than any text.
const TALL: f64 = 1.0e6;

/// The size of `label`'s words, on lines of `width` at most.
pub(crate) fn text_size(label: &NSTextField, width: Option<f64>) -> NSSize {
    let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(width.unwrap_or(TALL).max(1.0), TALL));
    label.cell().map_or(NSSize::ZERO, |cell| cell.cellSizeForBounds(bounds))
}

/// `size` in whole points that hold all of it.
pub(crate) fn whole_size(size: NSSize) -> Size {
    Size::new(super::view::whole(size.width.ceil()), super::view::whole(size.height.ceil()))
}

/// The prototype a control is measured on.
pub(crate) fn prototype(control: &Control, font: &NSFont, mtm: MainThreadMarker) -> Measured {
    let target = Target::new(WindowId::PRIMARY, NodeId::from_key("rn:prototype"), mtm);
    target.set_quiet(true);
    let part = control_part(control, &target, mtm);
    for control in part.controls() {
        control.setFont(Some(font));
    }
    match &part {
        Part::List(_, table) => table.setRowHeight(row_height(font)),
        Part::Text(_, text) => text.setFont(Some(font)),
        _ => {}
    }
    update_part(&part, Some(&target), control, false);
    Measured { part, _target: target }
}

/// A part that is only measured, and what it asks for its rows.
pub(crate) struct Measured {
    pub(crate) part: Part,
    _target: Retained<Target>,
}

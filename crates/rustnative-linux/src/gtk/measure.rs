//! Native text measurement behind the portable `IntrinsicMeasurer`
//! contract.
//!
//! A node is measured by asking a widget of the kind that will realize it
//! — GTK's own `gtk_widget_measure` on a prototype `GtkLabel`, `GtkButton`,
//! or `GtkEntry` carrying the same text and the same style classes — so
//! the number includes Pango's shaping of the text in the font GTK will
//! draw it in *and* the theme's own padding and borders. A measurer that
//! computed text size from font metrics and added a guessed chrome would
//! drift from the widget the first time a theme changed its padding.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use gtk::prelude::*;
use rustnative_core::{Control, IntrinsicMeasurer, NodeKind, Size, Typography};

use super::rendering::controls;
use super::rendering::styling::StyleSheet;

/// Measures with prototype widgets of each kind.
pub(crate) struct GtkMeasurer<'a> {
    prototypes: &'a Prototypes,
    styles: &'a RefCell<StyleSheet>,
}

impl<'a> GtkMeasurer<'a> {
    pub(crate) const fn new(prototypes: &'a Prototypes, styles: &'a RefCell<StyleSheet>) -> Self {
        Self { prototypes, styles }
    }
}

/// One unparented widget of each measured kind, kept for the life of a
/// window and reconfigured per measurement, and what each measurement
/// answered: GTK's measurement is the expensive part of a relayout, and the
/// same text in the same font at the same width measures the same until
/// the styles change ([`Prototypes::forget`]).
#[derive(Debug)]
pub(crate) struct Prototypes {
    label: gtk::Label,
    button: gtk::Button,
    entry: gtk::Entry,
    tabs: gtk::Label,
    measured: RefCell<HashMap<MeasureKey, Size>>,
    /// The font classes measured with, held so their rules stay written
    /// from one measurement to the next (`rendering::styling`).
    fonts: RefCell<HashSet<Rc<str>>>,
    /// Advanced whenever what was measured stops holding, so a layout
    /// cache measured before lays out anew (`IntrinsicMeasurer::revision`).
    revision: std::cell::Cell<u64>,
}

/// What a measurement depends on. Typed, so making a key costs what
/// comparing one does: an image is its size here, never its pixels
/// (L6-F37).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum MeasureKey {
    /// A text-carrying node: its kind, its text, the width it may take, and
    /// its font.
    Text { kind: NodeKind, text: String, max_width: Option<i32>, font: Option<Font> },
    /// A picture, whose natural size is its pixels' width and height.
    Image { width: u32, height: u32 },
    /// Any other control, the width it may take where that matters, and its
    /// font.
    Control(ControlKey, Option<i32>, Option<Font>),
}

/// A font as a measurement key: its family, size and weight.
type Font = (String, u16, u16);

fn font_key(typography: Option<&Typography>) -> Option<Font> {
    typography.map(|typography| (typography.family.clone(), typography.size, typography.weight))
}

/// A control as a measurement key. `Control` has no `Hash`: this reads
/// what the variants vary by, and `Eq` tells the rest apart.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ControlKey(Control);

impl Hash for ControlKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(&self.0).hash(state);
        match &self.0 {
            Control::Checkbox { label: text, .. }
            | Control::Radio { label: text, .. }
            | Control::Toggle { label: text, .. }
            | Control::Link { text } => text.hash(state),
            Control::Slider { value, min, max } | Control::Spinner { value, min, max } => {
                (value, min, max).hash(state);
            }
            Control::Progress { percent } => percent.hash(state),
            Control::Select { options: items, selected } | Control::ListBox { items, selected } => {
                (items, selected).hash(state);
            }
            Control::DatePicker { date } => date.hash(state),
            _ => {}
        }
    }
}

impl MeasureKey {
    fn control(control: &Control, max_width: Option<i32>, font: Option<Font>) -> Self {
        match control {
            Control::Image { image } => {
                Self::Image { width: image.width(), height: image.height() }
            }
            // A scrolled field is as large as its scroller asks for, however
            // long its text, which would otherwise be kept once per edit.
            Control::MultilineText { .. } => {
                let empty = Control::MultilineText { value: String::new() };
                Self::Control(ControlKey(empty), None, font)
            }
            // GTK makes room for the ends of the range, whatever the value,
            // which a person types or drags through.
            Control::Spinner { min, max, .. } => {
                let ends = Control::Spinner { value: *min, min: *min, max: *max };
                Self::Control(ControlKey(ends), None, font)
            }
            Control::Slider { min, max, .. } => {
                let ends = Control::Slider { value: *min, min: *min, max: *max };
                Self::Control(ControlKey(ends), None, font)
            }
            other => {
                let within = other.wrapping_text().and(max_width);
                Self::Control(ControlKey(other.clone()), within, font)
            }
        }
    }
}

/// Measurements kept before the cache starts over (a list scrolled through
/// many distinct rows would otherwise grow it without bound).
// ponytail: whole-cache reset at the cap; an LRU if a workload thrashes it.
const MEASURED_CAP: usize = 8192;

impl Prototypes {
    /// Forgets every measurement: the fonts, theme, or text scale changed.
    pub(crate) fn forget(&self) {
        self.measured.borrow_mut().clear();
        self.fonts.borrow_mut().clear();
        self.revision.set(self.revision.get() + 1);
    }

    /// How many times what was measured stopped holding.
    #[cfg(test)]
    pub(crate) fn revision(&self) -> u64 {
        self.revision.get()
    }

    fn remembered(&self, key: MeasureKey, measure: impl FnOnce() -> Size) -> Size {
        if let Some(size) = self.measured.borrow().get(&key) {
            return *size;
        }
        let size = measure();
        let mut measured = self.measured.borrow_mut();
        if measured.len() >= MEASURED_CAP {
            measured.clear();
            self.fonts.borrow_mut().clear();
        }
        measured.insert(key, size);
        size
    }
}

impl Default for Prototypes {
    fn default() -> Self {
        let label = gtk::Label::new(None);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_xalign(0.0);
        let tabs = gtk::Label::new(None);
        Self {
            label,
            button: gtk::Button::with_label(""),
            entry: gtk::Entry::new(),
            tabs,
            measured: RefCell::default(),
            fonts: RefCell::default(),
            revision: std::cell::Cell::new(0),
        }
    }
}

/// `(minimum, natural)` along `orientation`, for a width of `for_size`.
fn measure(
    widget: &impl IsA<gtk::Widget>,
    orientation: gtk::Orientation,
    for_size: i32,
) -> (i32, i32) {
    let (minimum, natural, _, _) = widget.as_ref().measure(orientation, for_size);
    (minimum, natural)
}

fn to_size(width: i32, height: i32) -> Size {
    Size::new(u32::try_from(width.max(0)).unwrap_or(0), u32::try_from(height.max(0)).unwrap_or(0))
}

impl GtkMeasurer<'_> {
    /// Puts the style classes a node with `typography` would carry on
    /// `widget`, so it measures in that node's font.
    fn dress(&self, widget: &impl IsA<gtk::Widget>, typography: Option<&Typography>) {
        let class =
            typography.and_then(|typography| self.styles.borrow_mut().font_class(typography));
        if let Some(class) = &class {
            self.styles.borrow_mut().flush();
            self.prototypes.fonts.borrow_mut().insert(Rc::clone(class));
        }
        super::rendering::styling::apply_class(widget.as_ref(), class.as_deref());
    }

    fn label(&self, text: &str, max_width: Option<i32>, typography: Option<&Typography>) -> Size {
        let label = &self.prototypes.label;
        self.dress(label, typography);
        label.set_text(text);
        let (_, natural_width) = measure(label, gtk::Orientation::Horizontal, -1);
        let width = max_width.map_or(natural_width, |limit| natural_width.min(limit.max(1)));
        let (_, height) = measure(label, gtk::Orientation::Vertical, width);
        to_size(width, height)
    }

    fn widget(&self, widget: &impl IsA<gtk::Widget>, typography: Option<&Typography>) -> Size {
        self.widget_within(widget, None, typography)
    }

    fn widget_within(
        &self,
        widget: &impl IsA<gtk::Widget>,
        max_width: Option<i32>,
        typography: Option<&Typography>,
    ) -> Size {
        self.dress(widget, typography);
        let (least, natural) = measure(widget, gtk::Orientation::Horizontal, -1);
        let width = max_width.map_or(natural, |limit| natural.min(limit.max(least)));
        let (_, height) = measure(widget, gtk::Orientation::Vertical, width);
        to_size(width, height)
    }
}

impl IntrinsicMeasurer for GtkMeasurer<'_> {
    /// What the prototypes measured is forgotten exactly when fonts or the
    /// theme change: that is when these answers change.
    fn revision(&self) -> u64 {
        self.prototypes.revision.get()
    }

    fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
        self.measure_styled(kind, text, max_width, None)
    }

    fn measure_styled(
        &self,
        kind: NodeKind,
        text: Option<&str>,
        max_width: Option<i32>,
        typography: Option<&Typography>,
    ) -> Size {
        // An entry's natural width is GTK's default character count, not its
        // text: a field does not grow as it fills, and what a person types is
        // no part of a key, which would keep it, once per edit (review B4).
        let text = if kind == NodeKind::TextInput { "" } else { text.unwrap_or_default() };
        if matches!(
            kind,
            NodeKind::Control
                | NodeKind::Column
                | NodeKind::Row
                | NodeKind::Canvas
                | NodeKind::Surface
        ) {
            return Size::new(0, 0);
        }
        let key =
            MeasureKey::Text { kind, text: text.to_owned(), max_width, font: font_key(typography) };
        self.prototypes.remembered(key, || self.measure_uncached(kind, text, max_width, typography))
    }

    fn measure_foreign(&self, kind: &str) -> Size {
        super::foreign::preferred_size(kind).unwrap_or(Size::new(0, 0))
    }

    fn measure_control(
        &self,
        control: &Control,
        max_width: Option<i32>,
        typography: Option<&Typography>,
    ) -> Size {
        let key = MeasureKey::control(control, max_width, font_key(typography));
        self.prototypes.remembered(key, || {
            // Measured on a real widget of the kind that realizes it.
            let widget = controls::prototype(control);
            let within = control.wrapping_text().and(max_width);
            self.widget_within(&widget, within, typography)
        })
    }
}

impl GtkMeasurer<'_> {
    fn measure_uncached(
        &self,
        kind: NodeKind,
        text: &str,
        max_width: Option<i32>,
        typography: Option<&Typography>,
    ) -> Size {
        match kind {
            NodeKind::Label => self.label(text, max_width, typography),
            NodeKind::Button => {
                self.prototypes.button.set_label(text);
                self.widget(&self.prototypes.button, typography)
            }
            NodeKind::TextInput => self.widget(&self.prototypes.entry, typography),
            NodeKind::TabBar => {
                // The tab labels side by side, as the snapshot's text says.
                self.prototypes.tabs.set_text(text);
                let size = self.widget(&self.prototypes.tabs, typography);
                Size::new(size.width, size.height.saturating_add(16))
            }
            _ => Size::new(0, 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::ImageData;

    use super::*;

    fn image(side: u32, shade: u8) -> Control {
        let bytes = usize::try_from(side * side * 4).expect("a small image");
        let image = ImageData::rgba(side, side, vec![shade; bytes], false).expect("an image");
        Control::Image { image }
    }

    // L6-F37
    #[test]
    fn a_pictures_key_is_its_size_not_its_pixels() {
        let key = |image: &Control| MeasureKey::control(image, None, None);
        assert_eq!(key(&image(8, 1)), key(&image(8, 2)));
        assert_ne!(key(&image(8, 1)), key(&image(9, 1)));
        let key = format!("{:?}", key(&image(64, 1)));
        assert!(key.len() < 100, "a key of {} bytes", key.len());
    }

    // L6-F37, U43 review B4: no key holds what a person typed.
    #[test]
    fn typing_in_a_field_keeps_one_measurement_and_none_of_the_text() {
        crate::gtk::testing::on_gtk(|| {
            let prototypes = Prototypes::default();
            let styles = RefCell::new(StyleSheet::install());
            let measurer = GtkMeasurer::new(&prototypes, &styles);
            let field = |text: &str| measurer.measure(NodeKind::TextInput, Some(text), Some(300));
            let of = |control| measurer.measure_control(&control, None, None);
            let spinner = |value| of(Control::Spinner { value, min: 0, max: 99_999 });
            let slider = |value| of(Control::Slider { value, min: 0, max: 99_999 });
            let empty = (field(""), spinner(0), slider(0));
            for typed in 1..50 {
                let text = format!("hunter{typed}");
                assert_eq!((field(&text), spinner(typed), slider(typed)), empty);
            }
            assert_eq!(prototypes.measured.borrow().len(), 3);
            let keys = format!("{:?}", prototypes.measured.borrow().keys());
            assert!(!keys.contains("hunter"), "{keys}");
            // The keys say the size does not depend on the value: GTK agrees,
            // and a masked field is as large as one in clear.
            let entry = gtk::Entry::new();
            entry.set_text(&"long text ".repeat(40));
            assert_eq!(measurer.widget(&entry, None), empty.0);
            let secret = masked_field();
            assert_eq!(measurer.widget(&secret, None), empty.0);
            for control in [
                Control::Spinner { value: 99_999, min: 0, max: 99_999 },
                Control::Slider { value: 99_999, min: 0, max: 99_999 },
            ] {
                let size = measurer.measure_control(&control, None, None);
                assert_eq!(measurer.widget(&controls::prototype(&control), None), size);
            }
        });
    }

    fn masked_field() -> gtk::PasswordEntry {
        crate::gtk::rendering::secret::field(gtk::AccessibleRole::TextBox)
            .expect("a password entry")
    }

    // L6-F37
    #[test]
    fn typing_in_a_multi_line_field_keeps_one_measurement() {
        crate::gtk::testing::on_gtk(|| {
            let prototypes = Prototypes::default();
            let styles = RefCell::new(StyleSheet::install());
            let measurer = GtkMeasurer::new(&prototypes, &styles);
            let field = |lines: usize| Control::MultilineText { value: "line\n".repeat(lines) };
            let empty = measurer.measure_control(&field(0), None, None);
            for lines in 1..50 {
                assert_eq!(measurer.measure_control(&field(lines), None, None), empty);
            }
            assert_eq!(prototypes.measured.borrow().len(), 1);
            // The key says the size does not depend on the text: GTK agrees.
            let long = measurer.widget(&controls::prototype(&field(400)), None);
            assert_eq!(long, empty);
            let of = |control| measurer.measure_control(&control, None, None);
            let check = |label: &str| Control::Checkbox { label: label.into(), checked: false };
            assert!(of(check("A much longer label")).width > of(check("A")).width);
            // A2 (U38): the text of these wraps in a width that is too small.
            for control in [
                check("A much longer label"),
                Control::Radio { label: "A much longer label".into(), selected: false },
                Control::Toggle { label: "A much longer label".into(), on: false },
                Control::Link { text: "A much longer label".into() },
            ] {
                let whole = measurer.measure_control(&control, None, None);
                let half = i32::try_from(whole.width * 2 / 3).expect("a small width");
                let wrapped = measurer.measure_control(&control, Some(half), None);
                assert!(wrapped.width <= whole.width * 2 / 3, "{control:?}: {wrapped:?}");
                assert!(wrapped.height > whole.height, "{control:?}: {wrapped:?}, {whole:?}");
                // U51c review 7: and in the font it is drawn in.
                let large = Typography { size: 40, ..Typography::default() };
                let large = measurer.measure_control(&control, None, Some(&large));
                assert!(large.width > whole.width, "{control:?}: {large:?}, {whole:?}");
            }
        });
    }
}

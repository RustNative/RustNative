//! Measuring behind the portable `IntrinsicMeasurer` contract.
//!
//! A node is measured by asking a control of the kind that will realize it,
//! with the same words in the same font, so the number has the system's text
//! layout and the control's own margins in it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSControlSize, NSFont, NSScroller, NSScrollerStyle};
use objc2_foundation::NSString;
use rustnative_core::{Control, IntrinsicMeasurer, NodeKind, Size, Typography};

use super::controls::{self, Part, whole_size};
use super::parts::RnTabs;
use super::styling::Fonts;

/// A font as a part of a key: its family, size, and weight.
type FontKey = Option<(String, u16, u16)>;

/// What a measurement depends on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Text { kind: NodeKind, text: String, width: Option<i32>, font: FontKey },
    Image { width: u32, height: u32 },
    Control(ControlKey, Option<i32>, FontKey),
}

/// A control as a key. `Control` has no `Hash`: this reads what its variants
/// vary by, and `Eq` tells the rest apart.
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
            Control::Spinner { value, min, max } => (value, min, max).hash(state),
            Control::Select { options: items, .. } | Control::ListBox { items, .. } => {
                items.hash(state);
            }
            _ => {}
        }
    }
}

/// `control` without what its size does not depend on: what a person types,
/// chooses, or drags through would otherwise be kept once per change.
fn sized(control: &Control) -> Control {
    match control {
        Control::Checkbox { label, .. } => {
            Control::Checkbox { label: label.clone(), checked: false }
        }
        Control::Radio { label, .. } => Control::Radio { label: label.clone(), selected: false },
        Control::Toggle { label, .. } => Control::Toggle { label: label.clone(), on: false },
        Control::Slider { .. } => Control::Slider { value: 0, min: 0, max: 1 },
        Control::Progress { .. } => Control::Progress { percent: Some(0) },
        // As wide as its widest option, whichever shows.
        Control::Select { options, .. } => {
            Control::Select { options: options.clone(), selected: None }
        }
        Control::ListBox { items, .. } => Control::ListBox { items: items.clone(), selected: None },
        // Room for the longer end of its range.
        Control::Spinner { min, max, .. } => {
            let longer = if min.to_string().len() > max.to_string().len() { min } else { max };
            Control::Spinner { value: *longer, min: *min, max: *max }
        }
        Control::MultilineText { .. } => Control::MultilineText { value: String::new() },
        other => other.clone(),
    }
}

/// Measurements kept before the cache starts over: a list scrolled through
/// many rows would otherwise grow it without bound.
// ponytail: whole-cache reset at the cap; an LRU if a workload thrashes it.
const KEPT: usize = 8192;

/// A control of each measured kind, and what was measured.
#[derive(Default)]
pub(crate) struct Prototypes {
    parts: RefCell<HashMap<NodeKind, Part>>,
    measured: RefCell<HashMap<Key, Size>>,
    /// Advanced when what was measured stops holding.
    revision: Cell<u64>,
}

impl std::fmt::Debug for Prototypes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prototypes").field("revision", &self.revision).finish_non_exhaustive()
    }
}

impl Prototypes {
    /// Forgets every measurement.
    pub(crate) fn forget(&self) {
        self.measured.borrow_mut().clear();
        self.revision.set(self.revision.get() + 1);
    }

    fn remembered(&self, key: Key, measure: impl FnOnce() -> Size) -> Size {
        if let Some(size) = self.measured.borrow().get(&key) {
            return *size;
        }
        let size = measure();
        let mut measured = self.measured.borrow_mut();
        if measured.len() >= KEPT {
            measured.clear();
        }
        measured.insert(key, size);
        size
    }
}

/// Measures with a control of each kind.
#[derive(Debug)]
pub(crate) struct Measurer<'a> {
    pub(crate) prototypes: &'a Prototypes,
    pub(crate) fonts: &'a Fonts,
    pub(crate) main: MainThreadMarker,
}

fn font_key(typography: Option<&Typography>) -> FontKey {
    typography.map(|font| (font.family.clone(), font.size, font.weight))
}

impl Measurer<'_> {
    /// Runs `measure` on the control for `kind`, made if this is the first.
    fn on<R>(&self, kind: NodeKind, measure: impl FnOnce(&Part) -> R) -> R {
        let mut parts = self.prototypes.parts.borrow_mut();
        let part = parts.entry(kind).or_insert_with(|| match kind {
            NodeKind::Button => Part::Button(controls::push_button(self.main)),
            NodeKind::TextInput => Part::Field(objc2_app_kit::NSTextField::new(self.main)),
            NodeKind::TabBar => Part::Tabs(RnTabs::new(self.main)),
            _ => Part::Label(controls::label(self.main)),
        });
        measure(part)
    }

    fn text(&self, kind: NodeKind, text: &str, width: Option<i32>, font: &NSFont) -> Size {
        let words = NSString::from_str(text);
        let size = self.on(kind, |part| match part {
            Part::Label(label) => {
                label.setFont(Some(font));
                label.setStringValue(&words);
                controls::text_size(label, width.map(|width| f64::from(width.max(1))))
            }
            Part::Button(button) => {
                button.setFont(Some(font));
                button.setTitle(&words);
                button.intrinsicContentSize()
            }
            other => {
                if let Part::Field(field) = other {
                    field.setFont(Some(font));
                }
                other.natural_size(None)
            }
        });
        whole_size(size)
    }
}

impl IntrinsicMeasurer for Measurer<'_> {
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
        if !matches!(kind, NodeKind::Label | NodeKind::Button | NodeKind::TextInput) {
            return Size::new(0, 0);
        }
        // A field does not grow as it fills, and what a person types is no
        // part of a key.
        let text = if kind == NodeKind::TextInput { "" } else { text.unwrap_or_default() };
        let width = max_width.filter(|_| kind == NodeKind::Label);
        let key = Key::Text { kind, text: text.to_owned(), width, font: font_key(typography) };
        self.prototypes.remembered(key, || self.text(kind, text, width, &self.fonts.of(typography)))
    }

    fn measure_foreign(&self, kind: &str) -> Size {
        super::foreign::preferred_size(kind).unwrap_or(Size::new(0, 0))
    }

    fn measure_tabs(
        &self,
        labels: &[String],
        _max_width: Option<i32>,
        typography: Option<&Typography>,
    ) -> Size {
        let text = labels.join("\n");
        let key =
            Key::Text { kind: NodeKind::TabBar, text, width: None, font: font_key(typography) };
        self.prototypes.remembered(key, || {
            self.on(NodeKind::TabBar, |part| {
                let Part::Tabs(tabs) = part else { return Size::new(0, 0) };
                tabs.setFont(Some(&self.fonts.of(typography)));
                tabs.setSegmentCount(isize::try_from(labels.len()).unwrap_or(0));
                for (index, label) in (0_isize..).zip(labels) {
                    tabs.setLabel_forSegment(&NSString::from_str(label), index);
                }
                whole_size(tabs.intrinsicContentSize())
            })
        })
    }

    /// The bars of a trackpad float over the content; a mouse's stand in it.
    fn scroll_gutter(&self) -> u32 {
        let style = NSScroller::preferredScrollerStyle(self.main);
        if style == NSScrollerStyle::Overlay {
            return 0;
        }
        let width = NSScroller::scrollerWidthForControlSize_scrollerStyle(
            NSControlSize::Regular,
            style,
            self.main,
        );
        super::view::whole(width.ceil())
    }

    fn measure_control(
        &self,
        control: &Control,
        max_width: Option<i32>,
        typography: Option<&Typography>,
    ) -> Size {
        if let Control::Image { image } = control {
            let key = Key::Image { width: image.width(), height: image.height() };
            return self.prototypes.remembered(key, || Size::new(image.width(), image.height()));
        }
        let control = sized(control);
        let width = control.wrapping_text().and(max_width);
        let key = Key::Control(ControlKey(control.clone()), width, font_key(typography));
        self.prototypes.remembered(key, || {
            let made = controls::prototype(&control, &self.fonts.of(typography), self.main);
            whole_size(made.part.natural_size(width.map(f64::from)))
        })
    }
}

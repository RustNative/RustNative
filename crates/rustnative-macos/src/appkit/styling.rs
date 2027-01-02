//! What a node's resolved style says beside the system's own look.
//!
//! The default theme stands for the system's look, so a style counts where it
//! resolves to something else than the default theme's does for the same kind
//! and state: an unstyled button is `AppKit`'s own, light or dark, and a
//! property that a component or a theme sets is shown as it says.
//!
//! Colours and fonts go to the control itself. What is about the box (its
//! background, border, corners, shadow, and padding) is the box's: a
//! container's own view, or one around a control that is then drawn without
//! the system's bezel.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use objc2::rc::Retained;
use objc2_app_kit::{
    NSColor, NSFont, NSFontDescriptor, NSFontDescriptorSystemDesign,
    NSFontDescriptorSystemDesignRounded, NSFontDescriptorSystemDesignSerif, NSFontFamilyAttribute,
    NSFontTraitsAttribute, NSFontWeight, NSFontWeightBlack, NSFontWeightBold, NSFontWeightHeavy,
    NSFontWeightLight, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
    NSFontWeightThin, NSFontWeightTrait, NSFontWeightUltraLight,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGColor, CGPath};
use objc2_foundation::{NSDictionary, NSNumber, NSRect, NSSize, NSString};
use rustnative_apple::runtime::Painted;
use rustnative_core::{
    Color, ControlState, Margin, NodeKind, ShadowLayer, StyleOverride, TreeNode, Typography,
    VisualStyle,
};
use rustnative_style::family::{FontFamily, first_family};

/// What a style changes of the system's look, in one state.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Look {
    pub(crate) foreground: Option<Color>,
    pub(crate) background: Option<Color>,
    pub(crate) border: Option<Color>,
    pub(crate) radius: Option<u16>,
    /// The first is in front.
    pub(crate) shadow: Vec<ShadowLayer>,
    pub(crate) typography: Option<Typography>,
}

impl Look {
    /// Whether the box looks as the system has it.
    pub(crate) fn is_plain(&self) -> bool {
        self.background.is_none()
            && self.border.is_none()
            && self.radius.is_none()
            && self.shadow.is_empty()
    }

    /// The corners' radius in a box of `size`.
    pub(crate) fn radius_within(&self, size: NSSize) -> f64 {
        f64::from(self.radius.unwrap_or(0)).min(size.width / 2.0).min(size.height / 2.0).max(0.0)
    }

    /// How far the shadows around the box reach from it.
    pub(crate) fn reach(&self) -> f64 {
        let around = self.shadow.iter().filter(|layer| !layer.inset);
        around.fold(0.0, |reach, layer| {
            let aside = layer.x.to_f64().abs().max(layer.y.to_f64().abs());
            let grown = layer.spread.to_f64().max(0.0) + layer.blur.to_f64();
            (aside + grown).ceil().max(reach)
        })
    }

    /// Whether anything is cast around the box.
    pub(crate) fn casts(&self) -> bool {
        self.shadow.iter().any(|layer| !layer.inset)
    }
}

const STATES: [ControlState; 5] = [
    ControlState::Normal,
    ControlState::Hovered,
    ControlState::Focused,
    ControlState::Pressed,
    ControlState::Disabled,
];

/// How a node looks in each state.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Looks {
    normal: Look,
    /// The looks that differ from it.
    others: Vec<(ControlState, Look)>,
    /// What is between the box and its content.
    pub(crate) padding: Option<Margin>,
}

impl Looks {
    /// The look in `state`.
    pub(crate) fn of(&self, state: ControlState) -> &Look {
        self.others.iter().find(|(of, _)| *of == state).map_or(&self.normal, |(_, look)| look)
    }

    /// Whether the look changes as a person uses what wears it.
    pub(crate) fn reacts(&self) -> bool {
        self.others.iter().any(|(state, _)| *state != ControlState::Disabled)
    }

    /// Whether the system's own control cannot show it, and a box around it
    /// does.
    pub(crate) fn needs_box(&self) -> bool {
        self.padding.is_some()
            || !self.normal.is_plain()
            || self.others.iter().any(|(_, look)| !look.is_plain())
    }

    /// Whether a view is to be around the system's own control: for its box,
    /// or to hear the pointer and the keyboard, which the look depends on.
    pub(crate) fn needs_view(&self) -> bool {
        self.needs_box() || self.reacts()
    }

    /// Whether anything is cast around the box in some state.
    pub(crate) fn casts(&self) -> bool {
        self.normal.casts() || self.others.iter().any(|(_, look)| look.casts())
    }

    /// Every look, with the values that an animation has reached.
    fn animated(mut self, painted: &Painted<'_>) -> Self {
        let looks = self.others.iter_mut().map(|(_, look)| look).chain([&mut self.normal]);
        for look in looks {
            look.foreground = painted.foreground.or(look.foreground);
            look.background = painted.background.or(look.background);
        }
        self
    }
}

fn changed<V: Copy + PartialEq>(value: Option<V>, system: Option<V>) -> Option<V> {
    if value == system { None } else { value }
}

/// What `style` changes of `system`.
fn look_of(style: &VisualStyle, system: &VisualStyle) -> Look {
    Look {
        foreground: changed(style.foreground_override(), system.foreground_override()),
        background: changed(style.background_override(), system.background_override()),
        border: changed(style.border_override(), system.border_override()),
        radius: changed(style.border_radius_override(), system.border_radius_override()),
        shadow: changed(style.shadow_override(), system.shadow_override())
            .map(<[ShadowLayer]>::to_vec)
            .unwrap_or_default(),
        typography: changed(style.typography_override(), system.typography_override()).cloned(),
    }
}

/// How `node` is to look.
pub(crate) fn looks_of(node: &TreeNode, painted: &Painted<'_>) -> Looks {
    let plain = StyleOverride::default();
    if node.style_override == plain && painted.theme == painted.baseline {
        return Looks::default().animated(painted);
    }
    let look = |state| {
        let style = painted.theme.resolve(node.kind, state, &node.style_override);
        let system = painted.baseline.resolve(node.kind, state, &plain);
        look_of(style.properties(), system.properties())
    };
    let normal = look(ControlState::Normal);
    let others = STATES[1..]
        .iter()
        .map(|state| (*state, look(*state)))
        .filter(|(_, look)| *look != normal)
        .collect();
    // A container's padding is the layout's.
    let padding = (!matches!(node.kind, NodeKind::Column | NodeKind::Row))
        .then(|| {
            let style =
                painted.theme.resolve(node.kind, ControlState::Normal, &node.style_override);
            style.properties().padding_override().map(Margin::from)
        })
        .flatten();
    Looks { normal, others, padding }.animated(painted)
}

/// `color` for a view.
pub(crate) fn ns_color(color: Color) -> Retained<NSColor> {
    let [red, green, blue, alpha] =
        [color.red, color.green, color.blue, color.alpha].map(|part| f64::from(part) / 255.0);
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, alpha)
}

/// `color` for a layer or a drawing.
pub(crate) fn cg_color(color: Color) -> CFRetained<CGColor> {
    let [red, green, blue, alpha] =
        [color.red, color.green, color.blue, color.alpha].map(|part| f64::from(part) / 255.0);
    CGColor::new_srgb(red, green, blue, alpha)
}

/// The outline of a box at `rect` with corners of `radius`, `spread` further
/// out.
pub(crate) fn shadow_path(rect: NSRect, radius: f64, spread: f64) -> CFRetained<CGPath> {
    let size = NSSize::new(
        (rect.size.width + 2.0 * spread).max(0.0),
        (rect.size.height + 2.0 * spread).max(0.0),
    );
    let origin = objc2_foundation::NSPoint::new(
        rect.origin.x + (rect.size.width - size.width) / 2.0,
        rect.origin.y + (rect.size.height - size.height) / 2.0,
    );
    // A square corner stays square however far its shadow spreads.
    let radius = if radius > 0.0 { radius + spread } else { 0.0 };
    let radius = radius.min(size.width / 2.0).min(size.height / 2.0).max(0.0);
    // SAFETY: a null transform is none.
    unsafe {
        CGPath::with_rounded_rect(NSRect::new(origin, size), radius, radius, std::ptr::null())
    }
}

/// The system's weight for a style's, in hundreds.
fn native_weight(weight: u16) -> NSFontWeight {
    // SAFETY: the framework's constants.
    unsafe {
        match weight {
            0..=149 => NSFontWeightUltraLight,
            150..=249 => NSFontWeightThin,
            250..=349 => NSFontWeightLight,
            350..=449 => NSFontWeightRegular,
            450..=549 => NSFontWeightMedium,
            550..=649 => NSFontWeightSemibold,
            650..=749 => NSFontWeightBold,
            750..=849 => NSFontWeightHeavy,
            _ => NSFontWeightBlack,
        }
    }
}

fn designed(font: &NSFont, design: &NSFontDescriptorSystemDesign) -> Option<Retained<NSFont>> {
    let descriptor = font.fontDescriptor().fontDescriptorWithDesign(design)?;
    NSFont::fontWithDescriptor_size(&descriptor, font.pointSize())
}

/// The font of a family by its name, if the system has it.
fn named(family: &str, size: f64, weight: NSFontWeight) -> Option<Retained<NSFont>> {
    // SAFETY: the keys are the framework's constants, and each value is of
    // the class that its key's documentation names.
    let descriptor = unsafe {
        let traits =
            NSDictionary::from_slices(&[NSFontWeightTrait], &[&*NSNumber::new_f64(weight)]);
        let family = NSString::from_str(family);
        let attributes: Retained<NSDictionary<NSString, objc2::runtime::AnyObject>> =
            NSDictionary::from_slices(
                &[NSFontFamilyAttribute, NSFontTraitsAttribute],
                &[family.as_ref(), traits.as_ref()],
            );
        NSFontDescriptor::fontDescriptorWithFontAttributes(Some(&attributes))
    };
    let font = NSFont::fontWithDescriptor_size(&descriptor, size)?;
    // For a family it does not have, the system answers with another.
    let is_it = font.familyName().is_some_and(|name| name.to_string().eq_ignore_ascii_case(family));
    is_it.then_some(font)
}

/// The font of a style at `scale` times its size.
fn font_of(typography: &Typography, scale: f64) -> Retained<NSFont> {
    let size = (f64::from(typography.size) * scale).round().max(1.0);
    let weight = native_weight(typography.weight);
    let system = || NSFont::systemFontOfSize_weight(size, weight);
    // SAFETY: the framework's constants.
    let (serif, rounded) =
        unsafe { (NSFontDescriptorSystemDesignSerif, NSFontDescriptorSystemDesignRounded) };
    let font = match first_family(&typography.family) {
        Some(FontFamily::Generic("serif" | "ui-serif")) => designed(&system(), serif),
        Some(FontFamily::Generic("ui-rounded")) => designed(&system(), rounded),
        Some(FontFamily::Generic("monospace" | "ui-monospace")) => {
            Some(NSFont::monospacedSystemFontOfSize_weight(size, weight))
        }
        Some(FontFamily::Generic("cursive")) => named("Snell Roundhand", size, weight),
        Some(FontFamily::Generic("fantasy")) => named("Papyrus", size, weight),
        Some(FontFamily::Named(name)) => named(&name, size, weight),
        _ => None,
    };
    font.unwrap_or_else(system)
}

/// Every font looked up so far, at the text scale of now.
#[derive(Debug)]
pub(crate) struct Fonts {
    scale: Cell<f64>,
    found: RefCell<HashMap<(String, u16, u16), Retained<NSFont>>>,
}

impl Default for Fonts {
    fn default() -> Self {
        Self { scale: Cell::new(1.0), found: RefCell::default() }
    }
}

/// Fonts kept before the lookup starts over: a size that is animated asks for
/// one after the other.
const KEPT: usize = 256;

impl Fonts {
    /// Takes another text scale. Whether it is another.
    pub(crate) fn set_scale(&self, scale: f64) -> bool {
        if (self.scale.replace(scale) - scale).abs() < f64::EPSILON {
            return false;
        }
        self.found.borrow_mut().clear();
        true
    }

    /// The font of `typography`, or without one the system's for a control.
    /// The system has no text scale of its own here, so that font is scaled
    /// as well.
    pub(crate) fn of(&self, typography: Option<&Typography>) -> Retained<NSFont> {
        let Some(typography) = typography else {
            return NSFont::systemFontOfSize(
                (NSFont::systemFontSize() * self.scale.get()).round().max(1.0),
            );
        };
        let key = (typography.family.clone(), typography.size, typography.weight);
        if let Some(font) = self.found.borrow().get(&key) {
            return font.clone();
        }
        let font = font_of(typography, self.scale.get());
        let mut found = self.found.borrow_mut();
        if found.len() >= KEPT {
            found.clear();
        }
        found.insert(key, font.clone());
        font
    }
}

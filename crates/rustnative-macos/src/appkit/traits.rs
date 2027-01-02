//! The system's settings, as the environment gives them to a component.
//!
//! | Key | Source |
//! |---|---|
//! | `COLOR_SCHEME` | the application's effective appearance |
//! | `TEXT_SCALE` | 1: the system has no text size for every application |
//! | `CONTRAST` | Accessibility, Display, Increase contrast |
//! | `REDUCED_MOTION` | Accessibility, Motion, Reduce motion |
//! | `LOCALE`, `LAYOUT_DIRECTION` | the first of the person's languages |
//! | host colours | the system's own colours, in that appearance |

use std::cell::Cell;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSColor, NSColorSpace,
    NSWorkspace,
};
use objc2_foundation::{NSArray, NSLocale};
use rustnative_apple::runtime::HostTraits;
use rustnative_core::{
    Color, ColorScheme, Contrast, HostPalette, Locale, MotionPreference, Scalar,
};

/// `color` as the framework has colours.
fn portable(color: &NSColor) -> Option<Color> {
    let color = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a part of one, held in its range"
    )]
    let part = |part: f64| (part.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(Color::rgba(
        part(color.redComponent()),
        part(color.greenComponent()),
        part(color.blueComponent()),
        part(color.alphaComponent()),
    ))
}

/// The system's colours in the appearance that draws now.
fn palette() -> HostPalette {
    let usual = HostPalette::default();
    let or = |color: &NSColor, usual| portable(color).unwrap_or(usual);
    HostPalette {
        accent: or(&NSColor::controlAccentColor(), usual.accent),
        on_accent: or(&NSColor::alternateSelectedControlTextColor(), usual.on_accent),
        surface: or(&NSColor::windowBackgroundColor(), usual.surface),
        on_surface: or(&NSColor::labelColor(), usual.on_surface),
        highlight: or(&NSColor::selectedContentBackgroundColor(), usual.highlight),
        on_highlight: or(&NSColor::alternateSelectedControlTextColor(), usual.on_highlight),
        border: or(&NSColor::separatorColor(), usual.border),
        muted: or(&NSColor::secondaryLabelColor(), usual.muted),
    }
}

/// The system's settings now.
pub(crate) fn read(mtm: MainThreadMarker) -> HostTraits {
    let appearance = NSApplication::sharedApplication(mtm).effectiveAppearance();
    // SAFETY: the framework's constants.
    let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
    let best = appearance.bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[light, dark]));
    let colours = std::rc::Rc::new(Cell::new(HostPalette::default()));
    let found = std::rc::Rc::clone(&colours);
    appearance.performAsCurrentDrawingAppearance(&RcBlock::new(move || found.set(palette())));
    let workspace = NSWorkspace::sharedWorkspace();
    let language = NSLocale::preferredLanguages().firstObject();
    HostTraits {
        scheme: if best.is_some_and(|best| *best == *dark) {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        },
        text_scale: Scalar::new(1.0),
        contrast: if workspace.accessibilityDisplayShouldIncreaseContrast() {
            Contrast::High
        } else {
            Contrast::Standard
        },
        motion: if workspace.accessibilityDisplayShouldReduceMotion() {
            MotionPreference::Reduced
        } else {
            MotionPreference::Full
        },
        locale: Locale::new(language.map_or_else(|| "en".to_owned(), |tag| tag.to_string())),
        palette: colours.get(),
    }
}

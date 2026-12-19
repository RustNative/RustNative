//! Colour.

/// RGBA color token used by a theme or explicit node style.
///
/// Kept as a plain public-field data carrier rather than an encapsulated
/// type: it has no invariant beyond "four bytes", and every consumer (theme
/// definitions, a backend's native colour conversion) needs direct field
/// access. See [`crate::geometry`]'s module doc for the same
/// reasoning applied to geometric types.
///
/// A packed `u32` is not a colour by itself: whether it is `0xRRGGBB` or
/// `0xRRGGBBAA` has to be said, with [`Color::from_rgb_u32`] or
/// [`Color::from_rgba_u32`], so there is no `From<u32>` that could read
/// one as the other.
///
/// ```compile_fail,E0277
/// let color = rustnative_types::Color::from(0x3366_99CC_u32);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Color {
    /// The red channel, 0-255.
    #[cfg_attr(feature = "serde", serde(rename = "red"))]
    pub red: u8,
    /// The green channel, 0-255.
    #[cfg_attr(feature = "serde", serde(rename = "green"))]
    pub green: u8,
    /// The blue channel, 0-255.
    #[cfg_attr(feature = "serde", serde(rename = "blue"))]
    pub blue: u8,
    /// The alpha (opacity) channel, 0-255; 255 is fully opaque.
    #[cfg_attr(feature = "serde", serde(rename = "alpha"))]
    pub alpha: u8,
}

impl Color {
    /// Builds a fully-opaque color from its red/green/blue components.
    #[must_use]
    pub const fn rgb(red: u8, green: u8, blue: u8) -> Self {
        Self { red, green, blue, alpha: 255 }
    }

    /// Builds a color from its red/green/blue/alpha components.
    #[must_use]
    pub const fn rgba(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self { red, green, blue, alpha }
    }

    /// Builds a color from a packed `0xRRGGBBAA` value, e.g.
    /// `Color::from_rgba_u32(0xFF00_FF80)` for half-transparent magenta.
    /// Every byte is kept.
    #[must_use]
    pub const fn from_rgba_u32(packed: u32) -> Self {
        let [red, green, blue, alpha] = packed.to_be_bytes();
        Self { red, green, blue, alpha }
    }

    /// Builds a fully-opaque color from a packed `0xRRGGBB` value, e.g.
    /// `Color::from_rgb_u32(0xFF00FF)` for magenta, or `None` when the value
    /// does not fit in 24 bits: an `0xRRGGBBAA` value given by mistake is
    /// refused rather than read as a different colour. In a `const`, a
    /// `match` that panics on `None` turns that mistake into a build error.
    #[must_use]
    pub const fn from_rgb_u32(packed: u32) -> Option<Self> {
        match packed.to_be_bytes() {
            [0, red, green, blue] => Some(Self::rgb(red, green, blue)),
            _ => None,
        }
    }
}

//! Totally ordered scalars.

use core::cmp::Ordering;

/// A finite `f32` with total equality and a total order, so input payloads
/// that are inherently fractional (pen pressure, pinch scale, stick
/// deflection) can live inside `rustnative_core::Event`, which is `Eq`, and
/// be sorted or used as `BTreeMap` keys.
///
/// Only finite values other than `-0.0` are representable: [`Scalar::new`]
/// maps `NaN` to `0.0`, `-0.0` to `0.0`, and `±∞` to `±f32::MAX`, the
/// nearest finite value of the same sign. That is what makes bitwise
/// equality a lawful `Eq`, and [`f32::total_cmp`] a lawful `Ord` that agrees
/// with it and with the numbers' own order. Platform input APIs never
/// legitimately produce `NaN` or an infinity; one arriving anyway is a
/// driver bug this type absorbs rather than propagates.
///
/// `Scalar` implements no `Deserialize`: a derived one would let `NaN` and
/// `-0.0` in around [`Scalar::new`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Scalar(f32);

impl Scalar {
    /// `0.0`.
    pub const ZERO: Self = Self(0.0);
    /// `1.0`.
    pub const ONE: Self = Self(1.0);

    /// Wraps `value`, mapping `NaN` and `-0.0` to `0.0` and `±∞` to
    /// `±f32::MAX`.
    #[must_use]
    pub fn new(value: f32) -> Self {
        if value.is_nan() || value == 0.0 {
            Self(0.0)
        } else {
            Self(value.clamp(-f32::MAX, f32::MAX))
        }
    }

    /// The wrapped value.
    #[must_use]
    pub const fn get(self) -> f32 {
        self.0
    }
}

impl PartialEq for Scalar {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for Scalar {}

impl Ord for Scalar {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl PartialOrd for Scalar {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl core::hash::Hash for Scalar {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl From<f32> for Scalar {
    fn from(value: f32) -> Self {
        Self::new(value)
    }
}

//! The laws `rustnative-types` documents, tested: a scalar is finite and
//! never `-0.0`, `Eq`, `Hash` and `Ord` agree wherever a type has them, a
//! packed colour keeps every byte, and a rectangle's size is never negative.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rustnative_types::{Color, Scalar};

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

// L0-F1
#[test]
fn infinities_become_the_largest_finite_scalars() {
    assert_eq!(Scalar::new(f32::INFINITY).get().to_bits(), f32::MAX.to_bits());
    assert_eq!(Scalar::new(f32::NEG_INFINITY).get().to_bits(), (-f32::MAX).to_bits());
}

// L0-F1: every one of the 2^32 bit patterns (about twenty seconds optimized).
#[test]
#[ignore = "exhaustive: every f32; run with --release --ignored"]
fn every_f32_becomes_a_finite_scalar() {
    for bits in 0..=u32::MAX {
        let value = f32::from_bits(bits);
        let scalar = Scalar::new(value);
        assert!(
            scalar.get().is_finite(),
            "Scalar::new({value:?}) = {:?} is not finite",
            scalar.get()
        );
        if value.is_finite() && value != 0.0 {
            assert_eq!(scalar.get().to_bits(), bits, "Scalar::new({value:?}) changed it");
        }
        if value == 0.0 {
            assert_eq!(
                scalar.get().to_bits(),
                0.0f32.to_bits(),
                "Scalar::new({value:?}) is not +0.0"
            );
        }
    }
}

// L0-F2: the documented total order exists and sorts as the numbers do.
#[test]
fn scalars_are_totally_ordered() {
    let sorted: Vec<f32> = [3.0, f32::NAN, -0.0, f32::NEG_INFINITY, -1.5, 0.0, f32::INFINITY]
        .into_iter()
        .map(Scalar::new)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(Scalar::get)
        .collect();
    assert_eq!(sorted, [-f32::MAX, -1.5, 0.0, 3.0, f32::MAX]);
}

#[test]
fn a_scalar_made_from_a_float_is_that_float_and_another_has_another_hash() {
    assert_eq!(Scalar::from(1.5), Scalar::new(1.5));
    assert_eq!(Scalar::from(1.5).get().to_bits(), 1.5_f32.to_bits());
    assert_ne!(hash_of(&Scalar::from(1.5)), hash_of(&Scalar::from(2.5)));
}

// L0-F3
#[test]
fn packed_colours_keep_every_byte() {
    assert_eq!(Color::from_rgba_u32(0x3366_99CC), Color::rgba(0x33, 0x66, 0x99, 0xCC));
    assert_eq!(Color::from_rgb_u32(0x33_66_99), Some(Color::rgb(0x33, 0x66, 0x99)));
    // An `0xRRGGBBAA` value given where `0xRRGGBB` is meant is refused,
    // not read as a different colour.
    assert_eq!(Color::from_rgb_u32(0x3366_99CC), None);
}

mod property {
    use proptest::prelude::*;
    use rustnative_types::{
        Alignment, EdgeInsets, LayoutDirection, Margin, Overflow, Point, Rect, Size, SizeMode,
    };

    use super::*;

    /// Any `f32`, with the values that break naive laws forced in.
    fn float() -> impl Strategy<Value = f32> {
        prop_oneof![
            Just(f32::NAN),
            Just(-f32::NAN),
            Just(0.0),
            Just(-0.0),
            Just(f32::INFINITY),
            Just(f32::NEG_INFINITY),
            Just(f32::MAX),
            Just(f32::MIN),
            Just(f32::MIN_POSITIVE),
            Just(-f32::MIN_POSITIVE),
            Just(f32::from_bits(1)),
            Just(f32::from_bits(0x8000_0001)),
            any::<u32>().prop_map(f32::from_bits),
        ]
    }

    /// Any `i32`, with the edges forced in.
    fn int() -> impl Strategy<Value = i32> {
        prop_oneof![Just(i32::MIN), Just(-1), Just(0), Just(1), Just(i32::MAX), any::<i32>()]
    }

    /// Any `u32`, with the edges forced in (`i32::MAX` is where a size
    /// stops fitting a `Rect`).
    fn uint() -> impl Strategy<Value = u32> {
        prop_oneof![Just(0), Just(1), Just(i32::MAX.unsigned_abs()), Just(u32::MAX), any::<u32>()]
    }

    /// Any four bytes, with all-zero and all-one forced in.
    fn bytes() -> impl Strategy<Value = [u8; 4]> {
        prop_oneof![Just([0; 4]), Just([u8::MAX; 4]), any::<[u8; 4]>()]
    }

    /// `Eq` is an equivalence relation on these three values.
    fn eq_laws<T: Eq + core::fmt::Debug>(a: &T, b: &T, c: &T) -> Result<(), TestCaseError> {
        prop_assert_eq!(a, a);
        prop_assert_eq!(a == b, b == a);
        if a == b && b == c {
            prop_assert_eq!(a, c);
        }
        Ok(())
    }

    /// Equal values hash equally.
    fn hash_laws<T: Eq + Hash>(a: &T, b: &T) -> Result<(), TestCaseError> {
        if a == b {
            prop_assert_eq!(hash_of(a), hash_of(b));
        }
        Ok(())
    }

    proptest! {
        // L0-F1, L0-F2
        #[test]
        fn scalar_laws(a in float(), b in float(), c in float()) {
            let (a, b, c) = (Scalar::new(a), Scalar::new(b), Scalar::new(c));
            for scalar in [a, b, c] {
                prop_assert!(scalar.get().is_finite());
                prop_assert_ne!(scalar.get().to_bits(), (-0.0f32).to_bits());
                prop_assert_eq!(Scalar::new(scalar.get()), scalar);
            }
            eq_laws(&a, &b, &c)?;
            hash_laws(&a, &b)?;
            hash_laws(&a, &Scalar::new(a.get()))?;
            // `Ord` agrees with `Eq`, is antisymmetric and transitive, and
            // agrees with the numbers.
            prop_assert_eq!(a == b, a.cmp(&b) == Ordering::Equal);
            prop_assert_eq!(a.cmp(&b), b.cmp(&a).reverse());
            prop_assert_eq!(a.partial_cmp(&b), Some(a.cmp(&b)));
            prop_assert_eq!(a.get().partial_cmp(&b.get()), Some(a.cmp(&b)));
            if a <= b && b <= c {
                prop_assert!(a <= c);
            }
        }

        // L0-F3
        #[test]
        fn color_laws(a in bytes(), b in bytes(), c in bytes()) {
            let color = |[red, green, blue, alpha]: [u8; 4]| Color::rgba(red, green, blue, alpha);
            let (a, b, c) = (color(a), color(b), color(c));
            eq_laws(&a, &b, &c)?;
            hash_laws(&a, &b)?;
            hash_laws(&a, &Color { ..a })?;
            // Packing is lossless both ways.
            let packed = u32::from_be_bytes([a.red, a.green, a.blue, a.alpha]);
            prop_assert_eq!(Color::from_rgba_u32(packed), a);
            prop_assert_eq!(Color::from_rgb_u32(packed >> 8), Some(Color { alpha: 255, ..a }));
        }

        // L0-F4
        #[test]
        fn geometry_laws(
            ints in proptest::array::uniform12(int()),
            uints in proptest::array::uniform6(uint()),
            picks in proptest::array::uniform3(0usize..4),
        ) {
            let [a, b, c, d, e, f, g, h, i, j, k, l] = ints;
            eq_laws(&Rect::new(a, b, c, d), &Rect::new(e, f, g, h), &Rect::new(i, j, k, l))?;
            eq_laws(&Point::new(a, b), &Point::new(c, d), &Point::new(e, f))?;
            eq_laws(
                &Margin::logical(a, b, c, d),
                &Margin::logical(e, f, g, h),
                &Margin::logical(i, j, k, l),
            )?;
            let [u, v, w, x, y, z] = uints;
            let insets = EdgeInsets::logical(u, v, w, x);
            eq_laws(&insets, &EdgeInsets::logical(w, x, y, z), &EdgeInsets::logical(y, z, u, v))?;
            // As a margin, insets keep their order and are never negative.
            let margin = Margin::from(insets);
            let edges = [margin.top, margin.end, margin.bottom, margin.start];
            prop_assert_eq!(edges, [u, v, w, x].map(SizeMode::px));
            prop_assert!(edges.iter().all(|edge| *edge >= 0) && margin.horizontal() >= 0);
            eq_laws(&Size::new(u, v), &Size::new(w, x), &Size::new(y, z))?;
            let [p, q, r] = picks;
            let mode = |pick: usize, value| [SizeMode::Auto, SizeMode::Fixed(value), SizeMode::Fill][pick % 3];
            eq_laws(&mode(p, u), &mode(q, v), &mode(r, w))?;
            let alignment =
                |pick: usize| [Alignment::Start, Alignment::Center, Alignment::End, Alignment::Stretch][pick];
            eq_laws(&alignment(p), &alignment(q), &alignment(r))?;
            let overflow = |pick: usize| [Overflow::Visible, Overflow::Clip, Overflow::Scroll][pick % 3];
            eq_laws(&overflow(p), &overflow(q), &overflow(r))?;
            let direction = |pick: usize| [LayoutDirection::Ltr, LayoutDirection::Rtl][pick % 2];
            eq_laws(&direction(p), &direction(q), &direction(r))?;
            hash_laws(&direction(p), &direction(q))?;
            // A rectangle's size reads a negative extent as empty.
            prop_assert_eq!(
                Rect::new(a, b, c, d).size(),
                Size::new(c.max(0).unsigned_abs(), d.max(0).unsigned_abs())
            );
        }
    }
}

//! Every value type's serialized form, pinned (L0-F5): renaming a field or
//! variant in Rust must not change a persisted or wire format, so each
//! type round-trips through one fixed JSON text.
#![cfg(feature = "serde")]

use rustnative_types::{
    Alignment, Color, EdgeInsets, LayoutDirection, Margin, Overflow, Point, Rect, Scalar, Size,
    SizeMode,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

#[track_caller]
fn pinned<T: Serialize + DeserializeOwned + PartialEq + core::fmt::Debug>(
    value: &T,
    json: &str,
) -> Result<(), serde_json::Error> {
    assert_eq!(serde_json::to_string(value)?, json, "{value:?} serialized");
    assert_eq!(&serde_json::from_str::<T>(json)?, value, "{json} deserialized");
    Ok(())
}

#[test]
fn every_value_type_has_its_pinned_form() -> Result<(), serde_json::Error> {
    pinned(&Color::rgba(1, 2, 3, 4), r#"{"red":1,"green":2,"blue":3,"alpha":4}"#)?;
    pinned(&Size::new(5, 6), r#"{"width":5,"height":6}"#)?;
    pinned(&Rect::new(-1, 2, 3, 4), r#"{"x":-1,"y":2,"width":3,"height":4}"#)?;
    pinned(&Point::new(-7, 8), r#"{"x":-7,"y":8}"#)?;
    pinned(&EdgeInsets::logical(1, 2, 3, 4), r#"{"top":1,"end":2,"bottom":3,"start":4}"#)?;
    pinned(&Margin::logical(1, 2, 3, -4), r#"{"top":1,"end":2,"bottom":3,"start":-4}"#)?;
    pinned(&SizeMode::Auto, r#""Auto""#)?;
    pinned(&SizeMode::Fixed(9), r#"{"Fixed":9}"#)?;
    pinned(&SizeMode::Fill, r#""Fill""#)?;
    pinned(&Alignment::Start, r#""Start""#)?;
    pinned(&Alignment::Center, r#""Center""#)?;
    pinned(&Alignment::End, r#""End""#)?;
    pinned(&Alignment::Stretch, r#""Stretch""#)?;
    pinned(&Overflow::Visible, r#""Visible""#)?;
    pinned(&Overflow::Clip, r#""Clip""#)?;
    pinned(&Overflow::Scroll, r#""Scroll""#)?;
    pinned(&LayoutDirection::Ltr, r#""Ltr""#)?;
    pinned(&LayoutDirection::Rtl, r#""Rtl""#)?;
    Ok(())
}

// L0-F4 (A50): insets were `i32`, and a negative one could be written. It is
// read as nothing, by a format that knows its types as by JSON, and what is
// written is still an `i32`.
#[test]
fn a_negative_inset_that_was_stored_is_nothing() -> Result<(), serde_json::Error> {
    use serde::Deserialize;
    use serde::de::value::{Error, MapDeserializer};
    let json = r#"{"top":-1,"end":-2147483648,"bottom":3,"start":-4}"#;
    let read = EdgeInsets::logical(0, 0, 3, 0);
    assert_eq!(serde_json::from_str::<EdgeInsets>(json)?, read);
    let typed = [("top", -1_i32), ("end", i32::MIN), ("bottom", 3), ("start", -4)];
    let typed = MapDeserializer::<_, Error>::new(typed.into_iter());
    assert_eq!(EdgeInsets::deserialize(typed), Ok(read));
    let most = serde_json::to_string(&EdgeInsets::all(u32::MAX))?;
    assert_eq!(
        serde_json::from_str::<EdgeInsets>(&most)?,
        EdgeInsets::all(i32::MAX.unsigned_abs())
    );
    Ok(())
}

// L0-F4: a negative fixed size is not representable, on the wire either.
#[test]
fn a_negative_fixed_size_does_not_deserialize() {
    assert!(serde_json::from_str::<SizeMode>(r#"{"Fixed":-4}"#).is_err());
}

// L0-F6: `Scalar` has an invariant `new` keeps, so it must never derive
// `Deserialize`, which would let `NaN` and `-0.0` in past `new`. An
// inherent method whose bound the type fails to meet is not a candidate,
// so the call falls back to the trait's `false`; `Color` shows the probe
// does see a `Deserialize` where there is one.
#[test]
fn a_scalar_cannot_be_deserialized_around_its_constructor() {
    struct Probe<T>(core::marker::PhantomData<T>);
    trait Fallback {
        fn deserializable(&self) -> bool {
            false
        }
    }
    impl<T> Fallback for Probe<T> {}
    impl<T: DeserializeOwned> Probe<T> {
        #[expect(
            clippy::unused_self,
            reason = "the receiver is what picks this over the trait's method"
        )]
        fn deserializable(&self) -> bool {
            true
        }
    }
    assert!(Probe::<Color>(core::marker::PhantomData).deserializable());
    assert!(!Probe::<Scalar>(core::marker::PhantomData).deserializable());
}

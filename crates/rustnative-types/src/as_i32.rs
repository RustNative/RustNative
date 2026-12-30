//! A length that is never negative, stored and sent as the `i32` it was before
//! its type said so: every format reads what it read, and a negative one that
//! an older version or another program wrote is nothing.

use serde::{Deserialize, Deserializer, Serializer};

use crate::SizeMode;

/// # Errors
///
/// The serializer's own.
pub fn serialize<S: Serializer>(length: &u32, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_i32(SizeMode::px(*length))
}

/// # Errors
///
/// There is no `i32` there.
pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    i32::deserialize(deserializer).map(|length| u32::try_from(length).unwrap_or(0))
}

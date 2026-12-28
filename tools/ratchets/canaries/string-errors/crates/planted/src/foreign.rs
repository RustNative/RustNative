//! Implementations for another crate's types that share a private type's name.

use serde_json::{Map, Number};

use crate::stored::{self, Kept};

pub struct Shown;

impl TryFrom<serde_json::Value> for Shown {
    type Error = String; // counted

    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        Ok(Self)
    }
}

impl TryFrom<Number> for Shown {
    type Error = String; // counted

    fn try_from(value: Number) -> Result<Self, Self::Error> {
        Ok(Self)
    }
}

impl std::str::FromStr for Shown {
    type Err = String; // counted

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Self)
    }
}

impl FromStr for Map {
    type Err = String; // counted

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Self)
    }
}

impl TryFrom<stored::Value> for Shown {
    type Error = String;

    fn try_from(value: stored::Value) -> Result<Self, Self::Error> {
        Ok(Self)
    }
}

impl TryFrom<Kept> for Shown {
    type Error = String;

    fn try_from(value: Kept) -> Result<Self, Self::Error> {
        Ok(Self)
    }
}

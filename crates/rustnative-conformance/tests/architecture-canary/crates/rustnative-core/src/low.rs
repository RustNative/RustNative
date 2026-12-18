// `#[cfg(windows)]` in a comment is not code.
use crate::high::Thing;
#[cfg(windows)]
pub fn host() -> bool {
    if cfg!(target_os = "linux") { true } else { false }
}
pub fn through_the_root() -> crate::Thing { Thing }
use crate::{fs, Renamed};
#[cfg(
    all(unix, feature = "x")
)]
pub fn split_over_lines() {}
#[cfg_attr(
    windows,
    allow(dead_code, reason = "a lint level, not code")
)]
pub fn quiet() {}
// Test-only code is skipped item by item, and the code after it is not.
#[cfg(test)]
use crate::high::Other;
pub fn after_a_test_use() -> crate::high::Other { crate::high::Other }
#[cfg(test)]
fn a_test() { assert!(cfg!(windows)); }
#[cfg(any(test, unix))]
pub fn not_only_in_tests() {}
#[cfg(all(feature = "x", test))]
impl crate::high::Thing { fn only_in_tests() -> bool { cfg!(unix) } }
pub struct Fields {
    #[cfg(test)]
    pub probe: crate::high::Other,
    pub kept: u8,
}
#[cfg(not(test))]
pub fn outside_tests() -> crate::high::Other { crate::high::Other }
use crate::{
    high::Other as Again,
};
#[cfg(test)]
mod probe;
// A test-only statement is skipped, and the one after it is not.
pub fn statements() {
    #[cfg(test)]
    crate::fs::only_in_tests();
    crate::high::kept();
}
// `super::` from a top-level file is `crate::`; from a module inside it,
// `super::super::` is, and `super::` is this file.
pub fn via_super() -> super::high::Other { todo!() }
pub mod inner {
    pub fn deep() -> super::super::fs::File { todo!() }
    pub fn shallow() -> super::high::Other { todo!() }
}
// A glob of the root hides every edge behind it; a sibling's glob does not.
use crate::*;
pub mod globbed {
    use super::super::*;
    use super::*;
}

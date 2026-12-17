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

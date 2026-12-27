//! A private module: a `pub use` can still export what is `pub` in it.

pub fn in_a_private_module() -> Result<(), String> { // counted
    Ok(())
}

//! Errors that only an alias shows.

type Reason = String;
type Transform = fn(u8) -> Result<u8, String>;
type Checked<T, E = String> = std::result::Result<T, E>;
pub type Outcome = Result<u8, Reason>; // counted
pub type Result<T> = std::result::Result<T, String>; // counted

pub fn by_the_result_alias() -> Result<u8> { // counted
    Ok(1)
}

pub fn by_a_private_alias(up: Transform) { // counted
    drop(up);
}

pub fn by_the_error_alias() -> std::result::Result<u8, Reason> { // counted
    Ok(1)
}

pub fn by_a_default() -> Checked<u8> { // counted
    Ok(1)
}

pub fn over_the_default() -> Checked<u8, std::fmt::Error> {
    Ok(1)
}

fn private() -> Result<u8> {
    Ok(1)
}

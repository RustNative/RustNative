//! Text that something holds.

pub fn all_of_them() -> Result<(), Vec<String>> { // counted
    Ok(())
}

pub fn borrowed_ones() -> Result<(), &'static [&'static str]> { // counted
    Ok(())
}

pub fn two_of_them() -> Result<(), [String; 2]> { // counted
    Ok(())
}

pub fn perhaps() -> Result<(), Option<String>> { // counted
    Ok(())
}

pub fn with_its_line() -> Result<(), Vec<(usize, String)>> { // counted
    Ok(())
}

pub fn typed_ones() -> Result<Vec<String>, Vec<(usize, std::fmt::Error)>> {
    Ok(Vec::new())
}

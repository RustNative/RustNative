use crate::low::host;
pub struct Thing;
pub struct Other;

#[cfg(all(test, feature = "x"))]
mod tests {
    // A unit test may branch on the host, and may refer anywhere.
    #[cfg(unix)]
    fn unix_only() {}
}

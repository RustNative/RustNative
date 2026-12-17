// One of the files allowed to branch on the host.
#[cfg(unix)]
pub fn mode() -> u32 { 0o600 }

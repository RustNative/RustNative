fn main() {
    rustnative_host::HostPlatform::new();
    rustnative_windows::WindowsPlatform::new();
}
#[cfg(test)]
use std::fmt;
rustnative_android::export_main!(main);
pub fn later() { rustnative_linux::LinuxPlatform::new(); }

//! The portable service contracts (`rustnative_core::Services`) on macOS.
//!
//! | Service | macOS |
//! |---|---|
//! | [`MacosClipboard`] | the general `NSPasteboard` |
//! | [`MacosFileDialogs`] | `NSOpenPanel` and `NSSavePanel`, as sheets of the window that asks |
//! | [`MacosSystem`] | `NSWorkspace`, and the system's notification center |
//! | [`MacosShare`] | `NSSharingServicePicker` |
//! | [`MacosPrinting`] | Core Printing: the printers of the system's settings, or a PDF file |
//! | [`MacosSerial`] | termios on `/dev/cu.*` |
//! | [`MacosConditions`] | the Network framework's path monitor, and `IOKit`'s power sources |
//! | [`permissions`] | each framework's own authorization, and the pages of the system's settings |
//! | `AppleHttp`, `AppleLocale`, `ImageIoDecoder`, `Keychain`, `FileStateStore`, `ApplePush`, `AppleStore` | shared with the other Apple backends (`rustnative_apple::services`) |
//!
//! A service is `Send + Sync` and may be called from any thread. What only
//! the main thread may do runs there and is awaited, so none of them answers
//! a caller that blocks that thread.

mod clipboard;
mod dialogs;
mod printing;
mod serial;
mod share;
mod system;

pub use clipboard::MacosClipboard;
pub use dialogs::MacosFileDialogs;
pub use printing::MacosPrinting;
pub use serial::MacosSerial;
pub use share::MacosShare;
pub use system::{MacosConditions, MacosSystem, permissions};

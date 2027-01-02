//! The clipboard: the general pasteboard.

use objc2::rc::Retained;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use objc2_foundation::NSString;
use rustnative_apple::services::on_main;
use rustnative_core::{ClipboardService, ServiceError};

/// The person's clipboard.
#[derive(Debug, Clone, Copy, Default)]
pub struct MacosClipboard;

fn read(pasteboard: &NSPasteboard) -> Option<String> {
    // SAFETY: the type is the framework's constant.
    let text = unsafe { pasteboard.stringForType(NSPasteboardTypeString) };
    text.map(|text| text.to_string())
}

fn write(pasteboard: &NSPasteboard, text: &str) -> Result<(), ServiceError> {
    pasteboard.clearContents();
    // SAFETY: as above.
    let taken =
        unsafe { pasteboard.setString_forType(&NSString::from_str(text), NSPasteboardTypeString) };
    taken.then_some(()).ok_or_else(|| {
        ServiceError::new("another application took the clipboard at the same moment")
    })
}

fn general() -> Retained<NSPasteboard> {
    NSPasteboard::generalPasteboard()
}

#[async_trait::async_trait]
impl ClipboardService for MacosClipboard {
    async fn read_text(&self) -> Result<Option<String>, ServiceError> {
        on_main(|_| Ok(read(&general()))).await
    }

    async fn write_text(&self, value: String) -> Result<(), ServiceError> {
        on_main(move |_| write(&general(), &value)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appkit::testing;

    /// The service, on a pasteboard of its own: the person's is theirs.
    struct Own(String);

    impl Own {
        fn board(&self) -> Retained<NSPasteboard> {
            NSPasteboard::pasteboardWithName(&NSString::from_str(&self.0))
        }
    }

    #[async_trait::async_trait]
    impl ClipboardService for Own {
        async fn read_text(&self) -> Result<Option<String>, ServiceError> {
            let board = Self(self.0.clone());
            on_main(move |_| Ok(read(&board.board()))).await
        }

        async fn write_text(&self, value: String) -> Result<(), ServiceError> {
            let board = Self(self.0.clone());
            on_main(move |_| write(&board.board(), &value)).await
        }
    }

    struct Host(String);

    impl rustnative_conformance::services::ServiceHost for Host {
        fn services(&self) -> rustnative_core::Services {
            let own = Own(self.0.clone());
            rustnative_core::Services::default().with_clipboard(std::sync::Arc::new(own))
        }
    }

    #[test]
    fn the_clipboard_keeps_the_conformance_suites_promises() {
        let name =
            testing::on_main(|_| NSPasteboard::pasteboardWithUniqueName().name().to_string());
        let host = Host(name.clone());
        let outcome = testing::serving(|| rustnative_conformance::services::clipboard(&host));
        testing::on_main(move |_| {
            let board = Own(name).board();
            // What is no text is none.
            board.clearContents();
            assert_eq!(read(&board), None);
            // SAFETY: nobody else knows its name.
            let () = unsafe { objc2::msg_send![&board, releaseGlobally] };
        });
        assert_eq!(outcome, rustnative_conformance::services::Outcome::Passed);
    }
}

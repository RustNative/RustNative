//! The system clipboard: the display's `GdkClipboard`, which speaks the
//! Wayland data-device protocol or X11 selections as the session needs.

use gtk::prelude::*;
use rustnative_core::{ClipboardService, ServiceError};

use super::on_gtk;

/// How long the program that owns the clipboard may take to hand its text
/// over: one that hangs would leave the read waiting for good.
pub(crate) const READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The system clipboard's plain text.
///
/// ```no_run
/// use std::sync::Arc;
///
/// use rustnative_core::Services;
/// use rustnative_linux::LinuxClipboard;
///
/// let services = Services::default().with_clipboard(Arc::new(LinuxClipboard));
/// ```
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxClipboard;

fn clipboard() -> Result<gtk::gdk::Clipboard, ServiceError> {
    gtk::gdk::Display::default()
        .map(|display| display.clipboard())
        .ok_or_else(|| ServiceError::new("no display is open"))
}

#[async_trait::async_trait]
impl ClipboardService for LinuxClipboard {
    async fn read_text(&self) -> Result<Option<String>, ServiceError> {
        on_gtk(|| async {
            gtk::glib::future_with_timeout(READ_LIMIT, clipboard()?.read_text_future())
                .await
                .map_err(|_| ServiceError::new("the clipboard's owner does not answer"))?
                .map(|text| text.map(|text| text.to_string()))
                .map_err(|error| {
                    ServiceError::new(format!("reading the clipboard: {error}")).with_source(error)
                })
        })
        .await
    }

    async fn write_text(&self, value: String) -> Result<(), ServiceError> {
        on_gtk(move || async move {
            clipboard()?.set_text(&value);
            Ok(())
        })
        .await
    }
}

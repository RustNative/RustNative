//! Native Win32 clipboard service.

#[cfg(windows)]
use super::run_blocking;
#[cfg(windows)]
use crate::ffi::Clipboard;

/// Native Win32 clipboard service. Applications opt into it by injecting an
/// `Arc<WindowsClipboard>` into `rustnative_core::Services`.
#[cfg(windows)]
#[derive(Debug, Default)]
pub struct WindowsClipboard;

#[cfg(windows)]
#[async_trait::async_trait]
impl rustnative_core::ClipboardService for WindowsClipboard {
    async fn read_text(&self) -> Result<Option<String>, rustnative_core::ServiceError> {
        run_blocking(read_text_now).await
    }

    async fn write_text(&self, text: String) -> Result<(), rustnative_core::ServiceError> {
        run_blocking(move || write_text_now(&text)).await
    }
}

/// Reads the clipboard's plain text synchronously on the calling thread,
/// waiting briefly for another process that holds it.
///
/// Shared by [`WindowsClipboard::read_text`] (which runs it on the blocking
/// pool) and the native backend's paste handling (which runs it on the UI
/// thread, inside the key press that asked for it).
#[cfg(windows)]
pub(crate) fn read_text_now() -> Result<Option<String>, rustnative_core::ServiceError> {
    Clipboard::open()
        .and_then(|clipboard| Clipboard::text(&clipboard))
        .map_err(|error| unavailable("reading", &error))
}

/// Replaces the clipboard's content with `text`, synchronously. See
/// [`read_text_now`].
#[cfg(windows)]
pub(crate) fn write_text_now(text: &str) -> Result<(), rustnative_core::ServiceError> {
    Clipboard::open()
        .and_then(|clipboard| Clipboard::set_text(&clipboard, text))
        .map_err(|error| unavailable("writing", &error))
}

#[cfg(windows)]
fn unavailable(doing: &str, error: &std::io::Error) -> rustnative_core::ServiceError {
    rustnative_core::ServiceError::new(format!("{doing} the clipboard failed: {error}"))
}

/// Serializes every test that touches the system clipboard: it is one
/// process-wide (indeed system-wide) resource, and the test harness runs
/// tests concurrently.
#[cfg(all(test, windows))]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(all(test, windows))]
mod tests {
    use rustnative_core::ClipboardService;

    use super::*;

    // One thread's close closed the clipboard another thread of the process
    // was reading, and the reader then took it for empty, or read text the
    // system had freed.
    #[test]
    #[ignore = "opens the clipboard, on a desktop its user's own: run it in a window station of its own; CI runs it with --ignored"]
    fn two_threads_never_share_one_open_clipboard() {
        let _clipboard = test_lock();
        // Its message-only window is a USER object (`harness::exclusive`).
        let _exclusive = crate::native::harness::exclusive();
        // Where this session may not open it at all, there is nothing to share.
        let Ok(held) = Clipboard::open() else { return };
        let before = Clipboard::text(&held).expect("open, so it can be read");
        std::thread::spawn(|| assert!(read_text_now().is_err(), "opened twice")).join().unwrap();
        // Not `assert_eq!`: it prints the text, which may be the user's own.
        assert!(Clipboard::text(&held).expect("still open") == before, "another text");
        drop(held);
        assert!(std::thread::spawn(read_text_now).join().unwrap().is_ok(), "closed by now");
    }

    /// Guards against a write with no owner window, which Windows refuses
    /// (`Clipboard::set_text`): a write must be readable back, through both
    /// the synchronous helpers and the async service.
    #[test]
    #[ignore = "opens the clipboard, on a desktop its user's own: run it in a window station of its own; CI runs it with --ignored"]
    fn written_text_reads_back() {
        let _clipboard = test_lock();
        // Its message-only window is a USER object (`harness::exclusive`).
        let _exclusive = crate::native::harness::exclusive();
        let marker = format!("rustnative clipboard round trip {}", std::process::id());
        let mut result = Err(rustnative_core::ServiceError::new("never attempted"));
        for _ in 0..20 {
            // The clipboard is a system-wide resource another process may
            // briefly hold open.
            result = write_text_now(&marker);
            if result.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        result.expect("writing the clipboard");
        let read = read_text_now().expect("reading the clipboard");
        assert!(read.as_ref() == Some(&marker), "another text");

        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let service = WindowsClipboard;
        let async_marker = format!("{marker} (async)");
        runtime.block_on(service.write_text(async_marker.clone())).expect("async write");
        let read = runtime.block_on(service.read_text()).expect("async read");
        assert!(read == Some(async_marker), "another text");
    }
}

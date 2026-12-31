//! Service contracts for things a host offers beside its windows: the share
//! sheet, background work the host schedules, and documents the person
//! chose (`PLAN.md` 2.5: a component asks for the contract, a backend
//! provides it, and nothing names a platform).

use std::time::Duration;

use super::ServiceError;
use crate::identity::{NodeId, WindowId};

/// What to offer to the host's share sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShareRequest {
    /// The text to share.
    pub text: String,
    /// A subject or title, where the receiving application has one (an
    /// email's subject).
    pub subject: Option<String>,
    /// A link to share alongside the text.
    pub url: Option<String>,
    /// The node the sheet is presented from. Hosts that present sharing as
    /// a popover anchored to its source (iPadOS) require it; others ignore
    /// it.
    pub anchor: Option<NodeId>,
    /// The window the sheet belongs to.
    pub owner: Option<WindowId>,
}

impl ShareRequest {
    /// Sharing `text`.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }

    /// With `subject`.
    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// With a link.
    #[must_use]
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Presented from `node` in window `owner`.
    #[must_use]
    pub const fn from_node(mut self, owner: WindowId, node: NodeId) -> Self {
        self.owner = Some(owner);
        self.anchor = Some(node);
        self
    }
}

/// The host's share sheet ([`crate::Capability::SystemShare`]).
#[async_trait::async_trait]
pub trait ShareService: Send + Sync {
    /// Offers `request` to the share sheet. Returns once the sheet is shown;
    /// what the person does with it is theirs.
    async fn share(&self, request: ShareRequest) -> Result<(), ServiceError>;
}

/// What must hold before background work runs — the contract both mobile
/// hosts impose on it, stated portably.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkConstraints {
    /// The network is reachable.
    pub network: bool,
    /// The device is on external power.
    pub charging: bool,
    /// Run at the latest this long after it was scheduled, even if the other
    /// constraints never hold. Give Android at least 15 minutes: from version
    /// 15 on it may refuse less, and then nothing is scheduled and
    /// [`WorkScheduler::schedule`] fails.
    pub max_delay: Option<Duration>,
}

/// Background work the *host* schedules, so it runs even when the
/// application does not (Android's `JobScheduler`, iOS's background tasks).
///
/// A job is named, and its handler is registered with the backend where
/// every process start reaches it (on Android, the function
/// `export_main!(…, work = …)` names), because a host may start the process
/// for the job alone. In-process work that runs only while the application
/// does is `rustnative_data::BackgroundWork`.
pub trait WorkScheduler: Send + Sync {
    /// Schedules job `name` to run once `constraints` hold (or their longest
    /// delay is over); scheduling it again replaces the pending one.
    ///
    /// # Errors
    ///
    /// The host refused it.
    fn schedule(&self, name: &str, constraints: WorkConstraints) -> Result<(), ServiceError>;

    /// Cancels job `name` if it is pending.
    ///
    /// # Errors
    ///
    /// The host's scheduler could not be reached.
    fn cancel(&self, name: &str) -> Result<(), ServiceError>;

    /// Whether job `name` is waiting to run.
    ///
    /// # Errors
    ///
    /// The host's scheduler could not be asked. The job may be waiting.
    fn is_pending(&self, name: &str) -> Result<bool, ServiceError>;
}

/// Reading and writing the documents a file dialog chose
/// ([`super::FileDialogService`] answers with their locations: a path on a
/// desktop, a `content://` URI on Android).
#[async_trait::async_trait]
pub trait DocumentService: Send + Sync {
    /// The document's bytes.
    async fn read(&self, location: String) -> Result<Vec<u8>, ServiceError>;
    /// Replaces the document's contents.
    ///
    /// When this fails, or the process ends before it answers, the document
    /// holds its old contents or the new ones, and not a part of either. A
    /// host that cannot replace a document in one step (Android) keeps both
    /// until that is so again, and its error says when it is not yet. Of a
    /// document it may write and not read it can keep the new ones alone.
    ///
    /// # Errors
    ///
    /// The document could not be written, or on such a host no copy of it
    /// could be made first, and then it was not touched.
    async fn write(&self, location: String, bytes: Vec<u8>) -> Result<(), ServiceError>;
}

/// Documents as files: for every host whose dialogs answer with paths
/// (Windows, Linux, macOS).
///
/// A write replaces the document atomically ([`crate::fs::write_atomic`]):
/// a crash or power loss in the middle leaves the old document or the new
/// one, never an empty or partial one; it can leave a hidden temporary
/// file (`.<name>.<process>-<n>.tmp`) beside the document, which nothing
/// reads or cleans up. With the `threads` feature the file
/// is read and written on a thread of its own, so awaiting either never
/// blocks the executor (or the UI thread a local task runs on).
///
/// ```
/// # use rustnative_core::services::{DocumentService, FileDocuments};
/// # let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
/// let path = std::env::temp_dir().join("rustnative-file-documents-doc.txt");
/// let location = path.display().to_string();
/// runtime.block_on(async {
///     FileDocuments.write(location.clone(), b"notes".to_vec()).await.unwrap();
///     assert_eq!(FileDocuments.read(location).await.unwrap(), b"notes");
/// });
/// # let _ = std::fs::remove_file(path);
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct FileDocuments;

#[async_trait::async_trait]
impl DocumentService for FileDocuments {
    async fn read(&self, location: String) -> Result<Vec<u8>, ServiceError> {
        off_thread(move || in_file(&location, |path| std::fs::read(path))).await
    }

    async fn write(&self, location: String, bytes: Vec<u8>) -> Result<(), ServiceError> {
        off_thread(move || in_file(&location, |path| crate::fs::write_atomic(path, &bytes))).await
    }
}

/// Does `work` with the file at `location`, whose name an error says.
fn in_file<T>(
    location: &str,
    work: impl FnOnce(&str) -> std::io::Result<T>,
) -> Result<T, ServiceError> {
    #[cfg(test)]
    tests::WORKED_HERE.set(true);
    work(location)
        .map_err(|error| ServiceError::new(format!("{location}: {error}")).with_source(error))
}

/// Runs blocking file work on a thread of its own and awaits it.
#[cfg(feature = "threads")]
async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ServiceError> + Send + 'static,
) -> Result<T, ServiceError> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("rustnative-documents".to_owned())
        .spawn(move || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = sender.send(work());
        })
        .map_err(|error| {
            ServiceError::new(format!("could not start a file thread: {error}")).with_source(error)
        })?;
    receiver.await.map_err(|_| ServiceError::new("the file thread stopped without answering"))?
}

/// Without threads there is nowhere else to run it: the work runs here,
/// and its result is a future that is already ready, as the threaded
/// version's callers await.
#[cfg(not(feature = "threads"))]
fn off_thread<T>(
    work: impl FnOnce() -> Result<T, ServiceError>,
) -> std::future::Ready<Result<T, ServiceError>> {
    std::future::ready(work())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
mod tests {
    use std::io::Read as _;

    use super::*;

    thread_local! {
        /// Whether this thread has worked with a document's file.
        pub(super) static WORKED_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    // L3-F37: a slow disk held up the executor, and a local task's window.
    #[cfg(feature = "threads")]
    #[test]
    fn a_document_s_file_is_never_touched_on_the_executor_s_thread() {
        let path = std::env::temp_dir()
            .join(format!("rustnative-documents-thread-{}.txt", std::process::id()));
        let location = path.display().to_string();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(FileDocuments.write(location.clone(), b"text".to_vec())).unwrap();
        assert!(!WORKED_HERE.get(), "written on the executor's thread");
        let read = runtime.block_on(FileDocuments.read(location.clone())).unwrap();
        assert!(!WORKED_HERE.get(), "read on the executor's thread");
        assert_eq!(read, b"text");
        in_file(&location, |path| std::fs::remove_file(path)).unwrap();
        assert!(WORKED_HERE.get(), "work done here is seen");
    }

    // L3-F37: a write replaces the document whole rather than truncating
    // and rewriting it in place, which is what lets a crash in the middle
    // leave an empty or partial document. A reader that opened the old
    // document still reads all of it.
    #[test]
    fn writing_a_document_replaces_it_instead_of_rewriting_it_in_place() {
        let path = std::env::temp_dir()
            .join(format!("rustnative-documents-replace-{}.txt", std::process::id()));
        std::fs::write(&path, b"the old document").unwrap();
        let mut reader = std::fs::File::open(&path).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(FileDocuments.write(path.display().to_string(), b"new".to_vec())).unwrap();
        let mut old = Vec::new();
        reader.read_to_end(&mut old).unwrap();
        assert_eq!(old, b"the old document", "the old file was never cut short");
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        drop(reader);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_file(path);
    }

    // ERR-1
    #[test]
    fn a_document_that_is_not_there_says_so_as_a_kind() {
        let path = std::env::temp_dir().join("rustnative-documents-none").join("none.txt");
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let error = runtime.block_on(FileDocuments.read(path.display().to_string())).unwrap_err();
        let cause = std::error::Error::source(&error).and_then(|cause| cause.downcast_ref());
        assert_eq!(cause.map(std::io::Error::kind), Some(std::io::ErrorKind::NotFound), "{error}");
    }
}

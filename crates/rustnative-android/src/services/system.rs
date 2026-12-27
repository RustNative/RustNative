//! The clipboard, documents through the Storage Access Framework, URLs,
//! notifications, and the share sheet.

use std::path::Path;

use rustnative_core::{
    ClipboardService, FileDialogKind, FileDialogRequest, FileDialogService, ServiceError,
    SystemService, UrlPolicy,
};

use super::documents::{Documents, Provider, Unread, UnsettledDocument};
use super::{Answer, abandon, checked, java, off_thread, pending};
use crate::jni_host::{Arg, Class, Ret};

/// The clipboard. Android hands its contents only to the application with
/// input focus: read it from an event handler, not from a background task.
#[derive(Debug, Default, Clone, Copy)]
pub struct AndroidClipboard;

#[async_trait::async_trait]
impl ClipboardService for AndroidClipboard {
    async fn read_text(&self) -> Result<Option<String>, ServiceError> {
        Ok(java(Class::Services, "readClipboard", "()Ljava/lang/String;", &[])?.string())
    }

    async fn write_text(&self, value: String) -> Result<(), ServiceError> {
        java(Class::Services, "writeClipboard", "(Ljava/lang/String;)V", &[Arg::Str(&value)])
            .map(drop)
    }
}

/// Documents through the Storage Access Framework. The answer is a
/// `content://` URI, not a path: Android's scoped storage gives the
/// application the document, not the file system. Read and write it with
/// [`read_document`] and [`write_document`]; the grant is persisted, so the
/// URI stays usable across restarts.
#[derive(Debug, Default, Clone, Copy)]
pub struct AndroidFileDialogs;

#[async_trait::async_trait]
impl FileDialogService for AndroidFileDialogs {
    async fn show(&self, request: FileDialogRequest) -> Result<Option<String>, ServiceError> {
        let kind = match request.kind {
            FileDialogKind::OpenFile => 0,
            FileDialogKind::SaveFile => 1,
            FileDialogKind::PickFolder => 2,
        };
        let extensions: Vec<String> = request
            .filters
            .iter()
            .flat_map(|(_, extensions)| extensions.iter())
            .map(|extension| extension.trim_start_matches("*.").trim_start_matches('.').to_owned())
            .filter(|extension| !extension.is_empty() && extension != "*")
            .collect();
        let (token, answer) = pending()?;
        let title = request.title.unwrap_or_default();
        let started = java(
            Class::Services,
            "pickDocument",
            "(II[Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[Arg::Int(token), Arg::Int(kind), Arg::Strs(&extensions), Arg::Str(&title)],
        )
        .and_then(checked);
        if let Err(error) = started {
            abandon(token);
            return Err(error);
        }
        match answer.await {
            Ok(Answer::Chosen(uri)) => Ok(uri),
            Ok(Answer::Answered) | Err(_) => Ok(None),
        }
    }
}

/// The documents of the class that copies them: `RnServices`, which refuses
/// the application's own, or the device suite's.
#[derive(Debug, Clone, Copy)]
pub(crate) struct JavaDocuments(pub(crate) Class);

impl JavaDocuments {
    fn copy(self, method: &str, uri: &str, file: &Path) -> Result<Option<String>, ServiceError> {
        let file = file.to_string_lossy();
        java(
            self.0,
            method,
            "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[Arg::Str(uri), Arg::Str(&file)],
        )
        .map(Ret::string)
    }
}

impl Provider for JavaDocuments {
    fn copy_out(&self, uri: &str, to: &Path) -> Result<(), Unread> {
        match self.copy("documentOut", uri, to) {
            Ok(None) => Ok(()),
            // `RnDocuments.CLOSED`.
            Ok(Some(error)) => Err(match error.strip_prefix("closed: ") {
                Some(error) => Unread::Closed(error.to_owned()),
                None => Unread::Broken(error),
            }),
            Err(error) => Err(Unread::Broken(error.to_string())),
        }
    }

    fn copy_in(&self, uri: &str, from: &Path) -> Result<(), ServiceError> {
        self.copy("documentIn", uri, from)?.map_or(Ok(()), |error| Err(ServiceError::new(error)))
    }
}

/// Other applications' documents, and what is kept of a write to one.
fn documents() -> Result<Documents<JavaDocuments>, ServiceError> {
    let directory = java(Class::Services, "noBackupDir", "()Ljava/lang/String;", &[])?
        .string()
        .ok_or_else(|| ServiceError::new("the application has no files directory yet"))?;
    let directory = Path::new(&directory).join("rustnative").join("documents");
    Ok(Documents::new(directory, JavaDocuments(Class::Services)))
}

/// Settles what the last process was cut off in, on a thread of its own: the
/// start does not wait for a provider, nor for the disk.
pub(crate) fn settle_documents() {
    let started = std::thread::Builder::new().name("rustnative-documents".into()).spawn(|| {
        if let Ok(documents) = documents() {
            documents.settle_all();
        }
    });
    if let Err(error) = started {
        rustnative_core::log::error(&format!("rustnative: no thread for documents: {error}"));
    }
}

/// The writes to documents that were cut off or failed, and could be neither
/// finished nor taken back, oldest first: the grant or the document is gone,
/// or somebody has changed it since. Offer the person the two versions, and
/// [`discard`](UnsettledDocument::discard) what they have seen to.
///
/// # Errors
///
/// The process has no Android context yet.
pub fn unsettled_documents() -> Result<Vec<UnsettledDocument>, ServiceError> {
    Ok(documents()?.unsettled())
}

/// The bytes of a document a file dialog chose (a `content://` URI).
///
/// # Errors
///
/// The document's provider refused to open it, or it holds a part of a write
/// that was cut off and cannot be finished ([`unsettled_documents`]).
pub fn read_document(uri: &str) -> Result<Vec<u8>, ServiceError> {
    documents()?.before_reading(uri)?;
    match java(Class::Services, "readUri", "(Ljava/lang/String;)[B", &[Arg::Str(uri)])? {
        Ret::Bytes(Some(bytes)) => Ok(bytes),
        _ => Err(ServiceError::new(format!("could not read {uri}"))),
    }
}

/// Replaces the contents of a document a file dialog chose.
///
/// A provider empties the document and then takes the new bytes, so both
/// versions are first put into the application's private files, which take
/// that much room for as long. A write that fails puts the old contents
/// back (where the grant does not let the application read the document,
/// there are none to put back); what a crash cuts off is finished at the next start, or when the
/// document is next read or written. What can be neither is kept, up to 16
/// of them, and listed by [`unsettled_documents`]. A provider that fails
/// only after it took every byte does not say so to anybody.
///
/// # Errors
///
/// The document has its old contents: its provider refused it or failed, or
/// there was no room for the copies, and then it was not touched. Where the
/// old contents could not be put back, or the grant does not let the
/// application read them, the error says so.
pub fn write_document(uri: &str, bytes: &[u8]) -> Result<(), ServiceError> {
    documents()?.write(uri, bytes)
}

/// Documents through the Storage Access Framework: the `content://` URIs
/// [`AndroidFileDialogs`](super::AndroidFileDialogs) answers with.
#[derive(Debug, Clone, Copy, Default)]
pub struct AndroidDocuments;

#[async_trait::async_trait]
impl rustnative_core::services::DocumentService for AndroidDocuments {
    async fn read(&self, location: String) -> Result<Vec<u8>, ServiceError> {
        off_thread(move || read_document(&location)).await?
    }

    async fn write(&self, location: String, bytes: Vec<u8>) -> Result<(), ServiceError> {
        off_thread(move || write_document(&location, &bytes)).await?
    }
}

/// URLs, notifications, and the share sheet. A URL is sent as
/// `ACTION_VIEW` only once its [`UrlPolicy`] allows it (by default `http`,
/// `https`, and `mailto`); any installed application can claim any other
/// scheme.
#[derive(Debug, Default)]
pub struct AndroidSystem {
    channel: Option<String>,
    url_policy: UrlPolicy,
}

impl AndroidSystem {
    /// Notifications on `channel` (created on first use; its name is what
    /// the person sees in the application's notification settings) rather
    /// than the default one.
    #[must_use]
    pub fn on_channel(channel: impl Into<String>) -> Self {
        Self { channel: Some(channel.into()), url_policy: UrlPolicy::default() }
    }

    /// This service, opening the URLs `policy` allows.
    #[must_use]
    pub fn with_url_policy(mut self, policy: UrlPolicy) -> Self {
        self.url_policy = policy;
        self
    }

    /// Posts a notification whose `actions` (id, label) return as
    /// `Event::SurfaceAction` from the tray when tapped; returns its id.
    ///
    /// # Errors
    ///
    /// `POST_NOTIFICATIONS` is not granted (ask for
    /// `Permission::Notifications` first), or notifications are off.
    pub fn notify_with_actions(
        &self,
        title: &str,
        body: &str,
        actions: &[(String, String)],
    ) -> Result<i32, ServiceError> {
        let Ret::Int(id) = java(Class::Services, "nextNotification", "()I", &[])? else {
            return Err(ServiceError::new("no notification id"));
        };
        let flat: Vec<String> =
            actions.iter().flat_map(|(id, label)| [id.clone(), label.clone()]).collect();
        let channel = self.channel.clone().unwrap_or_else(|| "rustnative.default".to_owned());
        checked(java(
            Class::Services,
            "notify",
            "(ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;)Ljava/lang/String;",
            &[Arg::Int(id), Arg::Str(&channel), Arg::Str(title), Arg::Str(body), Arg::Strs(&flat)],
        )?)?;
        Ok(id)
    }

    /// Offers `text` to the share sheet.
    ///
    /// # Errors
    ///
    /// The device has no share sheet.
    pub fn share(&self, text: &str, subject: Option<&str>) -> Result<(), ServiceError> {
        checked(java(
            Class::Services,
            "share",
            "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[Arg::Str(text), Arg::OptStr(subject)],
        )?)
    }
}

#[async_trait::async_trait]
impl rustnative_core::services::ShareService for AndroidSystem {
    async fn share(
        &self,
        request: rustnative_core::services::ShareRequest,
    ) -> Result<(), ServiceError> {
        // The share sheet is an activity of its own; no anchor is needed.
        let text = match &request.url {
            Some(url) if !request.text.is_empty() => format!("{}\n{url}", request.text),
            Some(url) => url.clone(),
            None => request.text.clone(),
        };
        let channel = self.channel.clone();
        off_thread(move || {
            AndroidSystem { channel, url_policy: UrlPolicy::default() }
                .share(&text, request.subject.as_deref())
        })
        .await?
    }
}

#[async_trait::async_trait]
impl SystemService for AndroidSystem {
    async fn open_url(&self, url: String) -> Result<(), ServiceError> {
        self.url_policy.check(&url)?;
        off_thread(move || {
            checked(java(
                Class::Services,
                "openUrl",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[Arg::Str(&url)],
            )?)
        })
        .await?
    }

    async fn notify(&self, title: String, body: String) -> Result<(), ServiceError> {
        self.notify_with_actions(&title, &body, &[]).map(drop)
    }
}

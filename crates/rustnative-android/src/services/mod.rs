//! The portable service contracts (`rustnative_core::Services`) on Android.
//!
//! | Service | Android |
//! |---|---|
//! | [`AndroidClipboard`] | `ClipboardManager` (Android lets only the focused application read it) |
//! | [`AndroidFileDialogs`] | the Storage Access Framework: `ACTION_OPEN_DOCUMENT`, `ACTION_CREATE_DOCUMENT`, `ACTION_OPEN_DOCUMENT_TREE`; the answer is a `content://` URI, read and written with [`read_document`] and [`write_document`]; what a crash cut off is finished at the next start, or listed by [`unsettled_documents`] |
//! | [`AndroidSystem`] | `ACTION_VIEW` for URLs; notifications on a channel, with actions returning as `Event::SurfaceAction`; the share sheet ([`AndroidSystem::share`]) |
//! | [`AndroidHttp`] | `HttpsURLConnection` with the system trust store and the application's network security config; pins checked in the handshake, on every hop, before a byte is written |
//! | [`AndroidPrinting`] | a PDF (`PdfDocument`) written to a file, or handed to `PrintManager`'s print UI |
//! | [`AndroidSerial`] | unavailable, saying why |
//! | [`AndroidLocale`] | ICU (`android.icu`): `NumberFormat`, `DateFormat`, `Collator`, `UCharacter` |
//! | [`AndroidSecureStorage`] | an AES-GCM key in the Android Keystore (`StrongBox` where the device has one) sealing values in the application's private files |
//! | [`AndroidPermissions`] | runtime permissions in the five portable states |
//! | [`AndroidPush`] | Firebase Cloud Messaging when the application ships it, else unavailable |
//! | [`AndroidStore`] | unavailable, saying why (Play Billing's bridge is owed) |
//! | [`AndroidConditions`] | `ConnectivityManager` and `BatteryManager` |
//! | [`BitmapDecoder`] | `BitmapFactory`, subsampled then scaled to the requested size |
//! | [`AndroidWork`] | `JobScheduler`: constrained jobs that run even when the application does not |
//! | [`FileStateStore`] | crash-safe files under `getFilesDir()/rustnative/state` |
//!
//! A service is `Send + Sync` and may be called from any thread: JNI
//! attaches the calling thread, and the Java half posts to the main thread
//! what must run there. Blocking work (HTTP, the Keystore, Play services)
//! runs on a thread of its own, awaited on a channel. An answer that comes
//! from an activity — a picked document, a permission prompt — arrives as
//! an activity or permissions result with a request code this module gave
//! out, and resolves the waiting future ([`pending`]).

mod answers;
mod documents;
mod hosts;
mod state_store;

#[cfg(test)]
pub(crate) use hosts::Verdict;
pub(crate) use hosts::verdict;
pub use state_store::FileStateStore;

#[cfg(target_os = "android")]
mod data;
#[cfg(target_os = "android")]
mod http;
#[cfg(target_os = "android")]
mod industrial;
#[cfg(target_os = "android")]
mod locale;
#[cfg(target_os = "android")]
mod permissions;
#[cfg(target_os = "android")]
mod product;
#[cfg(target_os = "android")]
mod secure_storage;
#[cfg(target_os = "android")]
mod system;
#[cfg(target_os = "android")]
mod work;

#[cfg(target_os = "android")]
pub use data::{AndroidConditions, BitmapDecoder};
#[cfg(target_os = "android")]
pub use documents::UnsettledDocument;
#[cfg(target_os = "android")]
pub use http::AndroidHttp;
#[cfg(target_os = "android")]
pub use industrial::{AndroidPrinting, AndroidSerial};
#[cfg(target_os = "android")]
pub use locale::AndroidLocale;
#[cfg(target_os = "android")]
pub use permissions::AndroidPermissions;
#[cfg(target_os = "android")]
pub use product::{AndroidPush, AndroidStore};
#[cfg(target_os = "android")]
pub use secure_storage::AndroidSecureStorage;
#[cfg(target_os = "android")]
pub(crate) use system::settle_documents;
#[cfg(target_os = "android")]
pub use system::{
    AndroidClipboard, AndroidDocuments, AndroidFileDialogs, AndroidSystem, read_document,
    unsettled_documents, write_document,
};
#[cfg(all(target_os = "android", feature = "device-tests"))]
pub(crate) use work::job_id;
#[cfg(target_os = "android")]
pub(crate) use work::run as run_job;
#[cfg(target_os = "android")]
pub use work::{AndroidWork, JobHandler};
#[cfg(all(target_os = "android", feature = "device-tests"))]
pub(crate) use {documents::Documents, system::JavaDocuments};

#[cfg(target_os = "android")]
pub(crate) use plumbing::*;

#[cfg(target_os = "android")]
mod plumbing {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use rustnative_core::ServiceError;

    use super::answers::{Answers, token_of};
    use crate::jni_host::{Arg, Class, JavaRef, Ret, call_static};

    /// What an activity answered.
    #[derive(Debug)]
    pub(crate) enum Answer {
        /// An activity result: whether it was `RESULT_OK`, and the URI it chose.
        Chosen(Option<String>),
        /// A permission prompt was answered.
        Answered,
    }

    static PENDING: Mutex<Option<Answers<tokio::sync::oneshot::Sender<Answer>>>> = Mutex::new(None);

    /// A token for an answer to come, and where it arrives.
    pub(crate) fn pending() -> Result<(i32, tokio::sync::oneshot::Receiver<Answer>), ServiceError> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let token = with_pending(|pending| pending.ask(sender))
            .ok_or_else(|| ServiceError::new("too many requests are waiting for an answer"))?;
        Ok((token, receiver))
    }

    /// Forgets a token whose request never started.
    pub(crate) fn abandon(token: i32) {
        with_pending(|pending| pending.take(token));
    }

    fn with_pending<R>(
        f: impl FnOnce(&mut Answers<tokio::sync::oneshot::Sender<Answer>>) -> R,
    ) -> R {
        let mut pending = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f(pending.get_or_insert_with(|| {
            // Not known, it counts as the first: only an answer to the last
            // run could then be taken for one to this.
            let run = java(Class::Services, "nextRun", "()I", &[]);
            Answers::of_run(run.map_or(0, Ret::int))
        }))
    }

    /// Hands `answer` to whoever waits for it, or back when nobody does.
    fn resolve(token: i32, answer: Answer) -> Result<(), Answer> {
        if let Some(sender) = with_pending(|pending| pending.take(token)) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = sender.send(answer);
            Ok(())
        } else {
            Err(answer)
        }
    }

    /// An activity result arrived (a document chosen).
    pub(crate) fn activity_result(request: i32, result: i32, data: Option<JavaRef>) {
        let Some((token, opens)) = token_of(request) else { return };
        // RESULT_OK is -1.
        let uri = if result == -1 {
            data.and_then(|data| {
                call_static(
                    Class::Services,
                    "resultUri",
                    "(Landroid/content/Intent;)Ljava/lang/String;",
                    &[Arg::Obj(&data)],
                )
                .ok()
                .and_then(Ret::string)
            })
        } else {
            None
        };
        let Err(Answer::Chosen(Some(uri))) = resolve(token, Answer::Chosen(uri)) else {
            return;
        };
        // An earlier run of the application asked, which Android ended while
        // the person chose.
        if !opens {
            rustnative_core::log::error(
                "a folder or a place to save to was chosen for an earlier run of the application, \
                 and is lost",
            );
            return;
        }
        let kind = java(
            Class::Services,
            "documentType",
            "(Ljava/lang/String;)Ljava/lang/String;",
            &[Arg::Str(&uri)],
        );
        let mime_type = kind.ok().and_then(Ret::string).unwrap_or_default();
        crate::entry::tell(rustnative_core::Event::ShareReceived {
            share: rustnative_core::SharedContent {
                text: None,
                subject: None,
                items: vec![rustnative_core::SharedItem { uri, mime_type }],
            },
        });
    }

    /// A permission request was answered.
    pub(crate) fn permissions_answered(request: i32, _permissions: &[String], _results: &[i32]) {
        // One nobody waits for is told all the same: where the permission
        // stands is Android's to say.
        if let Some((token, _)) = token_of(request) {
            drop(resolve(token, Answer::Answered));
        }
    }

    /// The application's private files directory.
    pub(crate) fn files_dir() -> Result<PathBuf, ServiceError> {
        java(Class::Services, "filesDir", "()Ljava/lang/String;", &[])?
            .string()
            .map(PathBuf::from)
            .ok_or_else(|| ServiceError::new("the application has no files directory yet"))
    }

    /// The application's cache directory.
    pub(crate) fn cache_dir() -> Result<PathBuf, ServiceError> {
        java(Class::Services, "cacheDir", "()Ljava/lang/String;", &[])?
            .string()
            .map(PathBuf::from)
            .ok_or_else(|| ServiceError::new("the application has no cache directory yet"))
    }

    /// Calls a static Java method, its failure as a service error.
    pub(crate) fn java(
        class: Class,
        name: &str,
        signature: &str,
        args: &[Arg<'_>],
    ) -> Result<Ret, ServiceError> {
        call_static(class, name, signature, args).map_err(ServiceError::from_error)
    }

    /// A Java method's error message (a non-null `String` result) as an error.
    pub(crate) fn checked(ret: Ret) -> Result<(), ServiceError> {
        ret.string().map_or(Ok(()), |message| Err(ServiceError::new(message)))
    }

    /// Runs blocking `work` on a thread of its own and awaits it.
    pub(crate) async fn off_thread<R: Send + 'static>(
        work: impl FnOnce() -> R + Send + 'static,
    ) -> Result<R, ServiceError> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("rustnative-service".into())
            .spawn(move || {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = reply.send(work());
            })
            .map_err(|error| {
                ServiceError::new(format!("could not start a service thread: {error}"))
                    .with_source(error)
            })?;
        answer.await.map_err(|_| ServiceError::new("the service thread ended without answering"))
    }
}

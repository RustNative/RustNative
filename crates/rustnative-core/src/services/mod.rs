//! Platform-independent service contracts.
//!
//! Components only ever see [`Services`], a portable registry of optional
//! `Arc<dyn Trait>` contracts — never a platform backend's concrete type —
//! which is what keeps `crate::component` free of any platform dependency.
//! See `memory` for the deterministic in-memory implementations used by
//! tests and previews.

mod file_state;
mod hosted;
mod memory;
mod url_policy;

pub use file_state::FileStateStore;
pub use hosted::{
    DocumentService, FileDocuments, ShareRequest, ShareService, WorkConstraints, WorkScheduler,
};
pub use memory::{MemoryClipboard, MemoryStorage};
pub use url_policy::UrlPolicy;

pub use crate::contracts::{
    CREDENTIAL_HEADERS, CallerHeaders, CertificatePins, ExtensionMethod, HostPins, HttpRequest,
    HttpResponse, HttpService, IDEMPOTENCY_KEY, Method, OWNER, Redirects, SIGNED_OUT, ServiceError,
    ServiceErrorKind, check_header, in_the_clear, is_credential_header, is_origin_header, origin,
    same_origin, subject_public_key_info,
};

use std::fmt;
use std::sync::Arc;

use crate::WindowId;

/// Persistent key-value storage.
#[async_trait::async_trait]
pub trait StorageService: Send + Sync {
    /// Returns the value stored under `key`, or `None` if it has none.
    async fn get(&self, key: String) -> Result<Option<Vec<u8>>, ServiceError>;
    /// Stores `value` under `key`, replacing any existing value.
    async fn set(&self, key: String, value: Vec<u8>) -> Result<(), ServiceError>;
    /// Removes the value stored under `key`, if any.
    async fn remove(&self, key: String) -> Result<(), ServiceError>;
}

/// The system clipboard, restricted to plain text.
#[async_trait::async_trait]
pub trait ClipboardService: Send + Sync {
    /// Returns the clipboard's current plain-text content, if any.
    async fn read_text(&self) -> Result<Option<String>, ServiceError>;
    /// Replaces the clipboard's content with `value`.
    async fn write_text(&self, value: String) -> Result<(), ServiceError>;
}

/// Which native file-dialog affordance to present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDialogKind {
    /// A dialog for choosing one existing file to open.
    OpenFile,
    /// A dialog for choosing a destination path to save to.
    SaveFile,
    /// A dialog for choosing a folder.
    PickFolder,
}

/// Parameters for one native file-dialog invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDialogRequest {
    /// Which dialog affordance to present.
    pub kind: FileDialogKind,
    /// An optional window title override.
    pub title: Option<String>,
    /// Named filter groups, each a display label paired with the file
    /// extensions it matches (e.g. `("Images", vec!["png", "jpg"])`).
    pub filters: Vec<(String, Vec<String>)>,
    /// The window this dialog is logically modal to, if any.
    ///
    /// Closes the standards audit's Phase 3 roadmap item 15: earlier
    /// versions of this type had no way to carry a window identity through
    /// to a platform backend at all, so every backend's dialog was shown
    /// with no owner regardless of which window the request logically
    /// belonged to (no taskbar grouping under the right window, no
    /// automatic re-enable-on-close relationship, and the dialog could
    /// surface behind its logical parent). A backend that supports window
    /// ownership (`rustnative-windows`'s `IFileDialog::Show`, for example)
    /// resolves this to its native window handle at dialog-creation time;
    /// a backend without a concept of window ownership, or asked to use a
    /// window id it does not recognize, may simply ignore it and show an
    /// unowned dialog rather than treating it as an error — an owner is an
    /// enhancement to the dialog's presentation, not a correctness
    /// requirement the dialog cannot function without.
    pub owner: Option<WindowId>,
}

/// A native open/save/pick-folder file dialog.
#[async_trait::async_trait]
pub trait FileDialogService: Send + Sync {
    /// Shows the dialog `request` describes and returns the chosen path, or
    /// `None` if the person cancelled.
    async fn show(&self, request: FileDialogRequest) -> Result<Option<String>, ServiceError>;
}

/// Shell-level integration: launching URLs and posting system
/// notifications.
#[async_trait::async_trait]
pub trait SystemService: Send + Sync {
    /// Opens `url` with the system's default handler — once the backend's
    /// [`UrlPolicy`] allows it, which by default means an `http`, `https`,
    /// or `mailto` URL. An implementation never hands the OS a URL its
    /// policy refuses.
    async fn open_url(&self, url: String) -> Result<(), ServiceError>;
    /// Posts a system notification with `title` and `body`.
    async fn notify(&self, title: String, body: String) -> Result<(), ServiceError>;
}

/// Application-owned platform services. Components only receive this portable
/// contract and therefore never need to import a platform backend's API.
///
/// # Why not a `ServiceFuture<T>` type alias
///
/// An earlier version of this module additionally exported
/// `pub type ServiceFuture<T> = Pin<Box<dyn Future<Output = Result<T,
/// ServiceError>> + Send>>`, intended as a hand-written alternative to
/// `#[async_trait::async_trait]`'s desugaring. It was never actually used as
/// a trait signature anywhere — every trait above uses `async fn` through
/// the macro instead — so it was two public async abstractions for the same
/// concept with no call site choosing between them (standards audit P2.26).
/// Removed rather than adopted, since the macro form is what every impl
/// (including `rustnative-windows`'s) already commits to.
///
/// # Example
///
/// An application registers concrete implementations once; components only
/// ever see the portable trait, so nothing in a component tree needs to
/// know which backend is running.
///
/// ```
/// use std::sync::Arc;
///
/// use rustnative_core::{MemoryClipboard, MemoryStorage, Services};
///
/// // `MemoryStorage`/`MemoryClipboard` are the deterministic in-memory
/// // implementations this crate ships for tests and headless use; a real
/// // application registers its platform's instead (for Windows, e.g.
/// // `rustnative_windows::WindowsClipboard`).
/// let services = Services::default()
///     .with_storage(Arc::new(MemoryStorage::default()))
///     .with_clipboard(Arc::new(MemoryClipboard::default()));
///
/// assert!(services.storage().is_some());
/// // A service the host did not register is absent rather than a stub that
/// // silently does nothing, so a component can detect and adapt.
/// assert!(services.http().is_none());
/// ```
#[derive(Clone, Default)]
pub struct Services {
    http: Option<Arc<dyn HttpService>>,
    storage: Option<Arc<dyn StorageService>>,
    clipboard: Option<Arc<dyn ClipboardService>>,
    file_dialogs: Option<Arc<dyn FileDialogService>>,
    system: Option<Arc<dyn SystemService>>,
    state: Option<Arc<dyn crate::persistence::StateStore>>,
    clock: Option<Arc<dyn crate::clock::Clock>>,
    permissions: Option<Arc<dyn crate::permission::PermissionService>>,
    catalogues: Option<Arc<crate::i18n::Catalogues>>,
    locale: Option<Arc<dyn crate::i18n::LocaleService>>,
    printing: Option<Arc<dyn crate::industrial::PrintService>>,
    serial: Option<Arc<dyn crate::industrial::SerialService>>,
    surfaces: crate::surfaces::Surfaces,
    flags: crate::product::Flags,
    secure_storage: Option<Arc<dyn crate::product::SecureStorage>>,
    push: Option<Arc<dyn crate::product::PushService>>,
    commerce: Option<Arc<dyn crate::product::CommerceService>>,
    share: Option<Arc<dyn ShareService>>,
    work: Option<Arc<dyn WorkScheduler>>,
    documents: Option<Arc<dyn DocumentService>>,
    pub(crate) packages:
        Arc<std::collections::BTreeMap<String, Arc<dyn std::any::Any + Send + Sync>>>,
    extensions:
        Arc<std::collections::BTreeMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>>,
}

impl fmt::Debug for Services {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Without `..`: a field added to `Services` does not compile until it
        // is here, and the hosts' tests decide each kind they read here
        // (L5-F4).
        let Self {
            http,
            storage,
            clipboard,
            file_dialogs,
            system,
            state,
            clock,
            permissions,
            catalogues,
            locale,
            printing,
            serial,
            secure_storage,
            push,
            commerce,
            share,
            work,
            documents,
            surfaces,
            flags,
            packages,
            extensions,
        } = self;
        f.debug_struct("Services")
            .field("http", &http.is_some())
            .field("storage", &storage.is_some())
            .field("clipboard", &clipboard.is_some())
            .field("file_dialogs", &file_dialogs.is_some())
            .field("system", &system.is_some())
            .field("state", &state.is_some())
            .field("clock", &clock.is_some())
            .field("permissions", &permissions.is_some())
            .field("catalogues", &catalogues.is_some())
            .field("locale", &locale.is_some())
            .field("printing", &printing.is_some())
            .field("serial", &serial.is_some())
            .field("secure_storage", &secure_storage.is_some())
            .field("push", &push.is_some())
            .field("commerce", &commerce.is_some())
            .field("share", &share.is_some())
            .field("work", &work.is_some())
            .field("documents", &documents.is_some())
            .field("surfaces", surfaces)
            .field("flags", flags)
            .field("packages", &packages.keys().collect::<Vec<_>>())
            .field("extensions", &extensions.len())
            .finish()
    }
}

impl Services {
    /// Returns `self` with `value` as its extension of type `T`, replacing
    /// any earlier one.
    ///
    /// An extension is a value a host constructs for one tree — a request's
    /// path and session on a server rendering one page, the registry a page
    /// render collects its interactive subtrees into — and that the
    /// components in that tree reach through the services they were given,
    /// never through a global (`PLAN.md` Web milestone H: per-request state).
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use rustnative_core::Services;
    ///
    /// struct RequestPath(String);
    /// let services = Services::default().with_extension(Arc::new(RequestPath("/notes".into())));
    /// assert_eq!(services.extension::<RequestPath>().map(|path| path.0.clone()), Some("/notes".into()));
    /// assert!(services.extension::<String>().is_none());
    /// ```
    #[must_use]
    pub fn with_extension<T: Send + Sync + 'static>(self, value: Arc<T>) -> Self {
        let mut extensions = (*self.extensions).clone();
        extensions.insert(std::any::TypeId::of::<T>(), value);
        Self { extensions: Arc::new(extensions), ..self }
    }

    /// The extension of type `T`, if the host set one
    /// ([`Self::with_extension`]).
    #[must_use]
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.extensions
            .get(&std::any::TypeId::of::<T>())
            .cloned()
            .and_then(|value| value.downcast::<T>().ok())
    }

    /// The service a package installed under `name`, if it did.
    #[must_use]
    pub fn package<T: Send + Sync + 'static>(&self, name: &str) -> Option<Arc<T>> {
        self.packages.get(name).cloned().and_then(|service| service.downcast::<T>().ok())
    }

    /// The handle through which the application asks for surfaces beyond
    /// its windows (Milestone 57); always present, realized where the
    /// backend has them.
    #[must_use]
    pub const fn surfaces(&self) -> &crate::surfaces::Surfaces {
        &self.surfaces
    }

    /// Returns `self` with `flags` as the feature flags (to share one
    /// [`crate::product::Flags`] with the code that refreshes it).
    #[must_use]
    pub fn with_flags(mut self, flags: crate::product::Flags) -> Self {
        self.flags = flags;
        self
    }

    /// The feature flags (Milestone 57): compiled defaults until remote
    /// configuration or a local override says otherwise.
    #[must_use]
    pub const fn flags(&self) -> &crate::product::Flags {
        &self.flags
    }

    /// Returns `self` with the secure store set (Milestone 57).
    #[must_use]
    pub fn with_secure_storage(mut self, service: Arc<dyn crate::product::SecureStorage>) -> Self {
        self.secure_storage = Some(service);
        self
    }

    /// Returns the secure store, if any.
    #[must_use]
    pub fn secure_storage(&self) -> Option<&Arc<dyn crate::product::SecureStorage>> {
        self.secure_storage.as_ref()
    }

    /// Returns `self` with remote push set (Milestone 57).
    #[must_use]
    pub fn with_push(mut self, service: Arc<dyn crate::product::PushService>) -> Self {
        self.push = Some(service);
        self
    }

    /// Returns remote push, if any.
    #[must_use]
    pub fn push(&self) -> Option<&Arc<dyn crate::product::PushService>> {
        self.push.as_ref()
    }

    /// Returns `self` with the store's billing set (Milestone 57).
    #[must_use]
    pub fn with_commerce(mut self, service: Arc<dyn crate::product::CommerceService>) -> Self {
        self.commerce = Some(service);
        self
    }

    /// Returns the store's billing, if any.
    #[must_use]
    pub fn commerce(&self) -> Option<&Arc<dyn crate::product::CommerceService>> {
        self.commerce.as_ref()
    }

    /// Returns `self` with the share sheet set.
    #[must_use]
    pub fn with_share(mut self, service: Arc<dyn ShareService>) -> Self {
        self.share = Some(service);
        self
    }

    /// Returns the share sheet, if the host has one.
    #[must_use]
    pub fn share(&self) -> Option<&Arc<dyn ShareService>> {
        self.share.as_ref()
    }

    /// Returns `self` with the host's background-work scheduler set.
    #[must_use]
    pub fn with_work(mut self, service: Arc<dyn WorkScheduler>) -> Self {
        self.work = Some(service);
        self
    }

    /// Returns the host's background-work scheduler, if it has one.
    #[must_use]
    pub fn work(&self) -> Option<&Arc<dyn WorkScheduler>> {
        self.work.as_ref()
    }

    /// Returns `self` with document access set.
    #[must_use]
    pub fn with_documents(mut self, service: Arc<dyn DocumentService>) -> Self {
        self.documents = Some(service);
        self
    }

    /// Returns document access, if set.
    #[must_use]
    pub fn documents(&self) -> Option<&Arc<dyn DocumentService>> {
        self.documents.as_ref()
    }

    /// Returns `self` with the printing service set (Milestone 51).
    #[must_use]
    pub fn with_printing(mut self, service: Arc<dyn crate::industrial::PrintService>) -> Self {
        self.printing = Some(service);
        self
    }

    /// Returns the configured printing service, if any.
    #[must_use]
    pub fn printing(&self) -> Option<&Arc<dyn crate::industrial::PrintService>> {
        self.printing.as_ref()
    }

    /// Returns `self` with the serial-port service set (Milestone 51).
    #[must_use]
    pub fn with_serial(mut self, service: Arc<dyn crate::industrial::SerialService>) -> Self {
        self.serial = Some(service);
        self
    }

    /// Returns the configured serial-port service, if any.
    #[must_use]
    pub fn serial(&self) -> Option<&Arc<dyn crate::industrial::SerialService>> {
        self.serial.as_ref()
    }

    /// Returns `self` with the permission service set.
    #[must_use]
    pub fn with_permissions(
        mut self,
        service: Arc<dyn crate::permission::PermissionService>,
    ) -> Self {
        self.permissions = Some(service);
        self
    }

    /// The permission service, if the host has one.
    #[must_use]
    pub fn permissions(&self) -> Option<&Arc<dyn crate::permission::PermissionService>> {
        self.permissions.as_ref()
    }

    /// Resolves messages from `catalogues` (Milestone 46).
    #[must_use]
    pub fn with_catalogues(mut self, catalogues: Arc<crate::i18n::Catalogues>) -> Self {
        self.catalogues = Some(catalogues);
        self
    }

    /// The message catalogues messages are resolved from (Milestone 46).
    #[must_use]
    pub fn catalogues(&self) -> Option<&Arc<crate::i18n::Catalogues>> {
        self.catalogues.as_ref()
    }

    /// Uses `service` for locale-aware formatting (Milestone 46).
    #[must_use]
    pub fn with_locale_service(mut self, service: Arc<dyn crate::i18n::LocaleService>) -> Self {
        self.locale = Some(service);
        self
    }

    /// Uses `service` for locale-aware formatting unless one was given: a
    /// host's choice, which the application's own goes before.
    #[must_use]
    pub fn or_locale_service(mut self, service: Arc<dyn crate::i18n::LocaleService>) -> Self {
        self.locale.get_or_insert(service);
        self
    }

    /// Locale-aware formatting: the host's, or — when none was provided —
    /// the deterministic [`crate::i18n::InvariantLocale`].
    #[must_use]
    pub fn locale_service(&self) -> Arc<dyn crate::i18n::LocaleService> {
        self.locale.clone().unwrap_or_else(|| Arc::new(crate::i18n::InvariantLocale))
    }

    /// Returns `self` with the clock set (see [`crate::clock`]).
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn crate::clock::Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// The clock framework code reads "now" from: the one set with
    /// [`Self::with_clock`], or the process's monotonic
    /// [`crate::SystemClock`]. Unlike the other services this is never
    /// absent — every host has a clock.
    #[must_use]
    pub fn clock(&self) -> Arc<dyn crate::clock::Clock> {
        self.clock.clone().unwrap_or_else(|| Arc::new(crate::clock::SystemClock))
    }

    /// Returns `self` with the HTTP service set.
    #[must_use]
    pub fn with_http(mut self, service: Arc<dyn HttpService>) -> Self {
        self.http = Some(service);
        self
    }

    /// Returns `self` with the storage service set.
    #[must_use]
    pub fn with_storage(mut self, service: Arc<dyn StorageService>) -> Self {
        self.storage = Some(service);
        self
    }

    /// Returns `self` with the clipboard service set.
    #[must_use]
    pub fn with_clipboard(mut self, service: Arc<dyn ClipboardService>) -> Self {
        self.clipboard = Some(service);
        self
    }

    /// Returns `self` with the file-dialog service set.
    #[must_use]
    pub fn with_file_dialogs(mut self, service: Arc<dyn FileDialogService>) -> Self {
        self.file_dialogs = Some(service);
        self
    }

    /// Returns `self` with the system service set.
    #[must_use]
    pub fn with_system(mut self, service: Arc<dyn SystemService>) -> Self {
        self.system = Some(service);
        self
    }

    /// Returns the configured HTTP service, if any.
    #[must_use]
    pub fn http(&self) -> Option<&Arc<dyn HttpService>> {
        self.http.as_ref()
    }

    /// Returns the configured storage service, if any.
    #[must_use]
    pub fn storage(&self) -> Option<&Arc<dyn StorageService>> {
        self.storage.as_ref()
    }

    /// Returns `self` with the store persisted component state is kept in
    /// (see [`crate::persistence`]).
    #[must_use]
    pub fn with_state_store(mut self, store: Arc<dyn crate::persistence::StateStore>) -> Self {
        self.state = Some(store);
        self
    }

    /// Returns the configured state store, if any.
    #[must_use]
    pub fn state_store(&self) -> Option<&Arc<dyn crate::persistence::StateStore>> {
        self.state.as_ref()
    }

    /// Returns the configured clipboard service, if any.
    #[must_use]
    pub fn clipboard(&self) -> Option<&Arc<dyn ClipboardService>> {
        self.clipboard.as_ref()
    }

    /// Returns the configured file-dialog service, if any.
    #[must_use]
    pub fn file_dialogs(&self) -> Option<&Arc<dyn FileDialogService>> {
        self.file_dialogs.as_ref()
    }

    /// Returns the configured system service, if any.
    #[must_use]
    pub fn system(&self) -> Option<&Arc<dyn SystemService>> {
        self.system.as_ref()
    }
}

//! Product services (`PLAN.md` Milestone 57): the contracts every backend
//! answers — secure storage, feature flags, remote push, and commerce —
//! with what the host cannot do stated rather than faked.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contracts::ServiceError;
use crate::lock::{Lock, call_out};

// --- Secure storage -------------------------------------------------------

/// What a secure store can promise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SecureStorageTraits {
    /// Keys are held by hardware (a TPM, a secure enclave).
    pub hardware_backed: bool,
    /// Reading can require biometric confirmation.
    pub biometric_gating: bool,
    /// The host keeps other applications of the same person from reading
    /// them. A desktop's store does not: it guards against other people and
    /// a stolen disk, and any program the person runs may ask it (L6-F20).
    pub isolated_per_app: bool,
    /// The longest secret the store is certain to take, in bytes; `None`
    /// when it states no limit. [`SecureStorage::put`] refuses what does not
    /// fit, so keep a key here and what it encrypts in a file.
    pub max_secret_bytes: Option<usize>,
}

/// Secrets — tokens, keys — in the host's protected store.
///
/// A session without the platform's store (no keyring, no logon that has
/// credentials) answers every call with an error of the kind
/// [`ServiceErrorKind::Unavailable`](crate::ServiceErrorKind::Unavailable):
/// what was stored is not lost, it cannot be had in this session.
pub trait SecureStorage: Send + Sync {
    /// What this store can promise.
    fn traits(&self) -> SecureStorageTraits;

    /// Stores `secret` under `name`, replacing any previous one.
    ///
    /// # Errors
    ///
    /// The store refused, for one because `secret` is longer than it takes
    /// ([`SecureStorageTraits::max_secret_bytes`]).
    fn put(&self, name: &str, secret: &[u8]) -> Result<(), ServiceError>;

    /// The secret stored under `name`.
    ///
    /// # Errors
    ///
    /// The store refused (a missing secret is `Ok(None)`).
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, ServiceError>;

    /// Removes `name`.
    ///
    /// # Errors
    ///
    /// The store refused.
    fn delete(&self, name: &str) -> Result<(), ServiceError>;
}

/// A secure store in memory, for tests.
#[derive(Debug, Clone, Default)]
pub struct MemorySecureStorage(Arc<Lock<BTreeMap<String, Vec<u8>>>>);

impl SecureStorage for MemorySecureStorage {
    fn traits(&self) -> SecureStorageTraits {
        SecureStorageTraits::default()
    }
    fn put(&self, name: &str, secret: &[u8]) -> Result<(), ServiceError> {
        self.0.lock().insert(name.to_owned(), secret.to_vec());
        Ok(())
    }
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Ok(self.0.lock().get(name).cloned())
    }
    fn delete(&self, name: &str) -> Result<(), ServiceError> {
        self.0.lock().remove(name);
        Ok(())
    }
}

// --- Feature flags --------------------------------------------------------

/// A typed flag with its compiled default.
///
/// ```
/// use rustnative_core::product::{Flag, Flags};
///
/// const NEW_EDITOR: Flag<bool> = Flag::new("new-editor", false);
/// let flags = Flags::new();
/// assert!(!flags.get(&NEW_EDITOR), "the compiled default, offline");
/// flags.apply_remote(&serde_json::json!({ "new-editor": true }));
/// assert!(flags.get(&NEW_EDITOR));
/// flags.set_override("new-editor", serde_json::json!(false));
/// assert!(!flags.get(&NEW_EDITOR), "a local override wins, for development and tests");
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Flag<T: 'static> {
    key: &'static str,
    default: T,
}

impl<T: 'static> Flag<T> {
    /// A flag named `key`, `default` until configured otherwise.
    pub const fn new(key: &'static str, default: T) -> Self {
        Self { key, default }
    }

    /// Its name.
    pub const fn key(&self) -> &'static str {
        self.key
    }
}

/// The flags' values: remote configuration over compiled defaults, local
/// overrides over both. Readers see a changed value at their next read;
/// `version` changes whenever a value may have.
#[derive(Debug, Clone, Default)]
pub struct Flags {
    remote: Arc<Lock<BTreeMap<String, Value>>>,
    overrides: Arc<Lock<BTreeMap<String, Value>>>,
    version: Arc<std::sync::atomic::AtomicU64>,
}

impl Flags {
    /// No configuration yet: every flag is its default.
    #[must_use]
    pub fn new() -> Self {
        let flags = Self::default();
        // `RUSTNATIVE_FLAGS=key=value,key=value` overrides locally, in a
        // debug build only (`L3-F44`).
        if let Some(text) = crate::env::FLAGS.get() {
            for pair in text.split(',') {
                if let Some((key, value)) = pair.split_once('=') {
                    let value = serde_json::from_str(value)
                        .unwrap_or_else(|_| Value::String(value.to_owned()));
                    flags.set_override(key.trim(), value);
                }
            }
        }
        flags
    }

    /// A flag's value.
    pub fn get<T: Clone + DeserializeOwned>(&self, flag: &Flag<T>) -> T {
        let pick = |map: &Arc<Lock<BTreeMap<String, Value>>>| {
            // Its own statement: the application's `Deserialize` may come back
            // to these flags, so it runs once the lock is let go.
            let value = map.lock().get(flag.key).cloned()?;
            call_out("a flag's `Deserialize`");
            serde_json::from_value(value).ok()
        };
        pick(&self.overrides).or_else(|| pick(&self.remote)).unwrap_or_else(|| flag.default.clone())
    }

    /// Applies fetched remote configuration (an object of flag values): it
    /// *replaces* the previous remote configuration, so a key removed
    /// upstream falls back to its compiled default (`L3-RP11`) — the usual
    /// way to undo a rollout. Anything but an object changes nothing.
    pub fn apply_remote(&self, configuration: &Value) {
        if let Some(object) = configuration.as_object() {
            *self.remote.lock() =
                object.iter().map(|(key, value)| (key.clone(), value.clone())).collect();
            self.version.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Overrides a flag locally.
    pub fn set_override(&self, key: &str, value: Value) {
        self.overrides.lock().insert(key.to_owned(), value);
        self.version.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// The remote configuration, to cache (offline, the cached copy is
    /// applied at start).
    #[must_use]
    pub fn to_cache(&self) -> Value {
        Value::Object(self.remote.lock().clone().into_iter().collect())
    }

    /// Bumps whenever a value may have changed.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Fetches the remote configuration from `url` (a JSON object) and
    /// applies it ([`Self::apply_remote`]).
    ///
    /// # Errors
    ///
    /// The fetch failed, the server answered with a status other than
    /// `2xx` (an error page is not configuration, whatever its body), or
    /// the body is not a JSON object; the current values stay.
    pub async fn refresh(
        &self,
        http: &dyn crate::contracts::HttpService,
        url: &str,
    ) -> Result<(), ServiceError> {
        let response = http.execute(crate::contracts::HttpRequest::get(url)).await?;
        if !(200..300).contains(&response.status()) {
            return Err(ServiceError::new(format!(
                "the flag configuration answered with status {}",
                response.status()
            )));
        }
        let value: Value = serde_json::from_slice(response.body_bytes())
            .map_err(|error| ServiceError::new(crate::log::json_error(&error)))?;
        if !value.is_object() {
            return Err(ServiceError::new("the flag configuration is not a JSON object"));
        }
        self.apply_remote(&value);
        Ok(())
    }
}

// --- Remote push -----------------------------------------------------------

/// A push notification with its actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushMessage {
    /// Its title.
    pub title: String,
    /// Its body.
    pub body: String,
    /// Its action buttons: an id and a label each. Choosing one arrives as
    /// `Event::NotificationAction`.
    pub actions: Vec<(String, String)>,
    /// Data for the application.
    pub data: Value,
}

/// Why a host service cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unavailable {
    /// Why, as the host states it.
    pub reason: String,
}

/// Remote push: registration and its rotating token.
#[async_trait::async_trait]
pub trait PushService: Send + Sync {
    /// Registers for push; the token to give the application's server.
    ///
    /// # Errors
    ///
    /// Push is unavailable here, with why.
    async fn register(&self, topics: &[String]) -> Result<String, Unavailable>;
}

// --- Commerce --------------------------------------------------------------

/// Something for sale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Product {
    /// The store's id.
    pub id: String,
    /// Its title.
    pub title: String,
    /// Its price, formatted by the store.
    pub price: String,
    /// Whether it renews.
    pub subscription: bool,
}

/// What a purchase proves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// The product.
    pub product: String,
    /// The store's transaction id.
    pub transaction: String,
    /// The store's signed receipt, for server-side validation.
    pub signed: String,
}

/// A store's billing.
#[async_trait::async_trait]
pub trait CommerceService: Send + Sync {
    /// The catalogue.
    async fn products(&self) -> Result<Vec<Product>, Unavailable>;
    /// Buys `product`.
    async fn purchase(&self, product: &str) -> Result<Receipt, Unavailable>;
    /// What the person owns (restoration).
    async fn entitlements(&self) -> Result<Vec<Receipt>, Unavailable>;
}

/// A store for tests and development, validating its own receipts.
#[derive(Debug, Clone, Default)]
pub struct FakeStore {
    catalogue: Vec<Product>,
    owned: Arc<Lock<Vec<Receipt>>>,
}

impl FakeStore {
    /// A store selling `catalogue`.
    #[must_use]
    pub fn new(catalogue: Vec<Product>) -> Self {
        Self { catalogue, owned: Arc::default() }
    }

    /// Whether a receipt is one this store issued (what a server-side
    /// validator checks against the real store).
    #[must_use]
    pub fn validate(&self, receipt: &Receipt) -> bool {
        receipt.signed == format!("fake-signature:{}:{}", receipt.product, receipt.transaction)
    }
}

#[async_trait::async_trait]
impl CommerceService for FakeStore {
    async fn products(&self) -> Result<Vec<Product>, Unavailable> {
        Ok(self.catalogue.clone())
    }

    async fn purchase(&self, product: &str) -> Result<Receipt, Unavailable> {
        if !self.catalogue.iter().any(|candidate| candidate.id == product) {
            return Err(Unavailable { reason: format!("no product {product}") });
        }
        let mut owned = self.owned.lock();
        let transaction = format!("t{}", owned.len() + 1);
        let receipt = Receipt {
            product: product.to_owned(),
            signed: format!("fake-signature:{product}:{transaction}"),
            transaction,
        };
        owned.push(receipt.clone());
        Ok(receipt)
    }

    async fn entitlements(&self) -> Result<Vec<Receipt>, Unavailable> {
        Ok(self.owned.lock().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{HttpRequest, HttpResponse, HttpService};
    use crate::scheduler::{block_on_for_test, returns_within};

    const NEW_EDITOR: Flag<bool> = Flag::new("new-editor", false);

    /// Answers every request with `status` and `body`.
    struct Answer(u16, &'static str);

    #[async_trait::async_trait]
    impl HttpService for Answer {
        async fn execute(&self, _request: HttpRequest) -> Result<HttpResponse, ServiceError> {
            Ok(HttpResponse::new(self.0, Vec::new(), self.1.as_bytes().to_vec()))
        }
    }

    // L3-RP11
    #[test]
    fn a_flag_removed_upstream_returns_to_its_default() {
        let flags = Flags::default();
        flags.apply_remote(&serde_json::json!({ "new-editor": true }));
        assert!(flags.get(&NEW_EDITOR));
        flags.apply_remote(&serde_json::json!({}));
        assert!(!flags.get(&NEW_EDITOR), "removing the key undoes the rollout");
        assert_eq!(flags.to_cache(), serde_json::json!({}), "and the cache forgets it");
    }

    // L3-RP11
    #[test]
    fn an_error_status_leaves_the_flags_untouched() {
        let flags = Flags::default();
        flags.apply_remote(&serde_json::json!({ "new-editor": true }));
        let refused = Answer(500, r#"{"new-editor": false, "error": "upstream down"}"#);
        let outcome = block_on_for_test(flags.refresh(&refused, "https://flags.example/app"));
        assert!(outcome.is_err(), "a 500 is not configuration");
        assert!(flags.get(&NEW_EDITOR));
        assert_eq!(flags.to_cache(), serde_json::json!({ "new-editor": true }));
    }

    // U46: said as every other answer that does not decode.
    #[test]
    fn an_answer_that_is_not_json_is_not_quoted() {
        let flags = Flags::default();
        let refresh = flags.refresh(&Answer(200, "typed"), "https://flags.example/app");
        let error = block_on_for_test(refresh).unwrap_err();
        assert_eq!(error.to_string(), "Syntax error at line 1, column 2");
        assert!(std::error::Error::source(&error).is_none(), "{error:?}");
    }

    // E.2: a lock of the core's was held while the application's code ran.
    #[test]
    fn a_flags_own_deserialize_may_read_and_set_flags() {
        thread_local! {
            static FLAGS: Flags = Flags::default();
        }
        #[derive(Debug, Clone, PartialEq)]
        struct Theme(bool);
        impl<'de> Deserialize<'de> for Theme {
            fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
                String::deserialize(from)?;
                Ok(FLAGS.with(|flags| {
                    flags.set_override("seen", Value::Bool(true));
                    Self(flags.get(&NEW_EDITOR))
                }))
            }
        }
        const THEME: Flag<Theme> = Flag::new("theme", Theme(false));
        let read = || {
            FLAGS.with(|flags| {
                let values = serde_json::json!({ "theme": "dark", "new-editor": true });
                flags.apply_remote(&values);
                assert_eq!(flags.get(&THEME), Theme(true), "from the remote configuration");
                flags.set_override("theme", values["theme"].clone());
                assert_eq!(flags.get(&THEME), Theme(true), "from an override");
                assert!(flags.get(&Flag::new("seen", false)));
            });
        };
        assert!(returns_within(20, read), "failed above, or waits for a lock of the flags");
    }
}

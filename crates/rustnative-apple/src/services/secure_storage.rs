//! Secure storage in the system's keychain (`PLAN.md` Milestone 57): a secret
//! is a generic password, whose service is the application's id and whose
//! account is the secret's name. It stays on this device, and is not in
//! iCloud's keychain.
//!
//! On macOS it is in the person's login keychain, which any application can
//! use, signed by a known developer or not. Another program that asks for a
//! secret has to be let in by the person, which is less than keeping it out,
//! so `isolated_per_app` is false there (L6-F20). The other systems give each
//! application a keychain of its own, and hold its keys in the Secure Enclave.

use std::ptr::NonNull;

use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFMutableDictionary, CFRetained, CFString, CFType,
};
use objc2_security::{
    SecCopyErrorMessageString, SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate,
    errSecAuthFailed, errSecDuplicateItem, errSecInteractionNotAllowed, errSecItemNotFound,
    errSecMissingEntitlement, errSecNoDefaultKeychain, errSecNotAvailable, errSecSuccess,
    errSecUserCanceled, kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword,
    kSecMatchLimit, kSecMatchLimitOne, kSecReturnData, kSecValueData,
};
#[cfg(not(target_os = "macos"))]
use objc2_security::{kSecAttrAccessible, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly};
use rustnative_core::ServiceError;
use rustnative_core::product::{SecureStorage, SecureStorageTraits};

/// Secrets of one application in the keychain.
#[derive(Debug, Clone)]
pub struct Keychain {
    app: String,
    /// A keychain of a test's own, in place of the person's.
    #[cfg(all(test, target_os = "macos"))]
    bench: Option<std::sync::Arc<tests::Bench>>,
}

type Fields = CFRetained<CFMutableDictionary<CFString, CFType>>;

impl Keychain {
    /// The store for application `app` (its id).
    #[must_use]
    pub fn new(app: &str) -> Self {
        Self {
            app: app.to_owned(),
            #[cfg(all(test, target_os = "macos"))]
            bench: None,
        }
    }

    /// What finds the secret `name`.
    fn query(&self, name: &str) -> Fields {
        let query = Fields::from(CFMutableDictionary::empty());
        // SAFETY: the framework's constants.
        let (class, password, service, account) =
            unsafe { (kSecClass, kSecClassGenericPassword, kSecAttrService, kSecAttrAccount) };
        query.set(class, password);
        query.set(service, &CFString::from_str(&self.app));
        query.set(account, &CFString::from_str(name));
        query
    }

    /// [`Self::query`], in a test for the test's keychain alone.
    fn found(&self, name: &str) -> Fields {
        let query = self.query(name);
        #[cfg(all(test, target_os = "macos"))]
        if let Some(bench) = &self.bench {
            bench.search(&query);
        }
        query
    }

    /// A new secret of that `name`, still without its value.
    fn fresh(&self, name: &str) -> Fields {
        let item = self.query(name);
        #[cfg(not(target_os = "macos"))]
        // SAFETY: the framework's constants.
        unsafe {
            item.set(kSecAttrAccessible, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly);
        }
        #[cfg(all(test, target_os = "macos"))]
        if let Some(bench) = &self.bench {
            bench.keep(&item);
        }
        item
    }
}

/// `Ok` for a `status` of success, and otherwise what it says.
fn check(what: &str, status: i32) -> Result<(), ServiceError> {
    if status == errSecSuccess {
        return Ok(());
    }
    // SAFETY: the second argument is reserved, and null.
    let said = unsafe { SecCopyErrorMessageString(status, std::ptr::null_mut()) };
    let said = said.map_or_else(|| "no reason given".to_owned(), |said| said.to_string());
    let message = format!("{what}: {said} ({status})");
    // No keychain in this session, a locked one that nobody can be asked to
    // unlock, or a person who said no: what was stored is not lost.
    let gone = [
        errSecNotAvailable,
        errSecNoDefaultKeychain,
        errSecInteractionNotAllowed,
        errSecMissingEntitlement,
        errSecAuthFailed,
        errSecUserCanceled,
    ];
    Err(if gone.contains(&status) {
        ServiceError::unavailable(message)
    } else {
        ServiceError::new(message)
    })
}

impl SecureStorage for Keychain {
    fn traits(&self) -> SecureStorageTraits {
        SecureStorageTraits {
            hardware_backed: cfg!(not(any(target_os = "macos", target_env = "sim"))),
            biometric_gating: false,
            isolated_per_app: cfg!(not(target_os = "macos")),
            max_secret_bytes: None,
        }
    }

    fn put(&self, name: &str, secret: &[u8]) -> Result<(), ServiceError> {
        if secret.is_empty() {
            // macOS says that it changed a secret to one of no bytes, and keeps
            // the one that was there.
            self.delete(name)?;
        }
        let value = CFData::from_bytes(secret);
        // SAFETY: the framework's constant.
        let name_of_value = unsafe { kSecValueData };
        let update = || {
            let change = CFDictionary::<CFString, CFType>::from_slices(&[name_of_value], &[&value]);
            let query = self.found(name);
            // SAFETY: fields of the kinds that the framework's names ask for.
            unsafe { SecItemUpdate(query.as_opaque(), change.as_opaque()) }
        };
        let mut status = update();
        if status == errSecItemNotFound {
            let item = self.fresh(name);
            item.set(name_of_value, &value);
            // SAFETY: as above, and nothing is asked back.
            status = unsafe { SecItemAdd(item.as_opaque(), std::ptr::null_mut()) };
        }
        // Another process of the application has stored one since.
        if status == errSecDuplicateItem {
            status = update();
        }
        check("the secret was not saved", status)
    }

    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        let query = self.found(name);
        // SAFETY: the framework's constants.
        unsafe {
            query.set(kSecMatchLimit, kSecMatchLimitOne);
            query.set(kSecReturnData, CFBoolean::new(true));
        }
        let mut found: *const CFType = std::ptr::null();
        // SAFETY: fields of the kinds that the framework's names ask for, and
        // a place for the answer, which the caller owns.
        let status = unsafe { SecItemCopyMatching(query.as_opaque(), &raw mut found) };
        if status == errSecItemNotFound {
            return Ok(None);
        }
        check("the secret was not read", status)?;
        // A secret of no bytes may be answered with nothing.
        let Some(found) = NonNull::new(found.cast_mut()) else { return Ok(Some(Vec::new())) };
        // SAFETY: as above.
        let found = unsafe { CFRetained::from_raw(found) };
        Ok(Some(found.downcast_ref::<CFData>().map(CFData::to_vec).unwrap_or_default()))
    }

    fn delete(&self, name: &str) -> Result<(), ServiceError> {
        let query = self.found(name);
        // SAFETY: fields of the kinds that the framework's names ask for.
        match unsafe { SecItemDelete(query.as_opaque()) } {
            status if status == errSecItemNotFound => Ok(()),
            status => check("the secret was not deleted", status),
        }
    }
}

// The system's own keychain is the person's, and is not touched by a test.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::sync::Arc;

    use objc2_core_foundation::CFArray;
    use objc2_security::{kSecMatchSearchList, kSecUseKeychain};

    use super::*;

    unsafe extern "C" {
        fn SecKeychainCreate(
            path: *const c_char,
            length: u32,
            password: *const c_void,
            prompts: u8,
            access: *const c_void,
            keychain: *mut *mut CFType,
        ) -> i32;
        fn SecKeychainDelete(keychain: &CFType) -> i32;
        fn SecKeychainLock(keychain: &CFType) -> i32;
        fn SecKeychainSetUserInteractionAllowed(allowed: u8) -> i32;
    }

    /// A keychain in a file of a test's own, which no search of the system's
    /// looks in.
    #[derive(Debug)]
    pub(super) struct Bench(CFRetained<CFType>);

    // SAFETY: the keychain's functions may be called from any thread.
    unsafe impl Send for Bench {}
    // SAFETY: as above.
    unsafe impl Sync for Bench {}

    #[allow(clippy::expect_used, reason = "a test's own")]
    impl Bench {
        fn new(name: &str) -> Arc<Self> {
            let file = format!("rustnative-{name}-{}.keychain", std::process::id());
            let path = std::env::temp_dir().join(file);
            let path = CString::new(path.to_str().expect("a path of text")).expect("no zero in it");
            let password: &CStr = c"a test's own";
            let length = u32::try_from(password.count_bytes()).expect("a short one");
            let mut keychain = std::ptr::null_mut();
            // SAFETY: a path and a password that live for the call, and a
            // place for the keychain, which the caller owns. Nobody is asked
            // anything, here or later.
            let made = unsafe {
                assert_eq!(SecKeychainSetUserInteractionAllowed(0), 0);
                SecKeychainCreate(
                    path.as_ptr(),
                    length,
                    password.as_ptr().cast(),
                    0,
                    std::ptr::null(),
                    &raw mut keychain,
                )
            };
            assert_eq!(made, 0, "a keychain is made");
            let keychain = NonNull::new(keychain).expect("a keychain");
            // SAFETY: as above.
            Arc::new(Self(unsafe { CFRetained::from_raw(keychain) }))
        }

        pub(super) fn search(&self, query: &Fields) {
            let all = CFArray::<CFType>::from_objects(&[&*self.0]);
            // SAFETY: the framework's constant.
            query.set(unsafe { kSecMatchSearchList }, all.as_opaque());
        }

        pub(super) fn keep(&self, item: &Fields) {
            // SAFETY: the framework's constant.
            item.set(unsafe { kSecUseKeychain }, &self.0);
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            // SAFETY: the test's own keychain. It and its file are gone then.
            unsafe { SecKeychainDelete(&self.0) };
        }
    }

    fn store(app: &str, bench: &Arc<Bench>) -> Keychain {
        Keychain { app: app.to_owned(), bench: Some(Arc::clone(bench)) }
    }

    struct Host(Keychain);

    impl rustnative_conformance::services::ServiceHost for Host {
        fn services(&self) -> rustnative_core::Services {
            rustnative_core::Services::default().with_secure_storage(Arc::new(self.0.clone()))
        }
    }

    #[test]
    fn the_keychain_keeps_the_conformance_suites_promises() {
        let host = Host(store("dev.rustnative.test", &Bench::new("suite")));
        let outcome = rustnative_conformance::services::secure_storage(&host);
        assert_eq!(outcome, rustnative_conformance::services::Outcome::Passed);
    }

    #[test]
    fn a_secret_is_kept_under_its_application_and_name() {
        let bench = Bench::new("names");
        let (one, other) = (store("dev.one", &bench), store("dev.other", &bench));
        for secret in [&b"first"[..], b"second, and longer", b"\0\xff\0", b""] {
            one.put("token", secret).expect("saved");
            assert_eq!(one.get("token").expect("read").as_deref(), Some(secret));
        }
        one.put("token", b"one's").expect("saved");
        other.put("token", b"other's").expect("saved");
        one.put("tok\u{e9}n/\u{1f511}", &vec![7; 100_000]).expect("a long one is saved");
        assert_eq!(one.get("tok\u{e9}n/\u{1f511}").expect("read"), Some(vec![7; 100_000]));
        one.delete("token").expect("deleted");
        one.delete("token").expect("there is none to delete");
        assert_eq!(one.get("token"), Ok(None));
        assert_eq!(other.get("token"), Ok(Some(b"other's".to_vec())), "the other's is there");
    }

    #[test]
    fn a_locked_keychain_says_that_it_cannot_be_had_and_not_that_it_is_empty() {
        let bench = Bench::new("locked");
        let store = store("dev.rustnative.test", &bench);
        store.put("token", b"secret").expect("saved");
        // SAFETY: the test's own keychain.
        assert_eq!(unsafe { SecKeychainLock(&bench.0) }, 0);
        let error = store.get("token").expect_err("nobody can be asked to unlock it");
        assert_eq!(error.kind(), rustnative_core::ServiceErrorKind::Unavailable, "{error}");
    }
}

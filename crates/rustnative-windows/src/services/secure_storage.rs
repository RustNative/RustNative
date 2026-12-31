//! Secure storage on Windows (`PLAN.md` Milestone 57): secrets in the
//! Credential Manager, encrypted for the signed-in user by DPAPI before
//! they are stored, so another account (or the same bytes copied to
//! another machine) cannot read them.
//!
//! That keeps a secret from other people, not from other programs: whatever
//! the same person runs can ask the Credential Manager for it, and DPAPI to
//! open it. Mixing the application's id into the sealing would not change
//! that, since the id is no secret, so `isolated_per_app` is false (L6-F20).
//! A credential holds 2,560 bytes once sealed; [`MAX_SECRET`] always fits.
//!
//! Under load the Credential Manager was seen to answer "not found" for a
//! credential it held. So it is asked once more, 30 ms later, before a secret
//! is said to be missing, deleted or not saved: `get` and `delete` of a name
//! that nothing is under take that long, on the thread that calls them. `put`
//! says that a secret is saved once it has seen it there.
//!
//! Traits, stated: `hardware_backed` is false — the Credential Manager is
//! protected by the user's logon secret, not a TPM (a TPM-bound key would
//! be a Windows Hello key credential, a different API); `biometric_gating`
//! is false for this store — Windows Hello consent is not attached to a
//! credential read.

use std::time::Duration;

use rustnative_core::ServiceError;
use rustnative_core::product::{SecureStorage, SecureStorageTraits};
use rustnative_core::secret::Secret;
use windows_sys::Win32::Foundation::{ERROR_NO_SUCH_LOGON_SESSION, LocalFree};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CryptProtectData, CryptUnprotectData,
};

use crate::native::util::wide;

/// What a credential can hold (`CRED_MAX_CREDENTIAL_BLOB_SIZE`).
const MAX_SEALED: usize = 5 * 512;

/// The longest secret certain to fit: DPAPI adds under 300 bytes.
const MAX_SECRET: usize = 2_048;

/// How long after "not found" the Credential Manager is asked once more.
const ASK_AGAIN: Duration = Duration::from_millis(30);

/// Secrets for application `app` in the Credential Manager.
#[derive(Debug, Clone)]
pub struct WindowsSecureStorage {
    app: String,
}

impl WindowsSecureStorage {
    /// The store for application `app` (its id). It is taken as it is: give
    /// one that [`rustnative_core::app_id::check`] accepts. With a `/` in it,
    /// two applications can share a credential, which is named `app/secret`.
    #[must_use]
    pub fn new(app: &str) -> Self {
        Self { app: app.to_owned() }
    }

    fn target(&self, name: &str) -> Vec<u16> {
        wide(format!("{}/{name}", self.app))
    }

    fn put_in(
        &self,
        manager: &impl Manager,
        name: &str,
        secret: &[u8],
    ) -> Result<(), ServiceError> {
        let sealed = protect(secret)?;
        if sealed.len() > MAX_SEALED {
            return Err(ServiceError::new(format!(
                "a secret of {} bytes is too long: the Credential Manager holds {MAX_SECRET}",
                secret.len()
            )));
        }
        let target = self.target(name);
        manager.write(&target, &sealed)?;
        // Whatever is there will do: if it is another secret, another process
        // of the application has stored it since. None is not written again:
        // that could bring back what such a process has deleted.
        found(|| manager.read(&target))?.map(drop).ok_or_else(|| {
            ServiceError::new(
                "the secret was not saved: the Credential Manager took it and does not find it",
            )
        })
    }

    fn get_from(
        &self,
        manager: &impl Manager,
        name: &str,
    ) -> Result<Option<Vec<u8>>, ServiceError> {
        let target = self.target(name);
        let sealed = found(|| manager.read(&target))?;
        sealed.map(|sealed| unprotect(sealed.expose())).transpose()
    }

    fn delete_from(&self, manager: &impl Manager, name: &str) -> Result<(), ServiceError> {
        let target = self.target(name);
        found(|| manager.delete(&target)).map(drop)
    }
}

/// The calls of the Credential Manager, or a test's in their place. `None`:
/// it says that there is no such credential.
trait Manager {
    fn write(&self, target: &[u16], sealed: &[u8]) -> Result<(), ServiceError>;
    fn read(&self, target: &[u16]) -> Result<Option<Secret<Vec<u8>>>, ServiceError>;
    fn delete(&self, target: &[u16]) -> Result<Option<()>, ServiceError>;
}

/// What `ask` answers, asked once more if that is "not found": a secret taken
/// for missing signs a person out, and one taken for deleted stays.
fn found<T>(ask: impl Fn() -> Result<Option<T>, ServiceError>) -> Result<Option<T>, ServiceError> {
    if let Some(found) = ask()? {
        return Ok(Some(found));
    }
    std::thread::sleep(ASK_AGAIN);
    ask()
}

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).unwrap_or(0),
        pbData: bytes.as_ptr().cast_mut(),
    }
}

fn last(what: &str) -> ServiceError {
    refused(what, std::io::Error::last_os_error())
}

fn refused(what: &str, error: std::io::Error) -> ServiceError {
    let message = format!("{what}: {error}");
    // A logon that has no credentials (a service, a remote command): the
    // Credential Manager answers so to every call.
    let said = if error.raw_os_error() == i32::try_from(ERROR_NO_SUCH_LOGON_SESSION).ok() {
        ServiceError::unavailable(message)
    } else {
        ServiceError::new(message)
    };
    said.with_source(error)
}

/// Encrypts `plain` for the current user (DPAPI).
fn protect(plain: &[u8]) -> Result<Vec<u8>, ServiceError> {
    let input = blob(plain);
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: valid input and output blobs; no entropy, prompt, or flags.
    let ok = unsafe {
        CryptProtectData(
            &raw const input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &raw mut output,
        )
    };
    if ok == 0 {
        return Err(last("CryptProtectData"));
    }
    // SAFETY: DPAPI filled `output`; it is copied, then freed once.
    let sealed = unsafe {
        std::slice::from_raw_parts(output.pbData, usize::try_from(output.cbData).unwrap_or(0))
    }
    .to_vec();
    // SAFETY: the buffer DPAPI allocated.
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(sealed)
}

/// Decrypts what [`protect`] sealed.
fn unprotect(sealed: &[u8]) -> Result<Vec<u8>, ServiceError> {
    let input = blob(sealed);
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: as above.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &raw mut output,
        )
    };
    if ok == 0 {
        return Err(last("CryptUnprotectData"));
    }
    // SAFETY: as above.
    let plain = unsafe {
        std::slice::from_raw_parts(output.pbData, usize::try_from(output.cbData).unwrap_or(0))
    }
    .to_vec();
    // SAFETY: as above.
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(plain)
}

/// Windows' own.
struct CredentialManager;

impl CredentialManager {
    /// Why `what` failed, if it was not that there is no such credential.
    fn none_or(what: &str) -> Result<(), ServiceError> {
        // ERROR_NOT_FOUND: nothing stored.
        let none = std::io::Error::last_os_error().raw_os_error() == Some(1168);
        if none { Ok(()) } else { Err(last(what)) }
    }
}

impl Manager for CredentialManager {
    fn write(&self, target: &[u16], sealed: &[u8]) -> Result<(), ServiceError> {
        // SAFETY: zeroed is a valid CREDENTIALW before its fields are set.
        let mut credential: CREDENTIALW = unsafe { std::mem::zeroed() };
        credential.Type = CRED_TYPE_GENERIC;
        credential.TargetName = target.as_ptr().cast_mut();
        credential.CredentialBlobSize = u32::try_from(sealed.len()).unwrap_or(0);
        credential.CredentialBlob = sealed.as_ptr().cast_mut();
        credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
        // SAFETY: the credential's strings and blob outlive the call.
        if unsafe { CredWriteW(&raw const credential, 0) } == 0 {
            return Err(last("CredWriteW"));
        }
        Ok(())
    }

    fn read(&self, target: &[u16]) -> Result<Option<Secret<Vec<u8>>>, ServiceError> {
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: a NUL-terminated target and an out-pointer.
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &raw mut credential) } == 0 {
            return Self::none_or("CredReadW").map(|()| None);
        }
        // SAFETY: CredReadW returned a valid credential, freed below. Its blob
        // may be null where another program stored an empty one.
        let sealed = unsafe {
            let credential = &*credential;
            if credential.CredentialBlob.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(
                    credential.CredentialBlob,
                    usize::try_from(credential.CredentialBlobSize).unwrap_or(0),
                )
                .to_vec()
            }
        };
        // SAFETY: the buffer CredReadW allocated.
        unsafe { CredFree(credential.cast()) };
        Ok(Some(Secret::new(sealed)))
    }

    fn delete(&self, target: &[u16]) -> Result<Option<()>, ServiceError> {
        // SAFETY: a NUL-terminated target.
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            return Self::none_or("CredDeleteW").map(|()| None);
        }
        Ok(Some(()))
    }
}

impl SecureStorage for WindowsSecureStorage {
    fn traits(&self) -> SecureStorageTraits {
        SecureStorageTraits { max_secret_bytes: Some(MAX_SECRET), ..Default::default() }
    }

    fn put(&self, name: &str, secret: &[u8]) -> Result<(), ServiceError> {
        self.put_in(&CredentialManager, name, secret)
    }

    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.get_from(&CredentialManager, name)
    }

    fn delete(&self, name: &str) -> Result<(), ServiceError> {
        self.delete_from(&CredentialManager, name)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use rustnative_core::ServiceErrorKind;
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    use super::*;

    /// A test's credential, taken away however the test ends: it would outlive
    /// the process.
    struct Removed<'a>(&'a WindowsSecureStorage, &'static str);

    impl Drop for Removed<'_> {
        fn drop(&mut self) {
            self.0.delete(self.1).ok();
        }
    }

    /// A Credential Manager with room for one credential.
    #[derive(Default)]
    struct Fake {
        holds: RefCell<Option<Vec<u8>>>,
        /// What another process puts in the place of each credential stored.
        another: Option<Vec<u8>>,
        /// How many more times it says "not found", whatever it holds.
        misses: Cell<u32>,
        /// Whether it refuses to be read and to delete.
        refuses: Cell<bool>,
        calls: RefCell<Vec<&'static str>>,
    }

    impl Fake {
        fn answers(&self, call: &'static str) -> Result<bool, ServiceError> {
            self.calls.borrow_mut().push(call);
            if self.refuses.get() {
                return Err(ServiceError::new("refused"));
            }
            let left = self.misses.get();
            self.misses.set(left.saturating_sub(1));
            Ok(left == 0)
        }

        /// The calls since this was asked last.
        fn calls(&self) -> Vec<&'static str> {
            self.calls.take()
        }
    }

    impl Manager for Fake {
        fn write(&self, _: &[u16], sealed: &[u8]) -> Result<(), ServiceError> {
            self.calls.borrow_mut().push("write");
            self.holds.replace(Some(self.another.clone().unwrap_or_else(|| sealed.to_vec())));
            Ok(())
        }

        fn read(&self, _: &[u16]) -> Result<Option<Secret<Vec<u8>>>, ServiceError> {
            Ok(if self.answers("read")? {
                self.holds.borrow().clone().map(Secret::new)
            } else {
                None
            })
        }

        fn delete(&self, _: &[u16]) -> Result<Option<()>, ServiceError> {
            Ok(if self.answers("delete")? { self.holds.take().map(drop) } else { None })
        }
    }

    // Seen once in eight runs under load: "not found", for a credential that
    // was there.
    #[test]
    fn a_secret_that_was_not_found_once_is_neither_missing_nor_deleted() {
        let (store, manager) = (WindowsSecureStorage::new("test"), Fake::default());
        store.put_in(&manager, "token", b"s3cret").unwrap();
        assert_eq!(manager.calls(), ["write", "read"]);

        manager.misses.set(1);
        assert_eq!(store.get_from(&manager, "token").unwrap().as_deref(), Some(&b"s3cret"[..]));
        assert_eq!(manager.calls(), ["read", "read"]);

        manager.misses.set(1);
        store.delete_from(&manager, "token").unwrap();
        assert_eq!(manager.calls(), ["delete", "delete"]);
        assert!(manager.holds.borrow().is_none(), "said to be deleted, and there");

        // Nothing there: twice is enough.
        assert_eq!(store.get_from(&manager, "token").unwrap(), None);
        store.delete_from(&manager, "token").unwrap();
        assert_eq!(manager.calls(), ["read", "read", "delete", "delete"]);

        // A refusal is not "not found", and is not asked again.
        manager.refuses.set(true);
        assert!(store.get_from(&manager, "token").is_err());
        assert!(store.delete_from(&manager, "token").is_err());
        assert_eq!(manager.calls(), ["read", "delete"]);
    }

    #[test]
    fn a_secret_is_said_to_be_saved_once_it_was_seen() {
        let store = WindowsSecureStorage::new("test");
        let put = |manager: &Fake| store.put_in(manager, "token", b"s3cret");

        let manager = Fake { misses: Cell::new(1), ..Fake::default() };
        put(&manager).unwrap();
        assert_eq!(manager.calls(), ["write", "read", "read"]);

        // Not written again: another process may have deleted it.
        let manager = Fake { misses: Cell::new(2), ..Fake::default() };
        let error = put(&manager).unwrap_err();
        assert!(error.to_string().contains("was not saved"), "{error}");
        assert!(!format!("{error} {error:?}").contains("s3cret"));
        assert_eq!(manager.calls(), ["write", "read", "read"]);

        let manager = Fake { another: Some(b"theirs".to_vec()), ..Fake::default() };
        put(&manager).unwrap();
        assert_eq!(manager.calls(), ["write", "read"]);
        assert_eq!(manager.holds.take().as_deref(), Some(&b"theirs"[..]));

        let manager = Fake { refuses: Cell::new(true), ..Fake::default() };
        assert!(put(&manager).is_err(), "nobody has seen it");
        assert_eq!(manager.calls(), ["write", "read"]);
    }

    #[test]
    fn a_secret_round_trips_sealed_for_this_user() {
        let store = WindowsSecureStorage::new(&format!(
            "dev.rustnative.secure-test-{}",
            std::process::id()
        ));
        let _removed = Removed(&store, "token");
        store.put("token", b"s3cret").unwrap();
        assert_eq!(store.get("token").unwrap().as_deref(), Some(&b"s3cret"[..]));

        // What the Credential Manager holds is DPAPI's sealed form, not the
        // secret.
        let target = store.target("token");
        let raw = found(|| CredentialManager.read(&target)).unwrap().expect("it is there");
        assert!(!raw.expose().windows(6).any(|window| window == b"s3cret"), "stored sealed");

        store.delete("token").unwrap();
        assert_eq!(store.get("token").unwrap(), None);
        store.delete("token").unwrap();
        assert!(!store.traits().hardware_backed, "stated, not claimed");
    }

    // Task 6.5. Such a logon cannot be had in a test (it takes a password or
    // a service), so the code the Credential Manager documents for it is
    // given here.
    #[test]
    fn a_logon_without_credentials_has_no_store_and_a_refusal_is_not_that() {
        let kind = |code: u32| {
            let error = std::io::Error::from_raw_os_error(i32::try_from(code).unwrap());
            refused("CredReadW", error).kind()
        };
        assert_eq!(kind(ERROR_NO_SUCH_LOGON_SESSION), ServiceErrorKind::Unavailable);
        assert_eq!(kind(ERROR_ACCESS_DENIED), ServiceErrorKind::Other);
    }

    // L6-F20: the limit was the caller's to find out.
    #[test]
    fn a_secret_as_long_as_the_stated_limit_is_kept_and_a_longer_one_refused() {
        let store = WindowsSecureStorage::new(&format!(
            "dev.rustnative.secure-limit-{}",
            std::process::id()
        ));
        let limit = store.traits().max_secret_bytes.expect("a limit is stated");
        let secret = vec![0xa5; limit];
        let _removed = Removed(&store, "long");
        store.put("long", &secret).unwrap();
        assert_eq!(store.get("long").unwrap(), Some(secret.clone()));
        let error = store.put("long", &vec![1; 2 * limit]).unwrap_err();
        assert!(error.to_string().contains("too long"), "{error}");
        assert_eq!(store.get("long").unwrap(), Some(secret), "what was there is kept");
        store.delete("long").unwrap();
        assert!(!store.traits().isolated_per_app, "stated, not claimed");
    }
}

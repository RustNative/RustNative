//! Secrets sealed with an AES-GCM key held by the Android Keystore — in a
//! `StrongBox` secure element where the device has one, else the TEE — and
//! kept in the application's private files. The key never leaves the
//! Keystore; a copied file is useless on another device or after the
//! application is reinstalled.
//!
//! A Keystore that is not there, or does not answer, is
//! [`ServiceErrorKind::Unavailable`]: the secrets are where they were, and so
//! is the key. Before Android 13 one that failed may be an error of the other
//! kind instead, and so is a damaged key: it stays too, and `put` fails until
//! the application's data is deleted. Before Android 12 a Keystore that fails
//! finds no key, so there it has to find one just made before that counts.
//!
//! `put` makes a key where the Keystore says that there is none, or that the
//! one there was invalidated or is damaged; never at another failure. What the
//! old one sealed, or was restored from a backup without it, cannot be
//! opened: `get` says so, and answers `None` only for a name nothing is under.

use rustnative_core::product::{SecureStorage, SecureStorageTraits};
use rustnative_core::{ServiceError, ServiceErrorKind};

use super::java;
use crate::jni_host::{Arg, Class, Ret};
use crate::protocol;

/// What `RnServices.openSecret` and `sealSecret` answered; `None` for null.
fn answered(ret: Ret) -> Result<Option<Vec<u8>>, ServiceError> {
    let Ret::Bytes(Some(mut told)) = ret else { return Ok(None) };
    let said = told.split_off(told.len().min(1));
    let message = || String::from_utf8_lossy(&said).into_owned();
    match told.first() {
        Some(&protocol::SECRET_OPENED) => Ok(Some(said)),
        Some(&protocol::SECRET_UNAVAILABLE) => Err(ServiceError::unavailable(message())),
        _ => Err(ServiceError::new(message())),
    }
}

/// The Keystore-backed store.
#[derive(Debug, Default, Clone, Copy)]
pub struct AndroidSecureStorage;

impl SecureStorage for AndroidSecureStorage {
    fn traits(&self) -> SecureStorageTraits {
        SecureStorageTraits {
            hardware_backed: java(Class::Services, "secureHardware", "()Z", &[])
                .is_ok_and(Ret::bool),
            // A user-authentication-bound key is a separate key; this store's
            // is not bound, so reading never prompts.
            biometric_gating: false,
            // Keystore keys and private preferences are the application's.
            isolated_per_app: true,
            max_secret_bytes: None,
        }
    }

    fn put(&self, name: &str, secret: &[u8]) -> Result<(), ServiceError> {
        answered(java(
            Class::Services,
            "sealSecret",
            "(Ljava/lang/String;[B)[B",
            &[Arg::Str(name), Arg::Bytes(secret)],
        )?)
        .map(drop)
    }

    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        answered(java(Class::Services, "openSecret", "(Ljava/lang/String;)[B", &[Arg::Str(name)])?)
            .map_err(|error| match error.kind() {
                ServiceErrorKind::Unavailable => error,
                _ => ServiceError::new(format!("the secret cannot be opened: {error}")),
            })
    }

    fn delete(&self, name: &str) -> Result<(), ServiceError> {
        if java(Class::Services, "deleteSecret", "(Ljava/lang/String;)Z", &[Arg::Str(name)])?.bool()
        {
            Ok(())
        } else {
            Err(ServiceError::new(format!("could not delete the secret `{name}`")))
        }
    }
}

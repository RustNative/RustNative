//! The portable service contracts (`rustnative_core::Services`) that
//! Foundation and its neighbours fulfil alike on every Apple system.
//!
//! | Service | Apple's systems |
//! |---|---|
//! | [`AppleLocale`] | Foundation's formatters, collation, and casing |
//! | [`ImageIoDecoder`] | Image I/O |
//! | [`Keychain`] | the keychain |
//! | [`network`] | the Network framework's path monitor |
//! | [`FileStateStore`] | crash-safe files in `Application Support` |
//! | [`pdf`] | Core Text, on the sheets of a PDF file |
//! | [`notifications`] | the User Notifications framework |
//! | [`ApplePermissions`] | each framework's own authorization |
//! | [`ApplePush`], [`AppleStore`] | unavailable, saying why |
//! | [`AppleHttp`] | `NSURLSession`, with certificate pins checked at the TLS handshake |
//!
//! A service is `Send + Sync` and may be called from any thread.

mod http;
mod image;
mod locale;
mod main_thread;
mod network;
pub mod notifications;
mod paper;
mod permissions;
mod product;
mod secure_storage;
mod state_store;

pub use http::AppleHttp;
pub use image::ImageIoDecoder;
pub use locale::AppleLocale;
pub use main_thread::{Reply, ask_main, detach, on_main};
pub use network::network;
pub use paper::{Paper, pdf};
pub use permissions::ApplePermissions;
pub use product::{ApplePush, AppleStore};
pub use secure_storage::Keychain;
pub use state_store::FileStateStore;

/// The SHA-256 digest of `bytes`, by the system. `None` for more than its
/// function counts.
fn sha256(bytes: &[u8]) -> Option<[u8; 32]> {
    unsafe extern "C" {
        /// `CommonCrypto/CommonDigest.h`, in the system library.
        fn CC_SHA256(data: *const u8, length: u32, digest: *mut u8) -> *mut u8;
    }
    let length = u32::try_from(bytes.len()).ok()?;
    let mut digest = [0_u8; 32];
    // SAFETY: `length` bytes are read from the slice, and 32 written to the
    // array.
    unsafe { CC_SHA256(bytes.as_ptr(), length, digest.as_mut_ptr()) };
    Some(digest)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha256_matches_the_standard_vector() {
        let digest = super::sha256(b"abc").expect("the system computes SHA-256");
        assert_eq!(digest[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(digest[28..], [0xf2, 0x00, 0x15, 0xad]);
    }
}

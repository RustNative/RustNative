//! Remote push and store billing on Apple's systems (`PLAN.md` Milestone 57):
//! not built, and each call says so.
//!
//! - **Push** needs the `aps-environment` entitlement, which only a paid
//!   developer account can give an application.
//! - **Billing**: `StoreKit`'s present interface is for Swift alone, and the
//!   one before it is deprecated.

use rustnative_core::product::{CommerceService, Product, PushService, Receipt, Unavailable};

const NO_PUSH: &str = "Rust Native does not register with Apple's push service yet; keep a \
                       connection to your server instead";
const NO_STORE: &str = "Rust Native does not sell through the App Store yet";

/// Remote push: unavailable.
#[derive(Debug, Default, Clone, Copy)]
pub struct ApplePush;

#[async_trait::async_trait]
impl PushService for ApplePush {
    async fn register(&self, _topics: &[String]) -> Result<String, Unavailable> {
        Err(Unavailable { reason: NO_PUSH.to_owned() })
    }
}

/// Store billing: unavailable.
#[derive(Debug, Default, Clone, Copy)]
pub struct AppleStore;

#[async_trait::async_trait]
impl CommerceService for AppleStore {
    async fn products(&self) -> Result<Vec<Product>, Unavailable> {
        Err(Unavailable { reason: NO_STORE.to_owned() })
    }
    async fn purchase(&self, _product: &str) -> Result<Receipt, Unavailable> {
        Err(Unavailable { reason: NO_STORE.to_owned() })
    }
    async fn entitlements(&self) -> Result<Vec<Receipt>, Unavailable> {
        Err(Unavailable { reason: NO_STORE.to_owned() })
    }
}

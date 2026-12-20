//! The service contract suites ([`rustnative_conformance::services`])
//! against the core's fakes: every promise holds, and the suites notice a
//! fake that breaks one.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use std::sync::Arc;

use rustnative_conformance::services::{self, FakeServices, Outcome, SUITES, ServiceHost};
use rustnative_core::{ServiceError, Services, StorageService};

fn scratch(name: &str) -> std::path::PathBuf {
    let directory = std::env::temp_dir()
        .join(format!("rustnative-services-fake-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[test]
fn the_core_fakes_keep_every_contract_they_offer() {
    let host = FakeServices::new(scratch("all"));
    for (name, suite) in SUITES {
        let outcome = suite(&host);
        let expected = if name == "work" { Outcome::Unsupported } else { Outcome::Passed };
        assert_eq!(outcome, expected, "{name}");
    }
}

#[test]
fn a_host_without_a_service_is_unsupported_not_failed() {
    struct Bare;
    impl ServiceHost for Bare {
        fn services(&self) -> Services {
            Services::default()
        }
    }
    assert_eq!(services::storage(&Bare), Outcome::Unsupported);
    assert_eq!(services::clipboard(&Bare), Outcome::Unsupported);
    assert_eq!(services::secure_storage(&Bare), Outcome::Unsupported);
    assert_eq!(services::state_store(&Bare), Outcome::Unsupported);
    assert_eq!(services::documents(&Bare), Outcome::Unsupported);
    assert_eq!(services::work(&Bare), Outcome::Unsupported);
}

/// Storage that forgets a removal: the suite must catch it.
struct Forgetful(rustnative_core::MemoryStorage);

#[async_trait::async_trait]
impl StorageService for Forgetful {
    async fn get(&self, key: String) -> Result<Option<Vec<u8>>, ServiceError> {
        self.0.get(key).await
    }
    async fn set(&self, key: String, value: Vec<u8>) -> Result<(), ServiceError> {
        self.0.set(key, value).await
    }
    async fn remove(&self, _key: String) -> Result<(), ServiceError> {
        Ok(())
    }
}

#[test]
fn the_storage_suite_catches_storage_that_forgets_a_removal() {
    struct Broken;
    impl ServiceHost for Broken {
        fn services(&self) -> Services {
            Services::default()
                .with_storage(Arc::new(Forgetful(rustnative_core::MemoryStorage::default())))
        }
    }
    let caught = std::panic::catch_unwind(|| services::storage(&Broken));
    assert!(caught.is_err(), "the suite passed storage that never removes");
}

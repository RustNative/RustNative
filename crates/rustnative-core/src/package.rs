//! Third-party capability packages (`PLAN.md` Milestone 52, `C71`): a
//! community crate that implements a portable contract with per-backend
//! code, installed into an application without forking the framework.
//!
//! A package states what it is in a [`PackageManifest`]: the backends it
//! supports, the grants it needs, and the framework versions it works
//! with. Installing it ([`crate::Services::install`]) checks all three,
//! then lets the package build its service from a scope holding only the
//! grants it declared (Milestone 51's enforcement), and keeps what it
//! built under the package's name — never in a global registry.
//!
//! ```
//! use std::sync::Arc;
//!
//! use rustnative_core::grant::GrantSet;
//! use rustnative_core::grant::ScopedServices;
//! use rustnative_core::package::{CapabilityPackage, PackageManifest};
//! use rustnative_core::Services;
//!
//! struct Greeter;
//! struct Greeting(&'static str);
//!
//! impl CapabilityPackage for Greeter {
//!     type Service = Greeting;
//!     fn manifest(&self) -> PackageManifest {
//!         PackageManifest::new("greeter", "1.0.0", &["windows", "headless"], ">=0.1, <0.2")
//!     }
//!     fn build(&self, _scope: ScopedServices, _backend: &str) -> Option<Greeting> {
//!         Some(Greeting("hello"))
//!     }
//! }
//!
//! let services = Services::default().install(&Greeter, "headless").unwrap();
//! assert_eq!(services.package::<Greeting>("greeter").unwrap().0, "hello");
//! assert!(Services::default().install(&Greeter, "android").is_err(), "not a backend it supports");
//! ```

use serde::{Deserialize, Serialize};

use crate::grant::{GrantSet, ScopedServices};

/// The framework version packages are checked against.
pub const FRAMEWORK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What a package declares about itself — also what `rustnative add`
/// reads from `[package.metadata.rustnative]` and what an index lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifest {
    /// Its name (the crate's).
    pub name: String,
    /// Its version.
    pub version: String,
    /// The backends it has code for (`windows`, `headless`, `android`, …).
    pub backends: Vec<String>,
    /// The framework versions it works with (`>=0.1, <0.2`).
    pub framework: String,
    /// The grants it needs, as `GrantSet` holds them — declared, so an
    /// application sees what it hands over.
    #[serde(skip)]
    pub grants: GrantSet,
}

impl PackageManifest {
    /// A manifest with no grants.
    #[must_use]
    pub fn new(name: &str, version: &str, backends: &[&str], framework: &str) -> Self {
        Self {
            name: name.to_owned(),
            version: version.to_owned(),
            backends: backends.iter().map(|backend| (*backend).to_owned()).collect(),
            framework: framework.to_owned(),
            grants: GrantSet::none(),
        }
    }

    /// Adds a grant it needs.
    #[must_use]
    pub fn needs(mut self, grant: crate::grant::Grant) -> Self {
        self.grants = self.grants.with(grant);
        self
    }

    /// Why this package cannot be used on `backend` with this framework,
    /// if it cannot.
    ///
    /// # Errors
    ///
    /// The backend is not one it supports, the framework version is outside
    /// its range, or its range cannot be read.
    pub fn check(&self, backend: &str) -> Result<(), PackageError> {
        if !self.backends.iter().any(|supported| supported == backend) {
            return Err(PackageError::Backend {
                package: self.name.clone(),
                backend: backend.to_owned(),
            });
        }
        match version_matches(&self.framework, FRAMEWORK_VERSION) {
            Ok(true) => Ok(()),
            Ok(false) => Err(PackageError::Framework {
                package: self.name.clone(),
                wants: self.framework.clone(),
                have: FRAMEWORK_VERSION.to_owned(),
            }),
            Err(error) => {
                Err(PackageError::Unreadable { package: self.name.clone(), part: error.part })
            }
        }
    }
}

/// Why a package was not installed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PackageError {
    /// It has no code for this backend.
    Backend {
        /// The package.
        package: String,
        /// The backend.
        backend: String,
    },
    /// It does not work with this framework version.
    Framework {
        /// The package.
        package: String,
        /// The range it declares.
        wants: String,
        /// The framework's version.
        have: String,
    },
    /// The framework range it declares cannot be read, so nothing says that
    /// it works with this one.
    Unreadable {
        /// The package.
        package: String,
        /// The part of the range that is no comparison.
        part: String,
    },
    /// It declined to build its service here (a device it needs is absent).
    Declined {
        /// The package.
        package: String,
    },
}

impl std::fmt::Display for PackageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Backend { package, backend } => {
                write!(formatter, "{package} has no code for the {backend} backend")
            }
            Self::Framework { package, wants, have } => {
                write!(formatter, "{package} works with framework {wants}; this is {have}")
            }
            Self::Unreadable { package, part } => {
                let error = RangeError { part: part.clone() };
                write!(formatter, "{package}'s framework range cannot be read: {error}")
            }
            Self::Declined { package } => {
                write!(formatter, "{package} is not available on this machine")
            }
        }
    }
}

impl std::error::Error for PackageError {}

/// A capability package.
pub trait CapabilityPackage {
    /// The service it provides.
    type Service: Send + Sync + 'static;

    /// What it declares about itself.
    fn manifest(&self) -> PackageManifest;

    /// Builds its service for `backend` from a scope holding only its
    /// declared grants; `None` when it cannot here.
    fn build(&self, scope: ScopedServices, backend: &str) -> Option<Self::Service>;
}

/// A version or a version range that [`version_matches`] cannot read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeError {
    /// The part that is no version, or no comparison with one.
    pub part: String,
}

impl std::fmt::Display for RangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?} is not one to three numbers, after an operator if any", self.part)
    }
}

impl std::error::Error for RangeError {}

/// Whether `version` satisfies `requirement`: comma-separated comparisons
/// (`>=0.1`, `<0.2`, `=0.1.3`), or a bare version meaning the same
/// compatible series (`0.1` accepts `0.1.x`; `1.2` accepts `1.x` from
/// `1.2`), as Cargo reads it: a number that is not given is not compared, so
/// `=0.1` and `<=0.1` take every `0.1.x`, and `>0.1` begins at `0.2.0`.
///
/// ```
/// use rustnative_core::package::version_matches;
///
/// assert_eq!(version_matches(">=0.1, <0.2", "0.1.7"), Ok(true));
/// assert_eq!(version_matches("0.1", "0.2.0"), Ok(false));
/// assert!(version_matches(">=x", "0.1.7").is_err(), "not a version");
/// ```
///
/// # Errors
///
/// A part of either is not one to three numbers: an empty comparison, a
/// letter, a wildcard, a leading zero, a number past 64 bits. It is never
/// read as some other version (L5-F5). A pre-release or build suffix is
/// passed over in `version` and refused in `requirement`.
pub fn version_matches(requirement: &str, version: &str) -> Result<bool, RangeError> {
    let have = padded(&numbers(version.split(['-', '+']).next().unwrap_or(version), version)?);
    let mut all = true;
    // Every part is read, also after one that does not match.
    for part in requirement.split(',').map(str::trim) {
        let (operator, rest) = [">=", "<=", ">", "<", "=", "^"]
            .iter()
            .find_map(|operator| part.strip_prefix(operator).map(|rest| (*operator, rest)))
            .unwrap_or(("^", part));
        let given = numbers(rest.trim_start(), part)?;
        let order = have[..given.len()].cmp(&given);
        all &= match operator {
            ">=" => order.is_ge(),
            "<=" => order.is_le(),
            ">" => order.is_gt(),
            "<" => order.is_lt(),
            "=" => order.is_eq(),
            _ => {
                // Caret: the leftmost non-zero part may not change.
                let significant =
                    given.iter().position(|part| *part != 0).unwrap_or(given.len() - 1);
                order.is_ge() && have[..=significant] == given[..=significant]
            }
        };
    }
    Ok(all)
}

/// The one to three numbers of the version `text`; `part` is what an error
/// names.
fn numbers(text: &str, part: &str) -> Result<Vec<u64>, RangeError> {
    let number = |text: &str| {
        let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        (digits && (text == "0" || !text.starts_with('0'))).then(|| text.parse().ok())?
    };
    let numbers: Option<Vec<u64>> = text.split('.').map(number).collect();
    numbers.filter(|numbers| numbers.len() <= 3).ok_or_else(|| RangeError { part: part.to_owned() })
}

fn padded(numbers: &[u64]) -> [u64; 3] {
    std::array::from_fn(|index| numbers.get(index).copied().unwrap_or(0))
}

impl crate::services::Services {
    /// Installs a capability package (Milestone 52): checks it supports
    /// `backend` and this framework version, builds its service from a
    /// scope holding only the grants it declares, and keeps the service
    /// under the package's name in these services — nowhere global.
    ///
    /// # Errors
    ///
    /// The package does not support `backend` or this framework version,
    /// or declined to build here.
    pub fn install<P: CapabilityPackage>(
        self,
        package: &P,
        backend: &str,
    ) -> Result<Self, PackageError> {
        let manifest = package.manifest();
        manifest.check(backend)?;
        let scope = self.scoped(manifest.grants.clone());
        let service = package
            .build(scope, backend)
            .ok_or_else(|| PackageError::Declined { package: manifest.name.clone() })?;
        let mut services = self;
        std::sync::Arc::make_mut(&mut services.packages)
            .insert(manifest.name, std::sync::Arc::new(service));
        Ok(services)
    }
}

#[cfg(test)]
mod tests {
    use super::version_matches;

    #[test]
    fn requirements_read_as_cargo_reads_them() {
        let matches = |requirement, version| version_matches(requirement, version).unwrap();
        assert!(matches(">=0.1, <0.2", "0.1.7"));
        assert!(!matches(">=0.1, <0.2", "0.2.0"));
        assert!(matches("0.1", "0.1.9") && !matches("0.1", "0.2.0"));
        assert!(matches("1.2", "1.9.0") && !matches("1.2", "1.1.0") && !matches("1.2", "2.0.0"));
        assert!(matches("=0.1.3", "0.1.3") && !matches("=0.1.3", "0.1.4"));
        assert!(matches("0.0.3", "0.0.3") && !matches("0.0.3", "0.0.4"));
    }

    /// L5-F5: `=0.1` was `0.1.0` alone, `>0.1` took 0.1.7 and `<=0.1` did not.
    /// The versions each range takes, of the seven, as Cargo reads it.
    #[test]
    fn a_number_that_is_not_given_is_not_compared() {
        const VERSIONS: [&str; 7] = ["0.0.9", "0.1.0", "0.1.7", "0.2.0", "1.0.0", "1.2.3", "2.0.0"];
        for (range, taken) in [
            ("=0.1", &VERSIONS[1..3]),
            (">0.1", &VERSIONS[3..]),
            (">=0.1", &VERSIONS[1..]),
            ("<0.1", &VERSIONS[..1]),
            ("<=0.1", &VERSIONS[..3]),
            ("0.1", &VERSIONS[1..3]),
            ("0.0", &VERSIONS[..1]),
            ("=1", &VERSIONS[4..6]),
            (">1", &VERSIONS[6..]),
            (">=1", &VERSIONS[4..]),
            ("<1", &VERSIONS[..4]),
            ("<=1", &VERSIONS[..6]),
            ("1", &VERSIONS[4..6]),
            ("0", &VERSIONS[..4]),
            // With all three, only that one.
            ("=0.1.0", &VERSIONS[1..2]),
            (">0.1.0", &VERSIONS[2..]),
            ("<=0.1.0", &VERSIONS[..2]),
        ] {
            let matching = VERSIONS.into_iter().filter(|it| version_matches(range, it).unwrap());
            assert_eq!(matching.collect::<Vec<_>>(), taken, "{range}");
        }
    }

    /// L5-F5: a part that is no number was read as 0, so `>=x` let the package
    /// through on any framework.
    #[test]
    fn a_range_that_cannot_be_read_lets_no_package_through() {
        for range in [
            ">=x",
            "^x",
            "x",
            ">=0.1, <x",
            ">=9, <x",
            "",
            ">=0.1,",
            ">",
            "0.1.x",
            "0..1",
            "0.1.",
            "0.0.0.0",
            ">=0.1.0-alpha",
            ">=+0.1",
            ">=-1",
            "=> 0.1",
            ">=0.1 <0.2",
            "v0.1",
            "00.1",
            "0.18446744073709551616",
        ] {
            let refused =
                super::PackageManifest::new("p", "1.0.0", &["headless"], range).check("headless");
            assert!(
                matches!(refused, Err(super::PackageError::Unreadable { .. })),
                "{range:?}: {refused:?}"
            );
        }
        // Spaces are free, as Cargo has them.
        for range in [">= 0.1 , < 0.2", " 0.1", ">=0"] {
            let taken = super::PackageManifest::new("p", "1.0.0", &["headless"], range);
            assert_eq!(taken.check("headless"), Ok(()), "{range:?}");
        }
    }
}
